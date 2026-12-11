// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The placement API: what the server asks of an executor, over mutual TLS.
//!
//! | Call | Purpose |
//! |---|---|
//! | `POST /v1/runs` | place a run: [`Place`] → [`Placed`] |
//! | `GET /v1/runs/{id}?wait_ms=` | the run's [`RunState`], waiting up to `wait_ms` for it to end |
//! | `DELETE /v1/runs/{id}` | stop it |
//! | `POST /v1/prewarm` | hold a workflow ahead of its first run: [`Prewarm`]; optional, a server ignores a 404 |
//! | `GET /v1/runs/{id}/stderr?from=` | the run's guest output, from byte `from` on, once it ended; optional ([`capability::STDERR`]) |
//!
//! A refusal is a [`Refusal`] with a 4xx or 5xx status.
//!
//! And what an executor asks of the server, on the run channel's listener
//! and besides the workflow API it relays for its runs:
//!
//! | Call | Purpose |
//! |---|---|
//! | `GET /executor/v1/artifacts/{sha256}` | the workflow component of the launch whose credential the call carries |
//! | `PUT /executor/v1/executors/{boot}` | this executor is here: [`Registration`] → [`Registered`]. Sent at start and again at the interval answered |
//! | `DELETE /executor/v1/executors/{boot}` | this executor is stopping |
//! | `GET /executor/v1/executors/{boot}/requests?wait_ms=` | a pulling executor's next placement API calls: [`Tunneled`] |
//! | `POST /executor/v1/executors/{boot}/replies` | its answers to them: [`TunneledReply`] |
//!
//! An executor that pulls ([`Registration::pull`]) listens for nothing: it
//! asks the server for the placement API calls meant for it and answers
//! them, so the server reaches it however it is placed (behind NAT, a
//! firewall that admits nothing in). The calls and their answers are the
//! placement API's own, carried the other way.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The run protocol a spec speaks (`runtara-environment`'s `RUN_PROTOCOL`).
pub const RUN_PROTOCOL: u64 = 1;
/// The largest workflow component an executor fetches.
pub const MAX_ARTIFACT_BYTES: usize = 128 * 1024 * 1024;
/// Where, at a run channel's endpoint, an executor fetches a launch's
/// workflow: `{ARTIFACTS_PATH}/{sha256}`.
pub const ARTIFACTS_PATH: &str = "/executor/v1/artifacts";
/// The longest a status call is held open.
pub const MAX_WAIT_MS: u64 = 30_000;

/// Where, at the server's run channel, an executor says it is here:
/// `{EXECUTORS_PATH}/{boot}`.
pub const EXECUTORS_PATH: &str = "/executor/v1/executors";

/// Where, at the server's run channel, an executor gets a new certificate
/// for the key it presents (`POST`, [`CertificateRequest`] for
/// [`IssuedCertificate`]), before its own ends. A server that does not issue
/// executors' certificates answers 404, and its executors' certificates are
/// renewed by hand.
pub const CERTIFICATE_PATH: &str = "/executor/v1/certificate";

/// An executor's request for a new certificate: a PKCS#10 request, PEM, made
/// with the key of the certificate it presents on the call.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertificateRequest {
    pub csr_pem: String,
}

/// The certificate issued for it, PEM.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IssuedCertificate {
    pub certificate_pem: String,
}

/// An executor's id for as long as it runs: 1 to 64 of `[A-Za-z0-9_-]`, new
/// each time it starts.
pub fn valid_boot(boot: &str) -> bool {
    (1..=64).contains(&boot.len())
        && boot
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// `PUT /executor/v1/executors/{boot}`: an executor as it is now. Each call
/// says everything, so a server that started again learns its executors from
/// their next call.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registration {
    /// `https://host:port` at which the server places runs with it. Left
    /// out, the server uses the address the call came from, with `port`.
    #[serde(default)]
    pub address: Option<String>,
    /// The port its placement API listens on.
    pub port: u16,
    /// Runs it takes at once.
    pub max_runs: usize,
    /// Runs it holds now.
    pub running: usize,
    /// The name its placer knows it by: what a placement group lists it as
    /// ([`valid_runner_name`]). Left out, it is in no group: a shared
    /// runner. It is not a credential: who may say it is the deployment's
    /// business (one operator's executors share a certificate; a fleet
    /// tells its nodes apart by their enrolled keys).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// What kind of runner it is and what it can do. Left out (a runner
    /// from before it was asked), a `process` runner that sizes by
    /// `max_runs` alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerDescription>,
    /// It takes its placement API calls by asking for them ([`REQUESTS`]),
    /// not on a listener: `address` and `port` are not used.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pull: bool,
}

