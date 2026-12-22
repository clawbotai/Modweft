//! Serializes checkpoint jobs and completes commit barriers.
use tokio::sync::{mpsc, oneshot};

use crate::{
    cursor::{
        checkpoint::PendingSteps, protocol::proto::agent::v1 as pb, transport::TransportHandle,
    },
    run::{CommitCause, MessagesCommitted},
    Error, Result,
};

use super::CheckpointBuilder;

struct CheckpointJob {
    state: MessagesCommitted,
    presentation: PendingSteps,
    context_tokens: Option<u64>,
    ready: Option<oneshot::Sender<Result<Publication>>>,
}

pub(crate) enum Publication {
    Published,
    Final(Box<FinalCheckpoints>),
    Compacted(Box<pb::ConversationStateStructure>),
}

pub(crate) struct FinalCheckpoints {
    pub staged: pb::ConversationStateStructure,
    pub settled: pb::ConversationStateStructure,
}

pub(crate) struct CheckpointWorker {
    jobs: mpsc::Sender<CheckpointJob>,
    pub failures: mpsc::Receiver<Error>,
    task: tokio::task::JoinHandle<()>,
}

impl CheckpointWorker {
    pub fn spawn(mut builder: CheckpointBuilder, handle: TransportHandle, mode: i32) -> Self {
        let (jobs, mut receiver) = mpsc::channel::<CheckpointJob>(32);
        let (failures, failure_receiver) = mpsc::channel(1);
        let task = tokio::spawn(async move {
            let mut messages = Vec::new();
            while let Some(job) = receiver.recv().await {
                let cause = job.state.cause;
                if matches!(cause, CommitCause::Compaction { .. }) {
                    messages.clear();
                }
                messages.extend(job.state.additions);
                builder.record_context_tokens(job.context_tokens);
                let steps = &job.presentation;
                let result: Result<Publication> = async {
                    let checkpoint = match cause {
                        CommitCause::ToolRoundStarted {
                            assistant,
                            calls,
                            started_at_ms,
                            ..
                        } => {
                            builder
                                .staged_tool_round(
                                    &messages,
                                    mode,
                                    &assistant,
                                    &calls,
                                    started_at_ms,
                                    steps,
                                )
                                .await?
                        }
                        CommitCause::FinalTurn => {
                            return Ok(Publication::Final(Box::new(
                                build_final(&mut builder, mode, &messages, steps).await?,
                            )))
                        }
                        CommitCause::Compaction { summary } => {
                            return Ok(Publication::Compacted(Box::new(
                                builder.compacted(&messages, mode, &summary, steps).await?,
                            )))
                        }
                        _ => builder.settled(&messages, mode, steps).await?,
                    };
                    CheckpointBuilder::publish(&handle, checkpoint, 1)?;
                    Ok(Publication::Published)
                }
                .await;
                job.state
                    .barrier
                    .complete(result.as_ref().map(|_| ()).map_err(ToString::to_string));
                if let Some(ready) = job.ready {
                    let _ = ready.send(result);
                } else if let Err(error) = result {
                    let _ = failures.send(error).await;
                    break;
                }
            }
        });
        Self {
            jobs,
            failures: failure_receiver,
            task,
        }
    }

    pub async fn submit(
        &self,
        state: MessagesCommitted,
        presentation: PendingSteps,
        context_tokens: Option<u64>,
    ) -> Result<Publication> {
        // The first request may run concurrently. Keep downstream frames
        // ordered even if the provider fails or starts a tool immediately.
        let wait = !matches!(state.cause, CommitCause::ToolRoundStarted { .. });
        let (sender, receiver) = oneshot::channel();
        self.jobs
            .send(CheckpointJob {
                state,
                presentation,
                context_tokens,
                ready: wait.then_some(sender),
            })
            .await
            .map_err(|_| Error::Protocol("checkpoint worker closed".into()))?;
        if wait {
            receiver
                .await
                .map_err(|_| Error::Protocol("checkpoint worker stopped".into()))?
        } else {
            Ok(Publication::Published)
        }
    }

    pub fn abort(&self) {
        self.task.abort();
    }
}

async fn build_final(
    builder: &mut CheckpointBuilder,
    mode: i32,
    messages: &[crate::model::CanonicalMessage],
    presentation: &PendingSteps,
) -> Result<FinalCheckpoints> {
    let (assistant, stable) = messages
        .split_last()
        .ok_or_else(|| Error::Store("final checkpoint contains no assistant".into()))?;
    let started_at_ms = crate::cursor::tools::runtime::now_ms();
    let staged = builder
        .staged_final(stable, mode, assistant, started_at_ms, presentation)
        .await?;
    let settled = builder
        .settled(messages, mode, &PendingSteps::default())
        .await?;
    Ok(FinalCheckpoints { staged, settled })
}
