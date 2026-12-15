// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Within-tenant permission sets for workflow runs and standalone launches.
//!
//! See `docs/run-permissions.md`. A permission set narrows what a run may
//! reach inside its tenant (child starts, signals, control commands,
//! connections, unauthenticated public HTTP, and control reads). Absence of a
//! permission set — or [`RunPermissions::unrestricted`] — means full tenant
//! authority, matching existing behaviour.
//!
//! Narrowing is strictly monotonic: [`RunPermissions::narrow`] computes the
//! intersection of a parent's set and a child's requested narrowing, so a
//! child can never widen what its parent holds.

use std::collections::BTreeSet;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// Maximum entries allowed in any single allow/deny list (`ids`, `spaces`,
/// `tags`, `allowHosts`, `actionKeys`).
pub const MAX_LIST_ENTRIES: usize = 512;

/// Maximum byte length of a single identifier, host, or action key entry.
pub const MAX_ENTRY_BYTES: usize = 256;

/// Maximum number of stacked scope rules in a single permission chain.
pub const MAX_CHAIN_RULES: usize = 32;

/// One side (`allow` or `deny`) of a space/tag/id [`ScopeRule`].
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(default, deny_unknown_fields)]
pub struct ScopePart {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
}

impl ScopePart {
    pub fn is_empty(&self) -> bool {
        self.spaces.is_empty() && self.tags.is_empty() && self.ids.is_empty()
    }

    pub fn uses_spaces_or_tags(&self) -> bool {
        !self.spaces.is_empty() || !self.tags.is_empty()
    }

    pub fn matches_id(&self, id: &str) -> bool {
        self.ids.iter().any(|candidate| candidate == id)
    }

    pub fn validate(&self, context: &str) -> Result<(), String> {
        validate_id_list(&self.spaces, &format!("{context}.spaces"))?;
        validate_id_list(&self.tags, &format!("{context}.tags"))?;
        validate_id_list(&self.ids, &format!("{context}.ids"))?;
        Ok(())
    }

    fn normalized(&self) -> Self {
        Self {
            spaces: dedup_sorted(&self.spaces),
            tags: dedup_sorted(&self.tags),
            ids: dedup_sorted(&self.ids),
        }
    }
}

/// Space/tag/id allow-and-deny rule, matching `control/list-workflows`'s
/// `ToolScope` shape.
///
/// A target is admitted when `allow` matches it and `deny` does not: `deny`
/// wins, and an empty `allow` admits nothing.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(default, deny_unknown_fields)]
pub struct ScopeRule {
    #[serde(default)]
    pub allow: ScopePart,
    #[serde(default, skip_serializing_if = "ScopePart::is_empty")]
    pub deny: ScopePart,
}

impl ScopeRule {
    /// A rule admitting nothing.
    pub fn none() -> Self {
        Self::default()
    }

    /// A rule admitting only the exact IDs given.
    pub fn only_ids(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            allow: ScopePart {
                spaces: Vec::new(),
                tags: Vec::new(),
                ids: dedup_sorted_iter(ids),
            },
            deny: ScopePart::default(),
        }
    }

    pub fn uses_spaces_or_tags(&self) -> bool {
        self.allow.uses_spaces_or_tags() || self.deny.uses_spaces_or_tags()
    }

    /// Evaluate a rule that uses only `ids` (no `spaces` or `tags`).
    pub fn admits_id_only(&self, id: &str) -> bool {
        debug_assert!(!self.uses_spaces_or_tags());
        self.allow.matches_id(id) && !self.deny.matches_id(id)
    }

    /// Evaluate this rule for `id`, delegating space/tag checks to `matches_part`.
    ///
    /// `matches_part` receives a [`ScopePart`] and should return whether the
    /// target's space or tags match `part.spaces` or `part.tags`.
    pub fn admits_with<F>(&self, id: &str, mut matches_part: F) -> bool
    where
        F: FnMut(&ScopePart) -> bool,
    {
        let allowed = self.allow.matches_id(id)
            || (self.allow.uses_spaces_or_tags() && matches_part(&self.allow));
        if !allowed {
            return false;
        }
        let denied = self.deny.matches_id(id)
            || (self.deny.uses_spaces_or_tags() && matches_part(&self.deny));
        !denied
    }

    pub fn validate(&self, context: &str) -> Result<(), String> {
        self.allow.validate(&format!("{context}.allow"))?;
        self.deny.validate(&format!("{context}.deny"))?;
        Ok(())
    }

    fn normalized(&self) -> Self {
        Self {
            allow: self.allow.normalized(),
            deny: self.deny.normalized(),
        }
    }
}

