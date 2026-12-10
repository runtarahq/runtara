// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The executors a server has heard from.
//!
//! An executor says it is here on the run channel's listener
//! ([`router`]), at start and every [`HEARTBEAT`] after; the listener serves
//! only the executor's certificate, so nothing else can. The server keeps
//! what each last said, in memory, and places runs with those it heard from
//! within [`AWAY_AFTER`]. Nothing is configured: a server that started again
//! learns its executors from their next call.
//!
//! An address is not trusted for being sent. Runs are placed there over a
//! connection that requires the executor's certificate, so an address that is
//! not an executor of this deployment fails the handshake.
//!
//! Which tenants an executor serves is configured, not said: the server's
//! [`PlacementGroups`] (`RUNTARA_PLACEMENT_GROUPS`). An executor in a group
//! serves that group's tenants alone; a tenant in a group runs on that
//! group's executors alone, even when none of them is here (its runs wait);
//! every other tenant runs on the executors in no group. An executor is
//! placed in a group by the name it registers with, and is told the tenants
//! it serves in every answer ([`Registered::tenants`]).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::Path;
use axum::response::IntoResponse;
use axum::routing::put;
use axum::{Extension, Json, Router};
use runtara_executor::protocol::{
    EXECUTOR_NAME, EXECUTORS_PATH, MAX_PULL_WAIT_MS, REPLIES, REQUESTS, Refusal, Registered,
    Registration, TunneledReply, valid_boot, valid_runner_name,
};
use runtara_executor::tls::{self, Identity, Peer};
use runtara_executor::tunnel::Tunnel;
use serde::Deserialize;

/// How often an executor is told to call.
pub const HEARTBEAT: Duration = Duration::from_secs(5);
/// An executor not heard from for this long is away: no run is placed with
/// it. The runs it holds are not lost by this; each is by its own status
/// call.
pub const AWAY_AFTER: Duration = Duration::from_secs(15);
/// An executor not heard from for this long is forgotten.
const FORGOTTEN_AFTER: Duration = Duration::from_secs(300);

/// An executor to place a run with, or to ask about one.
#[derive(Clone)]
pub struct Executor {
    /// Its id for as long as it runs.
    pub boot: String,
    /// `https://host:port` of its placement API, or `pull://{boot}` for
    /// one that pulls its calls.
    pub address: String,
    pub client: tls::Client,
    /// Where its calls wait for it, when it pulls them
    /// ([`Registration::pull`]).
    pub tunnel: Option<Arc<Tunnel>>,
}

/// A placement group as configured: runners that serve its tenants alone.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacementGroup {
    /// What it is called, for whoever operates it.
    pub name: String,
    /// The tenants whose runs go to its runners alone.
    pub tenants: Vec<String>,
    /// Its runners, by the names they register with.
    pub runners: Vec<String>,
}

struct Group {
    name: String,
    /// Tenants as the path segments placements name them by, sorted.
    tenants: Vec<String>,
    runners: Vec<String>,
}

/// Which runners serve which tenants: the server's configuration, never
/// inferred from which runners are here, so a tenant whose runners are all
/// away waits for them rather than running elsewhere.
#[derive(Default)]
pub struct PlacementGroups {
    groups: Vec<Group>,
}

impl PlacementGroups {
    /// From `RUNTARA_PLACEMENT_GROUPS`: a JSON list of
    /// `{"name", "tenants": [...], "runners": [...]}`. A runner and a tenant
    /// are each in one group at most.
    pub fn parse(json: &str) -> Result<Self, String> {
        let groups: Vec<PlacementGroup> = serde_json::from_str(json).map_err(|error| {
            format!("RUNTARA_PLACEMENT_GROUPS is not a list of groups: {error}")
        })?;
        Self::new(groups)
    }

