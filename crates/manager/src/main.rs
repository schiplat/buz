use clap::Parser;
use manager::cli::{
    gen_runner_token, plugin_validate, print_completions, Cli, Command, PipelineCommand,
};

use axum::{routing::get, Router};
use std::net::SocketAddr;
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use manager::{api, config, db, frontend, pipeline_plan, rbac, services};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Version) => {
            println!("{}", shared::version::MANAGER_LONG_VERSION);
            return Ok(());
        }
        Some(Command::GenRunnerToken {
            name,
            labels,
            token,
        }) => {
            return gen_runner_token(&cli.config, &name, labels.as_deref(), &token).await;
        }
        Some(Command::PluginValidate { paths }) => {
            return plugin_validate(&paths);
        }
        Some(Command::ScanDeprecated) => {
            return services::deprecated_scan::run(&cli.config).await;
        }
        Some(Command::CheckData) => {
            return services::consistency_scan::run(&cli.config).await;
        }
        Some(Command::SeedSample) => {
            let config = config::load(Some(&cli.config))?;
            let db = db::init(&config).await?;
            if let Some(sqlite) = db.as_sqlite() {
                db::run_migrations(sqlite, &config.auth.jwt_secret).await?;
            }
            db::seed_default_rows(&db).await?;
            rbac::bootstrap(&db).await?;
            let outcome = services::sample_pipeline::seed_forced(&db, &config).await?;
            println!("sample pipeline: {}", outcome.as_str());
            return Ok(());
        }
        Some(Command::MigrateSqliteToPg {
            sqlite_path,
            pg_url,
            apply,
        }) => {
            #[cfg(feature = "postgres")]
            {
                let config = config::load(Some(&cli.config))?;
                return db::migrate_sqlite_to_pg::run(
                    &config,
                    sqlite_path.as_deref(),
                    &pg_url,
                    apply,
                )
                .await;
            }
            #[cfg(not(feature = "postgres"))]
            {
                let _ = (&sqlite_path, &pg_url, &apply);
                anyhow::bail!(
                    "migrate-sqlite-to-pg needs a binary built with --features postgres; \
                     the default build cannot speak Postgres"
                );
            }
        }
        Some(Command::Completions { shell }) => {
            return print_completions(shell);
        }
        Some(Command::Pipeline {
            command:
                PipelineCommand::Plan {
                    pipeline,
                    plugin_index,
                    reviews,
                    require_reviewed,
                    offline,
                },
        }) => {
            return pipeline_plan::run(
                &pipeline,
                &plugin_index,
                reviews.as_deref(),
                require_reviewed,
                offline,
            )
            .await;
        }
        Some(Command::Pipeline {
            command: PipelineCommand::Export { dir },
        }) => {
            let config = config::load(Some(&cli.config))?;
            let db = db::init(&config).await?;
            if let Some(sqlite) = db.as_sqlite() {
                db::run_migrations(sqlite, &config.auth.jwt_secret).await?;
            }
            let report = services::definition_transfer::export_definitions(&db, &dir).await?;
            let stdout = std::io::stdout();
            services::definition_transfer::print_export(&report, &mut stdout.lock())?;
            return Ok(());
        }
        Some(Command::Pipeline {
            command: PipelineCommand::Import { dir, dry_run },
        }) => {
            let config = config::load(Some(&cli.config))?;
            let db = db::init(&config).await?;
            if let Some(sqlite) = db.as_sqlite() {
                db::run_migrations(sqlite, &config.auth.jwt_secret).await?;
            }
            let step_index_dir = services::plugin_resolver::effective_local_dir(
                &config.storage.data_dir,
                &config.plugin_index.local_dir,
            )?;
            let sync_timeout_secs = services::platform_settings::effective(
                &db,
                services::platform_settings::KEY_PLUGIN_SYNC_TIMEOUT,
                &config.plugin_index.sync_timeout_seconds.to_string(),
            )
            .await
            .parse()
            .unwrap_or(services::platform_settings::DEFAULT_STEP_SYNC_TIMEOUT_SECS);
            let report = services::definition_transfer::import_definitions(
                &db,
                &dir,
                &step_index_dir,
                sync_timeout_secs,
                dry_run,
            )
            .await?;
            let stdout = std::io::stdout();
            services::definition_transfer::print_import(&report, &mut stdout.lock())?;
            if !report.failed.is_empty() {
                anyhow::bail!("{} definition(s) failed to import", report.failed.len());
            }
            return Ok(());
        }
        None => {}
    }

    let config = config::load(Some(&cli.config))?;
    // Cluster gate before anything touches storage: a multi-instance config on
    // SQLite, or a backend this build does not carry, must stop the process.
    db::validate_cluster_mode(config.cluster.mode, &config.database)?;
    // Single-instance lock, held for the process lifetime: a systemd restart
    // stacked on the old process, or a hand-started second Manager, stops here.
    // SQLite uses the file sidecar; Postgres takes a session advisory lock
    // right after the pool exists (below).
    let _instance_lock = db::acquire_instance_lock(&config.database)?;
    let _log_guard = shared::logging::init("buz_manager", &config.logging);

    let db = db::init(&config).await?;
    // Postgres single-instance gate: a session advisory lock on a dedicated
    // connection, held for the process lifetime like the SQLite flock above.
    let _pg_instance_lock =
        if config.database.storage_kind() == Ok(manager::config::StorageKind::Postgres) {
            Some(db::acquire_pg_instance_lock(&db).await?)
        } else {
            None
        };
    if let Some(sqlite) = db.as_sqlite() {
        db::run_migrations(sqlite, &config.auth.jwt_secret).await?;
    }
    // The SQLite migration chain carries these defaults; Postgres applies a
    // schema-only baseline, so seed them here for both backends (idempotent).
    db::seed_default_rows(&db).await?;
    rbac::bootstrap(&db).await?;
    // Encryption key ring: unwrap the data keys under the configured master
    // key (bootstrapping the first key on a fresh install), then report any
    // pre-envelope data this build does not load — the startup never fails on
    // it, but the operator must see it.
    let keyring = std::sync::Arc::new(manager::crypto::KeyRing::new(db.clone(), &config)?);
    keyring.load().await.map_err(anyhow::Error::msg)?;
    let crypto_status = manager::crypto::status::status(&db, &keyring).await?;
    tracing::info!(
        algorithm = crypto_status.algorithm.id(),
        key_id = %crypto_status.active_key_id,
        kek_source = %crypto_status.kek_source,
        "encryption at rest"
    );
    if crypto_status.kek_source == manager::crypto::KekSource::JwtSecretFallback {
        tracing::info!(
            "no [crypto] master_key configured — data keys are wrapped with a \
             jwt_secret-derived key; set crypto.master_key or BUZ_MASTER_KEY (docs: encryption at rest)"
        );
    }
    manager::crypto::status::log_unreadable(&crypto_status.unreadable);
    if let Ok(report) = manager::store::consistency::check(&db).await {
        if !report.is_clean() {
            tracing::warn!(
                ?report,
                "team-binding consistency issues found — run `buz-manager check-data` for details"
            );
        }
    }
    // Fresh installs get one editable sample pipeline. Existing installs are
    // marked as skipped; a failure must not block startup.
    match services::sample_pipeline::seed_if_fresh(&db, &config).await {
        Ok(outcome) => tracing::info!(outcome = outcome.as_str(), "sample pipeline"),
        Err(error) => tracing::warn!(error = %error, "sample pipeline seeding failed"),
    }
    api::runners::ensure_standalone_auto_approve(&db, &config).await?;
    api::version::mark_started();

    // Control-plane identity: env-pinned (BUZ_MANAGER_INSTANCE_ID) or generated
    // once and persisted in manager_meta. Reported via /api/v1/meta, /health,
    // and the X-Buz-Manager-Instance response header.
    let manager_instance_id = db::ensure_manager_instance_id(&db).await?;
    api::version::set_instance_id(manager_instance_id.clone());
    tracing::info!(manager_instance_id = %manager_instance_id, "manager identity resolved");

    tracing::info!(
        host = %config.server.host,
        port = config.server.port,
        "{} starting",
        shared::version::long_version("manager"),
    );

    // Plugin-index settings for `uses:` resolution (index dir + review gate).
    // Admin-edited overrides in platform_settings take precedence over
    // manager.toml and are re-applied at runtime by the settings API.
    let settings_overrides = services::platform_settings::fetch_overrides(&db).await;
    let require_reviewed = settings_overrides
        .get(services::platform_settings::KEY_PLUGIN_REVIEW_REQUIRED)
        .and_then(|v| v.parse::<bool>().ok())
        .unwrap_or(config.plugin_index.require_reviewed);
    let local_dir_override = settings_overrides
        .get(services::platform_settings::KEY_PLUGIN_INDEX_LOCAL_DIR)
        .cloned();
    std::fs::create_dir_all(&config.storage.data_dir).ok();

    // One-time layout migration: the local plugin directory default was
    // relocated from `<yaml_scan_dir>/steps` (original) to the data root
    // (v1.10.3+). Rename an existing legacy directory so existing
    // deployments keep resolving their templates.
    {
        let data_root = std::path::Path::new(&config.storage.data_dir);
        let target = data_root.join("plugins");
        let mut legacy: Option<std::path::PathBuf> = None;
        for candidate in [
            std::path::Path::new(&config.pipeline.yaml_scan_dir).join("steps"),
            std::path::Path::new(&config.pipeline.yaml_scan_dir).join("plugins"),
        ] {
            // Relative scan roots resolve against the manager working dir.
            let candidate = if candidate.is_absolute() {
                candidate
            } else {
                std::env::current_dir().unwrap_or_default().join(candidate)
            };
            if candidate.is_dir() {
                legacy = Some(candidate);
                break;
            }
        }
        if let Some(legacy) = legacy {
            std::fs::create_dir_all(data_root).ok();
            if !target.exists() {
                match std::fs::rename(&legacy, &target) {
                    Ok(()) => tracing::info!(
                        from = %legacy.display(),
                        to = %target.display(),
                        "migrated legacy local plugin directory into the data root"
                    ),
                    Err(e) => tracing::warn!(
                        from = %legacy.display(),
                        to = %target.display(),
                        error = %e,
                        "could not migrate the legacy local plugin directory — resolve manually"
                    ),
                }
            }
        }
    }

    let sync_timeout_secs = settings_overrides
        .get(services::platform_settings::KEY_PLUGIN_SYNC_TIMEOUT)
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(config.plugin_index.sync_timeout_seconds);
    let reviewed_manifest_override = settings_overrides
        .get(services::platform_settings::KEY_PLUGIN_REVIEWED_MANIFEST)
        .cloned();
    // Empty config value → the reviews.json beside the plugin directory
    // (data root): a buz-plugins clone in the data volume provides both.
    let reviewed_manifest = services::plugin_resolver::effective_reviewed_manifest(
        &config.storage.data_dir,
        &config.plugin_index.reviewed_manifest,
        reviewed_manifest_override.as_deref(),
    )
    .to_string_lossy()
    .into_owned();
    tracing::info!(
        require_signed_index = config.plugin_index.require_signed_index,
        public_key_configured = !config.plugin_index.index_public_key.is_empty(),
        "index signature defaults (manager.toml; the dashboard can override)"
    );
    services::plugin_resolver::init_signature_defaults(
        config.plugin_index.require_signed_index,
        config.plugin_index.index_public_key.clone(),
    );
    services::plugin_resolver::init(services::plugin_resolver::PluginIndexSettings {
        reviewed_manifest: reviewed_manifest.clone(),
        require_reviewed,
    });
    if require_reviewed != config.plugin_index.require_reviewed
        || local_dir_override.is_some()
        || reviewed_manifest_override.is_some()
    {
        services::plugin_resolver::apply_runtime_overrides(
            Some(require_reviewed),
            local_dir_override,
            Some(reviewed_manifest),
        );
    }

    // Startup sync of plugin sources (design §6.8: startup + manual refresh;
    // no background timer by default). Failures are logged, never fatal.
    {
        let pool = db.clone();
        tokio::spawn(async move {
            let synced = services::plugin_pool::sync_all_enabled(
                &pool,
                &services::plugin_pool::http_client(sync_timeout_secs),
                shared::version::VERSION,
            )
            .await;
            if synced > 0 {
                tracing::info!(sources = synced, "plugin sources synced at startup");
            }
        });
    }
    // Review-gate posture: the gate is silent by default, so say so loudly at
    // boot — an operator who never configured a manifest must know unreviewed
    // templates resolve freely (dashboard repeats this as a banner).
    if config.plugin_index.reviewed_manifest.trim().is_empty() {
        tracing::warn!(
            "plugin review gate is NOT enabled: [plugin_index] reviewed_manifest is empty — \
             every `uses:` template resolves without review checks; production deployments \
             should set reviewed_manifest to a reviews.json and require_reviewed = true"
        );
    } else if !config.plugin_index.require_reviewed {
        tracing::info!(
            manifest = %config.plugin_index.reviewed_manifest,
            "plugin review gate is advisory-only (require_reviewed = false): unreviewed \
             templates resolve with a log warning instead of being rejected"
        );
    } else {
        tracing::info!(
            manifest = %config.plugin_index.reviewed_manifest,
            "plugin review gate is strict (require_reviewed = true): templates absent from \
             the reviewed manifest are rejected at resolution time"
        );
    }

    // Shared log broadcaster: cleanup needs the same instance the log upload
    // path writes into so expired debug chunks are dropped from memory too.
    let log_broadcast = manager::services::log_broadcast::LogBroadcaster::new();
    services::debug_log_cleanup::spawn_debug_log_cleanup(db.clone(), log_broadcast.clone());
    services::job_log_retention::spawn_job_log_retention(db.clone(), log_broadcast.clone());

    // The runner monitor announces orphaned-job failures through the same
    // notify/broadcast fan-out as the API paths — it needs the broadcaster
    // and the notify-channel inputs.
    services::runner_monitor::spawn_monitor(
        db.clone(),
        config.runner.clone(),
        keyring.clone(),
        config.server.public_base_url.clone(),
        log_broadcast.clone(),
    );

    // Definitions live in the database (`pipelines.yaml_source`). Rows created
    // before that change are backfilled once here; the legacy directory is
    // read-only input, never watched or written.
    services::definition_backfill::backfill_definitions(
        &db,
        &config.pipeline.yaml_scan_dir,
        &services::plugin_resolver::effective_local_dir(
            &config.storage.data_dir,
            &config.plugin_index.local_dir,
        )?,
        sync_timeout_secs,
    )
    .await;

    let cors = CorsLayer::new()
        // Origin stays permissive on purpose: auth is header-bearer only
        // (never cookies), so a foreign origin cannot ride a browser session,
        // and the API is legitimately consumed cross-origin by CI scripts and
        // internal tools; the shipped dashboard is same-origin (rust-embed).
        // Methods and headers are pinned to what the API actually accepts.
        .allow_origin(Any)
        .allow_methods([
            axum::http::Method::GET,
            axum::http::Method::POST,
            axum::http::Method::PUT,
            axum::http::Method::PATCH,
            axum::http::Method::DELETE,
            axum::http::Method::OPTIONS,
        ])
        .allow_headers([
            axum::http::header::AUTHORIZATION,
            axum::http::header::CONTENT_TYPE,
            axum::http::header::ACCEPT,
        ]);

    // OIDC sign-in runtime: resolved from the database row only. The legacy
    // `[auth.oidc]` file section is imported into the row once (and then
    // ignored). None when disabled or misconfigured (only SSO is disabled —
    // the server and local login keep working, see oidc-sso docs).
    let oidc = {
        api::oidc_settings::import_file_seed(
            &db,
            &config.auth.oidc,
            &config.server.public_base_url,
            &keyring,
        )
        .await;
        let row = manager::store::oidc_settings::get(&db)
            .await
            .inspect_err(|e| tracing::warn!(error = %e, "oidc settings unreadable — SSO stays off"))
            .ok()
            .flatten();
        match services::oidc::resolve_effective(
            row.as_ref(),
            &config.server.public_base_url,
            &keyring,
        )
        .await
        {
            Ok(effective) => services::oidc::OidcRuntime::build_effective(&effective)
                .await
                // build_effective logs the precise reason itself (config
                // shape, empty secret, discovery mismatch); startup keeps
                // serving local login with SSO off either way.
                .unwrap_or(None),
            Err(error) => {
                tracing::error!("oidc disabled — {error}");
                None
            }
        }
    };

    let app_state = manager::state::AppState {
        pool: db.clone(),
        config: config.clone(),
        log_broadcast,
        oidc: std::sync::Arc::new(tokio::sync::RwLock::new(oidc)),
        crypto: keyring.clone(),
    };

    services::cron_scheduler::spawn_scheduler(app_state.clone(), 30);
    services::github_fetch_scheduler::spawn_fetch_scheduler(app_state.clone(), 60);
    services::scheduler::start_scheduler(db.clone());

    // Every response announces the control plane that produced it, so a
    // Runner/sandboxd pointed at the wrong Manager is visible in a tcpdump.
    async fn add_instance_header(
        request: axum::extract::Request,
        next: axum::middleware::Next,
    ) -> axum::response::Response {
        let mut response = next.run(request).await;
        if let Some(id) = api::version::instance_id() {
            if let Ok(value) = axum::http::HeaderValue::from_str(id) {
                response
                    .headers_mut()
                    .insert("x-buz-manager-instance", value);
            }
        }
        response
    }

    let app = match cli
        .frontend
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(dir) => {
            tracing::info!(path = %dir, "serving UI from disk");
            Router::new()
                .route("/health", get(api::version::health))
                .route("/metrics", get(api::metrics::metrics))
                .route("/api/v1/openapi.json", get(api::openapi::openapi_json))
                .route("/llms.txt", get(api::openapi::llms_txt))
                .with_state(app_state.clone())
                .nest("/api/v1", api::router(app_state.clone()))
                .fallback_service(frontend::disk_fallback(dir))
                .layer(axum::middleware::from_fn(add_instance_header))
                .layer(tower_http::compression::CompressionLayer::new())
                .layer(TraceLayer::new_for_http())
                .layer(cors)
        }
        None => {
            // rust-embed reads `dashboard/dist` live from disk in debug builds
            // (no manager recompile after `npm run build`) but embeds at
            // compile time in release — say which one is serving, so a stale
            // UI is diagnosable from the startup log alone.
            if cfg!(debug_assertions) {
                tracing::info!(
                    files = frontend::embedded_file_count(),
                    "serving UI via rust-embed — debug build reads dashboard/dist live from disk; `npm run build` + browser refresh is enough"
                );
            } else {
                tracing::info!(
                    files = frontend::embedded_file_count(),
                    "serving UI embedded at compile time — release build; rebuild the manager after `npm run build` or set BUZ_FRONTEND_DIR"
                );
            }
            Router::new()
                .route("/health", get(api::version::health))
                .route("/metrics", get(api::metrics::metrics))
                .route("/api/v1/openapi.json", get(api::openapi::openapi_json))
                .route("/llms.txt", get(api::openapi::llms_txt))
                .with_state(app_state.clone())
                .nest("/api/v1", api::router(app_state.clone()))
                .fallback(frontend::embedded_handler)
                .layer(axum::middleware::from_fn(add_instance_header))
                .layer(tower_http::compression::CompressionLayer::new())
                .layer(TraceLayer::new_for_http())
                .layer(cors)
        }
    };

    let addr = format!("{}:{}", config.server.host, config.server.port);

    if config.server.tls_enabled() {
        use axum_server::tls_rustls::RustlsConfig;

        let tls_config = RustlsConfig::from_pem_file(
            config.server.tls_cert.as_ref().unwrap(),
            config.server.tls_key.as_ref().unwrap(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("failed to load TLS certificate: {e}"))?;

        tracing::info!(port = config.server.port, "Web UI https ready");
        axum_server::bind_rustls(addr.parse().unwrap(), tls_config)
            .serve(app.into_make_service_with_connect_info::<SocketAddr>())
            .await?;
    } else {
        let listener = tokio::net::TcpListener::bind(&addr).await?;
        tracing::info!(port = config.server.port, "Web UI http ready");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await?;
    }

    Ok(())
}
