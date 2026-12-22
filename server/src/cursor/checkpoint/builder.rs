//! Coordinates construction of a complete Cursor checkpoint.
use std::collections::HashSet;

use prost::Message;

use crate::{
    cursor::{
        checkpoint::{messages, PendingSteps},
        protocol::proto::agent::v1 as pb,
        services::blob_sync::BlobSynchronizer,
        transport::TransportHandle,
    },
    model::{CanonicalMessage, PromptSpec, ToolCall, ToolRoundAssistant},
    store::Store,
    Result,
};

use super::{derived, turns::TurnFrontier};
use crate::{
    model::{estimate_context_tokens, project_messages},
    store::{BlobEdge, BlobId},
    Error,
};

#[derive(Clone)]
pub struct CheckpointBuilder {
    pub(super) store: Store,
    pub(super) sync: BlobSynchronizer,
    pub(super) parent_tool_call_id: Option<String>,
    pub(super) base: pb::ConversationStateStructure,
    pub(super) model: String,
    pub(super) max_context_tokens: Option<u64>,
    pub(super) prompt: std::sync::Arc<PromptSpec>,
    pub(super) allowed_tools: Vec<String>,
    pub(super) dynamic_tools: HashSet<String>,
    pub(super) turn_user: Option<pb::UserMessage>,
    pub(super) usage: crate::cursor::services::usage::UsageCache,
    pub(super) derived_len: usize,
    pub(super) step_state: pb::CommunicateUpdateTurnState,
    pub(super) roots: Option<RootFrontier>,
    pub(super) turn: Option<TurnFrontier>,
    pub(super) turns_initialized: bool,
}

