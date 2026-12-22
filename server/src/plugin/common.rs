//! Shared utilities for native auth providers: JWT decoding, fingerprinting,
//! HTTP JSON/form helpers, credential file collection, and RFC 1321 MD5.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

/// Structured HTTP failure returned by upstream auth/billing/catalog/stream calls.
#[derive(Debug)]
pub(crate) struct HttpFailure {
    pub status: u16,
    pub body: String,
    pub message: String,
}

impl HttpFailure {
    pub fn new(status: u16, body: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            message: message.into(),
        }
    }

    /// Parses `"<Label> <STATUS> ...: <body>"` errors returned by `provider::attempt::send_once`.
    pub fn from_provider_error(error: &Error) -> Option<Self> {
        let Error::Provider(text) = error else {
            return None;
        };
        let (head, body) = text.split_once(": ")?;
        let status = head.split_whitespace().find_map(|token| {
            token
                .parse::<u16>()
                .ok()
                .filter(|code| (100..600).contains(code))
        })?;
        Some(Self {
            status,
            body: body.to_owned(),
            message: text.clone(),
        })
    }
}

pub(crate) fn obj(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

pub(crate) fn text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub(crate) fn first_text(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| text(map.get(*key)))
}

pub(crate) fn number(value: Option<&Value>) -> Option<f64> {
    let v = value?;
    if let Some(n) = v.as_f64().filter(|n| n.is_finite()) {
        return Some(n);
    }
    v.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite())
}

pub(crate) fn positive_u64(value: Option<&Value>) -> Option<u64> {
    let n = number(value)?;
    (n > 0.0).then_some(n.floor() as u64)
}

pub(crate) fn clamp_percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

pub(crate) fn parse_timestamp_ms(value: Option<&Value>) -> Option<i64> {
    if let Some(n) = number(value) {
        return Some(if n > 10_000_000_000.0 {
            n as i64
        } else {
            (n * 1000.0) as i64
        });
    }
    let raw = value.and_then(Value::as_str)?;
    chrono::DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

pub(crate) fn decode_jwt_payload(token: &str) -> Option<Map<String, Value>> {
    let encoded = token.split('.').nth(1)?;
    let bytes = URL_SAFE_NO_PAD.decode(encoded.trim_end_matches('=')).ok()?;
    serde_json::from_slice::<Value>(&bytes)
        .ok()
        .and_then(|v| v.as_object().cloned())
}

pub(crate) fn claim(payload: Option<&Map<String, Value>>, key: &str) -> Option<String> {
    payload.and_then(|map| text(map.get(key)))
}

pub(crate) fn token_fingerprint(token: &str) -> String {
    let digest = Sha256::digest(token.as_bytes());
    hex::encode(&digest[..8])
}

pub(crate) fn slug_display_name(id: &str) -> String {
    id.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) if !first.is_ascii_digit() => {
                    format!("{}{}", first.to_ascii_uppercase(), chars.as_str())
                }
                _ => part.to_owned(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn parse_json_object(body: &str) -> Map<String, Value> {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

pub(crate) async fn send_text(request: reqwest::RequestBuilder) -> Result<(u16, String)> {
    let response = request.send().await?;
    let status = response.status().as_u16();
    let body = response.text().await?;
    Ok((status, body))
}

/// Recursively walks arbitrary JSON arrays/objects (`accounts`, `credentials`, `items`, `keys`)
/// and invokes `visit` on every leaf credential object (skipping `disabled == true`).
pub(crate) fn walk_credential_objects(
    value: &Value,
    container_keys: &[&str],
    visit: &mut impl FnMut(&Map<String, Value>),
) {
    if let Some(array) = value.as_array() {
        for item in array {
            walk_credential_objects(item, container_keys, visit);
        }
        return;
    }
    let Some(item) = value.as_object() else {
        return;
    };
    if item.get("disabled").and_then(Value::as_bool) == Some(true) {
        return;
    }
    for key in container_keys {
        if let Some(nested) = item.get(*key).filter(|v| v.is_array()) {
            walk_credential_objects(nested, container_keys, visit);
            return;
        }
    }
    visit(item);
}

/// Compact RFC 1321 MD5 hex digest (used exclusively for Qoder model-list request signatures).
pub(crate) fn md5_hex(input: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];
    let mut msg = input.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) = (
        0x67452301_u32,
        0xefcdab89_u32,
        0x98badcfe_u32,
        0x10325476_u32,
    );
    for chunk in msg.chunks_exact(64) {
        let mut m = [0_u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            *w = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let next_d = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = next_d;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = [0_u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    hex::encode(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_rfc_1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
    }

    #[test]
    fn extracts_http_failure_from_provider_error() {
        let error =
            Error::Provider("OpenAI Chat 429 Too Many Requests: {\"error\":\"quota\"}".into());
        let failure = HttpFailure::from_provider_error(&error).unwrap();
        assert_eq!(failure.status, 429);
        assert_eq!(failure.body, "{\"error\":\"quota\"}");
    }
}
