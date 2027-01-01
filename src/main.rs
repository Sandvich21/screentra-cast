mod api;
mod addon_pkg;
mod addon_pkg_host;
mod addon_runtime;
mod addons;
mod addon_capabilities;
mod auth;
mod backup_api;
mod backup_crypto;
mod backup_manifest;
mod records;
mod db_tls;
mod destinations;
mod display;
mod esign_bridge;
mod hall_pass;
mod adoption;
mod discovery;
mod fonts;
mod camera_rtsp;
mod layout_normalize;
mod show_on_trigger;
#[cfg(test)]
mod golden;
mod interactive_data;
mod github_update;
mod google_directory;
mod middleware;
mod scope;
mod layout_approvals;
mod models;
mod news;
mod observability;
mod oidc;
mod player_boot;
mod postgres;
mod advisory_lock;
mod pg_notify;
mod rate_limit;
mod schedule;
mod shutdown;
mod signing_key;
mod safe_archive;
mod screenshot;
mod media_catalog;
mod media_hash_migrate;
mod media_migrate;
mod storage;
mod state_store;
mod maintenance;
mod content_expiry;
mod emergency;
mod emergency_webhook;
mod emergency_cap;
mod emergency_page;
mod prefetch;
mod display_watchdog;
mod client_diagnostics;
mod client_updates;
mod checkin;
mod heartbeat_buffer;
mod cluster_hooks;
mod response_cache;
mod system;
mod version;
#[cfg(test)]
mod test_db;
mod printing;
mod page_templates;
mod widget_registry;
mod code_symbol;
mod line_shape;

use crate::api::{
    configured_repository_backend, router, ClientRepository, RuntimeState,
};
use std::io::Read;

const MAX_HOSTNAME_BYTES: usize = 4096;

fn parse_listen_addr(value: &str) -> Result<std::net::SocketAddr, String> {
    value
        .parse()
        .map_err(|error| format!("invalid SIGNAGE_LISTEN_ADDR: {error}"))
}

fn self_signed_certificate_names() -> Vec<String> {
    vec!["localhost".to_string(), "signage-server".to_string()]
}

fn ensure_data_dir(path: &std::path::Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|error| format!("failed to create data directory: {error}"))
}

fn validate_tls_env_pair(cert: Option<&str>, key: Option<&str>) -> Result<(), String> {
    let cert_set = cert.is_some();
    let key_set = key.is_some();
    if cert_set != key_set {
        return Err("SIGNAGE_TLS_CERT and SIGNAGE_TLS_KEY must be set together".to_string());
    }
    Ok(())
}

async fn load_tls_config_from_files(
    cert_path: &str,
    key_path: &str,
) -> Result<axum_server::tls_rustls::RustlsConfig, String> {
    axum_server::tls_rustls::RustlsConfig::from_pem_file(cert_path, key_path)
        .await
        .map_err(|error| format!("failed to load TLS cert/key files: {error}"))
}

fn read_bounded_hostname() -> Result<String, std::io::Error> {
    let file = std::fs::File::open("/etc/hostname")?;
    let mut bytes = Vec::new();
    file.take((MAX_HOSTNAME_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_HOSTNAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "hostname exceeds the configured limit",
        ));
    }
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

#[cfg(test)]
pub(crate) static PROCESS_ENV_TEST_LOCK: std::sync::OnceLock<std::sync::Mutex<()>> =
    std::sync::OnceLock::new();

