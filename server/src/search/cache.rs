//! Persists fetched web content and serves it from the existing server.
use std::{
    fs,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
};

use axum::Router;
use parking_lot::RwLock;
use tower_http::services::ServeDir;
use uuid::Uuid;

use crate::{config::managed_data_dir, Error, Result};

const MAX_ENTRIES: usize = 256;
const MAX_AGE: std::time::Duration = std::time::Duration::from_secs(7 * 24 * 3600);
const CACHE_ROUTE: &str = "/web-cache";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebCacheEntry {
    pub url: String,
    pub file_path: String,
    pub size_bytes: i64,
    pub line_count: i64,
}

#[derive(Clone, Default)]
pub struct WebCache {
    inner: Option<Arc<WebCacheInner>>,
}

struct WebCacheInner {
    directory: PathBuf,
    writes: parking_lot::Mutex<()>,
    service_addr: RwLock<Option<SocketAddr>>,
}

impl WebCacheInner {
    fn prune(&self) -> std::io::Result<()> {
        let cutoff = std::time::SystemTime::now() - MAX_AGE;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.directory)? {
            let entry = entry?;
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "txt")
                && path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .is_some_and(|id| Uuid::parse_str(id).is_ok())
                && entry.file_type()?.is_file()
            {
                entries.push((entry.metadata()?.modified()?, path));
            }
        }
        entries.sort_unstable_by(|a, b| b.0.cmp(&a.0));
        for (index, (modified, path)) in entries.into_iter().enumerate() {
            if index >= MAX_ENTRIES - 1 || modified < cutoff {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

impl WebCache {
    pub fn managed() -> Result<Self> {
        Self::at(managed_data_dir()?.join("cache").join("web"))
    }

    pub fn at(directory: PathBuf) -> Result<Self> {
        fs::create_dir_all(&directory)?;
        Ok(Self {
            inner: Some(Arc::new(WebCacheInner {
                directory,
                writes: Default::default(),
                service_addr: RwLock::new(None),
            })),
        })
    }

    pub fn set_service_addr(&self, address: SocketAddr) {
        if let Some(inner) = &self.inner {
            *inner.service_addr.write() = Some(local_address(address));
        }
    }

    pub async fn store(&self, content: &str) -> Result<Option<WebCacheEntry>> {
        let Some(inner) = &self.inner else {
            return Ok(None);
        };
        let address = inner.service_addr.read().ok_or_else(|| {
            Error::Config("web cache is unavailable before the server starts listening".into())
        })?;
        let file_name = format!("{}.txt", Uuid::new_v4());
        let path = inner.directory.join(&file_name);
        let file_path = path.to_string_lossy().into_owned();
        let size_bytes = content.len() as i64;
        let line_count = content.lines().count() as i64;
        let bytes = content.as_bytes().to_vec();
        let inner = inner.clone();
        tokio::task::spawn_blocking(move || {
            let _write = inner.writes.lock();
            inner.prune()?;
            fs::write(path, bytes)
        })
        .await
        .map_err(|error| Error::Store(format!("web cache write task failed: {error}")))??;
        Ok(Some(WebCacheEntry {
            url: format!("http://{address}{CACHE_ROUTE}/{file_name}"),
            file_path,
            size_bytes,
            line_count,
        }))
    }

    pub fn router(&self) -> Router {
        let Some(inner) = &self.inner else {
            return Router::new();
        };
        Router::new().nest_service(CACHE_ROUTE, ServeDir::new(inner.directory.clone()))
    }

    #[cfg(test)]
    fn directory(&self) -> &std::path::Path {
        &self.inner.as_ref().expect("enabled web cache").directory
    }
}

fn local_address(address: SocketAddr) -> SocketAddr {
    match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), address.port())
        }
        IpAddr::V6(ip) if ip.is_unspecified() => {
            SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), address.port())
        }
        _ => address,
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{to_bytes, Body},
        http::{Request, StatusCode},
    };
    use tempfile::tempdir;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::WebCache;

    #[tokio::test]
    async fn prunes_old_and_excess_files_without_removing_other_content() {
        let dir = tempdir().unwrap();
        let cache = WebCache::at(dir.path().into()).unwrap();
        cache.set_service_addr("127.0.0.1:4312".parse().unwrap());
        let old = dir.path().join(format!("{}.txt", Uuid::new_v4()));
        std::fs::File::create(&old)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH)
            .unwrap();
        let other = dir.path().join("notes.txt");
        std::fs::write(&other, "keep").unwrap();
        for _ in 0..super::MAX_ENTRIES {
            std::fs::write(dir.path().join(format!("{}.txt", Uuid::new_v4())), "entry").unwrap();
        }
        cache.store("new").await.unwrap();
        assert!(!old.exists());
        assert!(other.exists());
        assert_eq!(
            std::fs::read_dir(dir.path()).unwrap().count(),
            super::MAX_ENTRIES + 1
        );
    }

    #[tokio::test]
    async fn stores_uuid_named_content_and_serves_it_from_existing_router() {
        let directory = tempdir().unwrap();
        let cache = WebCache::at(directory.path().join("cache").join("web")).unwrap();
        cache.set_service_addr("0.0.0.0:4312".parse().unwrap());

        let entry = cache
            .store("complete fetched content")
            .await
            .unwrap()
            .unwrap();
        let name = entry.url.rsplit('/').next().unwrap();
        let id = name.strip_suffix(".txt").unwrap();
        assert!(Uuid::parse_str(id).is_ok());
        assert_eq!(
            std::fs::read_to_string(cache.directory().join(name)).unwrap(),
            "complete fetched content"
        );
        assert_eq!(entry.url, format!("http://127.0.0.1:4312/web-cache/{name}"));
        assert_eq!(entry.size_bytes, 24);
        assert_eq!(entry.line_count, 1);

        let response = cache
            .router()
            .oneshot(
                Request::get(format!("/web-cache/{name}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            to_bytes(response.into_body(), usize::MAX).await.unwrap(),
            "complete fetched content"
        );
    }
}
