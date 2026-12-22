//! Executes one Run across model cycles, Tool rounds, and message commits.
use std::collections::HashSet;
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::{
    model::{
        CanonicalMessage, MessageContent, Origin, PreparedRun, Role, RunAction, ToolRoundAssistant,
        ToolRoundId, Usage,
    },
    provider::Provider,
    store::{ContextUsageAnchor, RunStatus, Store},
};

use super::{
    consume_model_cycle,
    model_cycle::{should_retry, MODEL_RETRY_DELAY},
    CommitBarrier, CommitCause, MessagesCommitted, RunCommand, RunEvent, RunFailure, RunOutcome,
    RunPort,
};

pub struct RunEngine {
    store: Store,
    provider: Arc<dyn Provider>,
}

/// Provider-visible tail appended when the committed history ends with the
/// assistant, which happens when Cursor resumes a turn that had already
/// finished (for example after a cancelled follow-up).
const CONTINUE_MESSAGE_ID: &str = "runtime:continue";
const CONTINUE_INSTRUCTION: &str = "Continue from where you left off.";

impl From<crate::Error> for RunOutcome {
    fn from(error: crate::Error) -> Self {
        Self::Failed(error.into())
    }
}

impl RunEngine {
    pub fn new(store: Store, provider: Arc<dyn Provider>) -> Self {
        Self { store, provider }
    }

