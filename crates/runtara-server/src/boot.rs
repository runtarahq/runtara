// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `runtara-server` process: the internal precompile worker, the
//! `reencrypt-connections` maintenance command, or migrations and the server.
//! A host binary that composes the server differently (its own workflow
//! runner) calls [`run`] with its [`ServerOptions`].

use std::ffi::{OsStr, OsString};

use runtara_component_host::precompile::PRECOMPILE_WORKER_ARGUMENT;
use sqlx::postgres::PgPoolOptions;

pub use crate::server::ServerOptions;

fn internal_precompile_component_requested(mut args: impl Iterator<Item = OsString>) -> bool {
    let _program = args.next();
    matches!(args.next().as_deref(), Some(argument) if argument == OsStr::new(PRECOMPILE_WORKER_ARGUMENT))
        && args.next().is_none()
}

fn run_internal_precompile_component() -> Result<(), Box<dyn std::error::Error>> {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();
    if let Err(error) =
        runtara_component_host::precompile::run_precompile_worker(&mut reader, &mut writer)
    {
        eprintln!("internal component precompiler failed: {error:#}");
        return Err(error.into());
    }
    Ok(())
}

/// Run the process `std::env::args_os()` asks for, composed with `options`.
pub async fn run(options: ServerOptions) -> Result<(), Box<dyn std::error::Error>> {
    // A maintenance command, like starting the server, is the platform's own
    // work on every tenant's rows.
    runtara_store_postgres::tenant_scope::system(run_as_platform(options)).await
}