/// Where, beside `{EXECUTORS_PATH}/{boot}`, a pulling executor asks for its
/// next placement API calls (`GET`, `?wait_ms=`).
pub const REQUESTS: &str = "requests";
/// Where, beside `{EXECUTORS_PATH}/{boot}`, it answers them (`POST`).
pub const REPLIES: &str = "replies";
/// The longest a pulling executor's ask is held open.
pub const MAX_PULL_WAIT_MS: u64 = 25_000;

/// One placement API call, carried to a pulling executor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tunneled {
    /// Its id, for the answer.
    pub id: u64,
    /// `GET`, `POST` or `DELETE`.
    pub method: String,
    /// The placement API's path and query, as if called directly.
    pub path: String,
    /// The request's body: JSON text, or empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

/// A pulling executor's answer to a [`Tunneled`] call.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunneledReply {
    pub id: u64,
    /// The HTTP status the placement API answered with.
    pub status: u16,
    /// Its body: JSON text, or empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

/// What a runner says it is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerDescription {
    /// Its kind: `process`, `oci`, `kvm`, or another's own.
    pub kind: String,
    /// Its release, for whoever operates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// What keeps one run from another and from the host.
    pub isolation: Isolation,
    /// Memory it gives runs, in MiB. Left out, it sizes by `max_runs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mib: Option<u64>,
    /// CPU it gives runs, in thousandths of a core.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_millis: Option<u64>,
    /// What it does beyond placing runs ([`capability`]). A placer asks
    /// nothing of a runner that does not list it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
}

/// The boundary around one run, weakest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// A sandboxed process (seccomp, Landlock).
    Process,
    /// A container of its own: namespaces and a cgroup.
    Container,
    /// A virtual machine of its own.
    Vm,
}

/// Capabilities a runner may list in [`RunnerDescription::capabilities`].
pub mod capability {
    /// It answers [`super::PREWARM_PATH`].
    pub const PREWARM: &str = "prewarm";
    /// It keeps a run's guest output after the run, for as long as it keeps
    /// the run's state: `GET /v1/runs/{id}/stderr?from=`, text from byte
    /// `from` on.
    pub const STDERR: &str = "stderr";
}

/// A runner's name: 1 to 64 of `[A-Za-z0-9_.-]`.
pub fn valid_runner_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

/// The server's answer to a [`Registration`].
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Registered {
    /// How long until the executor calls again.
    pub heartbeat_ms: u64,
    /// How long without a call until no run is placed with it.
    pub away_after_ms: u64,
    /// The tenants it now serves, as the placer's placement groups say:
    /// those alone, as their path segments in [`Place::tenant`]. Left out,
    /// it is a shared runner, serving every tenant but
    /// [`except_tenants`](Self::except_tenants). Sent on every answer, so a
    /// runner moved between groups learns it on its next call; runs it
    /// already holds go on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenants: Option<Vec<String>>,
    /// For a shared runner, the tenants it must not serve: those that have a
    /// group of their own, whose runs go to that group alone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub except_tenants: Vec<String>,
}

impl Registered {
    /// Whether a runner told this serves `tenant` (a [`Place::tenant`]
    /// segment): the tenant whose work a guest does, its `for_tenant` when
    /// it has one.
    pub fn serves(&self, tenant: &str) -> bool {
        match &self.tenants {
            Some(tenants) => tenants.iter().any(|served| served == tenant),
            None => !self.except_tenants.iter().any(|other| other == tenant),
        }
    }
}