    #[tracing::instrument(
        skip_all,
        fields(run_id = %prepared.run_id, conversation_id = %prepared.conversation_id)
    )]
    pub async fn run(
        &self,
        prepared: PreparedRun,
        mut client: RunPort,
        cancellation: CancellationToken,
    ) -> RunOutcome {
        let claimed = match self.store.claim_run(&prepared).await {
            Ok(claimed) => claimed,
            Err(error) => {
                let outcome = RunOutcome::Failed(error.into());
                client.phase.finish();
                let _ = client.events.send(RunEvent::Ended(outcome.clone())).await;
                tracing::info!(outcome = ?outcome, "Run claim failed");
                return outcome;
            }
        };
        let mut usage = None;
        let outcome = self
            .run_claimed(
                &mut usage,
                &prepared,
                claimed.head_checkpoint_id,
                &mut client,
                &cancellation,
            )
            .await
            .err()
            .unwrap_or(RunOutcome::Completed);
        let (status, failure) = match &outcome {
            RunOutcome::Completed => (RunStatus::Completed, None),
            RunOutcome::Cancelled => (RunStatus::Cancelled, None),
            RunOutcome::Failed(failure) => (
                RunStatus::Failed,
                Some((failure.category(), failure_message(failure))),
            ),
        };
        let failure_ref = failure
            .as_ref()
            .map(|(category, summary)| (*category, summary.as_str()));
        if let Err(error) = self
            .store
            .finish_run(&prepared.run_id, status, usage, failure_ref)
            .await
        {
            tracing::error!(run_id = %prepared.run_id, %error, "failed to persist Run outcome");
        }
        client.phase.finish();
        let _ = client.events.send(RunEvent::Ended(outcome.clone())).await;
        tracing::info!(outcome = ?outcome, usage = ?usage, "Run ended");
        outcome
    }

    async fn run_claimed(
        &self,
        usage: &mut Option<Usage>,
        prepared: &PreparedRun,
        mut checkpoint: crate::model::CheckpointId,
        client: &mut RunPort,
        cancellation: &CancellationToken,
    ) -> Result<(), RunOutcome> {
        let mut context_usage_anchor = self
            .store
            .latest_context_usage(prepared.conversation_id.as_str())
            .await?;
        tracing::info!(
            checkpoint_id = checkpoint.0,
            "Run claimed conversation ownership"
        );
        client.history = self.store.load_checkpoint_messages(checkpoint).await?;
        let start = client.history.len();
        for message in &prepared.initial_messages {
            let (next, inserted) = self
                .store
                .append_message_once(
                    &prepared.conversation_id,
                    &prepared.run_id,
                    checkpoint,
                    message,
                )
                .await?;
            checkpoint = next;
            if inserted {
                client.history.push(message.clone());
            }
        }
        if client.history.len() != start {
            let additions = client.additions();
            emit(
                client,
                RunEvent::MessagesCommitted(MessagesCommitted {
                    additions,
                    checkpoint_id: checkpoint,
                    tool_round_version: 0,
                    cause: CommitCause::InitialMessages,
                    barrier: CommitBarrier::None,
                }),
            )
            .await
            .map_err(|_| client_failure())?;
        }
        if let RunAction::Resume {
            pending_tool_round: Some(round),
        } = &prepared.action
        {
            checkpoint = super::tool_round::execute(
                &self.store,
                prepared,
                client,
                cancellation,
                checkpoint,
                super::tool_round::ToolRound {
                    id: ToolRoundId::new(format!("{}:round:resume", prepared.run_id)),
                    assistant: round.assistant.clone(),
                    calls: round.calls.clone(),
                    recovered_started_at_ms: Some(round.started_at_ms),
                },
                Vec::new(),
            )
            .await?;
        }

        // A provider refusal for an over-limit prompt triggers one compaction
        // per run. A second refusal after compacting means the current input
        // itself does not fit, and compacting again would only destroy history.
        let mut overflow_compacted = false;
        'model: loop {
            if cancellation.is_cancelled() {
                return Err(RunOutcome::Cancelled);
            }
            let history = crate::model::project_messages(&client.history)?;
            let compaction_estimate = (prepared.action != RunAction::Compact)
                .then(|| {
                    super::compaction::compaction_estimate(prepared, &history, context_usage_anchor)
                })
                .flatten();
            if let Some(estimated_tokens) = compaction_estimate {
                if emit(
                    client,
                    RunEvent::UsageSnapshot(context_usage_snapshot(estimated_tokens)),
                )
                .await
                .is_err()
                {
                    return Err(client_failure());
                }
                checkpoint = self
                    .auto_compact(prepared, checkpoint, client, cancellation, usage)
                    .await?;
                context_usage_anchor = None;
                continue 'model;
            }
            let provider_call_index = self.store.begin_provider_call(&prepared.run_id).await?;
            tracing::debug!(
                provider_call_index,
                checkpoint_id = checkpoint.0,
                "starting model call"
            );
            let anchored_messages = history.len();
            let mut first = Some(history);
            let mut retries = 0_u32;
            let mut pending_insertions = Vec::new();
            let cycle = 'attempt: loop {
                let call_id = if retries == 0 {
                    format!("{}:{provider_call_index}", prepared.run_id)
                } else {
                    format!("{}:{provider_call_index}:retry-{retries}", prepared.run_id)
                };
                let mut history = match first.take() {
                    Some(history) => history,
                    None => crate::model::project_messages(&client.history)?,
                };
                hydrate_tool_images(&self.store, &mut history).await?;
                let (id, text) = if prepared.action == RunAction::Compact {
                    ("compaction:instruction", super::compaction::INSTRUCTIONS)
                } else {
                    (CONTINUE_MESSAGE_ID, CONTINUE_INSTRUCTION)
                };
                let invocation = crate::model::ModelInvocation {
                    call_id,
                    run_id: prepared.run_id.to_string(),
                    conversation_id: prepared.conversation_id.to_string(),
                    provider_call_index,
                    request: crate::model::ModelRequest {
                        prompt: prepared.prompt.clone(),
                        model: prepared.model.clone(),
                        history: super::model_cycle::user_terminated(history, id, text),
                    },
                };
                let cycle_cancellation = cancellation.child_token();
                let cycle_events = client.events.clone();
                let cycle = consume_model_cycle(
                    self.provider.stream(invocation, cycle_cancellation.clone()),
                    &cycle_events,
                    &cycle_cancellation,
                );
                tokio::pin!(cycle);
                let cycle = loop {
                    tokio::select! {
                        biased;
                        command = client.commands.recv() => {
                            if let Some(RunCommand::InsertMessages(batch))=command{pending_insertions.push(batch);continue;}
                            cycle_cancellation.cancel();
                            let interrupted=cycle.await;
                            if matches!(command,Some(RunCommand::BreakMessages(_))){
                                if let Some(value)=match interrupted{Ok(c)=>c.usage,Err(f)=>f.usage}{
                                    update_context_usage_anchor(&mut context_usage_anchor,value,anchored_messages);
                                    accumulate_usage(usage,value);
                                }
                            }
                            checkpoint=self.interrupt(prepared,client,cancellation,checkpoint,pending_insertions,command).await?;
                            continue 'model;
                        },
                        result = &mut cycle => break result,
                    }
                };
                match cycle {
                    Ok(cycle) => break 'attempt cycle,
                    Err(cycle_failure) => {
                        if let Some(cycle_usage) = cycle_failure.usage {
                            update_context_usage_anchor(
                                &mut context_usage_anchor,
                                cycle_usage,
                                anchored_messages,
                            );
                            accumulate_usage(usage, cycle_usage);
                        }
                        if cancellation.is_cancelled() {
                            let _ = emit(client, RunEvent::CycleInterrupted).await;
                            return Err(RunOutcome::Cancelled);
                        }
                        // The estimate that cleared the compaction check can
                        // still land over the real limit: it trails the
                        // provider's own count by whatever the request adds
                        // after the anchor was taken. The provider is the
                        // authority, so treat its refusal as the trigger the
                        // estimate missed. Without this a conversation that
                        // crosses the line is wedged: every retry rebuilds the
                        // same prompt and gets the same refusal.
                        if !overflow_compacted
                            && prepared.action != RunAction::Compact
                            && matches!(&cycle_failure.failure, RunFailure::Provider(message)
                                if super::compaction::is_context_overflow(message))
                        {
                            tracing::warn!(
                                provider_call_index,
                                checkpoint_id = checkpoint.0,
                                "provider rejected the prompt as over-limit; compacting and retrying"
                            );
                            overflow_compacted = true;
                            checkpoint = super::handle::append_batches(
                                &self.store,
                                prepared,
                                client,
                                cancellation,
                                checkpoint,
                                pending_insertions,
                            )
                            .await?
                            .0;
                            checkpoint = self
                                .auto_compact(prepared, checkpoint, client, cancellation, usage)
                                .await?;
                            context_usage_anchor = None;
                            continue 'model;
                        }
                        if !should_retry(&cycle_failure, retries) {
                            return Err(RunOutcome::Failed(cycle_failure.failure));
                        }
                        retries += 1;
                        let message = failure_message(&cycle_failure.failure);
                        tracing::warn!(
                            provider_call_index,
                            retries,
                            max_retries = super::model_cycle::MAX_MODEL_RETRIES,
                            delay_ms = MODEL_RETRY_DELAY.as_millis() as u64,
                            %message,
                            checkpoint_id = checkpoint.0,
                            "model attempt failed; retrying from current checkpoint"
                        );
                        if emit(
                            client,
                            RunEvent::ModelAttemptFailed {
                                attempt: retries,
                                message,
                            },
                        )
                        .await
                        .is_err()
                        {
                            return Err(client_failure());
                        }

                        let delay = tokio::time::sleep(MODEL_RETRY_DELAY);
                        tokio::pin!(delay);
                        loop {
                            tokio::select! {
                                biased;
                                command = client.commands.recv() => {
                                    if let Some(RunCommand::InsertMessages(batch))=command{pending_insertions.push(batch);continue;}
                                    checkpoint=self.interrupt(prepared,client,cancellation,checkpoint,pending_insertions,command).await?;
                                    continue 'model;
                                }
                                _ = cancellation.cancelled() => {
                                    let _ = emit(client, RunEvent::CycleInterrupted).await;
                                    return Err(RunOutcome::Cancelled);
                                }
                                _ = &mut delay => break,
                            }
                        }
                    }
                }
            };
            if let Some(cycle_usage) = cycle.usage {
                update_context_usage_anchor(
                    &mut context_usage_anchor,
                    cycle_usage,
                    anchored_messages,
                );
                accumulate_usage(usage, cycle_usage);
            }

            let compact = prepared.action == RunAction::Compact;
            if compact || cycle.calls.is_empty() {
                let cause = if compact {
                    if !cycle.calls.is_empty() {
                        return Err(RunOutcome::Failed(RunFailure::Protocol(
                            "compaction model returned tool calls".into(),
                        )));
                    }
                    let summary = cycle.text.trim().to_string();
                    if summary.is_empty() {
                        return Err(RunOutcome::Failed(RunFailure::Protocol(
                            "compaction model returned an empty summary".into(),
                        )));
                    }
                    let replacement = vec![summary_message(
                        format!("summary:{}", prepared.run_id),
                        &summary,
                    )];
                    checkpoint = self
                        .replace_history(prepared, client, checkpoint, replacement)
                        .await?;
                    CommitCause::Compaction { summary }
                } else {
                    let assistant = CanonicalMessage {
                        message_id: format!("{}:assistant:{provider_call_index}", prepared.run_id),
                        role: Role::Assistant,
                        origin: Origin::Assistant,
                        content: MessageContent::Assistant {
                            text: cycle.text,
                            thinking: cycle.reasoning,
                            tool_round_id: None,
                            replay_state: cycle.replay_state,
                            tool_calls: Vec::new(),
                        },
                        runtime_event_id: None,
                    };
                    checkpoint = self
                        .store
                        .append_checkpoint(
                            &prepared.conversation_id,
                            &prepared.run_id,
                            checkpoint,
                            std::slice::from_ref(&assistant),
                        )
                        .await?;
                    client.history.push(assistant);
                    CommitCause::FinalTurn
                };
                let (next, inserted) = super::handle::append_batches(
                    &self.store,
                    prepared,
                    client,
                    cancellation,
                    checkpoint,
                    pending_insertions,
                )
                .await?;
                checkpoint = next;
                if !compact && inserted {
                    continue 'model;
                }
                client.phase.begin_finalizing();
                let closing = super::handle::drain_accepted(client)?;
                if !closing.is_empty() {
                    checkpoint = super::handle::append_batches(
                        &self.store,
                        prepared,
                        client,
                        cancellation,
                        checkpoint,
                        closing,
                    )
                    .await?
                    .0;
                    if !compact {
                        client.phase.resume_running();
                        continue 'model;
                    }
                }
                return publish_commit(client, checkpoint, cause, cancellation).await;
            }

            let round_id =
                ToolRoundId::new(format!("{}:round:{provider_call_index}", prepared.run_id));
            checkpoint = super::tool_round::execute(
                &self.store,
                prepared,
                client,
                cancellation,
                checkpoint,
                super::tool_round::ToolRound {
                    id: round_id,
                    assistant: ToolRoundAssistant {
                        text: cycle.text,
                        thinking: cycle.reasoning,
                        model_call_id: cycle.model_call_id,
                        replay_state: cycle.replay_state,
                    },
                    calls: cycle.calls,
                    recovered_started_at_ms: None,
                },
                pending_insertions,
            )
            .await?;
        }
    }

    async fn interrupt(
        &self,
        prepared: &PreparedRun,
        client: &mut RunPort,
        cancellation: &CancellationToken,
        checkpoint: crate::model::CheckpointId,
        mut pending: Vec<super::MessageBatch>,
        command: Option<RunCommand>,
    ) -> Result<crate::model::CheckpointId, RunOutcome> {
        emit(client, RunEvent::CycleInterrupted)
            .await
            .map_err(|_| client_failure())?;
        match command {
            Some(RunCommand::BreakMessages(batch)) => pending.push(batch),
            Some(RunCommand::Cancel) => return Err(RunOutcome::Cancelled),
            Some(RunCommand::ToolResult(_)) => {
                return Err(RunOutcome::Failed(RunFailure::Protocol(
                    "received a tool result while the model was running".into(),
                )))
            }
            Some(RunCommand::InsertMessages(_)) => {
                unreachable!("insertions do not interrupt the cycle")
            }
            None => return Err(client_failure()),
        }
        Ok(super::handle::append_batches(
            &self.store,
            prepared,
            client,
            cancellation,
            checkpoint,
            pending,
        )
        .await?
        .0)
    }

    async fn replace_history(
        &self,
        prepared: &PreparedRun,
        client: &mut RunPort,
        checkpoint: crate::model::CheckpointId,
        replacement: Vec<CanonicalMessage>,
    ) -> Result<crate::model::CheckpointId, RunOutcome> {
        let next = self
            .store
            .replace_checkpoint(
                &prepared.conversation_id,
                &prepared.run_id,
                checkpoint,
                &replacement,
            )
            .await?;
        client.replace_history(replacement);
        Ok(next)
    }

    async fn auto_compact(
        &self,
        prepared: &PreparedRun,
        checkpoint: crate::model::CheckpointId,
        client: &mut RunPort,
        cancellation: &CancellationToken,
        usage: &mut Option<Usage>,
    ) -> Result<crate::model::CheckpointId, RunOutcome> {
        let messages = &client.history;
        let current_ids = prepared
            .initial_messages
            .iter()
            .map(|message| message.message_id.as_str())
            .collect::<HashSet<_>>();
        let (compactable, retained_request_context) =
            super::compaction::partition(messages, &current_ids);
        if compactable.is_empty() {
            let projected = crate::model::project_messages(messages)
                .map_err(|error| RunOutcome::Failed(error.into()))?;
            let message = super::compaction::validate_compacted(prepared, &projected)
                .err()
                .unwrap_or_else(|| {
                    "context overflow after compaction: no conversation history can be compacted"
                        .into()
                });
            return Err(RunOutcome::Failed(RunFailure::Protocol(message)));
        }

        emit(client, RunEvent::AutoCompactionStarted)
            .await
            .map_err(|_| client_failure())?;
        let provider_call_index = self
            .store
            .begin_provider_call(&prepared.run_id)
            .await
            .map_err(|error| RunOutcome::Failed(error.into()))?;
        let history = crate::model::project_messages(&compactable)
            .map(|history| {
                super::compaction::compaction_history(history, prepared.model.context_window_tokens)
            })
            .map_err(|error| RunOutcome::Failed(error.into()))?;
        let mut model = prepared.model.clone();
        model.max_output_tokens = Some(super::compaction::OUTPUT_TOKENS);
        model.reasoning.enabled = false;
        model.reasoning.effort = None;
        let invocation = crate::model::ModelInvocation {
            call_id: format!("{}:{provider_call_index}", prepared.run_id),
            run_id: prepared.run_id.to_string(),
            conversation_id: prepared.conversation_id.to_string(),
            provider_call_index,
            request: crate::model::ModelRequest {
                prompt: crate::model::PromptSpec {
                    instructions: super::compaction::INSTRUCTIONS.into(),
                    tools: Vec::new(),
                },
                model,
                history,
            },
        };
        let cycle_cancellation = cancellation.child_token();
        let (silent_events, mut discarded_events) = tokio::sync::mpsc::channel(256);
        let drain = tokio::spawn(async move { while discarded_events.recv().await.is_some() {} });
        let mut pending_insertions = Vec::new();
        let mut break_messages = None;
        let cycle = {
            let cycle = consume_model_cycle(
                self.provider.stream(invocation, cycle_cancellation.clone()),
                &silent_events,
                &cycle_cancellation,
            );
            tokio::pin!(cycle);
            loop {
                tokio::select! {
                    biased;
                    command = client.commands.recv() => match command {
                        Some(RunCommand::InsertMessages(insertion)) => {
                            pending_insertions.push(insertion);
                        }
                        Some(RunCommand::BreakMessages(messages)) => {
                            cycle_cancellation.cancel();
                            break_messages = Some(messages);
                            break cycle.await;
                        }
                        Some(RunCommand::Cancel) => {
                            cycle_cancellation.cancel();
                            let _ = cycle.await;
                            return Err(RunOutcome::Cancelled);
                        }
                        Some(RunCommand::ToolResult(_)) => {
                            cycle_cancellation.cancel();
                            let _ = cycle.await;
                            return Err(RunOutcome::Failed(RunFailure::Protocol(
                                "received a tool result while automatic compaction was running".into(),
                            )));
                        }
                        None => {
                            cycle_cancellation.cancel();
                            let _ = cycle.await;
                            return Err(client_failure());
                        }
                    },
                    result = &mut cycle => break result,
                }
            }
        };
        drop(silent_events);
        let _ = drain.await;
        let (summary, compaction_usage) = match (break_messages.is_some(), cycle) {
            (true, Ok(cycle)) => (
                super::compaction::fallback_summary(&compactable),
                cycle.usage,
            ),
            (true, Err(failure)) => (
                super::compaction::fallback_summary(&compactable),
                failure.usage,
            ),
            (false, Ok(cycle)) if cycle.calls.is_empty() && !cycle.text.trim().is_empty() => {
                (cycle.text.trim().to_string(), cycle.usage)
            }
            (false, Ok(cycle)) => {
                tracing::warn!("automatic compaction returned no usable summary; using fallback");
                (
                    super::compaction::fallback_summary(&compactable),
                    cycle.usage,
                )
            }
            (false, Err(failure)) => {
                tracing::warn!(error = ?failure.failure, "automatic compaction model failed; using fallback");
                (
                    super::compaction::fallback_summary(&compactable),
                    failure.usage,
                )
            }
        };
        let event_id = format!("summary:auto:{}:{provider_call_index}", prepared.run_id);
        let mut replacement = retained_request_context.into_iter().collect::<Vec<_>>();
        replacement.push(summary_message(event_id, &summary));
        replacement.extend(prepared.initial_messages.iter().cloned());
        let projected_replacement = crate::model::project_messages(&replacement)
            .map_err(|error| RunOutcome::Failed(error.into()))?;
        super::compaction::validate_compacted(prepared, &projected_replacement)
            .map_err(|message| RunOutcome::Failed(RunFailure::Protocol(message)))?;
        let checkpoint = self
            .replace_history(prepared, client, checkpoint, replacement)
            .await?;
        publish_commit(
            client,
            checkpoint,
            CommitCause::Compaction { summary },
            cancellation,
        )
        .await?;
        emit(client, RunEvent::AutoCompactionCompleted)
            .await
            .map_err(|_| client_failure())?;
        emit(client, RunEvent::UsageSnapshot(context_usage_snapshot(0)))
            .await
            .map_err(|_| client_failure())?;
        pending_insertions.extend(break_messages);
        let next = super::handle::append_batches(
            &self.store,
            prepared,
            client,
            cancellation,
            checkpoint,
            pending_insertions,
        )
        .await?
        .0;
        if let Some(value) = compaction_usage {
            accumulate_usage(usage, value);
        }
        Ok(next)
    }
}