/// Which workflows a run may start (`control/start` and published workflow-agent
/// child runs) and list via `control/list-workflows`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum StartPermission {
    /// Whole tenant (today's behaviour).
    #[default]
    Any,
    /// Conjunction of scope rules: every rule must admit the target workflow.
    Rules(Vec<ScopeRule>),
}

impl StartPermission {
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    pub fn rule(rule: ScopeRule) -> Self {
        Self::Rules(vec![rule.normalized()])
    }

    pub fn none() -> Self {
        Self::Rules(vec![ScopeRule::none()])
    }

    /// Every rule in the conjunction; empty means unrestricted (`Any`).
    pub fn rules(&self) -> &[ScopeRule] {
        match self {
            Self::Any => &[],
            Self::Rules(rules) => rules,
        }
    }

    /// Monotonic intersection: the child is admitted only if both `self` and
    /// `child` admit it.
    pub fn narrow(&self, child: &Self) -> Self {
        match (self, child) {
            (Self::Any, other) | (other, Self::Any) => other.clone(),
            (Self::Rules(parent), Self::Rules(narrowing)) => {
                Self::Rules(merge_rule_chains(parent, narrowing))
            }
        }
    }

    /// Evaluate against `id` using `matches_part` for space/tag membership.
    pub fn admits_with<F>(&self, id: &str, mut matches_part: F) -> bool
    where
        F: FnMut(&ScopePart) -> bool,
    {
        match self {
            Self::Any => true,
            Self::Rules(rules) => rules
                .iter()
                .all(|rule| rule.admits_with(id, |part| matches_part(part))),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Any => Ok(()),
            Self::Rules(rules) => validate_rule_chain(rules, "start"),
        }
    }
}

impl Serialize for StartPermission {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Any => serializer.serialize_str("any"),
            Self::Rules(rules) if rules.len() == 1 => rules[0].serialize(serializer),
            Self::Rules(rules) => {
                #[derive(Serialize)]
                struct All<'a> {
                    all: &'a [ScopeRule],
                }
                All { all: rules }.serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for StartPermission {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(s) if s == "any" => Ok(Self::Any),
            Value::String(other) => Err(serde::de::Error::custom(format!(
                "invalid start permission `{other}` (expected \"any\" or a scope rule)"
            ))),
            Value::Object(map) => deserialize_scope_object(map, "start")
                .map(Self::Rules)
                .map_err(serde::de::Error::custom),
            _ => Err(serde::de::Error::custom(
                "start permission must be \"any\" or a scope rule object",
            )),
        }
    }
}

/// Which tenant connections a run may use across all connection-bearing
/// workflow API endpoints (`describe_connection`, `http`, `http_streamed`,
/// `sql`, `presign`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum ConnectionsPermission {
    /// Whole tenant (today's behaviour).
    #[default]
    Any,
    /// Snapshot the connection IDs statically referenced by the workflow
    /// version at launch. Resolved to [`Self::Rules`] before execution; an
    /// unresolved `Declared` fails closed.
    Declared,
    /// Conjunction of scope rules: every rule must admit the target connection.
    Rules(Vec<ScopeRule>),
}

impl ConnectionsPermission {
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    pub fn rule(rule: ScopeRule) -> Self {
        Self::Rules(vec![rule.normalized()])
    }

    pub fn only_ids(ids: impl IntoIterator<Item = String>) -> Self {
        Self::Rules(vec![ScopeRule::only_ids(ids)])
    }

    pub fn none() -> Self {
        Self::Rules(vec![ScopeRule::none()])
    }

    pub fn rules(&self) -> &[ScopeRule] {
        match self {
            Self::Any | Self::Declared => &[],
            Self::Rules(rules) => rules,
        }
    }

    /// Resolve [`Self::Declared`] to an explicit `ids` rule using the workflow
    /// version's statically referenced connection IDs.
    pub fn resolve_declared(&self, declared_ids: impl IntoIterator<Item = String>) -> Self {
        match self {
            Self::Declared => Self::only_ids(declared_ids),
            other => other.clone(),
        }
    }

    /// Monotonic intersection. Call [`Self::resolve_declared`] on `child` (and
    /// `self` if ever needed) before narrowing when `Declared` is used; if an
    /// unresolved `Declared` is encountered, it fails closed to admitting
    /// nothing.
    pub fn narrow(&self, child: &Self) -> Self {
        match (self, child) {
            (Self::Any, Self::Declared) | (Self::Declared, Self::Any) => Self::Declared,
            (Self::Declared, _) | (_, Self::Declared) => Self::none(),
            (Self::Any, other) | (other, Self::Any) => other.clone(),
            (Self::Rules(parent), Self::Rules(narrowing)) => {
                Self::Rules(merge_rule_chains(parent, narrowing))
            }
        }
    }

