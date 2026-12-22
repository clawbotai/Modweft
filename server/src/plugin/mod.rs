//! Native Rust auth-provider registry, SQLite state cache, OAuth loopback
//! callback server, and macOS local credential importers.
mod common;
mod descriptor;
mod local_import;
mod oauth_callback;
mod providers;
mod registry;
mod state;

pub use descriptor::{
    PluginDescriptor, PluginModelDescriptor, ResourceActionResponse, ADAPTER_ID_PREFIX,
};
pub use registry::{
    ImportResponse, OAuthBeginResponse, OAuthPollResponse, PluginInvocationPlan, PluginRegistry,
};
pub use state::ModelReasoningCapabilities;