    /// From groups as configured.
    pub fn new(groups: Vec<PlacementGroup>) -> Result<Self, String> {
        let mut names = std::collections::HashSet::new();
        let mut runners = std::collections::HashMap::new();
        let mut tenants = std::collections::HashMap::new();
        let mut made = Vec::new();
        for group in groups {
            if group.name.is_empty() || !names.insert(group.name.clone()) {
                return Err(format!(
                    "placement group `{}` is unnamed or named twice",
                    group.name
                ));
            }
            for runner in &group.runners {
                if !valid_runner_name(runner) {
                    return Err(format!(
                        "`{runner}` in placement group `{}` is not a runner's name",
                        group.name
                    ));
                }
                if let Some(other) = runners.insert(runner.clone(), group.name.clone()) {
                    return Err(format!(
                        "runner `{runner}` is in placement groups `{other}` and `{}`",
                        group.name
                    ));
                }
            }
            let mut segments = Vec::new();
            for tenant in &group.tenants {
                if tenant.is_empty() {
                    return Err(format!(
                        "placement group `{}` lists an empty tenant",
                        group.name
                    ));
                }
                if let Some(other) = tenants.insert(tenant.clone(), group.name.clone()) {
                    return Err(format!(
                        "tenant `{tenant}` is in placement groups `{other}` and `{}`",
                        group.name
                    ));
                }
                segments.push(crate::tenant_segment(tenant));
            }
            segments.sort();
            segments.dedup();
            made.push(Group {
                name: group.name,
                tenants: segments,
                runners: group.runners,
            });
        }
        Ok(Self { groups: made })
    }

    /// How many groups there are.
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    /// Whether there are none: every runner serves every tenant.
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    fn of_runner(&self, name: Option<&str>) -> Option<&Group> {
        let name = name?;
        self.groups
            .iter()
            .find(|group| group.runners.iter().any(|runner| runner == name))
    }

    fn grouped(&self, tenant: &str) -> bool {
        self.groups.iter().any(|group| {
            group
                .tenants
                .binary_search_by(|t| t.as_str().cmp(tenant))
                .is_ok()
        })
    }

    /// Whether the runner named `name` serves `tenant` (a placement's
    /// tenant segment).
    pub fn eligible(&self, name: Option<&str>, tenant: &str) -> bool {
        match self.of_runner(name) {
            Some(group) => group
                .tenants
                .binary_search_by(|t| t.as_str().cmp(tenant))
                .is_ok(),
            None => !self.grouped(tenant),
        }
    }

    /// What the runner named `name` is told it serves.
    fn tell(&self, name: Option<&str>, registered: &mut Registered) {
        match self.of_runner(name) {
            Some(group) => registered.tenants = Some(group.tenants.clone()),
            None => {
                registered.except_tenants = self
                    .groups
                    .iter()
                    .flat_map(|group| group.tenants.iter().cloned())
                    .collect();
                registered.except_tenants.sort();
            }
        }
    }

    /// The group the runner named `name` is in.
    pub fn group_of(&self, name: Option<&str>) -> Option<&str> {
        self.of_runner(name).map(|group| group.name.as_str())
    }

    /// The group whose runners `tenant` (a placement's tenant segment) runs
    /// on, or [`SHARED`].
    pub fn group_of_tenant(&self, tenant: &str) -> &str {
        self.groups
            .iter()
            .find(|group| {
                group
                    .tenants
                    .binary_search_by(|t| t.as_str().cmp(tenant))
                    .is_ok()
            })
            .map_or(SHARED, |group| group.name.as_str())
    }
}

/// What the runners in no group are reported as.
pub const SHARED: &str = "shared";

struct Member {
    executor: Executor,
    /// The name it registered with: which placement group it is in.
    name: Option<String>,
    max_runs: usize,
    /// Runs it held when it last called.
    running: usize,
    /// Runs this server placed with it since.
    placed: usize,
    /// Whether this executor links `runtara_workflow_stdlib` on descriptor 5.
    links_workflow_stdlib: bool,
    seen: Instant,
    /// Not offered a run until then: it was full or did not answer.
    passed_over_until: Option<Instant>,
}

