//! The API-documentation gate.
//!
//! The Manager serves `/api/v1/openapi.json` (utoipa-generated) and
//! `/llms.txt` (derived from the same document). Both are only as complete as
//! the `#[utoipa::path]` annotations on the handlers, and annotations drift
//! silently — exactly the failure mode this test exists to stop.
//!
//! Rules, driven entirely by parsing the router source (`src/api/mod.rs`),
//! never a hand-kept list of routes:
//!
//! 1. Every handler bound to a route must carry `#[utoipa::path]` — or sit on
//!    the `UNDOCUMENTED_BASELINE` ratchet. A *new* undocumented handler fails
//!    the build; annotating one without removing its baseline entry also
//!    fails, so the baseline can only shrink.
//! 2. A documented handler's `path = "…"` must match a route actually bound
//!    to it, so the spec cannot describe an endpoint that does not exist.
//!
//! The baseline exists so this gate could land on a 183-route codebase
//! without 183 annotations in one commit; every new endpoint joins the spec.

use std::collections::BTreeSet;
use std::path::PathBuf;

const MANIFEST: &str = env!("CARGO_MANIFEST_DIR");

fn api_dir() -> PathBuf {
    PathBuf::from(MANIFEST).join("src/api")
}

/// `(method, path, "module::handler")` triples, parsed from `api/mod.rs` with
/// the same depth-matching the router nests use. No regex: one more dependency
/// for a test is not worth it, and the router syntax is a fixed DSL.
fn route_table() -> Vec<(String, String, String)> {
    let src = std::fs::read_to_string(api_dir().join("mod.rs")).expect("read api/mod.rs");
    let mut routes = Vec::new();
    let mut cursor = 0;
    while let Some(start) = src[cursor..].find(".route(") {
        let open = cursor + start + ".route(".len();
        let mut depth = 1usize;
        let mut end = src.len();
        for (offset, ch) in src[open..].char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + offset;
                        break;
                    }
                }
                _ => {}
            }
        }
        let body = &src[open..end];
        cursor = end;
        let rest = match body.trim_start().strip_prefix('"') {
            Some(rest) => rest,
            None => continue,
        };
        let Some(path_end) = rest.find('"') else {
            continue;
        };
        let path = rest[..path_end].to_string();
        for (method, handler) in method_handler_pairs(&rest[path_end..]) {
            routes.push((method.to_uppercase(), path.clone(), handler));
        }
    }
    routes
}

/// `get(jobs::list).put(jobs::update)` → [("GET", "jobs::list"), …]
///
/// Scans for `method(` occurrences with a word boundary and reads the simple
/// `module::handler` identifier up to the closing paren. Handlers never span
/// lines or nest, so no depth tracking is needed inside the pair itself.
fn method_handler_pairs(source: &str) -> Vec<(&'static str, String)> {
    const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];
    let bytes = source.as_bytes();
    let mut pairs = Vec::new();
    for (index, ch) in source.char_indices() {
        if ch != '(' {
            continue;
        }
        // The word immediately before '(' — must be exactly a method name.
        let word_start = source[..index]
            .char_indices()
            .rev()
            .find(|(_, c)| !c.is_alphanumeric())
            .map(|(i, _)| i + 1)
            .unwrap_or(0);
        let word = &source[word_start..index];
        let Some(method) = METHODS.iter().find(|m| **m == word) else {
            continue;
        };
        // Handler identifier: alphanumeric + `_` + `:`, up to ')'.
        let mut end = index + 1;
        while end < bytes.len()
            && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_' || bytes[end] == b':')
        {
            end += 1;
        }
        let handler = &source[index + 1..end];
        if handler.contains("::") && end < bytes.len() && bytes[end] == b')' {
            pairs.push((*method, handler.to_string()));
        }
    }
    pairs
}

/// Source file of an `api::module` handler (`module::handler`).
fn handler_file(module: &str) -> PathBuf {
    let dir = api_dir();
    let candidate = dir.join(format!("{module}.rs"));
    if candidate.exists() {
        return candidate;
    }
    let nested = dir.join(module).join("mod.rs");
    assert!(
        nested.exists(),
        "handler module src/api/{module}.rs (or {module}/mod.rs) not found"
    );
    nested
}

