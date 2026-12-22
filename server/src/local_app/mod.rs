//! Exposes the local Cursor integration.
mod account;
mod ca;
mod proxy;
mod settings;

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{store::Store, Error, Result};

use self::{ca::CaManager, proxy::ProxyRuntime};

fn user_dir() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| Error::Config("cannot resolve user home directory".into()))?;
    match std::env::consts::OS {
        "macos" => Ok(home.join("Library/Application Support/Cursor/User")),
        "windows" => Ok(std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Cursor/User")),
        "linux" => Ok(std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Cursor/User")),
        platform => Err(Error::Config(format!(
            "Cursor integration is unsupported on {platform}"
        ))),
    }
}

pub(crate) fn proxy_host_allowed(host: &str) -> bool {
    proxy::is_cursor_host(host)
}

pub(crate) fn request_uses_local_cursor_token(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(account::is_local_cursor_authorization)
}

#[cfg(test)]
pub(crate) fn local_cursor_authorization() -> String {
    format!("Bearer {}", account::local_token())
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaState {
    Missing,
    Untrusted,
    Ready,
    Invalid,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationState {
    Disabled,
    Enabled,
    Degraded,
}

#[derive(Clone, Debug, Serialize)]
pub struct CursorHarnessStatus {
    pub platform: &'static str,
    pub ca: CaState,
    pub configured_models: usize,
    pub enabled_models: usize,
    pub integration: IntegrationState,
    pub settings_applied: bool,
    pub proxy_url: Option<String>,
    pub ca_install_command: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
pub struct SetEnabled {
    pub enabled: bool,
}

#[derive(Clone)]
pub struct CursorHarness {
    inner: Arc<Inner>,
}

struct Inner {
    store: Store,
    ca: CaManager,
    backend_addr: RwLock<Option<SocketAddr>>,
    proxy: Mutex<ProxyRuntime>,
}

impl CursorHarness {
    pub fn new(store: Store) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Inner {
                store,
                ca: CaManager::managed()?,
                backend_addr: RwLock::new(None),
                proxy: Mutex::new(ProxyRuntime::default()),
            }),
        })
    }

    pub fn set_backend_addr(&self, addr: SocketAddr) {
        *self.inner.backend_addr.write() = Some(addr);
    }

    pub async fn proxy_port(&self) -> Option<u16> {
        self.inner.proxy.lock().await.port()
    }

    pub async fn cleanup_stale_settings(&self) -> Result<()> {
        tokio::task::spawn_blocking(settings::clear_stale_managed_settings)
            .await
            .map_err(|e| Error::Store(e.to_string()))?
    }

    pub(crate) async fn restore_takeover(&self) -> Result<()> {
        if self.inner.store.cursor_takeover_enabled().await?
            && matches!(self.inner.ca.state().await?, CaState::Ready)
        {
            self.enable().await?;
        }
        Ok(())
    }

    pub async fn status(&self) -> Result<CursorHarnessStatus> {
        let configured_models: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM model_configs")
            .fetch_one(self.inner.store.pool())
            .await?;
        let configured_models = configured_models as usize;
        let enabled_models = configured_models;
        let ca = self.inner.ca.state().await?;
        let proxy = self.inner.proxy.lock().await;
        let proxy_url = proxy.url();
        let settings_applied = if let Some(url) = proxy_url.clone() {
            tokio::task::spawn_blocking(move || settings::settings_match(&url))
                .await
                .map_err(|e| Error::Store(e.to_string()))??
        } else {
            false
        };
        let integration = match (proxy.running(), settings_applied) {
            (false, false) => IntegrationState::Disabled,
            (true, true) => IntegrationState::Enabled,
            _ => IntegrationState::Degraded,
        };
        Ok(CursorHarnessStatus {
            platform: std::env::consts::OS,
            ca,
            configured_models,
            enabled_models,
            integration,
            settings_applied,
            proxy_url,
            ca_install_command: self.inner.ca.install_command(),
        })
    }

    pub async fn initialize_ca(&self) -> Result<CursorHarnessStatus> {
        self.inner.ca.initialize().await?;
        self.restore_takeover().await?;
        self.status().await
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<CursorHarnessStatus> {
        if enabled {
            self.enable().await?;
            self.inner.store.set_cursor_takeover_enabled(true).await?;
        } else {
            self.inner.store.set_cursor_takeover_enabled(false).await?;
            self.disable().await?;
        }
        self.status().await
    }

    async fn enable(&self) -> Result<()> {
        if !matches!(self.inner.ca.state().await?, CaState::Ready) {
            return Err(Error::Config(
                "initialize and trust the CA before enabling Cursor".into(),
            ));
        }
        let backend_addr = self
            .inner
            .backend_addr
            .read()
            .ok_or_else(|| Error::Config("local management server is not ready".into()))?;
        let mut proxy = self.inner.proxy.lock().await;
        if proxy.running() {
            if let Some(url) = proxy.url() {
                apply_cursor_configuration(&url).await?;
            }
            return Ok(());
        }
        let manager = self.inner.ca.clone();
        let ca = tokio::task::spawn_blocking(move || manager.load())
            .await
            .map_err(|e| Error::Store(e.to_string()))??;
        let requested_port = self.inner.store.port_settings().await?.proxy_port;
        let (url, actual_port) = proxy.start(backend_addr, ca, requested_port).await?;
        if let Err(error) = self.inner.store.set_proxy_port(actual_port).await {
            proxy.stop().await;
            return Err(error);
        }
        if let Err(error) = apply_cursor_configuration(&url).await {
            proxy.stop().await;
            return Err(error);
        }
        Ok(())
    }

    pub async fn disable(&self) -> Result<()> {
        let mut proxy = self.inner.proxy.lock().await;
        tokio::task::spawn_blocking(settings::clear_proxy_settings)
            .await
            .map_err(|e| Error::Store(e.to_string()))??;
        proxy.stop().await;
        Ok(())
    }
}

async fn apply_cursor_configuration(proxy_url: &str) -> Result<()> {
    account::inject_if_missing().await?;
    let url = proxy_url.to_owned();
    tokio::task::spawn_blocking(move || settings::write_proxy_settings(&url))
        .await
        .map_err(|e| Error::Store(e.to_string()))?
}
