//! Serves Cursor user rules: upstream-first with an offline markdown cache.
//!
//! 每个请求先回放离线日志再尝试上游;上游成功时把结果写穿到本地镜像,
//! 上游不可达时降级为本地 md 存储并记录日志等待回放。
mod store;
mod sync;

use std::sync::Arc;

use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use prost::Message;

use crate::{
    api::cursor::proxy,
    config,
    cursor::protocol::connect::{self, buffered, proto},
    Result,
};

pub(crate) use store::{RuleRecord, RuleStore};

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseAddRequest {
    #[prost(string, tag = "1")]
    knowledge: String,
    #[prost(string, tag = "2")]
    title: String,
    #[prost(string, tag = "3")]
    git_origin: String,
    #[prost(string, optional, tag = "4")]
    composer_id: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseAddResponse {
    #[prost(bool, tag = "1")]
    success: bool,
    #[prost(string, tag = "2")]
    id: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseListRequest {
    #[prost(int32, optional, tag = "1")]
    limit: Option<i32>,
    #[prost(string, optional, tag = "2")]
    git_origin: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseListResponse {
    #[prost(bool, tag = "1")]
    success: bool,
    #[prost(message, repeated, tag = "2")]
    all_results: Vec<KnowledgeBaseListItem>,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseListItem {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    knowledge: String,
    #[prost(string, tag = "3")]
    title: String,
    #[prost(string, tag = "4")]
    created_at: String,
    #[prost(bool, tag = "5")]
    is_generated: bool,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseUpdateRequest {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    knowledge: String,
    #[prost(string, tag = "3")]
    title: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseUpdateResponse {
    #[prost(bool, tag = "1")]
    success: bool,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseRemoveRequest {
    #[prost(string, tag = "1")]
    id: String,
}

#[derive(Clone, PartialEq, Message)]
pub(crate) struct KnowledgeBaseRemoveResponse {
    #[prost(bool, tag = "1")]
    success: bool,
}

/// 规则存储与并发锁;经 axum Extension 注入四个 handler。
#[derive(Clone)]
pub struct KnowledgeService {
    inner: Arc<Inner>,
}

struct Inner {
    store: parking_lot::Mutex<RuleStore>,
    replay: tokio::sync::Mutex<()>,
    revision: std::sync::atomic::AtomicU64,
}

impl KnowledgeService {
    async fn files<T: Send + 'static>(
        &self,
        op: impl FnOnce(&RuleStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || op(&inner.store.lock()))
            .await
            .map_err(|e| crate::Error::Store(e.to_string()))?
    }

    async fn change<T: Send + 'static>(
        &self,
        op: impl FnOnce(&RuleStore) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let inner = self.inner.clone();
        self.files(move |store| {
            inner
                .revision
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            op(store)
        })
        .await
    }

    async fn forward(
        &self,
        upstream: &proxy::CursorProxy,
        parts: axum::http::request::Parts,
        body: bytes::Bytes,
    ) -> Result<Option<proxy::BufferedResponse>> {
        if self.files(RuleStore::journal_front).await?.is_some() {
            // Only one replay may consume the journal head. Normal upstream
            // requests never hold the filesystem lock or the replay permit.
            let _owner = self.inner.replay.lock().await;
            if !sync::replay(upstream, &parts.headers, self).await? {
                return Ok(None);
            }
        }
        match proxy::forward_buffered(upstream, Request::from_parts(parts, Body::from(body))).await
        {
            Ok(response) if response.status.is_success() => Ok(Some(response)),
            Ok(response) => {
                tracing::warn!(status=%response.status,"rules upstream rejected request");
                Ok(None)
            }
            Err(error) => {
                tracing::warn!(%error,"rules upstream unavailable");
                Ok(None)
            }
        }
    }

    pub fn managed() -> Result<Self> {
        Self::with_root(config::managed_data_dir()?.join("rules"))
    }

    /// 指定存储根目录构造;managed() 与集成测试共用。
    pub fn with_root(root: std::path::PathBuf) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Inner {
                store: parking_lot::Mutex::new(RuleStore::open(root)?),
                replay: Default::default(),
                revision: Default::default(),
            }),
        })
    }
}

pub async fn add(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(service): Extension<KnowledgeService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let message: KnowledgeBaseAddRequest = connect::decode_unary(&body)?;

    if let Some(response) = service.forward(&upstream, parts, body).await? {
        if let Ok(reply) = connect::decode_unary::<KnowledgeBaseAddResponse>(&response.body) {
            if reply.success && !reply.id.is_empty() {
                service
                    .change(move |store| {
                        store.upsert(&RuleRecord {
                            id: reply.id,
                            knowledge: message.knowledge,
                            title: message.title,
                            created_at: now(),
                            is_generated: false,
                            git_origin: message.git_origin,
                        })
                    })
                    .await?;
            }
        }

        return Ok(response.into_response());
    }

    let id = format!("{}{}", store::LOCAL_ID_PREFIX, uuid::Uuid::new_v4());
    let saved = id.clone();
    service
        .change(move |store| {
            store.upsert(&RuleRecord {
                id: saved.clone(),
                knowledge: message.knowledge,
                title: message.title,
                created_at: now(),
                is_generated: false,
                git_origin: message.git_origin,
            })?;
            store.record_add(&saved)
        })
        .await?;
    proto(KnowledgeBaseAddResponse { success: true, id })
}

pub async fn list(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(service): Extension<KnowledgeService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let message: KnowledgeBaseListRequest = connect::decode_unary(&body)?;
    let revision = service
        .inner
        .revision
        .load(std::sync::atomic::Ordering::Relaxed);
    let git_origin = message.git_origin.unwrap_or_default();

    if let Some(response) = service.forward(&upstream, parts, body).await? {
        if let Ok(reply) = connect::decode_unary::<KnowledgeBaseListResponse>(&response.body) {
            // 带 git_origin 过滤的列表只是子集,整体覆盖会误删其他规则。
            if reply.success && git_origin.is_empty() {
                let inner = service.inner.clone();
                service
                    .files(move |store| {
                        if inner.revision.load(std::sync::atomic::Ordering::Relaxed) == revision
                            && store.journal_front()?.is_none()
                        {
                            sync::mirror(store, reply.all_results)?;
                        }
                        Ok(())
                    })
                    .await?;
            }
        }

        return Ok(response.into_response());
    }

    let mut records = service.files(RuleStore::list).await?;
    if !git_origin.is_empty() {
        records.retain(|record| record.git_origin == git_origin);
    }
    if let Some(limit) = message.limit {
        if limit >= 0 {
            records.truncate(limit as usize);
        }
    }
    proto(KnowledgeBaseListResponse {
        success: true,
        all_results: records
            .into_iter()
            .map(|record| KnowledgeBaseListItem {
                id: record.id,
                knowledge: record.knowledge,
                title: record.title,
                created_at: record.created_at,
                is_generated: record.is_generated,
            })
            .collect(),
    })
}

pub async fn update(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(service): Extension<KnowledgeService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let message: KnowledgeBaseUpdateRequest = connect::decode_unary(&body)?;

    if let Some(response) = service.forward(&upstream, parts, body).await? {
        if let Ok(reply) = connect::decode_unary::<KnowledgeBaseUpdateResponse>(&response.body) {
            if reply.success {
                service
                    .change(move |store| {
                        let existing = store.get(&message.id)?;
                        store.upsert(&RuleRecord {
                            id: message.id,
                            knowledge: message.knowledge,
                            title: message.title,
                            created_at: existing
                                .as_ref()
                                .map_or_else(now, |record| record.created_at.clone()),
                            is_generated: existing
                                .as_ref()
                                .is_some_and(|record| record.is_generated),
                            git_origin: existing
                                .map(|record| record.git_origin)
                                .unwrap_or_default(),
                        })
                    })
                    .await?;
            }
        }

        return Ok(response.into_response());
    }

    service
        .change(move |store| {
            let Some(mut record) = store.get(&message.id)? else {
                return proto(KnowledgeBaseUpdateResponse { success: false });
            };
            record.knowledge = message.knowledge;
            record.title = message.title;
            store.upsert(&record)?;
            store.record_update(&message.id)?;
            proto(KnowledgeBaseUpdateResponse { success: true })
        })
        .await
}

pub async fn remove(
    Extension(upstream): Extension<proxy::CursorProxy>,
    Extension(service): Extension<KnowledgeService>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    let (parts, body) = buffered(request).await?;
    let message: KnowledgeBaseRemoveRequest = connect::decode_unary(&body)?;

    if let Some(response) = service.forward(&upstream, parts, body).await? {
        if let Ok(reply) = connect::decode_unary::<KnowledgeBaseRemoveResponse>(&response.body) {
            if reply.success {
                service
                    .change(move |store| store.remove(&message.id))
                    .await?;
            }
        }

        return Ok(response.into_response());
    }

    service
        .change(move |store| {
            store.remove(&message.id)?;
            store.record_remove(&message.id)
        })
        .await?;
    proto(KnowledgeBaseRemoveResponse { success: true })
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
