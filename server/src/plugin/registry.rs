//! Coordinates the 6 native Rust auth providers: discovery, OAuth sessions,
//! credential import/export, model catalog sync, and zero-IPC streaming inference.
use std::{collections::HashMap, sync::Arc};

use async_stream::try_stream;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

use crate::{
    model::ModelInvocation,
    network::NetworkClients,
    provider::{CallRecorder, ModelEvent, ProviderStream},
    store::Store,
    Error, Result,
};

use super::{
    descriptor::{
        parse_model_id, PluginDefinition, PluginDescriptor, PluginModelDescriptor,
        PluginProviderDescriptor, PluginResourceDescriptor, PluginResourceView, ProviderDefinition,
        ResourceActionResponse, ResourceDefinition, OAUTH2_ADD_METHOD,
        OAUTH2_AUTHORIZATION_CODE_ADD_METHOD,
    },
    local_import, oauth_callback,
    providers::{
        all_plugins, AuthCodeCompleteInput, DevicePoll, ImportFile, InvokeInput, NativePlugin,
        ProviderOutcome,
    },
    state::{now_ms, PluginStateStore, ResourceRecord, StoredModel, REFRESH_LOCKS},
};

const DEFAULT_CALLBACK_PATH: &str = "/oauth/callback";
const AUTH_CODE_POLL_INTERVAL_MS: i64 = 1_000;
const MAX_POLL_INTERVAL_MS: i64 = 30_000;

#[derive(Clone)]
pub struct PluginRegistry {
    inner: Arc<RegistryInner>,
}

struct RegistryInner {
    plugins: Vec<Arc<dyn NativePlugin>>,
    state: PluginStateStore,
    clients: NetworkClients,
    oauth_sessions: Mutex<HashMap<String, OAuthSession>>,
}

struct OAuthSession {
    plugin_id: String,
    resource_type: String,
    method_id: String,
    expires_at_ms: i64,
    poll_interval_ms: i64,
    kind: OAuthSessionKind,
}

