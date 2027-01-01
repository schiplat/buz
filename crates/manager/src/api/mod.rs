use axum::{
    routing::{delete, get, patch, post, put},
    Router,
};
use shared::error::AppError;

use crate::state::AppState;

pub mod auth;
pub mod oidc_events;
pub mod oidc_identities;
pub mod oidc_settings;
pub mod pipeline_yaml_files;
pub mod pipelines;
pub mod runners;
pub mod search;
// Re-export helper functions for YAML scanner and trigger logic
pub(crate) use pipelines::{
    do_trigger, insert_env_vars, insert_pipeline_secret_bindings, insert_pipeline_var_bindings,
    insert_steps,
};
pub mod api_tokens;
pub mod audit_logs;
pub mod branding;
pub mod crypto;
pub mod environments;
pub mod git_hooks;
pub mod git_webhook;
pub mod github_sync;
pub mod hosts;
pub mod jobs;
pub mod logs;
pub mod metrics;
pub mod openapi;
pub mod ops_sandbox;
pub mod plugin_sources;
pub mod plugins;
pub mod sandboxd_config;
pub mod secrets;
pub mod session_policy;
pub mod settings;
pub mod teams;
pub mod trigger_events;
pub mod users;
pub mod variables;
pub mod version;
pub mod webhook;

