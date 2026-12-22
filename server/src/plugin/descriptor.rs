//! Defines the static capability declarations of native provider plugins and the
//! DTO shapes serialized for `/api/plugins/*`.
use serde::Serialize;

use super::state::{ModelReasoningCapabilities, ResourceRecord, ResourceState, StoredModel};

/// 插件提供的显示文本:纯字符串或 locale → 文本映射;核心原样透传,由前端解析。
pub type LocalizedText = serde_json::Value;

/// 一个原生 provider 插件的静态能力声明(取代 Deno 插件 manifest 与 collect 摘要)。
#[derive(Clone, Debug)]
pub struct PluginDefinition {
    pub id: &'static str,
    pub name: &'static str,
    pub version: &'static str,
    pub author: Option<&'static str>,
    /// `data:image/svg+xml;base64,...`
    pub icon: String,
    pub providers: Vec<ProviderDefinition>,
    pub resources: Vec<ResourceDefinition>,
}

impl PluginDefinition {
    pub fn provider(&self, id: &str) -> Option<&ProviderDefinition> {
        self.providers.iter().find(|provider| provider.id == id)
    }

    pub fn resource(&self, resource_type: &str) -> Option<&ResourceDefinition> {
        self.resources
            .iter()
            .find(|resource| resource.resource_type == resource_type)
    }
}

#[derive(Clone, Debug)]
pub struct ProviderDefinition {
    pub id: String,
    pub display_name: LocalizedText,
    pub description: LocalizedText,
    pub provider_type: String,
    pub resource_type: Option<String>,
    pub has_models: bool,
}