enum OAuthSessionKind {
    DeviceCode {
        plugin_session: Value,
    },
    AuthorizationCode {
        plugin_session: Value,
        code_verifier: String,
        callback: Option<oauth_callback::CallbackHandle>,
        in_flight: bool,
        outcome: Option<OAuthPollResponse>,
    },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthBeginResponse {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    pub verification_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_url_complete: Option<String>,
    pub expires_at_ms: i64,
    pub poll_interval_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum OAuthPollResponse {
    #[serde(rename_all = "camelCase")]
    Pending { poll_interval_ms: i64 },
    #[serde(rename_all = "camelCase")]
    Completed {
        added: usize,
        updated: usize,
        model_sync_error: Option<String>,
    },
    #[serde(rename_all = "camelCase")]
    Denied { message: Option<String> },
    #[serde(rename_all = "camelCase")]
    Failed { message: String },
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResponse {
    pub added: usize,
    pub updated: usize,
    pub warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_sync_error: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PluginInvocationPlan {
    pub model: PluginModelDescriptor,
    pub request_url: String,
}

impl PluginRegistry {
    pub fn managed(store: Store, clients: NetworkClients) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(RegistryInner {
                plugins: all_plugins(),
                state: PluginStateStore::new(store),
                clients,
                oauth_sessions: Mutex::new(HashMap::new()),
            }),
        })
    }

    fn plugin(&self, plugin_id: &str) -> Result<Arc<dyn NativePlugin>> {
        self.inner
            .plugins
            .iter()
            .find(|p| p.definition().id == plugin_id)
            .cloned()
            .ok_or_else(|| Error::RunNotFound(format!("plugin {plugin_id}")))
    }

    pub async fn plugins(&self) -> Vec<PluginDescriptor> {
        let mut out = Vec::with_capacity(self.inner.plugins.len());
        for plugin in &self.inner.plugins {
            let def = plugin.definition();
            let mut resources = Vec::with_capacity(def.resources.len());
            let mut counts: HashMap<String, usize> = HashMap::new();
            for res_def in &def.resources {
                let records = self
                    .inner
                    .state
                    .resources(def.id, &res_def.resource_type)
                    .await
                    .unwrap_or_default();
                counts.insert(res_def.resource_type.clone(), records.len());
                let views = records
                    .iter()
                    .map(|record| PluginResourceView::from_record(record, plugin.present(record)))
                    .collect();
                resources.push(PluginResourceDescriptor {
                    resource_type: res_def.resource_type.clone(),
                    display_name: res_def.display_name.clone(),
                    add: res_def.add.clone(),
                    import: res_def.import.clone(),
                    actions: res_def.actions.clone(),
                    can_refresh: res_def.can_refresh,
                    can_remove: res_def.can_remove,
                    resources: views,
                });
            }
            let mut providers = Vec::with_capacity(def.providers.len());
            for prov_def in &def.providers {
                let stored = self
                    .inner
                    .state
                    .models(def.id, &prov_def.id)
                    .await
                    .unwrap_or_default();
                let has_resource = prov_def
                    .resource_type
                    .as_ref()
                    .is_none_or(|rt| counts.get(rt).copied().unwrap_or(0) > 0);
                let models: Vec<PluginModelDescriptor> = stored
                    .iter()
                    .map(|m| PluginModelDescriptor::new(def, prov_def, m))
                    .collect();
                providers.push(PluginProviderDescriptor {
                    id: prov_def.id.clone(),
                    plugin_id: def.id.to_owned(),
                    display_name: prov_def.display_name.clone(),
                    description: prov_def.description.clone(),
                    provider_type: prov_def.provider_type.clone(),
                    resource_type: prov_def.resource_type.clone(),
                    has_models: prov_def.has_models,
                    configured: !models.is_empty() && has_resource,
                    models,
                });
            }
            out.push(PluginDescriptor {
                id: def.id.to_owned(),
                name: def.name.to_owned(),
                version: def.version.to_owned(),
                author: def.author.map(str::to_owned),
                icon: def.icon.clone(),
                providers,
                resources,
            });
        }
        out
    }

    pub async fn configured_models(&self) -> Vec<PluginModelDescriptor> {
        let mut out = Vec::new();
        for plugin in &self.inner.plugins {
            let def = plugin.definition();
            for prov in &def.providers {
                if let Some(rt) = &prov.resource_type {
                    let has_res = self
                        .inner
                        .state
                        .resources(def.id, rt)
                        .await
                        .map(|r| !r.is_empty())
                        .unwrap_or(false);
                    if !has_res {
                        continue;
                    }
                }
                let Ok(models) = self.inner.state.models(def.id, &prov.id).await else {
                    continue;
                };
                for m in &models {
                    if m.enabled {
                        out.push(PluginModelDescriptor::new(def, prov, m));
                    }
                }
            }
        }
        out
    }

    async fn resolve_model(
        &self,
        stable_id: &str,
    ) -> Result<(Arc<dyn NativePlugin>, ProviderDefinition, StoredModel)> {
        let (plugin_id, provider_id, model_id) = parse_model_id(stable_id)
            .ok_or_else(|| Error::Provider(format!("invalid plugin model id: {stable_id}")))?;
        let plugin = self.plugin(plugin_id)?;
        let prov = plugin
            .definition()
            .provider(provider_id)
            .cloned()
            .ok_or_else(|| Error::Provider(format!("unknown plugin provider: {provider_id}")))?;
        let models = self.inner.state.models(plugin_id, provider_id).await?;
        let stored = models
            .into_iter()
            .find(|m| m.id == model_id)
            .ok_or_else(|| Error::Provider(format!("unknown plugin model: {stable_id}")))?;
        Ok((plugin, prov, stored))
    }

    pub async fn model_descriptor(&self, model_id: &str) -> Result<PluginModelDescriptor> {
        let (plugin, prov, stored) = self.resolve_model(model_id).await?;
        Ok(PluginModelDescriptor::new(
            plugin.definition(),
            &prov,
            &stored,
        ))
    }

    pub async fn plan_model(&self, model_id: &str) -> Result<PluginInvocationPlan> {
        let (plugin, prov, stored) = self.resolve_model(model_id).await?;
        let request_url = plugin.request_url(&stored);
        let model = PluginModelDescriptor::new(plugin.definition(), &prov, &stored);
        Ok(PluginInvocationPlan { model, request_url })
    }

    pub fn stream_model(
        &self,
        invocation: ModelInvocation,
        cancellation: CancellationToken,
        recorder: CallRecorder,
    ) -> ProviderStream {
        let registry = self.clone();
        Box::pin(try_stream! {
            let selected = invocation.request.model.model_id.clone();
            let (plugin, prov, stored) = registry.resolve_model(&selected).await?;
            let def = plugin.definition();
            let resource_type = prov.resource_type.clone();
            let candidates: Vec<Option<ResourceRecord>> = match &resource_type {
                Some(rt) => {
                    let all = registry.inner.state.resources(def.id, rt).await?;
                    let now = now_ms();
                    let ready: Vec<_> = all.iter().filter(|r| r.is_ready(now)).cloned().collect();
                    if ready.is_empty() {
                        if all.is_empty() {
                            Err(Error::Provider(format!("no configured account for {}", def.name)))?
                        }
                        all.into_iter().map(Some).collect()
                    } else {
                        ready.into_iter().map(Some).collect()
                    }
                }
                None => vec![None],
            };
            let client = registry.inner.clients.plugin_client().await?;
            let mut last_error: Option<String> = None;
            let mut sent_start = false;
            for candidate in candidates {
                let res_id = candidate.as_ref().map(|r| r.id.clone());
                let (tx, mut rx) = mpsc::channel(64);
                let p = plugin.clone();
                let inv = invocation.clone();
                let m = stored.clone();
                let st = registry.inner.state.clone();
                let c = client.clone();
                let rec = recorder.clone();
                let cancel = cancellation.clone();
                let handle = tokio::spawn(async move {
                    p.invoke(InvokeInput {
                        invocation: inv,
                        model: m,
                        resource: candidate,
                        state: st,
                        client: c,
                        recorder: rec,
                        cancellation: cancel,
                        output: tx,
                    })
                    .await
                });
                let mut emitted_content = false;
                while let Some(event) = rx.recv().await {
                    if matches!(event, ModelEvent::Start { .. }) {
                        if sent_start {
                            continue;
                        }
                        sent_start = true;
                        yield event;
                        continue;
                    }
                    emitted_content = true;
                    yield event;
                }
                let outcome = handle
                    .await
                    .map_err(|e| Error::Provider(format!("native provider task panicked: {e}")))?;
                match outcome {
                    ProviderOutcome::Completed { patch } => {
                        if let (Some(rt), Some(id), Some(patch)) = (&resource_type, &res_id, patch) {
                            if !patch.is_noop() {
                                let _ = registry.inner.state.apply_patch(def.id, rt, id, patch).await;
                            }
                        }
                        return;
                    }
                    ProviderOutcome::ResourceError { message, patch } => {
                        if let (Some(rt), Some(id), Some(patch)) = (&resource_type, &res_id, patch) {
                            if !patch.is_noop() {
                                let _ = registry.inner.state.apply_patch(def.id, rt, id, patch).await;
                            }
                        }
                        if emitted_content {
                            Err(Error::Provider(message))?;
                        } else {
                            last_error = Some(message);
                        }
                    }
                    ProviderOutcome::RequestError { message, patch } => {
                        if let (Some(rt), Some(id), Some(patch)) = (&resource_type, &res_id, patch) {
                            if !patch.is_noop() {
                                let _ = registry.inner.state.apply_patch(def.id, rt, id, patch).await;
                            }
                        }
                        Err(Error::Provider(message))?;
                    }
                }
            }
            Err(Error::Provider(last_error.unwrap_or_else(|| "provider call failed".into())))?;
        })
    }

    pub async fn oauth_begin(
        &self,
        plugin_id: &str,
        resource_type: &str,
        method_id: &str,
    ) -> Result<OAuthBeginResponse> {
        let now = now_ms();
        self.inner
            .oauth_sessions
            .lock()
            .await
            .retain(|_, s| now <= s.expires_at_ms);

        let plugin = self.plugin(plugin_id)?;
        let def = plugin.definition();
        let res_def = resource_def(def, resource_type)?;
        let method = res_def
            .add
            .iter()
            .find(|m| m.id == method_id)
            .ok_or_else(|| Error::Config(format!("unknown OAuth method {method_id}")))?;
        let session_id = uuid::Uuid::new_v4().to_string();

        if method.method_type == OAUTH2_AUTHORIZATION_CODE_ADD_METHOD {
            let state = random_url_token();
            let code_verifier = random_url_token();
            let code_challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier.as_bytes()));
            let port = method.callback.as_ref().and_then(|c| c.port);
            let path = method
                .callback
                .as_ref()
                .and_then(|c| c.path.as_deref())
                .unwrap_or(DEFAULT_CALLBACK_PATH);
            let callback = oauth_callback::bind(
                port,
                path,
                state.clone(),
                def.name.to_owned(),
                def.icon.clone(),
                res_def.display_name.clone(),
            )
            .await?;
            let begin = plugin
                .oauth_auth_code_begin(method_id, &callback.redirect_uri, &state, &code_challenge)
                .await?;
            self.inner.oauth_sessions.lock().await.insert(
                session_id.clone(),
                OAuthSession {
                    plugin_id: plugin_id.to_owned(),
                    resource_type: resource_type.to_owned(),
                    method_id: method_id.to_owned(),
                    expires_at_ms: begin.expires_at_ms,
                    poll_interval_ms: AUTH_CODE_POLL_INTERVAL_MS,
                    kind: OAuthSessionKind::AuthorizationCode {
                        plugin_session: begin.session,
                        code_verifier,
                        callback: Some(callback),
                        in_flight: false,
                        outcome: None,
                    },
                },
            );
            return Ok(OAuthBeginResponse {
                session_id,
                user_code: None,
                verification_url: begin.authorization_url,
                verification_url_complete: None,
                expires_at_ms: begin.expires_at_ms,
                poll_interval_ms: AUTH_CODE_POLL_INTERVAL_MS,
            });
        }