impl Member {
    fn free(&self) -> usize {
        self.max_runs.saturating_sub(self.running + self.placed)
    }
}

/// The executors heard from, by boot.
pub struct Registry {
    identity: Identity,
    groups: PlacementGroups,
    members: Mutex<HashMap<String, Member>>,
    /// Whose turn it is among executors equally free.
    turn: AtomicUsize,
}

impl Registry {
    /// A registry that reaches its executors as `identity`.
    pub fn new(identity: Identity) -> Self {
        Self::with_groups(identity, PlacementGroups::default())
    }

    /// A registry that places each tenant's runs as `groups` say.
    pub fn with_groups(identity: Identity, groups: PlacementGroups) -> Self {
        Self {
            identity,
            groups,
            members: Mutex::default(),
            turn: AtomicUsize::new(0),
        }
    }

    /// The placement groups it places by.
    pub fn groups(&self) -> &PlacementGroups {
        &self.groups
    }

    fn members(&self) -> std::sync::MutexGuard<'_, HashMap<String, Member>> {
        self.members
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Executor `boot`, calling from `peer`, is here as `registration` says.
    pub fn register(
        &self,
        boot: &str,
        peer: IpAddr,
        registration: &Registration,
    ) -> Result<Registered, String> {
        self.register_at(Instant::now(), boot, peer, registration)
    }

    fn register_at(
        &self,
        now: Instant,
        boot: &str,
        peer: IpAddr,
        registration: &Registration,
    ) -> Result<Registered, String> {
        if !valid_boot(boot) {
            return Err("not an executor's boot id".to_owned());
        }
        if !(1..=1024).contains(&registration.max_runs) {
            return Err("max_runs must be 1 to 1024".to_owned());
        }
        if let Some(name) = &registration.name
            && !valid_runner_name(name)
        {
            return Err("name must be 1 to 64 of [A-Za-z0-9_.-]".to_owned());
        }
        let address = match &registration.address {
            // Reached by no address: its calls wait here for it to ask.
            _ if registration.pull => format!("pull://{boot}"),
            Some(address) => {
                let address = address.trim_end_matches('/');
                let uri: http::Uri = address
                    .parse()
                    .map_err(|_| "address is not a URL".to_owned())?;
                let plain = uri.path_and_query().is_none_or(|path| path.as_str() == "/");
                if uri.scheme_str() != Some("https") || uri.host().is_none() || !plain {
                    return Err("address must be https://host:port".to_owned());
                }
                address.to_owned()
            }
            None => format!("https://{}", SocketAddr::new(peer, registration.port)),
        };

        let mut members = self.members();
        members.retain(|other, member| {
            // An executor that started again at an address: the one that
            // was there is gone, and its runs with it.
            let replaced = other != boot && member.executor.address == address;
            if replaced {
                tracing::info!(%address, gone = %other, here = %boot, "an executor started again");
            }
            !replaced && now.saturating_duration_since(member.seen) < FORGOTTEN_AFTER
        });
        match members.get_mut(boot) {
            Some(member) if member.executor.address == address => {
                member.max_runs = registration.max_runs;
                member.running = registration.running;
                member.placed = 0;
                member.links_workflow_stdlib = registration.links_workflow_stdlib;
                member.seen = now;
                if member.name != registration.name {
                    tracing::info!(
                        %boot,
                        name = ?registration.name,
                        group = ?self.groups.group_of(registration.name.as_deref()),
                        "an executor is known by another name"
                    );
                    member.name = registration.name.clone();
                }
            }
            _ => {
                let config = self.identity.client_config(&self.identity.ca_pem, None)?;
                let client = tls::client(config, EXECUTOR_NAME)?;
                tracing::info!(
                    %boot,
                    %address,
                    max_runs = registration.max_runs,
                    links_workflow_stdlib = registration.links_workflow_stdlib,
                    name = ?registration.name,
                    group = ?self.groups.group_of(registration.name.as_deref()),
                    "an executor registered"
                );
                members.insert(
                    boot.to_owned(),
                    Member {
                        executor: Executor {
                            boot: boot.to_owned(),
                            address,
                            client,
                            tunnel: registration.pull.then(|| Arc::new(Tunnel::new())),
                        },
                        name: registration.name.clone(),
                        max_runs: registration.max_runs,
                        running: registration.running,
                        placed: 0,
                        links_workflow_stdlib: registration.links_workflow_stdlib,
                        seen: now,
                        passed_over_until: None,
                    },
                );
            }
        }
        let mut registered = Registered {
            heartbeat_ms: HEARTBEAT.as_millis() as u64,
            away_after_ms: AWAY_AFTER.as_millis() as u64,
            ..Registered::default()
        };
        self.groups
            .tell(registration.name.as_deref(), &mut registered);
        Ok(registered)
    }