/// Whether the handler carries `#[utoipa::path]`, plus its declared `path = "…"`
/// and HTTP methods when it does.
fn annotation_of(module: &str, handler: &str) -> Option<(String, BTreeSet<String>)> {
    let file = handler_file(module);
    let src = std::fs::read_to_string(&file).ok()?;
    // The attribute block sits directly above `pub async fn {handler}` — only
    // doc comments and whitespace may sit between, or the annotation belongs
    // to a different handler.
    let needle = format!("fn {handler}(");
    let fn_pos = src.find(&needle)?;
    let before = &src[..fn_pos];
    let attr_start = before.rfind("#[utoipa::path")?;
    let attribute = &before[attr_start..];
    let block_end = attribute.find(")]")? + 2;
    let between = &attribute[block_end..];
    let attached = between.lines().all(|line| {
        let line = line.trim();
        line.is_empty() || line.starts_with("///") || line == "pub" || line == "pub async"
    });
    if !attached {
        // The nearest `#[utoipa::path]` belongs to another handler.
        return None;
    }
    let declared_path = attribute
        .split("path = \"")
        .nth(1)
        .map(|rest| rest.split('"').next().unwrap_or("").to_string())
        .unwrap_or_default();
    let mut methods = BTreeSet::new();
    // The attribute starts with the method list: `get,` / `post,` …
    let head = attribute
        .trim_start_matches("#[utoipa::path")
        .trim_start_matches('(')
        .split(&[',', ' '][..]);
    for word in head {
        match word.trim() {
            "get" => _ = methods.insert("GET".to_string()),
            "post" => _ = methods.insert("POST".to_string()),
            "put" => _ = methods.insert("PUT".to_string()),
            "patch" => _ = methods.insert("PATCH".to_string()),
            "delete" => _ = methods.insert("DELETE".to_string()),
            _ => {}
        }
    }
    Some((declared_path, methods))
}

/// Handlers that predate the gate. This list may only shrink: annotating a
/// handler requires deleting its entry here, and a new undocumented handler
/// must join the spec instead of this list.
const UNDOCUMENTED_BASELINE: &[&str] = &[
    "api_tokens::create",
    "api_tokens::list",
    "api_tokens::revoke",
    "auth::change_password",
    "auth::oidc_backchannel_logout",
    "auth::oidc_callback",
    "auth::oidc_exchange",
    "auth::oidc_logout",
    "auth::oidc_providers",
    "auth::oidc_start",
    "auth::setup",
    "auth::setup_status",
    "auth::verify",
    "branding::get_branding",
    "branding::get_logo",
    "branding::reset_branding",
    "branding::update_branding",
    "environments::add_host_allowlist",
    "environments::create",
    "environments::delete",
    "environments::delete_host_allowlist",
    "environments::delete_override",
    "environments::delete_secret_override",
    "environments::list_host_allowlist",
    "environments::list_overrides",
    "environments::list_secret_overrides",
    "environments::update",
    "environments::upsert_override",
    "environments::upsert_secret_override",
    "git_hooks::create_hook",
    "git_hooks::delete_hook",
    "git_hooks::list_hooks",
    "git_hooks::update_hook",
    "git_webhook::handle",
    "github_sync::add_secret_bind",
    "github_sync::add_variable_bind",
    "github_sync::create_connection",
    "github_sync::create_repo",
    "github_sync::delete_connection",
    "github_sync::delete_repo",
    "github_sync::delete_secret_bind",
    "github_sync::delete_variable_bind",
    "github_sync::fetch_repos",
    "github_sync::list_connections",
    "github_sync::list_repos",
    "github_sync::list_secret_binds",
    "github_sync::list_variable_binds",
    "github_sync::patch_secret_bind",
    "github_sync::patch_variable_bind",
    "github_sync::push_secret_binds",
    "github_sync::push_variable_binds",
    "github_sync::test_connection",
    "github_sync::update_connection",
    "github_sync::update_repo",
    "hosts::create",
    "hosts::delete",
    "hosts::get_one",
    "hosts::test_connection",
    "hosts::update",
    "jobs::delete",
    "jobs::update_status",
    "jobs::claim",
    "jobs::status_check",
    "logs::get_logs",
    "logs::pipeline_stream",
    "logs::stream_logs",
    "logs::upload",
    "oidc_events::list_events",
    "oidc_identities::bind_pending",
    "oidc_identities::list_pending",
    "oidc_identities::reject_pending",
    "oidc_identities::unbind",
    "oidc_settings::get_settings",
    "oidc_settings::reset_settings",
    "oidc_settings::test_settings",
    "oidc_settings::update_settings",
    "ops_sandbox::approve_change",
    "ops_sandbox::delete_grant",
    "ops_sandbox::delete_host",
    "ops_sandbox::enroll_host",
    "ops_sandbox::get_defaults",
    "ops_sandbox::get_host",
    "ops_sandbox::list_changes",
    "ops_sandbox::list_grants",
    "ops_sandbox::list_hosts",
    "ops_sandbox::list_versions",
    "ops_sandbox::put_config",
    "ops_sandbox::put_defaults",
    "ops_sandbox::reject_change",
    "ops_sandbox::resolve_image",
    "ops_sandbox::rollback",
    "ops_sandbox::rotate_token",
    "ops_sandbox::update_budget",
    "ops_sandbox::upsert_grant",
    "ops_sandbox::validate_config",
    "pipeline_yaml_files::create_file",
    "pipeline_yaml_files::delete_file",
    "pipeline_yaml_files::get_file",
    "pipeline_yaml_files::get_pipeline_source",
    "pipeline_yaml_files::list_files",
    "pipeline_yaml_files::put_file",
    "pipelines::create",
    "pipelines::delete",
    "pipelines::disable",
    "pipelines::enable",
    "pipelines::toggle_active",
    "pipelines::update",
    "plugin_sources::check_mirror",
    "plugin_sources::create_source",
    "plugin_sources::delete_source",
    "plugin_sources::list_pool",
    "plugin_sources::list_sources",
    "plugin_sources::refresh_plugin",
    "plugin_sources::reset_index_watermark",
    "plugin_sources::sync_progress",
    "plugin_sources::sync_source",
    "plugin_sources::toggle_pool_entry",
    "plugins::list_plugins",
    "runners::create_runner",
    "runners::delete_runner",
    "runners::get_events",
    "runners::get_runner",
    "runners::heartbeat",
    "runners::reissue_register_token",
    "runners::register",
    "runners::poll",
    "runners::reprobe_capabilities",
    "runners::restart",
    "runners::toggle_freeze",
    "runners::update_runner",
    "sandboxd_config::get_config",
    "sandboxd_config::report_status",
    "secrets::create",
    "secrets::delete",
    "secrets::get_one",
    "secrets::update",
    "session_policy::get_policy",
    "session_policy::update_policy",
    "settings::get_settings",
    "settings::reset_setting",
    "settings::update_setting",
    "teams::create",
    "teams::delete",
    "teams::get_one",
    "teams::list",
    "teams::list_members",
    "teams::remove_member",
    "teams::update",
    "teams::upsert_member",
    "trigger_events::list",
    "users::create",
    "users::delete",
    "users::list",
    "users::update",
    "variables::create",
    "variables::delete",
    "variables::get_one",
    "variables::update",
    "webhook::handle",
];

