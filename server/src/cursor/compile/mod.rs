//! Compiles Cursor requests and actions into provider-independent Run inputs.

mod break_messages;
mod context;
mod run;

pub(crate) use break_messages::{compile_injection, compile_user_message_action, RuntimeAction};
pub use run::*;

use crate::model::{CanonicalMessage, RunId};
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessageDelivery {
    Ignore,
    InsertMessages,
    BreakMessages,
}

#[derive(Clone, Debug)]
pub struct CompiledMessages {
    pub event_id: String,
    pub target_run_id: Option<RunId>,
    pub messages: Vec<CanonicalMessage>,
    pub delivery: MessageDelivery,
}