impl CheckpointBuilder {
    pub fn new(
        store: Store,
        sync: BlobSynchronizer,
        parent_tool_call_id: Option<String>,
        base: Option<pb::ConversationStateStructure>,
    ) -> Self {
        Self {
            store,
            sync,
            parent_tool_call_id,
            base: base.unwrap_or_default(),
            model: String::new(),
            max_context_tokens: None,
            prompt: std::sync::Arc::new(PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            }),
            allowed_tools: Vec::new(),
            dynamic_tools: HashSet::new(),
            turn_user: None,
            usage: Default::default(),
            derived_len: 0,
            step_state: Default::default(),
            roots: None,
            turn: None,
            turns_initialized: false,
        }
    }

    pub fn configure(
        &mut self,
        model: String,
        max_context_tokens: Option<u64>,
        prompt: std::sync::Arc<PromptSpec>,
        dynamic_tools: HashSet<String>,
        turn_user: Option<pb::UserMessage>,
    ) {
        self.model = model;
        self.max_context_tokens = max_context_tokens;
        self.allowed_tools = prompt.tools.iter().map(|tool| tool.name.clone()).collect();
        self.prompt = prompt;
        self.dynamic_tools = dynamic_tools;
        self.turn_user = turn_user;
    }

    pub(crate) fn record_context_tokens(&mut self, used_tokens: Option<u64>) {
        let previous = self
            .base
            .token_details
            .as_ref()
            .map(|details| details.max_tokens as u64);
        let max_tokens = context_limit(self.max_context_tokens, previous);
        let Some(max_tokens) = max_tokens else {
            return;
        };
        let details = self.base.token_details.get_or_insert_with(Default::default);
        if let Some(used_tokens) = used_tokens {
            details.used_tokens = used_tokens.min(u32::MAX as u64) as u32;
        }
        details.max_tokens = max_tokens.min(u32::MAX as u64) as u32;
        details.prompt_context_usage_tree = None;
        details.prompt_context_usage_snapshot_blob_id = None;
    }

    pub async fn settled(
        &mut self,
        messages: &[CanonicalMessage],
        mode: i32,
        presentation: &PendingSteps,
    ) -> Result<pb::ConversationStateStructure> {
        self.build_state(messages, mode, Vec::new(), presentation)
            .await
    }

    pub async fn staged_tool_round(
        &mut self,
        stable_messages: &[CanonicalMessage],
        mode: i32,
        assistant: &ToolRoundAssistant,
        calls: &[ToolCall],
        started_at_ms: u64,
        presentation: &PendingSteps,
    ) -> Result<pb::ConversationStateStructure> {
        let pending = messages::staged_tool_round(
            assistant,
            calls,
            &self.model,
            &self.allowed_tools,
            &self.dynamic_tools,
            started_at_ms,
        )?;
        self.build_state(stable_messages, mode, vec![pending], presentation)
            .await
    }

    pub async fn staged_final(
        &mut self,
        stable_messages: &[CanonicalMessage],
        mode: i32,
        assistant: &CanonicalMessage,
        started_at_ms: u64,
        presentation: &PendingSteps,
    ) -> Result<pb::ConversationStateStructure> {
        let pending = messages::staged_final(
            assistant,
            &self.model,
            &self.allowed_tools,
            &self.dynamic_tools,
            started_at_ms,
        )?;
        self.build_state(stable_messages, mode, vec![pending], presentation)
            .await
    }

    async fn build_state(
        &mut self,
        messages: &[CanonicalMessage],
        mode: i32,
        pending_tool_calls: Vec<String>,
        presentation: &PendingSteps,
    ) -> Result<pb::ConversationStateStructure> {
        self.record_background_subagents(presentation);
        self.project_roots(messages).await?;
        let turn_ids = self.project_turns(mode, presentation).await?;
        let tail = &messages[self.derived_len..];
        let (todo_ids, plan_id) = self.build_derived_state(tail).await?;
        self.derived_len = messages.len();
        self.base.todos = todo_ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        self.base.plan = plan_id.as_ref().map(|id| id.as_bytes().to_vec());
        let communicate_update_states_by_parent_tool_call_id = self
            .parent_tool_call_id
            .as_ref()
            .and_then(|parent| {
                derived::update_current_step_state(tail, &mut self.step_state)
                    .map(|state| (parent.clone(), state))
            })
            .into_iter()
            .collect();

        for path in &presentation.read_paths {
            if !self.base.read_paths.contains(path) {
                self.base.read_paths.push(path.clone());
            }
        }
        let mut checkpoint = self.base.clone();
        checkpoint.root_prompt_messages_json = self
            .roots
            .as_ref()
            .unwrap()
            .ids
            .iter()
            .map(|id| id.as_bytes().to_vec())
            .collect();
        checkpoint.turns = turn_ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        checkpoint.pending_tool_calls = pending_tool_calls;
        checkpoint.mode = Some(mode);
        checkpoint.communicate_update_states_by_parent_tool_call_id =
            communicate_update_states_by_parent_tool_call_id;
        if let Some(details) = checkpoint.token_details.as_mut() {
            details.breakdown = Some(self.usage.breakdown(
                details.used_tokens,
                details.max_tokens,
                details.breakdown.as_ref(),
                (&self.prompt.instructions, &self.prompt.tools),
                &self.dynamic_tools,
                messages,
            )?);
        }
        Ok(checkpoint)
    }

    fn record_background_subagents(&mut self, presentation: &PendingSteps) {
        for step in &presentation.steps {
            let Some(pb::conversation_step::Message::ToolCall(call)) = step.message.as_ref() else {
                continue;
            };
            let Some(pb::tool_call::Tool::TaskToolCall(task)) = call.tool.as_ref() else {
                continue;
            };
            let (Some(args), Some(result)) = (task.args.as_ref(), task.result.as_ref()) else {
                continue;
            };
            let Some(pb::task_result::Result::Success(success)) = result.result.as_ref() else {
                continue;
            };
            if !success.is_background {
                continue;
            }
            let Some(agent_id) = success.agent_id.as_ref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let Some(tool_call_id) = call.tool_call_id.as_ref().filter(|id| !id.is_empty()) else {
                continue;
            };
            let started_at_ms = call
                .started_at_ms
                .unwrap_or_else(crate::cursor::tools::runtime::now_ms);
            let last_used_timestamp_ms = call.completed_at_ms.unwrap_or(started_at_ms);
            self.base
                .subagent_states
                .entry(agent_id.clone())
                .and_modify(|state| state.last_used_timestamp_ms = last_used_timestamp_ms)
                .or_insert_with(|| pb::SubagentPersistedState {
                    conversation_state: None,
                    created_timestamp_ms: started_at_ms,
                    last_used_timestamp_ms,
                    subagent_type: args.subagent_type.clone(),
                    model_id: args.model.clone(),
                    environment: args.environment,
                    cloud_subagent: None,
                    first_class_bc_id: None,
                    cloud_requested_environment_build_id: None,
                    machine: args.machine.clone(),
                });
            self.base.subagent_runs_by_parent_tool_call_id.insert(
                tool_call_id.clone(),
                pb::SubagentRunState {
                    parent_tool_call_id: tool_call_id.clone(),
                    subagent_id: Some(agent_id.clone()),
                    environment: args.environment,
                    status: pb::SubagentRunStatus::Backgrounded as i32,
                    title: Some(args.description.clone()),
                    detail: success.result_suffix.clone(),
                    transcript_path: success.transcript_path.clone(),
                    output_path: None,
                    completed_timestamp_ms: None,
                    completion_reason: None,
                },
            );
        }
    }

    pub(crate) fn publish(
        handle: &TransportHandle,
        checkpoint: pb::ConversationStateStructure,
        repeats: usize,
    ) -> Result<()> {
        let trace = handle.trace().map(|recorder| {
            (
                recorder,
                checkpoint.encode_to_vec(),
                checkpoint.root_prompt_messages_json.len(),
                checkpoint.turns.len(),
                checkpoint.pending_tool_calls.len(),
            )
        });
        let frame = crate::cursor::protocol::connect::encode_message(&pb::AgentServerMessage {
            ttft_breakdown: None,
            message: Some(
                pb::agent_server_message::Message::ConversationCheckpointUpdate(checkpoint),
            ),
        })?;
        for _ in 0..repeats {
            let sent = handle.emit_frame(frame.clone());
            if let Some((recorder, data, roots, turns, pending)) = &trace {
                recorder.artifact("checkpoint","byok_server",data,serde_json::json!({
                    "root_message_count":roots,"turn_count":turns,"pending_tool_call_count":pending,
                    "emit_status":if sent{"sent"}else{"error"}
                }));
            }
            if !sent {
                return Err(Error::RunNotFound(handle.request_id().into()));
            }
        }
        Ok(())
    }
}