fn summary_message(event_id: String, summary: &str) -> CanonicalMessage {
    CanonicalMessage {
        message_id: format!("runtime:{event_id}"),
        role: Role::User,
        origin: Origin::Runtime,
        content: MessageContent::Parts {
            parts: vec![crate::model::ContentPart::Text {
                text: format!("<conversation_summary>\n{summary}\n</conversation_summary>"),
            }],
        },
        runtime_event_id: Some(event_id),
    }
}

async fn publish_commit(
    client: &mut RunPort,
    checkpoint_id: crate::model::CheckpointId,
    cause: CommitCause,
    cancellation: &CancellationToken,
) -> Result<(), RunOutcome> {
    let (barrier, ready) = CommitBarrier::before_continue();
    let additions = client.additions();
    emit(
        client,
        RunEvent::MessagesCommitted(MessagesCommitted {
            additions,
            checkpoint_id,
            tool_round_version: 0,
            cause,
            barrier,
        }),
    )
    .await
    .map_err(|_| client_failure())?;
    wait_for_state_ready(ready, cancellation).await
}

async fn hydrate_tool_images(
    store: &Store,
    messages: &mut [crate::model::ProjectedMessage],
) -> crate::Result<()> {
    use crate::{
        model::{ContentPart, ProjectedContent},
        store::BlobId,
        Error,
    };

    for message in messages {
        let ProjectedContent::ToolResult(result) = &mut message.content else {
            continue;
        };
        let Some(image) = &result.image else {
            continue;
        };
        let id = BlobId::from_base64(&image.blob_id)?;
        let data = store.get_blob(&id).await?.ok_or_else(|| {
            Error::Protocol(format!("Read image Blob is missing: {}", image.blob_id))
        })?;
        result.provider_parts = vec![
            ContentPart::Text {
                text: result.content.clone(),
            },
            ContentPart::Image {
                mime_type: image.mime_type.clone(),
                data,
            },
        ];
    }
    Ok(())
}

