// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The PostgreSQL the harness keeps connections and seal's tenant keys in:
//! a container of Docker's, with runtara's own schema (the server's
//! migrations, run from `../runtara`).

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use sqlx::PgPool;

/// The image runtara's own suites use.
const IMAGE: &str = "pgvector/pgvector:pg16";
/// A local, throwaway credential: the container listens on loopback only.
const PASSWORD: &str = "runtara-dev";

/// A PostgreSQL in a container. A kept one outlives the process (the CLI's,
/// with a volume); a throwaway one is removed when this is dropped.
pub struct Postgres {
    name: String,
    keep: bool,
    /// Its URL, on loopback.
    pub url: String,
}

impl Postgres {
    /// The container `name`, kept across runs: started if it is stopped,
    /// made (with a volume of the same name) if there is none.
    pub async fn kept(name: &str) -> Result<Self> {
        let state = docker(&["inspect", "-f", "{{.State.Running}}", name]);
        match state.as_deref().map(str::trim) {
            Ok("true") => {}
            Ok(_) => {
                docker(&["start", name])?;
            }
            Err(_) => {
                docker(&[
                    "run",
                    "-d",
                    "--name",
                    name,
                    "-e",
                    &format!("POSTGRES_PASSWORD={PASSWORD}"),
                    "-p",
                    "127.0.0.1::5432",
                    "-v",
                    &format!("{name}:/var/lib/postgresql/data"),
                    IMAGE,
                ])?;
            }
        }
        Self::ready(name.to_owned(), true).await
    }

    /// A container of this process's own, removed when dropped.
    pub async fn throwaway() -> Result<Self> {
        let name = format!("runtara-dev-{}", uuid::Uuid::new_v4().simple());
        docker(&[
            "run",
            "-d",
            "--rm",
            "--name",
            &name,
            "-e",
            &format!("POSTGRES_PASSWORD={PASSWORD}"),
            "-p",
            "127.0.0.1::5432",
            IMAGE,
        ])?;
        Self::ready(name, false).await
    }

    /// Forgets the kept container `name` and its volume.
    pub fn remove(name: &str) -> Result<()> {
        let _ = docker(&["rm", "-f", "-v", name]);
        let _ = docker(&["volume", "rm", name]);
        Ok(())
    }

    async fn ready(name: String, keep: bool) -> Result<Self> {
        let port = docker(&["port", &name, "5432/tcp"])?;
        let address = port
            .lines()
            .find(|line| line.starts_with("127.0.0.1:"))
            .context("the container publishes no loopback port")?
            .trim()
            .to_owned();
        let url = format!("postgres://postgres:{PASSWORD}@{address}/postgres");
        let postgres = Self { name, keep, url };
        let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
        loop {
            match PgPool::connect(&postgres.url).await {
                Ok(pool) => {
                    pool.close().await;
                    return Ok(postgres);
                }
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                }
                Err(error) => bail!("PostgreSQL in {} did not start: {error}", postgres.name),
            }
        }
    }
}

impl Drop for Postgres {
    fn drop(&mut self) {
        if !self.keep {
            let _ = docker(&["rm", "-f", "-v", &self.name]);
        }
    }
}

/// runtara's schema, as the server makes it: its migrations, from `runtara`.
pub async fn migrate(pool: &PgPool, runtara: &Path) -> Result<()> {
    let migrations = runtara.join("crates/runtara-server/migrations");
    sqlx::migrate::Migrator::new(migrations.as_path())
        .await
        .with_context(|| format!("the migrations in {}", migrations.display()))?
        .run(pool)
        .await
        .context("runtara's migrations")?;
    Ok(())
}

fn docker(args: &[&str]) -> Result<String> {
    let output = Command::new("docker")
        .args(args)
        .output()
        .context("docker is not installed or not on PATH")?;
    if !output.status.success() {
        bail!(
            "docker {}: {}",
            args.first().copied().unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
