//! Provides phase-aware command submission and cancellation for an active Run.

use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::model::{CanonicalMessage, RunId, ToolResult};

use super::{
    engine::{client_failure, emit, wait_for_state_ready},
    CommitBarrier, CommitCause, MessagesCommitted, RunEvent, RunFailure, RunOutcome,
};
use crate::{
    model::{CheckpointId, PreparedRun},
    store::Store,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    Running,
    Finalizing,
    Ended,
}

#[derive(Clone)]
pub(crate) struct RunPhaseControl {
    value: Arc<Mutex<RunPhase>>,
}

impl RunPhaseControl {
    pub(crate) fn new() -> Self {
        Self {
            value: Arc::new(Mutex::new(RunPhase::Running)),
        }
    }

    pub(crate) fn get(&self) -> RunPhase {
        *self.value.lock()
    }

    pub(crate) fn begin_finalizing(&self) {
        let mut phase = self.value.lock();
        if *phase == RunPhase::Running {
            *phase = RunPhase::Finalizing;
        }
    }

    pub(crate) fn resume_running(&self) {
        let mut phase = self.value.lock();
        if *phase == RunPhase::Finalizing {
            *phase = RunPhase::Running;
        }
    }

    pub(crate) fn finish(&self) {
        *self.value.lock() = RunPhase::Ended;
    }

    pub(crate) fn with_phase<T>(&self, action: impl FnOnce(RunPhase) -> T) -> T {
        action(*self.value.lock())
    }
}

#[derive(Clone)]
pub struct RunHandle {
    run_id: RunId,
    phase: RunPhaseControl,
    commands: mpsc::UnboundedSender<RunCommand>,
    cancellation: CancellationToken,
}

