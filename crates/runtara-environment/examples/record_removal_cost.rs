// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! What removing records costs (`docs/workflow-records.md`, "Removing
//! records"): the same work with no removal ever made, and with removals made
//! while it runs (a tenth of the labels removed before, then one label every
//! couple of milliseconds).
//!
//! Two paths:
//!
//! - the write path: runs registered with a label and an image, started, state
//!   written with the store's own `apply_state`, completed;
//! - admission: labelled runs admitted with `claim_initial` under
//!   `labelConcurrency: queue` with carried state, then completed, which hands
//!   the label on (`label_released`).
//!
//! ```text
//! SCALE_DATABASE_URL=postgres://…/any cargo run --release -p runtara-environment \
//!     --example record_removal_cost -- [runs] [writes a run] [workers]
//! ```
//!
//! `REMOVAL_COST_PATHS` (`write,admit`) and `REMOVAL_COST_ROUNDS` (2) narrow
//! or widen a run; `REMOVAL_COST_WAITS` samples what the runs wait on. The
//! order of the cases turns each round: the first case of a round runs on a
//! quieter server.
//!
//! Makes its own databases (`removal_cost_*`) next to the one named, and drops
//! them after.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use runtara_core::persistence::run_state::{RunState, StatePatch};
use runtara_dsl::LabelConcurrency;
use runtara_environment::launch_queue::{
    EnqueueRequest, InitialLaunchOutcome, InitialLaunchRequest, LaunchKind, LaunchRepository,
};
use runtara_store_postgres::PostgresPersistence;
use serde_json::{Map, json};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tokio::sync::Mutex;

fn pct(times: &mut [Duration], p: f64) -> f64 {
    if times.is_empty() {
        return 0.0;
    }
    times.sort();
    times[((times.len() as f64 - 1.0) * p).round() as usize].as_secs_f64() * 1000.0
}

fn patch(run: usize, write: usize) -> StatePatch {
    let mut set = Map::new();
    set.insert("step".into(), json!(write));
    set.insert(
        "status".into(),
        json!((["new", "paid", "shipped", "done"])[write % 4]),
    );
    set.insert(
        "customer".into(),
        json!({"name": format!("Customer {run}"), "country": (["DE", "PL", "US"])[run % 3]}),
    );
    set.insert(
        "items".into(),
        json!(
            (0..3)
                .map(|i| json!({"sku": format!("SKU-{}", (run + i) % 500), "qty": i + 1}))
                .collect::<Vec<_>>()
        ),
    );
    StatePatch { set, clear: vec![] }
}

