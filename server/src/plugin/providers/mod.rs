//! Static registry of the 5 built-in native Rust auth providers and the shared
//! OpenAI Chat / Responses bridge that reuses `crate::provider` directly.
mod codex;
mod dumate;
mod grok;
mod qoder;
mod workbuddy;

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    config::{Hooks, ProviderConfig, ProviderKind},
    model::ModelInvocation,
    provider::{build_with_client, CallRecorder, ModelEvent},
    Error, Result,
};

use super::{
    descriptor::{PluginDefinition, ResourceActionResult, ResourcePresentation},
    state::{PluginStateStore, ResourceDraft, ResourcePatch, ResourceRecord, StoredModel},
};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Debug, Deserialize)]
pub struct ImportFile {
    pub name: String,
    pub content: String,
}

pub struct ImportOutcome {
    pub resources: Vec<ResourceDraft>,
    pub warnings: Vec<String>,
}

pub struct DeviceBegin {
    pub session: Value,
    pub user_code: String,
    pub verification_url: String,
    pub verification_url_complete: Option<String>,
    pub expires_at_ms: i64,
    pub poll_interval_ms: i64,
}

pub enum DevicePoll {
    Pending,
    SlowDown,
    Completed(Vec<ResourceDraft>),
    Denied(Option<String>),
    Failed(String),
}

pub struct AuthCodeBegin {
    pub session: Value,
    pub authorization_url: String,
    pub expires_at_ms: i64,
}

#[allow(dead_code)]
pub struct AuthCodeCompleteInput {
    pub code: String,
    pub redirect_uri: String,
    pub code_verifier: String,
}

pub enum ProviderOutcome {
    Completed {
        patch: Option<ResourcePatch>,
    },
    ResourceError {
        message: String,
        patch: Option<ResourcePatch>,
    },
    RequestError {
        message: String,
        patch: Option<ResourcePatch>,
    },
}

pub struct InvokeInput {
    pub invocation: ModelInvocation,
    pub model: StoredModel,
    pub resource: Option<ResourceRecord>,
    pub state: PluginStateStore,
    pub client: reqwest::Client,
    pub recorder: CallRecorder,
    pub cancellation: CancellationToken,
    pub output: mpsc::Sender<ModelEvent>,
}

/// Unified native Rust interface implemented by each of the 5 built-in auth channels.
pub trait NativePlugin: Send + Sync {
    fn definition(&self) -> &PluginDefinition;

    fn present(&self, resource: &ResourceRecord) -> ResourcePresentation;

    fn refresh<'a>(
        &'a self,
        resource: &'a ResourceRecord,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ResourcePatch>>;

    fn list_models<'a>(
        &'a self,
        resource: Option<&'a ResourceRecord>,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<Vec<StoredModel>>>;

    fn invoke<'a>(&'a self, input: InvokeInput) -> BoxFuture<'a, ProviderOutcome>;

    fn request_url(&self, model: &StoredModel) -> String;

    fn oauth_device_begin<'a>(
        &'a self,
        _method_id: &'a str,
        _client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<DeviceBegin>> {
        Box::pin(async { Err(Error::Config("device OAuth is not supported".into())) })
    }

    fn oauth_device_poll<'a>(
        &'a self,
        _method_id: &'a str,
        _session: &'a Value,
        _client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<DevicePoll>> {
        Box::pin(async { Err(Error::Config("device OAuth is not supported".into())) })
    }

    fn oauth_auth_code_begin<'a>(
        &'a self,
        _method_id: &'a str,
        _redirect_uri: &'a str,
        _state: &'a str,
        _code_challenge: &'a str,
    ) -> BoxFuture<'a, Result<AuthCodeBegin>> {
        Box::pin(async {
            Err(Error::Config(
                "authorization-code OAuth is not supported".into(),
            ))
        })
    }

    fn oauth_auth_code_complete<'a>(
        &'a self,
        _method_id: &'a str,
        _session: &'a Value,
        _input: AuthCodeCompleteInput,
        _client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<Vec<ResourceDraft>>> {
        Box::pin(async {
            Err(Error::Config(
                "authorization-code OAuth is not supported".into(),
            ))
        })
    }

    fn import_files<'a>(
        &'a self,
        _files: Vec<ImportFile>,
        _client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ImportOutcome>> {
        Box::pin(async { Err(Error::Config("credential import is not supported".into())) })
    }

    fn run_action<'a>(
        &'a self,
        _resource: &'a ResourceRecord,
        _action_id: &'a str,
        _input: Value,
        _client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ResourceActionResult>> {
        Box::pin(async { Err(Error::Config("resource action is not supported".into())) })
    }
}

pub(crate) fn all_plugins() -> Vec<Arc<dyn NativePlugin>> {
    vec![
        Arc::new(codex::CodexPlugin::new()),
        Arc::new(grok::GrokPlugin::new()),
        Arc::new(workbuddy::WorkBuddyPlugin::new()),
        Arc::new(dumate::DuMatePlugin::new()),
        Arc::new(qoder::QoderPlugin::new()),
    ]
}

/// Streams through `crate::provider`'s built-in OpenAI Chat or Responses adapter directly.
/// Returns `Ok(())` on normal completion, or `Err((error, emitted_any))` if the stream fails.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_via_builtin(
    kind: ProviderKind,
    url: String,
    api_key: String,
    headers: reqwest::header::HeaderMap,
    hooks: Hooks,
    invocation: ModelInvocation,
    client: reqwest::Client,
    recorder: CallRecorder,
    cancellation: CancellationToken,
    output: &mpsc::Sender<ModelEvent>,
) -> std::result::Result<(), (Error, bool)> {
    let config = ProviderConfig {
        kind,
        request_url: url,
        api_key,
        custom_headers: headers,
        max_output_tokens: invocation.request.model.max_output_tokens,
        request_timeout: Duration::from_secs(60 * 60),
        allowed_body_fields: None,
        hooks,
    };
    let provider = build_with_client(config, client, Some(recorder));
    let mut stream = provider.stream(invocation, cancellation);
    let mut emitted_any = false;
    while let Some(item) = stream.next().await {
        match item {
            Ok(event) => {
                if !matches!(event, ModelEvent::Start { .. }) {
                    emitted_any = true;
                }
                if output.send(event).await.is_err() {
                    return Ok(());
                }
            }
            Err(error) => return Err((error, emitted_any)),
        }
    }
    Ok(())
}

pub(crate) fn header_map(pairs: &[(&str, &str)]) -> Result<reqwest::header::HeaderMap> {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in pairs {
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|e| Error::Config(format!("invalid header name {name}: {e}")))?;
        let value = reqwest::header::HeaderValue::from_str(value)
            .map_err(|e| Error::Config(format!("invalid header value for {name}: {e}")))?;
        map.insert(name, value);
    }
    Ok(map)
}
