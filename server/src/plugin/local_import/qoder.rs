//! Reads Qoder Desktop's fixed macOS credential file without modifying its login state.
use crate::{Error, Result};
use aws_lc_rs::{
    cipher::{DecryptionContext, PaddedBlockDecryptingKey, UnboundCipherKey, AES_128},
    iv::FixedLength,
};
use serde_json::{json, Value};
use std::{num::NonZeroU32, path::Path};

#[cfg(target_os = "macos")]
pub(super) async fn read(home: &Path) -> Result<Value> {
    let path = home.join("Library/Application Support/com.qoder.app.stable/auth.v1.dat");
    let encrypted = tokio::fs::read(path).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            Error::Config("未找到 Qoder 桌面版登录信息，请先打开 Qoder 并登录".into())
        } else {
            Error::Io(error)
        }
    })?;
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-w",
                "-s",
                "Qoder App Safe Storage",
                "-a",
                "Qoder App Key",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| Error::Config("读取 Qoder 钥匙串超时，请检查系统授权后重试".into()))??;
    if !output.status.success() {
        return Err(Error::Config(
            "无法读取 Qoder 钥匙串，请允许系统钥匙串访问后重试".into(),
        ));
    }
    let password = output.stdout.strip_suffix(b"\n").unwrap_or(&output.stdout);
    decrypt(&encrypted, password)
}

fn decrypt(encrypted: &[u8], password: &[u8]) -> Result<Value> {
    let invalid = || Error::Config("Qoder 登录信息无法读取，请在 Qoder 中重新登录后重试".into());
    let mut ciphertext = encrypted.strip_prefix(b"v10").ok_or_else(invalid)?.to_vec();
    let mut key = [0_u8; 16];
    ring::pbkdf2::derive(
        ring::pbkdf2::PBKDF2_HMAC_SHA1,
        NonZeroU32::new(1003).unwrap(),
        b"saltysalt",
        password,
        &mut key,
    );
    let cipher = PaddedBlockDecryptingKey::cbc_pkcs7(
        UnboundCipherKey::new(&AES_128, &key).map_err(|_| invalid())?,
    )
    .map_err(|_| invalid())?;
    let plaintext = cipher
        .decrypt(
            &mut ciphertext,
            DecryptionContext::Iv128(FixedLength::from([b' '; 16])),
        )
        .map_err(|_| invalid())?;
    let auth: Value = serde_json::from_slice(plaintext).map_err(|_| invalid())?;
    let context = json!([
        "https://qoder.com",
        "https://openapi.qoder.sh",
        "732aef47-9cf2-46a2-95fe-4cebb5d0d1fa",
        "prod"
    ])
    .to_string();
    if auth["schemaVersion"] != 1 || auth["authenticationContext"] != context {
        return Err(Error::Config(
            "当前仅支持 Qoder 国际版桌面端的正式环境账号".into(),
        ));
    }
    // 不导入桌面 refreshToken；插件仅续期自己的 JobToken，避免轮换桌面凭证。
    Ok(json!({ "token": auth["token"], "expiresAt": auth["expiresAt"], "user": auth["user"] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = "7631304f035d7df125dce82cca3bee0a145c9ac2bf99294917374c6405ec97b0788691ddbde24e6c8965b1eec92226453368fae8b4030f4c31ec4d6e9a4ce08cdc810f4b0540bf16d2a1321dbc3e28fc34089c8a40cbb2937657143dfb49b1d43767522c58080b69ec4d484e05546e9396cdaf0888eb73efdcddb9f8a1c44d71f72ec1065ac417805cf18510579779116b255c636220546eddbebaeb7624a3c7bc192b9a1da18868cee2cf860db3347c7abd9c28c4181d7162c3b4db0ef128fa92723250b8ea2d3f32322104e324cab1a895235323a9be3c9ae7940eeb823306c79441c0555cc38fb1ffd76f44b311375f535762e1841779444967799481164902e46082aa52e4d020c26f1dcaaa50fb56404a156b8e3ca740cbeb53fc70b351347e02a5618358c0290915b2b205d3764536f0d980600a2240564e2af6e1be27b89ca5608836f84affdf6392fed59d657e12e2";

    #[test]
    fn decrypts_qoder_safe_storage_and_excludes_desktop_refresh_token() {
        let auth = decrypt(&hex::decode(FIXTURE).unwrap(), b"fixture-password").unwrap();
        assert_eq!(auth["token"], "fixture-access");
        assert_eq!(auth["user"]["name"], "测试账号");
        assert!(auth.get("refreshToken").is_none());
    }

    #[test]
    fn rejects_wrong_key_and_unknown_storage_version_without_leaking_secrets() {
        for bytes in [hex::decode(FIXTURE).unwrap(), b"v99not-supported".to_vec()] {
            let error = decrypt(&bytes, b"wrong-password").unwrap_err().to_string();
            assert!(error.contains("Qoder 登录信息无法读取"));
            assert!(!error.contains("wrong-password"));
            assert!(!error.contains("fixture-access"));
        }
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    #[ignore = "requires a signed-in Qoder Desktop account and Keychain access"]
    async fn current_mac_qoder_login_is_readable() {
        let auth = read(&dirs::home_dir().unwrap()).await.unwrap();
        assert!(auth["token"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(auth["user"]["id"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(auth.get("refreshToken").is_none());
    }
}