pub fn router(state: AppState) -> Router {
    Router::new()
        // Control-plane identity (public — IDs are public identifiers)
        .route("/meta", get(version::meta))
        // Ops namespace: sandbox host administration (OpsAdmin = admin | ops)
        .route(
            "/ops/sandbox-hosts",
            get(ops_sandbox::list_hosts).post(ops_sandbox::enroll_host),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}",
            get(ops_sandbox::get_host).delete(ops_sandbox::delete_host),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}/config",
            put(ops_sandbox::put_config),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}/validate",
            post(ops_sandbox::validate_config),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}/versions",
            get(ops_sandbox::list_versions),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}/rollback",
            post(ops_sandbox::rollback),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}/token/rotate",
            post(ops_sandbox::rotate_token),
        )
        .route(
            "/ops/sandbox-hosts/{host_id}/{instance_id}/budget",
            put(ops_sandbox::update_budget),
        )
        .route("/ops/images/resolve", post(ops_sandbox::resolve_image))
        .route(
            "/ops/sandbox-defaults",
            get(ops_sandbox::get_defaults).put(ops_sandbox::put_defaults),
        )
        .route("/ops/sandbox-changes", get(ops_sandbox::list_changes))
        .route(
            "/ops/sandbox-changes/{id}/approve",
            post(ops_sandbox::approve_change),
        )
        .route(
            "/ops/sandbox-changes/{id}/reject",
            post(ops_sandbox::reject_change),
        )
        .route(
            "/ops/resource-grants",
            get(ops_sandbox::list_grants).put(ops_sandbox::upsert_grant),
        )
        .route(
            "/ops/resource-grants/{team_id}/{profile}",
            delete(ops_sandbox::delete_grant),
        )
        // sandboxd-facing (per-instance buzsd_ token): long-poll config + status
        .route("/sandboxd/config", get(sandboxd_config::get_config))
        .route("/sandboxd/status", post(sandboxd_config::report_status))
        // Auth (public)
        .route("/auth/login", post(auth::login))
        .route("/auth/setup-status", get(auth::setup_status))
        .route("/auth/setup", post(auth::setup))
        .route("/auth/verify", get(auth::verify))
        .route("/auth/me", get(auth::me))
        .route("/auth/change-password", post(auth::change_password))
        // Session policy (GET: any signed-in user; PUT: platform admin)
        .route(
            "/auth/session-policy",
            get(session_policy::get_policy).put(session_policy::update_policy),
        )
        // OIDC single sign-on (public browser flow; see platform/oidc-sso.md)
        .route("/auth/oidc/providers", get(auth::oidc_providers))
        .route("/auth/oidc/start", get(auth::oidc_start))
        .route("/auth/oidc/callback", get(auth::oidc_callback))
        .route("/auth/oidc/exchange", post(auth::oidc_exchange))
        // RP-initiated logout (GET, no actor; the provider owns its session)
        .route("/auth/oidc/logout", get(auth::oidc_logout))
        // Provider-initiated session revocation (signed logout token = the
        // credential; no session, no CSRF token)
        .route(
            "/auth/oidc/backchannel-logout",
            post(auth::oidc_backchannel_logout),
        )
        // Identity approval queue (platform admin; refused sign-ins when
        // auto_provision is off)
        .route(
            "/auth/oidc/identities/pending",
            get(oidc_identities::list_pending),
        )
        .route(
            "/auth/oidc/identities/pending/{id}/bind",
            post(oidc_identities::bind_pending),
        )
        .route(
            "/auth/oidc/identities/pending/{id}",
            delete(oidc_identities::reject_pending),
        )
        // Remove a binding. An account that signs in only through SSO must be
        // given a password in the same request, so it is never left stranded.
        .route(
            "/auth/oidc/identities/{id}/unbind",
            post(oidc_identities::unbind),
        )
        // Recent SSO authentication events (platform admin; SSO-only scope,
        // see the module doc for the visibility decision)
        .route("/auth/oidc/events", get(oidc_events::list_events))
        // SSO configuration (platform admin; DB override > file seed)
        .route(
            "/auth/oidc/settings",
            get(oidc_settings::get_settings)
                .put(oidc_settings::update_settings)
                .delete(oidc_settings::reset_settings),
        )
        .route(
            "/auth/oidc/settings/test",
            post(oidc_settings::test_settings),
        )
        // Users (platform admin)
        .route("/users", get(users::list).post(users::create))
        .route("/search", get(search::search))
        .route("/users/{id}", put(users::update).delete(users::delete))
        // Teams
        .route("/teams", get(teams::list).post(teams::create))
        .route(
            "/teams/{id}",
            get(teams::get_one).put(teams::update).delete(teams::delete),
        )
        .route(
            "/teams/{id}/members",
            get(teams::list_members).put(teams::upsert_member),
        )
        .route(
            "/teams/{id}/members/{user_id}",
            delete(teams::remove_member),
        )
        // Runner endpoints
        .route("/runners/register", post(runners::register))
        .route("/runners/heartbeat", post(runners::heartbeat))
        .route("/runners/poll", get(runners::poll))
        // Pipelines / jobs
        .route("/pipelines", get(pipelines::list).post(pipelines::create))
        .route("/pipelines/validate", post(pipelines::validate_yaml))
        // YAML-first authoring: the pipeline row is the authority — the
        // API/UI is the only writer, nothing touches the scan dir on disk
        // (that directory is the `pipeline import/export` CLI location only).
        .route(
            "/pipelines/yaml-files",
            get(pipeline_yaml_files::list_files).post(pipeline_yaml_files::create_file),
        )
        .route(
            "/pipelines/yaml-files/{filename}",
            get(pipeline_yaml_files::get_file)
                .put(pipeline_yaml_files::put_file)
                .delete(pipeline_yaml_files::delete_file),
        )
        .route(
            "/pipelines/{id}/yaml-source",
            get(pipeline_yaml_files::get_pipeline_source),
        )
        .route(
            "/pipelines/{id}",
            get(pipelines::get_one)
                .put(pipelines::update)
                .delete(pipelines::delete),
        )
        .route(
            "/pipelines/{id}/toggle-active",
            patch(pipelines::toggle_active),
        )
        .route("/pipelines/{id}/disable", post(pipelines::disable))
        .route("/pipelines/{id}/enable", post(pipelines::enable))
        .route("/pipelines/{id}/trigger", post(pipelines::trigger))
        .route("/pipelines/{id}/trigger-events", get(trigger_events::list))
        .route(
            "/pipelines/{id}/git-hooks",
            get(git_hooks::list_hooks).post(git_hooks::create_hook),
        )
        .route(
            "/pipelines/{id}/git-hooks/{hook_id}",
            put(git_hooks::update_hook).delete(git_hooks::delete_hook),
        )
        .route("/plugins", get(plugins::list_plugins))
        .route("/jobs", get(jobs::list))
        .route("/jobs/stats/trend", get(jobs::stats_trend))
        .route("/jobs/recent", get(jobs::recent))
        .route("/jobs/{id}", get(jobs::get_one).delete(jobs::delete))
        .route("/jobs/{id}/cancel", post(jobs::cancel))
        .route("/jobs/{id}/rerun", post(jobs::rerun))
        .route("/jobs/{id}/approve", post(jobs::approve))
        .route("/jobs/{id}/reject", post(jobs::reject))
        .route("/jobs/{id}/status-check", get(jobs::status_check))
        .route("/jobs/{id}/claim", post(jobs::claim))
        .route("/jobs/{id}/status", patch(jobs::update_status))
        .route("/jobs/{id}/logs", post(logs::upload).get(logs::get_logs))
        .route("/jobs/{id}/logs/stream", get(logs::stream_logs))
        .route("/pipelines/{id}/stream", get(logs::pipeline_stream))
        // Hosts / secrets / variables
        .route("/hosts", get(hosts::list).post(hosts::create))
        .route("/hosts/test", post(hosts::test_connection))
        .route(
            "/hosts/{id}",
            get(hosts::get_one).put(hosts::update).delete(hosts::delete),
        )
        .route("/secrets", get(secrets::list).post(secrets::create))
        .route(
            "/secrets/{id}",
            get(secrets::get_one)
                .put(secrets::update)
                .delete(secrets::delete),
        )
        .route("/variables", get(variables::list).post(variables::create))
        .route(
            "/variables/{id}",
            get(variables::get_one)
                .put(variables::update)
                .delete(variables::delete),
        )
        .route(
            "/environments",
            get(environments::list).post(environments::create),
        )
        .route(
            "/environments/{id}",
            get(environments::get_one)
                .put(environments::update)
                .delete(environments::delete),
        )
        .route(
            "/environments/{id}/deployments",
            get(environments::deployments),
        )
        .route(
            "/environments/{id}/overrides",
            get(environments::list_overrides).put(environments::upsert_override),
        )
        .route(
            "/environments/{id}/overrides/{var_id}",
            delete(environments::delete_override),
        )
        .route(
            "/environments/{id}/secret-overrides",
            get(environments::list_secret_overrides).put(environments::upsert_secret_override),
        )
        .route(
            "/environments/{id}/secret-overrides/{secret_id}",
            delete(environments::delete_secret_override),
        )
        .route(
            "/environments/{id}/host-allowlist",
            get(environments::list_host_allowlist).post(environments::add_host_allowlist),
        )
        .route(
            "/environments/{id}/host-allowlist/{kind}/{value}",
            delete(environments::delete_host_allowlist),
        )
        // Audit logs (platform admin; super admin sees all, others only their own)
        .route("/audit-logs", get(audit_logs::list))
        .route("/audit-logs/export", get(audit_logs::export))
        // GitHub Actions sync (platform admin; secret binds use SecretManage)
        .route(
            "/github-sync/connections",
            get(github_sync::list_connections).post(github_sync::create_connection),
        )
        .route(
            "/github-sync/connections/{id}",
            put(github_sync::update_connection).delete(github_sync::delete_connection),
        )
        .route("/github-sync/repos/fetch", post(github_sync::fetch_repos))
        .route(
            "/github-sync/repos",
            get(github_sync::list_repos).post(github_sync::create_repo),
        )
        .route(
            "/github-sync/repos/{id}",
            put(github_sync::update_repo).delete(github_sync::delete_repo),
        )
        .route("/github-sync/test", post(github_sync::test_connection))
        .route(
            "/secrets/{id}/github-binds",
            get(github_sync::list_secret_binds).post(github_sync::add_secret_bind),
        )
        .route(
            "/secrets/{id}/github-binds/push",
            post(github_sync::push_secret_binds),
        )
        .route(
            "/secrets/{id}/github-binds/{bind_id}",
            patch(github_sync::patch_secret_bind).delete(github_sync::delete_secret_bind),
        )
        .route(
            "/variables/{id}/github-binds",
            get(github_sync::list_variable_binds).post(github_sync::add_variable_bind),
        )
        .route(
            "/variables/{id}/github-binds/push",
            post(github_sync::push_variable_binds),
        )
        .route(
            "/variables/{id}/github-binds/{bind_id}",
            patch(github_sync::patch_variable_bind).delete(github_sync::delete_variable_bind),
        )
        // API tokens (platform admin; super admin sees all)
        .route(
            "/api-tokens",
            get(api_tokens::list).post(api_tokens::create),
        )
        .route("/api-tokens/{id}", delete(api_tokens::revoke))
        // Instance branding: public read (the sign-in page needs the logo
        // before authentication), platform-admin write.
        .route("/branding", get(branding::get_branding))
        .route("/branding/logo", get(branding::get_logo))
        .route(
            "/admin/branding",
            put(branding::update_branding).delete(branding::reset_branding),
        )
        // Platform settings (admin-editable; DB overrides manager.toml)
        .route("/admin/settings", get(settings::get_settings))
        .route(
            "/admin/settings/{key}",
            put(settings::update_setting).delete(settings::reset_setting),
        )
        // Encryption at rest: status + re-seal operations (platform admin)
        .route("/admin/crypto", get(crypto::get_status))
        .route("/admin/crypto/migrate", post(crypto::migrate))
        .route("/admin/crypto/rotate", post(crypto::rotate))
        // Step marketplace: sources + pool (platform admin)
        .route(
            "/admin/plugin-sources",
            get(plugin_sources::list_sources).post(plugin_sources::create_source),
        )
        .route(
            "/admin/plugin-sources/{id}",
            delete(plugin_sources::delete_source),
        )
        .route(
            "/admin/plugin-sources/{id}/sync",
            post(plugin_sources::sync_source),
        )
        .route(
            "/admin/plugin-sources/{id}/sync-progress",
            get(plugin_sources::sync_progress),
        )
        .route(
            "/admin/plugin-sources/{id}/mirror-check",
            post(plugin_sources::check_mirror),
        )
        .route(
            "/admin/plugin-sources/{id}/reset-index-watermark",
            post(plugin_sources::reset_index_watermark),
        )
        .route("/admin/plugin-pool", get(plugin_sources::list_pool))
        .route(
            "/admin/plugin-pool/{namespace}/{plugin_id}/refresh",
            post(plugin_sources::refresh_plugin),
        )
        .route(
            "/admin/plugin-pool/{namespace}/{plugin_id}/{version}",
            put(plugin_sources::toggle_pool_entry),
        )
        // Runner management (platform admin)
        .route(
            "/runners",
            get(runners::list_runners).post(runners::create_runner),
        )
        .route(
            "/runners/{id}",
            get(runners::get_runner)
                .put(runners::update_runner)
                .delete(runners::delete_runner),
        )
        .route("/runners/{id}/freeze", patch(runners::toggle_freeze))
        .route("/runners/{id}/restart", post(runners::restart))
        .route(
            "/runners/{id}/reprobe-capabilities",
            post(runners::reprobe_capabilities),
        )
        .route(
            "/runners/{id}/register-token/reissue",
            post(runners::reissue_register_token),
        )
        .route("/runners/{id}/events", get(runners::get_events))
        .route(
            "/hooks/git/{provider}/{hook_key}",
            post(git_webhook::handle),
        )
        .route("/hooks/{path}", post(webhook::handle))
        // Unknown API paths answer a JSON 404 — never the SPA. Without this
        // fallback the outer frontend handler serves `index.html` with 200,
        // so a renamed or absent route looks like a successful response and
        // clients parse HTML as data (version skew between a new SPA and an
        // older Manager produced exactly that).
        .fallback(api_not_found)
        .with_state(state)
}

/// `404` for anything under `/api/v1` that is not a route, in the API's own
/// envelope. The fallback must live on the nested router: a fallback on the
/// outer router is what the SPA uses for client-side routes.
async fn api_not_found() -> Result<(), AppError> {
    Err(AppError::NotFound("no such API endpoint".into()))
}