/// The [`Refusal::error`] of a runner asked to place, or prewarm, for a
/// tenant it does not serve. A placer that sees it tries another runner.
pub const TENANT_NOT_SERVED: &str = "tenant_not_served";

/// The name in the server's certificate. Connections are verified against
/// these names, not against the hosts they were reached at, so a deployment
/// names its hosts as it likes.
pub const SERVER_NAME: &str = "runtara-server";
/// The name in the executor's certificate.
pub const EXECUTOR_NAME: &str = "runtara-executor";
/// The name in the API role's certificate, when the server's API and its
/// engine are two processes. It is accepted where the engine listens for the
/// API, and nowhere an executor's is.
pub const API_NAME: &str = "runtara-api";
/// The name in the intake role's certificate, when what receives anonymous
/// traffic is a process of its own (docs/splitting-the-engine.md). The API
/// verifies it where it hands intake a webhook, and the engine accepts it
/// for the few operations intake may ask.
pub const INTAKE_NAME: &str = "runtara-intake";

/// A tenant as a path segment: 1 to 128 of `[A-Za-z0-9_-]`.
pub fn valid_tenant(tenant: &str) -> bool {
    (1..=128).contains(&tenant.len())
        && tenant
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// A SHA-256 as lowercase hex.
pub fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// `POST /v1/runs`.
#[derive(Serialize, Deserialize)]
pub struct Place {
    pub tenant: String,
    /// The workflow's digest: the SHA-256 of its component.
    pub artifact: String,
    pub spec: RunSpec,
    /// The tenant whose work the guest does, when its artifact is kept
    /// under another `tenant` (a compiler, kept once for every tenant): an
    /// executor that keeps tenants apart places it as this one's. Left out,
    /// it works for `tenant`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub for_tenant: Option<String>,
    /// How long, at most, to wait for a slot before refusing for capacity;
    /// left out, the executor's own wait. A server with another executor to
    /// try sends 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot_wait_ms: Option<u64>,
    /// What the guest needs beyond a run's usual: set for the server's own
    /// guests (the workflow compiler, the validator), which recurse deep on a
    /// large workflow and compute for long without yielding to I/O. Here
    /// rather than in the [`RunSpec`] so that a runner that knows nothing of
    /// it ignores it; one whose guests are given more than this already
    /// (`runtara-run`) has nothing to do.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<GuestLimits>,
}

/// A guest's needs beyond a run's usual ([`Place::limits`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestLimits {
    /// The WebAssembly stack it needs, in KiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm_stack_kib: Option<u64>,
    /// A runner that meters a guest's instructions refills it each time it
    /// yields, bounding it by its lifetime rather than by a count.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refuel_on_yield: bool,
}

/// What the server's own guests are placed with.
pub const PLATFORM_GUEST_LIMITS: GuestLimits = GuestLimits {
    wasm_stack_kib: Some(8192),
    refuel_on_yield: true,
};

/// `POST /v1/prewarm`: hold `tenant`'s workflow `artifact` ahead of its
/// first run, fetched over `channel` (whose credential opens that workflow
/// alone) and made ready as a placed run's would be, so its first run does
/// not wait for it. Answered 202 at once; what becomes of it is the
/// executor's. An executor that does not prewarm answers 404, and the
/// server goes on without it.
#[derive(Serialize, Deserialize)]
pub struct Prewarm {
    pub tenant: String,
    /// The workflow's digest: the SHA-256 of its component.
    pub artifact: String,
    pub channel: Channel,
}

/// Where an executor is offered a workflow ahead of its first run.
pub const PREWARM_PATH: &str = "/v1/prewarm";

/// A placed run.
#[derive(Debug, Serialize, Deserialize)]
pub struct Placed {
    pub run: String,
}