    /// Executor `boot` is stopping; whether it was known.
    pub fn remove(&self, boot: &str) -> bool {
        let removed = self.members().remove(boot).is_some();
        if removed {
            tracing::info!(%boot, "an executor left");
        }
        removed
    }

    /// Where executor `boot`'s calls wait for it, when it pulls them.
    pub fn tunnel(&self, boot: &str) -> Option<Arc<Tunnel>> {
        self.members()
            .get(boot)
            .and_then(|member| member.executor.tunnel.clone())
    }

    /// Executor `boot`, while it is known: away or not, since a run it holds
    /// is still asked about.
    pub fn get(&self, boot: &str) -> Option<Executor> {
        self.members()
            .get(boot)
            .map(|member| member.executor.clone())
    }

    /// The executors any run may be placed with now, whatever its tenant,
    /// the one to try first first: those with the most room, turns taken
    /// among equals.
    pub fn candidates(&self) -> Vec<Executor> {
        self.candidates_at(Instant::now(), None)
    }

    /// The executors that serve `tenant` (a placement's tenant segment) and
    /// a run may be placed with now, the one to try first first.
    pub fn candidates_for(&self, tenant: &str) -> Vec<Executor> {
        self.candidates_at(Instant::now(), Some(tenant))
    }

    fn candidates_at(&self, now: Instant, tenant: Option<&str>) -> Vec<Executor> {
        let members = self.members();
        let mut offered: Vec<&Member> = members
            .values()
            .filter(|member| {
                tenant.is_none_or(|tenant| self.groups.eligible(member.name.as_deref(), tenant))
            })
            .filter(|member| now.saturating_duration_since(member.seen) < AWAY_AFTER)
            .filter(|member| member.passed_over_until.is_none_or(|until| now >= until))
            .collect();
        if offered.is_empty() {
            return Vec::new();
        }
        offered.sort_by(|a, b| a.executor.boot.cmp(&b.executor.boot));
        let turn = self.turn.fetch_add(1, Ordering::Relaxed) % offered.len();
        offered.rotate_left(turn);
        // Stable: equals keep the order their turn gave them.
        offered.sort_by_key(|member| std::cmp::Reverse(member.free()));
        offered
            .into_iter()
            .map(|member| member.executor.clone())
            .collect()
    }

    /// One more run was placed with `boot`.
    pub fn placed(&self, boot: &str) {
        if let Some(member) = self.members().get_mut(boot) {
            member.placed += 1;
        }
    }

    /// `boot` is offered no run for `this_long`: it was full, or did not
    /// answer.
    pub fn pass_over(&self, boot: &str, this_long: Duration) {
        if let Some(member) = self.members().get_mut(boot) {
            member.passed_over_until = Some(Instant::now() + this_long);
        }
    }

