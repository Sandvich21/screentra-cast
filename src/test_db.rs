//! Throwaway PostgreSQL databases for tests.
//!
//! Tests need `TEST_DATABASE_URL`: a connection string (libpq `key=value` form or a
//! `postgres://` URL) for a role that may `CREATE DATABASE`. `tools/test-postgres.sh` starts a
//! private cluster and sets it; CI can point it at a Postgres service instead.
//!
//! The first test migrates a template database once per test process; every call to
//! [`fresh_url`] then clones that template into a new, empty database, so tests run in parallel
//! without seeing each other's rows. The databases are not dropped (a test may still be using
//! its store when the test function returns); the throwaway cluster is deleted as a whole.

use std::sync::Arc;
use tokio::sync::OnceCell;
use tokio_postgres::NoTls;

static TEMPLATE: OnceCell<String> = OnceCell::const_new();

fn admin_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .expect("TEST_DATABASE_URL is not set: run the tests with tools/test-postgres.sh (or point TEST_DATABASE_URL at a Postgres server)")
}

/// `url` with its database name replaced by `name`.
pub(crate) fn with_dbname(url: &str, name: &str) -> String {
    let trimmed = url.trim();
    if trimmed.starts_with("postgres://") || trimmed.starts_with("postgresql://") {
        let mut parsed = url::Url::parse(trimmed).expect("TEST_DATABASE_URL is not a valid URL");
        parsed.set_path(&format!("/{name}"));
        return parsed.to_string();
    }
    let mut parts: Vec<String> = trimmed
        .split_whitespace()
        .filter(|part| !part.starts_with("dbname="))
        .map(str::to_string)
        .collect();
    parts.push(format!("dbname={name}"));
    parts.join(" ")
}

async fn admin_exec(sql: &str) -> Result<(), tokio_postgres::Error> {
    let (client, connection) = tokio_postgres::connect(&admin_url(), NoTls)
        .await
        .expect("connect to TEST_DATABASE_URL");
    let task = tokio::spawn(connection);
    let result = client.batch_execute(sql).await;
    drop(client);
    let _ = task.await;
    result
}

async fn create_from_template(name: &str, template: &str) {
    // A connection to the template that is still closing makes CREATE DATABASE fail for a moment.
    for attempt in 0..100 {
        let sql = format!("CREATE DATABASE \"{name}\" TEMPLATE \"{template}\" STRATEGY FILE_COPY");
        match admin_exec(&sql).await {
            Ok(()) => return,
            Err(error) => {
                let text = error.to_string();
                if text.contains("STRATEGY") || text.contains("syntax error") {
                    // PostgreSQL before 15: no STRATEGY option.
                    let plain = format!("CREATE DATABASE \"{name}\" TEMPLATE \"{template}\"");
                    if admin_exec(&plain).await.is_ok() {
                        return;
                    }
                }
                if attempt == 99 {
                    panic!("create test database {name}: {error:?}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    }
}

async fn template() -> &'static str {
    TEMPLATE
        .get_or_init(|| async {
            let name = format!("screentra_tmpl_{}", uuid::Uuid::new_v4().simple());
            admin_exec(&format!("CREATE DATABASE \"{name}\""))
                .await
                .expect("create template database");
            let url = with_dbname(&admin_url(), &name);
            crate::postgres::apply_initial_schema_at(&url)
                .await
                .expect("migrate template database");
            // Runs the store's own start-up column additions as well.
            drop(crate::postgres::PostgresStore::connect_url(&url).await.expect("open template store"));
            name
        })
        .await
        .as_str()
}

/// Connection string for a new, unmigrated database.
pub(crate) async fn empty_url() -> String {
    let name = format!("t_{}", uuid::Uuid::new_v4().simple());
    admin_exec(&format!("CREATE DATABASE \"{name}\""))
        .await
        .expect("create empty test database");
    with_dbname(&admin_url(), &name)
}

/// Apply registered migrations through `last_version` (inclusive) on an empty database.
pub(crate) async fn apply_migrations_through(url: &str, last_version: &str) -> Result<(), String> {
    let (client, connection) = tokio_postgres::connect(url, NoTls)
        .await
        .map_err(|error| format!("connect migration test database: {error}"))?;
    let task = tokio::spawn(connection);
    let result = async {
        client
            .batch_execute("CREATE TABLE IF NOT EXISTS schema_migrations (version text PRIMARY KEY, applied_at timestamptz NOT NULL DEFAULT now())")
            .await
            .map_err(|error| format!("migration ledger: {error}"))?;
        let mut found = false;
        for (version, sql) in crate::postgres::schema_migrations() {
            client
                .batch_execute(sql)
                .await
                .map_err(|error| format!("PostgreSQL migration {version} failed: {error}"))?;
            client
                .execute(
                    "INSERT INTO schema_migrations (version) VALUES ($1) ON CONFLICT (version) DO NOTHING",
                    &[&version],
                )
                .await
                .map_err(|error| format!("record migration {version}: {error}"))?;
            if *version == last_version {
                found = true;
                break;
            }
        }
        if found {
            Ok(())
        } else {
            Err(format!("unknown migration id {last_version}"))
        }
    }
    .await;
    drop(client);
    let _ = task.await;
    result
}

/// Connection string for a new, fully migrated, empty database.
pub(crate) async fn fresh_url() -> String {
    let template = template().await;
    let name = format!("t_{}", uuid::Uuid::new_v4().simple());
    create_from_template(&name, template).await;
    with_dbname(&admin_url(), &name)
}

/// A store on a new, empty database.
pub(crate) async fn store() -> Arc<crate::postgres::PostgresStore> {
    Arc::new(
        crate::postgres::PostgresStore::connect_url(&fresh_url().await)
            .await
            .expect("open test store"),
    )
}

/// A client repository on a new, empty database.
pub(crate) async fn repo() -> crate::api::ClientRepository {
    crate::api::ClientRepository::Postgres(store().await)
}

/// Full runtime state (every repository) on one new, empty database.
pub(crate) async fn runtime_state() -> crate::api::RuntimeState {
    crate::api::RuntimeState::postgres(store().await)
}

#[cfg(test)]
mod tests {
    use super::with_dbname;

    #[test]
    fn database_name_is_replaced_in_both_url_forms() {
        assert_eq!(with_dbname("host=127.0.0.1 port=1 user=p dbname=postgres", "t_1"), "host=127.0.0.1 port=1 user=p dbname=t_1");
        assert_eq!(with_dbname("host=/run/pg user=p", "t_2"), "host=/run/pg user=p dbname=t_2");
        assert_eq!(with_dbname("postgres://u@h:5/postgres", "t_3"), "postgres://u@h:5/t_3");
    }
}
