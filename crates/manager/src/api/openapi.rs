//! OpenAPI document for the Manager REST API.
//!
//! Foundation for the API-spec initiative: endpoints join the document by
//! annotating their handlers with `#[utoipa::path]` and listing them in
//! [`ApiDoc`]'s `paths(...)`. The spec is served unauthenticated at
//! `/api/v1/openapi.json` and grows incrementally as handlers are touched —
//! it is never hand-edited.

use std::sync::OnceLock;

use axum::Json;
use utoipa::openapi::path::HttpMethod;
use utoipa::OpenApi;

#[derive(OpenApi)]
#[openapi(
    info(title = "Buz Manager API", description = "Buz Manager REST API"),
    paths(
        crate::api::version::health,
        crate::api::version::meta,
        crate::api::auth::login,
        crate::api::auth::me,
        crate::api::jobs::list,
        crate::api::jobs::get_one,
        crate::api::jobs::recent,
        crate::api::jobs::stats_trend,
        crate::api::jobs::rerun,
        crate::api::jobs::cancel,
        crate::api::jobs::approve,
        crate::api::jobs::reject,
        crate::api::pipelines::list,
        crate::api::pipelines::get_one,
        crate::api::pipelines::trigger,
        crate::api::pipelines::validate_yaml,
        crate::api::environments::list,
        crate::api::environments::get_one,
        crate::api::environments::deployments,
        crate::api::runners::list_runners,
        crate::api::audit_logs::list,
        crate::api::audit_logs::export,
        crate::api::search::search,
        crate::api::secrets::list,
        crate::api::variables::list,
        crate::api::hosts::list,
        crate::api::crypto::get_status,
        crate::api::crypto::migrate,
        crate::api::crypto::rotate
    )
)]
pub struct ApiDoc;

/// Serve the generated OpenAPI document (no auth — it describes the API,
/// it grants nothing).
pub async fn openapi_json() -> Json<utoipa::openapi::OpenApi> {
    Json(ApiDoc::openapi())
}

/// `/llms.txt` — the Manager API described in the llmstxt.org convention, so a
/// person or a coding agent can discover the interface without reading code.
///
/// The endpoint list is generated from the same [`ApiDoc`] that serves
/// `/api/v1/openapi.json`, so the two documents cannot disagree: a route joins
/// both or neither (enforced by the `api_docs_gate_test` ratchet).
pub async fn llms_txt() -> &'static str {
    static DOCUMENT: OnceLock<String> = OnceLock::new();
    DOCUMENT.get_or_init(build_llms_txt)
}

fn build_llms_txt() -> String {
    let doc = ApiDoc::openapi();
    let mut out = String::with_capacity(4096);
    out.push_str("# Buz Manager API\n\n");
    out.push_str(
        "Self-hosted pipeline platform: declarative YAML pipelines run by \
         outbound-only Runners, with environments, approvals, RBAC and an \
         audit trail built in.\n\n",
    );
    out.push_str(
        "All endpoints live under `/api/v1`. Authentication is `Authorization: \
         Bearer <token>` — a login JWT (POST /api/v1/auth/login) or an API \
         token (created in the dashboard under Access → API tokens). The \
         complete machine-readable spec is at `/api/v1/openapi.json`.\n\n",
    );

    // Group by tag, preserving the document's path order.
    let mut by_tag: Vec<(String, Vec<String>)> = Vec::new();
    for (path_str, path_item) in &doc.paths.paths {
        // PathItem holds one Option<Operation> per HTTP method.
        let methods = [
            (HttpMethod::Get, &path_item.get),
            (HttpMethod::Put, &path_item.put),
            (HttpMethod::Post, &path_item.post),
            (HttpMethod::Delete, &path_item.delete),
            (HttpMethod::Patch, &path_item.patch),
        ];
        for (method, operation) in methods
            .into_iter()
            .filter_map(|(method, operation)| operation.clone().map(|op| (method, op)))
        {
            let tag = operation
                .tags
                .clone()
                .and_then(|tags| tags.into_iter().next())
                .unwrap_or_else(|| "other".into());
            let summary = operation
                .summary
                .clone()
                .unwrap_or_else(|| "<no summary>".into());
            let method_label = match method {
                HttpMethod::Get => "GET",
                HttpMethod::Post => "POST",
                HttpMethod::Put => "PUT",
                HttpMethod::Delete => "DELETE",
                HttpMethod::Patch => "PATCH",
                _ => "OTHER",
            };
            let line = format!(
                "- [{method_label} {path}](/api/v1/openapi.json): {summary}\n",
                path = path_str,
                summary = summary
            );
            match by_tag.iter_mut().find(|(name, _)| *name == tag) {
                Some((_, lines)) => lines.push(line),
                None => by_tag.push((tag, vec![line])),
            }
        }
    }
    for (tag, lines) in by_tag {
        out.push_str(&format!("## {tag}\n\n"));
        for line in lines {
            out.push_str(&line);
        }
        out.push('\n');
    }
    out.push_str("## Docs\n\n");
    out.push_str(
        "- [OpenAPI spec](/api/v1/openapi.json): the same list, machine-readable\n\
         - [Documentation](https://buz.docs.sconts.com/): architecture, YAML format, deployment\n",
    );
    out
}
