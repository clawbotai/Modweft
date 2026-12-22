//! Executes one logical round of Tool calls and results.
use std::collections::HashSet;

use tokio_util::sync::CancellationToken;

use crate::{
    model::{CheckpointId, PreparedRun, ToolCall, ToolResult, ToolRoundAssistant, ToolRoundId},
    store::Store,
};

use super::{
    CommitBarrier, CommitCause, MessageBatch, MessagesCommitted, RunCommand, RunEvent, RunFailure,
    RunOutcome, RunPort,
};

pub(super) struct ToolRound {
    pub id: ToolRoundId,
    pub assistant: ToolRoundAssistant,
    pub calls: Vec<ToolCall>,
    pub recovered_started_at_ms: Option<u64>,
}

pub(super) async fn execute(
    store: &Store,
    prepared: &PreparedRun,
    client: &mut RunPort,
    cancellation: &CancellationToken,
    mut checkpoint: CheckpointId,
    round: ToolRound,
    insertions: Vec<MessageBatch>,
) -> std::result::Result<CheckpointId, RunOutcome> {
    let ToolRound {
        id: round_id,
        assistant,
        calls,
        recovered_started_at_ms,
    } = round;
    let started_at_ms = store
        .create_tool_round(
            &round_id,
            &prepared.run_id,
            checkpoint,
            &assistant,
            &calls,
            recovered_started_at_ms,
        )
        .await
        .map_err(failed)?;
    tracing::info!(
        round_id = %round_id,
        checkpoint_id = checkpoint.0,
        calls = calls.len(),
        "tool round started"
    );
    let calls: std::sync::Arc<[ToolCall]> = calls.into();
    let additions = client.additions();
    send(
        client,
        RunEvent::MessagesCommitted(MessagesCommitted {
            additions,
            checkpoint_id: checkpoint,
            tool_round_version: 0,
            cause: CommitCause::ToolRoundStarted {
                round_id: round_id.clone(),
                assistant: Box::new(assistant),
                calls: calls.clone(),
                started_at_ms,
            },
            barrier: CommitBarrier::None,
        }),
    )
    .await?;
    send(
        client,
        RunEvent::ExecuteToolRound {
            round_id: round_id.clone(),
            calls: calls.clone(),
        },
    )
    .await?;

    let mut completed = HashSet::new();
    let mut pending = insertions;
    let mut interruption = None;
    while completed.len() < calls.len() {
        let result = if interruption.is_some() {
            let call = calls
                .iter()
                .find(|call| !completed.contains(&call.call_id))
                .expect("unfinished tool");
            ToolResult {
                call_id: call.call_id.clone(),
                content: "Tool execution was interrupted by a newer user message.".into(),
                is_error: true,
                image: None,
            }
        } else {
            let command = tokio::select! {
                _ = cancellation.cancelled() => return Err(RunOutcome::Cancelled),
                command = client.commands.recv() => command,
            };
            match command {
                Some(RunCommand::ToolResult(result)) if completed.contains(&result.call_id) => {
                    continue
                }
                Some(RunCommand::ToolResult(result)) => result,
                Some(RunCommand::BreakMessages(batch)) => {
                    interruption = Some(batch);
                    continue;
                }
                Some(RunCommand::InsertMessages(batch)) => {
                    pending.push(batch);
                    continue;
                }
                Some(RunCommand::Cancel) => return Err(RunOutcome::Cancelled),
                None => return Err(client_failure()),
            }
        };
        let committed = store
            .commit_tool_result(
                &prepared.conversation_id,
                &prepared.run_id,
                &round_id,
                &result,
            )
            .await
            .map_err(failed)?;
        checkpoint = committed.checkpoint_id;
        completed.insert(result.call_id.clone());
        client.history.extend(committed.messages);
        let (barrier, ready, additions) = if committed.settled {
            let (barrier, ready) = CommitBarrier::before_continue();
            (barrier, Some(ready), client.additions())
        } else {
            (CommitBarrier::None, None, Vec::new())
        };
        send(
            client,
            RunEvent::MessagesCommitted(MessagesCommitted {
                additions,
                checkpoint_id: checkpoint,
                tool_round_version: committed.tool_round_version,
                cause: CommitCause::ToolResult {
                    call_id: result.call_id,
                    interrupted: interruption.is_some(),
                },
                barrier,
            }),
        )
        .await?;
        if let Some(ready) = ready {
            super::engine::wait_for_state_ready(ready, cancellation).await?;
        }
    }
    pending.extend(interruption);
    Ok(
        super::handle::append_batches(store, prepared, client, cancellation, checkpoint, pending)
            .await?
            .0,
    )
}

async fn send(client: &RunPort, event: RunEvent) -> std::result::Result<(), RunOutcome> {
    client
        .events
        .send(event)
        .await
        .map_err(|_| client_failure())
}

fn failed(error: crate::Error) -> RunOutcome {
    RunOutcome::Failed(error.into())
}

fn client_failure() -> RunOutcome {
    RunOutcome::Failed(RunFailure::Client("client event channel closed".into()))
}
