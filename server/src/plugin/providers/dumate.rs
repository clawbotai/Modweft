//! Native DuMate enterprise auth provider.
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::{
    config::{Hooks, ProviderKind},
    model::ModelLatency,
    plugin::{
        common::{obj, parse_timestamp_ms, send_text, text, HttpFailure},
        descriptor::{
            icon_data_url, include_icon, ImportDefinition, PluginDefinition, ProviderDefinition,
            ResourceDefinition, ResourcePresentation,
        },
        local_import::LocalImportSource,
        state::{
            now_ms, ResourceDraft, ResourcePatch, ResourceRecord, ResourceState, StoredModel,
            REFRESH_LOCKS,
        },
    },
    Error, Result,
};

use super::{
    header_map, stream_via_builtin, BoxFuture, ImportFile, ImportOutcome, InvokeInput,
    NativePlugin, ProviderOutcome,
};

const PLUGIN_ID: &str = "dev.cursorbyok.plugins.dumate-auth";
const RESOURCE_TYPE: &str = "dumate-account";
const USER_AGENT: &str = "DumateApp/1.0.88.419";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountData {
    api_base_url: String,
    session_id: String,
    user_id: String,
    display_name: String,
    tenant_name: String,
    access_token: Option<String>,
    expires_at_ms: Option<i64>,
}

pub(crate) struct DuMatePlugin {
    definition: PluginDefinition,
}

impl DuMatePlugin {
    pub fn new() -> Self {
        Self {
            definition: PluginDefinition {
                id: PLUGIN_ID,
                name: "DuMate",
                version: "0.2.1",
                author: None,
                icon: include_icon!("dumate"),
                providers: vec![ProviderDefinition {
                    id: "dumate".into(),
                    display_name: json!("DuMate"),
                    description: json!({
                        "zh-CN": "使用 DuMate 企业账号的预置模型。",
                        "en-US": "Use preset models from a DuMate enterprise account.",
                    }),
                    provider_type: "dumate".into(),
                    resource_type: Some(RESOURCE_TYPE.into()),
                    has_models: true,
                }],
                resources: vec![ResourceDefinition {
                    resource_type: RESOURCE_TYPE.into(),
                    display_name: json!({ "zh-CN": "DuMate 账号", "en-US": "DuMate accounts" }),
                    add: vec![],
                    import: Some(ImportDefinition {
                        display_name: json!({
                            "zh-CN": "从本机 DuMate 添加",
                            "en-US": "Add from DuMate on this Mac",
                        }),
                        description: json!({
                            "zh-CN": "先在 DuMate 中登录企业账号，再点击下方按钮。将自动添加当前账号并同步可用模型。",
                            "en-US": "Sign in to your enterprise account in DuMate, then click below to add the current account and sync its models automatically.",
                        }),
                        accept: vec![],
                        multiple: false,
                        local_source: Some(LocalImportSource::DuMate),
                    }),
                    actions: vec![],
                    can_refresh: true,
                    can_remove: true,
                }],
            },
        }
    }
}

fn required(value: Option<&Value>, field: &str) -> Result<String> {
    text(value).ok_or_else(|| Error::Config(format!("DuMate 缺少{field}")))
}

