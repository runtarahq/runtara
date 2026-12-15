// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The `runtara-server` process: a maintenance command, or migrations and
//! the server.
//! A host binary that composes the server differently (its own workflow
//! runner) calls [`run`] with its [`ServerOptions`].

use std::ffi::OsString;

use sqlx::postgres::PgPoolOptions;

pub use crate::server::ServerOptions;

const USAGE: &str = "\
Usage:
  runtara-server
  runtara-server <command> [args...]
  runtara-server (-h | --help | help)
  runtara-server (-V | --version)

Options:
  -h, --help       Show this help message and exit
  -V, --version    Print version and exit

Commands:
  publish-release      Publish a built components bundle to the artifact store
  migrate-tenant       Copy a single tenant into a shared deployment
  seal-keys            Export or forget database-stored seal keys
  destroy-seal-keys    Destroy a tenant's seal keys
  invite               Create a tenant invitation link
  members              Manage tenant members (members add ...)
  tenants              List, add, configure, or remove served tenants
  oauth-apps           Manage platform OAuth apps (put, list, remove)

Environment:
  RUNTARA_ROLE     Server role when serving: all (default), api, engine, or intake";

#[derive(Debug, PartialEq, Eq)]
enum TopLevelArg {
    Serve,
    Help,
    Version,
    Subcommand,
}

fn parse_top_level(args: impl IntoIterator<Item = OsString>) -> Result<TopLevelArg, String> {
    let mut args = args.into_iter();
    let _program = args.next();
    let Some(arg) = args.next() else {
        return Ok(TopLevelArg::Serve);
    };
    let arg = arg.to_string_lossy();
    match arg.as_ref() {
        "-h" | "--help" | "help" => Ok(TopLevelArg::Help),
        "-V" | "--version" => Ok(TopLevelArg::Version),
        crate::publish_release::COMMAND
        | crate::migrate_tenant::COMMAND
        | crate::seal_keys::COMMAND
        | crate::destroy_seal_keys::COMMAND
        | "invite"
        | "members"
        | crate::tenants_command::COMMAND
        | crate::oauth_apps::COMMAND => Ok(TopLevelArg::Subcommand),
        _ => Err(format!("unknown command or flag: {arg}\n\n{USAGE}")),
    }
}

/// Run the process `std::env::args_os()` asks for, composed with `options`.
pub async fn run(options: ServerOptions) -> Result<(), Box<dyn std::error::Error>> {
    // Both `ring` and `aws-lc-rs` (via `seal`/`russh`) are present in the
    // dependency graph; install a process-wide default so rustls callers
    // (lettre, Valkey TLS, etc.) never panic trying to auto-select one.
    let _ = tokio_rustls::rustls::crypto::ring::default_provider().install_default();

    match parse_top_level(std::env::args_os()) {
        Ok(TopLevelArg::Help) => {
            println!("{USAGE}");
            return Ok(());
        }
        Ok(TopLevelArg::Version) => {
            println!("runtara-server {}", crate::release_version::version());
            return Ok(());
        }
        Ok(TopLevelArg::Serve | TopLevelArg::Subcommand) => {}
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    }

    // A maintenance command, like starting the server, is the platform's own
    // work on every tenant's rows.
    runtara_store_postgres::tenant_scope::system(run_as_platform(options)).await
}

async fn run_as_platform(options: ServerOptions) -> Result<(), Box<dyn std::error::Error>> {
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

    let max_connections: u32 = std::env::var("DATABASE_MAX_CONNECTIONS")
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
    use super::*;

    fn parse(args: &[&str]) -> Result<TopLevelArg, String> {
        parse_top_level(args.iter().map(OsString::from))
    }

    #[test]
    fn no_args_serves() {
        assert_eq!(parse(&[]), Ok(TopLevelArg::Serve));
        assert_eq!(parse(&["runtara-server"]), Ok(TopLevelArg::Serve));
    }

    #[test]
    fn help_flags_return_help() {
        for flag in ["-h", "--help", "help"] {
            assert_eq!(
                parse(&["runtara-server", flag]),
                Ok(TopLevelArg::Help),
                "expected Help for {flag}"
            );
        }
    }

    #[test]
    fn version_flags_return_version() {
        for flag in ["-V", "--version"] {
            assert_eq!(
                parse(&["runtara-server", flag]),
                Ok(TopLevelArg::Version),
                "expected Version for {flag}"
            );
        }
    }

    #[test]
    fn known_subcommands_return_subcommand() {
        let subcommands = [
            "publish-release",
            "migrate-tenant",
            "seal-keys",
            "destroy-seal-keys",
            "invite",
            "members",
            "tenants",
            "oauth-apps",
        ];
        for cmd in subcommands {
            assert_eq!(
                parse(&["runtara-server", cmd]),
                Ok(TopLevelArg::Subcommand),
                "expected Subcommand for {cmd}"
            );
            assert_eq!(
                parse(&["runtara-server", cmd, "--help"]),
                Ok(TopLevelArg::Subcommand),
                "expected Subcommand when {cmd} has trailing args"
            );
        }
    }

    #[test]
    fn unknown_args_fail_with_usage() {
        for arg in ["--bogus", "start", "-x", "--serve"] {
            let err =
                parse(&["runtara-server", arg]).expect_err(&format!("expected Err for {arg}"));
            assert!(
                err.starts_with(&format!("unknown command or flag: {arg}\n\n")),
                "unexpected error prefix for {arg}: {err}"
            );
            assert!(err.contains(USAGE), "error should include USAGE for {arg}");
        }
    }

    #[test]
    fn usage_documents_all_subcommands_flags_and_role() {
        for needle in [
            "publish-release",
            "migrate-tenant",
            "seal-keys",
            "destroy-seal-keys",
            "invite",
            "members",
            "tenants",
            "oauth-apps",
            "--help",
            "--version",
            "RUNTARA_ROLE",
        ] {
            assert!(USAGE.contains(needle), "USAGE missing {needle}");
        }
    }
}