    /// Fast-path decision using only `connection_id`, avoiding database lookups
    /// whenever possible.
    ///
    /// Returns:
    /// - `Some(true)` if the connection is definitely allowed (`Any`, or all
    ///   rules are `ids`-only and admit `connection_id`).
    /// - `Some(false)` if the connection is definitely denied (unresolved
    ///   `Declared`, any rule denies `connection_id` by id, or all rules are
    ///   `ids`-only and at least one does not admit it).
    /// - `None` if at least one rule references `spaces` or `tags` and needs
    ///   space/tag metadata to decide.
    pub fn fast_check_id(&self, connection_id: &str) -> Option<bool> {
        match self {
            Self::Any => Some(true),
            // Unresolved `Declared` always fails closed.
            Self::Declared => Some(false),
            Self::Rules(rules) => {
                if rules.is_empty() {
                    return Some(false);
                }
                if rules.iter().any(|rule| rule.deny.matches_id(connection_id)) {
                    return Some(false);
                }
                if rules.iter().all(|rule| !rule.uses_spaces_or_tags()) {
                    return Some(rules.iter().all(|rule| rule.admits_id_only(connection_id)));
                }
                None
            }
        }
    }

    /// Full evaluation for `connection_id` with a space/tag matcher.
    pub fn admits_with<F>(&self, connection_id: &str, mut matches_part: F) -> bool
    where
        F: FnMut(&ScopePart) -> bool,
    {
        match self {
            Self::Any => true,
            Self::Declared => false,
            Self::Rules(rules) => {
                !rules.is_empty()
                    && rules
                        .iter()
                        .all(|rule| rule.admits_with(connection_id, |part| matches_part(part)))
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Any | Self::Declared => Ok(()),
            Self::Rules(rules) => validate_rule_chain(rules, "connections"),
        }
    }
}

impl Serialize for ConnectionsPermission {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Any => serializer.serialize_str("any"),
            Self::Declared => serializer.serialize_str("declared"),
            Self::Rules(rules) if rules.len() == 1 => rules[0].serialize(serializer),
            Self::Rules(rules) => {
                #[derive(Serialize)]
                struct All<'a> {
                    all: &'a [ScopeRule],
                }
                All { all: rules }.serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for ConnectionsPermission {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(s) if s == "any" => Ok(Self::Any),
            Value::String(s) if s == "declared" => Ok(Self::Declared),
            Value::String(other) => Err(serde::de::Error::custom(format!(
                "invalid connections permission `{other}` (expected \"any\", \"declared\", or a scope rule)"
            ))),
            Value::Object(map) => deserialize_scope_object(map, "connections")
                .map(Self::Rules)
                .map_err(serde::de::Error::custom),
            _ => Err(serde::de::Error::custom(
                "connections permission must be \"any\", \"declared\", or a scope rule object",
            )),
        }
    }
}

/// Which unauthenticated public HTTP hosts (`OutboundDestination::Public`) a
/// run may contact.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum PublicHttpPermission {
    /// Any non-private host (today's behaviour).
    #[default]
    Any,
    /// No unauthenticated public HTTP requests at all.
    None,
    /// Only exact normalized hostnames in this set (case-insensitive ASCII).
    AllowHosts(Vec<String>),
}

impl PublicHttpPermission {
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    /// Monotonic intersection.
    pub fn narrow(&self, child: &Self) -> Self {
        match (self, child) {
            (Self::Any, other) | (other, Self::Any) => other.clone(),
            (Self::None, _) | (_, Self::None) => Self::None,
            (Self::AllowHosts(parent), Self::AllowHosts(narrowing)) => {
                let allowed: BTreeSet<String> =
                    narrowing.iter().filter_map(|h| normalize_host(h)).collect();
                let intersected: Vec<String> = parent
                    .iter()
                    .filter_map(|h| normalize_host(h))
                    .filter(|h| allowed.contains(h))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if intersected.is_empty() {
                    Self::None
                } else {
                    Self::AllowHosts(intersected)
                }
            }
        }
    }