fn context_limit(selected: Option<u64>, previous: Option<u64>) -> Option<u64> {
    selected.or(previous.filter(|tokens| *tokens != 0))
}

#[derive(Clone)]
pub(super) struct RootFrontier {
    pub(super) ids: Vec<BlobId>,
    pub(super) committed_len: usize,
}

impl CheckpointBuilder {
    pub(super) async fn project_roots(&mut self, messages: &[CanonicalMessage]) -> Result<()> {
        let first = self.roots.is_none();
        let roots = self.roots.get_or_insert_with(|| RootFrontier {
            ids: Vec::new(),
            committed_len: 0,
        });
        let tail = messages
            .get(roots.committed_len..)
            .ok_or_else(|| Error::Protocol("Cursor stable history shrank".into()))?;
        let instructions = if first { &self.prompt.instructions } else { "" };
        let wire = messages::stable_messages(instructions, tail, &self.model)?;
        if first {
            roots.ids = self
                .base
                .root_prompt_messages_json
                .iter()
                .map(|id| BlobId::from_bytes(id))
                .collect::<Result<_>>()?;
            if roots.ids.len() > wire.len() {
                return Err(Error::Protocol(format!(
                    "Cursor stable history shrank from {} to {} roots",
                    roots.ids.len(),
                    wire.len()
                )));
            }
            if let (Some(current), Some(system)) = (roots.ids.first_mut(), wire.first()) {
                if *current != BlobId::digest(system) {
                    *current = self.sync.persist(system, &[]).await?;
                }
            }
        }
        let skip = if first { roots.ids.len() } else { 0 };
        for message in &wire[skip..] {
            roots.ids.push(self.sync.persist(message, &[]).await?);
        }
        roots.committed_len = messages.len();
        Ok(())
    }

    pub(super) async fn replace_roots(
        &mut self,
        messages: &[CanonicalMessage],
    ) -> Result<Vec<BlobId>> {
        let wire_messages =
            messages::stable_messages(&self.prompt.instructions, messages, &self.model)?;
        let previous_system = match &self.roots {
            Some(roots) => roots.ids.first().cloned(),
            None => self
                .base
                .root_prompt_messages_json
                .first()
                .map(|id| BlobId::from_bytes(id))
                .transpose()?,
        };
        let mut ids = Vec::with_capacity(wire_messages.len());
        for (index, message) in wire_messages.iter().enumerate() {
            if index == 0
                && previous_system
                    .as_ref()
                    .is_some_and(|id| *id == BlobId::digest(message))
            {
                ids.push(previous_system.clone().expect("checked system root"));
            } else {
                ids.push(self.sync.persist(message, &[]).await?);
            }
        }
        self.roots = Some(RootFrontier {
            committed_len: messages.len(),
            ids: ids.clone(),
        });
        Ok(ids)
    }
}