#[derive(Clone, Debug)]
pub struct ResourceDefinition {
    pub resource_type: String,
    pub display_name: LocalizedText,
    pub add: Vec<AddMethodDefinition>,
    pub import: Option<ImportDefinition>,
    pub actions: Vec<ResourceActionDefinition>,
    pub can_refresh: bool,
    pub can_remove: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceActionDefinition {
    pub id: String,
    pub display_name: LocalizedText,
    pub description: LocalizedText,
    pub target: String,
    pub destructive: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddMethodDefinition {
    #[serde(rename = "type")]
    pub method_type: String,
    pub id: String,
    pub display_name: LocalizedText,
    pub description: LocalizedText,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback: Option<OAuthCallbackDefinition>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OAuthCallbackDefinition {
    pub port: Option<u16>,
    pub path: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportDefinition {
    pub display_name: LocalizedText,
    pub description: LocalizedText,
    pub accept: Vec<String>,
    pub multiple: bool,
    pub local_source: Option<super::local_import::LocalImportSource>,
}

pub const OAUTH2_ADD_METHOD: &str = "oauth2.0";
pub const OAUTH2_AUTHORIZATION_CODE_ADD_METHOD: &str = "oauth2.authorization-code";

/// 桌面端看到的插件全貌。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: Option<String>,
    pub icon: String,
    pub providers: Vec<PluginProviderDescriptor>,
    pub resources: Vec<PluginResourceDescriptor>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginProviderDescriptor {
    pub id: String,
    pub plugin_id: String,
    pub display_name: LocalizedText,
    pub description: LocalizedText,
    pub provider_type: String,
    pub resource_type: Option<String>,
    pub has_models: bool,
    /// 已满足调用条件:模型目录非空,且需要资源时至少有一条资源。
    pub configured: bool,
    pub models: Vec<PluginModelDescriptor>,
}

/// 一个可直接被 Cursor 调用的插件模型。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginModelDescriptor {
    /// 稳定模型 ID:`plugin:<plugin>/<provider>/<model>`。
    pub id: String,
    pub plugin_id: String,
    pub plugin_name: String,
    pub provider_id: String,
    pub model_id: String,
    pub display_name: String,
    pub description: Option<String>,
    pub icon: String,
    pub provider_type: String,
    pub max_output_tokens: Option<u64>,
    pub images: bool,
    pub reasoning: Option<ModelReasoningCapabilities>,
    pub enabled: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginResourceDescriptor {
    #[serde(rename = "type")]
    pub resource_type: String,
    pub display_name: LocalizedText,
    pub add: Vec<AddMethodDefinition>,
    pub import: Option<ImportDefinition>,
    pub actions: Vec<ResourceActionDefinition>,
    pub can_refresh: bool,
    pub can_remove: bool,
    pub resources: Vec<PluginResourceView>,
}

/// 单条资源的对外投影;凭证保留在核心存储,不进入该结构。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginResourceView {
    pub id: String,
    pub state: ResourceState,
    pub display_name: String,
    pub description: LocalizedText,
    pub metrics: Vec<ResourceMetric>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceMetric {
    pub id: String,
    pub label: LocalizedText,
    pub unit: String,
    pub value: f64,
    pub reset_at_ms: Option<i64>,
}

impl ResourceMetric {
    pub fn new(
        id: &str,
        label: LocalizedText,
        unit: &str,
        value: f64,
        reset_at_ms: Option<i64>,
    ) -> Self {
        Self {
            id: id.to_owned(),
            label,
            unit: unit.to_owned(),
            value,
            reset_at_ms,
        }
    }
}

/// provider 对一条资源的展示投影。
#[derive(Clone, Debug, Default)]
pub struct ResourcePresentation {
    pub display_name: String,
    pub description: LocalizedText,
    pub metrics: Vec<ResourceMetric>,
}

/// provider 资源操作的完整结果;patch 只在核心内部应用,不会回传给桌面端。
#[derive(Clone, Debug, Default)]
pub struct ResourceActionResult {
    pub title: LocalizedText,
    pub description: Option<LocalizedText>,
    pub cards: Vec<ResourceActionCard>,
    pub patch: Option<super::state::ResourcePatch>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceActionCard {
    pub id: String,
    pub title: LocalizedText,
    pub status: Option<LocalizedText>,
    pub granted_at_ms: Option<i64>,
    pub expires_at_ms: Option<i64>,
    pub fields: Vec<ResourceActionField>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceActionField {
    pub id: String,
    pub label: LocalizedText,
    pub value: String,
}

/// 返回给桌面端的资源操作结果,明确排除 provider 私有 patch。
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResourceActionResponse {
    pub title: LocalizedText,
    pub description: Option<LocalizedText>,
    pub cards: Vec<ResourceActionCard>,
}

impl From<ResourceActionResult> for ResourceActionResponse {
    fn from(result: ResourceActionResult) -> Self {
        Self {
            title: result.title,
            description: result.description,
            cards: result.cards,
        }
    }
}

impl PluginResourceView {
    pub fn from_record(record: &ResourceRecord, presentation: ResourcePresentation) -> Self {
        Self {
            id: record.id.clone(),
            state: record.state.clone(),
            display_name: presentation.display_name,
            description: presentation.description,
            metrics: presentation.metrics,
            created_at_ms: record.created_at_ms,
        }
    }
}

pub const ADAPTER_ID_PREFIX: &str = "plugin:";

pub fn model_id(plugin_id: &str, provider_id: &str, model_id: &str) -> String {
    format!("{ADAPTER_ID_PREFIX}{plugin_id}/{provider_id}/{model_id}")
}

/// 解析稳定模型 ID;上游模型段允许包含 `/`。
pub fn parse_model_id(value: &str) -> Option<(&str, &str, &str)> {
    let rest = value.strip_prefix(ADAPTER_ID_PREFIX)?;
    let (plugin_id, rest) = rest.split_once('/')?;
    let (provider_id, model_id) = rest.split_once('/')?;
    (!plugin_id.is_empty() && !provider_id.is_empty() && !model_id.is_empty()).then_some((
        plugin_id,
        provider_id,
        model_id,
    ))
}

impl PluginModelDescriptor {
    pub fn new(
        definition: &PluginDefinition,
        provider: &ProviderDefinition,
        model: &StoredModel,
    ) -> Self {
        Self {
            id: model_id(definition.id, &provider.id, &model.id),
            plugin_id: definition.id.to_owned(),
            plugin_name: definition.name.to_owned(),
            provider_id: provider.id.clone(),
            model_id: model.id.clone(),
            display_name: model.display_name.clone(),
            description: model.description.clone(),
            icon: definition.icon.clone(),
            provider_type: provider.provider_type.clone(),
            max_output_tokens: model.max_output_tokens,
            images: model.images,
            reasoning: model.reasoning.clone(),
            enabled: model.enabled,
        }
    }
}

/// 把内嵌 SVG 转成桌面端直接可用的 data URL。
pub fn icon_data_url(svg: &str) -> String {
    use base64::{engine::general_purpose::STANDARD, Engine};
    format!(
        "data:image/svg+xml;base64,{}",
        STANDARD.encode(svg.trim_start_matches('\u{feff}').as_bytes())
    )
}

/// 读取已序列化到 `assets/*.svg` 的插件图标。
macro_rules! include_icon {
    ($name:literal) => {
        icon_data_url(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/src/plugin/icons/",
            $name,
            ".svg"
        )))
    };
}

pub(crate) use include_icon;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_stable_model_ids_with_slashes() {
        let id = model_id("dev.example", "codex", "org/gpt-5");
        assert_eq!(
            parse_model_id(&id),
            Some(("dev.example", "codex", "org/gpt-5"))
        );
        assert_eq!(parse_model_id("plugin:only/one"), None);
        assert_eq!(parse_model_id("model-hash"), None);
    }

    #[test]
    fn embedded_icons_are_base64_svg_data_urls() {
        let url = include_icon!("qoder");
        assert!(url.starts_with("data:image/svg+xml;base64,"));
        use base64::{engine::general_purpose::STANDARD, Engine};
        let svg = STANDARD.decode(url.split_once(',').unwrap().1).unwrap();
        assert!(svg.starts_with(b"<svg") || svg.starts_with(b"<?xml") || svg.starts_with(b"<!--"));
    }
}