    /// Whether an already-parsed hostname (e.g. from `url::Url::host_str`) is
    /// allowed.
    pub fn allows_host(&self, host: &str) -> bool {
        match self {
            Self::Any => true,
            Self::None => false,
            Self::AllowHosts(hosts) => {
                let Some(target) = normalize_host(host) else {
                    return false;
                };
                hosts
                    .iter()
                    .filter_map(|h| normalize_host(h))
                    .any(|allowed| allowed == target)
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let Self::AllowHosts(hosts) = self else {
            return Ok(());
        };
        if hosts.len() > MAX_LIST_ENTRIES {
            return Err(format!(
                "publicHttp.allowHosts has more than {MAX_LIST_ENTRIES} entries"
            ));
        }
        for host in hosts {
            if normalize_host(host).is_none() {
                return Err(format!("publicHttp.allowHosts: invalid host `{host}`"));
            }
        }
        Ok(())
    }
}

impl Serialize for PublicHttpPermission {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Any => serializer.serialize_str("any"),
            Self::None => serializer.serialize_str("none"),
            Self::AllowHosts(hosts) => {
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct AllowHosts<'a> {
                    allow_hosts: &'a [String],
                }
                AllowHosts { allow_hosts: hosts }.serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for PublicHttpPermission {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(s) if s == "any" => Ok(Self::Any),
            Value::String(s) if s == "none" => Ok(Self::None),
            Value::String(other) => Err(serde::de::Error::custom(format!(
                "invalid publicHttp permission `{other}` (expected \"any\", \"none\", or {{\"allowHosts\": [...]}})"
            ))),
            Value::Object(_) => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct AllowHosts {
                    allow_hosts: Vec<String>,
                }
                let parsed: AllowHosts =
                    serde_json::from_value(value).map_err(serde::de::Error::custom)?;
                let mut normalized = Vec::with_capacity(parsed.allow_hosts.len());
                for host in &parsed.allow_hosts {
                    let Some(norm) = normalize_host(host) else {
                        return Err(serde::de::Error::custom(format!(
                            "publicHttp.allowHosts: invalid host `{host}`"
                        )));
                    };
                    normalized.push(norm);
                }
                let normalized: Vec<String> = normalized
                    .into_iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if normalized.is_empty() {
                    Ok(Self::None)
                } else {
                    Ok(Self::AllowHosts(normalized))
                }
            }
            _ => Err(serde::de::Error::custom(
                "publicHttp permission must be \"any\", \"none\", or {\"allowHosts\": [...]}",
            )),
        }
    }
}

/// Which `control/send-signal` targets a run may reach.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub enum SignalPermission {
    /// Lineage (children and ancestors) plus any opted-in `action.key` in the
    /// tenant (today's behaviour).
    #[default]
    Any,
    /// Children and ancestors only; blocks cross-run `action.key` signaling.
    Lineage,
    /// Lineage (when `lineage` is true) plus only the listed `action.key`
    /// values.
    Scoped {
        lineage: bool,
        action_keys: Vec<String>,
    },
    /// No `send-signal` calls allowed.
    None,
}

impl SignalPermission {
    pub fn is_any(&self) -> bool {
        matches!(self, Self::Any)
    }

    pub fn allows_lineage(&self) -> bool {
        match self {
            Self::Any | Self::Lineage => true,
            Self::Scoped { lineage, .. } => *lineage,
            Self::None => false,
        }
    }

    pub fn allows_action_key(&self, action_key: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Lineage | Self::None => false,
            Self::Scoped { action_keys, .. } => action_keys.iter().any(|k| k == action_key),
        }
    }

    /// Monotonic intersection.
    pub fn narrow(&self, child: &Self) -> Self {
        match (self, child) {
            (Self::Any, other) | (other, Self::Any) => other.clone(),
            (Self::None, _) | (_, Self::None) => Self::None,
            (Self::Lineage, Self::Lineage) => Self::Lineage,
            (Self::Lineage, Self::Scoped { lineage: true, .. })
            | (Self::Scoped { lineage: true, .. }, Self::Lineage) => Self::Lineage,
            (Self::Lineage, Self::Scoped { lineage: false, .. })
            | (Self::Scoped { lineage: false, .. }, Self::Lineage) => Self::None,
            (
                Self::Scoped {
                    lineage: la,
                    action_keys: ka,
                },
                Self::Scoped {
                    lineage: lb,
                    action_keys: kb,
                },
            ) => {
                let lineage = *la && *lb;
                let kb_set: BTreeSet<&str> = kb.iter().map(String::as_str).collect();
                let action_keys: Vec<String> = ka
                    .iter()
                    .filter(|k| kb_set.contains(k.as_str()))
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                if !lineage && action_keys.is_empty() {
                    Self::None
                } else if lineage && action_keys.is_empty() {
                    Self::Lineage
                } else {
                    Self::Scoped {
                        lineage,
                        action_keys,
                    }
                }
            }
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        let Self::Scoped { action_keys, .. } = self else {
            return Ok(());
        };
        validate_id_list(action_keys, "signal.actionKeys")
    }
}