impl RunHandle {
    pub(crate) fn new(
        run_id: RunId,
        phase: RunPhaseControl,
        commands: mpsc::UnboundedSender<RunCommand>,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            run_id,
            phase,
            commands,
            cancellation,
        }
    }

    pub fn run_id(&self) -> &RunId {
        &self.run_id
    }

    pub fn phase(&self) -> RunPhase {
        self.phase.get()
    }

    pub async fn insert_messages(
        &self,
        event_id: String,
        messages: Vec<CanonicalMessage>,
    ) -> CommandResult {
        self.submit_messages(event_id, messages, false).await
    }

    pub async fn break_messages(
        &self,
        event_id: String,
        messages: Vec<CanonicalMessage>,
    ) -> CommandResult {
        self.submit_messages(event_id, messages, true).await
    }

    async fn submit_messages(
        &self,
        event_id: String,
        messages: Vec<CanonicalMessage>,
        should_break: bool,
    ) -> CommandResult {
        let (result, delivered) = oneshot::channel();
        let batch = MessageBatch {
            event_id,
            messages,
            result,
        };
        let command = if should_break {
            RunCommand::BreakMessages(batch)
        } else {
            RunCommand::InsertMessages(batch)
        };
        let sent = self.phase.with_phase(|phase| match phase {
            RunPhase::Running if self.commands.send(command).is_ok() => CommandResult::Applied,
            RunPhase::Running | RunPhase::Ended => CommandResult::RunEnded,
            RunPhase::Finalizing => CommandResult::RunClosing,
        });
        match sent {
            CommandResult::RunClosing => return CommandResult::RunClosing,
            CommandResult::RunEnded => return CommandResult::RunEnded,
            CommandResult::Applied => {}
            CommandResult::Duplicate | CommandResult::StaleTarget => unreachable!(),
        }
        delivered.await.unwrap_or_else(|_| match self.phase() {
            RunPhase::Running => CommandResult::RunEnded,
            RunPhase::Finalizing => CommandResult::RunClosing,
            RunPhase::Ended => CommandResult::RunEnded,
        })
    }

    pub async fn tool_result(&self, result: ToolResult) -> CommandResult {
        self.phase.with_phase(|phase| match phase {
            RunPhase::Running if self.commands.send(RunCommand::ToolResult(result)).is_ok() => {
                CommandResult::Applied
            }
            RunPhase::Running | RunPhase::Ended => CommandResult::RunEnded,
            RunPhase::Finalizing => CommandResult::RunClosing,
        })
    }

    pub fn cancel(&self) {
        self.cancellation.cancel();
        let _ = self.commands.send(RunCommand::Cancel);
    }

    pub fn cancellation(&self) -> CancellationToken {
        self.cancellation.clone()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandResult {
    Applied,
    Duplicate,
    RunClosing,
    RunEnded,
    StaleTarget,
}

#[derive(Debug)]
pub struct MessageBatch {
    pub event_id: String,
    pub messages: Vec<CanonicalMessage>,
    pub result: oneshot::Sender<CommandResult>,
}

impl MessageBatch {
    pub fn complete(self, result: CommandResult) {
        let _ = self.result.send(result);
    }
}

#[derive(Debug)]
pub enum RunCommand {
    ToolResult(ToolResult),
    InsertMessages(MessageBatch),
    BreakMessages(MessageBatch),
    Cancel,
}

pub struct RunPort {
    pub commands: mpsc::UnboundedReceiver<RunCommand>,
    pub events: mpsc::Sender<RunEvent>,
    pub(super) history: Vec<crate::model::CanonicalMessage>,
    published: usize,
    pub(crate) phase: RunPhaseControl,
}

impl RunPort {
    // Only complete tool rounds cross the checkpoint projection boundary.
    pub(super) fn additions(&mut self) -> Vec<crate::model::CanonicalMessage> {
        let start = std::mem::replace(&mut self.published, self.history.len());
        self.history[start..].to_vec()
    }
    pub(super) fn replace_history(&mut self, history: Vec<crate::model::CanonicalMessage>) {
        self.history = history;
        self.published = 0;
    }
}

pub struct RunSession {
    pub events: mpsc::Receiver<RunEvent>,
}

pub fn channel(run_id: RunId, capacity: usize) -> (RunPort, RunSession, RunHandle) {
    let (commands_tx, commands_rx) = mpsc::unbounded_channel();
    let (events_tx, events_rx) = mpsc::channel(capacity);
    let phase = RunPhaseControl::new();
    let cancellation = CancellationToken::new();
    let handle = RunHandle::new(run_id, phase.clone(), commands_tx, cancellation.clone());
    (
        RunPort {
            commands: commands_rx,
            events: events_tx,
            history: Vec::new(),
            published: 0,
            phase,
        },
        RunSession { events: events_rx },
        handle,
    )
}

pub(super) async fn append_batches(
    store: &Store,
    prepared: &PreparedRun,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    mut checkpoint: CheckpointId,
    batches: Vec<MessageBatch>,
) -> Result<(CheckpointId, bool), RunOutcome> {
    let mut inserted_any = false;
    for batch in batches {
        let mut batch_inserted = false;
        for message in batch.messages {
            let (next, inserted) =
                append_one(store, prepared, client, cancellation, checkpoint, message).await?;
            checkpoint = next;
            inserted_any |= inserted;
            batch_inserted |= inserted;
        }
        let _ = batch.result.send(if batch_inserted {
            CommandResult::Applied
        } else {
            CommandResult::Duplicate
        });
    }
    Ok((checkpoint, inserted_any))
}

pub(super) fn drain_accepted(client: &mut RunPort) -> Result<Vec<MessageBatch>, RunOutcome> {
    let mut messages = Vec::new();
    loop {
        match client.commands.try_recv() {
            Ok(RunCommand::InsertMessages(batch) | RunCommand::BreakMessages(batch)) => {
                messages.push(batch);
            }
            Ok(RunCommand::Cancel) => return Err(RunOutcome::Cancelled),
            Ok(RunCommand::ToolResult(_)) => {}
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => return Ok(messages),
            Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                return Err(client_failure())
            }
        }
    }
}

async fn append_one(
    store: &Store,
    prepared: &PreparedRun,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    checkpoint: CheckpointId,
    message: CanonicalMessage,
) -> Result<(CheckpointId, bool), RunOutcome> {
    let event_id = message.runtime_event_id.clone().ok_or_else(|| {
        RunOutcome::Failed(RunFailure::Protocol(
            "runtime message has no event identity".into(),
        ))
    })?;
    let (checkpoint, inserted) = store
        .append_message_once(
            &prepared.conversation_id,
            &prepared.run_id,
            checkpoint,
            &message,
        )
        .await
        .map_err(|error| RunOutcome::Failed(error.into()))?;
    if !inserted {
        return Ok((checkpoint, false));
    }
    client.history.push(message);
    let additions = client.additions();
    let (barrier, ready) = CommitBarrier::before_continue();
    emit(
        client,
        RunEvent::MessagesCommitted(MessagesCommitted {
            additions,
            checkpoint_id: checkpoint,
            tool_round_version: 0,
            cause: CommitCause::RuntimeEvent { event_id },
            barrier,
        }),
    )
    .await
    .map_err(|_| client_failure())?;
    wait_for_state_ready(ready, cancellation).await?;
    Ok((checkpoint, true))
}
