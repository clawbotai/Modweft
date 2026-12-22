//! Native Tencent WorkBuddy auth provider (web-poll OAuth, billing summary, token refresh, OpenAI Chat bridge).
use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    config::{Hooks, ProviderKind},
    model::ModelLatency,
    plugin::{
        common::{
            first_text, number, obj, positive_u64, send_text, slug_display_name, text,
            token_fingerprint, HttpFailure,
        },
        descriptor::{
            icon_data_url, include_icon, AddMethodDefinition, PluginDefinition, ProviderDefinition,
            ResourceDefinition, ResourceMetric, ResourcePresentation, OAUTH2_ADD_METHOD,
        },
        state::{
            now_ms, ResourceDraft, ResourcePatch, ResourceRecord, ResourceState, StoredModel,
            REFRESH_LOCKS,
        },
    },
    Error, Result,
};

use super::{
    header_map, stream_via_builtin, BoxFuture, DeviceBegin, DevicePoll, InvokeInput, NativePlugin,
    ProviderOutcome,
};

const PLUGIN_ID: &str = "dev.cursorbyok.plugins.workbuddy-auth";
const RESOURCE_TYPE: &str = "workbuddy-account";
const API_ORIGIN: &str = "https://copilot.tencent.com";
const USER_AGENT: &str = "CLI/2.63.2 CodeBuddy/2.63.2";
const DEFAULT_DOMAIN: &str = "www.codebuddy.cn";
const REFRESH_SKEW_MS: i64 = 5 * 60 * 1000;
const CHAT_URL: &str = "https://copilot.tencent.com/v2/chat/completions";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountQuota {
    remaining_credits: Option<f64>,
    total_credits: Option<f64>,
    is_paid_user: Option<bool>,
    updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountData {
    access_token: String,
    refresh_token: Option<String>,
    uid: Option<String>,
    display_name: String,
    domain: String,
    expires_at_ms: Option<i64>,
    refresh_expires_at_ms: Option<i64>,
    quota: Option<AccountQuota>,
}

struct Envelope {
    code: i64,
    msg: Option<String>,
    data: Option<Map<String, Value>>,
}

fn parse_envelope(body: &str) -> Result<Envelope> {
    let parsed: Value = serde_json::from_str(body)
        .map_err(|_| Error::Provider("WorkBuddy API returned invalid JSON".into()))?;
    let root = obj(&parsed);
    Ok(Envelope {
        code: root
            .and_then(|r| number(r.get("code")))
            .map(|n| n as i64)
            .unwrap_or(-1),
        msg: root.and_then(|r| first_text(r, &["msg", "message"])),
        data: root.and_then(|r| r.get("data")).and_then(obj).cloned(),
    })
}

fn expiry_ms(expires_at: Option<&Value>, expires_in: Option<&Value>, now: i64) -> Option<i64> {
    if let Some(at) = number(expires_at) {
        return Some(if at > 10_000_000_000.0 {
            at as i64
        } else {
            (at * 1000.0) as i64
        });
    }
    number(expires_in).map(|secs| now + (secs * 1000.0) as i64)
}

fn anonymous_headers() -> reqwest::header::HeaderMap {
    header_map(&[
        ("accept", "application/json"),
        ("content-type", "application/json"),
        ("x-no-authorization", "true"),
        ("x-no-user-id", "true"),
        ("x-no-enterprise-id", "true"),
        ("x-no-department-info", "true"),
    ])
    .unwrap()
}

fn account_headers(data: &AccountData) -> Result<reqwest::header::HeaderMap> {
    let mut pairs = vec![
        ("accept", "application/json"),
        ("user-agent", USER_AGENT),
        ("x-domain", data.domain.as_str()),
    ];
    if let Some(uid) = &data.uid {
        pairs.push(("x-user-id", uid.as_str()));
    }
    header_map(&pairs)
}

async fn refresh_access_token(
    client: &reqwest::Client,
    mut data: AccountData,
) -> Result<AccountData> {
    let refresh_token = data
        .refresh_token
        .clone()
        .ok_or_else(|| Error::Provider("WorkBuddy account has no refresh token".into()))?;
    let mut headers = account_headers(&data)?;
    headers.insert("content-type", "application/json".parse().unwrap());
    headers.insert(
        "x-refresh-token",
        refresh_token
            .parse()
            .map_err(|_| Error::Config("invalid refresh token header".into()))?,
    );
    headers.insert("x-auth-refresh-source", "plugin".parse().unwrap());
    let (status, body) = send_text(
        client
            .post(format!("{API_ORIGIN}/v2/plugin/auth/token/refresh"))
            .bearer_auth(&data.access_token)
            .headers(headers)
            .body("{}"),
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(Error::Provider(format!(
            "WorkBuddy token refresh failed (HTTP {status}): {body}"
        )));
    }
    let env = parse_envelope(&body)?;
    let Some(payload) = env.data.filter(|_| env.code == 0) else {
        return Err(Error::Provider(
            env.msg
                .unwrap_or_else(|| "WorkBuddy token refresh was rejected".into()),
        ));
    };
    let access_token = text(payload.get("accessToken")).ok_or_else(|| {
        Error::Provider("WorkBuddy token refresh response is missing accessToken".into())
    })?;
    let now = now_ms();
    data.access_token = access_token;
    if let Some(rt) = text(payload.get("refreshToken")) {
        data.refresh_token = Some(rt);
    }
    if let Some(uid) = text(payload.get("uid")) {
        data.uid = Some(uid);
    }
    if let Some(domain) = text(payload.get("domain")) {
        data.domain = domain;
    }
    data.expires_at_ms = expiry_ms(payload.get("expiresAt"), payload.get("expiresIn"), now);
    if let Some(re) = expiry_ms(
        payload.get("refreshExpiresAt"),
        payload.get("refreshExpiresIn"),
        now,
    ) {
        data.refresh_expires_at_ms = Some(re);
    }
    Ok(data)
}

async fn fetch_quota(
    client: &reqwest::Client,
    data: &AccountData,
) -> std::result::Result<AccountQuota, HttpFailure> {
    let headers = account_headers(data).map_err(|e| HttpFailure::new(0, "", e.to_string()))?;
    let (status, body) = send_text(
        client
            .post(format!(
                "{API_ORIGIN}/billing/meter/get-user-resource-summary"
            ))
            .bearer_auth(&data.access_token)
            .headers(headers)
            .header("content-type", "application/json")
            .body("{}"),
    )
    .await
    .map_err(|e| HttpFailure::new(0, "", e.to_string()))?;
    if status == 401 {
        return Err(HttpFailure::new(401, body, "unauthorized"));
    }
    if !(200..300).contains(&status) {
        return Err(HttpFailure::new(
            status,
            body.clone(),
            format!("WorkBuddy billing lookup failed (HTTP {status}): {body}"),
        ));
    }
    let env = parse_envelope(&body).map_err(|e| HttpFailure::new(status, "", e.to_string()))?;
    let Some(root) = env.data.filter(|_| env.code == 0) else {
        return Err(HttpFailure::new(
            status,
            body,
            env.msg
                .unwrap_or_else(|| "WorkBuddy billing lookup was rejected".into()),
        ));
    };
    let mut total = 0.0;
    let mut remain = 0.0;
    let mut seen = false;
    if let Some(pkgs) = root.get("Packages").and_then(Value::as_array) {
        for raw in pkgs {
            let Some(entry) = obj(raw) else { continue };
            let ct = number(entry.get("CycleTotalCapacity"));
            let cr = number(entry.get("CycleRemainCapacity"));
            if ct.is_none() && cr.is_none() {
                continue;
            }
            seen = true;
            total += ct.unwrap_or(0.0);
            remain += cr.unwrap_or(0.0);
        }
    }
    Ok(AccountQuota {
        remaining_credits: seen.then_some(remain),
        total_credits: seen.then_some(total),
        is_paid_user: root.get("IsPaidUser").and_then(Value::as_bool),
        updated_at_ms: now_ms(),
    })
}

fn quota_state(quota: Option<&AccountQuota>) -> ResourceState {
    if quota
        .and_then(|q| q.remaining_credits)
        .is_some_and(|r| r <= 0.0)
    {
        return ResourceState::Cooling {
            retry_at_ms: None,
            message: Some("WorkBuddy credits are exhausted".into()),
        };
    }
    ResourceState::Ready
}

fn quota_exhausted_patch(mut data: AccountData) -> ResourcePatch {
    let quota = AccountQuota {
        remaining_credits: Some(0.0),
        total_credits: data.quota.as_ref().and_then(|q| q.total_credits),
        is_paid_user: data.quota.as_ref().and_then(|q| q.is_paid_user),
        updated_at_ms: now_ms(),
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
    lower.contains("credits exhausted")
        || lower.contains("credit exhausted")
        || lower.contains("insufficient credit")
        || lower.contains("quota_exceeded")
        || lower.contains("6004")
}

fn fallback_models() -> Vec<StoredModel> {
    [
        ("auto", "Auto", None, false),
        ("fast-model", "Fast", Some(48000), false),
        ("deepseek-v4-pro", "DeepSeek V4 Pro", Some(48000), false),
        ("deepseek-v4-flash", "DeepSeek V4 Flash", Some(48000), false),
        ("kimi-k2.7", "Kimi K2.7", Some(48000), false),
        ("glm-5.3", "GLM 5.3", Some(48000), false),
        ("glm-5.3-flash", "GLM 5.3 Flash", Some(48000), false),
        ("glm-5v-turbo", "GLM 5V Turbo", None, true),
        ("hunyuan-2.0-thinking", "Hunyuan 2.0 Thinking", None, false),
    ]
    .into_iter()
    .map(|(id, name, max, img)| {
        let mut m = StoredModel::new(id, name);
        m.max_output_tokens = max;
        m.images = img;
        m
    })
    .collect()
}

pub(crate) struct WorkBuddyPlugin {
    definition: PluginDefinition,
}

impl WorkBuddyPlugin {
    pub fn new() -> Self {
        Self {
            definition: PluginDefinition {
                id: PLUGIN_ID,
                name: "WorkBuddy",
                version: "0.1.1",
                author: None,
                icon: include_icon!("workbuddy"),
                providers: vec![ProviderDefinition {
                    id: "workbuddy".into(),
                    display_name: json!("Tencent WorkBuddy"),
                    description: json!({
                        "en-US": "Use the models included with a Tencent WorkBuddy subscription.",
                        "zh-CN": "使用腾讯 WorkBuddy 订阅自带的模型。",
                    }),
                    provider_type: "workbuddy".into(),
                    resource_type: Some(RESOURCE_TYPE.into()),
                    has_models: true,
                }],
                resources: vec![ResourceDefinition {
                    resource_type: RESOURCE_TYPE.into(),
                    display_name: json!({ "en-US": "WorkBuddy accounts", "zh-CN": "WorkBuddy 账号" }),
                    add: vec![AddMethodDefinition {
                        method_type: OAUTH2_ADD_METHOD.into(),
                        id: "workbuddy-web".into(),
                        display_name: json!({
                            "en-US": "Sign in with WorkBuddy",
                            "zh-CN": "使用 WorkBuddy 登录",
                        }),
                        description: json!({
                            "en-US": "Open the Tencent WorkBuddy authorization page, confirm with WeChat, then the account is added automatically.",
                            "zh-CN": "打开腾讯 WorkBuddy 授权页,微信确认后自动添加账号。",
                        }),
                        callback: None,
                    }],
                    import: None,
                    actions: vec![],
                    can_refresh: true,
                    can_remove: true,
                }],
            },
        }
    }
}

async fn refresh_under_lock(
    state: &crate::plugin::state::PluginStateStore,
    client: &reqwest::Client,
    resource_id: &str,
    mut data: AccountData,
    failed_token: Option<&str>,
) -> Result<AccountData> {
    let _guard = REFRESH_LOCKS.acquire(PLUGIN_ID, resource_id).await;
    if let Ok(Some(latest)) = state.resource(PLUGIN_ID, RESOURCE_TYPE, resource_id).await {
        if let Ok(latest_data) = serde_json::from_value::<AccountData>(latest.private_data) {
            let fresh = latest_data
                .expires_at_ms
                .is_none_or(|exp| now_ms() < exp - REFRESH_SKEW_MS);
            let rotated = failed_token.is_none_or(|old| latest_data.access_token != old);
            if fresh && rotated {
                return Ok(latest_data);
            }
            data = latest_data;
        }
    }
    let fresh = refresh_access_token(client, data).await?;
    if let Ok(pd) = serde_json::to_value(&fresh) {
        let _ = state
            .apply_patch(
                PLUGIN_ID,
                RESOURCE_TYPE,
                resource_id,
                ResourcePatch {
                    private_data: Some(pd),
                    state: None,
                },
            )
            .await;
    }
    Ok(fresh)
}

fn classify_failure(failure: HttpFailure, data: AccountData) -> ProviderOutcome {
    if (failure.status == 401 || failure.status == 403) && !is_quota_text(&failure.body) {
        return ProviderOutcome::ResourceError {
            message: failure.message,
            patch: Some(ResourcePatch {
                private_data: None,
                state: Some(ResourceState::invalid(
                    "WorkBuddy authorization expired; sign in again",
                )),
            }),
        };
    }
    if failure.status == 429 {
        return ProviderOutcome::ResourceError {
            message: failure.message,
            patch: Some(ResourcePatch {
                private_data: Some(serde_json::to_value(data).unwrap_or(Value::Null)),
                state: Some(ResourceState::cooling(
                    now_ms() + 60_000,
                    "WorkBuddy rate limited",
                )),
            }),
        };
    }
    if is_quota_text(&failure.body) {
        return ProviderOutcome::ResourceError {
            message: failure.message,
            patch: Some(quota_exhausted_patch(data)),
        };
    }
    ProviderOutcome::RequestError {
        message: failure.message,
        patch: None,
    }
}

impl NativePlugin for WorkBuddyPlugin {
    fn definition(&self) -> &PluginDefinition {
        &self.definition
    }

    fn present(&self, resource: &ResourceRecord) -> ResourcePresentation {
        let Ok(data) = serde_json::from_value::<AccountData>(resource.private_data.clone()) else {
            return ResourcePresentation {
                display_name: "WorkBuddy account".into(),
                ..Default::default()
            };
        };
        let mut metrics = Vec::new();
        if let Some(rem) = data.quota.as_ref().and_then(|q| q.remaining_credits) {
            metrics.push(ResourceMetric::new(
                "credits",
                json!({ "en-US": "Credits left", "zh-CN": "剩余积分" }),
                "count",
                rem,
                None,
            ));
        }
        ResourcePresentation {
            display_name: data.display_name,
            description: if data.quota.as_ref().and_then(|q| q.is_paid_user) == Some(true) {
                json!({ "en-US": "Paid plan", "zh-CN": "付费版" })
            } else {
                Value::Null
            },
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
                    .post(format!(
                        "{API_ORIGIN}/v2/plugin/auth/state?platform=console"
                    ))
                    .headers(anonymous_headers())
                    .body("{}"),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(Error::Provider(format!(
                    "Failed to start WorkBuddy authorization (HTTP {status}): {body}"
                )));
            }
            let env = parse_envelope(&body)?;
            let data = env.data.filter(|_| env.code == 0);
            let auth_url = data
                .as_ref()
                .and_then(|d| first_text(d, &["authUrl", "auth_url"]));
            let state = data.as_ref().and_then(|d| text(d.get("state")));
            let (Some(verification_url), Some(state)) = (auth_url, state) else {
                return Err(Error::Provider(env.msg.unwrap_or_else(|| {
                    "WorkBuddy authorization response is incomplete".into()
                })));
            };
            Ok(DeviceBegin {
                session: json!({ "state": state }),
                user_code: String::new(),
                verification_url,
                verification_url_complete: None,
                expires_at_ms: now_ms() + 5 * 60 * 1000,
                poll_interval_ms: 2000,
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
            let state = text(session.get("state"))
                .ok_or_else(|| Error::Config("WorkBuddy OAuth session is invalid".into()))?;
            let (status, body) = send_text(
                client
                    .get(format!("{API_ORIGIN}/v2/plugin/auth/token?state={state}"))
                    .headers(anonymous_headers()),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Ok(DevicePoll::Pending);
            }
            let env = parse_envelope(&body)?;
            if env.code != 0 {
                let msg = env.msg.unwrap_or_default();
                if msg.to_ascii_lowercase().contains("expire") || msg.contains("过期") {
                    return Ok(DevicePoll::Failed(if msg.is_empty() {
                        "WorkBuddy authorization expired".into()
                    } else {
                        msg
                    }));
                }
                return Ok(DevicePoll::Pending);
            }
            let Some(data) = env.data else {
                return Ok(DevicePoll::Pending);
            };
            let payload = data.get("auth").and_then(obj).unwrap_or(&data);
            let Some(access_token) = first_text(payload, &["accessToken", "access_token"]) else {
                return Ok(DevicePoll::Pending);
            };
            let mut uid = None;
            let mut nickname = None;
            if let Ok((st, acc_body)) = send_text(
                client
                    .get(format!("{API_ORIGIN}/v2/plugin/account"))
                    .header("accept", "application/json")
                    .header("user-agent", USER_AGENT)
                    .bearer_auth(&access_token),
            )
            .await
            {
                if (200..300).contains(&st) {
                    if let Ok(acc_env) = parse_envelope(&acc_body) {
                        if let Some(d) = acc_env.data {
                            uid = text(d.get("uid"));
                            nickname = text(d.get("nickname"));
                        }
                    }
                }
            }
            let now = now_ms();
            let identity = uid
                .clone()
                .unwrap_or_else(|| token_fingerprint(&access_token));
            let record = AccountData {
                access_token,
                refresh_token: first_text(payload, &["refreshToken", "refresh_token"]),
                uid,
                display_name: nickname.unwrap_or_else(|| "WorkBuddy account".into()),
                domain: text(payload.get("domain")).unwrap_or_else(|| DEFAULT_DOMAIN.into()),
                expires_at_ms: expiry_ms(None, payload.get("expiresIn"), now),
                refresh_expires_at_ms: expiry_ms(None, payload.get("refreshExpiresIn"), now),
                quota: None,
            };
            Ok(DevicePoll::Completed(vec![ResourceDraft::ready(
                format!("workbuddy:{identity}"),
                serde_json::to_value(record)?,
            )]))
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
                    Error::Config("WorkBuddy account resource is missing its access token".into())
                })?;
            match fetch_quota(client, &data).await {
                Ok(q) => data.quota = Some(q),
                Err(f) if f.status == 401 => {
                    let Ok(fresh) = refresh_access_token(client, data).await else {
                        return Ok(ResourcePatch {
                            private_data: None,
                            state: Some(ResourceState::invalid(
                                "WorkBuddy authorization expired; sign in again",
                            )),
                        });
                    };
                    data = fresh;
                    match fetch_quota(client, &data).await {
                        Ok(q) => data.quota = Some(q),
                        Err(_) => {
                            return Ok(ResourcePatch {
                                private_data: Some(serde_json::to_value(data)?),
                                state: Some(ResourceState::invalid(
                                    "WorkBuddy authorization expired; sign in again",
                                )),
                            });
                        }
                    }
                }
                Err(f) => return Err(Error::Provider(f.message)),
            }
            let state = quota_state(data.quota.as_ref());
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
            let record = resource.ok_or_else(|| {
                Error::Config("add a WorkBuddy account before syncing models".into())
            })?;
            let data: AccountData =
                serde_json::from_value(record.private_data.clone()).map_err(|_| {
                    Error::Config("WorkBuddy account resource is missing its access token".into())
                })?;
            let headers = account_headers(&data)?;
            let (status, body) = send_text(
                client
                    .get(format!("{API_ORIGIN}/v2/enterprises/personal/models"))
                    .bearer_auth(&data.access_token)
                    .headers(headers),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Ok(fallback_models());
            }
            let Ok(env) = parse_envelope(&body) else {
                return Ok(fallback_models());
            };
            let Some(list) = env
                .data
                .filter(|_| env.code == 0)
                .and_then(|d| d.get("models").and_then(Value::as_array).cloned())
            else {
                return Ok(fallback_models());
            };
            let mut seen = HashSet::new();
            let mut models = Vec::new();
            for raw in list {
                let Some(m) = obj(&raw) else { continue };
                let Some(id) = first_text(m, &["id", "name"]) else {
                    continue;
                };
                if id.starts_with("hunyuan-image") || !seen.insert(id.clone()) {
                    continue;
                }
                let label = text(m.get("name"))
                    .filter(|n| n != &id)
                    .unwrap_or_else(|| slug_display_name(&id));
                let mut model = StoredModel::new(&id, label);
                model.max_output_tokens = positive_u64(
                    m.get("maxOutputTokens")
                        .or_else(|| m.get("max_output_tokens")),
                );
                model.images = m.get("supportsImages").and_then(Value::as_bool) == Some(true)
                    || m.get("supports_images").and_then(Value::as_bool) == Some(true);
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
                    message: "add a WorkBuddy account before calling it".into(),
                    patch: None,
                };
            };
            let mut data: AccountData = match serde_json::from_value(record.private_data.clone()) {
                Ok(v) => v,
                Err(_) => {
                    return ProviderOutcome::RequestError {
                        message: "WorkBuddy account resource is missing its access token".into(),
                        patch: None,
                    }
                }
            };
            if data.refresh_token.is_some()
                && data
                    .expires_at_ms
                    .is_some_and(|exp| now_ms() >= exp - REFRESH_SKEW_MS)
            {
                if let Ok(fresh) =
                    refresh_under_lock(&input.state, &input.client, &record.id, data.clone(), None)
                        .await
                {
                    data = fresh;
                }
            }

            input.invocation.request.model.model_id = input.model.id.clone();
            input.invocation.request.model.reasoning.effort = None;
            input.invocation.request.model.latency = ModelLatency::Standard;
            input.invocation.request.model.max_output_tokens = None;

            for attempt in 0..2 {
                let headers = match account_headers(&data) {
                    Ok(h) => h,
                    Err(e) => {
                        return ProviderOutcome::RequestError {
                            message: e.to_string(),
                            patch: None,
                        }
                    }
                };
                let token = data.access_token.clone();
                match stream_via_builtin(
                    ProviderKind::OpenAiChat,
                    CHAT_URL.into(),
                    token.clone(),
                    headers,
                    Hooks::default(),
                    input.invocation.clone(),
                    input.client.clone(),
                    input.recorder.clone(),
                    input.cancellation.clone(),
                    &input.output,
                )
                .await
                {
                    Ok(()) => {
                        return ProviderOutcome::Completed { patch: None };
                    }
                    Err((error, emitted)) => {
                        if let Some(failure) = HttpFailure::from_provider_error(&error) {
                            let refreshable = (failure.status == 401 || failure.status == 403)
                                && !is_quota_text(&failure.body)
                                && data.refresh_token.is_some()
                                && !emitted
                                && attempt == 0;
                            if refreshable {
                                match refresh_under_lock(
                                    &input.state,
                                    &input.client,
                                    &record.id,
                                    data.clone(),
                                    Some(&token),
                                )
                                .await
                                {
                                    Ok(fresh) => {
                                        data = fresh;
                                        continue;
                                    }
                                    Err(_) => {
                                        return ProviderOutcome::ResourceError {
                                            message: failure.message,
                                            patch: Some(ResourcePatch {
                                                private_data: None,
                                                state: Some(ResourceState::invalid(
                                                    "WorkBuddy authorization expired; sign in again",
                                                )),
                                            }),
                                        };
                                    }
                                }
                            }
                            return classify_failure(failure, data);
                        }
                        let msg = error.to_string();
                        if is_quota_text(&msg) {
                            return ProviderOutcome::ResourceError {
                                message: msg,
                                patch: Some(quota_exhausted_patch(data)),
                            };
                        }
                        return ProviderOutcome::RequestError {
                            message: msg,
                            patch: None,
                        };
                    }
                }
            }
            unreachable!()
        })
    }
}