async fn database(admin: &PgPool, url: &str, name: &str) -> PgPool {
    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {name}"))
        .execute(admin)
        .await;
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(admin)
        .await
        .unwrap();
    let options: PgConnectOptions = url.parse().unwrap();
    let pool = PgPoolOptions::new()
        .max_connections(40)
        .connect_with(options.database(name))
        .await
        .unwrap();
    runtara_environment::migrations::run(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO images (image_id, tenant_id, name, binary_path) VALUES ('img', 't', 'orders:1', '/x')",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool
}

/// A tenth of the labels removed before the runs start, so lookups find
/// rows, then one random label removed every two milliseconds until `stop`.
async fn removals(pool: PgPool, labels: usize, stop: Arc<AtomicBool>) -> (usize, Vec<Duration>) {
    for l in (0..labels).step_by(10) {
        sqlx::query("SELECT runtara_remove_run_label('t', 'orders', $1, false)")
            .bind(format!("order-{l}"))
            .execute(&pool)
            .await
            .unwrap();
    }
    let mut times = Vec::new();
    let mut seed: u64 = 42;
    while !stop.load(Ordering::Relaxed) {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let label = format!("order-{}", (seed >> 33) as usize % labels);
        let t = Instant::now();
        sqlx::query("SELECT runtara_remove_run_label('t', 'orders', $1, false)")
            .bind(label)
            .execute(&pool)
            .await
            .unwrap();
        times.push(t.elapsed());
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    (labels.div_ceil(10), times)
}

/// With `REMOVAL_COST_WAITS` set: what the runs wait on, sampled from
/// `pg_stat_activity` every few milliseconds until `stop`.
async fn waits(admin: PgPool, db: String, stop: Arc<AtomicBool>) -> Vec<(String, usize)> {
    let mut seen = std::collections::HashMap::<String, usize>::new();
    while !stop.load(Ordering::Relaxed) {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT wait_event_type || ':' || wait_event, left(regexp_replace(query, '\\s+', ' ', 'g'), 90) \
             FROM pg_stat_activity WHERE datname = $1 AND state = 'active' AND wait_event IS NOT NULL AND wait_event_type <> 'Client'",
        )
        .bind(&db)
        .fetch_all(&admin)
        .await
        .unwrap_or_default();
        for (event, query) in rows {
            *seen.entry(format!("{event} | {query}")).or_default() += 1;
        }
        tokio::time::sleep(Duration::from_millis(3)).await;
    }
    let mut seen: Vec<_> = seen.into_iter().collect();
    seen.sort_by_key(|a| std::cmp::Reverse(a.1));
    seen.truncate(8);
    seen
}

#[derive(Default)]
struct Times {
    register: Vec<Duration>,
    write: Vec<Duration>,
    complete: Vec<Duration>,
    admit: Vec<Duration>,
    waited: usize,
}

impl Times {
    fn add(&mut self, other: Times) {
        self.register.extend(other.register);
        self.write.extend(other.write);
        self.complete.extend(other.complete);
        self.admit.extend(other.admit);
        self.waited += other.waited;
    }
}

/// The write path, as `run_keys_write_cost` takes it.
async fn writes(pool: PgPool, runs: usize, writes: usize, workers: usize) -> (f64, Times) {
    let store = Arc::new(PostgresPersistence::new(pool.clone()));
    let next = Arc::new(AtomicUsize::new(0));
    let all = Arc::new(Mutex::new(Times::default()));
    let labels = (runs * 4 / 5).max(1);
    let started = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..workers {
        let (pool, store, next, all) = (pool.clone(), store.clone(), next.clone(), all.clone());
        tasks.push(tokio::spawn(async move {
            let mut mine = Times::default();
            loop {
                let n = next.fetch_add(1, Ordering::Relaxed);
                if n >= runs {
                    break;
                }
                let id = format!("run-{n}");
                let label = format!("order-{}", n % labels);
                let t = Instant::now();
                let mut tx = pool.begin().await.unwrap();
                sqlx::query("INSERT INTO instances (instance_id, tenant_id, status, run_label) VALUES ($1, 't', 'pending', $2)")
                    .bind(&id).bind(&label).execute(&mut *tx).await.unwrap();
                sqlx::query("INSERT INTO instance_images (instance_id, image_id, tenant_id) VALUES ($1, 'img', 't')")
                    .bind(&id).execute(&mut *tx).await.unwrap();
                tx.commit().await.unwrap();
                mine.register.push(t.elapsed());
                sqlx::query("UPDATE instances SET status = 'running', started_at = NOW() WHERE instance_id = $1")
                    .bind(&id).execute(&pool).await.unwrap();
                for w in 0..writes {
                    let t = Instant::now();
                    store
                        .apply_state("t", &id, &format!("{:064x}", n * 1000 + w), &patch(n, w))
                        .await
                        .unwrap();
                    mine.write.push(t.elapsed());
                }
                let t = Instant::now();
                sqlx::query("UPDATE instances SET status = 'completed', finished_at = NOW() WHERE instance_id = $1")
                    .bind(&id).execute(&pool).await.unwrap();
                mine.complete.push(t.elapsed());
            }
            all.lock().await.add(mine);
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let seconds = started.elapsed().as_secs_f64();
    (seconds, Arc::try_unwrap(all).ok().unwrap().into_inner())
}

/// Admission under `queue` with carried state, as `label_release_cost` takes it.
async fn admissions(pool: PgPool, runs: usize, workers: usize) -> (f64, Times) {
    let repository = LaunchRepository::new(pool.clone());
    let store = Arc::new(PostgresPersistence::new(pool.clone()));
    let next = Arc::new(AtomicUsize::new(0));
    let all = Arc::new(Mutex::new(Times::default()));
    let labels = (runs * 4 / 5).max(1);
    let started = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..workers {
        let (pool, repository, store, next, all) = (
            pool.clone(),
            repository.clone(),
            store.clone(),
            next.clone(),
            all.clone(),
        );
        tasks.push(tokio::spawn(async move {
            let mut mine = Times::default();
            loop {
                let n = next.fetch_add(1, Ordering::Relaxed);
                if n >= runs {
                    break;
                }
                let id = format!("run-{n}");
                let request = InitialLaunchRequest {
                    run_label: Some(format!("order-{}", n % labels)),
                    parent: None,
                    launch: EnqueueRequest::immediate(
                        format!("launch-{n}"),
                        &id,
                        "t",
                        "img",
                        LaunchKind::Start,
                        Duration::from_secs(3600),
                    )
                    .with_workflow_scope("orders", false)
                    .with_label_policy(LabelConcurrency::Queue, false)
                    .with_carry_state(true),
                    input: None,
                    lifetime_seconds: None,
                    env: None,
                    timeout_seconds: None,
                    shared_child_steps: Default::default(),
                    permissions: None,
                };
                let t = Instant::now();
                let outcome = repository.claim_initial(request).await.unwrap();
                mine.admit.push(t.elapsed());
                sqlx::query(
                    "UPDATE instances SET status = 'running', started_at = NOW() WHERE instance_id = $1",
                )
                .bind(&id)
                .execute(&pool)
                .await
                .unwrap();
                if matches!(outcome, InitialLaunchOutcome::Waiting(_)) {
                    mine.waited += 1;
                } else {
                    store
                        .apply_state("t", &id, &format!("{:064x}", n), &patch(n, 0))
                        .await
                        .unwrap();
                }
                let t = Instant::now();
                sqlx::query(
                    "UPDATE instances SET status = 'completed', finished_at = NOW() WHERE instance_id = $1",
                )
                .bind(&id)
                .execute(&pool)
                .await
                .unwrap();
                mine.complete.push(t.elapsed());
            }
            all.lock().await.add(mine);
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    let seconds = started.elapsed().as_secs_f64();
    (seconds, Arc::try_unwrap(all).ok().unwrap().into_inner())
}

#[tokio::main]
async fn main() {
    let url = std::env::var("SCALE_DATABASE_URL").expect("SCALE_DATABASE_URL");
    let args: Vec<usize> = std::env::args()
        .skip(1)
        .map(|a| a.parse().unwrap())
        .collect();
    let runs = args.first().copied().unwrap_or(8000);
    let per_run = args.get(1).copied().unwrap_or(5);
    let workers = args.get(2).copied().unwrap_or(16);
    let admin = PgPool::connect(&url).await.unwrap();
    let labels = (runs * 4 / 5).max(1);

    println!(
        "{runs} labelled runs, about 1.25 a label, {per_run} state writes a run on the write path, {workers} workers\n"
    );
    println!(
        "| path | removals | runs/s | register or admit p50 / p99 ms | write p50 / p99 | complete p50 / p99 | removal p50 / p99 | removals during |"
    );
    println!("| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |");
    let paths = std::env::var("REMOVAL_COST_PATHS").unwrap_or_else(|_| "write,admit".into());
    let rounds: usize = std::env::var("REMOVAL_COST_ROUNDS")
        .ok()
        .and_then(|r| r.parse().ok())
        .unwrap_or(2);
    for round in 0..rounds {
        for path in paths.split(',') {
            // Every case of the path, the order turned by one each round: a
            // case run first in a round runs on a quieter server, so no case
            // may always be first.
            let mut cases = [false, true];
            cases.rotate_left(round % 2);
            for removing in cases {
                {
                    sqlx::query("CHECKPOINT").execute(&admin).await.unwrap();
                    let db = format!("removal_cost_{round}_{path}_{removing}");
                    let pool = database(&admin, &url, &db).await;
                    let stop = Arc::new(AtomicBool::new(false));
                    let sampler = std::env::var_os("REMOVAL_COST_WAITS")
                        .is_some()
                        .then(|| tokio::spawn(waits(admin.clone(), db.clone(), stop.clone())));
                    let remover = removing
                        .then(|| tokio::spawn(removals(pool.clone(), labels, stop.clone())));
                    // Let the removals made before the runs land first.
                    if removing {
                        while sqlx::query_scalar::<_, i64>(
                            "SELECT count(*) FROM run_label_generations",
                        )
                        .fetch_one(&pool)
                        .await
                        .unwrap()
                            < labels.div_ceil(10) as i64
                        {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        }
                    }
                    let (seconds, mut t) = if path == "write" {
                        writes(pool.clone(), runs, per_run, workers).await
                    } else {
                        admissions(pool.clone(), runs, workers).await
                    };
                    stop.store(true, Ordering::Relaxed);
                    let mut removal_times = match remover {
                        Some(task) => task.await.unwrap().1,
                        None => Vec::new(),
                    };
                    let first = if path == "write" {
                        &mut t.register
                    } else {
                        &mut t.admit
                    };
                    let (f50, f99) = (pct(first, 0.5), pct(first, 0.99));
                    println!(
                        "| {path} | {} | {:.0} | {f50:.2} / {f99:.2} | {:.2} / {:.2} | {:.2} / {:.2} | {:.2} / {:.2} | {} |",
                        if removing { "during" } else { "none" },
                        runs as f64 / seconds,
                        pct(&mut t.write, 0.5),
                        pct(&mut t.write, 0.99),
                        pct(&mut t.complete, 0.5),
                        pct(&mut t.complete, 0.99),
                        pct(&mut removal_times, 0.5),
                        pct(&mut removal_times, 0.99),
                        removal_times.len(),
                    );
                    if let Some(sampler) = sampler {
                        for (wait, samples) in sampler.await.unwrap() {
                            println!("|   | waits | {samples} samples: {wait} |");
                        }
                    }
                    pool.close().await;
                    sqlx::query(&format!("DROP DATABASE {db}"))
                        .execute(&admin)
                        .await
                        .unwrap();
                }
            }
        }
    }
}