fn context_usage_snapshot(tokens: u64) -> Usage {
    Usage {
        input_tokens: Some(tokens),
        context_input_tokens: Some(tokens),
        output_tokens: Some(0),
        total_tokens: Some(tokens),
        cache_read_tokens: Some(0),
        cache_write_tokens: Some(0),
        reasoning_tokens: Some(0),
    }
}

fn update_context_usage_anchor(
    anchor: &mut Option<ContextUsageAnchor>,
    usage: Usage,
    message_count: usize,
) {
    if let Some(context_input_tokens) = usage.context_input_tokens {
        *anchor = Some(ContextUsageAnchor {
            context_input_tokens,
            message_count,
        });
    }
}

fn accumulate_usage(total: &mut Option<Usage>, usage: Usage) {
    match total {
        Some(total) => *total += usage,
        None => *total = Some(usage),
    }
}

pub(super) async fn wait_for_state_ready(
    ready: tokio::sync::oneshot::Receiver<std::result::Result<(), String>>,
    cancellation: &CancellationToken,
) -> std::result::Result<(), RunOutcome> {
    let result = tokio::select! {
        biased;
        result = ready => result,
        _ = cancellation.cancelled() => return Err(RunOutcome::Cancelled),
    };
    match result {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(RunOutcome::Failed(RunFailure::Client(error))),
        Err(_) => Err(client_failure()),
    }
}

pub(super) async fn emit(client: &RunPort, event: RunEvent) -> Result<(), ()> {
    client.events.send(event).await.map_err(|_| ())
}

pub(super) fn client_failure() -> RunOutcome {
    RunOutcome::Failed(RunFailure::Client("client event channel closed".into()))
}

fn failure_message(failure: &RunFailure) -> String {
    match failure {
        RunFailure::Protocol(message)
        | RunFailure::Provider(message)
        | RunFailure::Store(message)
        | RunFailure::Client(message) => message.clone(),
    }
}