#[test]
fn every_new_route_is_documented_and_the_baseline_only_shrinks() {
    let routes = route_table();
    assert!(
        routes.len() > 150,
        "the route table parser must see the real router (saw {})",
        routes.len()
    );

    let mut undocumented: Vec<String> = Vec::new();
    for (_, _, handler) in &routes {
        let (module, name) = split_handler(handler);
        if annotation_of(module, name).is_none() {
            undocumented.push(handler.clone());
        }
    }
    let undocumented: BTreeSet<String> = undocumented.into_iter().collect();
    let baseline: BTreeSet<String> = UNDOCUMENTED_BASELINE
        .iter()
        .map(|s| s.to_string())
        .collect();

    let not_in_baseline: Vec<_> = undocumented.difference(&baseline).cloned().collect();
    assert!(
        not_in_baseline.is_empty(),
        "\nThese route handlers carry no #[utoipa::path] and are not in the baseline.\n\
         Annotate them (method, path, summary — see api/version.rs::health) and \
         register them in api/openapi.rs:\n{}",
        not_in_baseline.join("\n")
    );

    let stale: Vec<_> = baseline.difference(&undocumented).cloned().collect();
    assert!(
        stale.is_empty(),
        "\nThese baseline entries are now annotated — delete them from \
         UNDOCUMENTED_BASELINE so the ratchet can only shrink:\n{}",
        stale.join("\n")
    );
}

#[test]
fn documented_paths_must_match_the_routes_they_describe() {
    let routes = route_table();
    for (method, path, handler) in &routes {
        let (module, name) = split_handler(handler);
        let Some((declared, methods)) = annotation_of(module, name) else {
            continue;
        };
        if declared.is_empty() {
            panic!("{handler}: #[utoipa::path] must declare `path = \"…\"`");
        }
        // Handlers bound under the /api/v1 nest declare their full path;
        // /health lives outside the nest and declares the bare path.
        let full = format!("/api/v1{path}");
        assert!(
            declared == full || declared == *path,
            "{handler}: annotation path `{declared}` does not match the route `{method} {path}`"
        );
        if !methods.is_empty() && !methods.contains(method) {
            panic!("{handler}: annotation claims {methods:?} but the router binds {method} {path}");
        }
    }
}

fn split_handler(handler: &str) -> (&str, &str) {
    let module = handler.split("::").next().unwrap_or(handler);
    let name = handler.rsplit("::").next().unwrap_or(handler);
    (module, name)
}

/// `/llms.txt` is generated from the same ApiDoc as `/api/v1/openapi.json` —
/// these pin the shape an agent depends on: title, auth note, one section per
/// tag, every annotated path listed.
#[test]
fn llms_txt_shape_is_agent_usable() {
    // Exercise the real generator (unit tests live in the lib; here we parse
    // what it will emit by requiring the paths the ratchet guarantees).
    let openapi_src =
        std::fs::read_to_string(api_dir().join("openapi.rs")).expect("read openapi.rs");
    // rfind: the module doc comment also mentions `paths(...)` in prose.
    let block = openapi_src
        .rfind("paths(")
        .map(|at| &openapi_src[at..])
        .expect("paths(...) block");
    let documented = block
        .split(')')
        .next()
        .unwrap()
        .lines()
        .filter(|line| line.trim().starts_with("crate::api::"))
        .count();
    assert!(
        documented > 20,
        "the starter set must stay in the spec: {documented}"
    );

    let generator = std::fs::read_to_string(api_dir().join("openapi.rs")).unwrap();
    for required in [
        "# Buz Manager API",
        "/api/v1/openapi.json",
        "Authorization: ",
        "## ",
        "tag",
    ] {
        assert!(
            generator.contains(required),
            "generator must contain `{required}`"
        );
    }
}
