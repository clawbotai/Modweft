//! Native Qoder Desktop auth provider (RSA-PKCS1 + AES-128-CBC + MD5 catalog,
//! JobToken refresh, and bare-newline SSE frame normalization hook).
use std::sync::{Arc, Mutex};

use aws_lc_rs::{
    cipher::{EncryptionContext, PaddedBlockEncryptingKey, UnboundCipherKey, AES_128},
    iv::FixedLength,
    rand::{SecureRandom, SystemRandom},
};
use base64::{engine::general_purpose::STANDARD, Engine};
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    config::{ByteStream, Hooks, ProviderKind},
    model::{ModelLatency, ProjectedContent, ProviderReplayState, Role},
    plugin::{
        common::{md5_hex, obj, parse_timestamp_ms, send_text, text, HttpFailure},
        descriptor::{
            icon_data_url, include_icon, ImportDefinition, PluginDefinition, ProviderDefinition,
            ResourceDefinition, ResourcePresentation,
        },
        local_import::LocalImportSource,
        state::{
            now_ms, ModelReasoningCapabilities, ResourceDraft, ResourcePatch, ResourceRecord,
            ResourceState, StoredModel, REFRESH_LOCKS,
        },
    },
    provider::ModelEvent,
    Error, Result,
};

use super::{
    header_map, stream_via_builtin, BoxFuture, ImportFile, ImportOutcome, InvokeInput,
    NativePlugin, ProviderOutcome,
};

const PLUGIN_ID: &str = "dev.cursorbyok.plugins.qoder-auth";
const RESOURCE_TYPE: &str = "qoder-account";
const OPENAPI: &str = "https://openapi.qoder.sh";
const CLIENT_ID: &str = "732aef47-9cf2-46a2-95fe-4cebb5d0d1fa";
const MODEL_LIST_PATH: &str = "/api/v2/model/list";
const CHAT_URL: &str = "https://api2-v2.qoder.sh/model/v1/chat/completions";
const PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----\n\
MIGfMA0GCSqGSIb3DQEBAQUAA4GNADCBiQKBgQDA8iMH5c02LilrsERw9t6Pv5Nc\n\
4k6Pz1EaDicBMpdpxKduSZu5OANqUq8er4GM95omAGIOPOh+Nx0spthYA2BqGz+l\n\
6HRkPJ7S236FZz73In/KVuLnwI8JJ2CbuJap8kvheCCZpmAWpb/cPx/3Vr/J6I17\n\
XcW+ML9FoCI6AOvOzwIDAQAB\n\
-----END PUBLIC KEY-----";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct QoderUser {
    id: String,
    name: String,
    email: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AccountData {
    token: String,
    expires_at: String,
    user: QoderUser,
    job_token: String,
    job_expires_at: String,
    job_refresh_token: String,
    job_refresh_expires_at: String,
}

pub(crate) struct QoderPlugin {
    definition: PluginDefinition,
}