impl CheckpointBuilder {
    pub async fn compacted(
        &mut self,
        messages: &[CanonicalMessage],
        mode: i32,
        summary: &str,
        presentation: &PendingSteps,
    ) -> Result<pb::ConversationStateStructure> {
        self.usage = Default::default();
        self.derived_len = 0;
        self.step_state = Default::default();
        let summarized = self
            .base
            .root_prompt_messages_json
            .iter()
            .skip(1)
            .map(|id| BlobId::from_bytes(id))
            .collect::<Result<Vec<_>>>()?;
        let root_ids = self.replace_roots(messages).await?;
        let summary_message = root_ids
            .last()
            .filter(|_| root_ids.len() >= 2)
            .ok_or_else(|| Error::Protocol("compaction produced no summary root".into()))?
            .clone();

        let summary_id = self
            .sync
            .persist(
                &pb::ConversationSummary {
                    summary: summary.into(),
                }
                .encode_to_vec(),
                &[],
            )
            .await?;
        let archive = pb::ConversationSummaryArchive {
            summarized_messages: summarized.iter().map(|id| id.as_bytes().to_vec()).collect(),
            summary: summary.into(),
            window_tail: 0,
            summary_message: summary_message.as_bytes().to_vec(),
        };
        let mut edges = summarized
            .iter()
            .enumerate()
            .map(|(index, child)| BlobEdge {
                child: child.clone(),
                field_name: format!("summarized_messages[{index}]"),
            })
            .collect::<Vec<_>>();
        edges.push(BlobEdge {
            child: summary_message,
            field_name: "summary_message".into(),
        });
        let archive_id = self.sync.persist(&archive.encode_to_vec(), &edges).await?;
        let turn_ids = self.project_turns(mode, presentation).await?;

        for path in &presentation.read_paths {
            if !self.base.read_paths.contains(path) {
                self.base.read_paths.push(path.clone());
            }
        }
        self.base.root_prompt_messages_json =
            root_ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        self.base.turns = turn_ids.iter().map(|id| id.as_bytes().to_vec()).collect();
        self.base.pending_tool_calls.clear();
        self.base.mode = Some(mode);
        self.base.summary = Some(summary_id.as_bytes().to_vec());
        self.base.summary_archive = Some(archive_id.as_bytes().to_vec());
        if !self
            .base
            .summary_archives
            .contains(&archive_id.as_bytes().to_vec())
        {
            self.base
                .summary_archives
                .push(archive_id.as_bytes().to_vec());
        }
        self.base.self_summary_count = self.base.self_summary_count.saturating_add(1);
        let projected = project_messages(messages)?;
        self.record_context_tokens(Some(estimate_context_tokens(&self.prompt, &projected)));
        if let Some(details) = self.base.token_details.as_mut() {
            details.breakdown = Some(self.usage.breakdown(
                details.used_tokens,
                details.max_tokens,
                details.breakdown.as_ref(),
                (&self.prompt.instructions, &self.prompt.tools),
                &self.dynamic_tools,
                messages,
            )?);
        }
        Ok(self.base.clone())
    }
}

impl CheckpointBuilder {
    pub async fn import_prefetched(&self, blobs: &[pb::PreFetchedBlob]) -> Result<()> {
        let batch = blobs
            .iter()
            .map(|blob| Ok((BlobId::from_bytes(&blob.id)?, blob.value.as_slice())))
            .collect::<Result<Vec<_>>>()?;
        self.store.put_blobs(&batch).await
    }

    pub async fn hydrate_messages(
        &self,
        state: Option<&pb::ConversationStateStructure>,
    ) -> Result<Vec<CanonicalMessage>> {
        let mut messages = Vec::new();
        let Some(state) = state else {
            return Ok(messages);
        };
        for (ordinal, raw_id) in state.root_prompt_messages_json.iter().enumerate() {
            let id = BlobId::from_bytes(raw_id)?;
            let Some(data) = self.sync.get(&id).await? else {
                return Err(Error::Protocol(format!(
                    "missing message Blob {}",
                    id.to_base64()
                )));
            };
            messages.push(messages::decode(
                &data,
                format!("cursor-root:{}:{ordinal}", id.to_base64()),
            )?);
        }
        Ok(messages)
    }
}
