//! Encryption at rest — the key ring, the re-seal engine and the admin API,
//! end to end on a migrated SQLite database.
//!
//! What is pinned here:
//! - every stored value is `buzenc:v2:<alg>:<key_id>:…` and opens under the
//!   key its header names, across AES-256-GCM ⇄ SM4-GCM switches;
//! - pre-envelope values are **not loaded** — counted, reported, never
//!   rewritten by the engine;
//! - the master-key self-heal and the hard stop on an unreadable active key;
//! - the admin API surface (status / migrate / rotate), RBAC and audit.

mod common;

use common::{data, TestApp};
use manager::config::{Config, CryptoConfig};
use manager::crypto::aead::Algorithm;
use manager::crypto::format::{self, is_v2};
use manager::crypto::keys::{CryptoError, KekSource, KeyRing};
use manager::crypto::status::{self, ENCRYPTED_COLUMNS, TRIGGER_PARAMS};
use manager::services::crypto_migrate;
use manager::store::exec::{self, DbPool};
use serde_json::json;

fn ring(pool: &DbPool, config: &Config) -> KeyRing {
    KeyRing::new(pool.clone(), config).expect("key ring")
}

fn config_with_master(master_key: &str) -> Config {
    let mut config = common::test_config();
    config.crypto = CryptoConfig {
        master_key: master_key.to_string(),
        master_key_file: None,
    };
    config
}

/// A pre-envelope blob exactly as an older build stored it: raw base64 of
/// `nonce ‖ ct ‖ tag` under AES-256-GCM with key = SHA-256(jwt_secret).
pub fn legacy_blob(jwt_secret: &str, plaintext: &str) -> String {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use base64::Engine;
    use sha2::Digest;
    let key = sha2::Sha256::digest(jwt_secret.as_bytes());
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).unwrap();
    let mut nonce = [0u8; 12];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut nonce);
    let body = cipher
        .encrypt(
            aes_gcm::Nonce::from_slice(&nonce),
            Payload {
                msg: plaintext.as_bytes(),
                aad: &[],
            },
        )
        .unwrap();
    let mut combined = nonce.to_vec();
    combined.extend_from_slice(&body);
    base64::engine::general_purpose::STANDARD.encode(combined)
}

