//! The run's spec: one JSON object the runner (or its helper) writes on the
//! shim's standard input.
//!
//! ```json
//! {
//!   "protocol": 1,
//!   "run": {"execution": "…", "generation": 1, "trace_id": "…"},
//!   "channel": {"endpoint": "https://127.0.0.1:PORT/r/LEASE",
//!               "credential": "…", "trust": {"ca_pem": "…"}},
//!   "artifact": {"component": "/…/component.cwasm"},
//!   "runtime": {"dir": "/…/sandbox"},
//!   "uid": 61000, "gid": 61000,
//!   "guest": {"guest_memory_mib": 64, "wasm_memory_mib": 16, …}
//! }
//! ```
//!
//! Every field is checked, and one not named here is refused: in
//! particular, nothing gives the guest a network of its own. The spec
//! carries the run channel's credential, so nothing here derives `Debug`
//! and nothing prints a spec or its channel.
//!
//! Derived from Fenders' `fenders-shim` and `fenders-node` (Apache-2.0; see
//! NOTICE).
use serde_json::{Map, Value};
use std::path::PathBuf;

/// The largest spec read from standard input.
pub const MAX_SPEC_BYTES: usize = 1024 * 1024;
/// The spec's version.
pub const PROTOCOL: i64 = 1;
/// The largest guest environment `launch` takes, its `NAME=value\0` entries
/// together.
const MAX_GUEST_ENV_BYTES: usize = 16384;

pub struct Spec {
    pub run: Run,
    pub channel: Channel,
    /// The compiled workflow (`.cwasm`), for this sandbox's runtime.
    pub component: PathBuf,
    /// Holds `launch` and `runtime.elf`; the shim's own directory by default.
    pub runtime_dir: Option<PathBuf>,
    /// The uid and gid the run drops to: required when the shim starts as
    /// root, and never root's.
    pub ids: Option<(u32, u32)>,
    pub guest: Guest,
}

pub struct Run {
    pub execution: String,
    pub generation: u64,
    pub trace_id: Option<String>,
}

pub struct Channel {
    /// `https://host[:port][/prefix]`, without a trailing slash.
    pub endpoint: url::Url,
    /// The per-launch bearer credential. Never logged.
    pub credential: String,
    /// PEM certificates the endpoint's chain must lead to.
    pub ca_pem: String,
}

/// The guest's sizing and environment, checked.
pub struct Guest {
    /// The VM's share of one host CPU, in percent.
    pub cpu_percent: u64,
    /// The VM's RAM.
    pub guest_memory_mib: u64,
    /// What the VMM process may use, its guest's RAM included.
    pub host_memory_mib: u64,
    pub lifetime_seconds: u64,
    /// `scheme://host:port`, the origin the guest reaches its run channel at.
    pub host_origin: Option<String>,
    /// The guest's environment as `launch` takes it: `NAME=value\0` each.
    pub environment: Vec<u8>,
}

fn field<'a>(value: &'a Value, name: &str) -> Result<&'a Value, String> {
    value
        .get(name)
        .ok_or_else(|| format!("spec: missing {name}"))
}

fn string(value: &Value, name: &str) -> Result<String, String> {
    field(value, name)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("spec: {name} must be a string"))
}

fn optional_string(value: &Value, name: &str) -> Result<Option<String>, String> {
    match value.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => string(value, name).map(Some),
    }
}

fn only<'a>(
    value: &'a Value,
    allowed: &[&str],
    what: &str,
) -> Result<&'a Map<String, Value>, String> {
    let object = value
        .as_object()
        .ok_or_else(|| format!("spec: {what} must be an object"))?;
    match object.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(unknown) => Err(format!("spec: unknown field {what}.{unknown}")),
        None => Ok(object),
    }
}

fn absolute(value: &Value, name: &str, what: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(string(value, name)?);
    if !path.is_absolute() {
        return Err(format!("spec: {what} must be an absolute path"));
    }
    Ok(path)
}