        if method.method_type != OAUTH2_ADD_METHOD {
            return Err(Error::Config(format!(
                "unsupported OAuth add method type: {}",
                method.method_type
            )));
        }

        let client = self.inner.clients.plugin_client().await?;
        let begin = plugin.oauth_device_begin(method_id, &client).await?;
        self.inner.oauth_sessions.lock().await.insert(
            session_id.clone(),
            OAuthSession {
                plugin_id: plugin_id.to_owned(),
                resource_type: resource_type.to_owned(),
                method_id: method_id.to_owned(),
                expires_at_ms: begin.expires_at_ms,
                poll_interval_ms: begin.poll_interval_ms,
                kind: OAuthSessionKind::DeviceCode {
                    plugin_session: begin.session,
                },
            },
        );
        Ok(OAuthBeginResponse {
            session_id,
            user_code: (!begin.user_code.is_empty()).then_some(begin.user_code),
            verification_url: begin.verification_url,
            verification_url_complete: begin.verification_url_complete,
            expires_at_ms: begin.expires_at_ms,
            poll_interval_ms: begin.poll_interval_ms,
        })
    }

    pub async fn oauth_poll(&self, session_id: &str) -> Result<OAuthPollResponse> {
        let mut sessions = self.inner.oauth_sessions.lock().await;
        let session = sessions
            .get_mut(session_id)
            .ok_or_else(|| Error::RunNotFound(format!("OAuth session {session_id}")))?;
        if now_ms() > session.expires_at_ms {
            sessions.remove(session_id);
            return Ok(OAuthPollResponse::Failed {
                message: "OAuth session expired".into(),
            });
        }
        let plugin_id = session.plugin_id.clone();
        let resource_type = session.resource_type.clone();
        let method_id = session.method_id.clone();
        let poll_interval_ms = session.poll_interval_ms;

        match &mut session.kind {
            OAuthSessionKind::DeviceCode { plugin_session } => {
                let ps = plugin_session.clone();
                drop(sessions);
                let plugin = self.plugin(&plugin_id)?;
                let client = self.inner.clients.plugin_client().await?;
                match plugin.oauth_device_poll(&method_id, &ps, &client).await? {
                    DevicePoll::Pending => Ok(OAuthPollResponse::Pending { poll_interval_ms }),
                    DevicePoll::SlowDown => {
                        let next_interval = (poll_interval_ms + 5_000).min(MAX_POLL_INTERVAL_MS);
                        if let Some(s) = self.inner.oauth_sessions.lock().await.get_mut(session_id)
                        {
                            s.poll_interval_ms = next_interval;
                        }
                        Ok(OAuthPollResponse::Pending {
                            poll_interval_ms: next_interval,
                        })
                    }
                    DevicePoll::Denied(message) => {
                        self.inner.oauth_sessions.lock().await.remove(session_id);
                        Ok(OAuthPollResponse::Denied { message })
                    }
                    DevicePoll::Failed(message) => {
                        self.inner.oauth_sessions.lock().await.remove(session_id);
                        Ok(OAuthPollResponse::Failed { message })
                    }
                    DevicePoll::Completed(drafts) => {
                        self.inner.oauth_sessions.lock().await.remove(session_id);
                        let outcome = self
                            .inner
                            .state
                            .upsert_resources(&plugin_id, &resource_type, drafts)
                            .await?;
                        let model_sync_error =
                            self.sync_plugin_models_best_effort(&plugin_id).await;
                        Ok(OAuthPollResponse::Completed {
                            added: outcome.added,
                            updated: outcome.updated,
                            model_sync_error,
                        })
                    }
                }
            }
            OAuthSessionKind::AuthorizationCode {
                plugin_session,
                code_verifier,
                callback,
                in_flight,
                outcome,
            } => {
                if let Some(done) = outcome.clone() {
                    sessions.remove(session_id);
                    return Ok(done);
                }
                if *in_flight {
                    return Ok(OAuthPollResponse::Pending { poll_interval_ms });
                }
                let Some(cb) = callback.as_mut() else {
                    sessions.remove(session_id);
                    return Ok(OAuthPollResponse::Failed {
                        message: "OAuth callback channel closed".into(),
                    });
                };
                let req = match cb.receiver.try_recv() {
                    Ok(r) => r,
                    Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                        return Ok(OAuthPollResponse::Pending { poll_interval_ms });
                    }
                    Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {
                        sessions.remove(session_id);
                        return Ok(OAuthPollResponse::Failed {
                            message: "OAuth callback channel closed".into(),
                        });
                    }
                };
                let redirect_uri = cb.redirect_uri.clone();
                let ps = plugin_session.clone();
                let verifier = code_verifier.clone();
                *in_flight = true;
                *callback = None;
                drop(sessions);

                let resp = match req.result {
                    Ok(code) => {
                        let completed: Result<OAuthPollResponse> = async {
                            let plugin = self.plugin(&plugin_id)?;
                            let client = self.inner.clients.plugin_client().await?;
                            let drafts = plugin
                                .oauth_auth_code_complete(
                                    &method_id,
                                    &ps,
                                    AuthCodeCompleteInput {
                                        code,
                                        redirect_uri,
                                        code_verifier: verifier,
                                    },
                                    &client,
                                )
                                .await?;
                            let up = self
                                .inner
                                .state
                                .upsert_resources(&plugin_id, &resource_type, drafts)
                                .await?;
                            let model_sync_error =
                                self.sync_plugin_models_best_effort(&plugin_id).await;
                            Ok(OAuthPollResponse::Completed {
                                added: up.added,
                                updated: up.updated,
                                model_sync_error,
                            })
                        }
                        .await;
                        match completed {
                            Ok(ok) => {
                                let _ = req.response.send(oauth_callback::CallbackOutcome {
                                    success: true,
                                    message: None,
                                });
                                ok
                            }
                            Err(err) => {
                                let msg = err.to_string();
                                let _ = req.response.send(oauth_callback::CallbackOutcome {
                                    success: false,
                                    message: Some(msg.clone()),
                                });
                                OAuthPollResponse::Failed { message: msg }
                            }
                        }
                    }
                    Err(err_msg) => {
                        let _ = req.response.send(oauth_callback::CallbackOutcome {
                            success: false,
                            message: Some(err_msg.clone()),
                        });
                        OAuthPollResponse::Denied {
                            message: Some(err_msg),
                        }
                    }
                };
                self.inner.oauth_sessions.lock().await.remove(session_id);
                Ok(resp)
            }
        }
    }

    pub async fn import_local_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
    ) -> Result<ImportResponse> {
        let plugin = self.plugin(plugin_id)?;
        let res_def = resource_def(plugin.definition(), resource_type)?;
        let source = res_def
            .import
            .as_ref()
            .and_then(|i| i.local_source)
            .ok_or_else(|| Error::Config("plugin resource does not support local import".into()))?;
        let files_val = local_import::files(source).await?;
        self.import_resources(plugin_id, resource_type, files_val)
            .await
    }

    pub async fn import_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
        files: Value,
    ) -> Result<ImportResponse> {
        let plugin = self.plugin(plugin_id)?;
        let _ = resource_def(plugin.definition(), resource_type)?;
        let parsed_files: Vec<ImportFile> = serde_json::from_value(files)
            .map_err(|e| Error::Config(format!("invalid import files payload: {e}")))?;
        let client = self.inner.clients.plugin_client().await?;
        let imported = plugin.import_files(parsed_files, &client).await?;
        let outcome = self
            .inner
            .state
            .upsert_resources(plugin_id, resource_type, imported.resources)
            .await?;
        let model_sync_error = self.sync_plugin_models_best_effort(plugin_id).await;
        Ok(ImportResponse {
            added: outcome.added,
            updated: outcome.updated,
            warnings: imported.warnings,
            model_sync_error,
        })
    }

    pub async fn export_resources(&self, plugin_id: &str, resource_type: &str) -> Result<Value> {
        let plugin = self.plugin(plugin_id)?;
        let _ = resource_def(plugin.definition(), resource_type)?;
        let records = self.inner.state.resources(plugin_id, resource_type).await?;
        let accounts: Vec<Value> = records.into_iter().map(|r| r.private_data).collect();
        Ok(json!({ "accounts": accounts }))
    }

    pub async fn refresh_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<()> {
        let plugin = self.plugin(plugin_id)?;
        let _guard = REFRESH_LOCKS.acquire(plugin_id, resource_id).await;
        let record = self
            .inner
            .state
            .resource(plugin_id, resource_type, resource_id)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("plugin resource {resource_id}")))?;
        let client = self.inner.clients.plugin_client().await?;
        let patch = plugin.refresh(&record, &client).await?;
        if !patch.is_noop() {
            self.inner
                .state
                .apply_patch(plugin_id, resource_type, resource_id, patch)
                .await?;
        }
        Ok(())
    }

    pub async fn resource_action(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
        action_id: &str,
        input: Value,
    ) -> Result<ResourceActionResponse> {
        let plugin = self.plugin(plugin_id)?;
        let record = self
            .inner
            .state
            .resource(plugin_id, resource_type, resource_id)
            .await?
            .ok_or_else(|| Error::RunNotFound(format!("plugin resource {resource_id}")))?;
        let client = self.inner.clients.plugin_client().await?;
        let mut result = plugin
            .run_action(&record, action_id, input, &client)
            .await?;
        if let Some(patch) = result.patch.take() {
            if !patch.is_noop() {
                self.inner
                    .state
                    .apply_patch(plugin_id, resource_type, resource_id, patch)
                    .await?;
            }
        }
        Ok(result.into())
    }

    pub async fn delete_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<()> {
        let _ = self.plugin(plugin_id)?;
        self.inner
            .state
            .remove_resource(plugin_id, resource_type, resource_id)
            .await?;
        REFRESH_LOCKS.remove(plugin_id, resource_id).await;
        Ok(())
    }

    pub async fn sync_models(&self, plugin_id: &str, provider_id: &str) -> Result<usize> {
        let plugin = self.plugin(plugin_id)?;
        let prov = plugin
            .definition()
            .provider(provider_id)
            .ok_or_else(|| Error::RunNotFound(format!("plugin provider {provider_id}")))?;
        let resource = match &prov.resource_type {
            Some(rt) => {
                let all = self.inner.state.resources(plugin_id, rt).await?;
                let now = now_ms();
                all.iter()
                    .find(|r| r.is_ready(now))
                    .or_else(|| all.first())
                    .cloned()
            }
            None => None,
        };
        let client = self.inner.clients.plugin_client().await?;
        let models = plugin.list_models(resource.as_ref(), &client).await?;
        let count = models.len();
        self.inner
            .state
            .replace_models(plugin_id, provider_id, &models)
            .await?;
        Ok(count)
    }

    pub async fn set_model_enabled(
        &self,
        plugin_id: &str,
        provider_id: &str,
        model_id: &str,
        enabled: bool,
    ) -> Result<()> {
        let _ = self.plugin(plugin_id)?;
        self.inner
            .state
            .set_model_enabled(plugin_id, provider_id, model_id, enabled)
            .await
    }

    pub async fn remove(&self, plugin_id: &str) -> Result<()> {
        let _ = self.plugin(plugin_id)?;
        self.inner.state.clear(plugin_id).await
    }

    async fn sync_plugin_models_best_effort(&self, plugin_id: &str) -> Option<String> {
        let Ok(plugin) = self.plugin(plugin_id) else {
            return None;
        };
        for prov in &plugin.definition().providers {
            if prov.has_models {
                if let Err(err) = self.sync_models(plugin_id, &prov.id).await {
                    return Some(err.to_string());
                }
            }
        }
        None
    }
}

fn resource_def<'a>(
    def: &'a PluginDefinition,
    resource_type: &str,
) -> Result<&'a ResourceDefinition> {
    def.resource(resource_type)
        .ok_or_else(|| Error::RunNotFound(format!("plugin resource type {resource_type}")))
}

fn random_url_token() -> String {
    let mut bytes = [0_u8; 32];
    let a = uuid::Uuid::new_v4();
    let b = uuid::Uuid::new_v4();
    bytes[..16].copy_from_slice(a.as_bytes());
    bytes[16..].copy_from_slice(b.as_bytes());
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_poll_response_matches_frontend_camel_case_contract() {
        let pending = serde_json::to_value(OAuthPollResponse::Pending {
            poll_interval_ms: 5000,
        })
        .unwrap();
        assert_eq!(
            pending,
            json!({ "status": "pending", "pollIntervalMs": 5000 })
        );

        let completed = serde_json::to_value(OAuthPollResponse::Completed {
            added: 1,
            updated: 0,
            model_sync_error: Some("err".into()),
        })
        .unwrap();
        assert_eq!(
            completed,
            json!({ "status": "completed", "added": 1, "updated": 0, "modelSyncError": "err" })
        );
    }
}