impl Serialize for SignalPermission {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Any => serializer.serialize_str("any"),
            Self::Lineage => serializer.serialize_str("lineage"),
            Self::None => serializer.serialize_str("none"),
            Self::Scoped {
                lineage,
                action_keys,
            } => {
                #[derive(Serialize)]
                #[serde(rename_all = "camelCase")]
                struct Scoped<'a> {
                    lineage: bool,
                    action_keys: &'a [String],
                }
                Scoped {
                    lineage: *lineage,
                    action_keys,
                }
                .serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for SignalPermission {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        match value {
            Value::String(s) if s == "any" => Ok(Self::Any),
            Value::String(s) if s == "lineage" => Ok(Self::Lineage),
            Value::String(s) if s == "none" => Ok(Self::None),
            Value::String(other) => Err(serde::de::Error::custom(format!(
                "invalid signal permission `{other}` (expected \"any\", \"lineage\", \"none\", or {{\"lineage\": bool, \"actionKeys\": [...]}})"
            ))),
            Value::Object(_) => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Scoped {
                    #[serde(default)]
                    lineage: bool,
                    #[serde(default)]
                    action_keys: Vec<String>,
                }
                let parsed: Scoped =
                    serde_json::from_value(value).map_err(serde::de::Error::custom)?;
                let action_keys = dedup_sorted(&parsed.action_keys);
                if !parsed.lineage && action_keys.is_empty() {
                    Ok(Self::None)
                } else if parsed.lineage && action_keys.is_empty() {
                    Ok(Self::Lineage)
                } else {
                    Ok(Self::Scoped {
                        lineage: parsed.lineage,
                        action_keys,
                    })
                }
            }
            _ => Err(serde::de::Error::custom(
                "signal permission must be \"any\", \"lineage\", \"none\", or an object",
            )),
        }
    }
}

/// Whether a run may invoke `cancel`, `pause`, or `resume` on direct children.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ControlPermission {
    /// Direct children only (today's behaviour).
    #[default]
    Children,
    /// No `cancel`, `pause`, or `resume`.
    None,
}

impl ControlPermission {
    pub fn is_children(&self) -> bool {
        matches!(self, Self::Children)
    }

    pub fn allows_children(self) -> bool {
        matches!(self, Self::Children)
    }

    pub fn narrow(self, child: Self) -> Self {
        match (self, child) {
            (Self::Children, Self::Children) => Self::Children,
            _ => Self::None,
        }
    }
}

/// Which workflows a run may inspect via tenant-wide control reads
/// (`query-workflow-runs`, `get-latest-run`, `list-workflows`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReadsPermission {
    /// Whole tenant, read-only (today's behaviour).
    #[default]
    Tenant,
    /// Only the run's own lineage (blocks tenant-wide workflow reads).
    Lineage,
}

impl ReadsPermission {
    pub fn is_tenant(&self) -> bool {
        matches!(self, Self::Tenant)
    }

    pub fn allows_tenant_reads(self) -> bool {
        matches!(self, Self::Tenant)
    }

    pub fn narrow(self, child: Self) -> Self {
        match (self, child) {
            (Self::Tenant, Self::Tenant) => Self::Tenant,
            _ => Self::Lineage,
        }
    }
}

/// Complete permission set attached to a run or standalone launch.
///
/// The default is completely unrestricted (today's tenant-wide authority) so
/// runs without a permission set behave identically to before.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct RunPermissions {
    #[serde(default, skip_serializing_if = "StartPermission::is_any")]
    pub start: StartPermission,
    #[serde(default, skip_serializing_if = "SignalPermission::is_any")]
    pub signal: SignalPermission,
    #[serde(default, skip_serializing_if = "ControlPermission::is_children")]
    pub control: ControlPermission,
    #[serde(default, skip_serializing_if = "ConnectionsPermission::is_any")]
    pub connections: ConnectionsPermission,
    #[serde(default, skip_serializing_if = "PublicHttpPermission::is_any")]
    pub public_http: PublicHttpPermission,
    #[serde(default, skip_serializing_if = "ReadsPermission::is_tenant")]
    pub reads: ReadsPermission,
}

#[cfg(feature = "utoipa")]
impl utoipa::PartialSchema for RunPermissions {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .description(Some(
                "Optional within-tenant permission narrowing for a run (see docs/run-permissions.md). \
                 Omitted fields default to full tenant authority.",
            ))
            .into()
    }
}

#[cfg(feature = "utoipa")]
impl utoipa::ToSchema for RunPermissions {
    fn name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("RunPermissions")
    }
}