impl Spec {
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|_| "spec: not JSON".to_owned())?;
        only(
            &value,
            &[
                "protocol", "run", "channel", "artifact", "runtime", "uid", "gid", "guest",
            ],
            "spec",
        )?;
        if field(&value, "protocol")?.as_i64() != Some(PROTOCOL) {
            return Err(format!("spec: protocol must be {PROTOCOL}"));
        }

        let run = field(&value, "run")?;
        only(run, &["execution", "generation", "trace_id"], "run")?;
        let execution = string(run, "execution")?;
        if execution.is_empty()
            || execution.len() > 128
            || !execution
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err("spec: run.execution must be 1-128 of [A-Za-z0-9_-]".into());
        }
        let generation = field(run, "generation")?
            .as_u64()
            .ok_or("spec: run.generation must be a non-negative integer")?;
        let trace_id = optional_string(run, "trace_id")?;
        if trace_id.as_ref().is_some_and(|t| {
            t.is_empty()
                || t.len() > 128
                || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        }) {
            return Err("spec: run.trace_id must be 1-128 of [A-Za-z0-9-]".into());
        }

        let channel = field(&value, "channel")?;
        only(channel, &["endpoint", "credential", "trust"], "channel")?;
        let mut endpoint = url::Url::parse(&string(channel, "endpoint")?)
            .map_err(|_| "spec: channel.endpoint is not a URL".to_owned())?;
        if endpoint.scheme() != "https"
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err("spec: channel.endpoint must be https://host[:port][/path]".into());
        }
        let prefix = endpoint.path().trim_end_matches('/').to_owned();
        endpoint.set_path(&prefix);
        let credential = string(channel, "credential")?;
        if credential.is_empty()
            || credential.len() > 4096
            || !credential.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err("spec: channel.credential must be 1-4096 visible ASCII characters".into());
        }
        let trust = field(channel, "trust")?;
        only(trust, &["ca_pem"], "channel.trust")?;
        let ca_pem = string(trust, "ca_pem")?;

        let artifact = field(&value, "artifact")?;
        only(artifact, &["component"], "artifact")?;
        let component = absolute(artifact, "component", "artifact.component")?;
        let runtime_dir = match value.get("runtime") {
            None | Some(Value::Null) => None,
            Some(runtime) => {
                only(runtime, &["dir"], "runtime")?;
                Some(absolute(runtime, "dir", "runtime.dir")?)
            }
        };
        let id = |name: &str| -> Result<Option<u32>, String> {
            match value.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(v) => v
                    .as_u64()
                    .and_then(|v| u32::try_from(v).ok())
                    .filter(|v| *v != 0)
                    .map(Some)
                    .ok_or_else(|| format!("spec: {name} must be a non-root id")),
            }
        };
        let ids = match (id("uid")?, id("gid")?) {
            (Some(uid), Some(gid)) => Some((uid, gid)),
            (None, None) => None,
            _ => return Err("spec: uid and gid go together".into()),
        };
        let guest =
            Guest::parse(field(&value, "guest")?).map_err(|why| format!("spec: guest: {why}"))?;
        Ok(Self {
            run: Run {
                execution,
                generation,
                trace_id,
            },
            channel: Channel {
                endpoint,
                credential,
                ca_pem,
            },
            component,
            runtime_dir,
            ids,
            guest,
        })
    }
}

/// An integer field within `low..=high`, or `default` when absent.
fn integer(
    guest: &Value,
    name: &str,
    default: Option<u64>,
    low: u64,
    high: u64,
) -> Result<Option<u64>, String> {
    match guest.get(name) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .filter(|n| (low..=high).contains(n))
            .map(Some)
            .ok_or_else(|| format!("{name} must be {low} to {high}")),
    }
}

/// A name the guest's configuration may set: never one of the runtime's
/// own (`RUNTARA_KVM_*`).
fn env_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with("RUNTARA_KVM_")
        && (name.as_bytes()[0].is_ascii_alphabetic() || name.starts_with('_'))
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

/// `scheme://host:port`, lowercase, with the scheme's port when none is
/// given: how the guest runtime names a request's origin.
fn origin(input: &str) -> Result<String, String> {
    let invalid = || "host_origin must be http(s)://host[:port]".to_owned();
    if input.len() > 280 || !input.is_ascii() {
        return Err(invalid());
    }
    let (scheme, authority) = input.split_once("://").ok_or_else(invalid)?;
    let scheme = scheme.to_ascii_lowercase();
    let default = match scheme.as_str() {
        "https" => 443,
        "http" => 80,
        _ => return Err(invalid()),
    };
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => {
            if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            (host, port.parse::<u16>().map_err(|_| invalid())?)
        }
        None => (authority, default),
    };
    let host = host.to_ascii_lowercase();
    if port == 0
        || host.is_empty()
        || host.len() > 253
        || !host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(invalid());
    }
    Ok(format!("{scheme}://{host}:{port}"))
}

