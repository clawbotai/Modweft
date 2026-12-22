//! Native OpenAI Codex auth provider (Device OAuth, wham usage + reset cards,
//! official model catalog, credential import, OpenAI Responses bridge).
use std::{collections::HashSet, sync::Arc};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    config::{Hooks, ProviderKind},
    model::ModelLatency,
    plugin::{
        common::{
            claim, clamp_percent, decode_jwt_payload, first_text, number, obj, parse_json_object,
            parse_timestamp_ms, positive_u64, send_text, text, token_fingerprint,
            walk_credential_objects, HttpFailure,
        },
        descriptor::{
            icon_data_url, include_icon, AddMethodDefinition, ImportDefinition, PluginDefinition,
            ProviderDefinition, ResourceActionCard, ResourceActionDefinition, ResourceActionField,
            ResourceActionResult, ResourceDefinition, ResourceMetric, ResourcePresentation,
            OAUTH2_ADD_METHOD,
        },
        state::{now_ms, ResourceDraft, ResourcePatch, ResourceRecord, ResourceState, StoredModel},
    },
    Error, Result,
};

use super::{
    header_map, stream_via_builtin, BoxFuture, DeviceBegin, DevicePoll, ImportFile, ImportOutcome,
    InvokeInput, NativePlugin, ProviderOutcome,
};

const PLUGIN_ID: &str = "dev.cursorbyok.examples.codex-auth";
const RESOURCE_TYPE: &str = "chatgpt-account";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const DEVICE_CODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
const DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
const OAUTH_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
const REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
const VERIFICATION_URI: &str = "https://auth.openai.com/codex/device";
const MODELS_URL: &str = "https://chatgpt.com/backend-api/codex/models?client_version=1.0.0";
const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const RESET_CREDITS_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";
const RESET_CREDITS_CONSUME_URL: &str =
    "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits/consume";