/// A run as its executor sees it. What the run's outcome is, the run posted
/// to the server; this is what became of its process.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum RunState {
    Running,
    /// Its process exited with this code.
    Exited {
        code: i64,
    },
    /// It was killed, stopped, or could not be started.
    Failed {
        reason: String,
    },
    /// It is not running and did not end: its host was lost, or refused it
    /// after taking it (no room, no disk). The server recovers it, as it
    /// does a run whose executor went away. Sent only by an executor that
    /// places runs elsewhere and can tell; runtara's own does not.
    Lost {
        reason: String,
    },
}

/// Why a call was refused.
#[derive(Debug, Serialize, Deserialize)]
pub struct Refusal {
    /// `invalid`, `not_found`, `capacity`, [`TENANT_NOT_SERVED`] or
    /// `internal`.
    pub error: String,
    pub message: String,
}

/// A run's spec: what the guest may use, and the run protocol's fields, which
/// `runtara-environment`'s `RunChannel::attach` adds. It holds the launch's
/// credential, so it is never logged and has no `Debug`.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunSpec {
    pub protocol: u64,
    pub run: RunIdentity,
    pub channel: Channel,
    /// The guest's linear memory, summed over its memories.
    pub wasm_memory_bytes: u64,
    /// How long the guest may run.
    pub lifetime_seconds: u64,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Set for a dry run: the guest's process links
    /// `runtara:dry-run/mocks` (answered over the run's workflow API, so the
    /// mocks never come here) and seeds its randomness. A run without it
    /// cannot link a dry-run artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<DryRun>,
}

/// What a dry run's process is told of it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DryRun {
    /// The seed its `wasi:random` draws from.
    pub seed: u64,
}

/// Which launch a run is.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunIdentity {
    pub execution: String,
    pub generation: u64,
    #[serde(default)]
    pub trace_id: Option<String>,
}

/// Where a run's workflow API calls go, and as whom.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Channel {
    /// `https://host:port`.
    pub endpoint: String,
    /// The launch's bearer credential.
    pub credential: String,
    pub trust: Trust,
}