async fn run_as_platform(options: ServerOptions) -> Result<(), Box<dyn std::error::Error>> {
    if internal_precompile_component_requested(std::env::args_os()) {
        return run_internal_precompile_component();
    }

    // Publishing a release needs no database and no server.
    match crate::publish_release::parse_args(std::env::args_os()) {
        Some(Ok(args)) => {
            dotenvy::dotenv().ok();
            crate::observability::init_cli_logging();
            if let Err(msg) = crate::publish_release::run(args).await {
                eprintln!("❌ {msg}");
                std::process::exit(1);
            }
            return Ok(());
        }
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => {}
    }

    // Copying a tenant in needs neither this process's database nor its
    // server: only where from (its environment) and where to.
    match crate::migrate_tenant::parse_args(std::env::args_os()) {
        Some(Ok(args)) => {
            dotenvy::dotenv().ok();
            crate::observability::init_cli_logging();
            let store = match options.artifacts.clone() {
                Some(store) => store,
                None => crate::migrate_tenant::own_artifact_store()?,
            };
            match crate::migrate_tenant::run(args, store).await {
                Ok(report) => {
                    println!("{report}");
                    return Ok(());
                }
                Err(msg) => {
                    eprintln!("❌ {msg}");
                    std::process::exit(1);
                }
            }
        }
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => {}
    }

    let reencrypt = match crate::reencrypt::parse_args(std::env::args_os()) {
        Some(Ok(args)) => Some(args),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    let seal_connections = match crate::seal_connections::parse_args(std::env::args_os()) {
        Some(Ok(args)) => Some(args),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    let seal_keys = match crate::seal_keys::parse_args(std::env::args_os()) {
        Some(Ok(args)) => Some(args),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    let destroy_seal_keys = match crate::destroy_seal_keys::parse_args(std::env::args_os()) {
        Some(Ok(args)) => Some(args),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    let object_model = match crate::object_model::parse_args(std::env::args_os()) {
        Some(Ok(args)) => Some(args),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    // Seating people as the platform, if that is what was asked.
    let members_command = match crate::members_command::parse_args(std::env::args_os()) {
        Some(Ok(command)) => Some(command),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    // The tenants this server serves, if that is what was asked.
    let tenants_command = match crate::tenants_command::parse_args(std::env::args_os()) {
        Some(Ok(command)) => Some(command),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    // What to do with the platform's apps, if that is what was asked.
    let apps_command = match crate::oauth_apps::parse_args(std::env::args_os()) {
        Some(Ok(args)) => Some(args),
        Some(Err(msg)) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
        None => None,
    };

    dotenvy::dotenv().ok();

    // The server's primary database: workflows, connections, API keys, triggers.
    let database_url = std::env::var("RUNTARA_SERVER_DATABASE_URL").expect(
        "RUNTARA_SERVER_DATABASE_URL is required.\n\
         Set it to your PostgreSQL connection string, e.g.:\n\
         export RUNTARA_SERVER_DATABASE_URL=postgres://runtara:password@localhost/runtara",
    );

    let max_connections: u32 = std::env::var("OBJECT_MODEL_MAX_CONNECTIONS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);

    println!("Connecting to database...");
    // Shared by every tenant, as the runtime pool is: work inside a tenant's
    // scope (an authenticated request) sees only that tenant's rows under row
    // level security; everything else is the system path.
    let pool = runtara_store_postgres::tenant_scope::scoping(PgPoolOptions::new())
        .max_connections(max_connections)
        .acquire_timeout(std::time::Duration::from_secs(30))
        .connect(&database_url)
        .await
        .expect("Failed to connect to database");
    if let Err(message) =
        runtara_store_postgres::tenant_scope::require_row_security(&pool, "server").await
    {
        eprintln!("❌ {message}");
        std::process::exit(1);
    }
    runtara_store_postgres::tenant_scope::check_enum_index_use(&pool, "server").await;

    // Maintenance command: runs against the existing schema and exits without
    // migrating or starting the server.
    if let Some(args) = reencrypt {
        crate::observability::init_cli_logging();
        if let Err(msg) = crate::reencrypt::run(pool, args, options.credential_cipher.clone()).await
        {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(args) = seal_keys {
        crate::observability::init_cli_logging();
        if let Err(msg) = crate::seal_keys::run(pool, args).await {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(args) = destroy_seal_keys {
        crate::observability::init_cli_logging();
        if let Err(msg) = crate::destroy_seal_keys::run(pool, args).await {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(args) = seal_connections {
        crate::observability::init_cli_logging();
        if let Err(msg) =
            crate::seal_connections::run(pool, args, options.credential_cipher.clone()).await
        {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }

    // Run server-level migrations (workflows, connections, compilations, etc.)
    // ignore_missing(true) allows existing databases that have the old individual
    // smo-runtime migrations in _sqlx_migrations to work without errors.
    if crate::skip_migrations() {
        println!("Skipping database migrations (SKIP_MIGRATIONS=true)");
    } else {
        println!("Running database migrations...");
        // A failed migration is fatal. Booting anyway produces a server whose
        // code expects tables the database does not have: it answers health
        // checks, serves most requests, and fails only on whatever the missing
        // migration was for -- which is how a checksum mismatch went unnoticed
        // for a week while every migration behind it silently never applied.
        // Deployments that genuinely need to start without migrating have
        // SKIP_MIGRATIONS for that, and say so on purpose.
        if let Err(e) = sqlx::migrate!("./migrations")
            .set_ignore_missing(true)
            .run(&pool)
            .await
        {
            eprintln!("Migration failed: {e}");
            eprintln!(
                "Refusing to start: the schema is not what this build expects. \
                 If a migration was edited after being applied, restore its \
                 original bytes -- an applied migration is immutable, comments \
                 included. Set SKIP_MIGRATIONS=true to start anyway."
            );
            std::process::exit(1);
        }
        println!("Migrations completed");
    }

    // Maintenance commands that write to this build's schema run once it is
    // in place, so that one can be run against a new database before the
    // server is first started.
    if let Some(args) = object_model {
        crate::observability::init_cli_logging();
        if let Err(msg) =
            crate::object_model::run(pool, args, options.credential_cipher.clone()).await
        {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(command) = members_command {
        crate::observability::init_cli_logging();
        if let Err(msg) = crate::members_command::run(pool, command).await {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(command) = tenants_command {
        crate::observability::init_cli_logging();
        if let Err(msg) = crate::tenants_command::run(pool, command).await {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(args) = apps_command {
        crate::observability::init_cli_logging();
        if let Err(msg) = crate::oauth_apps::run(pool, args).await {
            eprintln!("❌ {msg}");
            std::process::exit(1);
        }
        return Ok(());
    }

    crate::server::start_with(pool, options).await
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{PRECOMPILE_WORKER_ARGUMENT, internal_precompile_component_requested};

    #[test]
    fn internal_precompile_mode_requires_the_exact_private_argument() {
        assert!(internal_precompile_component_requested(
            ["runtara-server", PRECOMPILE_WORKER_ARGUMENT]
                .into_iter()
                .map(OsString::from),
        ));
        assert!(!internal_precompile_component_requested(
            ["runtara-server", PRECOMPILE_WORKER_ARGUMENT, "extra"]
                .into_iter()
                .map(OsString::from),
        ));
        assert!(!internal_precompile_component_requested(
            ["runtara-server", "--normal-server-option"]
                .into_iter()
                .map(OsString::from),
        ));
    }
}