impl RunPermissions {
    /// Full tenant authority (identical to no permission set).
    pub fn unrestricted() -> Self {
        Self::default()
    }

    /// Whether every field is at its unrestricted default.
    pub fn is_unrestricted(&self) -> bool {
        self.start.is_any()
            && self.signal.is_any()
            && self.control.is_children()
            && self.connections.is_any()
            && self.public_http.is_any()
            && self.reads.is_tenant()
    }

    /// Return `None` when unrestricted (suitable for nullable DB storage).
    pub fn into_narrowed(self) -> Option<Self> {
        if self.is_unrestricted() {
            None
        } else {
            Some(self)
        }
    }

    /// Resolve `connections: "declared"` to an explicit `ids` rule using the
    /// workflow version's statically referenced connection IDs.
    pub fn resolve_declared_connections(
        &self,
        declared_ids: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut out = self.clone();
        out.connections = self.connections.resolve_declared(declared_ids);
        out
    }

    /// Monotonic intersection of a parent's permission set with a child's
    /// requested narrowing. The result is never wider than `self` or `child`.
    pub fn narrow(&self, child: &Self) -> Self {
        Self {
            start: self.start.narrow(&child.start),
            signal: self.signal.narrow(&child.signal),
            control: self.control.narrow(child.control),
            connections: self.connections.narrow(&child.connections),
            public_http: self.public_http.narrow(&child.public_http),
            reads: self.reads.narrow(child.reads),
        }
    }

    /// Validate all fields, bounds, and syntax.
    pub fn validate(&self) -> Result<(), String> {
        self.start.validate()?;
        self.signal.validate()?;
        self.connections.validate()?;
        self.public_http.validate()?;
        Ok(())
    }
}

fn deserialize_scope_object(
    map: Map<String, Value>,
    field: &str,
) -> Result<Vec<ScopeRule>, String> {
    if map.contains_key("all") {
        if map.len() != 1 {
            return Err(format!(
                "{field}: `all` cannot be combined with `allow` or `deny`"
            ));
        }
        let rules: Vec<ScopeRule> =
            serde_json::from_value(map.get("all").cloned().unwrap_or(Value::Null))
                .map_err(|e| format!("{field}.all: {e}"))?;
        if rules.is_empty() {
            return Err(format!("{field}.all must not be empty"));
        }
        Ok(rules.into_iter().map(|r| r.normalized()).collect())
    } else {
        let rule: ScopeRule =
            serde_json::from_value(Value::Object(map)).map_err(|e| format!("{field}: {e}"))?;
        Ok(vec![rule.normalized()])
    }
}

fn merge_rule_chains(parent: &[ScopeRule], child: &[ScopeRule]) -> Vec<ScopeRule> {
    let mut merged = Vec::with_capacity(parent.len() + child.len());
    for rule in parent.iter().chain(child.iter()) {
        let normalized = rule.normalized();
        if !merged.contains(&normalized) {
            merged.push(normalized);
        }
    }
    merged
}

fn validate_rule_chain(rules: &[ScopeRule], field: &str) -> Result<(), String> {
    if rules.is_empty() {
        return Err(format!("{field}: rule list must not be empty"));
    }
    if rules.len() > MAX_CHAIN_RULES {
        return Err(format!(
            "{field}: at most {MAX_CHAIN_RULES} chained scope rules are allowed"
        ));
    }
    for (idx, rule) in rules.iter().enumerate() {
        rule.validate(&format!("{field}[{idx}]"))?;
    }
    Ok(())
}

fn validate_id_list(values: &[String], context: &str) -> Result<(), String> {
    if values.len() > MAX_LIST_ENTRIES {
        return Err(format!(
            "{context} has more than {MAX_LIST_ENTRIES} entries"
        ));
    }
    for value in values {
        if value.is_empty()
            || value.len() > MAX_ENTRY_BYTES
            || value.trim() != value
            || value.chars().any(char::is_control)
        {
            return Err(format!(
                "{context}: invalid entry `{value}` (must be 1-{MAX_ENTRY_BYTES} bytes of trimmed printable text)"
            ));
        }
    }
    Ok(())
}

