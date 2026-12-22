//! Owns conversation-scoped runtime coordination.

mod output;
mod registry;
mod runtime;

pub(crate) use output::*;
pub use registry::*;
pub(crate) use runtime::*;

use crate::{cursor::protocol::proto::agent::v1 as pb, Error};

#[derive(Debug)]
pub enum RunFinish {
    TurnCompleted,
    Transport(TransportFinish),
}

#[derive(Debug)]
pub enum TransportFinish {
    Success,
    Failed(Error),
    Cancelled,
}

#[derive(Debug)]
pub enum TransportCommand {
    Append {
        seqno: i64,
        message: Box<pb::AgentClientMessage>,
    },
    RunFinished {
        generation: u64,
        finish: RunFinish,
    },
    Disconnect,
}

use crate::{model::RunId, run::CommandResult};

pub use crate::cursor::compile::{CompiledMessages, MessageDelivery};

pub fn target_result(target: Option<&RunId>, current: &RunId) -> Option<CommandResult> {
    target
        .filter(|target| *target != current)
        .map(|_| CommandResult::StaleTarget)
}

use std::collections::{HashSet, VecDeque};

#[derive(Default)]
pub struct PendingMessages {
    queued: VecDeque<CompiledMessages>,
    event_ids: HashSet<String>,
}

impl PendingMessages {
    pub fn push(&mut self, messages: CompiledMessages) -> bool {
        if !self.event_ids.insert(messages.event_id.clone()) {
            return false;
        }
        self.queued.push_back(messages);
        true
    }

    pub fn drain(&mut self) -> impl Iterator<Item = CompiledMessages> + '_ {
        self.event_ids.clear();
        self.queued.drain(..)
    }
}
