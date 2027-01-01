//! The one at-rest ciphertext format.
//!
//! ```text
//! buzenc:v2:<alg>:<key_id>:<base64(nonce ‖ ciphertext ‖ tag)>
//! ```
//!
//! Every encrypted column, the masked trigger-parameter values inside
//! `jobs.trigger_params`, and the wrapped data keys all carry the full
//! header, so the reader always knows which algorithm and which key opened a
//! value before touching it. There is no implicit format: a value without
//! the `buzenc:v2:` prefix is pre-envelope data from an older build and is
//! **not loaded** (see `crypto::keys` for what happens to it).

use base64::Engine;
use serde::{Deserialize, Serialize};

use super::aead::{Algorithm, NONCE_LEN, TAG_LEN};
use super::CryptoError;

/// Prefix of every at-rest ciphertext.
pub const PREFIX: &str = "buzenc:v2:";
/// Longest key id accepted in a header.
pub const KEY_ID_MAX_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CipherText {
    pub algorithm: Algorithm,
    pub key_id: String,
    pub nonce: [u8; NONCE_LEN],
    /// `ciphertext ‖ tag`
    pub body: Vec<u8>,
}

fn engine() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// Render the stored form of a sealed value.
pub fn render(algorithm: Algorithm, key_id: &str, nonce: &[u8; NONCE_LEN], body: &[u8]) -> String {
    let mut combined = Vec::with_capacity(NONCE_LEN + body.len());
    combined.extend_from_slice(nonce);
    combined.extend_from_slice(body);
    format!(
        "{PREFIX}{}:{}:{}",
        algorithm.id(),
        key_id,
        engine().encode(&combined)
    )
}

/// Whether a stored value carries the current-format prefix. This is the
/// cheap test the startup scan and the migration engine select on.
pub fn is_v2(stored: &str) -> bool {
    stored.starts_with(PREFIX)
}

/// Parse a stored value into its header and body. Anything without the
/// prefix is [`CryptoError::LegacyFormat`]; a malformed v2 value is
/// [`CryptoError::Malformed`]. Neither is ever passed downstream.
pub fn parse(stored: &str) -> Result<CipherText, CryptoError> {
    let rest = stored
        .strip_prefix(PREFIX)
        .ok_or(CryptoError::LegacyFormat)?;
    let (algorithm_id, rest) = rest.split_once(':').ok_or(CryptoError::LegacyFormat)?;
    let (key_id, payload) = rest.split_once(':').ok_or(CryptoError::LegacyFormat)?;
    let algorithm = Algorithm::parse(algorithm_id)
        .ok_or_else(|| CryptoError::UnknownAlgorithm(algorithm_id.to_string()))?;
    if !valid_key_id(key_id) {
        return Err(CryptoError::Malformed("bad key id".into()));
    }
    let combined = engine()
        .decode(payload)
        .map_err(|e| CryptoError::Malformed(format!("payload is not base64: {e}")))?;
    if combined.len() < NONCE_LEN + TAG_LEN {
        return Err(CryptoError::Malformed(format!(
            "payload shorter than nonce + tag ({} bytes)",
            combined.len()
        )));
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&combined[..NONCE_LEN]);
    Ok(CipherText {
        algorithm,
        key_id: key_id.to_string(),
        nonce,
        body: combined[NONCE_LEN..].to_vec(),
    })
}

/// Key ids are generated as `dk_<16 hex>`; the accepted charset is a little
/// wider so ids stay readable in logs and headers.
pub fn valid_key_id(key_id: &str) -> bool {
    !key_id.is_empty()
        && key_id.len() <= KEY_ID_MAX_LEN
        && key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// A fresh key id: `dk_` plus 8 random bytes in hex.
pub fn generate_key_id() -> String {
    let mut bytes = [0u8; 8];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut bytes);
    format!("dk_{}", hex::encode(bytes))
}

/// A fresh GCM nonce.
pub fn generate_nonce() -> [u8; NONCE_LEN] {
    let mut nonce = [0u8; NONCE_LEN];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    nonce
}

/// What the encryption settings page and the status endpoint report about one
/// data key.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KeyInfo {
    pub id: String,
    /// As stored — reported verbatim even if an unknown value ever appears.
    pub algorithm: String,
    pub status: String,
    pub created_at: String,
    #[serde(default)]
    pub retired_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_parse_roundtrip() {
        let nonce = [7u8; NONCE_LEN];
        let body = vec![9u8; NONCE_LEN + 5];
        let rendered = render(Algorithm::Sm4Gcm, "dk_0123456789abcdef", &nonce, &body);
        let mut expect_payload = nonce.to_vec();
        expect_payload.extend_from_slice(&body);
        assert_eq!(
            rendered,
            format!(
                "buzenc:v2:sm4-gcm:dk_0123456789abcdef:{}",
                engine().encode(expect_payload)
            )
        );
        let parsed = parse(&rendered).unwrap();
        assert_eq!(parsed.algorithm, Algorithm::Sm4Gcm);
        assert_eq!(parsed.key_id, "dk_0123456789abcdef");
        assert_eq!(parsed.nonce, nonce);
        assert_eq!(parsed.body, body);
        assert!(is_v2(&rendered));
    }

    #[test]
    fn pre_envelope_values_are_legacy_not_parsed() {
        // The pre-envelope forms: a raw base64 blob, and the trigger-param
        // prefix an older build used.
        for legacy in [
            "",
            "AAAABBBBCCCC",
            "buzenc:v1:AAAABBBBCCCC",
            "buzenc:v1:",
            "buzenc:",
            "plaintext",
        ] {
            assert_eq!(
                parse(legacy).unwrap_err(),
                CryptoError::LegacyFormat,
                "{legacy:?}"
            );
            assert!(!is_v2(legacy));
        }
    }

    #[test]
    fn malformed_v2_is_rejected() {
        assert!(matches!(
            parse("buzenc:v2:aes-256-gcm:dk_1:*not base64*"),
            Err(CryptoError::Malformed(_))
        ));
        assert!(matches!(
            parse("buzenc:v2:aes-256-gcm:dk_1:AAAA"),
            Err(CryptoError::Malformed(_))
        ));
        assert!(matches!(
            parse("buzenc:v2:aes-256-gcm:bad id:AAAABBBBCCCCDDDDEEEEFFFF"),
            Err(CryptoError::Malformed(_))
        ));
        assert_eq!(
            parse("buzenc:v2:des:dk_1:AAAABBBBCCCCDDDDEEEEFFFF").unwrap_err(),
            CryptoError::UnknownAlgorithm("des".into())
        );
        assert_eq!(
            parse("buzenc:v2:aes-256-gcm").unwrap_err(),
            CryptoError::LegacyFormat
        );
    }

    #[test]
    fn generated_ids_are_valid_and_unique() {
        let a = generate_key_id();
        let b = generate_key_id();
        assert!(valid_key_id(&a) && valid_key_id(&b));
        assert_ne!(a, b);
        assert!(a.starts_with("dk_") && a.len() == 19);
        assert_ne!(generate_nonce(), [0u8; NONCE_LEN]);
    }
}
