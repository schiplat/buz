//! Encryption at rest for sensitive data (host credentials, Manager Secrets,
//! GitHub tokens, webhook secrets, the SSO client secret, masking trigger
//! inputs).
//!
//! Every stored value is `buzenc:v2:<alg>:<key_id>:…`, sealed by a random
//! **data key** that is itself wrapped by the **master key** from the config
//! file ([`keys`]). Two ciphers are available — AES-256-GCM (default) and
//! SM4-GCM (国密) — and the admin switches between them on the encryption
//! settings page, which re-seals every value under a new key in one
//! transaction ([`crate::services::crypto_migrate`]).
//!
//! Values from before this format are **not loaded**: [`keys::CryptoError::
//! LegacyFormat`] is returned, [`status::scan_unreadable`] counts them, and
//! the one-off migration script under `scripts/legacy/` converts them.
//!
//! Plaintext rows are never accepted by [`KeyRing::open`] — re-save via the
//! UI/API so values are stored as ciphertext.

pub mod aead;
pub mod format;
pub mod keys;
pub mod status;

use std::collections::HashMap;

pub use aead::Algorithm;
pub use keys::{CryptoError, KekSource, KeyRing};
pub use status::CryptoStatus;

// ───────────────────────────── display masking ─────────────────────────────
//
// Not encryption: partial redaction for API display only.

/// Keys whose string values are partially redacted when masking JSON secrets.
const SENSITIVE_JSON_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "access_key",
    "secret_key",
    "credential",
    "credentials",
    "passphrase",
    "private_key",
    "api_key",
];

/// Partial redaction for API display: keep a short head/tail, hide the middle.
///
/// For JSON objects, sensitive keys (`password`, `token`, …) are redacted in
/// place so operators can still see non-sensitive fields (e.g. `provider`,
/// `registry`, `username`).
pub fn mask_for_display(plaintext: &str) -> String {
    let trimmed = plaintext.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    if let Ok(serde_json::Value::Object(mut map)) = serde_json::from_str(trimmed) {
        for (key, value) in map.iter_mut() {
            if is_sensitive_key(key) {
                if let Some(s) = value.as_str() {
                    *value = serde_json::Value::String(mask_string(s));
                } else {
                    *value = serde_json::Value::String("****".into());
                }
            }
        }
        return serde_json::to_string(&serde_json::Value::Object(map))
            .unwrap_or_else(|_| mask_string(trimmed));
    }

    mask_string(trimmed)
}

fn is_sensitive_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    SENSITIVE_JSON_KEYS
        .iter()
        .any(|k| lower == *k || lower.ends_with(&format!("_{k}")) || lower.ends_with(k))
}

/// `ab****yz` style masking for a single string.
pub fn mask_string(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let n = chars.len();
    if n == 0 {
        return String::new();
    }
    if n <= 4 {
        return "****".to_string();
    }
    if n <= 8 {
        let head: String = chars[..1].iter().collect();
        let tail: String = chars[n - 1..].iter().collect();
        return format!("{head}****{tail}");
    }
    let head: String = chars[..2].iter().collect();
    let tail: String = chars[n - 2..].iter().collect();
    format!("{head}****{tail}")
}

/// Parse `trigger_params` JSON object → string map (non-string values ignored).
pub fn trigger_params_to_map(value: &serde_json::Value) -> HashMap<String, String> {
    keys::trigger_params_to_map(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masking_keeps_head_and_tail() {
        assert_eq!(mask_string("ab"), "****");
        assert_eq!(mask_string("abcd"), "****");
        assert_eq!(mask_string("abcde"), "a****e");
        assert_eq!(mask_string("abcdefgh"), "a****h");
        assert_eq!(mask_string("secret-value-1234"), "se****34");
        assert_eq!(
            mask_for_display(r#"{"registry":"r","password":"hunter2!!"}"#),
            r#"{"password":"hu****!!","registry":"r"}"#
        );
        assert_eq!(mask_for_display(""), "");
    }
}
