//! The two at-rest ciphers behind the key ring.
//!
//! `aes-256-gcm` is the default and comes from the `aes-gcm` crate.
//! `sm4-gcm` — the SM4 block cipher (GB/T 32907) in GCM mode, the 国密
//! option — has no maintained AEAD crate, so it is composed here exactly as
//! SP 800-38D defines it (and as `aes-gcm` implements it for AES): a 32-bit
//! big-endian CTR keystream over the plaintext, plus a GHASH tag over the
//! ciphertext and its length, masked by the encryption of J0. The
//! composition is pinned by cross-implementation vectors generated with
//! OpenSSL and by the GB/T 32907 / GB/T 32905 block and hash vectors (see
//! the tests).
//!
//! Every derivation in a key path uses the algorithm's own hash — SHA-256
//! for AES, SM3 for SM4 — so an SM4 deployment never routes key material
//! through a non-national algorithm.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes256Gcm;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sm3::Digest;
use sm4::cipher::{Array, Block, BlockCipherEncrypt};

use super::CryptoError;

/// GCM nonce length for both algorithms.
pub const NONCE_LEN: usize = 12;
/// GCM tag length for both algorithms.
pub const TAG_LEN: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Algorithm {
    /// `aes-256-gcm` — spelled out because the derive would say `aes256-gcm`.
    #[serde(rename = "aes-256-gcm")]
    Aes256Gcm,
    #[serde(rename = "sm4-gcm")]
    Sm4Gcm,
}

impl Algorithm {
    pub const ALL: [Algorithm; 2] = [Algorithm::Aes256Gcm, Algorithm::Sm4Gcm];
    /// What a fresh Manager generates: the national cipher is an explicit
    /// choice made on the encryption settings page.
    pub const DEFAULT: Algorithm = Algorithm::Aes256Gcm;

    /// Stable identifier as it appears in the ciphertext header.
    pub fn id(self) -> &'static str {
        match self {
            Self::Aes256Gcm => "aes-256-gcm",
            Self::Sm4Gcm => "sm4-gcm",
        }
    }

    pub fn parse(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|algorithm| algorithm.id() == id)
    }

    pub fn key_len(self) -> usize {
        match self {
            Self::Aes256Gcm => 32,
            Self::Sm4Gcm => 16,
        }
    }

    /// 国密: SM4 with an SM3 key path.
    pub fn is_national(self) -> bool {
        self == Self::Sm4Gcm
    }

    /// HMAC over the algorithm's own hash, keyed by `secret`, over `info`.
    /// The KEK and the key-id derivation both go through here. Public
    /// because the one-off migration script mirrors it
    /// (`scripts/legacy/migrate-crypto-v2.py::kek`); the fixture test pins
    /// both to the same bytes.
    pub fn kdf(self, secret: &[u8], info: &[u8]) -> [u8; 32] {
        match self {
            Self::Aes256Gcm => hmac_sha256(secret, info),
            Self::Sm4Gcm => hmac_sm3(secret, info),
        }
    }

    /// A fresh random data key of this algorithm's length.
    pub fn generate_key(self) -> Vec<u8> {
        let mut key = vec![0u8; self.key_len()];
        rand::rngs::OsRng.fill_bytes(&mut key);
        key
    }

    /// Encrypt `plaintext`, returning `ciphertext ‖ tag`.
    pub fn seal(
        self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        plaintext: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        self.check_key_len(key)?;
        Ok(match self {
            Self::Aes256Gcm => {
                let cipher = Aes256Gcm::new_from_slice(key)
                    .map_err(|e| CryptoError::internal(format!("AES-256-GCM init: {e}")))?;
                cipher
                    .encrypt(
                        aes_gcm::Nonce::from_slice(nonce),
                        Payload {
                            msg: plaintext,
                            aad: &[],
                        },
                    )
                    .map_err(|e| CryptoError::internal(format!("AES-256-GCM encrypt: {e}")))?
            }
            Self::Sm4Gcm => {
                sm4_gcm::seal(key.try_into().expect("length checked"), nonce, plaintext)
            }
        })
    }

    /// Decrypt `ciphertext ‖ tag`; a tag mismatch is [`CryptoError::AuthFailed`].
    pub fn open(
        self,
        key: &[u8],
        nonce: &[u8; NONCE_LEN],
        ciphertext_tag: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        self.check_key_len(key)?;
        if ciphertext_tag.len() < TAG_LEN {
            return Err(CryptoError::AuthFailed);
        }
        match self {
            Self::Aes256Gcm => {
                let cipher = Aes256Gcm::new_from_slice(key)
                    .map_err(|e| CryptoError::internal(format!("AES-256-GCM init: {e}")))?;
                cipher
                    .decrypt(aes_gcm::Nonce::from_slice(nonce), ciphertext_tag)
                    .map_err(|_| CryptoError::AuthFailed)
            }
            Self::Sm4Gcm => sm4_gcm::open(
                key.try_into().expect("length checked"),
                nonce,
                ciphertext_tag,
            ),
        }
    }

    fn check_key_len(self, key: &[u8]) -> Result<(), CryptoError> {
        if key.len() == self.key_len() {
            Ok(())
        } else {
            Err(CryptoError::internal(format!(
                "{} needs a {}-byte key, got {}",
                self.id(),
                self.key_len(),
                key.len()
            )))
        }
    }
}

