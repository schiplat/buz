//! Encryption-at-rest administration (docs `platform/encryption-at-rest.md`):
//! the status the dashboard shows, and the two operations that re-seal every
//! value under a new data key — switch algorithm (AES-256-GCM ⇄ SM4-GCM) and
//! rotate the key. Platform-admin only; both operations are audited with the
//! key ids and counts, never with key material.
//!
//! The master key is never part of this API: it lives in the config file and
//! the dashboard only ever learns *whether* one is configured.

use axum::{extract::State, Json};
use serde_json::json;
use shared::error::AppError;
use shared::protocol::response::ApiResponse;

use crate::audit::{self, Action, AuditEvent, Resource};
use crate::crypto::keys::CryptoError;
use crate::crypto::status::{self, CryptoStatus};
use crate::middleware::PlatformAdmin;
use crate::services::crypto_migrate::{self, MigrateRequest, MigrationReport};
use crate::state::AppState;

/// `GET /api/v1/admin/crypto` — active key, KEK source, every key on record,
/// and how much pre-envelope data is unloaded.
#[utoipa::path(
    get,
    path = "/api/v1/admin/crypto",
    tag = "encryption",
    summary = "Encryption-at-rest status — active cipher, data keys, unloaded legacy rows",
    responses(
        (status = 200, description = "Ok")
    )
)]
pub async fn get_status(
    _auth: PlatformAdmin,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<CryptoStatus>>, AppError> {
    Ok(Json(ApiResponse::success(
        status::status(&state.pool, &state.crypto).await?,
    )))
}

/// `POST /api/v1/admin/crypto/migrate` — switch algorithm; re-seals every
/// value under a new key of `algorithm` in one transaction.
#[utoipa::path(
    post,
    path = "/api/v1/admin/crypto/migrate",
    tag = "encryption",
    summary = "Switch the at-rest cipher (aes-256-gcm ⇄ sm4-gcm) and re-seal every value",
    responses(
        (status = 200, description = "Ok"),
        (status = 422, description = "The active key already uses that cipher")
    )
)]
pub async fn migrate(
    auth: PlatformAdmin,
    State(state): State<AppState>,
    Json(body): Json<MigrateRequest>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let report = finish(crypto_migrate::migrate(
        &state.pool,
        &state.crypto,
        body.algorithm,
        &auth.id,
    ))
    .await?;
    audit::record(
        &state.pool,
        AuditEvent::new(Action::CryptoMigrate, &auth)
            .on(Resource::Crypto {
                key_id: &report.to_key_id,
            })
            .changes(
                Some(json!({ "key": report.from_key_id, "algorithm": report.from_algorithm })),
                Some(json!({
                    "key": report.to_key_id,
                    "algorithm": report.to_algorithm,
                    "resealed": report.resealed,
                    "skipped_legacy": report.skipped_legacy,
                })),
            ),
    )
    .await;
    Ok(Json(ApiResponse::success(report_json(&report)?)))
}

/// `POST /api/v1/admin/crypto/rotate` — new key of the current algorithm.
#[utoipa::path(
    post,
    path = "/api/v1/admin/crypto/rotate",
    tag = "encryption",
    summary = "Generate a new data key of the current cipher and re-seal every value",
    responses(
        (status = 200, description = "Ok")
    )
)]
pub async fn rotate(
    auth: PlatformAdmin,
    State(state): State<AppState>,
) -> Result<Json<ApiResponse<serde_json::Value>>, AppError> {
    let report = finish(crypto_migrate::rotate(&state.pool, &state.crypto, &auth.id)).await?;
    audit::record(
        &state.pool,
        AuditEvent::new(Action::CryptoRotate, &auth)
            .on(Resource::Crypto {
                key_id: &report.to_key_id,
            })
            .changes(
                Some(json!({ "key": report.from_key_id })),
                Some(json!({
                    "key": report.to_key_id,
                    "algorithm": report.to_algorithm,
                    "resealed": report.resealed,
                    "skipped_legacy": report.skipped_legacy,
                })),
            ),
    )
    .await;
    Ok(Json(ApiResponse::success(report_json(&report)?)))
}

/// The one precondition failure ("already on that algorithm") is a validation
/// error the UI shows verbatim; everything else is internal.
async fn finish(
    future: impl std::future::Future<Output = Result<MigrationReport, CryptoError>>,
) -> Result<MigrationReport, AppError> {
    match future.await {
        Ok(report) => Ok(report),
        Err(CryptoError::Internal(message)) if message.starts_with("already using") => {
            Err(AppError::ValidationFailed(message))
        }
        Err(error) => Err(AppError::Internal(error.to_string())),
    }
}

fn report_json(report: &MigrationReport) -> Result<serde_json::Value, AppError> {
    serde_json::to_value(report).map_err(|e| AppError::Internal(e.to_string()))
}