    /// How many executors each group has here now, every configured group
    /// and [`SHARED`] included, none or not: a group with none is what an
    /// operator is alerted to.
    pub fn live_by_group(&self) -> Vec<(String, u64)> {
        let now = Instant::now();
        let mut live: Vec<(String, u64)> = self
            .groups
            .groups
            .iter()
            .map(|group| (group.name.clone(), 0))
            .collect();
        live.push((SHARED.to_owned(), 0));
        for member in self.members().values() {
            if now.saturating_duration_since(member.seen) >= AWAY_AFTER {
                continue;
            }
            let group = self
                .groups
                .group_of(member.name.as_deref())
                .unwrap_or(SHARED);
            if let Some(entry) = live.iter_mut().find(|(name, _)| name == group) {
                entry.1 += 1;
            }
        }
        live
    }

    /// How many executors a run may be placed with now.
    pub fn active(&self) -> usize {
        let now = Instant::now();
        self.members()
            .values()
            .filter(|member| now.saturating_duration_since(member.seen) < AWAY_AFTER)
            .count()
    }

    /// Whether every active executor advertises `links_workflow_stdlib`.
    ///
    /// Returns `true` when no executors have registered yet (so boot-time
    /// initialization reflects the server's configured stdlib mode), and
    /// switches to `false` as soon as any active legacy executor registers
    /// without linked-stdlib support.
    pub fn all_link_workflow_stdlib(&self) -> bool {
        let now = Instant::now();
        self.members()
            .values()
            .filter(|member| now.saturating_duration_since(member.seen) < AWAY_AFTER)
            .all(|member| member.links_workflow_stdlib)
    }
}

fn refuse(status: http::StatusCode, message: String) -> axum::response::Response {
    (
        status,
        Json(Refusal {
            error: "invalid".to_owned(),
            message,
        }),
    )
        .into_response()
}