impl Guest {
    fn parse(guest: &Value) -> Result<Self, String> {
        only(
            guest,
            &[
                "cpu_percent",
                "guest_memory_mib",
                "host_memory_mib",
                "wasm_memory_mib",
                "fuel",
                "fuel_refuel",
                "instances",
                "table_elements",
                "tables",
                "memories",
                "wasm_stack_kib",
                "lifetime_seconds",
                "host_origin",
                "env",
            ],
            "guest",
        )
        .map_err(|why| why.trim_start_matches("spec: ").to_owned())?;
        let cpu_percent = integer(guest, "cpu_percent", Some(100), 1, 100)?.unwrap_or(100);
        // Guest RAM is mapped in 2 MiB pages, up to the 1 GiB one page
        // directory maps.
        let guest_memory_mib =
            integer(guest, "guest_memory_mib", Some(32), 32, 1024)?.unwrap_or(32);
        if guest_memory_mib % 2 != 0 {
            return Err("guest_memory_mib must be a multiple of 2".into());
        }
        let host_memory_mib = integer(
            guest,
            "host_memory_mib",
            Some(guest_memory_mib + 32),
            guest_memory_mib + 16,
            guest_memory_mib + 480,
        )?
        .unwrap_or(guest_memory_mib + 32);
        // The runtime's 16 MiB, and room for a growing memory to move.
        let wasm_memory_mib = integer(
            guest,
            "wasm_memory_mib",
            Some(4),
            1,
            (guest_memory_mib - 16) / 2,
        )?
        .unwrap_or(4);
        let fuel = integer(guest, "fuel", Some(200_000_000), 10_000, 2_000_000_000)?;
        let lifetime_seconds =
            integer(guest, "lifetime_seconds", Some(300), 1, 86_400)?.unwrap_or(300);
        let refuel = match guest.get("fuel_refuel") {
            None => None,
            Some(value) => match value.as_str() {
                Some("off") => None,
                Some("yield") => Some("yield"),
                _ => return Err("fuel_refuel must be off or yield".into()),
            },
        };
        let host_origin = match guest.get("host_origin") {
            None => None,
            Some(value) => Some(origin(
                value.as_str().ok_or("host_origin must be a string")?,
            )?),
        };

        let empty = Map::new();
        let env = match guest.get("env") {
            None => &empty,
            Some(env) => env.as_object().ok_or("env must be an object")?,
        };
        if env.len() > 32 {
            return Err("env has more than 32 entries".into());
        }
        for (name, value) in env {
            let value = value.as_str().ok_or("env values must be strings")?;
            if !env_name(name) || value.contains('\0') {
                return Err("env names must be [A-Za-z_][A-Za-z0-9_]*, not RUNTARA_KVM_*, and values without NUL".into());
            }
        }
        if serde_json::to_vec(env).map_or(usize::MAX, |bytes| bytes.len()) > 2048 {
            return Err("env is over 2048 bytes".into());
        }

        // The runtime's settings beside the configuration; sorted by name.
        let mut entries: std::collections::BTreeMap<String, String> = env
            .iter()
            .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_owned()))
            .collect();
        let mut set = |name: &str, value: Option<String>| {
            if let Some(value) = value {
                entries.insert(name.to_owned(), value);
            }
        };
        set("RUNTARA_KVM_FUEL", fuel.map(|n| n.to_string()));
        set("RUNTARA_KVM_FUEL_REFUEL", refuel.map(str::to_owned));
        set(
            "RUNTARA_KVM_WASM_MEMORY_BYTES",
            Some((wasm_memory_mib * 1024 * 1024).to_string()),
        );
        set(
            "RUNTARA_KVM_WASM_STACK_BYTES",
            integer(guest, "wasm_stack_kib", None, 512, 65_536)?
                .map(|kib| (kib * 1024).to_string()),
        );
        set("RUNTARA_KVM_HOST_ORIGIN", host_origin.clone());
        for (name, field, high) in [
            ("RUNTARA_KVM_INSTANCES", "instances", 1000),
            ("RUNTARA_KVM_TABLE_ELEMENTS", "table_elements", 1_000_000),
            ("RUNTARA_KVM_TABLES", "tables", 1000),
            ("RUNTARA_KVM_MEMORIES", "memories", 1000),
        ] {
            set(
                name,
                integer(guest, field, None, 1, high)?.map(|n| n.to_string()),
            );
        }
        let mut environment = Vec::new();
        for (name, value) in entries {
            environment.extend_from_slice(format!("{name}={value}\0").as_bytes());
        }
        if environment.len() > MAX_GUEST_ENV_BYTES {
            return Err(format!(
                "the guest's environment is over {MAX_GUEST_ENV_BYTES} bytes"
            ));
        }
        Ok(Self {
            cpu_percent,
            guest_memory_mib,
            host_memory_mib,
            lifetime_seconds,
            host_origin,
            environment,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Value {
        json!({
            "protocol": 1,
            "run": {"execution": "exec-1", "generation": 3, "trace_id": "abc-123"},
            "channel": {
                "endpoint": "https://127.0.0.1:7443/r/lease/",
                "credential": "secret-credential",
                "trust": {"ca_pem": "-----BEGIN CERTIFICATE-----"}
            },
            "artifact": {"component": "/var/lib/run/component.cwasm"},
            "runtime": {"dir": "/opt/sandbox"},
            "uid": 61000, "gid": 61000,
            "guest": {
                "cpu_percent": 100,
                "guest_memory_mib": 64,
                "host_memory_mib": 96,
                "wasm_memory_mib": 24,
                "lifetime_seconds": 60,
                "instances": 1000,
                "host_origin": "http://api.runtara.internal",
                "env": {"A": "b"}
            }
        })
    }

    fn parse(value: &Value) -> Result<Spec, String> {
        Spec::parse(value.to_string().as_bytes())
    }

    fn environment(spec: &Spec) -> Vec<String> {
        String::from_utf8(spec.guest.environment.clone())
            .unwrap()
            .split('\0')
            .filter(|e| !e.is_empty())
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_runners_spec_is_read_whole() {
        let spec = parse(&spec()).unwrap();
        assert_eq!(spec.run.execution, "exec-1");
        assert_eq!(spec.run.generation, 3);
        assert_eq!(
            spec.channel.endpoint.as_str(),
            "https://127.0.0.1:7443/r/lease"
        );
        assert_eq!(spec.ids, Some((61000, 61000)));
        assert_eq!(spec.guest.host_memory_mib, 96);
        assert_eq!(spec.guest.lifetime_seconds, 60);
        assert_eq!(
            spec.guest.host_origin.as_deref(),
            Some("http://api.runtara.internal:80")
        );
        assert_eq!(
            environment(&spec),
            [
                "A=b",
                "RUNTARA_KVM_FUEL=200000000",
                "RUNTARA_KVM_HOST_ORIGIN=http://api.runtara.internal:80",
                "RUNTARA_KVM_INSTANCES=1000",
                "RUNTARA_KVM_WASM_MEMORY_BYTES=25165824",
            ]
        );
    }

    #[test]
    fn no_network_field_is_taken() {
        for field in [
            "tcp_allow",
            "http_allow",
            "http_public_targets",
            "http_trust",
            "dns_server",
            "egress_budget",
            "mode",
            "output",
        ] {
            let mut value = spec();
            value["guest"][field] = json!([]);
            let refused = parse(&value).err().unwrap();
            assert!(refused.contains("unknown field"), "{field}: {refused}");
        }
        let mut value = spec();
        value["launcher"] = json!({});
        assert!(parse(&value).is_err());
    }

    #[test]
    fn what_is_out_of_bounds_is_refused() {
        for (field, value) in [
            ("guest_memory_mib", json!(33)),
            ("guest_memory_mib", json!(2048)),
            ("wasm_memory_mib", json!(25)),
            ("host_memory_mib", json!(64)),
            ("lifetime_seconds", json!(0)),
            ("fuel_refuel", json!("always")),
            ("host_origin", json!("ftp://x")),
            ("host_origin", json!("http://user@x")),
            ("env", json!({"RUNTARA_KVM_FUEL": "1"})),
            ("env", json!({"A": "nul\u{0}"})),
            ("env", json!({"1A": "x"})),
        ] {
            let mut spec = spec();
            spec["guest"][field] = value;
            assert!(parse(&spec).is_err(), "{field}");
        }
        let mut value = spec();
        value["uid"] = json!(0);
        assert!(parse(&value).is_err());
        let mut value = spec();
        value.as_object_mut().unwrap().remove("gid");
        assert!(parse(&value).is_err());
        let mut value = spec();
        value["channel"]["endpoint"] = json!("http://127.0.0.1:1");
        assert!(parse(&value).is_err());
    }

    #[test]
    fn the_server_s_own_guests_refuel_and_have_more_stack() {
        let mut value = spec();
        value["guest"]["fuel_refuel"] = json!("yield");
        value["guest"]["wasm_stack_kib"] = json!(8192);
        let spec = parse(&value).unwrap();
        let environment = environment(&spec);
        assert!(environment.contains(&"RUNTARA_KVM_FUEL_REFUEL=yield".to_owned()));
        assert!(environment.contains(&"RUNTARA_KVM_WASM_STACK_BYTES=8388608".to_owned()));
    }
}