/// One v2 row and one legacy row on most surfaces, plus a job whose trigger
/// params mix v2, legacy and plaintext strings.
async fn seed_surfaces(pool: &DbPool, keys: &KeyRing) {
    let seal = |text: &'static str| async move { keys.seal(text).await.unwrap() };
    exec::execute(
        pool,
        "INSERT INTO pipelines (id, name, trigger_type, runner_labels, input_defs, is_active, team_id)
         VALUES ('p1', 'crypto', 'manual', '[\"linux-x64\"]', '[]', 1, 'team-1')",
        &[],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO environments (id, name, slug) VALUES ('env-1', 'prod', 'prod')",
        &[],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO github_connections (id, name, token_ciphertext) VALUES ('gc-1', 'gh', ?)",
        &[seal("ghp_token").await.into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO github_connections (id, name, token_ciphertext) VALUES ('gc-legacy', 'gh-old', ?)",
        &[legacy_blob(common::JWT_SECRET, "ghp_legacy").into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO github_repos (id, connection_id, owner, repo) VALUES ('repo-1', 'gc-1', 'acme', 'app')",
        &[],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO secrets (id, name, value, team_id, kind) VALUES ('s-v2', 'S_V2', ?, 'team-1', 'generic')",
        &[seal("secret-v2").await.into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO secrets (id, name, value, team_id, kind) VALUES ('s-legacy', 'S_OLD', ?, 'team-1', 'generic')",
        &[legacy_blob(common::JWT_SECRET, "secret-legacy").into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO hosts (id, name, host, username, credential_data, credential_passphrase)
         VALUES ('h-v2', 'h-v2', '10.0.0.1', 'deploy', ?, ?)",
        &[
            seal("-----BEGIN KEY-----").await.into(),
            seal("pp").await.into(),
        ],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO hosts (id, name, host, username, credential_data)
         VALUES ('h-legacy', 'h-legacy', '10.0.0.2', 'deploy', ?)",
        &[legacy_blob(common::JWT_SECRET, "key-legacy").into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO environment_secret_overrides (environment_id, secret_id, value) VALUES ('env-1', 's-v2', ?)",
        &[seal("override").await.into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO oidc_settings (id, enabled, issuer, client_id, client_secret_ciphertext)
         VALUES (1, 1, 'https://idp.example.com', 'cid', ?)",
        &[seal("oidc-secret").await.into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO secret_github_binds (id, secret_id, repo_id, override_value) VALUES ('bind-1', 's-v2', 'repo-1', ?)",
        &[seal("bind-override").await.into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO pipeline_git_hooks (id, pipeline_id, provider, hook_key, secret_ciphertext)
         VALUES ('hook-1', 'p1', 'github', 'hook-key-1', ?)",
        &[seal("hook-secret").await.into()],
    )
    .await
    .unwrap();
    let params = json!({
        "PLAIN": "visible",
        "MASKED_V2": seal("masked-v2").await,
        "MASKED_LEGACY": format!("buzenc:v1:{}", legacy_blob(common::JWT_SECRET, "masked-legacy")),
        "nested": { "inner": seal("inner-v2").await }
    });
    exec::execute(
        pool,
        "INSERT INTO jobs (id, pipeline_id, status, trigger_params) VALUES ('job-1', 'p1', 'success', ?)",
        &[params.to_string().into()],
    )
    .await
    .unwrap();
}

async fn column_values(pool: &DbPool, table: &str, column: &str) -> Vec<String> {
    exec::fetch_all(
        pool,
        &format!("SELECT {column} FROM {table} WHERE {column} IS NOT NULL AND {column} != ''"),
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.text(0))
    .collect()
}

#[tokio::test]
async fn fresh_install_bootstraps_one_aes_key_under_the_jwt_fallback() {
    let pool = common::test_db(2).await;
    let keys = ring(&pool, &common::test_config());
    let status = status::status(&pool, &keys).await.unwrap();
    assert_eq!(status.algorithm, Algorithm::Aes256Gcm);
    assert_eq!(status.kek_source, KekSource::JwtSecretFallback);
    assert_eq!(status.keys.len(), 1);
    assert_eq!(status.keys[0].id, status.active_key_id);
    assert_eq!(status.keys[0].status, "active");
    assert_eq!(status.unreadable.total, 0);
    assert_eq!(
        manager::store::crypto_keys::list(&pool)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn seal_open_round_trip_and_legacy_is_not_loaded() {
    let pool = common::test_db(2).await;
    let keys = ring(&pool, &common::test_config());
    assert_eq!(keys.seal("").await.unwrap(), "");
    assert_eq!(keys.open("").await.unwrap(), "");
    let sealed = keys.seal("hunter2").await.unwrap();
    assert!(sealed.starts_with("buzenc:v2:aes-256-gcm:dk_"));
    assert_eq!(keys.open(&sealed).await.unwrap(), "hunter2");

    for legacy in [
        legacy_blob(common::JWT_SECRET, "old"),
        format!("buzenc:v1:{}", legacy_blob(common::JWT_SECRET, "old")),
        "plaintext".to_string(),
    ] {
        assert_eq!(
            keys.open(&legacy).await.unwrap_err(),
            CryptoError::LegacyFormat
        );
        assert_eq!(keys.open_opt(&legacy).await, None);
    }
    // Tampered v2 fails authentication, never passes as something else.
    let mut tampered = sealed.clone();
    let last = tampered.pop().unwrap();
    tampered.push(if last == 'A' { 'B' } else { 'A' });
    assert_eq!(
        keys.open(&tampered).await.unwrap_err(),
        CryptoError::AuthFailed
    );
    // A header naming a key the ring does not hold.
    let key_id = format::parse(&sealed).unwrap().key_id;
    let unknown = sealed.replace(&key_id, "dk_0000000000000000");
    assert_eq!(
        keys.open(&unknown).await.unwrap_err(),
        CryptoError::UnknownKey("dk_0000000000000000".into())
    );
}

#[tokio::test]
async fn migrate_to_sm4_reseals_every_surface_and_leaves_legacy_alone() {
    let pool = common::test_db(2).await;
    let keys = ring(&pool, &common::test_config());
    seed_surfaces(&pool, &keys).await;

    let before = status::scan_unreadable(&pool).await.unwrap();
    // secrets.value, hosts.credential_data, github_connections.token_ciphertext + 1 job
    assert_eq!(before.total, 4, "{before:?}");
    let surfaces: Vec<&str> = before.surfaces.iter().map(|s| s.surface.as_str()).collect();
    assert_eq!(
        surfaces,
        vec![
            "secrets.value",
            "github_connections.token_ciphertext",
            "hosts.credential_data"
        ]
    );
    assert_eq!(before.trigger_param_jobs, 1);

    let report = crypto_migrate::migrate(&pool, &keys, Algorithm::Sm4Gcm, "admin-1")
        .await
        .unwrap();
    assert_eq!(report.from_algorithm, Algorithm::Aes256Gcm);
    assert_eq!(report.to_algorithm, Algorithm::Sm4Gcm);
    assert_ne!(report.from_key_id, report.to_key_id);
    // 8 column values + 1 job
    assert_eq!(report.resealed, 9, "{report:?}");
    assert_eq!(report.skipped_legacy, 3, "{report:?}");
    // The `VACUUM INTO` snapshot is SQLite-only by design (Postgres commits
    // the single transaction and relies on the operator's pg_dump).
    if pool.as_sqlite().is_some() {
        assert!(report
            .snapshot
            .as_deref()
            .is_some_and(|p| p.contains(".pre-crypto-migrate-")));
    } else {
        assert!(report.snapshot.is_none(), "{report:?}");
    }

    let status = status::status(&pool, &keys).await.unwrap();
    assert_eq!(status.algorithm, Algorithm::Sm4Gcm);
    assert_eq!(status.active_key_id, report.to_key_id);
    assert_eq!(
        status.keys.len(),
        2,
        "the old key stays on record as retired"
    );
    assert_eq!(
        status.keys.iter().filter(|k| k.status == "active").count(),
        1
    );
    // Legacy rows are untouched and still counted.
    assert_eq!(status.unreadable, before);

    // Every v2 value now names the new key and opens under the SM4 ring.
    for (table, column, _) in ENCRYPTED_COLUMNS {
        for value in column_values(&pool, table, column).await {
            if !is_v2(&value) {
                continue;
            }
            let parsed = format::parse(&value).unwrap();
            assert_eq!(parsed.algorithm, Algorithm::Sm4Gcm, "{table}.{column}");
            assert_eq!(parsed.key_id, report.to_key_id);
            keys.open(&value)
                .await
                .unwrap_or_else(|e| panic!("{table}.{column}: {e}"));
        }
    }
    let secrets = column_values(&pool, "secrets", "value").await;
    let v2_secret = secrets.iter().find(|v| is_v2(v)).unwrap();
    assert_eq!(keys.open(v2_secret).await.unwrap(), "secret-v2");

    // The job's nested params: v2 strings were re-sealed under the new key;
    // the legacy and plaintext strings were left as they were.
    let params = column_values(&pool, "jobs", "trigger_params")
        .await
        .remove(0);
    let params: serde_json::Value = serde_json::from_str(&params).unwrap();
    assert_eq!(params["PLAIN"], "visible");
    assert!(params["MASKED_LEGACY"]
        .as_str()
        .unwrap()
        .starts_with("buzenc:v1:"));
    for sealed in [&params["MASKED_V2"], &params["nested"]["inner"]] {
        assert_eq!(
            format::parse(sealed.as_str().unwrap()).unwrap().key_id,
            report.to_key_id
        );
    }
    assert!(
        keys.open_trigger_params(&common::map(&params))
            .await
            .is_err(),
        "a legacy masking input refuses to open"
    );
    let only_v2 = json!({ "MASKED_V2": params["MASKED_V2"], "PLAIN": "visible" });
    assert_eq!(
        keys.open_trigger_params(&common::map(&only_v2))
            .await
            .unwrap()["MASKED_V2"],
        "masked-v2"
    );
}

#[tokio::test]
async fn rotate_keeps_the_algorithm_and_the_old_key_readable() {
    let pool = common::test_db(2).await;
    let keys = ring(&pool, &common::test_config());
    let first = keys.seal("v1").await.unwrap();
    let report = crypto_migrate::rotate(&pool, &keys, "admin-1")
        .await
        .unwrap();
    assert_eq!(report.from_algorithm, report.to_algorithm);
    assert_eq!(report.resealed, 0);
    assert_eq!(
        keys.open(&first).await.unwrap(),
        "v1",
        "opens under the retired key"
    );
    let status = status::status(&pool, &keys).await.unwrap();
    assert_eq!(status.keys.len(), 2);
    assert_eq!(status.active_key_id, report.to_key_id);
    assert_eq!(
        crypto_migrate::migrate(&pool, &keys, Algorithm::Aes256Gcm, "admin-1").await.unwrap_err().to_string(),
        "crypto internal error: already using aes-256-gcm — rotate for a new key of the same algorithm"
    );
}

#[tokio::test]
async fn configuring_master_key_later_rewraps_the_data_key_in_place() {
    let pool = common::test_db(2).await;
    // The install started without a master key.
    let without = ring(&pool, &common::test_config());
    let sealed = without.seal("payload").await.unwrap();
    let before = manager::store::crypto_keys::list(&pool)
        .await
        .unwrap()
        .remove(0);

    // master_key appears in the config; the next load heals the wrap.
    let with = ring(&pool, &config_with_master(&"m".repeat(64)));
    with.load().await.unwrap();
    assert_eq!(with.kek_source(), KekSource::MasterKey);
    assert_eq!(with.open(&sealed).await.unwrap(), "payload");
    let after = manager::store::crypto_keys::list(&pool)
        .await
        .unwrap()
        .remove(0);
    assert_eq!(
        after.id, before.id,
        "same data key, re-wrapped — no data rewrite"
    );
    assert_ne!(after.wrapped_key, before.wrapped_key);

    // A *wrong* master key stops the load: the active key cannot be unwrapped.
    let wrong = ring(&pool, &config_with_master(&"z".repeat(64)));
    assert_eq!(
        wrong.load().await.unwrap_err(),
        CryptoError::KekMismatch { key_id: after.id }
    );
}

#[tokio::test]
async fn trigger_params_seal_only_masking_keys() {
    let pool = common::test_db(2).await;
    let keys = ring(&pool, &common::test_config());
    let inputs = common::map(&json!({ "A": "x", "B": "y", "E": "" }));
    let sealed = keys
        .seal_trigger_params(&inputs, &["A".to_string()])
        .await
        .unwrap();
    assert!(is_v2(&sealed["A"]));
    assert_eq!(sealed["B"], "y");
    assert_eq!(sealed["E"], "");
    assert_eq!(keys.open_trigger_params(&sealed).await.unwrap(), inputs);
    assert_eq!(
        keys.seal_trigger_params(&inputs, &[]).await.unwrap(),
        inputs
    );
}

#[tokio::test]
async fn admin_api_status_migrate_rotate_are_audited_and_admin_only() {
    let app = TestApp::boot().await;
    let keys = common::test_keyring(&app.pool);
    seed_surfaces(&app.pool, &keys).await;
    let admin = app.admin_jwt();
    let member = app.member_jwt();

    assert_eq!(app.get("/api/v1/admin/crypto", Some(&member)).await.0, 403);
    assert_eq!(
        app.post("/api/v1/admin/crypto/rotate", Some(&member), json!({}))
            .await
            .0,
        403
    );

    let (code, body) = app.get("/api/v1/admin/crypto", Some(&admin)).await;
    assert_eq!(code, 200, "{body}");
    let status = data(&body);
    assert_eq!(status["algorithm"], "aes-256-gcm");
    assert_eq!(status["kek_source"], "jwt_secret_fallback");
    assert_eq!(status["unreadable"]["total"], 4);
    assert_eq!(status["keys"].as_array().unwrap().len(), 1);
    assert!(
        status.get("wrapped_key").is_none(),
        "key material is never returned"
    );

    let (code, body) = app
        .post(
            "/api/v1/admin/crypto/migrate",
            Some(&admin),
            json!({ "algorithm": "aes-256-gcm" }),
        )
        .await;
    assert_eq!(code, 422, "{body}");
    assert!(body.to_string().contains("already using aes-256-gcm"));

    let (code, body) = app
        .post(
            "/api/v1/admin/crypto/migrate",
            Some(&admin),
            json!({ "algorithm": "sm4-gcm" }),
        )
        .await;
    assert_eq!(code, 200, "{body}");
    let report = data(&body);
    assert_eq!(report["to_algorithm"], "sm4-gcm");
    assert_eq!(report["resealed"], 9);
    assert_eq!(report["skipped_legacy"], 3);

    let (code, body) = app
        .post("/api/v1/admin/crypto/rotate", Some(&admin), json!({}))
        .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(
        data(&body)["to_algorithm"],
        "sm4-gcm",
        "rotate keeps the algorithm"
    );

    let (_, body) = app.get("/api/v1/admin/crypto", Some(&admin)).await;
    let status = data(&body);
    assert_eq!(status["algorithm"], "sm4-gcm");
    assert_eq!(status["keys"].as_array().unwrap().len(), 3);

    let actions: Vec<String> = exec::fetch_all(
        &app.pool,
        "SELECT action FROM audit_logs WHERE action LIKE 'crypto.%' ORDER BY created_at, action",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.text(0))
    .collect();
    assert_eq!(
        actions,
        vec!["crypto.migrate".to_string(), "crypto.rotate".to_string()]
    );
    let audit_row = exec::fetch_optional(
        &app.pool,
        "SELECT resource_type, resource_id FROM audit_logs WHERE action = 'crypto.migrate'",
        &[],
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(audit_row.text(0), "crypto");
    assert!(audit_row.text(1).starts_with("dk_"));
}

/// The dashboard reads this: an unreadable secret is masked and flagged, a
/// legacy one additionally says so.
#[tokio::test]
async fn secrets_list_flags_unreadable_values_without_exposing_them() {
    let app = TestApp::boot().await;
    let keys = common::test_keyring(&app.pool);
    exec::execute(
        &app.pool,
        "INSERT INTO secrets (id, name, value, team_id, kind) VALUES ('s-ok', 'OK_ONE', ?, 'team-1', 'generic')",
        &[keys.seal("visible-value").await.unwrap().into()],
    )
    .await
    .unwrap();
    exec::execute(
        &app.pool,
        "INSERT INTO secrets (id, name, value, team_id, kind) VALUES ('s-old', 'OLD_ONE', ?, 'team-1', 'generic')",
        &[legacy_blob(common::JWT_SECRET, "old-value").into()],
    )
    .await
    .unwrap();
    let admin = app.admin_jwt();
    let (code, body) = app.get("/api/v1/secrets", Some(&admin)).await;
    assert_eq!(code, 200, "{body}");
    let items = data(&body);
    let by_id = |id: &str| {
        items
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(by_id("s-ok")["value"], "vi****ue");
    assert_eq!(by_id("s-ok")["reencrypt_required"], false);
    assert_eq!(by_id("s-ok")["legacy_format"], false);
    assert_eq!(by_id("s-old")["value"], "****");
    assert_eq!(by_id("s-old")["reencrypt_required"], true);
    assert_eq!(by_id("s-old")["legacy_format"], true);
    assert!(!body.to_string().contains("old-value"));
    let (code, body) = app.get("/api/v1/secrets/s-old", Some(&admin)).await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(data(&body)["legacy_format"], true);
}

/// A pipeline with one shell step; `step_secrets` is the step allowlist.
async fn seed_pipeline_with_step(pool: &DbPool, id: &str, step_secrets: &str) {
    exec::execute(
        pool,
        "INSERT INTO pipelines (id, name, trigger_type, runner_labels, input_defs, is_active, team_id)
         VALUES (?, ?, 'manual', '[\"linux-x64\"]', '[]', 1, 'team-1')",
        &[id.into(), id.into()],
    )
    .await
    .unwrap();
    exec::execute(
        pool,
        "INSERT INTO tasks (id, pipeline_id, step_order, name, exec_type, command_template, step_secrets)
         VALUES (?, ?, 0, 'echo', 'shell', 'echo hi', ?)",
        &[format!("t-{id}").into(), id.into(), step_secrets.into()],
    )
    .await
    .unwrap();
}

async fn job_status(pool: &DbPool, pipeline_id: &str) -> String {
    exec::fetch_optional(
        pool,
        "SELECT status FROM jobs WHERE pipeline_id = ? ORDER BY created_at DESC LIMIT 1",
        &[pipeline_id.into()],
    )
    .await
    .unwrap()
    .map(|r| r.text(0))
    .expect("a job row")
}

/// A job whose step references a pre-envelope secret must not run without
/// it: the claim fails the job, writes every reason into its log, and hands
/// the runner nothing to execute.
#[tokio::test]
async fn claim_fails_a_job_that_references_a_pre_envelope_secret() {
    let app = TestApp::boot().await;
    exec::execute(
        &app.pool,
        "INSERT INTO secrets (id, name, value, team_id, kind) VALUES ('s-step-old', 'OLD_STEP', ?, 'team-1', 'generic')",
        &[legacy_blob(common::JWT_SECRET, "old-step-value").into()],
    )
    .await
    .unwrap();
    seed_pipeline_with_step(&app.pool, "p-legacy-step", "OLD_STEP").await;

    let (code, body) = app
        .post(
            "/api/v1/pipelines/p-legacy-step/trigger",
            Some(&app.admin_jwt()),
            json!({ "inputs": {} }),
        )
        .await;
    assert_eq!(code, 200, "{body}");
    assert_eq!(job_status(&app.pool, "p-legacy-step").await, "pending");

    let (code, body) = app
        .call(
            "GET",
            "/api/v1/runners/poll",
            Some(&app.jwt(common::RUNNER, shared::auth::Role::Runner)),
            None,
        )
        .await;
    assert_eq!(code, 200, "{body}");
    let payload = data(&body);
    assert!(
        payload.get("job_id").is_none(),
        "nothing is dispatched: {payload}"
    );
    assert!(
        payload.get("tasks").is_none(),
        "nothing is dispatched: {payload}"
    );
    assert!(!body.to_string().contains("old-step-value"));

    assert_eq!(job_status(&app.pool, "p-legacy-step").await, "failed");
    let log: String = exec::fetch_all(
        &app.pool,
        "SELECT log_content FROM job_logs WHERE job_id = (SELECT id FROM jobs WHERE pipeline_id = 'p-legacy-step')",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.text(0))
    .collect::<Vec<_>>()
    .join("\n");
    assert!(log.contains("JOB NOT STARTED"), "{log}");
    assert!(log.contains("secret 'OLD_STEP'"), "{log}");
    assert!(log.contains("pre-envelope ciphertext"), "{log}");
    assert!(log.contains("Settings → Encryption"), "{log}");
}

/// An unreadable secret nothing references (here: bound but unused) costs
/// only its log masking — the job still runs.
#[tokio::test]
async fn claim_still_runs_a_job_that_does_not_reference_the_unreadable_secret() {
    let app = TestApp::boot().await;
    exec::execute(
        &app.pool,
        "INSERT INTO secrets (id, name, value, team_id, kind) VALUES ('s-unused-old', 'OLD_UNUSED', ?, 'team-1', 'generic')",
        &[legacy_blob(common::JWT_SECRET, "old-unused-value").into()],
    )
    .await
    .unwrap();
    seed_pipeline_with_step(&app.pool, "p-legacy-unused", "").await;
    exec::execute(
        &app.pool,
        "INSERT INTO pipeline_secrets (pipeline_id, secret_id) VALUES ('p-legacy-unused', 's-unused-old')",
        &[],
    )
    .await
    .unwrap();

    let (code, body) = app
        .post(
            "/api/v1/pipelines/p-legacy-unused/trigger",
            Some(&app.admin_jwt()),
            json!({ "inputs": {} }),
        )
        .await;
    assert_eq!(code, 200, "{body}");

    let (code, body) = app
        .call(
            "GET",
            "/api/v1/runners/poll",
            Some(&app.jwt(common::RUNNER, shared::auth::Role::Runner)),
            None,
        )
        .await;
    assert_eq!(code, 200, "{body}");
    let payload = data(&body);
    assert!(
        payload["job_id"].is_string(),
        "the job is dispatched: {payload}"
    );
    assert_eq!(payload["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(job_status(&app.pool, "p-legacy-unused").await, "running");
}

/// A job whose trigger params carry a pre-envelope masking value fails the
/// same way instead of sitting in `running` with nothing dispatched.
#[tokio::test]
async fn claim_fails_a_job_with_a_pre_envelope_masking_input() {
    let app = TestApp::boot().await;
    seed_pipeline_with_step(&app.pool, "p-legacy-params", "").await;
    let params =
        json!({ "MASKED": format!("buzenc:v1:{}", legacy_blob(common::JWT_SECRET, "masked-old")) });
    exec::execute(
        &app.pool,
        "INSERT INTO jobs (id, pipeline_id, status, trigger_params) VALUES ('job-legacy-params', 'p-legacy-params', 'pending', ?)",
        &[params.to_string().into()],
    )
    .await
    .unwrap();

    let (code, body) = app
        .call(
            "GET",
            "/api/v1/runners/poll",
            Some(&app.jwt(common::RUNNER, shared::auth::Role::Runner)),
            None,
        )
        .await;
    assert_eq!(code, 200, "{body}");
    assert!(
        data(&body).get("job_id").is_none(),
        "nothing is dispatched: {body}"
    );
    assert_eq!(job_status(&app.pool, "p-legacy-params").await, "failed");
    let log: String = exec::fetch_all(
        &app.pool,
        "SELECT log_content FROM job_logs WHERE job_id = 'job-legacy-params'",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|r| r.text(0))
    .collect::<Vec<_>>()
    .join("\n");
    assert!(
        log.contains("trigger params: masking trigger input 'MASKED'"),
        "{log}"
    );
    assert!(log.contains("pre-envelope ciphertext"), "{log}");
}

/// The surface list drives both the scan and the rewrite; a column missing
/// here is invisible to both — keep the known set explicit.
#[test]
fn every_encrypted_column_is_covered_by_the_surface_list() {
    let surfaces: Vec<String> = ENCRYPTED_COLUMNS
        .iter()
        .map(|(t, c, _)| format!("{t}.{c}"))
        .collect();
    assert_eq!(
        surfaces,
        vec![
            "secrets.value",
            "github_connections.token_ciphertext",
            "pipeline_git_hooks.secret_ciphertext",
            "environment_secret_overrides.value",
            "hosts.credential_data",
            "hosts.credential_passphrase",
            "oidc_settings.client_secret_ciphertext",
            "secret_github_binds.override_value",
        ]
    );
    assert_eq!(TRIGGER_PARAMS, ("jobs", "trigger_params", "id"));
}

/// Cross-language contract: the one-off migration script (Python) writes the
/// data-key row and the converted values; the Manager must open them. The
/// fixture is generated by `scripts/legacy/tests/test_migrate_crypto_v2.py`
/// from the script's own primitives, for both KEK sources.
#[tokio::test]
async fn manager_reads_what_the_migration_script_writes() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/legacy_migration_fixture.json")).unwrap();
    for (case, expect_source) in [
        ("fallback_kek", KekSource::JwtSecretFallback),
        ("master_key_kek", KekSource::MasterKey),
    ] {
        let case = &fixture[case];
        let jwt_secret = case["jwt_secret"].as_str().unwrap();
        let master_key = case["master_key"].as_str();
        // 1. The KEK derivation agrees byte for byte: master_key when
        //    configured, else the jwt_secret fallback.
        let kek_secret = master_key.unwrap_or(jwt_secret);
        let derived = Algorithm::Aes256Gcm.kdf(kek_secret.as_bytes(), b"buz-kek-v1");
        assert_eq!(
            hex::encode(derived),
            case["kek_hex"].as_str().unwrap(),
            "{expect_source}"
        );

        // 2. The script's key row unwraps under the configured KEK.
        let pool = common::test_db(2).await;
        let mut config = common::test_config();
        config.auth.jwt_secret = jwt_secret.to_string();
        config.crypto = CryptoConfig {
            master_key: master_key.unwrap_or("").to_string(),
            master_key_file: None,
        };
        let row = &case["key_row"];
        exec::execute(
            &pool,
            "INSERT INTO crypto_keys (id, algorithm, wrapped_key, status, created_by, created_at) VALUES (?, ?, ?, ?, ?, ?)",
            &[
                row["id"].as_str().unwrap().into(),
                row["algorithm"].as_str().unwrap().into(),
                row["wrapped_key"].as_str().unwrap().into(),
                row["status"].as_str().unwrap().into(),
                row["created_by"].as_str().unwrap().into(),
                row["created_at"].as_str().unwrap().into(),
            ],
        )
        .await
        .unwrap();
        let keys = ring(&pool, &config);
        keys.load().await.unwrap();
        assert_eq!(keys.kek_source(), expect_source);

        // 3. Every converted value opens, and new seals name the script's key.
        for sample in case["samples"].as_array().unwrap() {
            assert_eq!(
                keys.open(sample["ciphertext"].as_str().unwrap())
                    .await
                    .unwrap(),
                sample["plaintext"].as_str().unwrap(),
                "{expect_source}"
            );
        }
        let sealed = keys.seal("sealed-by-the-manager").await.unwrap();
        assert_eq!(
            format::parse(&sealed).unwrap().key_id,
            row["id"].as_str().unwrap(),
            "the script's key is the active one — no second key is minted"
        );
        assert_eq!(
            manager::store::crypto_keys::list(&pool)
                .await
                .unwrap()
                .len(),
            1
        );
    }
}
