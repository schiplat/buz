//! Password hashing helpers (Argon2id).

use std::sync::OnceLock;

use argon2::{
    password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};

/// The one password policy, enforced wherever a password is set: first-admin
/// setup, self-service change, and an administrator creating a user or
/// resetting a password.
///
/// Requires: length ≥ 8, and at least one of each: lowercase, uppercase, digit,
/// and a non-alphanumeric symbol; no whitespace. The dashboard mirrors it in
/// `dashboard/src/utils/password.ts` for early feedback — this is the authority.
pub fn validate_password_complexity(password: &str) -> Result<(), String> {
    // Characters, as the message says — `len()` counts bytes, so three
    // multi-byte characters would have passed as "9 characters".
    if password.chars().count() < 8 {
        return Err("password must be at least 8 characters".into());
    }
    let mut has_lower = false;
    let mut has_upper = false;
    let mut has_digit = false;
    let mut has_symbol = false;
    for c in password.chars() {
        if c.is_ascii_lowercase() {
            has_lower = true;
        } else if c.is_ascii_uppercase() {
            has_upper = true;
        } else if c.is_ascii_digit() {
            has_digit = true;
        } else if !c.is_whitespace() {
            has_symbol = true;
        }
    }
    if !(has_lower && has_upper && has_digit && has_symbol) {
        return Err(
            "password must include uppercase, lowercase, a digit, and a symbol (e.g. !@#$%)".into(),
        );
    }
    if password.chars().any(|c| c.is_whitespace()) {
        return Err("password must not contain whitespace".into());
    }
    Ok(())
}

pub fn hash_password(password: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| format!("password hash failed: {e}"))?;
    Ok(hash.to_string())
}

pub fn verify_password(password: &str, password_hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(password_hash) else {
        // Not AES/Secrets crypto — user passwords must be Argon2 PHC strings.
        tracing::error!(
            hash_len = password_hash.len(),
            "password_hash is not a valid Argon2 PHC string"
        );
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// Spend one verification's worth of time when there is no real hash to check:
/// unknown username, an SSO-only account, a closed password gate.
///
/// Without it those refusals return in microseconds while a wrong password
/// against a real account costs an Argon2 round, so response time alone would
/// tell an unauthenticated caller which usernames exist and which accounts
/// sign in through SSO — even though the response body is identical. The
/// outcome is discarded.
pub fn burn_verification(password: &str) {
    static DECOY: OnceLock<String> = OnceLock::new();
    match DECOY.get() {
        Some(decoy) => {
            let _ = verify_password(password, decoy);
        }
        // First use: building the decoy is itself one Argon2 round — the same
        // cost as the verification this call stands in for.
        None => {
            let _ = DECOY.set(hash_password("buz-timing-decoy").unwrap_or_default());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_accepts_a_password_with_every_class() {
        assert!(validate_password_complexity("Str0ng!Passw0rd").is_ok());
        // Exactly eight characters is enough.
        assert!(validate_password_complexity("Ab1!Ab1!").is_ok());
    }

    #[test]
    fn policy_names_the_first_rule_that_fails() {
        let err = |p: &str| validate_password_complexity(p).unwrap_err();
        assert!(err("Sh0rt!").contains("at least 8 characters"));
        for missing_a_class in [
            "alllowercase1!",
            "ALLUPPERCASE1!",
            "NoDigitsHere!!",
            "NoSymbol12345",
        ] {
            assert!(
                err(missing_a_class).contains("uppercase, lowercase, a digit, and a symbol"),
                "{missing_a_class}"
            );
        }
        assert!(err("Has Space1!x").contains("whitespace"));
    }

    #[test]
    fn length_counts_characters_not_bytes() {
        // Six characters, twelve bytes: must not pass as "at least 8".
        let six_chars_twelve_bytes = "Aa1啊啊啊";
        assert_eq!(six_chars_twelve_bytes.chars().count(), 6);
        assert!(six_chars_twelve_bytes.len() >= 8);
        assert!(validate_password_complexity(six_chars_twelve_bytes)
            .unwrap_err()
            .contains("at least 8 characters"));
        // The same shape with enough characters is fine (non-ASCII counts as a symbol).
        assert!(validate_password_complexity("Aa1啊啊啊啊啊").is_ok());
    }

    #[test]
    fn hash_round_trips_and_a_wrong_password_fails() {
        let hash = hash_password("Str0ng!Passw0rd").unwrap();
        assert!(verify_password("Str0ng!Passw0rd", &hash));
        assert!(!verify_password("Str0ng!Passw0rd2", &hash));
        assert!(
            !verify_password("anything", ""),
            "the empty placeholder never verifies"
        );
    }

    #[test]
    fn burn_verification_is_repeatable() {
        // First call builds the decoy, later ones verify against it; neither
        // may panic or depend on the supplied password.
        burn_verification("whatever");
        burn_verification("");
        burn_verification("Str0ng!Passw0rd");
    }
}