/// How the run channel's endpoint is verified.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trust {
    /// The only roots trusted for it.
    pub ca_pem: String,
    /// The SHA-256 of its certificate's public key, lowercase hex.
    #[serde(default)]
    pub pin: Option<String>,
    /// The name its certificate is for, when not the endpoint's host.
    #[serde(default)]
    pub server_name: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tenant_is_a_plain_path_segment() {
        assert!(valid_tenant("org_1-a"));
        assert!(!valid_tenant(""));
        assert!(!valid_tenant("a/b"));
        assert!(!valid_tenant(".."));
        assert!(!valid_tenant(&"a".repeat(129)));
    }

    #[test]
    fn a_boot_is_a_plain_path_segment_without_a_colon() {
        assert!(valid_boot("0a1b-2c_3d"));
        assert!(!valid_boot(""));
        assert!(!valid_boot("a:b"));
        assert!(!valid_boot(&"a".repeat(65)));
    }

    #[test]
    fn a_digest_is_lowercase_hex() {
        assert!(valid_digest(&"0a".repeat(32)));
        assert!(!valid_digest(&"0A".repeat(32)));
        assert!(!valid_digest("0a"));
    }

    #[test]
    fn a_runner_serves_its_group_or_else_every_tenant_without_one() {
        let grouped = Registered {
            tenants: Some(vec!["acme".into(), "acme-eu".into()]),
            ..Registered::default()
        };
        assert!(grouped.serves("acme"));
        assert!(grouped.serves("acme-eu"));
        assert!(!grouped.serves("other"));
        let shared = Registered {
            except_tenants: vec!["acme".into()],
            ..Registered::default()
        };
        assert!(!shared.serves("acme"));
        assert!(shared.serves("other"));
        assert!(Registered::default().serves("anyone"));
        // An empty group serves no one.
        let empty = Registered {
            tenants: Some(Vec::new()),
            ..Registered::default()
        };
        assert!(!empty.serves("acme"));
    }

    #[test]
    fn a_registration_from_before_names_reads_and_a_new_one_round_trips() {
        let old: Registration = serde_json::from_value(serde_json::json!({
            "port": 7443, "max_runs": 4, "running": 0,
        }))
        .unwrap();
        assert!(old.name.is_none() && old.runner.is_none());
        let new: Registration = serde_json::from_value(serde_json::json!({
            "port": 7443, "max_runs": 4, "running": 0, "name": "exec-a",
            "runner": {"kind": "process", "isolation": "process", "capabilities": ["prewarm"]},
        }))
        .unwrap();
        assert_eq!(new.name.as_deref(), Some("exec-a"));
        let runner = new.runner.unwrap();
        assert_eq!(runner.isolation, Isolation::Process);
        assert!(Isolation::Vm > Isolation::Container && Isolation::Container > Isolation::Process);
        // An answer from a server before groups leaves the runner shared.
        let answer: Registered = serde_json::from_value(
            serde_json::json!({"heartbeat_ms": 5000, "away_after_ms": 15000}),
        )
        .unwrap();
        assert!(answer.tenants.is_none() && answer.serves("anyone"));
    }

    #[test]
    fn a_placement_without_limits_reads_and_one_with_them_round_trips() {
        let spec = serde_json::json!({
            "protocol": 1,
            "run": {"execution": "l", "generation": 1},
            "channel": {"endpoint": "https://s", "credential": "c", "trust": {"ca_pem": ""}},
            "wasm_memory_bytes": 1, "lifetime_seconds": 1,
        });
        let plain: Place = serde_json::from_value(serde_json::json!({
            "tenant": "t", "artifact": "a", "spec": spec,
        }))
        .unwrap();
        assert!(plain.limits.is_none());
        let limited: Place = serde_json::from_value(serde_json::json!({
            "tenant": "t", "artifact": "a", "spec": spec,
            "limits": {"wasm_stack_kib": 8192, "refuel_on_yield": true},
        }))
        .unwrap();
        assert_eq!(limited.limits, Some(PLATFORM_GUEST_LIMITS));
        assert_eq!(
            serde_json::to_value(GuestLimits::default()).unwrap(),
            serde_json::json!({})
        );
    }

    #[test]
    fn a_pulling_executor_says_so_and_its_calls_round_trip() {
        let pulling: Registration = serde_json::from_value(serde_json::json!({
            "port": 0, "max_runs": 4, "running": 0, "pull": true,
        }))
        .unwrap();
        assert!(pulling.pull);
        let pushed: Registration = serde_json::from_value(serde_json::json!({
            "port": 7443, "max_runs": 4, "running": 0,
        }))
        .unwrap();
        assert!(!pushed.pull);
        assert!(serde_json::to_value(&pushed).unwrap().get("pull").is_none());
        let call = Tunneled {
            id: 7,
            method: "DELETE".into(),
            path: "/v1/runs/r1".into(),
            body: String::new(),
        };
        let text = serde_json::to_string(&call).unwrap();
        assert!(!text.contains("body"));
        assert_eq!(serde_json::from_str::<Tunneled>(&text).unwrap(), call);
    }

    #[test]
    fn a_runner_name_is_a_plain_label() {
        assert!(valid_runner_name("exec-a.eu_1"));
        assert!(!valid_runner_name(""));
        assert!(!valid_runner_name("a/b"));
        assert!(!valid_runner_name(&"a".repeat(65)));
    }

    #[test]
    fn a_lost_run_reads_as_one() {
        let state: RunState =
            serde_json::from_value(serde_json::json!({"state": "lost", "reason": "node gone"}))
                .unwrap();
        assert_eq!(
            state,
            RunState::Lost {
                reason: "node gone".into()
            }
        );
    }

    #[test]
    fn a_spec_with_a_field_it_does_not_know_is_refused() {
        let spec = serde_json::json!({
            "protocol": 1,
            "run": {"execution": "l", "generation": 1},
            "channel": {"endpoint": "https://s", "credential": "c", "trust": {"ca_pem": ""}},
            "wasm_memory_bytes": 1, "lifetime_seconds": 1, "tcp_allow": ["1.2.3.4:5"],
        });
        assert!(serde_json::from_value::<RunSpec>(spec).is_err());
    }
}
