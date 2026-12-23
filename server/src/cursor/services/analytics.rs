//! Implements Cursor analytics endpoints and event handling.
use crate::cursor::protocol::connect;
use axum::{
    body::Body,
    extract::Extension,
    http::{Request, Response},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use prost::Message;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::{api::cursor::proxy, Error, Result};

pub const BOOTSTRAP_STATSIG_PATH: &str = "/aiserver.v1.AnalyticsService/BootstrapStatsig";
const AGENT_RETRIES_GATE: &str = "nal_agent_retries";
const AGENT_WEBSOCKET_GATE: &str = "nal_websocket_client";
const AGENT_HOST_LOCAL_LOOP_GATE: &str = "agent_host_local_loop";
const LOCAL_RULE: &str = "local_enabled";
const LOCAL_DISABLED_RULE: &str = "local_disabled";

#[derive(Clone, PartialEq, Message)]
struct BootstrapStatsigResponse {
    #[prost(string, tag = "1")]
    config: String,
    #[prost(uint64, tag = "2")]
    generated_at_ms: u64,
}

pub async fn bootstrap_statsig(
    Extension(upstream): Extension<proxy::CursorProxy>,
    request: Request<Body>,
) -> Result<Response<Body>> {
    match proxy::forward_buffered(&upstream, request).await {
        Ok(response) if response.status.is_success() => match patch_upstream(response) {
            Ok(response) => Ok(response),
            Err(error) => {
                tracing::warn!(%error, "Cursor Statsig bootstrap was invalid; using local bootstrap");
                local_response()
            }
        },
        Ok(response) => {
            tracing::warn!(status = %response.status, "Cursor Statsig bootstrap was rejected; using local bootstrap");
            local_response()
        }
        Err(error) => {
            tracing::warn!(%error, "Cursor Statsig bootstrap was unavailable; using local bootstrap");
            local_response()
        }
    }
}

fn patch_upstream(response: proxy::BufferedResponse) -> Result<Response<Body>> {
    let (framed, payload) =
        connect::unary_payload(&response.body, "patch compressed or terminal Statsig frame")?;
    let mut message = BootstrapStatsigResponse::decode(payload)?;
    let mut config = serde_json::from_str::<Value>(&message.config)?;
    enable_agent_retries(&mut config)?;
    let hash_used = config
        .get("hash_used")
        .and_then(Value::as_str)
        .unwrap_or("none");
    tracing::info!(
        hash_used,
        "patched Cursor BootstrapStatsig gates (retries=on, websocket=off, local_loop=off)"
    );
    message.config = serde_json::to_string(&config)?;
    Ok(response.with_body(connect::unary_bytes(&message.encode_to_vec(), &[], framed)))
}

fn local_response() -> Result<Response<Body>> {
    let generated_at_ms = chrono::Utc::now().timestamp_millis() as u64;
    let mut config = json!({
        "feature_gates": {},
        "dynamic_configs": {},
        "layer_configs": {},
        "user": {
            "userID": "local_ultra",
            "customIDs": { "localUserID": "local_ultra" }
        },
        "has_updates": true,
        "hash_used": "none",
        "sdkParams": {
            "stableID": "local_ultra",
            "disableDiagnosticsLogging": true
        },
        "time": generated_at_ms
    });
    enable_agent_retries(&mut config)?;
    let message = BootstrapStatsigResponse {
        config: serde_json::to_string(&config)?,
        generated_at_ms,
    };
    connect::proto(message)
}

fn enable_agent_retries(config: &mut Value) -> Result<()> {
    let retries_key = statsig_key(config, AGENT_RETRIES_GATE);
    let websocket_key = statsig_key(config, AGENT_WEBSOCKET_GATE);
    let local_loop_key = statsig_key(config, AGENT_HOST_LOCAL_LOOP_GATE);
    let root = config
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig bootstrap config must be an object".into()))?;
    let gates = root
        .entry("feature_gates")
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| Error::Protocol("Statsig feature_gates must be an object".into()))?;
    gates.insert(retries_key.clone(), gate(&retries_key, true, LOCAL_RULE));
    gates.insert(
        websocket_key.clone(),
        gate(&websocket_key, false, LOCAL_DISABLED_RULE),
    );
    gates.insert(
        local_loop_key.clone(),
        gate(&local_loop_key, false, LOCAL_DISABLED_RULE),
    );
    Ok(())
}

fn statsig_key(config: &Value, name: &str) -> String {
    match config.get("hash_used").and_then(Value::as_str) {
        Some("djb2") => djb2(name),
        Some("sha256") => STANDARD.encode(Sha256::digest(name.as_bytes())),
        _ => name.to_owned(),
    }
}

fn djb2(value: &str) -> String {
    value
        .encode_utf16()
        .fold(0_u32, |hash, character| {
            hash.wrapping_mul(31).wrapping_add(u32::from(character))
        })
        .to_string()
}

fn gate(name: &str, value: bool, rule: &str) -> Value {
    json!({
        "name": name,
        "value": value,
        "rule_id": rule,
        "ruleID": rule,
        "group_name": rule,
        "groupName": rule,
        "secondary_exposures": [],
        "secondaryExposures": [],
        "undelegated_secondary_exposures": [],
        "undelegatedSecondaryExposures": [],
        "is_device_based": false,
        "isDeviceBased": false,
        "id_type": "userID",
        "idType": "userID"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_patches_retries_on_and_websocket_off() {
        let mut config = json!({
            "hash_used": "none",
            "feature_gates": {
                "nal_websocket_client": { "name": "nal_websocket_client", "value": true },
                "agent_host_local_loop": { "name": "agent_host_local_loop", "value": true }
            }
        });
        enable_agent_retries(&mut config).expect("patch gates");
        assert_eq!(config["feature_gates"]["nal_agent_retries"]["value"], true);
        assert_eq!(
            config["feature_gates"]["nal_websocket_client"]["value"],
            false
        );
        assert_eq!(
            config["feature_gates"]["agent_host_local_loop"]["value"],
            false
        );
    }
}
