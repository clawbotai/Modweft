//! Native xAI Grok auth provider (Device OAuth, billing credits refresh, model catalog, OpenAI Chat bridge).
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    config::{Hooks, ProviderKind},
    model::ModelLatency,
    plugin::{
        common::{
            claim, clamp_percent, decode_jwt_payload, first_text, number, obj, parse_json_object,
            parse_timestamp_ms, send_text, slug_display_name, text, token_fingerprint,
            walk_credential_objects, HttpFailure,
        },
        descriptor::{
            icon_data_url, include_icon, AddMethodDefinition, ImportDefinition, PluginDefinition,
            ProviderDefinition, ResourceDefinition, ResourceMetric, ResourcePresentation,
            OAUTH2_ADD_METHOD,
        },
        state::{now_ms, ResourceDraft, ResourcePatch, ResourceRecord, ResourceState, StoredModel},
    },
    Error, Result,
};

use super::{
    stream_via_builtin, BoxFuture, DeviceBegin, DevicePoll, ImportFile, ImportOutcome, InvokeInput,
    NativePlugin, ProviderOutcome,
};

const PLUGIN_ID: &str = "dev.cursorbyok.examples.grok-auth";
const RESOURCE_TYPE: &str = "grok-account";
const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const DEVICE_CODE_URL: &str = "https://auth.x.ai/oauth2/device/code";
const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const CREDITS_URL: &str = "https://cli-chat-proxy.grok.com/v1/billing?format=credits";
const LANGUAGE_MODELS_URL: &str = "https://api.x.ai/v1/language-models";
const MODELS_URL: &str = "https://api.x.ai/v1/models";
const CHAT_URL: &str = "https://api.x.ai/v1/chat/completions";
const ONE_HOUR_MS: i64 = 60 * 60 * 1000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountQuota {
    plan_label: Option<String>,
    used_percent: Option<f64>,
    remaining_percent: Option<f64>,
    reset_at_ms: Option<i64>,
    limit_reached: bool,
    updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountData {
    access_token: String,
    refresh_token: Option<String>,
    display_name: String,
    quota: Option<AccountQuota>,
}

pub(crate) struct GrokPlugin {
    definition: PluginDefinition,
}

impl GrokPlugin {
    pub fn new() -> Self {
        Self {
            definition: PluginDefinition {
                id: PLUGIN_ID,
                name: "Grok",
                version: "0.1.8",
                author: None,
                icon: include_icon!("grok"),
                providers: vec![ProviderDefinition {
                    id: "grok".into(),
                    display_name: json!("xAI Grok"),
                    description: json!({
                        "en-US": "SuperGrok subscription access through the official Grok CLI endpoint.",
                        "zh-CN": "通过官方 Grok CLI 接口使用 SuperGrok 订阅。",
                    }),
                    provider_type: "xai".into(),
                    resource_type: Some(RESOURCE_TYPE.into()),
                    has_models: true,
                }],
                resources: vec![ResourceDefinition {
                    resource_type: RESOURCE_TYPE.into(),
                    display_name: json!({ "en-US": "Grok accounts", "zh-CN": "Grok 账号" }),
                    add: vec![AddMethodDefinition {
                        method_type: OAUTH2_ADD_METHOD.into(),
                        id: "xai-device".into(),
                        display_name: json!({ "en-US": "Sign in with xAI", "zh-CN": "使用 xAI 登录" }),
                        description: json!({
                            "en-US": "Authorize this device with xAI, then add the resulting Grok account.",
                            "zh-CN": "在 xAI 完成设备授权后,自动添加对应的 Grok 账号。",
                        }),
                        callback: None,
                    }],
                    import: Some(ImportDefinition {
                        display_name: json!({ "en-US": "Import Grok credentials", "zh-CN": "导入 Grok 凭证" }),
                        description: json!({
                            "en-US": "Import one or more Grok JSON credential files.",
                            "zh-CN": "导入一个或多个 Grok JSON 凭证文件。",
                        }),
                        accept: vec![".json".into()],
                        multiple: true,
                        local_source: None,
                    }),
                    actions: vec![],
                    can_refresh: true,
                    can_remove: true,
                }],
            },
        }
    }
}

fn fallback_models() -> Vec<StoredModel> {
    [("grok-4.6", "Grok 4.6"), ("grok-4.5", "Grok 4.5")]
        .into_iter()
        .map(|(id, name)| {
            let mut m = StoredModel::new(id, name);
            m.images = true;
            m
        })
        .collect()
}

fn draft_from_token(
    access_token: String,
    refresh_token: Option<String>,
    display_name: Option<String>,
) -> ResourceDraft {
    let payload = decode_jwt_payload(&access_token);
    let identity = claim(payload.as_ref(), "sub")
        .or_else(|| claim(payload.as_ref(), "email"))
        .unwrap_or_else(|| token_fingerprint(&access_token));
    let resolved_name = display_name
        .or_else(|| claim(payload.as_ref(), "email"))
        .or_else(|| claim(payload.as_ref(), "preferred_username"))
        .or_else(|| claim(payload.as_ref(), "name"))
        .unwrap_or_else(|| identity.clone());
    let data = AccountData {
        access_token,
        refresh_token,
        display_name: resolved_name,
        quota: None,
    };
    ResourceDraft::ready(
        format!("grok:{identity}"),
        serde_json::to_value(data).unwrap_or(Value::Null),
    )
}

fn parse_usage(body: &Value) -> AccountQuota {
    let config = body.get("config").and_then(obj).or_else(|| obj(body));
    let mut used = config.and_then(|c| {
        number(
            c.get("creditUsagePercent")
                .or_else(|| c.get("credit_usage_percent")),
        )
    });
    if used.is_none() {
        if let Some(c) = config {
            if let (Some(u), Some(cap)) = (
                number(c.get("onDemandUsed").or_else(|| c.get("on_demand_used"))),
                number(c.get("onDemandCap").or_else(|| c.get("on_demand_cap"))),
            ) {
                if cap > 0.0 {
                    used = Some((u / cap) * 100.0);
                }
            }
        }
    }
    if used.is_none()
        && config
            .is_some_and(|c| c.contains_key("currentPeriod") || c.contains_key("current_period"))
    {
        used = Some(0.0);
    }
    let remaining = used.map(|u| clamp_percent(100.0 - u));
    let period = config.and_then(|c| {
        c.get("currentPeriod")
            .or_else(|| c.get("current_period"))
            .and_then(obj)
    });
    let reset_at_ms = parse_timestamp_ms(period.and_then(|p| p.get("end")).or_else(|| {
        config.and_then(|c| {
            c.get("billingPeriodEnd")
                .or_else(|| c.get("billing_period_end"))
        })
    }));
    AccountQuota {
        plan_label: config.and_then(|c| {
            first_text(
                c,
                &[
                    "subscriptionTierDisplay",
                    "subscription_tier_display",
                    "subscriptionTier",
                    "product",
                ],
            )
        }),
        used_percent: used.map(clamp_percent),
        remaining_percent: remaining,
        reset_at_ms,
        limit_reached: remaining.is_some_and(|r| r <= 0.0),
        updated_at_ms: now_ms(),
    }
}

fn quota_state(quota: Option<&AccountQuota>) -> ResourceState {
    let Some(q) = quota.filter(|q| q.limit_reached) else {
        return ResourceState::Ready;
    };
    let now = now_ms();
    if q.reset_at_ms.is_some_and(|at| at <= now) {
        return ResourceState::Ready;
    }
    ResourceState::cooling(
        q.reset_at_ms.unwrap_or(now + ONE_HOUR_MS),
        "Grok credits are exhausted",
    )
}

fn quota_exhausted_patch(mut data: AccountData) -> ResourcePatch {
    let now = now_ms();
    let reset = data
        .quota
        .as_ref()
        .and_then(|q| q.reset_at_ms)
        .filter(|&at| at > now);
    let quota = AccountQuota {
        plan_label: data.quota.as_ref().and_then(|q| q.plan_label.clone()),
        used_percent: Some(100.0),
        remaining_percent: Some(0.0),
        reset_at_ms: reset,
        limit_reached: true,
        updated_at_ms: now,
    };
    let state = quota_state(Some(&quota));
    data.quota = Some(quota);
    ResourcePatch {
        private_data: Some(serde_json::to_value(data).unwrap_or(Value::Null)),
        state: Some(state),
    }
}

fn is_quota_text(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("insufficient_quota")
        || lower.contains("credits exhausted")
        || lower.contains("out of credits")
        || lower.contains("spending-limit")
        || lower.contains("run out of credits")
        || lower.contains("quota_exceeded")
        || (lower.contains("429")
            && (lower.contains("quota")
                || lower.contains("credit")
                || lower.contains("insufficient")))
}

impl NativePlugin for GrokPlugin {
    fn definition(&self) -> &PluginDefinition {
        &self.definition
    }

    fn present(&self, resource: &ResourceRecord) -> ResourcePresentation {
        let Ok(data) = serde_json::from_value::<AccountData>(resource.private_data.clone()) else {
            return ResourcePresentation {
                display_name: "Grok account".into(),
                ..Default::default()
            };
        };
        let payload = decode_jwt_payload(&data.access_token);
        let display_name = claim(payload.as_ref(), "email")
            .or_else(|| claim(payload.as_ref(), "preferred_username"))
            .or_else(|| claim(payload.as_ref(), "name"))
            .unwrap_or(data.display_name);
        let mut metrics = Vec::new();
        if let Some(q) = &data.quota {
            if let Some(rem) = q.remaining_percent {
                metrics.push(ResourceMetric::new(
                    "credits",
                    json!({ "en-US": "Credits", "zh-CN": "积分额度" }),
                    "percent",
                    rem,
                    q.reset_at_ms,
                ));
            }
        }
        ResourcePresentation {
            display_name,
            description: data
                .quota
                .and_then(|q| q.plan_label)
                .map(Value::String)
                .unwrap_or(Value::Null),
            metrics,
        }
    }

    fn oauth_device_begin<'a>(
        &'a self,
        _method_id: &'a str,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<DeviceBegin>> {
        Box::pin(async move {
            let (status, body) = send_text(
                client
                    .post(DEVICE_CODE_URL)
                    .header("accept", "application/json")
                    .form(&[("client_id", CLIENT_ID), ("scope", SCOPE)]),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(Error::Provider(format!(
                    "Failed to request xAI device code (HTTP {status}): {body}"
                )));
            }
            let map = parse_json_object(&body);
            let device_code = text(map.get("device_code")).ok_or_else(|| {
                Error::Provider("xAI device authorization response is incomplete".into())
            })?;
            let user_code = text(map.get("user_code")).ok_or_else(|| {
                Error::Provider("xAI device authorization response is incomplete".into())
            })?;
            let verification_url = text(map.get("verification_uri")).ok_or_else(|| {
                Error::Provider("xAI device authorization response is incomplete".into())
            })?;
            let expires_in = number(map.get("expires_in")).unwrap_or(900.0).max(1.0) as i64;
            let interval = number(map.get("interval")).unwrap_or(5.0).max(1.0) as i64;
            Ok(DeviceBegin {
                session: json!({ "deviceCode": device_code }),
                user_code,
                verification_url,
                verification_url_complete: text(map.get("verification_uri_complete")),
                expires_at_ms: now_ms() + expires_in * 1000,
                poll_interval_ms: interval * 1000,
            })
        })
    }

    fn oauth_device_poll<'a>(
        &'a self,
        _method_id: &'a str,
        session: &'a Value,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<DevicePoll>> {
        Box::pin(async move {
            let device_code = text(session.get("deviceCode"))
                .ok_or_else(|| Error::Config("Grok OAuth session is invalid".into()))?;
            let (status, body) = send_text(
                client
                    .post(TOKEN_URL)
                    .header("accept", "application/json")
                    .form(&[
                        ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                        ("client_id", CLIENT_ID),
                        ("device_code", &device_code),
                    ]),
            )
            .await?;
            let map = parse_json_object(&body);
            if (200..300).contains(&status) {
                let Some(access_token) = text(map.get("access_token")) else {
                    return Ok(DevicePoll::Failed(
                        "xAI token response is missing access_token".into(),
                    ));
                };
                return Ok(DevicePoll::Completed(vec![draft_from_token(
                    access_token,
                    text(map.get("refresh_token")),
                    None,
                )]));
            }
            let code = text(map.get("error")).unwrap_or_default();
            let message = text(map.get("error_description"));
            Ok(match code.as_str() {
                "authorization_pending" => DevicePoll::Pending,
                "slow_down" => DevicePoll::SlowDown,
                "expired_token" => DevicePoll::Failed(
                    message.unwrap_or_else(|| "Device authorization code expired".into()),
                ),
                "access_denied" => DevicePoll::Denied(message),
                _ => DevicePoll::Failed(message.unwrap_or_else(|| {
                    if code.is_empty() {
                        format!("xAI device authorization failed (HTTP {status})")
                    } else {
                        format!("OAuth error: {code}")
                    }
                })),
            })
        })
    }

    fn import_files<'a>(
        &'a self,
        files: Vec<ImportFile>,
        _client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ImportOutcome>> {
        Box::pin(async move {
            let mut resources = Vec::new();
            let mut warnings = Vec::new();
            for file in files {
                let Ok(parsed) = serde_json::from_str::<Value>(&file.content) else {
                    warnings.push(format!("{}: not valid JSON", file.name));
                    continue;
                };
                let before = resources.len();
                walk_credential_objects(
                    &parsed,
                    &["accounts", "credentials", "items"],
                    &mut |item| {
                        let tokens = item.get("tokens").and_then(obj).unwrap_or(item);
                        let access =
                            first_text(tokens, &["access_token", "accessToken", "token", "key"])
                                .or_else(|| {
                                    first_text(
                                        item,
                                        &[
                                            "access_token",
                                            "accessToken",
                                            "token",
                                            "key",
                                            "XAI_API_KEY",
                                        ],
                                    )
                                });
                        let Some(access_token) = access else { return };
                        let refresh = first_text(tokens, &["refresh_token", "refreshToken"])
                            .or_else(|| first_text(item, &["refresh_token", "refreshToken"]));
                        let display =
                            first_text(item, &["email", "display_name", "displayName", "name"])
                                .or_else(|| {
                                    first_text(
                                        tokens,
                                        &["email", "display_name", "displayName", "name"],
                                    )
                                });
                        resources.push(draft_from_token(access_token, refresh, display));
                    },
                );
                if resources.len() == before {
                    warnings.push(format!("{}: no Grok access token found", file.name));
                }
            }
            if resources.is_empty() {
                return Err(Error::Config(if warnings.is_empty() {
                    "credential JSON does not contain an access token".into()
                } else {
                    warnings.join("; ")
                }));
            }
            Ok(ImportOutcome {
                resources,
                warnings,
            })
        })
    }

    fn refresh<'a>(
        &'a self,
        resource: &'a ResourceRecord,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ResourcePatch>> {
        Box::pin(async move {
            let mut data: AccountData = serde_json::from_value(resource.private_data.clone())
                .map_err(|_| {
                    Error::Config("Grok account resource is missing its access token".into())
                })?;
            let (status, body) = send_text(
                client
                    .get(CREDITS_URL)
                    .header("accept", "application/json")
                    .header("x-xai-token-auth", "xai-grok-cli")
                    .bearer_auth(&data.access_token),
            )
            .await?;
            if !(200..300).contains(&status) {
                if status == 401 || status == 403 {
                    return Ok(ResourcePatch {
                        private_data: None,
                        state: Some(ResourceState::invalid(
                            "Grok authorization expired; sign in again",
                        )),
                    });
                }
                return Err(Error::Provider(format!(
                    "Grok usage lookup failed (HTTP {status}): {body}"
                )));
            }
            let parsed: Value = serde_json::from_str(&body)
                .map_err(|_| Error::Provider("Grok usage lookup returned invalid JSON".into()))?;
            let quota = parse_usage(&parsed);
            let state = quota_state(Some(&quota));
            data.quota = Some(quota);
            Ok(ResourcePatch {
                private_data: Some(serde_json::to_value(data)?),
                state: Some(state),
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        resource: Option<&'a ResourceRecord>,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<Vec<StoredModel>>> {
        Box::pin(async move {
            let record = resource
                .ok_or_else(|| Error::Config("add a Grok account before syncing models".into()))?;
            let data: AccountData =
                serde_json::from_value(record.private_data.clone()).map_err(|_| {
                    Error::Config("Grok account resource is missing its access token".into())
                })?;
            let (mut status, mut body) = send_text(
                client
                    .get(LANGUAGE_MODELS_URL)
                    .header("accept", "application/json")
                    .bearer_auth(&data.access_token),
            )
            .await?;
            if !(200..300).contains(&status) {
                (status, body) = send_text(
                    client
                        .get(MODELS_URL)
                        .header("accept", "application/json")
                        .bearer_auth(&data.access_token),
                )
                .await?;
            }
            if !(200..300).contains(&status) {
                return Ok(fallback_models());
            }
            let parsed: Value = serde_json::from_str(&body).map_err(|_| {
                Error::Provider("Grok model discovery returned invalid JSON".into())
            })?;
            let source = parsed
                .get("models")
                .or_else(|| parsed.get("data"))
                .unwrap_or(&parsed)
                .as_array()
                .ok_or_else(|| {
                    Error::Provider(
                        "Grok model discovery response does not contain a model list".into(),
                    )
                })?;
            let mut seen = HashSet::new();
            let mut models = Vec::new();
            for raw in source {
                let Some(m) = obj(raw) else { continue };
                let Some(id) = first_text(m, &["id", "name"]) else {
                    continue;
                };
                if !seen.insert(id.clone()) {
                    continue;
                }
                let inputs = m
                    .get("input_modalities")
                    .or_else(|| m.get("inputModalities"))
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_ascii_lowercase)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let mut model = StoredModel::new(&id, slug_display_name(&id));
                model.images = inputs.is_empty() || inputs.iter().any(|m| m == "image");
                models.push(model);
            }
            Ok(if models.is_empty() {
                fallback_models()
            } else {
                models
            })
        })
    }

    fn request_url(&self, _model: &StoredModel) -> String {
        CHAT_URL.into()
    }

    fn invoke<'a>(&'a self, mut input: InvokeInput) -> BoxFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            let Some(record) = input.resource.take() else {
                return ProviderOutcome::RequestError {
                    message: "add a Grok account before calling Grok".into(),
                    patch: None,
                };
            };
            let data: AccountData = match serde_json::from_value(record.private_data.clone()) {
                Ok(v) => v,
                Err(_) => {
                    return ProviderOutcome::ResourceError {
                        message: "Grok account resource is missing its access token".into(),
                        patch: Some(ResourcePatch {
                            private_data: None,
                            state: Some(ResourceState::invalid(
                                "Grok account resource is missing its access token",
                            )),
                        }),
                    }
                }
            };
            input.invocation.request.model.model_id = input.model.id.clone();
            input.invocation.request.model.reasoning.enabled = false;
            input.invocation.request.model.reasoning.effort = None;
            input.invocation.request.model.latency = ModelLatency::Standard;

            match stream_via_builtin(
                ProviderKind::OpenAiChat,
                CHAT_URL.into(),
                data.access_token.clone(),
                reqwest::header::HeaderMap::new(),
                Hooks::default(),
                input.invocation,
                input.client,
                input.recorder,
                input.cancellation,
                &input.output,
            )
            .await
            {
                Ok(()) => ProviderOutcome::Completed { patch: None },
                Err((error, _)) => {
                    if let Some(failure) = HttpFailure::from_provider_error(&error) {
                        let quota = failure.status == 429 || is_quota_text(&failure.body);
                        if (failure.status == 401 || failure.status == 403) && !quota {
                            return ProviderOutcome::ResourceError {
                                message: failure.message,
                                patch: Some(ResourcePatch {
                                    private_data: None,
                                    state: Some(ResourceState::invalid(
                                        "Grok authorization expired; sign in again",
                                    )),
                                }),
                            };
                        }
                        if quota {
                            return ProviderOutcome::ResourceError {
                                message: failure.message,
                                patch: Some(quota_exhausted_patch(data)),
                            };
                        }
                        return ProviderOutcome::RequestError {
                            message: failure.message,
                            patch: None,
                        };
                    }
                    let msg = error.to_string();
                    if is_quota_text(&msg) {
                        return ProviderOutcome::ResourceError {
                            message: msg,
                            patch: Some(quota_exhausted_patch(data)),
                        };
                    }
                    ProviderOutcome::RequestError {
                        message: msg,
                        patch: None,
                    }
                }
            }
        })
    }
}