/// Both SHA-256 and SM3 hash in 64-byte blocks, so one HMAC shape serves both.
const HASH_BLOCK: usize = 64;

fn hmac_sha256(secret: &[u8], info: &[u8]) -> [u8; 32] {
    use hmac::{Hmac, Mac};
    let mut mac =
        <Hmac<sha2::Sha256> as Mac>::new_from_slice(secret).expect("HMAC accepts any key length");
    mac.update(info);
    mac.finalize().into_bytes().into()
}

/// HMAC over SM3, spelled out: the `hmac` crate targets the previous digest
/// generation, which `sm3` does not implement. RFC 2104 with a 64-byte block.
fn hmac_sm3(secret: &[u8], info: &[u8]) -> [u8; 32] {
    let mut key = [0u8; HASH_BLOCK];
    if secret.len() > HASH_BLOCK {
        key[..32].copy_from_slice(&sm3(secret));
    } else {
        key[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; HASH_BLOCK];
    let mut opad = [0x5cu8; HASH_BLOCK];
    for i in 0..HASH_BLOCK {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = sm3::Sm3::new();
    inner.update(ipad);
    inner.update(info);
    let inner_digest: [u8; 32] = inner.finalize().into();
    let mut outer = sm3::Sm3::new();
    outer.update(opad);
    outer.update(inner_digest);
    outer.finalize().into()
}

fn sm3(data: &[u8]) -> [u8; 32] {
    let mut hasher = sm3::Sm3::new();
    hasher.update(data);
    hasher.finalize().into()
}

/// SM4-GCM: the SP 800-38D composition over the SM4 block cipher.
mod sm4_gcm {
    use ctr::cipher::{KeyIvInit, StreamCipher};
    use ghash::universal_hash::UniversalHash;
    use ghash::GHash;
    use sm4::cipher::KeyInit;
    use sm4::Sm4;

    use super::{Array, Block, BlockCipherEncrypt, CryptoError, NONCE_LEN, TAG_LEN};

    /// CTR with a 32-bit big-endian counter in the last word — GCM's `inc32`.
    type Ctr32Be = ctr::Ctr32BE<Sm4>;

    pub fn seal(key: &[u8; 16], nonce: &[u8; NONCE_LEN], plaintext: &[u8]) -> Vec<u8> {
        let cipher = Sm4::new(&Array::from(*key));
        let mut out = plaintext.to_vec();
        keystream(key, nonce).apply_keystream(&mut out);
        let tag = ghash_tag(&cipher, nonce, &out);
        out.extend_from_slice(&tag);
        out
    }

    pub fn open(
        key: &[u8; 16],
        nonce: &[u8; NONCE_LEN],
        ciphertext_tag: &[u8],
    ) -> Result<Vec<u8>, CryptoError> {
        let cipher = Sm4::new(&Array::from(*key));
        let (ciphertext, tag) = ciphertext_tag.split_at(ciphertext_tag.len() - TAG_LEN);
        if !constant_time_eq(&ghash_tag(&cipher, nonce, ciphertext), tag) {
            return Err(CryptoError::AuthFailed);
        }
        let mut plaintext = ciphertext.to_vec();
        keystream(key, nonce).apply_keystream(&mut plaintext);
        Ok(plaintext)
    }

    /// The keystream starts at inc32(J0): J0 = nonce ‖ 0x00000001, so the
    /// first counter block is nonce ‖ 0x00000002.
    fn keystream(key: &[u8; 16], nonce: &[u8; NONCE_LEN]) -> Ctr32Be {
        let mut counter = [0u8; 16];
        counter[..NONCE_LEN].copy_from_slice(nonce);
        counter[15] = 2;
        Ctr32Be::new(&Array::from(*key), &counter.into())
    }

    /// GHASH over (no AAD, ciphertext, lengths) masked by E_K(J0).
    fn ghash_tag(cipher: &Sm4, nonce: &[u8; NONCE_LEN], ciphertext: &[u8]) -> [u8; 16] {
        let mut h = Block::<Sm4>::default();
        cipher.encrypt_block(&mut h);
        let mut ghash = GHash::new(&h);
        ghash.update_padded(ciphertext);
        let mut lengths = [0u8; 16];
        lengths[8..].copy_from_slice(&((ciphertext.len() as u64).wrapping_mul(8)).to_be_bytes());
        ghash.update(&[lengths.into()]);
        let s = ghash.finalize();

        let mut j0 = [0u8; 16];
        j0[..NONCE_LEN].copy_from_slice(nonce);
        j0[15] = 1;
        let mut masked: Block<Sm4> = j0.into();
        cipher.encrypt_block(&mut masked);
        let mut tag = [0u8; 16];
        for (t, (m, g)) in tag
            .iter_mut()
            .zip(masked.as_slice().iter().zip(s.as_slice().iter()))
        {
            *t = m ^ g;
        }
        tag
    }

    fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
        let mut diff = 0u8;
        for (x, y) in a.iter().zip(b) {
            diff |= x ^ y;
        }
        diff == 0 && a.len() == b.len()
    }
}

#[cfg(test)]
mod tests {
    use sm4::cipher::KeyInit;

    use super::*;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    const SM4_KEY: [u8; 16] = [
        0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32,
        0x10,
    ];
    const NONCE: [u8; 12] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
    ];

    /// GB/T 32907-2016 §5.4 example: one block under the example key.
    #[test]
    fn sm4_block_matches_the_national_standard_vector() {
        let cipher = sm4::Sm4::new(&Array::from(SM4_KEY));
        let mut block: Block<sm4::Sm4> = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10,
        ]
        .into();
        cipher.encrypt_block(&mut block);
        assert_eq!(hex(block.as_slice()), "681edf34d206965e86b3e94f536e4246");
    }

    /// GB/T 32905-2016: SM3("abc").
    #[test]
    fn sm3_matches_the_national_standard_vector() {
        assert_eq!(
            hex(&sm3(b"abc")),
            "66c7f0f462eeedd9d1f2d46bdc10e4e24167c4875cf2f7a2297da02b8f4ba8e0"
        );
    }

    /// RFC 4231 test case 2 pins the HMAC shape the KDF relies on.
    #[test]
    fn hmac_shape_matches_rfc4231() {
        let key = b"Jefe";
        let data = b"what do ya want for nothing?";
        assert_eq!(
            hex(&hmac_sha256(key, data)),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    /// Vectors generated with OpenSSL's `SM4-GCM` (via Python `cryptography`),
    /// covering empty, partial-block, one-block and multi-block plaintext.
    #[test]
    fn sm4_gcm_matches_openssl() {
        let cases: [(&str, &str); 4] = [
            ("", "a1af29f378b4e8f05c2ae596b99753f6"),
            (
                "68656c6c6f2062757a",
                "3d4474fdde91cb6a1e600e048399fb261912d94c2516de53a8",
            ),
            (
                "000102030405060708090a0b0c0d0e0f",
                "55201a92b5b4af186c8989a0d751685a9433c363fefcbbbb58f00651f30ca58d",
            ),
            (
                "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f202122232425262728292a2b2c2d2e2f303132333435363738393a3b3c3d3e3f404142434445464748494a4b4c4d4e4f505152535455565758595a5b5c5d5e5f60616263",
                "55201a92b5b4af186c8989a0d751685a98e83bbe5444a8a85eadb3348cf00d646924ef79002c1b322f98751b38bca5bf2abe16900f4a3a4cfc73afb42f46c192e56231463539d9711eecfa8552fc201d29cbdd982e77f515d85e31721ead0a81885d7154743247a4a14343617388bc4693127bf4",
            ),
        ];
        for (plaintext, expected) in cases {
            let sealed = Algorithm::Sm4Gcm
                .seal(&SM4_KEY, &NONCE, &unhex(plaintext))
                .unwrap();
            assert_eq!(hex(&sealed), expected, "seal mismatch for {plaintext}");
            let opened = Algorithm::Sm4Gcm
                .open(&SM4_KEY, &NONCE, &unhex(expected))
                .unwrap();
            assert_eq!(hex(&opened), plaintext, "open mismatch");
        }
    }

    /// A second key and nonce, 59 bytes, so the composition is not pinned to
    /// one counter path.
    #[test]
    fn sm4_gcm_second_vector() {
        let key: [u8; 16] = [
            0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54, 0x32, 0x10, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef,
        ];
        let nonce: [u8; 12] = [
            0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe, 0x01, 0x23, 0x45, 0x67,
        ];
        let plaintext = b"Buz SM4-GCM cross-check vector, 61 bytes..................x";
        assert_eq!(plaintext.len(), 59);
        let sealed = Algorithm::Sm4Gcm.seal(&key, &nonce, plaintext).unwrap();
        assert_eq!(
            hex(&sealed),
            "6c2066c559f5f542682366cbc8fde9ba03491969c69b90c4be6fdc0c85cb68499870dbeece993b4bf0b7836b754943abadbc3ff5b08932b2f084c616a90ab80418a452bf422ed9b9ba3a3f"
        );
        let opened = Algorithm::Sm4Gcm.open(&key, &nonce, &sealed).unwrap();
        assert_eq!(opened, plaintext);
    }

    /// The same plaintext under AES-256-GCM (OpenSSL reference), so the two
    /// algorithms are exercised by one harness.
    #[test]
    fn aes256_gcm_matches_openssl() {
        let key: [u8; 32] = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98, 0x76, 0x54,
            0x32, 0x10, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0xfe, 0xdc, 0xba, 0x98,
            0x76, 0x54, 0x32, 0x10,
        ];
        let sealed = Algorithm::Aes256Gcm
            .seal(&key, &NONCE, b"hello buz")
            .unwrap();
        assert_eq!(
            hex(&sealed),
            "2126b4f0a3bde747029e11eebf999c6d332b2a3f83d7ffeff4"
        );
        assert_eq!(
            Algorithm::Aes256Gcm.open(&key, &NONCE, &sealed).unwrap(),
            b"hello buz"
        );
    }

    #[test]
    fn tampered_ciphertext_fails_closed_for_both_algorithms() {
        for algorithm in Algorithm::ALL {
            let key = algorithm.generate_key();
            let mut sealed = algorithm.seal(&key, &NONCE, b"attack at dawn").unwrap();
            let last = sealed.len() - 1;
            sealed[last] ^= 0x01;
            assert_eq!(
                algorithm.open(&key, &NONCE, &sealed),
                Err(CryptoError::AuthFailed),
                "{}",
                algorithm.id()
            );
            let wrong_key = algorithm.generate_key();
            assert_eq!(
                algorithm.open(&wrong_key, &NONCE, &sealed),
                Err(CryptoError::AuthFailed)
            );
        }
    }

    #[test]
    fn key_length_is_enforced() {
        assert!(Algorithm::Aes256Gcm.seal(&[0u8; 16], &NONCE, b"x").is_err());
        assert!(Algorithm::Sm4Gcm.seal(&[0u8; 32], &NONCE, b"x").is_err());
        assert_eq!(Algorithm::parse("sm4-gcm"), Some(Algorithm::Sm4Gcm));
        assert_eq!(Algorithm::parse("aes-256-gcm"), Some(Algorithm::Aes256Gcm));
        assert_eq!(Algorithm::parse("AES-256-GCM"), None);
        assert!(Algorithm::Sm4Gcm.is_national());
        assert!(!Algorithm::Aes256Gcm.is_national());
    }

    /// SM4's key path never touches SHA-256: the same secret derives
    /// different KEKs per algorithm, and both are stable.
    #[test]
    fn kdf_is_algorithm_specific_and_stable() {
        let secret = b"a-master-secret-of-any-length";
        let a = Algorithm::Aes256Gcm.kdf(secret, b"buz-kek-v1");
        let b = Algorithm::Sm4Gcm.kdf(secret, b"buz-kek-v1");
        assert_ne!(a, b);
        assert_eq!(a, Algorithm::Aes256Gcm.kdf(secret, b"buz-kek-v1"));
        assert_eq!(b, Algorithm::Sm4Gcm.kdf(secret, b"buz-kek-v1"));
        // Keys longer than one hash block take the hashed-key HMAC path.
        let long = vec![b'k'; 200];
        assert_eq!(Algorithm::Sm4Gcm.kdf(&long, b"i"), hmac_sm3(&long, b"i"));
    }
}