const RESPONSES_URL: &str = "https://chatgpt.com/backend-api/codex/responses";
const FIVE_HOURS_MS: i64 = 5 * 60 * 60 * 1000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct QuotaWindow {
    used_percent: Option<f64>,
    remaining_percent: Option<f64>,
    reset_at_ms: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountQuota {
    plan_label: Option<String>,
    weekly: Option<QuotaWindow>,
    five_hour: Option<QuotaWindow>,
    reset_credits_available: Option<u64>,
    limit_reached: bool,
    updated_at_ms: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountData {
    access_token: String,
    refresh_token: Option<String>,
    account_id: Option<String>,
    display_name: String,
    quota: Option<AccountQuota>,
}

pub(crate) struct CodexPlugin {
    definition: PluginDefinition,
}

impl CodexPlugin {
    pub fn new() -> Self {
        Self {
            definition: PluginDefinition {
                id: PLUGIN_ID,
                name: "Codex",
                version: "0.1.8",
                author: None,
                icon: include_icon!("codex"),
                providers: vec![ProviderDefinition {
                    id: "codex".into(),
                    display_name: json!("OpenAI Codex"),
                    description: json!({
                        "en-US": "ChatGPT subscription access through the official Codex Responses API.",
                        "zh-CN": "通过官方 Codex Responses API 使用 ChatGPT 订阅。",
                    }),
                    provider_type: "openai".into(),
                    resource_type: Some(RESOURCE_TYPE.into()),
                    has_models: true,
                }],
                resources: vec![ResourceDefinition {
                    resource_type: RESOURCE_TYPE.into(),
                    display_name: json!({ "en-US": "ChatGPT accounts", "zh-CN": "ChatGPT 账号" }),
                    add: vec![AddMethodDefinition {
                        method_type: OAUTH2_ADD_METHOD.into(),
                        id: "chatgpt-device".into(),
                        display_name: json!({
                            "en-US": "Sign in with ChatGPT",
                            "zh-CN": "使用 ChatGPT 登录",
                        }),
                        description: json!({
                            "en-US": "Authorize this device with OpenAI, then add the resulting ChatGPT account.",
                            "zh-CN": "在 OpenAI 完成设备授权后,自动添加对应的 ChatGPT 账号。",
                        }),
                        callback: None,
                    }],
                    import: Some(ImportDefinition {
                        display_name: json!({
                            "en-US": "Import Codex credentials",
                            "zh-CN": "导入 Codex 凭证",
                        }),
                        description: json!({
                            "en-US": "Import one or more Codex JSON credential files.",
                            "zh-CN": "导入一个或多个 Codex JSON 凭证文件。",
                        }),
                        accept: vec![".json".into()],
                        multiple: true,
                        local_source: None,
                    }),
                    actions: vec![
                        ResourceActionDefinition {
                            id: "list-reset-cards".into(),
                            display_name: json!({ "en-US": "View reset cards", "zh-CN": "查看重置卡" }),
                            description: json!({
                                "en-US": "List available Codex reset cards.",
                                "zh-CN": "查看当前账号的 Codex 重置卡。",
                            }),
                            target: "resource".into(),
                            destructive: false,
                        },
                        ResourceActionDefinition {
                            id: "consume-reset-card".into(),
                            display_name: json!({ "en-US": "Use reset card", "zh-CN": "使用重置卡" }),
                            description: json!({
                                "en-US": "Redeem one available Codex reset card.",
                                "zh-CN": "消耗一张可用的 Codex 重置卡。",
                            }),
                            target: "card".into(),
                            destructive: true,
                        },
                    ],
                    can_refresh: true,
                    can_remove: true,
                }],
            },
        }
    }
}

fn chatgpt_account_id(token: &str) -> Option<String> {
    let payload = decode_jwt_payload(token)?;
    payload
        .get("https://api.openai.com/auth")
        .and_then(obj)
        .and_then(|a| text(a.get("chatgpt_account_id")))
        .or_else(|| text(payload.get("chatgpt_account_id")))
}

fn jwt_display_name(token: &str) -> Option<String> {
    let payload = decode_jwt_payload(token)?;
    text(payload.get("email"))
        .or_else(|| {
            payload
                .get("https://api.openai.com/profile")
                .and_then(obj)
                .and_then(|p| text(p.get("email")))
        })
        .or_else(|| text(payload.get("preferred_username")))
        .or_else(|| text(payload.get("name")))
}

fn draft_from_token(
    access_token: String,
    refresh_token: Option<String>,
    account_id: Option<String>,
    display_name: Option<String>,
) -> ResourceDraft {
    let payload = decode_jwt_payload(&access_token);
    let resolved_account = account_id.or_else(|| chatgpt_account_id(&access_token));
    let identity = resolved_account
        .clone()
        .or_else(|| claim(payload.as_ref(), "sub"))
        .or_else(|| claim(payload.as_ref(), "email"))
        .unwrap_or_else(|| token_fingerprint(&access_token));
    let resolved_name = display_name
        .or_else(|| jwt_display_name(&access_token))
        .unwrap_or_else(|| identity.clone());
    let data = AccountData {
        access_token,
        refresh_token,
        account_id: resolved_account,
        display_name: resolved_name,
        quota: None,
    };
    ResourceDraft::ready(
        format!("codex:{identity}"),
        serde_json::to_value(data).unwrap_or(Value::Null),
    )
}

fn account_headers(data: &AccountData) -> Result<reqwest::header::HeaderMap> {
    let acc = data
        .account_id
        .clone()
        .or_else(|| chatgpt_account_id(&data.access_token));
    let mut pairs = vec![
        ("accept", "application/json"),
        ("originator", "codex_cli_rs"),
    ];
    if let Some(ref id) = acc {
        pairs.push(("ChatGPT-Account-Id", id.as_str()));
    }
    header_map(&pairs)
}

fn parse_window(value: Option<&Value>, now: i64) -> Option<QuotaWindow> {
    let map = value.and_then(obj)?;
    let used = number(map.get("used_percent").or_else(|| map.get("usedPercent")));
    let rem = match used {
        Some(u) => Some(clamp_percent(100.0 - u)),
        None => number(
            map.get("remaining_percent")
                .or_else(|| map.get("remainingPercent")),
        )
        .map(clamp_percent),
    };
    let reset_at_ms = parse_timestamp_ms(map.get("reset_at").or_else(|| map.get("resetAt")))
        .or_else(|| {
            number(
                map.get("reset_after_seconds")
                    .or_else(|| map.get("resetAfterSeconds")),
            )
            .map(|s| now + (s * 1000.0) as i64)
        });
    Some(QuotaWindow {
        used_percent: used
            .map(clamp_percent)
            .or_else(|| rem.map(|r| clamp_percent(100.0 - r))),
        remaining_percent: rem,
        reset_at_ms,
    })
}

fn plan_label(value: Option<&Value>) -> Option<String> {
    let plan = text(value)?;
    Some(
        match plan.to_ascii_lowercase().as_str() {
            "plus" => "ChatGPT Plus",
            "pro" => "ChatGPT Pro",
            "team" => "ChatGPT Team",
            "business" => "ChatGPT Business",
            "enterprise" => "ChatGPT Enterprise",
            "free" => "ChatGPT Free",
            "go" => "ChatGPT Go",
            _ => return Some(plan),
        }
        .to_owned(),
    )
}

fn parse_usage(body: &Value) -> AccountQuota {
    let now = now_ms();
    let root = obj(body);
    let rl = root
        .and_then(|r| r.get("rate_limit").or_else(|| r.get("rateLimit")))
        .and_then(obj)
        .or(root);
    let primary = rl.and_then(|r| r.get("primary_window").or_else(|| r.get("primaryWindow")));
    let secondary = rl.and_then(|r| {
        r.get("secondary_window")
            .or_else(|| r.get("secondaryWindow"))
    });
    let weekly = parse_window(secondary.or(primary), now);
    let five_hour = secondary.and_then(|_| parse_window(primary, now));
    let explicit_limit = rl
        .and_then(|r| r.get("limit_reached").or_else(|| r.get("limitReached")))
        .and_then(Value::as_bool);
    let reset_credits = root
        .and_then(|r| {
            r.get("rate_limit_reset_credits")
                .or_else(|| r.get("rateLimitResetCredits"))
        })
        .and_then(obj)
        .and_then(|rc| {
            number(
                rc.get("available_count")
                    .or_else(|| rc.get("availableCount")),
            )
        })
        .map(|n| n.max(0.0).floor() as u64);
    let limit_reached = explicit_limit.unwrap_or_else(|| {
        [weekly.as_ref(), five_hour.as_ref()]
            .into_iter()
            .flatten()
            .any(|w| w.remaining_percent == Some(0.0))
    });
    AccountQuota {
        plan_label: plan_label(root.and_then(|r| r.get("plan_type").or_else(|| r.get("planType")))),
        weekly,
        five_hour,
        reset_credits_available: reset_credits,
        limit_reached,
        updated_at_ms: now,
    }
}

fn quota_state(quota: Option<&AccountQuota>) -> ResourceState {
    let Some(q) = quota else {
        return ResourceState::Ready;
    };
    let now = now_ms();
    let window_cool = |w: Option<&QuotaWindow>| -> Option<i64> {
        let w = w?;
        if w.remaining_percent.is_none_or(|r| r > 0.0) {
            return None;
        }
        if w.reset_at_ms.is_some_and(|at| at <= now) {
            return None;
        }
        Some(w.reset_at_ms.unwrap_or(now + FIVE_HOURS_MS))
    };
    let cooling_until = [
        window_cool(q.weekly.as_ref()),
        window_cool(q.five_hour.as_ref()),
    ]
    .into_iter()
    .flatten()
    .max()
    .or_else(|| q.limit_reached.then_some(now + FIVE_HOURS_MS));
    match cooling_until {
        Some(at) => ResourceState::cooling(at, "ChatGPT quota is exhausted"),
        None => ResourceState::Ready,
    }
}

fn reset_from_error(error: &str, now: i64) -> i64 {
    static RE_AT: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    static RE_AFTER: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    if let Some(m) = RE_AT
        .get_or_init(|| {
            Regex::new(r#"(?i)["']?reset_at["']?\s*[:=]\s*["']?(\d+(?:\.\d+)?)"#).unwrap()
        })
        .captures(error)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())
        .filter(|v| v.is_finite())
    {
        return if m > 10_000_000_000.0 {
            m as i64
        } else {
            (m * 1000.0) as i64
        };
    }
    if let Some(m) = RE_AFTER
        .get_or_init(|| {
            Regex::new(r#"(?i)["']?reset_after_seconds["']?\s*[:=]\s*["']?(\d+(?:\.\d+)?)"#)
                .unwrap()
        })
        .captures(error)
        .and_then(|c| c.get(1))
        .and_then(|m| m.as_str().parse::<f64>().ok())
        .filter(|v| v.is_finite())
    {
        return now + (m * 1000.0) as i64;
    }
    now + FIVE_HOURS_MS
}

fn quota_exhausted_patch(mut data: AccountData, error: &str) -> ResourcePatch {
    let now = now_ms();
    let quota = AccountQuota {
        plan_label: data.quota.as_ref().and_then(|q| q.plan_label.clone()),
        weekly: data.quota.as_ref().and_then(|q| q.weekly.clone()),
        five_hour: Some(QuotaWindow {
            used_percent: Some(100.0),
            remaining_percent: Some(0.0),
            reset_at_ms: Some(reset_from_error(error, now)),
        }),
        reset_credits_available: data.quota.as_ref().and_then(|q| q.reset_credits_available),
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

fn is_quota_text(msg: &str, status: Option<u16>) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("insufficient_quota")
        || lower.contains("usage_limit_reached")
        || lower.contains("exceeded your current quota")
        || lower.contains("quota_exceeded")
        || lower.contains("5-hour")
        || lower.contains("5 hour")
        || ((status == Some(429) || lower.contains("429"))
            && (lower.contains("quota")
                || lower.contains("usage_limit")
                || lower.contains("insufficient")))
}

async fn fetch_reset_credits(
    client: &reqwest::Client,
    data: &AccountData,
) -> Result<(Vec<ResourceActionCard>, usize)> {
    if data
        .account_id
        .as_deref()
        .or_else(|| {
            chatgpt_account_id(&data.access_token)
                .as_deref()
                .map(|_| "")
        })
        .is_none()
        && chatgpt_account_id(&data.access_token).is_none()
    {
        return Err(Error::Config(
            "ChatGPT account is missing its account ID".into(),
        ));
    }
    let headers = account_headers(data)?;
    let (status, body) = send_text(
        client
            .get(RESET_CREDITS_URL)
            .bearer_auth(&data.access_token)
            .headers(headers),
    )
    .await?;
    if !(200..300).contains(&status) {
        return Err(Error::Provider(format!(
            "Codex reset card lookup failed (HTTP {status}): {body}"
        )));
    }
    let parsed: Value = serde_json::from_str(&body)
        .map_err(|_| Error::Provider("Codex reset card lookup returned invalid JSON".into()))?;
    let root = obj(&parsed);
    let mut cards = Vec::new();
    if let Some(arr) = root
        .and_then(|r| r.get("credits"))
        .and_then(Value::as_array)
    {
        for (idx, raw) in arr.iter().enumerate() {
            let Some(c) = obj(raw) else { continue };
            let Some(id) = text(c.get("id")) else {
                continue;
            };
            let reset_type = first_text(c, &["reset_type", "resetType"]);
            let title = text(c.get("title"))
                .or_else(|| reset_type.clone())
                .unwrap_or_else(|| format!("Codex reset card {}", idx + 1));
            let fields = reset_type
                .map(|rt| {
                    vec![ResourceActionField {
                        id: "reset-type".into(),
                        label: json!({ "en-US": "Reset type", "zh-CN": "重置类型" }),
                        value: rt,
                    }]
                })
                .unwrap_or_default();
            cards.push(ResourceActionCard {
                id,
                title: Value::String(title),
                status: text(c.get("status")).map(Value::String),
                granted_at_ms: parse_timestamp_ms(
                    c.get("granted_at").or_else(|| c.get("grantedAt")),
                ),
                expires_at_ms: parse_timestamp_ms(
                    c.get("expires_at").or_else(|| c.get("expiresAt")),
                ),
                fields,
            });
        }
    }
    let available_count = root
        .and_then(|r| number(r.get("available_count").or_else(|| r.get("availableCount"))))
        .map(|n| n.max(0.0).floor() as usize)
        .unwrap_or_else(|| {
            cards
                .iter()
                .filter(|c| c.status.as_ref().and_then(Value::as_str) == Some("available"))
                .count()
        });
    Ok((cards, available_count))
}

fn action_desc(count: usize) -> Value {
    json!({
        "en-US": format!("{count} reset card{} available", if count == 1 { "" } else { "s" }),
        "zh-CN": format!("可用重置卡 {count} 张"),
    })
}

fn parse_error_code(map: &Map<String, Value>) -> String {
    if let Some(s) = map.get("error").and_then(Value::as_str) {
        return s.to_owned();
    }
    if let Some(nested) = map.get("error").and_then(obj) {
        if let Some(c) = first_text(nested, &["code", "type"]) {
            return c;
        }
    }
    first_text(map, &["status", "state"]).unwrap_or_default()
}

fn parse_error_message(map: &Map<String, Value>) -> Option<String> {
    first_text(map, &["error_description", "message"]).or_else(|| {
        map.get("error")
            .and_then(obj)
            .and_then(|e| text(e.get("message")))
    })
}

impl NativePlugin for CodexPlugin {
    fn definition(&self) -> &PluginDefinition {
        &self.definition
    }

    fn present(&self, resource: &ResourceRecord) -> ResourcePresentation {
        let Ok(data) = serde_json::from_value::<AccountData>(resource.private_data.clone()) else {
            return ResourcePresentation {
                display_name: "ChatGPT account".into(),
                ..Default::default()
            };
        };
        let mut metrics = Vec::new();
        if let Some(q) = &data.quota {
            if let Some(w) = &q.weekly {
                if let Some(rem) = w.remaining_percent {
                    metrics.push(ResourceMetric::new(
                        "weekly",
                        json!({ "en-US": "Weekly quota", "zh-CN": "周额度" }),
                        "percent",
                        rem,
                        w.reset_at_ms,
                    ));
                }
            }
            if let Some(f) = &q.five_hour {
                if let Some(rem) = f.remaining_percent {
                    metrics.push(ResourceMetric::new(
                        "five-hour",
                        json!({ "en-US": "5-hour window", "zh-CN": "5 小时窗口" }),
                        "percent",
                        rem,
                        f.reset_at_ms,
                    ));
                }
            }
            if let Some(rc) = q.reset_credits_available {
                metrics.push(ResourceMetric::new(
                    "reset-credits",
                    json!({ "en-US": "Reset cards", "zh-CN": "重置卡" }),
                    "count",
                    rc as f64,
                    None,
                ));
            }
        }
        ResourcePresentation {
            display_name: jwt_display_name(&data.access_token).unwrap_or(data.display_name),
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
                    .json(&json!({ "client_id": CLIENT_ID })),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(Error::Provider(format!(
                    "Failed to request OpenAI Codex device code (HTTP {status}): {body}"
                )));
            }
            let map = parse_json_object(&body);
            let device_auth_id =
                first_text(&map, &["device_auth_id", "device_code"]).ok_or_else(|| {
                    Error::Provider(
                        "OpenAI Codex device authorization response is incomplete".into(),
                    )
                })?;
            let user_code = first_text(&map, &["user_code", "usercode"]).ok_or_else(|| {
                Error::Provider("OpenAI Codex device authorization response is incomplete".into())
            })?;
            let expires_in = number(map.get("expires_in")).unwrap_or(900.0).max(1.0) as i64;
            let interval = number(map.get("interval")).unwrap_or(5.0).max(1.0) as i64;
            Ok(DeviceBegin {
                session: json!({ "deviceAuthId": device_auth_id, "userCode": user_code }),
                user_code,
                verification_url: VERIFICATION_URI.into(),
                verification_url_complete: Some(VERIFICATION_URI.into()),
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
            let device_auth_id = text(session.get("deviceAuthId"))
                .ok_or_else(|| Error::Config("Codex OAuth session is invalid".into()))?;
            let user_code = text(session.get("userCode"))
                .ok_or_else(|| Error::Config("Codex OAuth session is invalid".into()))?;
            let (status, body) = send_text(
                client
                    .post(DEVICE_TOKEN_URL)
                    .header("accept", "application/json")
                    .json(&json!({
                        "device_auth_id": device_auth_id,
                        "user_code": user_code,
                    })),
            )
            .await?;
            if status == 403 || status == 404 {
                return Ok(DevicePoll::Pending);
            }
            let map = parse_json_object(&body);
            let code = parse_error_code(&map);
            let message = parse_error_message(&map);
            let msg_lower = message.as_deref().unwrap_or("").to_ascii_lowercase();
            if matches!(
                code.as_str(),
                "authorization_pending"
                    | "pending"
                    | "waiting"
                    | "in_progress"
                    | "device_authorization_pending"
            ) || msg_lower.contains("authorization is pending")
                || msg_lower.contains("authorization_pending")
                || msg_lower.contains("device authorization is pending")
            {
                return Ok(DevicePoll::Pending);
            }
            if code == "slow_down" {
                return Ok(DevicePoll::SlowDown);
            }
            if matches!(code.as_str(), "expired_token" | "expired") {
                return Ok(DevicePoll::Failed(
                    message.unwrap_or_else(|| "Device authorization code expired".into()),
                ));
            }
            if matches!(code.as_str(), "access_denied" | "denied") {
                return Ok(DevicePoll::Denied(message));
            }
            if let Some(direct) = text(map.get("access_token")) {
                return Ok(DevicePoll::Completed(vec![draft_from_token(
                    direct,
                    text(map.get("refresh_token")),
                    None,
                    None,
                )]));
            }
            if (200..300).contains(&status) {
                if let (Some(auth_code), Some(verifier)) = (
                    text(map.get("authorization_code")),
                    text(map.get("code_verifier")),
                ) {
                    let (ex_status, ex_body) = send_text(
                        client
                            .post(OAUTH_TOKEN_URL)
                            .header("accept", "application/json")
                            .form(&[
                                ("grant_type", "authorization_code"),
                                ("code", &auth_code),
                                ("redirect_uri", REDIRECT_URI),
                                ("client_id", CLIENT_ID),
                                ("code_verifier", &verifier),
                            ]),
                    )
                    .await?;
                    let ex_map = parse_json_object(&ex_body);
                    let Some(access_token) = text(ex_map.get("access_token")) else {
                        return Ok(DevicePoll::Failed(
                            parse_error_message(&ex_map).unwrap_or_else(|| {
                                format!("Failed to exchange Codex authorization code (HTTP {ex_status})")
                            }),
                        ));
                    };
                    return Ok(DevicePoll::Completed(vec![draft_from_token(
                        access_token,
                        text(ex_map.get("refresh_token")),
                        None,
                        None,
                    )]));
                }
            }
            if code.is_empty() && !map.contains_key("error") && status >= 400 {
                return Ok(DevicePoll::Pending);
            }
            Ok(DevicePoll::Failed(message.unwrap_or_else(|| {
                if code.is_empty() {
                    format!("Codex device authorization failed (HTTP {status})")
                } else {
                    format!("OAuth error: {code}")
                }
            })))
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
                                            "OPENAI_API_KEY",
                                        ],
                                    )
                                });
                        let Some(access_token) = access else { return };
                        let refresh = first_text(tokens, &["refresh_token", "refreshToken"])
                            .or_else(|| first_text(item, &["refresh_token", "refreshToken"]));
                        let account_id =
                            first_text(tokens, &["account_id", "accountId", "chatgpt_account_id"])
                                .or_else(|| {
                                    first_text(
                                        item,
                                        &["account_id", "accountId", "chatgpt_account_id"],
                                    )
                                });
                        let id_token = first_text(tokens, &["id_token", "idToken"])
                            .or_else(|| first_text(item, &["id_token", "idToken"]));
                        let display =
                            first_text(item, &["email", "display_name", "displayName", "name"])
                                .or_else(|| {
                                    first_text(
                                        tokens,
                                        &["email", "display_name", "displayName", "name"],
                                    )
                                })
                                .or_else(|| id_token.as_deref().and_then(jwt_display_name));
                        resources.push(draft_from_token(
                            access_token,
                            refresh,
                            account_id,
                            display,
                        ));
                    },
                );
                if resources.len() == before {
                    warnings.push(format!("{}: no ChatGPT access token found", file.name));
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
                    Error::Config("ChatGPT account resource is missing its access token".into())
                })?;
            let headers = account_headers(&data)?;
            let (status, body) = send_text(
                client
                    .get(USAGE_URL)
                    .bearer_auth(&data.access_token)
                    .headers(headers),
            )
            .await?;
            if !(200..300).contains(&status) {
                if status == 401 {
                    return Ok(ResourcePatch {
                        private_data: None,
                        state: Some(ResourceState::invalid(
                            "ChatGPT authorization expired; sign in again",
                        )),
                    });
                }
                return Err(Error::Provider(format!(
                    "Codex usage lookup failed (HTTP {status}): {body}"
                )));
            }
            let parsed: Value = serde_json::from_str(&body)
                .map_err(|_| Error::Provider("Codex usage lookup returned invalid JSON".into()))?;
            let quota = parse_usage(&parsed);
            let state = quota_state(Some(&quota));
            data.quota = Some(quota);
            Ok(ResourcePatch {
                private_data: Some(serde_json::to_value(data)?),
                state: Some(state),
            })
        })
    }

    fn run_action<'a>(
        &'a self,
        resource: &'a ResourceRecord,
        action_id: &'a str,
        input: Value,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ResourceActionResult>> {
        Box::pin(async move {
            let data: AccountData =
                serde_json::from_value(resource.private_data.clone()).map_err(|_| {
                    Error::Config("ChatGPT account resource is missing its access token".into())
                })?;
            match action_id {
                "list-reset-cards" => {
                    let (cards, count) = fetch_reset_credits(client, &data).await?;
                    Ok(ResourceActionResult {
                        title: json!({ "en-US": "Codex reset cards", "zh-CN": "Codex 重置卡" }),
                        description: Some(action_desc(count)),
                        cards,
                        patch: None,
                    })
                }
                "consume-reset-card" => {
                    let credit_id = obj(&input)
                        .and_then(|m| first_text(m, &["creditId", "cardId"]))
                        .ok_or_else(|| Error::Config("A reset card ID is required".into()))?;
                    let (cards, _) = fetch_reset_credits(client, &data).await?;
                    let found = cards.iter().any(|c| {
                        c.id == credit_id
                            && c.status.as_ref().and_then(Value::as_str) == Some("available")
                    });
                    if !found {
                        return Err(Error::Config(
                            "The selected reset card is not available".into(),
                        ));
                    }
                    let headers = account_headers(&data)?;
                    let (status, body) = send_text(
                        client
                            .post(RESET_CREDITS_CONSUME_URL)
                            .bearer_auth(&data.access_token)
                            .headers(headers)
                            .json(&json!({
                                "credit_id": credit_id,
                                "redeem_request_id": uuid::Uuid::new_v4().to_string(),
                            })),
                    )
                    .await?;
                    if !(200..300).contains(&status) {
                        return Err(Error::Provider(format!(
                            "Codex reset card consumption failed (HTTP {status}): {body}"
                        )));
                    }
                    let patch = self.refresh(resource, client).await?;
                    let next_data = patch
                        .private_data
                        .as_ref()
                        .and_then(|v| serde_json::from_value::<AccountData>(v.clone()).ok())
                        .unwrap_or(data);
                    let (refreshed_cards, count) = fetch_reset_credits(client, &next_data).await?;
                    Ok(ResourceActionResult {
                        title: json!({ "en-US": "Codex reset card used", "zh-CN": "Codex 重置卡已使用" }),
                        description: Some(action_desc(count)),
                        cards: refreshed_cards,
                        patch: Some(patch),
                    })
                }
                other => Err(Error::Config(format!("unknown Codex action: {other}"))),
            }
        })
    }

    fn list_models<'a>(
        &'a self,
        resource: Option<&'a ResourceRecord>,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<Vec<StoredModel>>> {
        Box::pin(async move {
            let record = resource.ok_or_else(|| {
                Error::Config("add a ChatGPT account before syncing Codex models".into())
            })?;
            let data: AccountData =
                serde_json::from_value(record.private_data.clone()).map_err(|_| {
                    Error::Config("ChatGPT account resource is missing its access token".into())
                })?;
            let headers = account_headers(&data)?;
            let (status, body) = send_text(
                client
                    .get(MODELS_URL)
                    .bearer_auth(&data.access_token)
                    .headers(headers),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(Error::Provider(format!(
                    "Codex model discovery failed (HTTP {status}): {body}"
                )));
            }
            let parsed: Value = serde_json::from_str(&body).map_err(|_| {
                Error::Provider("Codex model discovery returned invalid JSON".into())
            })?;
            let root = obj(&parsed);
            let source = root
                .and_then(|r| r.get("models").or_else(|| r.get("data")))
                .unwrap_or(&parsed)
                .as_array()
                .ok_or_else(|| {
                    Error::Provider(
                        "Codex model discovery response does not contain a model list".into(),
                    )
                })?;
            let mut seen = HashSet::new();
            let mut models = Vec::new();
            for raw in source {
                let Some(m) = obj(raw) else { continue };
                if m.get("supported_in_api").and_then(Value::as_bool) == Some(false)
                    || m.get("supportedInApi").and_then(Value::as_bool) == Some(false)
                {
                    continue;
                }
                if text(m.get("visibility")).is_some_and(|v| v.eq_ignore_ascii_case("hidden")) {
                    continue;
                }
                let Some(id) = first_text(m, &["slug", "id", "model", "name"]) else {
                    continue;
                };
                if !seen.insert(id.clone()) {
                    continue;
                }
                let efforts: Vec<String> = [
                    "supported_reasoning_levels",
                    "supportedReasoningLevels",
                    "reasoning_levels",
                    "reasoningLevels",
                    "supported_reasoning_efforts",
                    "supportedReasoningEfforts",
                    "reasoning_efforts",
                    "reasoningEfforts",
                ]
                .into_iter()
                .find_map(|k| m.get(k).and_then(Value::as_array))
                .map(|arr| {
                    let mut uniq = HashSet::new();
                    arr.iter()
                        .filter_map(|item| {
                            item.as_str()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                                .map(str::to_owned)
                                .or_else(|| {
                                    obj(item).and_then(|o| {
                                        first_text(o, &["effort", "id", "value", "name"])
                                    })
                                })
                        })
                        .filter(|v| uniq.insert(v.clone()))
                        .collect()
                })
                .unwrap_or_default();
                let display_name = first_text(m, &["display_name", "displayName", "title", "name"])
                    .unwrap_or_else(|| id.clone());
                let mut model = StoredModel::new(id, display_name);
                model.description = text(m.get("description"));
                model.max_output_tokens = positive_u64(
                    m.get("max_output_tokens")
                        .or_else(|| m.get("maxOutputTokens"))
                        .or_else(|| m.get("max_completion_tokens"))
                        .or_else(|| m.get("maxCompletionTokens")),
                );
                model.images = true;
                model.private_data = json!({ "reasoningEfforts": efforts });
                models.push(model);
            }
            if let Some(default_model) = root.and_then(|r| {
                [
                    "default_model",
                    "defaultModel",
                    "default_model_slug",
                    "defaultModelSlug",
                    "primary_model",
                    "primaryModel",
                ]
                .into_iter()
                .find_map(|k| {
                    r.get(k).and_then(|v| {
                        text(Some(v)).or_else(|| {
                            obj(v).and_then(|o| first_text(o, &["slug", "id", "model", "name"]))
                        })
                    })
                })
            }) {
                models.sort_by_key(|m| m.id != default_model);
            }
            if models.is_empty() {
                return Err(Error::Provider(
                    "Codex model discovery returned no supported models".into(),
                ));
            }
            Ok(models)
        })
    }

    fn request_url(&self, _model: &StoredModel) -> String {
        RESPONSES_URL.into()
    }

    fn invoke<'a>(&'a self, mut input: InvokeInput) -> BoxFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            let Some(record) = input.resource.take() else {
                return ProviderOutcome::RequestError {
                    message: "add a ChatGPT account before calling Codex".into(),
                    patch: None,
                };
            };
            let data: AccountData = match serde_json::from_value(record.private_data.clone()) {
                Ok(v) => v,
                Err(_) => {
                    return ProviderOutcome::ResourceError {
                        message: "ChatGPT account resource is missing its access token".into(),
                        patch: Some(ResourcePatch {
                            private_data: None,
                            state: Some(ResourceState::invalid(
                                "ChatGPT account resource is missing its access token",
                            )),
                        }),
                    }
                }
            };
            let allowed_efforts: Vec<String> = input
                .model
                .private_data
                .get("reasoningEfforts")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(effort) = input.invocation.request.model.reasoning.effort.as_deref() {
                if !allowed_efforts.iter().any(|e| e == effort) {
                    input.invocation.request.model.reasoning.effort = None;
                }
            }
            let fast = input.invocation.request.model.latency == ModelLatency::Fast;
            let cache_key = input.invocation.conversation_id.clone();
            input.invocation.request.model.model_id = input.model.id.clone();
            input.invocation.request.model.max_output_tokens = None;

            let mut pairs = vec![("originator", "codex_cli_rs")];
            let acc_id = chatgpt_account_id(&data.access_token);
            if let Some(ref id) = acc_id {
                pairs.push(("ChatGPT-Account-Id", id.as_str()));
            }
            if !cache_key.is_empty() {
                pairs.push(("session-id", cache_key.as_str()));
                pairs.push(("thread-id", cache_key.as_str()));
                pairs.push(("x-client-request-id", cache_key.as_str()));
            }
            let headers = match header_map(&pairs) {
                Ok(h) => h,
                Err(e) => {
                    return ProviderOutcome::RequestError {
                        message: e.to_string(),
                        patch: None,
                    }
                }
            };
            let cache_for_body = cache_key.clone();
            let hooks = Hooks {
                body: Some(Arc::new(move |body: &mut Value| {
                    let Some(map) = body.as_object_mut() else {
                        return Ok(());
                    };
                    map.insert("store".into(), Value::Bool(false));
                    map.remove("max_output_tokens");
                    if !cache_for_body.is_empty() {
                        map.insert("prompt_cache_key".into(), json!(cache_for_body));
                    }
                    if fast {
                        map.insert("service_tier".into(), json!("priority"));
                    }
                    Ok(())
                })),
                frames: None,
            };

            match stream_via_builtin(
                ProviderKind::OpenAiResponses,
                RESPONSES_URL.into(),
                data.access_token.clone(),
                headers,
                hooks,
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
                        if failure.status == 401 {
                            return ProviderOutcome::ResourceError {
                                message: failure.message,
                                patch: Some(ResourcePatch {
                                    private_data: None,
                                    state: Some(ResourceState::invalid(
                                        "ChatGPT authorization expired; sign in again",
                                    )),
                                }),
                            };
                        }
                        if is_quota_text(&failure.body, Some(failure.status)) {
                            return ProviderOutcome::ResourceError {
                                message: failure.message,
                                patch: Some(quota_exhausted_patch(data, &failure.body)),
                            };
                        }
                        return ProviderOutcome::RequestError {
                            message: failure.message,
                            patch: None,
                        };
                    }
                    let msg = error.to_string();
                    if is_quota_text(&msg, None) {
                        return ProviderOutcome::ResourceError {
                            message: msg.clone(),
                            patch: Some(quota_exhausted_patch(data, &msg)),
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
