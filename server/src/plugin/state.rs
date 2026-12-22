//! SQLite-backed, in-memory cached store for native provider accounts and model catalogs.
//!
//! Every read is served from an in-memory cache that is populated lazily per
//! `(plugin_id, key)` on first use; writes update the cache first and then
//! persist the affected rows, so the hot request path never touches disk.
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock},
};

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::{store::Store, Error, Result};

/// 核心理解的资源运行状态;provider 只能通过 draft/patch 改变它。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ResourceState {
    #[default]
    Ready,
    Cooling {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_at_ms: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    Invalid {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

impl ResourceState {
    /// 冷却到期后自动恢复可用。
    pub fn is_ready(&self, now_ms: i64) -> bool {
        match self {
            Self::Ready => true,
            Self::Cooling { retry_at_ms, .. } => retry_at_ms.is_some_and(|at| at <= now_ms),
            Self::Invalid { .. } => false,
        }
    }

    pub fn cooling(retry_at_ms: i64, message: impl Into<String>) -> Self {
        Self::Cooling {
            retry_at_ms: Some(retry_at_ms),
            message: Some(message.into()),
        }
    }

    pub fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid {
            message: Some(message.into()),
        }
    }
}

/// 核心持久化的一条 provider 资源(账号)。凭证只保存在 `private_data`,永不进入桌面端 DTO。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ResourceRecord {
    pub id: String,
    pub key: String,
    pub private_data: serde_json::Value,
    pub state: ResourceState,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl ResourceRecord {
    pub fn is_ready(&self, now_ms: i64) -> bool {
        self.state.is_ready(now_ms)
    }
}

/// provider 返回的新资源。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct ResourceDraft {
    pub key: String,
    pub private_data: serde_json::Value,
    #[serde(default)]
    pub state: ResourceState,
}

impl ResourceDraft {
    pub fn ready(key: impl Into<String>, private_data: serde_json::Value) -> Self {
        Self {
            key: key.into(),
            private_data,
            state: ResourceState::Ready,
        }
    }
}

/// provider 对单条资源的部分更新;`None` 表示保持不变。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct ResourcePatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_data: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<ResourceState>,
}

impl ResourcePatch {
    pub fn is_noop(&self) -> bool {
        self.private_data.is_none() && self.state.is_none()
    }
}

/// provider 声明的模型思考档位及其默认选择。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelReasoningCapabilities {
    pub efforts: Vec<String>,
    pub default_effort: Option<String>,
}

/// provider 同步到核心的一个模型,由核心整体替换目录。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub struct StoredModel {
    pub id: String,
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub max_output_tokens: Option<u64>,
    #[serde(default)]
    pub images: bool,
    #[serde(default)]
    pub reasoning: Option<ModelReasoningCapabilities>,
    #[serde(default = "default_model_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub private_data: serde_json::Value,
}

fn default_model_enabled() -> bool {
    true
}

impl StoredModel {
    pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            display_name: display_name.into(),
            description: None,
            max_output_tokens: None,
            images: false,
            reasoning: None,
            enabled: true,
            private_data: serde_json::Value::Null,
        }
    }
}

pub struct UpsertOutcome {
    pub added: usize,
    pub updated: usize,
}

#[derive(Default)]
struct Cache {
    /// `None` = not loaded yet; loaded value may be an empty list.
    resources: HashMap<(String, String), Option<Arc<Vec<ResourceRecord>>>>,
    models: HashMap<(String, String), Option<Arc<Vec<StoredModel>>>>,
}

/// 资源与模型目录的核心存储:SQLite 持久化 + 进程内 RwLock 缓存。
#[derive(Clone)]
pub struct PluginStateStore {
    store: Store,
    cache: Arc<RwLock<Cache>>,
}