impl QoderPlugin {
    pub fn new() -> Self {
        Self {
            definition: PluginDefinition {
                id: PLUGIN_ID,
                name: "Qoder",
                version: "0.1.1",
                author: None,
                icon: include_icon!("qoder"),
                providers: vec![ProviderDefinition {
                    id: "qoder".into(),
                    display_name: json!("Qoder"),
                    description: json!({
                        "zh-CN": "使用 Qoder 账号提供的具体模型。",
                        "en-US": "Use models included with your Qoder account.",
                    }),
                    provider_type: "qoder".into(),
                    resource_type: Some(RESOURCE_TYPE.into()),
                    has_models: true,
                }],
                resources: vec![ResourceDefinition {
                    resource_type: RESOURCE_TYPE.into(),
                    display_name: json!({ "zh-CN": "Qoder 账号", "en-US": "Qoder accounts" }),
                    add: vec![],
                    import: Some(ImportDefinition {
                        display_name: json!({
                            "zh-CN": "从本机 Qoder 添加",
                            "en-US": "Add from Qoder on this Mac",
                        }),
                        description: json!({
                            "zh-CN": "先在 Qoder 桌面版登录，再添加当前账号并同步模型。",
                            "en-US": "Sign in to Qoder Desktop, then add the current account and sync its models.",
                        }),
                        accept: vec![],
                        multiple: false,
                        local_source: Some(LocalImportSource::Qoder),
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
    text(value).ok_or_else(|| Error::Config(format!("Qoder 缺少{field}")))
}

fn parse_expiry(raw: &str) -> Result<i64> {
    parse_timestamp_ms(Some(&Value::String(raw.to_owned())))
        .ok_or_else(|| Error::Config("Qoder 令牌有效期无效".into()))
}

async fn job_request(
    client: &reqwest::Client,
    mut data: AccountData,
    refresh: bool,
) -> std::result::Result<AccountData, HttpFailure> {
    if !refresh && parse_expiry(&data.expires_at).unwrap_or(0) <= now_ms() {
        return Err(HttpFailure::new(
            401,
            "",
            "请在 Qoder 中重新登录，再重新添加账号",
        ));
    }
    let url = format!(
        "{OPENAPI}{}",
        if refresh {
            "/api/v1/jobToken/refresh"
        } else {
            "/api/v1/me/jobToken"
        }
    );
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .header("accept", "application/json");
    if !refresh {
        req = req.bearer_auth(&data.token);
    }
    let payload = if refresh {
        json!({ "refresh_token": data.job_refresh_token })
    } else {
        json!({ "clientId": CLIENT_ID })
    };
    let (status, body) = send_text(req.json(&payload))
        .await
        .map_err(|e| HttpFailure::new(0, "", e.to_string()))?;
    if !(200..300).contains(&status) {
        return Err(HttpFailure::new(status, body.clone(), body));
    }
    let parsed: Value = serde_json::from_str(&body)
        .map_err(|_| HttpFailure::new(status, body.clone(), "Qoder 响应格式错误"))?;
    let map =
        obj(&parsed).ok_or_else(|| HttpFailure::new(status, body.clone(), "Qoder 响应格式错误"))?;
    data.job_token = required(map.get("token"), "调用令牌")
        .map_err(|e| HttpFailure::new(status, "", e.to_string()))?;
    data.job_expires_at = required(map.get("expires_at"), "令牌有效期")
        .map_err(|e| HttpFailure::new(status, "", e.to_string()))?;
    data.job_refresh_token = required(map.get("refresh_token"), "调用续期令牌")
        .map_err(|e| HttpFailure::new(status, "", e.to_string()))?;
    data.job_refresh_expires_at = required(map.get("refresh_token_expires_at"), "令牌有效期")
        .map_err(|e| HttpFailure::new(status, "", e.to_string()))?;
    let exp = parse_expiry(&data.job_expires_at)
        .map_err(|e| HttpFailure::new(status, "", e.to_string()))?;
    if exp <= now_ms() {
        return Err(HttpFailure::new(status, "", "Qoder 返回的调用令牌已经过期"));
    }
    Ok(data)
}

fn read_der_tlv(input: &[u8], expected_tag: u8) -> Result<(&[u8], &[u8])> {
    let (&tag, rest) = input
        .split_first()
        .ok_or_else(|| Error::Config("Qoder 公钥 DER 截断".into()))?;
    if tag != expected_tag {
        return Err(Error::Config("Qoder 公钥 DER 标签无效".into()));
    }
    let (&first_len, rest) = rest
        .split_first()
        .ok_or_else(|| Error::Config("Qoder 公钥 DER 长度截断".into()))?;
    let (len, rest) = if first_len & 0x80 == 0 {
        (first_len as usize, rest)
    } else {
        let count = (first_len & 0x7f) as usize;
        if count == 0 || count > 4 || rest.len() < count {
            return Err(Error::Config("Qoder 公钥 DER 长度无效".into()));
        }
        let mut len = 0usize;
        for &b in &rest[..count] {
            len = (len << 8) | (b as usize);
        }
        (len, &rest[count..])
    };
    if rest.len() < len {
        return Err(Error::Config("Qoder 公钥 DER 内容截断".into()));
    }
    Ok((&rest[..len], &rest[len..]))
}

/// Parses an X.509 SubjectPublicKeyInfo DER RSA public key into big-endian `(n, e)`.
fn parse_spki_rsa_public_key(der: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let (spki, _) = read_der_tlv(der, 0x30)?;
    let (_alg_id, rest) = read_der_tlv(spki, 0x30)?;
    let (bit_string, _) = read_der_tlv(rest, 0x03)?;
    let (&unused_bits, pkcs1_der) = bit_string
        .split_first()
        .ok_or_else(|| Error::Config("Qoder 公钥 BIT STRING 为空".into()))?;
    if unused_bits != 0 {
        return Err(Error::Config("Qoder 公钥 BIT STRING 对齐无效".into()));
    }
    let (seq, _) = read_der_tlv(pkcs1_der, 0x30)?;
    let (n_raw, rest) = read_der_tlv(seq, 0x02)?;
    let (e_raw, _) = read_der_tlv(rest, 0x02)?;
    let strip_leading_zero = |b: &[u8]| -> Vec<u8> {
        let trimmed = b.iter().position(|&x| x != 0).map_or(&b[..0], |i| &b[i..]);
        trimmed.to_vec()
    };
    let n = strip_leading_zero(n_raw);
    let e = strip_leading_zero(e_raw);
    if n.is_empty() || e.is_empty() {
        return Err(Error::Config("Qoder 公钥模数或指数为空".into()));
    }
    Ok((n, e))
}

fn limbs_from_be(bytes: &[u8]) -> Vec<u64> {
    let mut out = Vec::with_capacity(bytes.len().div_ceil(8));
    for chunk in bytes.rchunks(8) {
        let mut limb = 0u64;
        for &b in chunk {
            limb = (limb << 8) | (b as u64);
        }
        out.push(limb);
    }
    while out.last() == Some(&0) {
        out.pop();
    }
    out
}

fn limbs_to_be_padded(limbs: &[u64], len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for (i, &limb) in limbs.iter().enumerate() {
        let bytes = limb.to_be_bytes();
        for (j, &b) in bytes.iter().rev().enumerate() {
            let pos = i * 8 + j;
            if pos < len {
                out[len - 1 - pos] = b;
            }
        }
    }
    out
}

fn cmp_limbs(a: &[u64], b: &[u64]) -> std::cmp::Ordering {
    let alen = a.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
    let blen = b.iter().rposition(|&x| x != 0).map_or(0, |i| i + 1);
    alen.cmp(&blen).then_with(|| {
        for i in (0..alen).rev() {
            let ord = a[i].cmp(&b[i]);
            if ord != std::cmp::Ordering::Equal {
                return ord;
            }
        }
        std::cmp::Ordering::Equal
    })
}

fn sub_limbs_assign(a: &mut Vec<u64>, b: &[u64]) {
    let mut borrow = 0u128;
    for (i, limb) in a.iter_mut().enumerate() {
        let bv = *b.get(i).unwrap_or(&0) as u128;
        let av = *limb as u128;
        let (diff, next_borrow) = if av >= bv + borrow {
            (av - bv - borrow, 0)
        } else {
            ((1u128 << 64) + av - bv - borrow, 1)
        };
        *limb = diff as u64;
        borrow = next_borrow;
    }
    while a.last() == Some(&0) {
        a.pop();
    }
}

fn add_mod(a: &mut Vec<u64>, b: &[u64], m: &[u64]) {
    let n = a.len().max(b.len());
    a.resize(n, 0);
    let mut carry = 0u128;
    for (i, limb) in a.iter_mut().enumerate() {
        let sum = (*limb as u128) + (*b.get(i).unwrap_or(&0) as u128) + carry;
        *limb = sum as u64;
        carry = sum >> 64;
    }
    if carry != 0 {
        a.push(carry as u64);
    }
    while cmp_limbs(a, m) != std::cmp::Ordering::Less {
        sub_limbs_assign(a, m);
    }
}

fn dbl_mod(a: &mut Vec<u64>, m: &[u64]) {
    let mut carry = 0u64;
    for limb in a.iter_mut() {
        let next = *limb >> 63;
        *limb = (*limb << 1) | carry;
        carry = next;
    }
    if carry != 0 {
        a.push(carry);
    }
    if cmp_limbs(a, m) != std::cmp::Ordering::Less {
        sub_limbs_assign(a, m);
    }
}

fn mul_mod(a: &[u64], b: &[u64], m: &[u64]) -> Vec<u64> {
    let mut res = Vec::with_capacity(m.len() + 1);
    let Some(top) = a.iter().rposition(|&x| x != 0) else {
        return res;
    };
    for i in (0..=top).rev() {
        let limb = a[i];
        let start_bit = if i == top {
            63 - limb.leading_zeros() as usize
        } else {
            63
        };
        for bit in (0..=start_bit).rev() {
            dbl_mod(&mut res, m);
            if (limb >> bit) & 1 != 0 {
                add_mod(&mut res, b, m);
            }
        }
    }
    res
}

fn mod_pow_be(base: &[u8], exp: &[u8], modulus: &[u8]) -> Vec<u8> {
    let m = limbs_from_be(modulus);
    let mut base_mod = Vec::with_capacity(m.len() + 1);
    for &byte in base {
        for bit in (0..8).rev() {
            dbl_mod(&mut base_mod, &m);
            if (byte >> bit) & 1 != 0 {
                add_mod(&mut base_mod, &[1], &m);
            }
        }
    }
    let mut acc = vec![1u64];
    for &byte in exp {
        for bit in (0..8).rev() {
            acc = mul_mod(&acc, &acc, &m);
            if (byte >> bit) & 1 != 0 {
                acc = mul_mod(&acc, &base_mod, &m);
            }
        }
    }
    limbs_to_be_padded(&acc, modulus.len())
}

/// RSAES-PKCS1-v1_5 encryption supporting Qoder's 1024-bit public key (which
/// `aws-lc-rs` rejects due to its 2048-bit minimum key-size floor).
fn rsa_pkcs1_v15_encrypt_spki(spki_der: &[u8], message: &[u8]) -> Result<Vec<u8>> {
    let (n, e) = parse_spki_rsa_public_key(spki_der)?;
    let k = n.len();
    if message.len() + 11 > k {
        return Err(Error::Config("Qoder RSA 明文过长".into()));
    }
    let ps_len = k - message.len() - 3;
    let rng = SystemRandom::new();
    let mut ps = Vec::with_capacity(ps_len);
    let mut scratch = [0u8; 64];
    while ps.len() < ps_len {
        rng.fill(&mut scratch)
            .map_err(|_| Error::Config("Qoder RSA 随机数生成失败".into()))?;
        for &b in &scratch {
            if b != 0 {
                ps.push(b);
                if ps.len() == ps_len {
                    break;
                }
            }
        }
    }
    let mut em = Vec::with_capacity(k);
    em.push(0x00);
    em.push(0x02);
    em.extend_from_slice(&ps);
    em.push(0x00);
    em.extend_from_slice(message);
    Ok(mod_pow_be(&em, &e, &n))
}

fn catalog_headers(data: &AccountData) -> Result<reqwest::header::HeaderMap> {
    if parse_expiry(&data.expires_at)? <= now_ms() {
        return Err(Error::Config(
            "请在 Qoder 中重新登录，再重新添加账号".into(),
        ));
    }
    let key_str = uuid::Uuid::new_v4().simple().to_string();
    let key_bytes: [u8; 16] = key_str.as_bytes()[..16].try_into().unwrap();
    let cipher = PaddedBlockEncryptingKey::cbc_pkcs7(
        UnboundCipherKey::new(&AES_128, &key_bytes)
            .map_err(|_| Error::Config("AES key error".into()))?,
    )
    .map_err(|_| Error::Config("AES cipher error".into()))?;
    let mut info_buf = serde_json::to_vec(&json!({
        "uid": data.user.id,
        "aid": "",
        "name": data.user.name,
        "email": data.user.email,
        "security_oauth_token": data.token,
    }))?;
    cipher
        .less_safe_encrypt(
            &mut info_buf,
            EncryptionContext::Iv128(FixedLength::from(key_bytes)),
        )
        .map_err(|_| Error::Config("Qoder AES 加密失败".into()))?;
    let info = STANDARD.encode(&info_buf);

    let pem_block =
        pem::parse(PUBLIC_KEY_PEM).map_err(|_| Error::Config("Qoder 公钥格式错误".into()))?;
    let enc_key = rsa_pkcs1_v15_encrypt_spki(pem_block.contents(), &key_bytes)?;
    let encrypted_key = STANDARD.encode(&enc_key);

    let payload = STANDARD.encode(serde_json::to_vec(&json!({
        "version": "v1",
        "requestId": uuid::Uuid::new_v4().simple().to_string(),
        "info": info,
        "cosyVersion": "1.0.0",
        "ideVersion": "0.5.1",
    }))?);
    let timestamp = (now_ms() / 1000).to_string();
    let sig_input = format!("{payload}\n{encrypted_key}\n{timestamp}\n\n{MODEL_LIST_PATH}");
    let signature = md5_hex(sig_input.as_bytes());
    let auth = format!("Bearer COSY.{payload}.{signature}");

    header_map(&[
        ("accept", "application/json"),
        ("cosy-user", &data.user.id),
        ("cosy-key", &encrypted_key),
        ("cosy-date", &timestamp),
        ("cosy-clienttype", "10"),
        ("cosy-business-product", "app"),
        ("authorization", &auth),
    ])
}

fn validate_qoder_payload(
    event_name: &str,
    payload: &str,
    captured_reasoning_item: &Arc<Mutex<Option<Value>>>,
) -> Result<Bytes> {
    if payload != "[DONE]" {
        let parsed: Value = serde_json::from_str(payload)
            .map_err(|e| Error::Provider(format!("Qoder SSE JSON 无效: {e}")))?;
        if event_name == "error"
            || parsed.get("type").and_then(Value::as_str) == Some("provider_error")
        {
            let code = parsed.get("code").map(Value::to_string).unwrap_or_default();
            let msg = parsed.get("message").and_then(Value::as_str).unwrap_or("");
            let details = parsed.get("details").and_then(Value::as_str).unwrap_or("");
            let suffix = if details.is_empty() {
                String::new()
            } else {
                format!("：{details}")
            };
            return Err(Error::Provider(format!("Qoder {code}: {msg}{suffix}")));
        }
        if let Some(item) = parsed.pointer("/choices/0/delta/reasoning_item") {
            if !item.is_null() {
                if let Ok(mut slot) = captured_reasoning_item.lock() {
                    *slot = Some(item.clone());
                }
            }
        }
    }
    Ok(Bytes::from(format!("data: {payload}\n\n")))
}

/// Normalizes Qoder SSE streams where long JSON payloads contain bare newlines
/// without a `data:` prefix, detects `provider_error`, and captures `reasoning_item`.
fn qoder_frame_normalizer(
    input: ByteStream,
    captured_reasoning_item: Arc<Mutex<Option<Value>>>,
) -> ByteStream {
    Box::pin(async_stream::stream! {
        let mut raw_buf = Vec::<u8>::new();
        let mut event_name = String::new();
        let mut payload = String::new();
        let mut inner = input;
        while let Some(chunk_res) = inner.next().await {
            let chunk = match chunk_res {
                Ok(c) => c,
                Err(e) => {
                    yield Err(e);
                    return;
                }
            };
            raw_buf.extend_from_slice(&chunk);
            while let Some(pos) = raw_buf.iter().position(|&b| b == b'\n') {
                let mut line_bytes = raw_buf.drain(..=pos).collect::<Vec<_>>();
                while matches!(line_bytes.last(), Some(b'\n' | b'\r')) {
                    line_bytes.pop();
                }
                let line = String::from_utf8_lossy(&line_bytes);
                if let Some(rest) = line.strip_prefix("data:") {
                    payload.push_str(rest.trim_start());
                    continue;
                }
                if !line.is_empty() {
                    if !payload.is_empty() {
                        payload.push_str(&line);
                    } else if let Some(ev) = line.strip_prefix("event:") {
                        event_name = ev.trim().to_owned();
                    }
                    continue;
                }
                if payload.is_empty() {
                    event_name.clear();
                    continue;
                }
                let frame = validate_qoder_payload(&event_name, &payload, &captured_reasoning_item);
                payload.clear();
                event_name.clear();
                match frame {
                    Ok(bytes) => yield Ok(bytes),
                    Err(e) => {
                        yield Err(e);
                        return;
                    }
                }
            }
        }
        if !raw_buf.is_empty() {
            while matches!(raw_buf.last(), Some(b'\n' | b'\r')) {
                raw_buf.pop();
            }
            let line = String::from_utf8_lossy(&raw_buf);
            if let Some(rest) = line.strip_prefix("data:") {
                payload.push_str(rest.trim_start());
            } else if !line.is_empty() && !payload.is_empty() {
                payload.push_str(&line);
            }
        }
        if !payload.is_empty() {
            match validate_qoder_payload(&event_name, &payload, &captured_reasoning_item) {
                Ok(bytes) => yield Ok(bytes),
                Err(e) => yield Err(e),
            }
        }
    })
}

impl NativePlugin for QoderPlugin {
    fn definition(&self) -> &PluginDefinition {
        &self.definition
    }

    fn present(&self, resource: &ResourceRecord) -> ResourcePresentation {
        match serde_json::from_value::<AccountData>(resource.private_data.clone()) {
            Ok(data) => ResourcePresentation {
                display_name: data.user.name,
                description: json!(data.user.email),
                metrics: vec![],
            },
            Err(_) => ResourcePresentation {
                display_name: "Qoder account".into(),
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
                .map_err(|_| Error::Config("Qoder 账号数据无效".into()))?;
            match job_request(client, data, false).await {
                Ok(updated) => Ok(ResourcePatch {
                    private_data: Some(serde_json::to_value(updated)?),
                    state: Some(ResourceState::Ready),
                }),
                Err(f) if f.status == 401 || f.status == 403 => Ok(ResourcePatch {
                    private_data: None,
                    state: Some(ResourceState::invalid(
                        "请在 Qoder 中重新登录，再重新添加账号",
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
                let raw: Value = serde_json::from_str(&file.content)
                    .map_err(|_| Error::Config("Qoder 凭证 JSON 无效".into()))?;
                let map = obj(&raw).ok_or_else(|| Error::Config("Qoder 响应格式错误".into()))?;
                let user = map
                    .get("user")
                    .and_then(obj)
                    .ok_or_else(|| Error::Config("Qoder 响应格式错误".into()))?;
                let expires_at = required(map.get("expiresAt"), "令牌有效期")?;
                let _ = parse_expiry(&expires_at)?;
                let seed = AccountData {
                    token: required(map.get("token"), "登录令牌")?,
                    expires_at,
                    user: QoderUser {
                        id: required(user.get("id"), "账号标识")?,
                        name: required(user.get("name"), "账号名称")?,
                        email: required(user.get("email"), "账号邮箱")?,
                    },
                    job_token: String::new(),
                    job_expires_at: String::new(),
                    job_refresh_token: String::new(),
                    job_refresh_expires_at: String::new(),
                };
                let data = job_request(client, seed, false)
                    .await
                    .map_err(|f| Error::Provider(f.message))?;
                resources.push(ResourceDraft::ready(
                    format!("qoder:{}", data.user.id),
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
            let record = resource.ok_or_else(|| Error::Config("请先添加 Qoder 账号".into()))?;
            let data: AccountData = serde_json::from_value(record.private_data.clone())
                .map_err(|_| Error::Config("Qoder 账号数据无效".into()))?;
            let headers = catalog_headers(&data)?;
            let (status, body) = send_text(
                client
                    .get(format!("https://api2.qoder.sh/algo{MODEL_LIST_PATH}"))
                    .headers(headers),
            )
            .await?;
            if !(200..300).contains(&status) {
                return Err(Error::Provider(format!(
                    "Qoder model list HTTP {status}: {body}"
                )));
            }
            let parsed: Value = serde_json::from_str(&body)
                .map_err(|_| Error::Provider("Qoder 模型目录响应格式错误".into()))?;
            let app = parsed
                .get("app")
                .and_then(Value::as_array)
                .ok_or_else(|| Error::Provider("Qoder 模型目录缺少 app 场景".into()))?;
            const ROUTING: &[&str] = &["auto", "ultimate", "fast", "efficient"];
            const ORDER: &[&str] = &["none", "low", "medium", "high", "xhigh", "max"];
            let mut models = Vec::new();
            for raw in app {
                let Some(m) = obj(raw) else { continue };
                let key = m.get("key").and_then(Value::as_str).unwrap_or("");
                if m.get("enable").and_then(Value::as_bool) != Some(true)
                    || m.get("source").and_then(Value::as_str) != Some("system")
                    || m.get("format").and_then(Value::as_str) != Some("openai")
                    || ROUTING.contains(&key)
                {
                    continue;
                }
                let display_name = m
                    .get("display_name")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Error::Provider("Qoder 模型目录缺少模型标识或名称".into()))?;
                if key.is_empty() {
                    return Err(Error::Provider("Qoder 模型目录缺少模型标识或名称".into()));
                }
                let thinking = m.get("thinking_config").and_then(obj);
                let declared = thinking
                    .and_then(|t| t.get("enabled"))
                    .and_then(obj)
                    .and_then(|e| e.get("efforts"))
                    .and_then(obj);
                let mut efforts: Vec<String> = declared
                    .map(|d| d.keys().cloned().collect())
                    .unwrap_or_default();
                if thinking.and_then(|t| t.get("disabled")).is_some() {
                    efforts.push("none".into());
                }
                efforts.sort_by_key(|e| ORDER.iter().position(|&o| o == e).unwrap_or(99));
                let default_effort = if thinking
                    .and_then(|t| t.get("disabled"))
                    .and_then(obj)
                    .and_then(|d| d.get("is_default"))
                    .and_then(Value::as_bool)
                    == Some(true)
                {
                    Some("none".to_owned())
                } else {
                    declared.and_then(|d| {
                        d.iter().find_map(|(k, v)| {
                            (v.get("is_default").and_then(Value::as_bool) == Some(true))
                                .then(|| k.clone())
                        })
                    })
                };
                if !efforts.is_empty()
                    && !default_effort
                        .as_ref()
                        .is_some_and(|d| efforts.iter().any(|e| e == d))
                {
                    return Err(Error::Provider(format!(
                        "Qoder 模型 {display_name} 未返回有效的默认思考档位"
                    )));
                }
                let mut model = StoredModel::new(key, display_name);
                model.images = m.get("is_vl").and_then(Value::as_bool) == Some(true);
                model.max_output_tokens = m
                    .get("max_output_tokens")
                    .and_then(Value::as_u64)
                    .filter(|&v| v > 0);
                model.reasoning = Some(ModelReasoningCapabilities {
                    efforts,
                    default_effort,
                });
                models.push(model);
            }
            Ok(models)
        })
    }

    fn request_url(&self, _model: &StoredModel) -> String {
        CHAT_URL.into()
    }

    fn invoke<'a>(&'a self, mut input: InvokeInput) -> BoxFuture<'a, ProviderOutcome> {
        Box::pin(async move {
            let Some(record) = input.resource.take() else {
                return ProviderOutcome::RequestError {
                    message: "请先添加 Qoder 账号".into(),
                    patch: None,
                };
            };
            let mut data: AccountData = match serde_json::from_value(record.private_data.clone()) {
                Ok(v) => v,
                Err(_) => {
                    return ProviderOutcome::RequestError {
                        message: "Qoder 账号数据无效".into(),
                        patch: None,
                    }
                }
            };
            // Validate reasoning effort against model's declared capabilities.
            if let Some(reasoning) = &input.model.reasoning {
                let effort = input
                    .invocation
                    .request
                    .model
                    .reasoning
                    .effort
                    .clone()
                    .or_else(|| reasoning.default_effort.clone());
                if let Some(ref e) = effort {
                    if !reasoning.efforts.iter().any(|allowed| allowed == e) {
                        return ProviderOutcome::RequestError {
                            message: format!(
                                "Qoder 模型 {} 不支持思考档位 {e}，可选：{}",
                                input.model.display_name,
                                reasoning.efforts.join("、")
                            ),
                            patch: None,
                        };
                    }
                }
                input.invocation.request.model.reasoning.effort = effort;
            }
            let job_exp = parse_expiry(&data.job_expires_at).unwrap_or(0);
            if job_exp - now_ms() <= 60_000 {
                let _guard = REFRESH_LOCKS.acquire(PLUGIN_ID, &record.id).await;
                if let Ok(Some(latest)) = input
                    .state
                    .resource(PLUGIN_ID, RESOURCE_TYPE, &record.id)
                    .await
                {
                    if let Ok(latest_data) =
                        serde_json::from_value::<AccountData>(latest.private_data)
                    {
                        if parse_expiry(&latest_data.job_expires_at).unwrap_or(0) - now_ms()
                            > 60_000
                        {
                            data = latest_data;
                        }
                    }
                }
                if parse_expiry(&data.job_expires_at).unwrap_or(0) - now_ms() <= 60_000 {
                    let use_refresh =
                        parse_expiry(&data.job_refresh_expires_at).unwrap_or(0) > now_ms();
                    match job_request(&input.client, data.clone(), use_refresh).await {
                        Ok(fresh) => {
                            data = fresh;
                            if let Ok(pd) = serde_json::to_value(&data) {
                                let _ = input
                                    .state
                                    .apply_patch(
                                        PLUGIN_ID,
                                        RESOURCE_TYPE,
                                        &record.id,
                                        ResourcePatch {
                                            private_data: Some(pd),
                                            state: Some(ResourceState::Ready),
                                        },
                                    )
                                    .await;
                            }
                        }
                        Err(f) => return classify_qoder_failure(f),
                    }
                }
            }

            // Collect per-assistant `reasoning_item` values for replay & remap provider_kind "qoder" -> "openai_chat".
            let mut reasoning_items: Vec<Option<Value>> = Vec::new();
            for msg in &mut input.invocation.request.history {
                match (&msg.role, &mut msg.content) {
                    (
                        _,
                        ProjectedContent::Assistant {
                            text: msg_text,
                            replay_state,
                            calls,
                            ..
                        },
                    ) => {
                        let mut r_item = None;
                        if let Some(r) = replay_state.as_mut() {
                            if r.provider_kind == "qoder" {
                                r_item = r.value.get("reasoning_item").cloned();
                                r.provider_kind = "openai_chat".into();
                            }
                        }
                        let has_rc = replay_state
                            .as_ref()
                            .filter(|r| r.provider_kind == "openai_chat")
                            .and_then(|r| r.value.get("reasoning_content"))
                            .and_then(Value::as_str)
                            .is_some_and(|s| !s.is_empty());
                        if !msg_text.is_empty() || !calls.is_empty() || has_rc {
                            reasoning_items.push(r_item);
                        }
                    }
                    (Role::Assistant, ProjectedContent::Parts(_)) => {
                        reasoning_items.push(None);
                    }
                    _ => {}
                }
            }
            let max_tokens = input.invocation.request.model.max_output_tokens;
            input.invocation.request.model.model_id = input.model.id.clone();
            input.invocation.request.model.latency = ModelLatency::Standard;
            input.invocation.request.model.max_output_tokens = None;

            let captured_item: Arc<Mutex<Option<Value>>> = Arc::new(Mutex::new(None));
            let captured_for_frames = captured_item.clone();
            let hooks = Hooks {
                body: Some(Arc::new(move |body: &mut Value| {
                    let Some(map) = body.as_object_mut() else {
                        return Ok(());
                    };
                    map.remove("prompt_cache_key");
                    map.remove("max_completion_tokens");
                    if let Some(max) = max_tokens {
                        map.insert("max_tokens".into(), json!(max));
                    }
                    if let Some(msgs) = map.get_mut("messages").and_then(Value::as_array_mut) {
                        let mut idx = 0;
                        for m in msgs.iter_mut() {
                            if m.get("role").and_then(Value::as_str) == Some("assistant") {
                                if let Some(Some(item)) = reasoning_items.get(idx) {
                                    if let Some(obj) = m.as_object_mut() {
                                        obj.insert("reasoning_item".into(), item.clone());
                                    }
                                }
                                idx += 1;
                            }
                        }
                    }
                    map.insert(
                        "metadata".into(),
                        json!({
                            "context": {
                                "request_id": uuid::Uuid::new_v4().to_string(),
                                "session_id": uuid::Uuid::new_v4().to_string(),
                                "client_type": "10",
                            },
                            "business": { "product": "app", "type": "app" },
                        }),
                    );
                    Ok(())
                })),
                frames: Some(Arc::new(move |stream: ByteStream| {
                    qoder_frame_normalizer(stream, captured_for_frames.clone())
                })),
            };

            let (tx, mut rx) = tokio::sync::mpsc::channel(64);
            let out = input.output.clone();
            let captured_for_out = captured_item.clone();
            let forward = tokio::spawn(async move {
                let mut replay = serde_json::Map::new();
                let mut done: Option<ModelEvent> = None;
                while let Some(event) = rx.recv().await {
                    match event {
                        ModelEvent::ProviderReplayState(state) => {
                            if let Some(map) = state.value.as_object() {
                                for (k, v) in map {
                                    replay.insert(k.clone(), v.clone());
                                }
                            }
                        }
                        ModelEvent::Done(reason) => {
                            done = Some(ModelEvent::Done(reason));
                        }
                        other => {
                            if out.send(other).await.is_err() {
                                return;
                            }
                        }
                    }
                }
                if let Ok(mut slot) = captured_for_out.lock() {
                    if let Some(item) = slot.take() {
                        replay.insert("reasoning_item".into(), item);
                    }
                }
                if !replay.is_empty() {
                    let _ = out
                        .send(ModelEvent::ProviderReplayState(ProviderReplayState {
                            provider_kind: "qoder".into(),
                            value: Value::Object(replay),
                        }))
                        .await;
                }
                if let Some(done_event) = done {
                    let _ = out.send(done_event).await;
                }
            });

            let result = stream_via_builtin(
                ProviderKind::OpenAiChat,
                CHAT_URL.into(),
                data.job_token.clone(),
                reqwest::header::HeaderMap::new(),
                hooks,
                input.invocation,
                input.client,
                input.recorder,
                input.cancellation,
                &tx,
            )
            .await;
            drop(tx);
            let _ = forward.await;

            match result {
                Ok(()) => ProviderOutcome::Completed { patch: None },
                Err((error, _)) => {
                    if let Some(failure) = HttpFailure::from_provider_error(&error) {
                        return classify_qoder_failure(failure);
                    }
                    ProviderOutcome::RequestError {
                        message: error.to_string(),
                        patch: None,
                    }
                }
            }
        })
    }
}

fn classify_qoder_failure(failure: HttpFailure) -> ProviderOutcome {
    if failure.status == 401 || failure.status == 403 {
        return ProviderOutcome::ResourceError {
            message: failure.message,
            patch: Some(ResourcePatch {
                private_data: None,
                state: Some(ResourceState::invalid("请重新添加 Qoder 账号")),
            }),
        };
    }
    if failure.status == 429 {
        return ProviderOutcome::ResourceError {
            message: failure.message.clone(),
            patch: Some(ResourcePatch {
                private_data: None,
                state: Some(ResourceState::cooling(now_ms() + 60_000, failure.message)),
            }),
        };
    }
    ProviderOutcome::RequestError {
        message: failure.message,
        patch: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_pow_round_trips_small_rsa_keypair() {
        // p = 61, q = 53 => n = 3233 (0x0ca1), e = 17, d = 2753 (0x0ac1)
        let n = 3233u16.to_be_bytes();
        let e = [17u8];
        let d = 2753u16.to_be_bytes();
        let msg = 65u16.to_be_bytes();
        let ct = mod_pow_be(&msg, &e, &n);
        assert_eq!(ct, 2790u16.to_be_bytes());
        let pt = mod_pow_be(&ct, &d, &n);
        assert_eq!(pt, msg);
    }

    #[test]
    fn catalog_headers_encrypts_with_1024_bit_key() {
        let data = AccountData {
            token: "oauth-token-123".into(),
            expires_at: (now_ms() + 3_600_000).to_string(),
            user: QoderUser {
                id: "u1".into(),
                name: "Tester".into(),
                email: "tester@example.com".into(),
            },
            job_token: String::new(),
            job_expires_at: String::new(),
            job_refresh_token: String::new(),
            job_refresh_expires_at: String::new(),
        };
        let headers = catalog_headers(&data).expect("1024-bit RSA catalog_headers must succeed");
        let enc_key = headers
            .get("cosy-key")
            .and_then(|v| v.to_str().ok())
            .expect("cosy-key header");
        let raw = STANDARD.decode(enc_key).expect("base64 cosy-key");
        assert_eq!(raw.len(), 128);
        let auth = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .expect("authorization header");
        assert!(auth.starts_with("Bearer COSY."));
    }
}