fn dedup_sorted(values: &[String]) -> Vec<String> {
    values
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn dedup_sorted_iter(values: impl IntoIterator<Item = String>) -> Vec<String> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Normalize a hostname for exact matching: lowercase ASCII, stripped of one
/// optional trailing dot. Rejects empty strings, schemes, ports, paths,
/// whitespace, wildcards, and control characters.
pub fn normalize_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ENTRY_BYTES {
        return None;
    }
    // Strip optional IPv6 brackets if passed from URL host_str.
    let without_dot = trimmed.strip_suffix('.').unwrap_or(trimmed);
    if without_dot.is_empty() {
        return None;
    }
    if without_dot.bytes().any(|b| {
        b.is_ascii_control()
            || b.is_ascii_whitespace()
            || matches!(b, b'/' | b'\\' | b'@' | b'?' | b'#' | b'*')
    }) {
        return None;
    }
    // Reject host:port (while still permitting bracketed IPv6 literals like `[::1]`).
    if without_dot.starts_with('[') {
        if !without_dot.ends_with(']') {
            return None;
        }
    } else if without_dot.contains(':') {
        return None;
    }
    Some(without_dot.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unrestricted_default_roundtrips_and_serializes_compactly() {
        let perms = RunPermissions::unrestricted();
        assert!(perms.is_unrestricted());
        assert_eq!(serde_json::to_value(&perms).unwrap(), json!({}));
        let parsed: RunPermissions = serde_json::from_value(json!({})).unwrap();
        assert_eq!(parsed, perms);
        assert!(parsed.validate().is_ok());
    }

    #[test]
    fn full_json_contract_roundtrips() {
        let raw = json!({
            "start": {
                "allow": { "spaces": ["sp-1"], "tags": ["ai-tool"], "ids": ["wf-1"] },
                "deny": { "ids": ["wf-admin"] }
            },
            "signal": { "lineage": true, "actionKeys": ["approve-order"] },
            "control": "none",
            "connections": "declared",
            "publicHttp": { "allowHosts": ["API.Example.COM."] },
            "reads": "lineage"
        });
        let parsed: RunPermissions = serde_json::from_value(raw).unwrap();
        assert!(parsed.validate().is_ok());
        assert!(!parsed.is_unrestricted());
        assert_eq!(
            parsed.public_http,
            PublicHttpPermission::AllowHosts(vec!["api.example.com".into()])
        );
        assert!(parsed.public_http.allows_host("api.example.com"));
        assert!(parsed.public_http.allows_host("API.EXAMPLE.COM."));
        assert!(!parsed.public_http.allows_host("evil.example.com"));
        assert!(parsed.signal.allows_lineage());
        assert!(parsed.signal.allows_action_key("approve-order"));
        assert!(!parsed.signal.allows_action_key("other-key"));
        assert!(!parsed.control.allows_children());
        assert!(!parsed.reads.allows_tenant_reads());

        let roundtripped: RunPermissions =
            serde_json::from_value(serde_json::to_value(&parsed).unwrap()).unwrap();
        assert_eq!(roundtripped, parsed);
    }

    #[test]
    fn child_narrowing_is_strictly_monotonic_for_start_and_connections() {
        let parent = RunPermissions {
            start: StartPermission::rule(ScopeRule {
                allow: ScopePart {
                    spaces: vec!["support".into()],
                    tags: vec!["ai-tool".into()],
                    ids: vec!["wf-a".into(), "wf-b".into()],
                },
                deny: ScopePart {
                    ids: vec!["wf-b".into()],
                    ..Default::default()
                },
            }),
            connections: ConnectionsPermission::only_ids(["c1".into(), "c2".into()]),
            ..Default::default()
        };

        // Child asks for wider set (`wf-b`, `wf-c`, and `c3`) — intersection must reject all of them.
        let child_request = RunPermissions {
            start: StartPermission::rule(ScopeRule::only_ids([
                "wf-a".into(),
                "wf-b".into(),
                "wf-c".into(),
            ])),
            connections: ConnectionsPermission::only_ids(["c2".into(), "c3".into()]),
            ..Default::default()
        };

        let effective = parent.narrow(&child_request);
        assert!(effective.start.admits_with("wf-a", |_| false));
        assert!(
            !effective.start.admits_with("wf-b", |_| false),
            "parent deny must win even when child allows it"
        );
        assert!(
            !effective.start.admits_with("wf-c", |_| false),
            "child cannot widen beyond parent allow"
        );
        assert_eq!(effective.connections.fast_check_id("c1"), Some(false));
        assert_eq!(effective.connections.fast_check_id("c2"), Some(true));
        assert_eq!(effective.connections.fast_check_id("c3"), Some(false));

        // Round-trip multi-rule conjunction through JSON (`{"all": [...]}`).
        let json = serde_json::to_value(&effective).unwrap();
        assert!(json["start"].get("all").is_some());
        assert!(json["connections"].get("all").is_some());
        let reparsed: RunPermissions = serde_json::from_value(json).unwrap();
        assert_eq!(reparsed, effective);
    }

    #[test]
    fn child_narrowing_is_strictly_monotonic_for_signal_control_reads_and_public_http() {
        let parent = RunPermissions {
            signal: SignalPermission::Scoped {
                lineage: true,
                action_keys: vec!["k1".into(), "k2".into()],
            },
            control: ControlPermission::Children,
            public_http: PublicHttpPermission::AllowHosts(vec![
                "a.example.com".into(),
                "b.example.com".into(),
            ]),
            reads: ReadsPermission::Tenant,
            ..Default::default()
        };

        let child = RunPermissions {
            signal: SignalPermission::Scoped {
                lineage: true,
                action_keys: vec!["k2".into(), "k3".into()],
            },
            control: ControlPermission::None,
            public_http: PublicHttpPermission::AllowHosts(vec![
                "b.example.com".into(),
                "c.example.com".into(),
            ]),
            reads: ReadsPermission::Lineage,
            ..Default::default()
        };

        let effective = parent.narrow(&child);
        assert_eq!(
            effective.signal,
            SignalPermission::Scoped {
                lineage: true,
                action_keys: vec!["k2".into()],
            }
        );
        assert_eq!(effective.control, ControlPermission::None);
        assert_eq!(
            effective.public_http,
            PublicHttpPermission::AllowHosts(vec!["b.example.com".into()])
        );
        assert_eq!(effective.reads, ReadsPermission::Lineage);

        // Grandchild asking for `any` or wider values cannot widen back.
        let grandchild = effective.narrow(&RunPermissions::unrestricted());
        assert_eq!(grandchild, effective);

        let disjoint_hosts = effective.narrow(&RunPermissions {
            public_http: PublicHttpPermission::AllowHosts(vec!["other.example.com".into()]),
            ..Default::default()
        });
        assert_eq!(disjoint_hosts.public_http, PublicHttpPermission::None);

        let drop_action_keys = effective.narrow(&RunPermissions {
            signal: SignalPermission::Lineage,
            ..Default::default()
        });
        assert_eq!(drop_action_keys.signal, SignalPermission::Lineage);

        let drop_lineage = drop_action_keys.narrow(&RunPermissions {
            signal: SignalPermission::Scoped {
                lineage: false,
                action_keys: vec!["k2".into()],
            },
            ..Default::default()
        });
        assert_eq!(drop_lineage.signal, SignalPermission::None);
    }

    #[test]
    fn declared_connections_fail_closed_until_resolved() {
        let unresolved = ConnectionsPermission::Declared;
        assert_eq!(unresolved.fast_check_id("conn-1"), Some(false));
        assert!(!unresolved.admits_with("conn-1", |_| true));

        let resolved = unresolved.resolve_declared(["conn-1".into()]);
        assert_eq!(resolved.fast_check_id("conn-1"), Some(true));
        assert_eq!(resolved.fast_check_id("conn-2"), Some(false));
    }

    #[test]
    fn connections_fast_path_defers_only_when_spaces_or_tags_are_needed() {
        let space_rule = ConnectionsPermission::rule(ScopeRule {
            allow: ScopePart {
                spaces: vec!["support".into()],
                ..Default::default()
            },
            deny: ScopePart {
                ids: vec!["conn-blocked".into()],
                ..Default::default()
            },
        });
        // Explicit id deny resolves immediately on the fast path.
        assert_eq!(space_rule.fast_check_id("conn-blocked"), Some(false));
        // Other ids require space evaluation.
        assert_eq!(space_rule.fast_check_id("conn-other"), None);
        assert!(space_rule.admits_with("conn-other", |p| p.spaces.contains(&"support".into())));
        assert!(!space_rule.admits_with("conn-other", |_| false));
    }

    #[test]
    fn rejects_unknown_fields_and_malformed_hosts_or_ids() {
        assert!(serde_json::from_value::<RunPermissions>(json!({"bogus": true})).is_err());
        assert!(serde_json::from_value::<RunPermissions>(json!({"publicHttp": "allow"})).is_err());
        for bad_host in [
            "",
            "https://api.example.com",
            "api.example.com:443",
            "api.example.com/path",
            "*.example.com",
            "user@api.example.com",
        ] {
            assert!(
                serde_json::from_value::<RunPermissions>(
                    json!({"publicHttp": {"allowHosts": [bad_host]}})
                )
                .is_err(),
                "{bad_host}"
            );
        }
        let bad_id = RunPermissions {
            connections: ConnectionsPermission::rule(ScopeRule {
                allow: ScopePart {
                    ids: vec![" leading-space".into()],
                    ..Default::default()
                },
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(bad_id.validate().is_err());
    }
}