fn gateway_url(value: Option<&Value>) -> Result<String> {
    let raw = required(value, "网关地址")?;
    let url =
        url::Url::parse(&raw).map_err(|_| Error::Config("DuMate 模型网关地址不受支持".into()))?;
    let valid = url.scheme() == "https"
        && url.host_str() == Some("dumate-svc.baidu.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && url.path().starts_with("/gateway/apis/")
        && url.path().ends_with("/chat/completions");
    if !valid {
        return Err(Error::Config("DuMate 模型网关地址不受支持".into()));
    }
    Ok(url.to_string())
}

fn parse_credential(value: &Value) -> Result<(String, String)> {
    let map = obj(value).ok_or_else(|| Error::Config("DuMate 缺少企业地址".into()))?;
    let base = required(map.get("apiBaseUrl"), "企业地址")?
        .trim_end_matches('/')
        .to_owned();
    let host_ok = base
        .strip_prefix("https://")
        .and_then(|rest| rest.strip_suffix(".dumate.cn"))
        .is_some_and(|sub| {
            !sub.is_empty()
                && sub
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        });
    if !host_ok {
        return Err(Error::Config(
            "DuMate 企业地址必须为 HTTPS 的企业租户域名".into(),
        ));
    }
    let session_id = required(map.get("sessionId"), "会话")?;
    if session_id.bytes().any(|b| {
        b.is_ascii_whitespace() || b <= 0x1f || b == 0x7f || matches!(b, b';' | b',' | b'"' | b'\\')
    }) {
        return Err(Error::Config("DuMate 会话包含非法字符".into()));
    }
    Ok((base, session_id))
}

async fn console_request(
    client: &reqwest::Client,
    api_base_url: &str,
    session_id: &str,
    path: &str,
    post_body: Option<&str>,
) -> std::result::Result<Map<String, Value>, HttpFailure> {
    let url = format!("{api_base_url}/api/dumate-enterprise/app/v1/{path}");
    let mut req = match post_body {
        Some(body) => client.post(url).body(body.to_owned()),
        None => client.get(url),
    };
    req = req
        .header("accept", "application/json")
        .header("content-type", "application/json")
        .header(
            "cookie",
            format!("dumate_enterprise_sessionid={session_id}"),
        )
        .header("user-agent", USER_AGENT);
    let (status, body) = send_text(req)
        .await
        .map_err(|e| HttpFailure::new(0, "", e.to_string()))?;
    if !(200..300).contains(&status) {
        let msg = if status == 401 || status == 403 {
            "DuMate 登录已失效，请在 DuMate 中重新登录，然后重新添加账号"
        } else {
            "DuMate 控制台请求失败"
        };
        return Err(HttpFailure::new(status, body, msg));
    }
    serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .ok_or_else(|| HttpFailure::new(status, body, "DuMate 控制台响应格式错误"))
}

async fn refresh_token(
    client: &reqwest::Client,
    mut data: AccountData,
) -> std::result::Result<AccountData, HttpFailure> {
    let body = console_request(
        client,
        &data.api_base_url,
        &data.session_id,
        "user_token",
        None,
    )
    .await?;
    let token = required(body.get("token"), "网关令牌")
        .map_err(|e| HttpFailure::new(200, "", e.to_string()))?;
    let expires_at_ms = parse_timestamp_ms(body.get("expiredAt"))
        .filter(|&at| at > now_ms())
        .ok_or_else(|| HttpFailure::new(200, "", "DuMate 网关令牌有效期无效"))?;
    data.access_token = Some(token);
    data.expires_at_ms = Some(expires_at_ms);
    Ok(data)
}

fn classify_failure(failure: HttpFailure) -> ProviderOutcome {
    if failure.status == 401 || failure.status == 403 {
        return ProviderOutcome::ResourceError {
            message: failure.message,
            patch: Some(ResourcePatch {
                private_data: None,
                state: Some(ResourceState::invalid(
                    "DuMate 鉴权失败，请在 DuMate 中重新登录，然后重新添加账号",
                )),
            }),
        };
    }
    if failure.status == 429 {
        return ProviderOutcome::ResourceError {
            message: failure.message,
            patch: Some(ResourcePatch {
                private_data: None,
                state: Some(ResourceState::cooling(now_ms() + 60_000, "DuMate 请求限流")),
            }),
        };
    }
    ProviderOutcome::RequestError {
        message: failure.message,
        patch: None,
    }
}

async fn refresh_under_lock(
    state: &crate::plugin::state::PluginStateStore,
    client: &reqwest::Client,
    resource_id: &str,
    mut data: AccountData,
    failed_token: Option<&str>,
) -> std::result::Result<AccountData, HttpFailure> {
    let _guard = REFRESH_LOCKS.acquire(PLUGIN_ID, resource_id).await;
    if let Ok(Some(latest)) = state.resource(PLUGIN_ID, RESOURCE_TYPE, resource_id).await {
        if let Ok(latest_data) = serde_json::from_value::<AccountData>(latest.private_data) {
            let fresh = latest_data.access_token.is_some()
                && latest_data
                    .expires_at_ms
                    .is_some_and(|exp| exp > now_ms() + 60_000);
            let rotated =
                failed_token.is_none_or(|old| latest_data.access_token.as_deref() != Some(old));
            if fresh && rotated {
                return Ok(latest_data);
            }
            data = latest_data;
        }
    }
    let fresh = refresh_token(client, data).await?;
    if let Ok(pd) = serde_json::to_value(&fresh) {
        let _ = state
            .apply_patch(
                PLUGIN_ID,
                RESOURCE_TYPE,
                resource_id,
                ResourcePatch {
                    private_data: Some(pd),
                    state: Some(ResourceState::Ready),
                },
            )
            .await;
    }
    Ok(fresh)
}

impl NativePlugin for DuMatePlugin {
    fn definition(&self) -> &PluginDefinition {
        &self.definition
    }

    fn present(&self, resource: &ResourceRecord) -> ResourcePresentation {
        match serde_json::from_value::<AccountData>(resource.private_data.clone()) {
            Ok(data) => ResourcePresentation {
                display_name: data.display_name,
                description: json!(data.tenant_name),
                metrics: vec![],
            },
            Err(_) => ResourcePresentation {
                display_name: "DuMate account".into(),
                ..Default::default()
            },
        }
    }

    fn refresh<'a>(
        &'a self,
        resource: &'a ResourceRecord,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ResourcePatch>> {
        Box::pin(async move {
            let data: AccountData = serde_json::from_value(resource.private_data.clone())
                .map_err(|_| Error::Config("DuMate 账号数据无效".into()))?;
            match refresh_token(client, data).await {
                Ok(updated) => Ok(ResourcePatch {
                    private_data: Some(serde_json::to_value(updated)?),
                    state: Some(ResourceState::Ready),
                }),
                Err(f) if f.status == 401 || f.status == 403 => Ok(ResourcePatch {
                    private_data: None,
                    state: Some(ResourceState::invalid(
                        "请在 DuMate 中重新登录，然后重新添加账号",
                    )),
                }),
                Err(f) => Err(Error::Provider(f.message)),
            }
        })
    }

    fn import_files<'a>(
        &'a self,
        files: Vec<ImportFile>,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<ImportOutcome>> {
        Box::pin(async move {
            let mut resources = Vec::new();
            for file in files {
                let parsed: Value = serde_json::from_str(&file.content)
                    .map_err(|_| Error::Config("DuMate 凭证 JSON 无效".into()))?;
                let (api_base_url, session_id) = parse_credential(&parsed)?;
                let user = console_request(client, &api_base_url, &session_id, "user", None)
                    .await
                    .map_err(|f| Error::Provider(f.message))?;
                let user_id = required(user.get("userId"), "账号标识")?;
                let data = AccountData {
                    api_base_url: api_base_url.clone(),
                    session_id,
                    user_id: user_id.clone(),
                    display_name: required(user.get("displayName"), "账号名称")?,
                    tenant_name: required(user.get("tenantName"), "企业名称")?,
                    access_token: None,
                    expires_at_ms: None,
                };
                resources.push(ResourceDraft::ready(
                    format!("dumate:{api_base_url}:{user_id}"),
                    serde_json::to_value(data)?,
                ));
            }
            Ok(ImportOutcome {
                resources,
                warnings: vec![],
            })
        })
    }

    fn list_models<'a>(
        &'a self,
        resource: Option<&'a ResourceRecord>,
        client: &'a reqwest::Client,
    ) -> BoxFuture<'a, Result<Vec<StoredModel>>> {
        Box::pin(async move {
            let record = resource.ok_or_else(|| Error::Config("请先导入 DuMate 账号".into()))?;
            let data: AccountData = serde_json::from_value(record.private_data.clone())
                .map_err(|_| Error::Config("DuMate 账号数据无效".into()))?;
            let body = console_request(
                client,
                &data.api_base_url,
                &data.session_id,
                "model/list-all",
                Some("{}"),
            )
            .await
            .map_err(|f| Error::Provider(f.message))?;
            let items = body
                .get("items")
                .and_then(Value::as_array)
                .ok_or_else(|| Error::Provider("DuMate 模型目录响应缺少 items".into()))?;
            if let Some(total) = body.get("totalCount").and_then(Value::as_u64) {
                if total as usize > items.len() {
                    return Err(Error::Provider(
                        "DuMate 模型目录未完整返回，无法同步".into(),
                    ));
                }
            }
            let mut models = Vec::new();
            for raw in items {
                let item = obj(raw)
                    .ok_or_else(|| Error::Provider("DuMate 模型目录条目格式错误".into()))?;
                if item.get("modelSource").and_then(Value::as_str) != Some("preset")
                    || item.get("accessStatus").and_then(Value::as_str) != Some("Running")
                    || item.get("apiProtocol").and_then(Value::as_str) != Some("openai")
                {
                    continue;
                }
                let category = item.get("modelCategory").and_then(Value::as_str);
                if !matches!(category, Some("LLM" | "ITT")) {
                    continue;
                }
                let mut model = StoredModel::new(
                    required(item.get("modelID"), "模型标识")?,
                    required(item.get("modelName"), "模型名称")?,
                );
                model.description = item
                    .get("modelDescription")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                model.max_output_tokens = item
                    .get("maxOutputTokens")
                    .and_then(Value::as_u64)
                    .filter(|&v| v > 0);
                model.images = category == Some("ITT");
                model.private_data = json!({ "url": gateway_url(item.get("url"))? });
                models.push(model);
            }
            Ok(models)
        })
    }

    fn request_url(&self, model: &StoredModel) -> String {
        model
            .private_data
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("https://dumate-svc.baidu.com")
            .to_owned()
    }

    fn invoke<'a>(&'a self, mut input: InvokeInput) -> BoxFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            let Some(record) = input.resource.take() else {
                return ProviderOutcome::RequestError {
                    message: "请先导入 DuMate 账号".into(),
                    patch: None,
                };
            };
            let mut data: AccountData = match serde_json::from_value(record.private_data.clone()) {
                Ok(v) => v,
                Err(_) => {
                    return ProviderOutcome::RequestError {
                        message: "DuMate 账号数据无效".into(),
                        patch: None,
                    }
                }
            };
            let url = match gateway_url(input.model.private_data.get("url")) {
                Ok(u) => u,
                Err(e) => {
                    return ProviderOutcome::RequestError {
                        message: e.to_string(),
                        patch: None,
                    }
                }
            };
            if data.access_token.is_none()
                || data
                    .expires_at_ms
                    .is_none_or(|exp| exp <= now_ms() + 60_000)
            {
                match refresh_under_lock(&input.state, &input.client, &record.id, data, None).await
                {
                    Ok(fresh) => data = fresh,
                    Err(f) => return classify_failure(f),
                }
            }

            input.invocation.request.model.model_id = input.model.id.clone();
            input.invocation.request.model.reasoning.effort = None;
            input.invocation.request.model.latency = ModelLatency::Standard;

            let make_hooks = || Hooks {
                body: Some(std::sync::Arc::new(|body: &mut Value| {
                    if let Some(map) = body.as_object_mut() {
                        map.remove("prompt_cache_key");
                    }
                    Ok(())
                })),
                frames: None,
            };

            for attempt in 0..2 {
                let token = data.access_token.clone().unwrap_or_default();
                let headers = match header_map(&[
                    ("x-dumate-prd-source", "enterprise"),
                    ("user-agent", USER_AGENT),
                ]) {
                    Ok(h) => h,
                    Err(e) => {
                        return ProviderOutcome::RequestError {
                            message: e.to_string(),
                            patch: None,
                        }
                    }
                };
                match stream_via_builtin(
                    ProviderKind::OpenAiChat,
                    url.clone(),
                    token.clone(),
                    headers,
                    make_hooks(),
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
                            if failure.status == 401 && !emitted && attempt == 0 {
                                match refresh_under_lock(
                                    &input.state,
                                    &input.client,
                                    &record.id,
                                    data,
                                    Some(&token),
                                )
                                .await
                                {
                                    Ok(fresh) => {
                                        data = fresh;
                                        continue;
                                    }
                                    Err(f) => return classify_failure(f),
                                }
                            }
                            return classify_failure(failure);
                        }
                        return ProviderOutcome::RequestError {
                            message: error.to_string(),
                            patch: None,
                        };
                    }
                }
            }
            unreachable!()
        })
    }
}