impl PluginStateStore {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            cache: Arc::new(RwLock::new(Cache::default())),
        }
    }

    pub async fn resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
    ) -> Result<Vec<ResourceRecord>> {
        Ok(self
            .cached_resources(plugin_id, resource_type)
            .await?
            .as_ref()
            .clone())
    }

    pub async fn resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<Option<ResourceRecord>> {
        Ok(self
            .cached_resources(plugin_id, resource_type)
            .await?
            .iter()
            .find(|record| record.id == resource_id)
            .cloned())
    }

    pub async fn upsert_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
        drafts: Vec<ResourceDraft>,
    ) -> Result<UpsertOutcome> {
        let _write = self.store.writes.lock().await;
        let cached = self.cached_resources(plugin_id, resource_type).await?;
        let mut records = cached.as_ref().clone();
        let now = now_ms();
        let mut outcome = UpsertOutcome {
            added: 0,
            updated: 0,
        };
        let mut changed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for draft in drafts {
            if draft.key.trim().is_empty() {
                return Err(Error::Protocol("resource draft requires key".into()));
            }
            let affected_id = match records.iter_mut().find(|record| record.key == draft.key) {
                Some(existing) => {
                    existing.private_data = draft.private_data;
                    existing.state = draft.state;
                    existing.updated_at_ms = now;
                    outcome.updated += 1;
                    existing.id.clone()
                }
                None => {
                    let id = uuid::Uuid::new_v4().to_string();
                    records.push(ResourceRecord {
                        id: id.clone(),
                        key: draft.key,
                        private_data: draft.private_data,
                        state: draft.state,
                        created_at_ms: now,
                        updated_at_ms: now,
                    });
                    outcome.added += 1;
                    id
                }
            };
            if seen.insert(affected_id.clone()) {
                changed.push(affected_id);
            }
        }
        for id in &changed {
            let record = records
                .iter()
                .find(|record| &record.id == id)
                .expect("changed id");
            let private_data = serde_json::to_string(&record.private_data)?;
            let state = serde_json::to_string(&record.state)?;
            sqlx::query(
                "INSERT INTO plugin_resources (plugin_id, resource_type, resource_id, resource_key,
                    private_data_json, state_json, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(plugin_id, resource_type, resource_id) DO UPDATE SET
                    resource_key = excluded.resource_key,
                    private_data_json = excluded.private_data_json,
                    state_json = excluded.state_json,
                    updated_at_ms = excluded.updated_at_ms",
            )
            .bind(plugin_id)
            .bind(resource_type)
            .bind(&record.id)
            .bind(&record.key)
            .bind(private_data)
            .bind(state)
            .bind(record.created_at_ms)
            .bind(record.updated_at_ms)
            .execute(self.store.pool())
            .await?;
        }
        self.cache.write().await.resources.insert(
            (plugin_id.to_owned(), resource_type.to_owned()),
            Some(Arc::new(records)),
        );
        Ok(outcome)
    }

    /// 应用部分更新并返回更新后的记录;内容未变化时不写盘。
    pub async fn apply_patch(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
        patch: ResourcePatch,
    ) -> Result<ResourceRecord> {
        let _write = self.store.writes.lock().await;
        let cached = self.cached_resources(plugin_id, resource_type).await?;
        let mut records = cached.as_ref().clone();
        let record = records
            .iter_mut()
            .find(|record| record.id == resource_id)
            .ok_or_else(|| Error::RunNotFound(format!("plugin resource {resource_id}")))?;
        let data_unchanged = patch
            .private_data
            .as_ref()
            .is_none_or(|next| next == &record.private_data);
        let state_unchanged = patch
            .state
            .as_ref()
            .is_none_or(|next| next == &record.state);
        if data_unchanged && state_unchanged {
            return Ok(record.clone());
        }
        if let Some(private_data) = patch.private_data {
            record.private_data = private_data;
        }
        if let Some(state) = patch.state {
            record.state = state;
        }
        record.updated_at_ms = now_ms();
        let updated = record.clone();
        let private_data = serde_json::to_string(&updated.private_data)?;
        let state = serde_json::to_string(&updated.state)?;
        sqlx::query(
            "UPDATE plugin_resources SET private_data_json = ?4, state_json = ?5, updated_at_ms = ?6
             WHERE plugin_id = ?1 AND resource_type = ?2 AND resource_id = ?3",
        )
        .bind(plugin_id)
        .bind(resource_type)
        .bind(resource_id)
        .bind(private_data)
        .bind(state)
        .bind(updated.updated_at_ms)
        .execute(self.store.pool())
        .await?;
        self.cache.write().await.resources.insert(
            (plugin_id.to_owned(), resource_type.to_owned()),
            Some(Arc::new(records)),
        );
        Ok(updated)
    }

    pub async fn remove_resource(
        &self,
        plugin_id: &str,
        resource_type: &str,
        resource_id: &str,
    ) -> Result<ResourceRecord> {
        let _write = self.store.writes.lock().await;
        let cached = self.cached_resources(plugin_id, resource_type).await?;
        let mut records = cached.as_ref().clone();
        let index = records
            .iter()
            .position(|record| record.id == resource_id)
            .ok_or_else(|| Error::RunNotFound(format!("plugin resource {resource_id}")))?;
        let removed = records.remove(index);
        sqlx::query(
            "DELETE FROM plugin_resources WHERE plugin_id = ?1 AND resource_type = ?2 AND resource_id = ?3",
        )
        .bind(plugin_id)
        .bind(resource_type)
        .bind(resource_id)
        .execute(self.store.pool())
        .await?;
        self.cache.write().await.resources.insert(
            (plugin_id.to_owned(), resource_type.to_owned()),
            Some(Arc::new(records)),
        );
        Ok(removed)
    }

    pub async fn models(&self, plugin_id: &str, provider_id: &str) -> Result<Vec<StoredModel>> {
        Ok(self
            .cached_models(plugin_id, provider_id)
            .await?
            .as_ref()
            .clone())
    }

    /// 整体替换目录,保留已有模型的启用状态;顺序即 `position`。
    pub async fn replace_models(
        &self,
        plugin_id: &str,
        provider_id: &str,
        models: &[StoredModel],
    ) -> Result<()> {
        let _write = self.store.writes.lock().await;
        let previous = self.cached_models(plugin_id, provider_id).await?;
        let models = models
            .iter()
            .cloned()
            .map(|mut model| {
                if let Some(old) = previous.iter().find(|old| old.id == model.id) {
                    model.enabled = old.enabled;
                }
                model
            })
            .collect::<Vec<_>>();
        let mut transaction = self.store.pool().begin().await?;
        sqlx::query("DELETE FROM plugin_models WHERE plugin_id = ?1 AND provider_id = ?2")
            .bind(plugin_id)
            .bind(provider_id)
            .execute(&mut *transaction)
            .await?;
        for (position, model) in models.iter().enumerate() {
            sqlx::query(
                "INSERT INTO plugin_models (plugin_id, provider_id, model_id, position, model_json)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )
            .bind(plugin_id)
            .bind(provider_id)
            .bind(&model.id)
            .bind(position as i64)
            .bind(serde_json::to_string(model)?)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        self.cache.write().await.models.insert(
            (plugin_id.to_owned(), provider_id.to_owned()),
            Some(Arc::new(models)),
        );
        Ok(())
    }

    pub async fn set_model_enabled(
        &self,
        plugin_id: &str,
        provider_id: &str,
        model_id: &str,
        enabled: bool,
    ) -> Result<()> {
        let _write = self.store.writes.lock().await;
        let cached = self.cached_models(plugin_id, provider_id).await?;
        let mut models = cached.as_ref().clone();
        let index = models
            .iter()
            .position(|model| model.id == model_id)
            .ok_or_else(|| Error::RunNotFound(format!("plugin model {model_id}")))?;
        models[index].enabled = enabled;
        sqlx::query(
            "UPDATE plugin_models SET model_json = ?4 WHERE plugin_id = ?1 AND provider_id = ?2 AND model_id = ?3",
        )
        .bind(plugin_id)
        .bind(provider_id)
        .bind(model_id)
        .bind(serde_json::to_string(&models[index])?)
        .execute(self.store.pool())
        .await?;
        self.cache.write().await.models.insert(
            (plugin_id.to_owned(), provider_id.to_owned()),
            Some(Arc::new(models)),
        );
        Ok(())
    }

    /// 删除一个插件的全部资源与模型目录。
    pub async fn clear(&self, plugin_id: &str) -> Result<()> {
        let _write = self.store.writes.lock().await;
        let mut transaction = self.store.pool().begin().await?;
        for table in ["plugin_resources", "plugin_models"] {
            sqlx::query(&format!("DELETE FROM {table} WHERE plugin_id = ?1"))
                .bind(plugin_id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        let mut cache = self.cache.write().await;
        cache.resources.retain(|(plugin, _), _| plugin != plugin_id);
        cache.models.retain(|(plugin, _), _| plugin != plugin_id);
        Ok(())
    }

    async fn cached_resources(
        &self,
        plugin_id: &str,
        resource_type: &str,
    ) -> Result<Arc<Vec<ResourceRecord>>> {
        let key = (plugin_id.to_owned(), resource_type.to_owned());
        if let Some(Some(records)) = self.cache.read().await.resources.get(&key) {
            return Ok(records.clone());
        }
        let mut cache = self.cache.write().await;
        if let Some(Some(records)) = cache.resources.get(&key) {
            return Ok(records.clone());
        }
        let rows: Vec<(String, String, String, String, i64, i64)> = sqlx::query_as(
            "SELECT resource_id, resource_key, private_data_json, state_json, created_at_ms, updated_at_ms
             FROM plugin_resources WHERE plugin_id = ?1 AND resource_type = ?2 ORDER BY created_at_ms, resource_id",
        )
        .bind(plugin_id)
        .bind(resource_type)
        .fetch_all(self.store.pool())
        .await?;
        let records = rows
            .into_iter()
            .map(
                |(id, key, private_data, state, created_at_ms, updated_at_ms)| ResourceRecord {
                    id,
                    key,
                    private_data: serde_json::from_str(&private_data)
                        .unwrap_or(serde_json::Value::Null),
                    state: serde_json::from_str(&state).unwrap_or_default(),
                    created_at_ms,
                    updated_at_ms,
                },
            )
            .collect::<Vec<_>>();
        let records = Arc::new(records);
        cache.resources.insert(key, Some(records.clone()));
        Ok(records)
    }

    async fn cached_models(
        &self,
        plugin_id: &str,
        provider_id: &str,
    ) -> Result<Arc<Vec<StoredModel>>> {
        let key = (plugin_id.to_owned(), provider_id.to_owned());
        if let Some(Some(models)) = self.cache.read().await.models.get(&key) {
            return Ok(models.clone());
        }
        let mut cache = self.cache.write().await;
        if let Some(Some(models)) = cache.models.get(&key) {
            return Ok(models.clone());
        }
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT model_id, model_json FROM plugin_models
             WHERE plugin_id = ?1 AND provider_id = ?2 ORDER BY position",
        )
        .bind(plugin_id)
        .bind(provider_id)
        .fetch_all(self.store.pool())
        .await?;
        let models = rows
            .into_iter()
            .map(|(id, json)| {
                serde_json::from_str(&json)
                    .map_err(|error| Error::Store(format!("plugin model {id}: {error}")))
            })
            .collect::<Result<Vec<_>>>()?;
        let models = Arc::new(models);
        cache.models.insert(key, Some(models.clone()));
        Ok(models)
    }
}

type AccountLockMap = HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>;

/// 同一 `(plugin_id, resource_id)` 的令牌刷新互斥锁,保证并发请求只刷新一次。
#[derive(Clone, Default)]
pub struct RefreshLocks {
    locks: Arc<RwLock<AccountLockMap>>,
}

impl RefreshLocks {
    pub async fn acquire(
        &self,
        plugin_id: &str,
        resource_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let locks = self.locks.read().await;
            locks
                .get(&(plugin_id.to_owned(), resource_id.to_owned()))
                .cloned()
        };
        let lock = match lock {
            Some(lock) => lock,
            None => {
                let mut locks = self.locks.write().await;
                locks
                    .entry((plugin_id.to_owned(), resource_id.to_owned()))
                    .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                    .clone()
            }
        };
        lock.lock_owned().await
    }

    pub async fn remove(&self, plugin_id: &str, resource_id: &str) {
        self.locks
            .write()
            .await
            .remove(&(plugin_id.to_owned(), resource_id.to_owned()));
    }
}

pub static REFRESH_LOCKS: LazyLock<RefreshLocks> = LazyLock::new(RefreshLocks::default);

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    async fn store() -> (tempfile::TempDir, PluginStateStore) {
        let root = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", root.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        (root, PluginStateStore::new(store))
    }

    #[tokio::test]
    async fn upserts_resources_by_key_and_applies_patches() {
        let (_root, store) = store().await;
        let outcome = store
            .upsert_resources(
                "dev.example",
                "account",
                vec![ResourceDraft::ready(
                    "acct-1",
                    serde_json::json!({"token":"one"}),
                )],
            )
            .await
            .unwrap();
        assert_eq!(outcome.added, 1);
        let outcome = store
            .upsert_resources(
                "dev.example",
                "account",
                vec![ResourceDraft::ready(
                    "acct-1",
                    serde_json::json!({"token":"two"}),
                )],
            )
            .await
            .unwrap();
        assert_eq!(outcome.updated, 1);
        let records = store.resources("dev.example", "account").await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].private_data["token"], "two");

        let patched = store
            .apply_patch(
                "dev.example",
                "account",
                &records[0].id,
                ResourcePatch {
                    state: Some(ResourceState::cooling(200, "slow")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(!patched.state.is_ready(100));
        assert!(patched.state.is_ready(300), "cooling expires over time");
        let same = store
            .apply_patch(
                "dev.example",
                "account",
                &records[0].id,
                ResourcePatch {
                    private_data: Some(patched.private_data.clone()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            same.updated_at_ms, patched.updated_at_ms,
            "unchanged patch skips the write"
        );
        let reloaded = store
            .resource("dev.example", "account", &records[0].id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reloaded.state, patched.state);
    }

    #[tokio::test]
    async fn state_survives_reconnect_from_sqlite() {
        let (root, store) = store().await;
        let model = StoredModel {
            private_data: serde_json::json!({"reasoningEfforts": ["low"]}),
            ..StoredModel::new("gpt-test", "GPT Test")
        };
        store
            .upsert_resources(
                "dev.example",
                "account",
                vec![ResourceDraft::ready(
                    "acct-1",
                    serde_json::json!({"token":"one"}),
                )],
            )
            .await
            .unwrap();
        store
            .replace_models("dev.example", "codex", &[model])
            .await
            .unwrap();
        store
            .set_model_enabled("dev.example", "codex", "gpt-test", false)
            .await
            .unwrap();
        drop(store);
        let reopened = PluginStateStore::new(
            Store::connect(&format!(
                "sqlite://{}",
                root.path().join("test.db").display()
            ))
            .await
            .unwrap(),
        );
        let records = reopened.resources("dev.example", "account").await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].key, "acct-1");
        let models = reopened.models("dev.example", "codex").await.unwrap();
        assert_eq!(models.len(), 1);
        assert!(!models[0].enabled, "enabled flag persisted");
        assert!(!models[0].private_data["reasoningEfforts"][0]
            .as_str()
            .unwrap()
            .is_empty());
        reopened.clear("dev.example").await.unwrap();
        assert!(reopened
            .resources("dev.example", "account")
            .await
            .unwrap()
            .is_empty());
        assert!(reopened
            .models("dev.example", "codex")
            .await
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn replaces_model_catalogs_preserving_enabled_flags() {
        let (_root, store) = store().await;
        store
            .replace_models(
                "dev.example",
                "codex",
                &[StoredModel::new("a", "A"), StoredModel::new("b", "B")],
            )
            .await
            .unwrap();
        store
            .set_model_enabled("dev.example", "codex", "a", false)
            .await
            .unwrap();
        store
            .replace_models(
                "dev.example",
                "codex",
                &[
                    StoredModel::new("b", "B"),
                    StoredModel::new("a", "A"),
                    StoredModel::new("c", "C"),
                ],
            )
            .await
            .unwrap();
        let models = store.models("dev.example", "codex").await.unwrap();
        let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["b", "a", "c"], "position order is preserved");
        assert!(!models[1].enabled, "existing enabled flag survives");
        assert!(models[2].enabled, "new models default to enabled");
    }

    #[tokio::test]
    async fn refresh_locks_are_per_resource_and_released_after_drop() {
        let locks = RefreshLocks::default();
        let first = locks.acquire("p", "r1").await;
        let other = tokio::time::timeout(Duration::from_millis(50), locks.acquire("p", "r2")).await;
        assert!(other.is_ok(), "different resources do not share a lock");
        let blocked =
            tokio::time::timeout(Duration::from_millis(50), locks.acquire("p", "r1")).await;
        assert!(
            blocked.is_err(),
            "the same resource waits for the current holder"
        );
        drop(first);
        drop(other.unwrap());
        let again = locks.acquire("p", "r1").await;
        drop(again);
        locks.remove("p", "r1").await;
        locks.remove("p", "r2").await;
        assert!(locks.locks.read().await.is_empty());
    }

    #[tokio::test]
    async fn upsert_updates_non_last_record_and_persists_across_reopen() {
        let (root, store) = store().await;
        store
            .upsert_resources(
                "dev.example",
                "account",
                vec![
                    ResourceDraft::ready("acct-1", serde_json::json!({"token": "old-1"})),
                    ResourceDraft::ready("acct-2", serde_json::json!({"token": "stay-2"})),
                ],
            )
            .await
            .unwrap();
        let outcome = store
            .upsert_resources(
                "dev.example",
                "account",
                vec![ResourceDraft::ready(
                    "acct-1",
                    serde_json::json!({"token": "new-1"}),
                )],
            )
            .await
            .unwrap();
        assert_eq!(outcome.added, 0);
        assert_eq!(outcome.updated, 1);

        let reopened = PluginStateStore::new(
            Store::connect(&format!(
                "sqlite://{}",
                root.path().join("test.db").display()
            ))
            .await
            .unwrap(),
        );
        let records = reopened.resources("dev.example", "account").await.unwrap();
        let first = records.iter().find(|r| r.key == "acct-1").unwrap();
        let second = records.iter().find(|r| r.key == "acct-2").unwrap();
        assert_eq!(first.private_data["token"], "new-1");
        assert_eq!(second.private_data["token"], "stay-2");
    }
}