#[tokio::main]
async fn main() {
    crate::version::mark_process_start();
    // rustls 0.23+ requires a process-level crypto provider. We use aws-lc-rs (ring is deprecated in rustls and has no post-quantum key exchange).
    // Both reqwest (rustls-tls) and our direct axum-server dep share this
    // installation, so we set it once at startup.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // Lightweight CLI probe used by the Version Manager update importer to
    // validate an uploaded replacement binary before swapping it into place.
    if std::env::args().any(|arg| arg == "--version" || arg == "-V") {
        println!(
            "{} {} commit={} build_time={}",
            crate::version::PKG_NAME,
            crate::version::VERSION,
            crate::version::GIT_COMMIT,
            crate::version::BUILD_TIME
        );
        return;
    }

    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == "--migrate-media-root") {
        let dry_run = args.iter().any(|arg| arg == "--dry-run");
        let reverse = args.iter().any(|arg| arg == "--reverse");
        match crate::media_migrate::run_cli(dry_run, reverse) {
            Ok(report) => {
                print!("{report}");
                if report.has_conflicts() {
                    std::process::exit(1);
                }
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(index) = args.iter().position(|arg| arg == "--backup-create") {
        let destination = args.get(index + 1).cloned().unwrap_or_else(|| {
            eprintln!("--backup-create requires an output directory");
            std::process::exit(2);
        });
        match crate::backup_api::run_cli_backup_create(std::path::Path::new(&destination)).await {
            Ok(path) => println!("{path}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if let Some(index) = args.iter().position(|arg| arg == "--backup-restore") {
        let archive = args.get(index + 1).cloned().unwrap_or_else(|| {
            eprintln!("--backup-restore requires a backup archive path");
            std::process::exit(2);
        });
        let dry_run = args.iter().any(|arg| arg == "--dry-run");
        match crate::backup_api::run_cli_backup_restore(std::path::Path::new(&archive), dry_run).await
        {
            Ok(report) => print!("{report}"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|arg| arg == "--migrate-media-hashes") {
        let dry_run = args.iter().any(|arg| arg == "--dry-run");
        let reverse = args.iter().any(|arg| arg == "--reverse");
        match crate::media_hash_migrate::run_cli(dry_run, reverse).await {
            Ok(report) => {
                print!("{report}");
                if report.has_dangling() {
                    std::process::exit(1);
                }
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if args.iter().any(|arg| arg == "--rotate-signing-key") {
        // Run as the service user (it must own the key file), then restart the service.
        match crate::signing_key::rotate() {
            Ok(path) => println!(
                "new token-signing key written to {}; the old key stays valid for SIGNAGE_LEGACY_TOKEN_GRACE_HOURS. Restart the service to use it.",
                path.display()
            ),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }
    if let Some(index) = args.iter().position(|arg| arg == "--build-update-bundle") {
        let destination = args.get(index + 1).cloned().unwrap_or_else(|| {
            eprintln!("--build-update-bundle requires an output path");
            std::process::exit(2);
        });
        match crate::version::export_update_bundle(std::path::Path::new(&destination)) {
            Ok(manifest) => {
                println!("{}", serde_json::to_string_pretty(&manifest).unwrap_or_default());
            }
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-schema") {
        match crate::postgres::apply_initial_schema().await {
            Ok(()) => println!("PostgreSQL schema applied"),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-auth-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.auth_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL authentication repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-client-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_registration_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client registration repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-assignment-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_assignment_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client assignment repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-virtual-client-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.virtual_client_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL virtual-client repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-session-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.session_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL session repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-stale-client-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.stale_client_count_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL stale-client repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-maintenance-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.maintenance_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL maintenance repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-controls-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_controls_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client controls repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-command-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_command_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client command repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-scene-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.scene_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL scene repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-display-list-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_display_listing_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client display listing repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-history-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_history_lifecycle_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client history repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-admin-users-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.client_admin_users_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL client admin-user repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-display-control-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.display_control_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL display control repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-registered-clients-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.registered_clients_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL registered-clients repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-news-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.news_feed_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL news-feed repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-layout-folder-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.layout_folder_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL layout-folder repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-layout-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.layout_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL layout repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-layout-set-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.layout_set_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL layout-set repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-widget-preset-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.widget_preset_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL widget-preset repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-overrides-templates-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.display_override_template_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL display-override/template repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-schedule-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.schedule_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL schedule repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-submission-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.interactive_submission_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL interactive-submission repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-refresh-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.refresh_epoch_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL refresh-epoch repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-table-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.table_admin_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL interactive data table probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-users-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.user_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL users repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-display-state-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.display_assignment_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL display-state repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    if std::env::args().any(|arg| arg == "--postgres-backup-smoke") {
        match crate::postgres::PostgresStore::connect().await {
            Ok(store) => match store.backup_round_trip_probe().await {
                Ok(()) => println!("PostgreSQL backup repository probe passed"),
                Err(error) => {
                    eprintln!("{error}");
                    std::process::exit(1);
                }
            },
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(1);
            }
        }
        return;
    }

    let data_dir = crate::storage::signage_data_dir();
    ensure_data_dir(&data_dir).unwrap_or_else(|error| {
        eprintln!("FATAL: failed to create data directory: {error}");
        std::process::exit(1);
    });
    if let Err(error) = crate::media_migrate::ensure_media_roots(&data_dir) {
        eprintln!("FATAL: failed to create media directories: {error}");
        std::process::exit(1);
    }
    if let Err(error) = crate::media_migrate::migrate_at_startup() {
        eprintln!("FATAL: media root migration failed: {error}");
        std::process::exit(1);
    }

    // Purge trash files older than 14 days on startup
    {
        const MAX_TRASH_PURGE_ENTRIES: usize = 10_000;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let cutoff_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
            .saturating_sub(14 * 24 * 3600);
        let cutoff = UNIX_EPOCH + Duration::from_secs(cutoff_secs);
        let _ = crate::storage::default_storage().purge_trash_older_than(cutoff, MAX_TRASH_PURGE_ENTRIES);
    }

    if let Err(error) = configured_repository_backend() {
        eprintln!("FATAL: {error}");
        std::process::exit(1);
    }
    let runtime_state = RuntimeState::from_env().await.unwrap_or_else(|error| {
        eprintln!("FATAL: failed to initialize repository backend: {error}");
        std::process::exit(1);
    });
    crate::media_hash_migrate::note_startup_hash_state(
        &runtime_state.postgres_store(),
    )
    .await;
    if let Err(error) = crate::state_store::StateStore::new(runtime_state.postgres_store())
        .import_legacy_client_addon_status()
        .await
    {
        eprintln!("FATAL: client addon status import failed: {error}");
        std::process::exit(1);
    }
    if let Err(error) = crate::maintenance::load_from_store(
        &crate::state_store::StateStore::new(runtime_state.postgres_store()),
    )
    .await
    {
        eprintln!("FATAL: failed to load read-only maintenance state: {error}");
        std::process::exit(1);
    }
    let _ = crate::checkin::refresh_from_store(&crate::state_store::StateStore::new(
        runtime_state.postgres_store(),
    ))
    .await;
    crate::heartbeat_buffer::init(runtime_state.postgres_store());
    crate::heartbeat_buffer::spawn_flush_loop();
    if let Err(error) = crate::client_updates::seed_served_client_release(&runtime_state.client_repository()).await {
        log::warn!("served client release seed skipped: {error}");
    }
    // No paid cluster add-on ships in this release. Register the no-op
    // implementation so check-in and maintenance stay on the default path.
    // A future compiled-in add-on (esign-bridge pattern) replaces this.
    if crate::cluster_hooks::register_cluster_hooks(crate::cluster_hooks::cluster_hooks()).is_err() {
        log::warn!("cluster hooks were already registered");
    }
    crate::maintenance::spawn_backup_quiesce_poller();
    {
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(14)).to_rfc3339();
        let _ = crate::media_catalog::purge_catalog_trash_older_than(
            &runtime_state.postgres_store(),
            &cutoff,
        )
        .await;
    }
    crate::screenshot::init(256 * 1024 * 1024);

    match crate::addons::ensure_bundled_standard_addons() {
        Ok(addons) => log::info!(
            "Standard weather/traffic addons available: {}",
            addons.len()
        ),
        Err(error) => log::error!("Failed to install bundled standard addons: {error}"),
    }
    // Offline seeding of first-party v2 packages; a no-op unless
    // SCREENTRA_CAST_ADDON_SEED is switched off (on by default since Phase 3).
    crate::addon_pkg_host::startup(&runtime_state).await;
    // Phase 6: legacy `rtsp-stream` camera widgets become screentra.camera cameras (one-time, idempotent).
    crate::api::migrate_legacy_layouts(&runtime_state.client_repository()).await;
    // Starts the add-on runtime (on by default since Phase 3), its scheduler and, when opted in, the service supervisor.
    crate::advisory_lock::remember_database_url(runtime_state.postgres_store().database_url());
    crate::pg_notify::remember_database_url(runtime_state.postgres_store().database_url());
    crate::pg_notify::spawn(runtime_state.postgres_store().database_url());
    crate::addon_runtime::http::init_background();

    let scheduler_repository = runtime_state.client_repository();
    tokio::spawn(async move {
        crate::schedule::run_repository_scheduler(scheduler_repository).await;
    });

    // Sends layout entries that are waiting for a destination (a Google Sheet, mostly) and retries failures.
    crate::destinations::spawn_worker(runtime_state.client_repository());
    // E-sign bridge health: pings the paired e-sign server and drains waiting entries when it comes back (idle while off).
    crate::esign_bridge::spawn_monitor(runtime_state.client_repository());
    // Google Workspace directory: pulls the staff list for kiosk name lookup. Idle until an admin saves a key.
    crate::google_directory::spawn(runtime_state.client_repository());
    crate::emergency_cap::spawn_poller(runtime_state.client_repository());
    {
        let print_repo = runtime_state.client_repository();
        tokio::spawn(async move { crate::printing::spawn_ready(print_repo).await; });
    }

    // Background task: periodic maintenance. Every 15 minutes:
    // purge expired sessions and count stale clients. Both calls
    // are cheap no-ops when there's nothing to do, so the cost is
    // bounded. Cheap enough to skip clustering / leader election.
    let maintenance_repository = runtime_state.client_repository();
    let maintenance_auth = runtime_state.auth_repository();
    tokio::spawn(async move {
        crate::run_maintenance_loop(maintenance_repository, maintenance_auth).await;
    });

    let rollout_repository = runtime_state.client_repository();
    tokio::spawn(async move {
        crate::client_updates::run_rollout_loop(rollout_repository).await;
    });

    // Background task: opt-in GitHub release updater. It is disabled by
    // default and only applies signed stable release bundles when enabled in
    // the System page.
    let update_repository = runtime_state.client_repository();
    tokio::spawn(async move {
        crate::github_update::run_auto_update_loop(update_repository).await;
    });

    // Background task: pre-cache Google Font previews. One weight
    // (400) of every catalog family is downloaded to
    // $SIGNAGE_DATA_DIR/uploads/google-fonts-cache/ so the font picker can show
    // each family's real face in its preview. The loop is rate-
    // limited (~10 req/s) and self-throttles (only re-downloads
    // uncached families) so the cost on a steady-state system is
    // near zero.
    tokio::spawn(async move {
        crate::fonts::run_preview_cache_loop().await;
    });

    let state_for_3005 = runtime_state.clone();
    let shutdown_store = runtime_state.postgres_store();
    let discovered_clients = runtime_state.discovered_clients();
    let app_router = router(runtime_state);
    let addr_str = std::env::var("SIGNAGE_LISTEN_ADDR").unwrap_or_else(|_| "[::]:3000".to_string());
    let addr = parse_listen_addr(&addr_str).unwrap_or_else(|error| {
        eprintln!("FATAL: {error}");
        std::process::exit(2);
    });
    let tls_disabled = std::env::var("SIGNAGE_TLS").as_deref() == Ok("0");
    // During a client migration, keep the legacy main HTTP listener while
    // exposing HTTPS on the secondary listener. Fresh installs leave this
    // unset, so both listeners follow SIGNAGE_TLS and remain HTTPS.
    let secondary_tls = std::env::var("SIGNAGE_SECONDARY_TLS")
        .map(|value| value != "0")
        .unwrap_or(!tls_disabled);

    // Resolve TLS material in priority order:
    //   1. SIGNAGE_TLS_CERT / SIGNAGE_TLS_KEY env vars (explicit override)
    //   2. <install_dir>/certs/signage-server.crt + key (next to the binary)
    //   3. repo-relative ./certs/signage-server.crt (dev runs out of target/)
    //   4. fall through to rcgen self-signed (NOT recommended; browsers
    //      will reject it). CAs published under
    //      /install/screentra-cast-signage-ca.crt will fail to verify it.
    //
    // SEARCH_PATHS lists candidates to scan for `signage-server.crt` /
    // `.key`. The first hit wins. install_dir is computed from the
    // binary's own path so this works whether you run from
    // `target/release/` or a system install under /usr/local/bin.
    let tls_cert_path = std::env::var("SIGNAGE_TLS_CERT").ok();
    let tls_key_path = std::env::var("SIGNAGE_TLS_KEY").ok();
    validate_tls_env_pair(tls_cert_path.as_deref(), tls_key_path.as_deref()).unwrap_or_else(|error| {
        eprintln!("FATAL: {error}");
        std::process::exit(1);
    });

    let (default_cert, default_key) = default_tls_paths();
    let (tls_cert_path, tls_key_path) = match (tls_cert_path, tls_key_path) {
        (Some(c), Some(k)) => (Some(c), Some(k)),
        (None, None) => match (default_cert, default_key) {
            (Some(c), Some(k)) => {
                log::info!(
                    "Using bundled TLS cert from {} + {} (set SIGNAGE_TLS_CERT/KEY to override)",
                    c,
                    k
                );
                (Some(c), Some(k))
            }
            _ => (None, None),
        },
        _ => {
            eprintln!("FATAL: SIGNAGE_TLS_CERT and SIGNAGE_TLS_KEY must be set together");
            std::process::exit(1);
        }
    };

    let discovery_name = std::env::var("SCREENTRA_CAST_SERVER_NAME")
        .or_else(|_| read_bounded_hostname())
        .unwrap_or_else(|_| "Screentra Cast".to_string());
    let discovery_ca = crate::discovery::load_published_ca(tls_cert_path.as_deref());
    let discovery_port = addr.port();
    let discovery_tls = !tls_disabled;
    let adoption_ca = discovery_ca.clone();
    tokio::spawn(async move {
        if let Err(error) = crate::discovery::run_server(
            discovery_port,
            discovery_tls,
            discovery_name,
            discovery_ca,
            discovered_clients,
        )
        .await
        {
            log::warn!("LAN discovery listener stopped: {error}");
        }
    });

    // Use provided cert files if both are set, otherwise generate a
    // self-signed cert at startup. Connections are still encrypted; only
    // the browser trust flow changes (one-time "Not Secure" warning).
    let mut adoption_cert_pem = tls_cert_path
        .as_deref()
        .and_then(|path| std::fs::read_to_string(path).ok());
    let rustls_config = if let (Some(cert_path), Some(key_path)) = (&tls_cert_path, &tls_key_path) {
        log::info!(
            "Loading TLS cert from {} and key from {}",
            cert_path,
            key_path
        );
        load_tls_config_from_files(cert_path, key_path)
            .await
            .unwrap_or_else(|error| {
                eprintln!("FATAL: {error}");
                std::process::exit(1);
            })
    } else {
        log::warn!(
            "No TLS cert configured and no bundled cert found in any search path. \
             Generating an ephemeral self-signed cert at startup that browsers WILL \
             reject. To fix: place signage-server.crt + signage-server.key in \
             the binary's install dir, or set SIGNAGE_TLS_CERT/SIGNAGE_TLS_KEY."
        );
        let cert = match rcgen::generate_simple_self_signed(self_signed_certificate_names()) {
            Ok(cert) => cert,
            Err(error) => {
                eprintln!("FATAL: failed to generate self-signed cert: {error}");
                return;
            }
        };
        let cert_pem = cert.cert.pem();
        adoption_cert_pem = Some(cert_pem.clone());
        let cert_pem = cert_pem.into_bytes();
        let key_pem = cert.key_pair.serialize_pem().into_bytes();
        match axum_server::tls_rustls::RustlsConfig::from_pem(cert_pem, key_pem).await {
            Ok(config) => config,
            Err(error) => {
                eprintln!("FATAL: failed to build RustlsConfig from self-signed cert: {error}");
                return;
            }
        }
    };
    state_for_3005.configure_adoption(crate::adoption::AdoptionServerConfig {
        tls_enabled: !tls_disabled,
        web_port: addr.port(),
        hostname: read_bounded_hostname().unwrap_or_else(|_| "localhost".to_string()),
        cert_pem: adoption_cert_pem,
        ca_pem: adoption_ca,
        public_url: std::env::var("SIGNAGE_PUBLIC_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty()),
    });

    // Also serve on port 3005 (TLS terminator for direct browser access
    // and embedded webviews on player clients) - start in background
    let secondary_addr_str = std::env::var("SIGNAGE_SECONDARY_LISTEN_ADDR")
        .unwrap_or_else(|_| "[::]:3005".to_string());
    let addr_3005 = parse_listen_addr(&secondary_addr_str).unwrap_or_else(|error| {
        eprintln!("FATAL: {error}");
        std::process::exit(2);
    });
    // From here on SIGTERM/SIGINT drain the listeners instead of killing in-flight requests.
    shutdown::install_signal_handlers();
    let rustls_config_3005 = rustls_config.clone();
    let router_3005 = router(state_for_3005);
    if !secondary_tls {
        let listener_3005 = match tokio::net::TcpListener::bind(addr_3005).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("FATAL: failed to bind secondary server on {addr_3005}: {error}");
                return;
            }
        };
        tokio::spawn(async move {
            log::info!("Secondary HTTP server starting on :3005");
            if let Err(error) = axum::serve(listener_3005, router_3005.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .with_graceful_shutdown(shutdown::requested())
                .await
            {
                log::error!("Secondary HTTP server stopped: {error}");
            }
        });
    } else {
        tokio::spawn(async move {
            log::info!("Secondary HTTPS server starting on :3005");
            if let Err(error) = axum_server::bind_rustls(addr_3005, rustls_config_3005)
                .handle(shutdown::axum_server_handle())
                .serve(router_3005.into_make_service_with_connect_info::<std::net::SocketAddr>())
                .await
            {
                log::error!("Secondary HTTPS server stopped: {error}");
            }
        });
    }

    // Main server (port 3000) - this blocks
    if tls_disabled {
        log::info!(
            "SIGNAGE_TLS=0 -> starting PLAIN HTTP on {} (dual-stack IPv4+IPv6)",
            addr
        );
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("FATAL: failed to bind HTTP server on {addr}: {error}");
                return;
            }
        };
        if let Err(error) = axum::serve(listener, app_router.into_make_service_with_connect_info::<std::net::SocketAddr>())
            .with_graceful_shutdown(shutdown::requested())
            .await
        {
            eprintln!("FATAL: HTTP server stopped: {error}");
        }
    } else {
        let tls_mode = if tls_cert_path.is_some() && tls_key_path.is_some() {
            "configured certificate"
        } else {
            "ephemeral self-signed certificate"
        };
        log::info!(
            "Web server starting on https://{} (dual-stack IPv4+IPv6, {})",
            addr,
            tls_mode
        );
        if let Err(error) = axum_server::bind_rustls(addr, rustls_config)
            .handle(shutdown::axum_server_handle())
            .serve(app_router.clone().into_make_service_with_connect_info::<std::net::SocketAddr>())
            .await
        {
            eprintln!("FATAL: HTTPS server stopped: {error}");
        }
    }
    if shutdown::is_requested() {
        if let Err(error) = crate::heartbeat_buffer::flush_all(&shutdown_store).await {
            log::warn!("heartbeat flush during shutdown drain failed: {error}");
        }
        let code = shutdown::exit_code_requested();
        log::info!("listeners drained; exiting with status {code}");
        std::process::exit(code);
    }
}

/// Search well-known locations for `signage-server.crt` and
/// `signage-server.key`. Returns `(cert, key)` for the first hit where
/// both files exist. Search anchors (in order):
///   1. `<binary_dir>/certs/`        -- binary's own dir (system installs)
///   2. `<binary_dir>/../certs/`     -- one level up (cargo target/release/...)
///   3. `<binary_dir>/../../certs/`  -- two levels up (cargo target/release/...)
///   4. `<cwd>/certs/`               -- cwd relative (env-variable independent)
fn default_tls_paths() -> (Option<String>, Option<String>) {
    let cert_name = "signage-server.crt";
    let key_name = "signage-server.key";

    let mut anchors: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            anchors.push(dir.join("certs"));
            if let Some(parent) = dir.parent() {
                anchors.push(parent.join("certs"));
                if let Some(grand) = parent.parent() {
                    anchors.push(grand.join("certs"));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        anchors.push(cwd.join("certs"));
    }
    // de-dup, preserve order
    let mut seen = std::collections::HashSet::new();
    anchors.retain(|p| seen.insert(p.clone()));

    for dir in anchors {
        let c = dir.join(cert_name);
        let k = dir.join(key_name);
        if c.exists() && k.exists() {
            return (
                Some(c.to_string_lossy().into_owned()),
                Some(k.to_string_lossy().into_owned()),
            );
        }
    }
    (None, None)
}

async fn refresh_repository_news_feeds(
    repository: &ClientRepository,
    max_age_secs: i64,
) -> Result<usize, String> {
    let feeds = repository.list_news_feeds().await?;
    let now = chrono::Utc::now();
    let mut updated = 0;
    for feed in feeds {
        let stale = chrono::DateTime::parse_from_rfc3339(&feed.last_fetched_at)
            .map(|timestamp| {
                now.signed_duration_since(timestamp.with_timezone(&chrono::Utc))
                    .num_seconds()
                    >= max_age_secs
            })
            .unwrap_or(true);
        if !stale {
            continue;
        }

        let feed_for_fetch = feed.clone();
        let result = tokio::task::spawn_blocking(move || {
            let client = reqwest::blocking::Client::builder()
                .user_agent("Screentra Cast/1.0 (news-ticker; +https://github.com/ripley-kiosk)")
                .timeout(std::time::Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| format!("news http client: {error}"))?;
            crate::news::fetch_one_update_with_client(&client, &feed_for_fetch)
        })
        .await
        .map_err(|error| format!("news refresh task failed: {error}"))?;

        match result {
            Ok(update) => {
                if !update.not_modified {
                    repository
                        .upsert_news_feed(
                            &feed.url,
                            &update.title,
                            &update.headlines_json,
                            update.new_etag.as_deref(),
                            update.new_last_modified.as_deref(),
                        )
                        .await?;
                    updated += 1;
                }
                repository
                    .mark_news_feed_fetched(&feed.url, &now.to_rfc3339())
                    .await?;
            }
            Err(error) => {
                log::warn!("Maintenance: news refresh {} failed: {error}", feed.url);
                repository.record_news_feed_error(&feed.url, &error).await?;
            }
        }
    }
    Ok(updated)
}

/// Background maintenance loop. Runs forever; never returns.
/// Currently:
///   * Purge expired sessions every 15 minutes.
///   * Count stale clients every 15 minutes (for the /api/system/health
///     endpoint to surface a "stale_clients" count).
/// Both operations are O(N) over small tables and complete in well
/// under a millisecond on the live DB. A session advisory lock keeps
/// at most one node in a shared-database cluster running the tick.
pub(crate) async fn run_maintenance_loop(
    repository: crate::api::ClientRepository,
    auth_repository: crate::auth::AuthRepository,
) {
    // 15 minutes. Cheap to make longer; this is a sane balance
    // between "stale data on the API" and "DB chatter".
    let mut interval = tokio::time::interval(std::time::Duration::from_secs(15 * 60));
    // Track the last time we refreshed news feeds. The fetch happens
    // every 5 minutes; we use a wall-clock check inside the loop so
    // the first refresh fires 5 minutes after startup (not 15).
    let mut last_news_refresh: std::time::Instant = std::time::Instant::now();

    loop {
        interval.tick().await;
        if crate::maintenance::writes_paused() {
            log::debug!("Maintenance: skipping write tick while read-only maintenance is on");
            continue;
        }
        let Some(()) = crate::advisory_lock::try_with_job_lock_for_repo(
            &repository,
            crate::advisory_lock::JOB_MAINTENANCE,
            || async {
                match auth_repository.purge_expired_sessions().await {
                    Ok(n) if n > 0 => log::info!("Maintenance: purged {n} expired sessions"),
                    Ok(_) => {}
                    Err(e) => log::warn!("Maintenance: purge_expired_sessions failed: {e}"),
                }
                // Count stale clients (no heartbeat in the last 5 minutes).
                // We don't write anything here - the API just reads the count.
                match repository
                    .count_stale_clients(crate::checkin::stale_threshold_secs())
                    .await
                {
                    Ok(n) => log::debug!("Maintenance: {n} clients have last_seen > 5m ago"),
                    Err(e) => log::warn!("Maintenance: count_stale_clients failed: {e}"),
                }
                match crate::interactive_data::purge_expired_tables(&repository).await {
                    Ok(n) if n > 0 => log::info!("Maintenance: permanently removed {n} data tables past the 30-day deletion window"),
                    Ok(_) => {}
                    Err(e) => log::warn!("Maintenance: purge_expired_tables failed: {e}"),
                }
                match crate::interactive_data::reporting::prune_expired_events(&repository).await {
                    Ok(n) if n > 0 => log::info!("Maintenance: pruned {n} expired data reporting events"),
                    Ok(_) => {}
                    Err(e) => log::warn!("Maintenance: prune_expired_events failed: {e}"),
                }
                match crate::printing::cleanup(&repository).await {
                    Ok((images, history)) if images > 0 || history > 0 => {
                        log::info!("Maintenance: removed {images} print documents and {history} expired print jobs");
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("Maintenance: print cleanup failed: {e}"),
                }
                // Refresh news feeds every 5 minutes. The fetch is HTTP and can
                // be slow, so we run it on a blocking task so the rest of the
                // maintenance loop (and the rest of the server) keeps making
                // progress.
                if last_news_refresh.elapsed() >= std::time::Duration::from_secs(5 * 60) {
                    last_news_refresh = std::time::Instant::now();
                    match refresh_repository_news_feeds(&repository, 5 * 60).await {
                        Ok(n) if n > 0 => log::info!("Maintenance: refreshed {n} news feeds"),
                        Ok(_) => log::debug!("Maintenance: no news feeds needed refresh"),
                        Err(e) => log::warn!("Maintenance: news refresh failed: {e}"),
                    }
                }
            },
        )
        .await
        else {
            continue;
        };
    }
}

#[cfg(test)]
mod startup_tests {
    use super::parse_listen_addr;

    #[test]
    fn generated_certificate_names_do_not_include_deployment_addresses() {
        let names = super::self_signed_certificate_names();
        assert_eq!(names, vec!["localhost".to_string(), "signage-server".to_string()]);
    }

    #[test]
    fn invalid_listen_addr_is_rejected_without_panicking() {
        assert!(std::panic::catch_unwind(|| parse_listen_addr("not-a-socket")).is_ok());
    }

    #[test]
    fn invalid_data_dir_returns_an_error_without_panicking() {
        let result = std::panic::catch_unwind(|| {
            super::ensure_data_dir(std::path::Path::new("/dev/null/screentra-data"))
        });
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }

    #[test]
    fn valid_tls_environment_pairs_are_accepted() {
        assert!(super::validate_tls_env_pair(None, None).is_ok());
        assert!(super::validate_tls_env_pair(Some("cert.pem"), Some("key.pem")).is_ok());
    }

    #[test]
    fn mismatched_tls_environment_returns_an_error_without_panicking() {
        let result = std::panic::catch_unwind(|| {
            super::validate_tls_env_pair(Some("cert.pem"), None)
        });
        assert!(result.is_ok());
        assert!(result.unwrap().is_err());
    }

    #[tokio::test]
    async fn invalid_tls_files_return_an_error_without_panicking() {
        let result = super::load_tls_config_from_files("/dev/null", "/dev/null").await;
        assert!(result.is_err());
    }
}