/// Where executors say they are here and that they are leaving, on the run
/// channel's listener: `PUT` and `DELETE /executor/v1/executors/{boot}`; and
/// where one that pulls takes its calls and answers them (`GET .../requests`,
/// `POST .../replies`).
pub fn router(registry: Arc<Registry>) -> Router {
    #[derive(Deserialize)]
    struct Wait {
        #[serde(default)]
        wait_ms: u64,
    }
    let asking = {
        let registry = registry.clone();
        move |Path(boot): Path<String>, axum::extract::Query(wait): axum::extract::Query<Wait>| {
            let registry = registry.clone();
            async move {
                match registry.tunnel(&boot) {
                    Some(tunnel) => {
                        let wait = Duration::from_millis(wait.wait_ms.min(MAX_PULL_WAIT_MS));
                        Json(tunnel.take(wait).await).into_response()
                    }
                    None => refuse(
                        http::StatusCode::NOT_FOUND,
                        "no executor that pulls is known by this boot".to_owned(),
                    ),
                }
            }
        }
    };
    let answering = {
        let registry = registry.clone();
        move |Path(boot): Path<String>, Json(replies): Json<Vec<TunneledReply>>| {
            let registry = registry.clone();
            async move {
                match registry.tunnel(&boot) {
                    Some(tunnel) => {
                        tunnel.answer(replies);
                        http::StatusCode::NO_CONTENT.into_response()
                    }
                    None => refuse(
                        http::StatusCode::NOT_FOUND,
                        "no executor that pulls is known by this boot".to_owned(),
                    ),
                }
            }
        }
    };
    let here = {
        let registry = registry.clone();
        move |Path(boot): Path<String>,
              Extension(Peer(from)): Extension<Peer>,
              Json(registration): Json<Registration>| {
            let registry = registry.clone();
            async move {
                match registry.register(&boot, from.ip(), &registration) {
                    Ok(registered) => Json(registered).into_response(),
                    Err(message) => refuse(http::StatusCode::BAD_REQUEST, message),
                }
            }
        }
    };
    let leaving = move |Path(boot): Path<String>| {
        let registry = registry.clone();
        async move {
            registry.remove(&boot);
            http::StatusCode::NO_CONTENT
        }
    };
    Router::new()
        .route(
            &format!("{EXECUTORS_PATH}/{{boot}}"),
            put(here).delete(leaving),
        )
        .route(
            &format!("{EXECUTORS_PATH}/{{boot}}/{REQUESTS}"),
            axum::routing::get(asking),
        )
        .route(
            &format!("{EXECUTORS_PATH}/{{boot}}/{REPLIES}"),
            axum::routing::post(answering),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        let (for_server, _) = runtara_executor::pki::issue().unwrap();
        Registry::new(
            Identity::from_pem(
                for_server.ca_pem,
                for_server.certificate_pem.as_bytes(),
                for_server.key_pem.as_bytes(),
            )
            .unwrap(),
        )
    }

    fn at(port: u16, max_runs: usize, running: usize) -> Registration {
        Registration {
            address: None,
            port,
            max_runs,
            running,
            links_workflow_stdlib: true,
            name: None,
            runner: None,
            pull: false,
        }
    }

    fn named(port: u16, name: &str) -> Registration {
        Registration {
            name: Some(name.to_owned()),
            ..at(port, 4, 0)
        }
    }

    fn groups(json: serde_json::Value) -> PlacementGroups {
        PlacementGroups::parse(&json.to_string()).unwrap()
    }

    fn grouped() -> Registry {
        let (for_server, _) = runtara_executor::pki::issue().unwrap();
        Registry::with_groups(
            Identity::from_pem(
                for_server.ca_pem,
                for_server.certificate_pem.as_bytes(),
                for_server.key_pem.as_bytes(),
            )
            .unwrap(),
            groups(serde_json::json!([
                {"name": "acme", "tenants": ["acme", "acme-eu"], "runners": ["acme-1", "acme-2"]},
            ])),
        )
    }

    fn peer() -> IpAddr {
        "10.0.0.7".parse().unwrap()
    }

    fn boots(executors: Vec<Executor>) -> Vec<String> {
        executors.into_iter().map(|e| e.boot).collect()
    }

    #[tokio::test]
    async fn an_executor_is_reached_where_its_call_came_from_unless_it_says_otherwise() {
        let registry = registry();
        registry.register("a", peer(), &at(7443, 4, 0)).unwrap();
        assert_eq!(registry.get("a").unwrap().address, "https://10.0.0.7:7443");
        registry
            .register("b", "fd00::7".parse().unwrap(), &at(7443, 4, 0))
            .unwrap();
        assert_eq!(registry.get("b").unwrap().address, "https://[fd00::7]:7443");
        let mut named = at(7443, 4, 0);
        named.address = Some("https://executor-3.internal:9000/".to_owned());
        registry.register("c", peer(), &named).unwrap();
        assert_eq!(
            registry.get("c").unwrap().address,
            "https://executor-3.internal:9000"
        );
        for refused in ["http://plain:1", "https://host/path", "not a url"] {
            named.address = Some(refused.to_owned());
            assert!(registry.register("d", peer(), &named).is_err(), "{refused}");
        }
        assert!(registry.register("a:b", peer(), &at(1, 4, 0)).is_err());
        assert!(registry.register("e", peer(), &at(1, 0, 0)).is_err());
    }

    #[tokio::test]
    async fn the_executor_with_the_most_room_is_tried_first_and_equals_take_turns() {
        let registry = registry();
        registry.register("busy", peer(), &at(1, 4, 3)).unwrap();
        registry.register("idle", peer(), &at(2, 4, 0)).unwrap();
        assert_eq!(boots(registry.candidates()), ["idle", "busy"]);
        // What this server placed since counts until the executor says.
        for _ in 0..4 {
            registry.placed("idle");
        }
        assert_eq!(boots(registry.candidates()), ["busy", "idle"]);
        registry.register("idle", peer(), &at(2, 4, 1)).unwrap();
        assert_eq!(boots(registry.candidates()), ["idle", "busy"]);

        let registry = self::registry();
        registry.register("a", peer(), &at(1, 4, 0)).unwrap();
        registry.register("b", peer(), &at(2, 4, 0)).unwrap();
        let first: Vec<String> = (0..4)
            .map(|_| boots(registry.candidates()).remove(0))
            .collect();
        assert_eq!(first, ["a", "b", "a", "b"]);
    }

    #[tokio::test]
    async fn an_executor_not_heard_from_is_away_and_then_forgotten() {
        let registry = registry();
        let start = Instant::now();
        registry
            .register_at(start, "a", peer(), &at(1, 4, 0))
            .unwrap();
        assert_eq!(
            boots(registry.candidates_at(start + AWAY_AFTER / 2, None)),
            ["a"]
        );
        assert!(registry.candidates_at(start + AWAY_AFTER, None).is_empty());
        // Away, yet known: a run it holds is still asked about.
        assert!(registry.get("a").is_some());
        // Heard from again.
        registry
            .register_at(start + AWAY_AFTER * 2, "a", peer(), &at(1, 4, 0))
            .unwrap();
        assert_eq!(
            boots(registry.candidates_at(start + AWAY_AFTER * 2, None)),
            ["a"]
        );
        // Another's call, long after: the silent one is forgotten.
        registry
            .register_at(start + FORGOTTEN_AFTER * 2, "b", peer(), &at(2, 4, 0))
            .unwrap();
        assert!(registry.get("a").is_none());
    }

    #[tokio::test]
    async fn an_executor_that_started_again_replaces_the_one_at_its_address() {
        let registry = registry();
        registry.register("old", peer(), &at(1, 4, 0)).unwrap();
        registry.register("other", peer(), &at(2, 4, 0)).unwrap();
        registry.register("new", peer(), &at(1, 4, 0)).unwrap();
        assert!(registry.get("old").is_none());
        assert!(registry.get("other").is_some());
        assert!(registry.get("new").is_some());
        assert!(registry.remove("new"));
        assert!(!registry.remove("new"));
        assert_eq!(registry.active(), 1);
    }

    #[tokio::test]
    async fn an_executor_passed_over_is_not_offered_a_run_for_a_while() {
        let registry = registry();
        registry.register("a", peer(), &at(1, 4, 0)).unwrap();
        registry.register("b", peer(), &at(2, 4, 0)).unwrap();
        registry.pass_over("a", Duration::from_secs(60));
        assert_eq!(boots(registry.candidates()), ["b"]);
        registry.pass_over("a", Duration::ZERO);
        assert_eq!(registry.candidates().len(), 2);
    }

    #[tokio::test]
    async fn a_grouped_tenant_runs_on_its_group_alone_and_others_on_shared_runners() {
        let registry = grouped();
        registry
            .register("a1", peer(), &named(1, "acme-1"))
            .unwrap();
        registry
            .register("s1", peer(), &named(2, "shared-1"))
            .unwrap();
        registry.register("s2", peer(), &at(3, 4, 0)).unwrap();
        assert_eq!(boots(registry.candidates_for("acme")), ["a1"]);
        assert_eq!(boots(registry.candidates_for("acme-eu")), ["a1"]);
        let mut others = boots(registry.candidates_for("other"));
        others.sort();
        assert_eq!(others, ["s1", "s2"]);
    }

    #[tokio::test]
    async fn a_grouped_tenant_whose_runners_are_away_waits_rather_than_runs_elsewhere() {
        let registry = grouped();
        let start = Instant::now();
        registry
            .register_at(start, "a1", peer(), &named(1, "acme-1"))
            .unwrap();
        registry
            .register_at(start, "s1", peer(), &named(2, "shared-1"))
            .unwrap();
        let later = start + AWAY_AFTER;
        assert!(registry.candidates_at(later, Some("acme")).is_empty());
        // Even with no runner of its group ever heard from.
        let fresh = grouped();
        fresh.register("s1", peer(), &named(2, "shared-1")).unwrap();
        assert!(fresh.candidates_for("acme").is_empty());
        assert_eq!(boots(fresh.candidates_for("other")), ["s1"]);
    }

    #[tokio::test]
    async fn each_runner_is_told_the_tenants_it_serves() {
        let registry = grouped();
        let told = registry
            .register("a1", peer(), &named(1, "acme-1"))
            .unwrap();
        assert_eq!(
            told.tenants.as_deref(),
            Some(&["acme".to_owned(), "acme-eu".to_owned()][..])
        );
        assert!(told.serves("acme") && !told.serves("other"));
        let shared = registry
            .register("s1", peer(), &named(2, "shared-1"))
            .unwrap();
        assert!(shared.tenants.is_none());
        assert_eq!(shared.except_tenants, ["acme", "acme-eu"]);
        assert!(!shared.serves("acme") && shared.serves("other"));
        // Without groups, a runner is told nothing and serves everyone.
        let plain = self::registry()
            .register("p", peer(), &at(1, 4, 0))
            .unwrap();
        assert!(plain.tenants.is_none() && plain.except_tenants.is_empty());
    }

    #[tokio::test]
    async fn a_runner_renamed_into_a_group_serves_it_from_its_next_call() {
        let registry = grouped();
        registry
            .register("x", peer(), &named(1, "shared-1"))
            .unwrap();
        assert_eq!(boots(registry.candidates_for("other")), ["x"]);
        let told = registry.register("x", peer(), &named(1, "acme-2")).unwrap();
        assert!(told.serves("acme"));
        assert_eq!(boots(registry.candidates_for("acme")), ["x"]);
        assert!(registry.candidates_for("other").is_empty());
    }

    #[tokio::test]
    async fn every_group_is_counted_even_with_no_runner_here() {
        let registry = grouped();
        assert_eq!(
            registry.live_by_group(),
            [("acme".to_owned(), 0), (SHARED.to_owned(), 0)]
        );
        registry
            .register("s1", peer(), &named(1, "shared-1"))
            .unwrap();
        registry.register("s2", peer(), &at(2, 4, 0)).unwrap();
        registry
            .register("a1", peer(), &named(3, "acme-1"))
            .unwrap();
        assert_eq!(
            registry.live_by_group(),
            [("acme".to_owned(), 1), (SHARED.to_owned(), 2)]
        );
        assert_eq!(registry.groups().group_of_tenant("acme-eu"), "acme");
        assert_eq!(registry.groups().group_of_tenant("other"), SHARED);
    }

    #[test]
    fn groups_that_overlap_or_name_nonsense_are_refused() {
        let refused = |json: serde_json::Value| PlacementGroups::parse(&json.to_string()).is_err();
        assert!(refused(serde_json::json!([
            {"name": "a", "tenants": ["t"], "runners": ["r"]},
            {"name": "b", "tenants": ["t"], "runners": ["q"]},
        ])));
        assert!(refused(serde_json::json!([
            {"name": "a", "tenants": ["t"], "runners": ["r"]},
            {"name": "b", "tenants": ["u"], "runners": ["r"]},
        ])));
        assert!(refused(
            serde_json::json!([{"name": "a", "tenants": ["t"], "runners": ["a/b"]}])
        ));
        assert!(refused(
            serde_json::json!([{"name": "", "tenants": [], "runners": []}])
        ));
        assert!(refused(
            serde_json::json!([{"name": "a", "tenants": [], "runners": [], "extra": 1}])
        ));
        assert!(refused(serde_json::json!({"name": "a"})));
        assert!(PlacementGroups::parse("[]").unwrap().is_empty());
    }

    #[test]
    fn a_tenant_that_is_not_a_path_segment_is_grouped_by_its_segment() {
        let groups = groups(serde_json::json!([
            {"name": "odd", "tenants": ["a/b"], "runners": ["r"]},
        ]));
        let segment = crate::tenant_segment("a/b");
        assert!(groups.eligible(Some("r"), &segment));
        assert!(!groups.eligible(None, &segment));
        assert!(groups.eligible(None, "a-b"));
    }
}
