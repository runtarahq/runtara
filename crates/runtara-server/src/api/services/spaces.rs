//! Workspace, Spaces, Dimensions, Cuts, Rollups, Overviews, Groups, and Table Auto-Grouping Service.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

use axum::http::StatusCode;
use axum::response::Json;
use chrono::{DateTime, Duration, TimeZone, Utc};
use futures::future::BoxFuture;
use regex::Regex;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use crate::api::dto::common::{ErrorResponse, Page};
use crate::api::dto::people::MemberRole;
use crate::api::dto::spaces::*;
use crate::api::dto::workspace::{UpdateWorkspaceRequest, Workspace, WorkspaceMe};
use crate::api::repositories::spaces::{
    DimensionRow, SpaceRepository, SpaceRowRecord, WorkflowRecord, WorkflowTriggerRecord,
};
use crate::auth::AuthContext;
use crate::authz::Role;
use crate::engine::{
    Engine, SpaceConnectionInfo, SpaceTableInfo, TableAssignmentError, TableSpaceGroupAssignment,
};

#[derive(Debug, Clone)]
pub enum SpaceError {
    NotFound(String),
    InvalidRequest(String),
    Validation { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    Forbidden { code: &'static str, message: String },
    Entitlement(crate::entitlement_error::EntitlementDenial),
    Internal(String),
}

impl From<crate::entitlement_error::EntitlementDenial> for SpaceError {
    fn from(denial: crate::entitlement_error::EntitlementDenial) -> Self {
        Self::Entitlement(denial)
    }
}

impl SpaceError {
    pub fn into_http_response(self) -> (StatusCode, Json<Value>) {
        match self {
            Self::NotFound(msg) => (
                StatusCode::NOT_FOUND,
                serde_json::to_value(ErrorResponse::with_code("not_found", msg))
                    .map(Json)
                    .unwrap_or_else(|_| Json(serde_json::json!({}))),
            ),
            Self::InvalidRequest(msg) => (
                StatusCode::BAD_REQUEST,
                serde_json::to_value(ErrorResponse::with_code("invalid_request", msg))
                    .map(Json)
                    .unwrap_or_else(|_| Json(serde_json::json!({}))),
            ),
            Self::Validation { code, message } => (
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::to_value(ErrorResponse::with_code(code, message))
                    .map(Json)
                    .unwrap_or_else(|_| Json(serde_json::json!({}))),
            ),
            Self::Conflict { code, message } => (
                StatusCode::CONFLICT,
                serde_json::to_value(ErrorResponse::with_code(code, message))
                    .map(Json)
                    .unwrap_or_else(|_| Json(serde_json::json!({}))),
            ),
            Self::Forbidden { code, message } => (
                StatusCode::FORBIDDEN,
                serde_json::to_value(ErrorResponse::with_code(code, message))
                    .map(Json)
                    .unwrap_or_else(|_| Json(serde_json::json!({}))),
            ),
            Self::Entitlement(denial) => (denial.status(), Json(denial.json_body())),
            Self::Internal(msg) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                serde_json::to_value(ErrorResponse::with_code("internal_error", msg))
                    .map(Json)
                    .unwrap_or_else(|_| Json(serde_json::json!({}))),
            ),
        }
    }
}

impl From<sqlx::Error> for SpaceError {
    fn from(err: sqlx::Error) -> Self {
        Self::Internal(err.to_string())
    }
}

/// Resolved scope filter returned by `SpaceService::resolve_space_scope` for M2–M6 consumers.
#[derive(Debug, Clone)]
pub struct SpaceScopeFilter {
    pub scope: Scope,
    pub top_space_id: String,
    pub space_ids: HashSet<String>,
    pub cut_space_ids: Option<HashSet<String>>,
}

/// Lightweight per-workflow space/tag metadata for execution scoping and enrichment.
#[derive(Debug, Clone)]
pub struct RunScopeWorkflow {
    pub workflow_id: String,
    pub name: String,
    pub space_id: Option<String>,
    pub effective_space_id: String,
    pub tags: Vec<String>,
}

/// Lightweight workspace timezone, space tree, and workflow map for run reads.
#[derive(Debug, Clone)]
pub struct RunScopeData {
    pub time_zone: String,
    pub tree: SpaceTree,
    pub workflows: HashMap<String, RunScopeWorkflow>,
}

pub use crate::engine::Placed;

/// The workflows, connections and tables placed in, or tagged with, some
/// spaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacedItems {
    pub workflows: Vec<Placed>,
    pub connections: Vec<Placed>,
    pub tables: Vec<Placed>,
}

impl PlacedItems {
    pub fn len(&self) -> usize {
        self.workflows.len() + self.connections.len() + self.tables.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A space after `SpaceService::update_space`.
#[derive(Debug, Clone)]
pub struct SpaceUpdated {
    pub space: Space,
    /// Its name or place changed, and with it every path shown below it.
    pub paths_changed: bool,
    /// Where it was, if it moved: the old parent and that parent's ancestors.
    pub moved_from: Option<(String, Vec<String>)>,
    /// The spaces as they were before.
    pub before: SpaceTree,
}

/// A space after `SpaceService::delete_space`.
#[derive(Debug, Clone)]
pub struct SpaceRemoved {
    pub removal: SpaceRemoval,
    /// The parent's ancestors, the parent included.
    pub parent_ancestors: Vec<String>,
    /// What moved out of it, as it was placed before: empty for a dry run.
    pub items: PlacedItems,
    /// The spaces as they were before.
    pub before: SpaceTree,
}

/// In-memory space hierarchy helper matching `runtara-ui/src/lib/domain/tree.ts`.
#[derive(Debug, Clone)]
pub struct SpaceTree {
    pub spaces: Vec<Space>,
    pub dimensions: Vec<Dimension>,
    pub by_id: HashMap<String, Space>,
    pub children: HashMap<String, Vec<Space>>,
    pub top: Space,
}

impl SpaceTree {
    pub fn from_records(
        raw_spaces: &[SpaceRowRecord],
        raw_dimensions: &[DimensionRow],
    ) -> Result<Self, SpaceError> {
        let mut dimensions: Vec<Dimension> = raw_dimensions
            .iter()
            .map(|d| Dimension {
                id: d.id.clone(),
                key: d.key.clone(),
                name: d.name.clone(),
                noun: d.noun.clone(),
                none_label: d.none_label.clone(),
                position: d.position,
            })
            .collect();
        dimensions.sort_by_key(|d| d.position);

        let mut raw_by_id: HashMap<String, &SpaceRowRecord> = HashMap::new();
        let mut children_ids: HashMap<String, Vec<String>> = HashMap::new();
        let mut top_id: Option<String> = None;

        for s in raw_spaces {
            raw_by_id.insert(s.id.clone(), s);
            if let Some(pid) = &s.parent_id {
                children_ids
                    .entry(pid.clone())
                    .or_default()
                    .push(s.id.clone());
            } else if top_id.is_none() {
                top_id = Some(s.id.clone());
            }
        }

        let top_id =
            top_id.ok_or_else(|| SpaceError::Internal("Workspace missing top space".into()))?;

        // Build spaces in DFS pre-order, computing `path` dynamically from root excluding self.
        let mut spaces = Vec::with_capacity(raw_spaces.len());
        fn build_dfs(
            id: &str,
            ancestors: &[SpaceRef],
            raw_by_id: &HashMap<String, &SpaceRowRecord>,
            children_ids: &HashMap<String, Vec<String>>,
            out: &mut Vec<Space>,
        ) {
            let Some(rec) = raw_by_id.get(id) else {
                return;
            };
            let space = Space {
                id: rec.id.clone(),
                name: rec.name.clone(),
                slug: rec.slug.clone(),
                parent_id: rec.parent_id.clone(),
                dimension_id: rec.dimension_id.clone(),
                path: ancestors.to_vec(),
                icon: rec.icon.clone(),
                created_at: rec.created_at,
            };
            let mut next_ancestors = ancestors.to_vec();
            next_ancestors.push(SpaceRef {
                id: space.id.clone(),
                name: space.name.clone(),
                slug: space.slug.clone(),
            });
            out.push(space);
            if let Some(kids) = children_ids.get(id) {
                for kid in kids {
                    build_dfs(kid, &next_ancestors, raw_by_id, children_ids, out);
                }
            }
        }

        build_dfs(&top_id, &[], &raw_by_id, &children_ids, &mut spaces);

        let mut by_id = HashMap::with_capacity(spaces.len());
        let mut children: HashMap<String, Vec<Space>> = HashMap::new();
        for s in &spaces {
            by_id.insert(s.id.clone(), s.clone());
            if let Some(pid) = &s.parent_id {
                children.entry(pid.clone()).or_default().push(s.clone());
            }
        }
        let top = by_id
            .get(&top_id)
            .cloned()
            .ok_or_else(|| SpaceError::Internal("Workspace missing top space".into()))?;

        Ok(Self {
            spaces,
            dimensions,
            by_id,
            children,
            top,
        })
    }

    pub fn get(&self, id: &str) -> Option<&Space> {
        self.by_id.get(id)
    }

    pub fn children_of(&self, id: &str) -> &[Space] {
        self.children.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn children_in(&self, id: &str, dimension_id: Option<&str>) -> Vec<Space> {
        match dimension_id {
            Some(dim) => self
                .children_of(id)
                .iter()
                .filter(|s| s.dimension_id.as_deref() == Some(dim))
                .cloned()
                .collect(),
            None => self.children_of(id).to_vec(),
        }
    }

    pub fn visible_children(&self, space_id: &str) -> Vec<Space> {
        if space_id == self.top.id
            && let Some(first) = self.first_dimension()
        {
            return self.children_in(space_id, Some(&first.id));
        }
        self.children_of(space_id).to_vec()
    }

    pub fn dimension(&self, id: Option<&str>) -> Option<&Dimension> {
        let id = id?;
        self.dimensions.iter().find(|d| d.id == id)
    }

    pub fn first_dimension(&self) -> Option<&Dimension> {
        self.dimensions.iter().find(|d| d.position == 0)
    }

    /// Returns `[self, parent, ..., top]`
    pub fn ancestors_and_self(&self, id: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut cur = self.by_id.get(id);
        let mut guard = 0usize;
        while let Some(space) = cur {
            out.push(space.id.clone());
            guard += 1;
            if guard > self.spaces.len() + 1 {
                break;
            }
            cur = space.parent_id.as_deref().and_then(|p| self.by_id.get(p));
        }
        out
    }

    pub fn within(&self, id: &str, root: &str) -> bool {
        self.ancestors_and_self(id).iter().any(|a| a == root)
    }

    pub fn descendants_and_self_ids(&self, id: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut stack = vec![id.to_string()];
        while let Some(cur) = stack.pop() {
            if out.insert(cur.clone()) {
                for child in self.children_of(&cur) {
                    stack.push(child.id.clone());
                }
            }
        }
        out
    }

    pub fn path_below(&self, id: &str, scope_id: &str) -> String {
        let chain = self.ancestors_and_self(id);
        let below: Vec<&str> = match chain.iter().position(|x| x == scope_id) {
            Some(idx) => chain[..idx].iter().rev().map(String::as_str).collect(),
            None => {
                if chain.len() > 1 {
                    chain[..chain.len() - 1]
                        .iter()
                        .rev()
                        .map(String::as_str)
                        .collect()
                } else {
                    Vec::new()
                }
            }
        };
        below
            .into_iter()
            .filter_map(|sid| self.by_id.get(sid).map(|s| s.name.as_str()))
            .collect::<Vec<_>>()
            .join(" › ")
    }

    pub fn belongs(&self, space_id: &str, tags: &[String], target_space_id: &str) -> bool {
        self.within(space_id, target_space_id)
            || tags.iter().any(|t| self.within(t, target_space_id))
    }

    pub fn in_scope(&self, space_id: &str, tags: &[String], scope: &Scope) -> bool {
        if !self.belongs(space_id, tags, &scope.space_id) {
            return false;
        }
        match scope.cut.as_deref() {
            Some(cut) => self.belongs(space_id, tags, cut),
            None => true,
        }
    }

    pub fn has_no_value_of(&self, space_id: &str, tags: &[String], dimension_id: &str) -> bool {
        let in_dim = |id: &str| {
            self.by_id.get(id).and_then(|s| s.dimension_id.as_deref()) == Some(dimension_id)
        };
        !in_dim(space_id) && !tags.iter().any(|t| in_dim(t))
    }
}

/// Pure slugification matching `runtara-ui/src/lib/domain/tree.ts:141-150`.
pub fn slugify(name: &str) -> String {
    let normalized: String = name
        .to_lowercase()
        .nfkd()
        .filter(|&c| {
            !('\u{0300}'..='\u{036f}').contains(&c)
                && !unicode_normalization::char::is_combining_mark(c)
        })
        .collect();

    let mut slug = String::with_capacity(normalized.len());
    let mut prev_dash = true;
    for c in normalized.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "space".to_string()
    } else {
        slug
    }
}

pub fn unique_slug(base: &str, existing_sibling_slugs: &[&str]) -> String {
    if !existing_sibling_slugs.contains(&base) {
        return base.to_string();
    }
    let mut n = 2usize;
    loop {
        let candidate = format!("{base}-{n}");
        if !existing_sibling_slugs.contains(&candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

/// Validates a single-emoji grapheme cluster (`""` / `None` -> `Ok(None)`).
pub fn parse_icon(input: Option<&str>) -> Result<Option<String>, SpaceError> {
    let Some(raw) = input else {
        return Ok(None);
    };
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    static SINGLE_EMOJI_RE: OnceLock<Regex> = OnceLock::new();
    let re = SINGLE_EMOJI_RE.get_or_init(|| {
        Regex::new(
            r"^(?:\p{Regional_Indicator}{2}|[0-9#*]\x{FE0F}?\x{20E3}|(?:[\p{Extended_Pictographic}&&\p{Emoji}])(?:\x{FE0E}|\x{FE0F})?[\x{1F3FB}-\x{1F3FF}]?(?:\x{200D}(?:[\p{Extended_Pictographic}&&\p{Emoji}]|\p{Regional_Indicator}|\x{2640}|\x{2642}|\x{2695})(?:\x{FE0E}|\x{FE0F})?[\x{1F3FB}-\x{1F3FF}]?)*(?:[\x{E0020}-\x{E007E}]+\x{E007F})?)$",
        )
        .expect("valid single-emoji regex")
    });
    if re.is_match(s) {
        Ok(Some(s.to_string()))
    } else {
        Err(SpaceError::Validation {
            code: "invalid_icon",
            message: "An icon is one emoji.".to_string(),
        })
    }
}

/// Checks sibling duplicate and cross-dimension name clashes matching `validation.ts:15-52`.
pub fn check_space_name(
    tree: &SpaceTree,
    name: &str,
    parent_id: &str,
    dimension_id: &str,
) -> Result<(), SpaceError> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > 60 {
        return Err(SpaceError::Validation {
            code: "invalid_name",
            message: "Give the space a name.".to_string(),
        });
    }

    let duplicate = tree
        .children_of(parent_id)
        .iter()
        .filter(|s| s.dimension_id.as_deref() == Some(dimension_id))
        .any(|s| s.name.trim().eq_ignore_ascii_case(trimmed));
    if duplicate {
        return Err(SpaceError::Conflict {
            code: "duplicate_name",
            message: format!("There is already a space called {trimmed} here."),
        });
    }

    if let Some(first) = tree.first_dimension()
        && dimension_id != first.id
        && let Some(clash) = tree.spaces.iter().find(|s| {
            s.dimension_id.as_deref() == Some(&first.id)
                && s.name.trim().eq_ignore_ascii_case(trimmed)
        })
    {
        let dim_noun = tree
            .dimension(Some(dimension_id))
            .map(|d| d.noun.as_str())
            .unwrap_or("region");
        return Err(SpaceError::Conflict {
            code: "name_is_other_space",
            message: format!(
                "{} is already a {} space. Pick another name for the {}.",
                clash.name, first.noun, dim_noun
            ),
        });
    }

    Ok(())
}

pub fn space_status(failing: i64, waiting: i64, workflows: i64) -> StatusLabel {
    if failing > 0 || waiting > 0 {
        let mut parts = Vec::new();
        if failing > 0 {
            parts.push(format!("{failing} failing"));
        }
        if waiting > 0 {
            parts.push(format!("{waiting} waiting"));
        }
        return StatusLabel {
            tone: if failing > 0 {
                Tone::Failed
            } else {
                Tone::Waiting
            },
            text: parts.join(" · "),
        };
    }
    if workflows > 0 {
        StatusLabel {
            tone: Tone::Ok,
            text: "All healthy".to_string(),
        }
    } else {
        StatusLabel {
            tone: Tone::Muted,
            text: "Nothing here yet".to_string(),
        }
    }
}

/// A workflow's status word. A workflow that has run is never "No steps yet" (a run of only
/// pure steps counts none), and one with no start that never ran is "Not run yet", not
/// "Listening". One whose last run did not fail is "Healthy".
pub fn workflow_status(
    failing: bool,
    waiting: bool,
    step_count: i64,
    needs_connection: Option<&str>,
    real_runs: i64,
    samples_received: i64,
    has_start: bool,
) -> StatusLabel {
    let label = |tone: Tone, text: String| StatusLabel { tone, text };
    if failing {
        return label(Tone::Failed, "Failing".to_string());
    }
    if waiting {
        return label(Tone::Waiting, "Waiting on a person".to_string());
    }
    if step_count == 0 && real_runs == 0 {
        return label(Tone::Muted, "No steps yet".to_string());
    }
    if let Some(conn) = needs_connection {
        return label(Tone::Waiting, format!("Needs {conn} connected"));
    }
    if real_runs == 0 {
        if samples_received > 0 {
            return label(
                Tone::Muted,
                format!(
                    "Listening · {} {} received",
                    samples_received,
                    if samples_received == 1 {
                        "sample"
                    } else {
                        "samples"
                    }
                ),
            );
        }
        if has_start {
            return label(Tone::Muted, "Listening".to_string());
        }
        return label(Tone::Muted, "Not run yet".to_string());
    }
    label(Tone::Ok, "Healthy".to_string())
}

pub fn connection_health(status: &str) -> StatusLabel {
    connection_health_at(status, None, Utc::now())
}

pub fn connection_health_at(
    status: &str,
    valid_until: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> StatusLabel {
    match status {
        "ACTIVE" => {
            if let Some(exp) = valid_until {
                if exp <= now {
                    return StatusLabel {
                        tone: Tone::Waiting,
                        text: "Needs reconnection".to_string(),
                    };
                }
                if exp <= now + Duration::days(14) {
                    let days = ((exp - now).num_hours().max(1) + 23) / 24;
                    let unit = if days == 1 { "day" } else { "days" };
                    return StatusLabel {
                        tone: Tone::Waiting,
                        text: format!("Sign-in expires in {days} {unit}"),
                    };
                }
            }
            StatusLabel {
                tone: Tone::Ok,
                text: "Healthy".to_string(),
            }
        }
        "REQUIRES_RECONNECTION" => StatusLabel {
            tone: Tone::Waiting,
            text: "Needs reconnection".to_string(),
        },
        "INVALID_CREDENTIALS" => StatusLabel {
            tone: Tone::Failed,
            text: "Invalid credentials".to_string(),
        },
        "PENDING_CONFIRMATION" => StatusLabel {
            tone: Tone::Waiting,
            text: "Not connected yet".to_string(),
        },
        _ => StatusLabel {
            tone: Tone::Muted,
            text: "Unknown".to_string(),
        },
    }
}

pub fn format_connection_display_name(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "Connection".to_string();
    }
    if let Some(meta) = runtara_agents::registry::find_connection_type(trimmed) {
        return meta.display_name.to_string();
    }
    trimmed
        .split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn format_table_size(rows: i64, size_bytes: i64) -> String {
    let rows_nonneg = rows.max(0);
    let row_word = if rows_nonneg == 1 { "row" } else { "rows" };
    let size_nonneg = size_bytes.max(0);
    let size_str = if size_nonneg >= 1024 * 1024 {
        format!("{:.1} MB", size_nonneg as f64 / (1024.0 * 1024.0))
    } else if size_nonneg == 0 {
        "0 KB".to_string()
    } else {
        format!("{} KB", (size_nonneg + 1023) / 1024)
    };
    format!("{rows_nonneg} {row_word} · {size_str}")
}

pub fn compute_timezone_window(
    time_zone: &str,
    now: DateTime<Utc>,
) -> (DateTime<Utc>, Vec<DateTime<Utc>>) {
    let tz: chrono_tz::Tz = time_zone.parse().unwrap_or(chrono_tz::UTC);
    let local_now = now.with_timezone(&tz);
    let midnight_naive = local_now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("00:00:00 is valid");
    let today_start_utc = tz
        .from_local_datetime(&midnight_naive)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(now);

    // 24 hourly buckets ending with the current hour (`bucket[23]` = current hour start).
    let current_hour_secs = (now.timestamp() / 3600) * 3600;
    let current_hour = DateTime::<Utc>::from_timestamp(current_hour_secs, 0).unwrap_or(now);
    let mut buckets = Vec::with_capacity(24);
    for offset in (0..24).rev() {
        buckets.push(current_hour - Duration::hours(offset));
    }
    (today_start_utc, buckets)
}

/// The longest a workspace's name may be, in characters.
pub const MAX_WORKSPACE_NAME_CHARS: usize = 60;

/// What is wrong with a (trimmed) workspace name, if anything.
fn workspace_name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        Some("Give the workspace a name.".to_string())
    } else if name.chars().count() > MAX_WORKSPACE_NAME_CHARS {
        Some(format!(
            "Keep the name to {MAX_WORKSPACE_NAME_CHARS} characters or fewer."
        ))
    } else {
        None
    }
}

pub fn workspace_host() -> String {
    if let Ok(url) = std::env::var("PUBLIC_BASE_URL") {
        let trimmed = url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    let port = std::env::var("SERVER_PORT")
        .ok()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(7001);
    format!("http://localhost:{port}")
}

/// Where a request start is sent: an absolute URL on the API's public origin, naming its
/// tenant, as a process that serves several requires.
pub fn request_start_address(tenant_id: &str, trigger_id: &str) -> String {
    let tenant = if tenant_id.is_empty() {
        String::new()
    } else {
        format!("/{}", urlencoding::encode(tenant_id))
    };
    format!(
        "{}/api/runtime{tenant}/events/http/{}/run",
        workspace_host(),
        urlencoding::encode(trigger_id)
    )
}

pub fn derive_me_display(auth: &AuthContext) -> (String, String, String, MemberRole) {
    let name = auth
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            auth.email
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            if auth.user_id == "local" {
                "Local User".to_string()
            } else {
                auth.user_id.clone()
            }
        });

    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || matches!(c, '.' | '_' | '-' | '@'))
        .filter(|w| !w.is_empty())
        .collect();
    let initials = if words.len() >= 2 {
        let mut s = String::new();
        if let Some(c) = words[0].chars().next() {
            s.extend(c.to_uppercase());
        }
        if let Some(c) = words[1].chars().next() {
            s.extend(c.to_uppercase());
        }
        s
    } else {
        name.chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "U".to_string())
    };

    let email = auth
        .email
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_lowercase())
        .unwrap_or_else(|| format!("{}@local.invalid", auth.user_id));

    let role = match auth.role {
        Some(Role::Owner) | None => MemberRole::Owner,
        Some(Role::Admin) => MemberRole::Admin,
        Some(Role::Member) => MemberRole::Member,
        Some(Role::Viewer) => MemberRole::Viewer,
    };

    (name, initials, email, role)
}

pub fn compute_grouping_suggestion(
    space_id: &str,
    top_space_id: &str,
    tables: &[SpaceTableInfo],
    dismissed: bool,
) -> Option<GroupingSuggestion> {
    if dismissed {
        return None;
    }
    let direct: Vec<&SpaceTableInfo> = tables
        .iter()
        .filter(|t| t.space_id.as_deref().unwrap_or(top_space_id) == space_id)
        .collect();
    if direct.len() < 20 {
        return None;
    }

    let mut by_prefix: BTreeMap<String, Vec<GroupingTableRef>> = BTreeMap::new();
    for tb in &direct {
        let key = extract_table_group_key(&tb.name, &tb.table_name);
        by_prefix.entry(key).or_default().push(GroupingTableRef {
            id: tb.id.clone(),
            name: tb.name.clone(),
        });
    }

    let mut groups: Vec<GroupingGroup> = Vec::new();
    let mut other: Vec<GroupingTableRef> = Vec::new();
    for (key, mut members) in by_prefix {
        members.sort_by(|a, b| a.name.cmp(&b.name));
        if members.len() >= 2 {
            groups.push(GroupingGroup {
                name: title_case(&key),
                count: members.len(),
                tables: members,
            });
        } else {
            other.extend(members);
        }
    }
    if other.len() >= 2 {
        other.sort_by(|a, b| a.name.cmp(&b.name));
        groups.push(GroupingGroup {
            name: "Other".to_string(),
            count: other.len(),
            tables: other,
        });
    }
    groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    Some(GroupingSuggestion {
        space_id: space_id.to_string(),
        kind: "tables".to_string(),
        direct_count: direct.len(),
        groups,
    })
}

fn extract_table_group_key(name: &str, table_name: &str) -> String {
    let source = if !name.trim().is_empty() {
        name.trim()
    } else {
        table_name.trim()
    };
    let first_token = split_identifier_tokens(source)
        .into_iter()
        .next()
        .unwrap_or_else(|| "other".to_string());
    if first_token.len() > 3 && first_token.ends_with('s') {
        first_token
    } else if first_token.len() > 3 {
        format!("{first_token}s")
    } else {
        first_token
    }
}

fn split_identifier_tokens(s: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if !c.is_alphanumeric() {
            if !cur.is_empty() {
                tokens.push(cur.to_lowercase());
                cur.clear();
            }
            prev_lower = false;
        } else {
            if prev_lower && c.is_uppercase() && !cur.is_empty() {
                tokens.push(cur.to_lowercase());
                cur.clear();
            }
            cur.push(c);
            prev_lower = c.is_lowercase();
        }
    }
    if !cur.is_empty() {
        tokens.push(cur.to_lowercase());
    }
    tokens
}

fn title_case(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => {
            let mut out = first.to_uppercase().to_string();
            out.push_str(chars.as_str());
            out
        }
        None => "Other".to_string(),
    }
}

#[derive(Clone)]
pub struct SpaceService {
    repo: SpaceRepository,
}

impl SpaceService {
    pub fn new(repo: SpaceRepository) -> Self {
        Self { repo }
    }

    pub fn repo(&self) -> &SpaceRepository {
        &self.repo
    }

    /// The tenant's workspace and top space, made on first use. Who belongs to it is not
    /// decided here: members are seated by an invitation, or by `runtara-server members add`.
    pub async fn ensure_workspace_and_top_space(
        &self,
        tenant_id: &str,
        _auth: &AuthContext,
    ) -> Result<crate::api::repositories::spaces::WorkspaceRow, SpaceError> {
        Ok(self.repo.ensure_workspace_and_top_space(tenant_id).await?)
    }

    pub async fn load_tree(&self, tenant_id: &str) -> Result<SpaceTree, SpaceError> {
        self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let spaces = self.repo.list_spaces(tenant_id).await?;
        let dims = self.repo.list_dimensions(tenant_id).await?;
        SpaceTree::from_records(&spaces, &dims)
    }

    /// Lightweight workspace timezone, space tree, and workflow space/tag index
    /// used by `/executions`, `/executions/summary`, `/search`, and `RunDetail`.
    pub async fn load_run_scope_data(&self, tenant_id: &str) -> Result<RunScopeData, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let spaces = self.repo.list_spaces(tenant_id).await?;
        let dims = self.repo.list_dimensions(tenant_id).await?;
        let tree = SpaceTree::from_records(&spaces, &dims)?;
        let raw_workflows = self.repo.list_workflow_records(tenant_id).await?;
        let mut by_id = HashMap::with_capacity(raw_workflows.len());
        for wf in raw_workflows {
            let effective_space_id = wf
                .space_id
                .clone()
                .filter(|s| tree.get(s).is_some())
                .unwrap_or_else(|| tree.top.id.clone());
            by_id.insert(
                wf.workflow_id.clone(),
                RunScopeWorkflow {
                    workflow_id: wf.workflow_id,
                    name: wf.name,
                    space_id: wf.space_id,
                    effective_space_id,
                    tags: wf.tags,
                },
            );
        }
        Ok(RunScopeData {
            time_zone: ws.time_zone,
            tree,
            workflows: by_id,
        })
    }

    /// Search workflows by case-insensitive substring on name or ID, returning up to `limit`
    /// full [`WorkflowSummary`] records in the workspace top space.
    pub async fn search_workflows(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        query_lower: &str,
        limit: usize,
    ) -> Result<Vec<WorkflowSummary>, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        let top_id = tree.top.id.clone();
        let data = self
            .load_telemetry_context(tenant_id, engine, &top_id, None)
            .await?;
        let mut out = Vec::new();
        for wf in &data.workflows {
            if wf.record.name.to_lowercase().contains(query_lower)
                || wf.record.workflow_id.to_lowercase().contains(query_lower)
            {
                out.push(build_workflow_summary(&data, wf, &top_id));
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    pub async fn get_workspace(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
    ) -> Result<Workspace, SpaceError> {
        let ws = self.ensure_workspace_and_top_space(tenant_id, auth).await?;
        let members = self.repo.list_members(tenant_id).await?;
        let (name, initials, _email, _role) = derive_me_display(auth);
        let team_ids = members
            .into_iter()
            .find(|m| m.user_id == auth.user_id)
            .map(|m| m.space_ids)
            .unwrap_or_default();

        Ok(Workspace {
            tenant_id: ws.org_id,
            name: ws.name,
            description: ws.description,
            top_space_id: ws.top_space_id,
            time_zone: ws.time_zone,
            host: workspace_host(),
            me: WorkspaceMe {
                id: auth.user_id.clone(),
                name,
                initials,
                team_ids,
            },
        })
    }

    pub async fn update_workspace(
        &self,
        tenant_id: &str,
        auth: &AuthContext,
        req: UpdateWorkspaceRequest,
    ) -> Result<Workspace, SpaceError> {
        self.ensure_workspace_and_top_space(tenant_id, auth).await?;

        let trimmed_name = match req.name {
            Some(raw) => {
                let s = raw.trim().to_string();
                if let Some(message) = workspace_name_problem(&s) {
                    return Err(SpaceError::Validation {
                        code: "invalid_name",
                        message,
                    });
                }
                Some(s)
            }
            None => None,
        };

        let trimmed_description = req.description.map(|d| d.trim().to_string());

        let validated_tz = match req.time_zone {
            Some(raw) => {
                let tz_str = raw.trim();
                tz_str
                    .parse::<chrono_tz::Tz>()
                    .map_err(|_| SpaceError::Validation {
                        code: "invalid_time_zone",
                        message: "That is not a time zone.".to_string(),
                    })?;
                Some(tz_str.to_string())
            }
            None => None,
        };

        self.repo
            .update_workspace(
                tenant_id,
                trimmed_name.as_deref(),
                trimmed_description.as_deref(),
                validated_tz.as_deref(),
            )
            .await?;

        self.get_workspace(tenant_id, auth).await
    }

    pub async fn list_spaces(&self, tenant_id: &str) -> Result<SpacesResponse, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        Ok(SpacesResponse {
            spaces: tree.spaces,
            dimensions: tree.dimensions,
        })
    }

    pub async fn create_space(
        &self,
        tenant_id: &str,
        req: CreateSpaceRequest,
    ) -> Result<Space, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        let parent = tree
            .get(&req.parent_id)
            .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?
            .clone();

        let trimmed_name = req.name.trim().to_string();
        if trimmed_name.is_empty() || trimmed_name.chars().count() > 60 {
            return Err(SpaceError::Validation {
                code: "invalid_name",
                message: "Give the space a name.".to_string(),
            });
        }

        let icon = parse_icon(req.icon.as_deref())?;

        let mut tx = self.repo.pool().begin().await?;
        let mut created_dim: Option<DimensionRow> = None;

        let dimension_id = if parent.parent_id.is_none() {
            if let Some(dim_id) = req.dimension_id.as_deref().filter(|s| !s.is_empty()) {
                if tree.dimension(Some(dim_id)).is_none() {
                    return Err(SpaceError::NotFound("No such dimension.".to_string()));
                }
                dim_id.to_string()
            } else if let Some(first) = tree.first_dimension() {
                first.id.clone()
            } else {
                let dim = DimensionRow {
                    id: format!("dim_{}", Uuid::new_v4().simple()),
                    org_id: tenant_id.to_string(),
                    key: "function".to_string(),
                    name: "Function".to_string(),
                    noun: "team".to_string(),
                    none_label: "No function".to_string(),
                    position: 0,
                    created_at: Utc::now(),
                };
                self.repo.insert_dimension_tx(&mut tx, &dim).await?;
                created_dim = Some(dim.clone());
                dim.id
            }
        } else {
            if let Some(req_dim) = req.dimension_id.as_deref().filter(|s| !s.is_empty())
                && Some(req_dim) != parent.dimension_id.as_deref()
            {
                return Err(SpaceError::Conflict {
                    code: "region_not_top_level",
                    message: "A region is always top level.".to_string(),
                });
            }
            parent
                .dimension_id
                .clone()
                .ok_or_else(|| SpaceError::Internal("Parent space has no dimension".into()))?
        };

        if created_dim.is_none() {
            check_space_name(&tree, &trimmed_name, &parent.id, &dimension_id)?;
        }

        let sibling_slugs: Vec<&str> = tree
            .children_of(&parent.id)
            .iter()
            .map(|s| s.slug.as_str())
            .collect();
        let slug = unique_slug(&slugify(&trimmed_name), &sibling_slugs);

        let rec = SpaceRowRecord {
            id: format!("sp_{}", Uuid::new_v4().simple()),
            org_id: tenant_id.to_string(),
            name: trimmed_name,
            slug,
            parent_id: Some(parent.id.clone()),
            dimension_id: Some(dimension_id),
            icon,
            created_at: Utc::now(),
        };
        self.repo.insert_space_tx(&mut tx, &rec).await?;
        tx.commit().await?;

        let updated_tree = self.load_tree(tenant_id).await?;
        updated_tree
            .get(&rec.id)
            .cloned()
            .ok_or_else(|| SpaceError::Internal("Created space missing from tree".into()))
    }

    /// Renames, moves or changes the icon of a space; a field left out stays.
    ///
    /// The top space is renamed with the workspace and never moves. A space
    /// moves within its own dimension only: under another space of it, or
    /// under the top space. What a space holds keeps pointing at it, so a
    /// move takes its contents along.
    ///
    /// Answers the space, and whether its name or place changed: then every
    /// path shown below it changed too.
    pub async fn update_space(
        &self,
        tenant_id: &str,
        space_id: &str,
        req: UpdateSpaceRequest,
    ) -> Result<SpaceUpdated, SpaceError> {
        // Checked and written under the tenant's space lock, so that two
        // crossing moves cannot make a cycle.
        let mut tx = self.repo.pool().begin().await?;
        self.repo.lock_spaces_tx(&mut tx, tenant_id).await?;
        let spaces = self.repo.list_spaces_tx(&mut tx, tenant_id).await?;
        let dims = self.repo.list_dimensions(tenant_id).await?;
        let tree = SpaceTree::from_records(&spaces, &dims)?;
        let space = tree
            .get(space_id)
            .cloned()
            .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?;

        let name = match req.name.as_deref().map(str::trim) {
            Some(name) => {
                if name.is_empty() || name.chars().count() > 60 {
                    return Err(SpaceError::Validation {
                        code: "invalid_name",
                        message: "Give the space a name.".to_string(),
                    });
                }
                name.to_string()
            }
            None => space.name.clone(),
        };
        let parent_id = match req.parent_id.as_deref().map(str::trim) {
            Some(parent_id) if Some(parent_id) != space.parent_id.as_deref() => {
                Some(parent_id.to_string())
            }
            _ => space.parent_id.clone(),
        };
        let renamed = name != space.name;
        let moved = parent_id != space.parent_id;

        if (renamed || moved) && space.parent_id.is_none() {
            return Err(SpaceError::Conflict {
                code: "top_space",
                message: "The top space is renamed with the workspace, and does not move."
                    .to_string(),
            });
        }
        let slug = if renamed || moved {
            let parent_id = parent_id.as_deref().unwrap_or_default();
            let parent = tree
                .get(parent_id)
                .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?;
            if moved {
                if tree.within(parent_id, space_id) {
                    return Err(SpaceError::Conflict {
                        code: "move_into_itself",
                        message: "A space cannot move into itself or a space inside it."
                            .to_string(),
                    });
                }
                if parent.parent_id.is_some() && parent.dimension_id != space.dimension_id {
                    return Err(SpaceError::Conflict {
                        code: "other_dimension",
                        message: "A space moves only among the spaces of its own kind.".to_string(),
                    });
                }
            }
            let dimension_id = space
                .dimension_id
                .as_deref()
                .ok_or_else(|| SpaceError::Internal("Space has no dimension".into()))?;
            // Checked as if the space were not there yet, so it does not clash
            // with its own name.
            let mut others = tree.clone();
            others.spaces.retain(|s| s.id != space_id);
            for siblings in others.children.values_mut() {
                siblings.retain(|s| s.id != space_id);
            }
            check_space_name(&others, &name, parent_id, dimension_id)?;
            let sibling_slugs: Vec<&str> = others
                .children_of(parent_id)
                .iter()
                .map(|s| s.slug.as_str())
                .collect();
            unique_slug(&slugify(&name), &sibling_slugs)
        } else {
            space.slug.clone()
        };
        let icon = match req.icon {
            Some(icon) => parse_icon(icon.as_deref())?,
            None => space.icon.clone(),
        };

        match self
            .repo
            .update_space_tx(
                &mut tx,
                tenant_id,
                space_id,
                &name,
                &slug,
                parent_id.as_deref(),
                icon.as_deref(),
            )
            .await
        {
            Ok(_) => {}
            Err(sqlx::Error::Database(err)) if err.is_unique_violation() => {
                return Err(SpaceError::Conflict {
                    code: "duplicate_name",
                    message: format!("There is already a space called {name} here."),
                });
            }
            Err(err) => return Err(err.into()),
        }
        tx.commit().await?;

        let moved_from = match (&space.parent_id, moved) {
            (Some(old_parent), true) => {
                Some((old_parent.clone(), tree.ancestors_and_self(old_parent)))
            }
            _ => None,
        };
        let updated_tree = self.load_tree(tenant_id).await?;
        updated_tree
            .get(space_id)
            .cloned()
            .map(|space| SpaceUpdated {
                space,
                paths_changed: renamed || moved,
                moved_from,
                before: tree,
            })
            .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))
    }

    /// The workflows, connections and tables placed in or tagged with any of
    /// `spaces`, as they are placed now.
    pub async fn items_placed_in(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        spaces: &HashSet<String>,
    ) -> Result<PlacedItems, SpaceError> {
        let names = |space_id: &Option<String>, tags: &[String]| {
            space_id.as_ref().is_some_and(|s| spaces.contains(s))
                || tags.iter().any(|t| spaces.contains(t))
        };
        let workflows = self
            .repo
            .list_workflow_records(tenant_id)
            .await?
            .into_iter()
            .filter(|w| names(&w.space_id, &w.tags))
            .map(|w| Placed {
                id: w.workflow_id,
                space_id: w.space_id,
                tags: w.tags,
            })
            .collect();
        let connections = engine
            .space_connections(tenant_id)
            .await
            .map_err(SpaceError::Internal)?
            .into_iter()
            .filter(|c| names(&c.space_id, &c.tags))
            .map(|c| Placed {
                id: c.id,
                space_id: c.space_id,
                tags: c.tags,
            })
            .collect();
        let tables = engine
            .space_tables(tenant_id)
            .await
            .map_err(SpaceError::Internal)?
            .into_iter()
            .filter(|t| names(&t.space_id, &t.tags))
            .map(|t| Placed {
                id: t.id,
                space_id: t.space_id,
                tags: t.tags,
            })
            .collect();
        Ok(PlacedItems {
            workflows,
            connections,
            tables,
        })
    }

    /// What is placed in or tagged with a space or any space inside it.
    pub async fn items_below(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
    ) -> Result<PlacedItems, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        let spaces = tree.descendants_and_self_ids(space_id);
        self.items_placed_in(tenant_id, engine, &spaces).await
    }

    /// Removes a space. Each item placed in it moves to its parent; a tag of
    /// it becomes its parent, unless that is the top space, which is no tag,
    /// and then the tag is dropped. Members' teams lose it.
    ///
    /// Refused for the top space and for a space with spaces inside it: a
    /// subtree is emptied on purpose, not by a cascade. With `dry_run`, only
    /// counts.
    ///
    /// What the engine keeps (connections, tables, triggers) moves first,
    /// then the API's records and the space go in one transaction. Reads take
    /// an item whose space is gone to be at the top, so a removal cut short
    /// leaves nothing lost, and running it again finishes it.
    pub async fn delete_space(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        dry_run: bool,
    ) -> Result<SpaceRemoved, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        let space = tree
            .get(space_id)
            .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?;
        let Some(parent_id) = space.parent_id.clone() else {
            return Err(SpaceError::Conflict {
                code: "top_space",
                message: "The top space cannot be removed.".to_string(),
            });
        };
        let children = tree.children_of(space_id).len();
        if children > 0 {
            return Err(SpaceError::Conflict {
                code: "has_children",
                message: format!(
                    "{} has {children} space{} inside it. Move or remove {} first.",
                    space.name,
                    if children == 1 { "" } else { "s" },
                    if children == 1 { "it" } else { "them" },
                ),
            });
        }
        let tag_to = (parent_id != tree.top.id).then(|| parent_id.clone());
        let parent_ancestors = tree.ancestors_and_self(&parent_id);

        let held = self.repo.space_holdings(tenant_id, space_id).await?;
        // What the engine keeps comes back from the move itself, as it was
        // placed before: no read of the tenant's connections or tables.
        let vacated = engine
            .vacate_space(tenant_id, space_id, &parent_id, tag_to.as_deref(), dry_run)
            .await
            .map_err(SpaceError::Internal)?;
        let mut items = PlacedItems::default();
        if !dry_run {
            match self
                .repo
                .remove_space(tenant_id, space_id, &parent_id, tag_to.as_deref())
                .await
            {
                Ok(Some(workflows)) => {
                    items = PlacedItems {
                        workflows: workflows
                            .into_iter()
                            .map(|(id, space_id, tags)| Placed { id, space_id, tags })
                            .collect(),
                        connections: vacated.connections.clone(),
                        tables: vacated.tables.clone(),
                    };
                }
                Ok(None) => return Err(SpaceError::NotFound("No such space.".to_string())),
                Err(sqlx::Error::Database(err)) if err.is_foreign_key_violation() => {
                    return Err(SpaceError::Conflict {
                        code: "has_children",
                        message: format!(
                            "{} has spaces inside it. Move or remove them first.",
                            space.name
                        ),
                    });
                }
                Err(err) => return Err(err.into()),
            }
        }
        Ok(SpaceRemoved {
            removal: SpaceRemoval {
                space_id: space_id.to_string(),
                moved_to: parent_id,
                tag_moved_to: tag_to,
                dry_run,
                workflows: held.workflows,
                triggers: vacated.triggers,
                connections: vacated.connections.len() as i64,
                tables: vacated.tables.len() as i64,
                members: held.members,
            },
            parent_ancestors,
            items,
            before: tree,
        })
    }

    pub async fn create_dimension(
        &self,
        tenant_id: &str,
        req: CreateDimensionRequest,
    ) -> Result<Dimension, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        if tree.dimensions.len() >= 2 {
            return Err(SpaceError::Conflict {
                code: "too_many_dimensions",
                message: "A workspace can have at most two dimensions.".to_string(),
            });
        }
        let key = req.key.trim().to_lowercase();
        let name = req.name.trim().to_string();
        let noun = req.noun.trim().to_string();
        let none_label = req.none_label.trim().to_string();
        if key.is_empty() || name.is_empty() || noun.is_empty() || none_label.is_empty() {
            return Err(SpaceError::Validation {
                code: "invalid_request",
                message: "Dimension fields must not be empty.".to_string(),
            });
        }
        if tree.dimensions.iter().any(|d| d.key == key) {
            return Err(SpaceError::Conflict {
                code: "duplicate_key",
                message: format!("Dimension '{key}' already exists."),
            });
        }
        let position = i32::try_from(tree.dimensions.len()).unwrap_or(1);
        let dim = DimensionRow {
            id: format!("dim_{}", Uuid::new_v4().simple()),
            org_id: tenant_id.to_string(),
            key,
            name,
            noun,
            none_label,
            position,
            created_at: Utc::now(),
        };
        let mut tx = self.repo.pool().begin().await?;
        self.repo.insert_dimension_tx(&mut tx, &dim).await?;
        tx.commit().await?;

        Ok(Dimension {
            id: dim.id,
            key: dim.key,
            name: dim.name,
            noun: dim.noun,
            none_label: dim.none_label,
            position: dim.position,
        })
    }

    pub async fn batch_create_spaces(
        &self,
        tenant_id: &str,
        req: BatchCreateSpacesRequest,
    ) -> Result<BatchCreateSpacesResponse, SpaceError> {
        let mut tree = self.load_tree(tenant_id).await?;
        let mut refs: BTreeMap<String, String> = BTreeMap::new();
        let mut created_ids: Vec<String> = Vec::new();
        let mut tx = self.repo.pool().begin().await?;

        for item in req.spaces {
            let parent_id = if let Some(pid) = item.parent_id.as_deref().filter(|s| !s.is_empty()) {
                pid.to_string()
            } else if let Some(pref) = item.parent_ref.as_deref().filter(|s| !s.is_empty()) {
                refs.get(pref)
                    .cloned()
                    .ok_or_else(|| SpaceError::NotFound(format!("Unknown parentRef '{pref}'.")))?
            } else {
                tree.top.id.clone()
            };

            let parent = tree
                .get(&parent_id)
                .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?
                .clone();

            let dim_id = if parent.parent_id.is_none() {
                if tree.dimension(Some(&item.dimension_id)).is_none() {
                    return Err(SpaceError::NotFound("No such dimension.".to_string()));
                }
                item.dimension_id.clone()
            } else {
                if item.dimension_id != parent.dimension_id.as_deref().unwrap_or("") {
                    return Err(SpaceError::Conflict {
                        code: "region_not_top_level",
                        message: "A region is always top level.".to_string(),
                    });
                }
                item.dimension_id.clone()
            };

            let name = item.name.trim().to_string();
            check_space_name(&tree, &name, &parent.id, &dim_id)?;

            let sibling_slugs: Vec<&str> = tree
                .children_of(&parent.id)
                .iter()
                .map(|s| s.slug.as_str())
                .collect();
            let slug = unique_slug(&slugify(&name), &sibling_slugs);
            let now = Utc::now();
            let id = format!("sp_{}", Uuid::new_v4().simple());

            let rec = SpaceRowRecord {
                id: id.clone(),
                org_id: tenant_id.to_string(),
                name: name.clone(),
                slug: slug.clone(),
                parent_id: Some(parent.id.clone()),
                dimension_id: Some(dim_id.clone()),
                icon: None,
                created_at: now,
            };
            self.repo.insert_space_tx(&mut tx, &rec).await?;

            // Keep in-memory tree updated for subsequent batch items.
            let mut path = parent.path.clone();
            path.push(SpaceRef {
                id: parent.id.clone(),
                name: parent.name.clone(),
                slug: parent.slug.clone(),
            });
            let space_dto = Space {
                id: id.clone(),
                name,
                slug,
                parent_id: Some(parent.id.clone()),
                dimension_id: Some(dim_id),
                path,
                icon: None,
                created_at: now,
            };
            tree.by_id.insert(id.clone(), space_dto.clone());
            tree.children
                .entry(parent.id.clone())
                .or_default()
                .push(space_dto.clone());
            tree.spaces.push(space_dto);

            refs.insert(item.ref_, id.clone());
            created_ids.push(id);
        }

        tx.commit().await?;
        let final_tree = self.load_tree(tenant_id).await?;
        let spaces = created_ids
            .into_iter()
            .filter_map(|id| final_tree.get(&id).cloned())
            .collect();
        Ok(BatchCreateSpacesResponse { spaces, refs })
    }

    pub async fn resolve_space_scope(
        &self,
        tenant_id: &str,
        space_id: &str,
        cut: Option<&str>,
        _deep: bool,
    ) -> Result<SpaceScopeFilter, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        if tree.get(space_id).is_none() {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }
        let clean_cut = cut
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let cut_space_ids = if let Some(cut_id) = clean_cut.as_deref() {
            if tree.get(cut_id).is_none() {
                return Err(SpaceError::NotFound("No such space.".to_string()));
            }
            Some(tree.descendants_and_self_ids(cut_id))
        } else {
            None
        };
        Ok(SpaceScopeFilter {
            scope: Scope {
                space_id: space_id.to_string(),
                cut: clean_cut,
            },
            top_space_id: tree.top.id.clone(),
            space_ids: tree.descendants_and_self_ids(space_id),
            cut_space_ids,
        })
    }

    pub async fn compute_ancestor_chain(
        &self,
        tenant_id: &str,
        space_id: &str,
    ) -> Result<Vec<String>, SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        if tree.get(space_id).is_none() {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }
        Ok(tree.ancestors_and_self(space_id))
    }

    pub async fn compute_space_overview(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        cut: Option<&str>,
    ) -> Result<SpaceOverview, SpaceError> {
        let clean_cut = cut
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let data = self
            .load_telemetry_context(tenant_id, engine, space_id, clean_cut.as_deref())
            .await?;

        let scope = Scope {
            space_id: space_id.to_string(),
            cut: clean_cut.clone(),
        };
        let rollup = compute_rollup_for_scope(&data, &scope, None);

        let children = if scope.cut.is_none() {
            data.tree
                .visible_children(space_id)
                .into_iter()
                .map(|child| {
                    let sub_space_names = data
                        .tree
                        .children_of(&child.id)
                        .iter()
                        .map(|s| s.name.clone())
                        .collect();
                    let child_scope = Scope {
                        space_id: child.id.clone(),
                        cut: None,
                    };
                    let child_rollup = compute_rollup_for_scope(&data, &child_scope, None);
                    SpaceRow {
                        space: child,
                        sub_space_names,
                        rollup: child_rollup,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        let in_cut = |sid: &str, tags: &[String]| data.tree.in_scope(sid, tags, &scope);
        let direct = |sid: &str, tags: &[String]| {
            if scope.cut.is_some() {
                in_cut(sid, tags)
            } else {
                sid == scope.space_id
            }
        };

        let attention = compute_attention_items(&data, &scope);

        let workflows = data
            .workflows
            .iter()
            .filter(|w| direct(&w.effective_space_id, &w.tags))
            .map(|w| build_workflow_summary(&data, w, &scope.space_id))
            .collect();

        let connections = data
            .connections
            .iter()
            .filter(|c| direct(&c.effective_space_id, &c.tags))
            .map(|c| build_connection_summary(&data, c, &scope))
            .collect();

        let tables = data
            .tables
            .iter()
            .filter(|t| direct(&t.effective_space_id, &t.tags))
            .map(|t| build_table_summary(&data, t, &scope))
            .collect();

        Ok(SpaceOverview {
            scope,
            rollup,
            children,
            attention,
            workflows,
            connections,
            tables,
        })
    }

    pub async fn compute_rollup(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        cut: Option<&str>,
        include_children: bool,
    ) -> Result<RollupResponse, SpaceError> {
        let clean_cut = cut
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let data = self
            .load_telemetry_context(tenant_id, engine, space_id, clean_cut.as_deref())
            .await?;

        let scope = Scope {
            space_id: space_id.to_string(),
            cut: clean_cut,
        };
        let self_rollup = compute_rollup_for_scope(&data, &scope, None);

        let children = if include_children && scope.cut.is_none() {
            data.tree
                .visible_children(space_id)
                .into_iter()
                .map(|child| {
                    let sub_space_names = data
                        .tree
                        .children_of(&child.id)
                        .iter()
                        .map(|s| s.name.clone())
                        .collect();
                    let child_scope = Scope {
                        space_id: child.id.clone(),
                        cut: None,
                    };
                    let child_rollup = compute_rollup_for_scope(&data, &child_scope, None);
                    SpaceRow {
                        space: child,
                        sub_space_names,
                        rollup: child_rollup,
                    }
                })
                .collect()
        } else {
            Vec::new()
        };

        Ok(RollupResponse {
            self_: self_rollup,
            children,
        })
    }

    pub async fn compute_groups(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        by: Option<&str>,
    ) -> Result<GroupsResponse, SpaceError> {
        let by_id = by.map(str::trim).filter(|s| !s.is_empty()).ok_or_else(|| {
            SpaceError::InvalidRequest("Query parameter 'by' is required.".into())
        })?;

        let data = self
            .load_telemetry_context(tenant_id, engine, space_id, None)
            .await?;

        let space = data
            .tree
            .get(space_id)
            .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?;
        let dimension = data
            .tree
            .dimension(Some(by_id))
            .ok_or_else(|| SpaceError::NotFound("No such dimension.".to_string()))?
            .clone();

        if space.dimension_id.as_deref() == Some(by_id) {
            return Err(SpaceError::Validation {
                code: "same_dimension",
                message: "Group by another dimension.".to_string(),
            });
        }

        fn build_group_row(data: &TelemetryContext, space_id: &str, value: Space) -> GroupRow {
            let children_spaces = data.tree.children_of(&value.id);
            let note = if children_spaces.is_empty() {
                None
            } else {
                Some(
                    children_spaces
                        .iter()
                        .map(|c| c.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", "),
                )
            };
            let rollup = compute_rollup_for_scope(
                data,
                &Scope {
                    space_id: space_id.to_string(),
                    cut: Some(value.id.clone()),
                },
                None,
            );
            let children = children_spaces
                .iter()
                .cloned()
                .map(|c| build_group_row(data, space_id, c))
                .collect();

            GroupRow {
                value: Some(value.clone()),
                label: value.name,
                note,
                rollup,
                children,
            }
        }

        let mut rows: Vec<GroupRow> = data
            .tree
            .children_in(&data.tree.top.id, Some(by_id))
            .into_iter()
            .map(|v| build_group_row(&data, space_id, v))
            .collect();

        // Always append the "None" row last.
        rows.push(GroupRow {
            value: None,
            label: dimension.none_label.clone(),
            note: Some(format!("Work for every {}", dimension.noun)),
            rollup: compute_rollup_for_scope(
                &data,
                &Scope {
                    space_id: space_id.to_string(),
                    cut: None,
                },
                Some(&dimension.id),
            ),
            children: Vec::new(),
        });

        Ok(GroupsResponse { dimension, rows })
    }

    pub async fn grouping_suggestion(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
    ) -> Result<Option<GroupingSuggestion>, SpaceError> {
        if let Some(snap) = crate::config::try_entitlements_for(tenant_id) {
            snap.require_feature(crate::entitlements::FeatureKey::Database)
                .map_err(crate::entitlement_error::EntitlementDenial::from)?;
        }
        let tree = self.load_tree(tenant_id).await?;
        if tree.get(space_id).is_none() {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }
        let dismissed = self.repo.is_grouping_dismissed(tenant_id, space_id).await?;
        if dismissed {
            return Ok(None);
        }
        let tables = engine
            .space_tables(tenant_id)
            .await
            .map_err(SpaceError::Internal)?;
        Ok(compute_grouping_suggestion(
            space_id,
            &tree.top.id,
            &tables,
            dismissed,
        ))
    }

    pub async fn apply_grouping(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        req: ApplyGroupingRequest,
    ) -> Result<ApplyGroupingResponse, SpaceError> {
        apply_grouping_with_store(&self.repo, tenant_id, engine, space_id, req).await
    }

    pub async fn dismiss_grouping(
        &self,
        tenant_id: &str,
        space_id: &str,
    ) -> Result<(), SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        if tree.get(space_id).is_none() {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }
        self.repo.dismiss_grouping(tenant_id, space_id).await?;
        Ok(())
    }

    pub(crate) async fn validate_space_and_tags(
        &self,
        tenant_id: &str,
        space_id: Option<&str>,
        tags: Option<&[String]>,
        default_to_top: bool,
    ) -> Result<(Option<String>, Vec<String>), SpaceError> {
        let tree = self.load_tree(tenant_id).await?;
        let resolved_space = match space_id {
            Some(sid) => {
                let trimmed = sid.trim();
                if trimmed.is_empty() || tree.get(trimmed).is_none() {
                    return Err(SpaceError::NotFound(format!("Space '{sid}' not found.")));
                }
                Some(trimmed.to_string())
            }
            None if default_to_top => Some(tree.top.id.clone()),
            None => None,
        };

        let dim0_id = tree.first_dimension().map(|d| d.id.as_str());
        let mut seen = HashSet::new();
        let mut resolved_tags = Vec::new();
        if let Some(raw_tags) = tags {
            for tag_id in raw_tags {
                let trimmed = tag_id.trim();
                let Some(space) = tree.get(trimmed) else {
                    return Err(SpaceError::NotFound(format!(
                        "Tag space '{tag_id}' not found."
                    )));
                };
                // Tag spaces must live in a secondary dimension (not dim 0 and not top space).
                if space.parent_id.is_none()
                    || (dim0_id.is_some() && space.dimension_id.as_deref() == dim0_id)
                {
                    return Err(SpaceError::NotFound(format!(
                        "Tag space '{tag_id}' must belong to a secondary dimension."
                    )));
                }
                if seen.insert(trimmed.to_string()) {
                    resolved_tags.push(trimmed.to_string());
                }
            }
        }
        Ok((resolved_space, resolved_tags))
    }

    pub(crate) async fn upsert_table_placement(
        &self,
        tenant_id: &str,
        schema_id: &str,
        space_id: Option<&str>,
        tags: &[String],
    ) -> Result<(), SpaceError> {
        self.repo
            .upsert_object_schema_placement(tenant_id, schema_id, space_id, tags)
            .await?;
        Ok(())
    }

    pub(crate) async fn delete_table_placement(
        &self,
        tenant_id: &str,
        schema_id: &str,
    ) -> Result<(), SpaceError> {
        self.repo
            .delete_object_schema_placement(tenant_id, schema_id)
            .await?;
        Ok(())
    }

    pub(crate) async fn connection_used_by(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        connection_id: &str,
    ) -> Result<Vec<WorkflowSummary>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let out = data
            .workflows
            .iter()
            .filter(|w| workflow_uses_connection(&data, w, connection_id))
            .map(|w| build_workflow_summary(&data, w, &ws.top_space_id))
            .collect();
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_connection_summaries(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: Option<&str>,
        cut: Option<&str>,
        deep: Option<bool>,
        q: Option<&str>,
        flag: Option<&str>,
        sort: Option<&str>,
        page: Option<u32>,
        size: Option<u32>,
    ) -> Result<Page<ConnectionSummary>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let deep_flag = deep.unwrap_or(space_id.is_none());
        let resolved_space = space_id.unwrap_or(&ws.top_space_id).to_string();
        let data = self
            .load_telemetry_context(tenant_id, engine, &resolved_space, cut)
            .await?;
        let scope = Scope {
            space_id: resolved_space.clone(),
            cut: cut.map(str::to_string),
        };
        let q_lower = q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let attention_only = flag == Some("attention");

        let mut items: Vec<ConnectionSummary> = data
            .connections
            .iter()
            .filter(|c| {
                item_matches_scope(
                    &data.tree,
                    &c.effective_space_id,
                    &c.tags,
                    &scope,
                    deep_flag,
                )
            })
            .map(|c| build_connection_summary(&data, c, &scope))
            .filter(|summary| {
                if let Some(ref ql) = q_lower
                    && !summary.title.to_lowercase().contains(ql)
                    && !summary.app.to_lowercase().contains(ql)
                {
                    return false;
                }
                if attention_only && !summary.needs_attention {
                    return false;
                }
                true
            })
            .collect();

        match sort {
            Some("health") => items.sort_by(|a, b| {
                tone_priority(a.health.tone)
                    .cmp(&tone_priority(b.health.tone))
                    .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            }),
            _ => items.sort_by(|a, b| {
                a.title
                    .to_lowercase()
                    .cmp(&b.title.to_lowercase())
                    .then_with(|| a.id.cmp(&b.id))
            }),
        }

        Ok(Page::paginate(items, page, size))
    }

    pub(crate) async fn connection_overview(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        connection_id: &str,
    ) -> Result<Option<ConnectionOverviewData>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let scope = Scope {
            space_id: ws.top_space_id.clone(),
            cut: None,
        };
        let Some(conn) = data.connections.iter().find(|c| c.info.id == connection_id) else {
            return Ok(None);
        };
        let connection = build_connection_summary(&data, conn, &scope);
        let used_by = data
            .workflows
            .iter()
            .filter(|w| workflow_uses_connection(&data, w, connection_id))
            .map(|w| build_workflow_summary(&data, w, &ws.top_space_id))
            .collect();
        Ok(Some(ConnectionOverviewData {
            connection,
            used_by,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_table_summaries(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: Option<&str>,
        cut: Option<&str>,
        deep: Option<bool>,
        q: Option<&str>,
        flag: Option<&str>,
        sort: Option<&str>,
        page: Option<u32>,
        size: Option<u32>,
    ) -> Result<Page<TableSummary>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let deep_flag = deep.unwrap_or(space_id.is_none());
        let resolved_space = space_id.unwrap_or(&ws.top_space_id).to_string();
        let data = self
            .load_telemetry_context(tenant_id, engine, &resolved_space, cut)
            .await?;
        let scope = Scope {
            space_id: resolved_space.clone(),
            cut: cut.map(str::to_string),
        };
        let q_lower = q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let unused_only = flag == Some("unused");

        let mut items: Vec<TableSummary> = data
            .tables
            .iter()
            .filter(|t| {
                item_matches_scope(
                    &data.tree,
                    &t.effective_space_id,
                    &t.tags,
                    &scope,
                    deep_flag,
                )
            })
            .map(|t| build_table_summary(&data, t, &scope))
            .filter(|summary| {
                if let Some(ref ql) = q_lower
                    && !summary.name.to_lowercase().contains(ql)
                {
                    return false;
                }
                if unused_only && !summary.unused {
                    return false;
                }
                true
            })
            .collect();

        match sort {
            Some("lastWritten") => items.sort_by(|a, b| {
                b.last_written_at
                    .cmp(&a.last_written_at)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            }),
            _ => items.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.id.cmp(&b.id))
            }),
        }

        Ok(Page::paginate(items, page, size))
    }

    pub(crate) async fn table_detail_usage(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        table_id_or_name: &str,
    ) -> Result<Option<TableOverviewData>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let Some(table) = data
            .tables
            .iter()
            .find(|t| table_matches_ref(t, table_id_or_name))
        else {
            return Ok(None);
        };
        let scope = Scope {
            space_id: ws.top_space_id.clone(),
            cut: None,
        };
        let summary = build_table_summary(&data, table, &scope);
        let written_by: Vec<WorkflowSummary> = data
            .workflows
            .iter()
            .filter(|w| w.writes_tables.iter().any(|r| table_matches_ref(table, r)))
            .map(|w| build_workflow_summary(&data, w, &ws.top_space_id))
            .collect();
        let read_by: Vec<WorkflowSummary> = data
            .workflows
            .iter()
            .filter(|w| w.reads_tables.iter().any(|r| table_matches_ref(table, r)))
            .map(|w| build_workflow_summary(&data, w, &ws.top_space_id))
            .collect();
        Ok(Some(TableOverviewData {
            table: summary,
            written_by,
            read_by,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn list_workflow_summaries(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: Option<&str>,
        cut: Option<&str>,
        deep: Option<bool>,
        q: Option<&str>,
        flag: Option<&str>,
        sort: Option<&str>,
        page: Option<u32>,
        size: Option<u32>,
    ) -> Result<Page<WorkflowSummary>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let deep_flag = deep.unwrap_or(space_id.is_none());
        let resolved_space = space_id.unwrap_or(&ws.top_space_id).to_string();
        let data = self
            .load_telemetry_context(tenant_id, engine, &resolved_space, cut)
            .await?;
        let scope = Scope {
            space_id: resolved_space.clone(),
            cut: cut.map(str::to_string),
        };
        let q_lower = q
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase);
        let attention_only = flag == Some("attention");

        let mut items: Vec<WorkflowSummary> = data
            .workflows
            .iter()
            .filter(|w| {
                item_matches_scope(
                    &data.tree,
                    &w.effective_space_id,
                    &w.tags,
                    &scope,
                    deep_flag,
                )
            })
            .map(|w| build_workflow_summary(&data, w, &scope.space_id))
            .filter(|summary| {
                if let Some(ref ql) = q_lower
                    && !summary.name.to_lowercase().contains(ql)
                    && !summary.id.to_lowercase().contains(ql)
                {
                    return false;
                }
                if attention_only && !summary.needs_attention {
                    return false;
                }
                true
            })
            .collect();

        match sort {
            Some("lastRun") => items.sort_by(|a, b| {
                let at_a = a.last_run.as_ref().map(|r| r.at);
                let at_b = b.last_run.as_ref().map(|r| r.at);
                at_b.cmp(&at_a)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                    .then_with(|| a.id.cmp(&b.id))
            }),
            _ => items.sort_by(|a, b| {
                a.name
                    .to_lowercase()
                    .cmp(&b.name.to_lowercase())
                    .then_with(|| a.id.cmp(&b.id))
            }),
        }

        Ok(Page::paginate(items, page, size))
    }

    pub(crate) async fn get_workflow_summary(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        workflow_id: &str,
    ) -> Result<Option<WorkflowSummary>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        Ok(data
            .workflow_by_id
            .get(workflow_id)
            .map(|&idx| build_workflow_summary(&data, &data.workflows[idx], &ws.top_space_id)))
    }

    pub(crate) async fn workflow_overview(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        workflow_id: &str,
    ) -> Result<Option<WorkflowOverviewData>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let Some(&wf_idx) = data.workflow_by_id.get(workflow_id) else {
            return Ok(None);
        };
        let wf = &data.workflows[wf_idx];
        let scope = Scope {
            space_id: ws.top_space_id.clone(),
            cut: None,
        };
        let workflow = build_workflow_summary(&data, wf, &ws.top_space_id);
        let attention: Vec<AttentionItem> = compute_attention_items(&data, &scope)
            .into_iter()
            .filter(|item| match item {
                AttentionItem::Failure {
                    workflow_id: wid, ..
                } => wid == workflow_id,
                AttentionItem::Decision { decision_id, .. } => data
                    .telemetry
                    .open_decisions
                    .iter()
                    .any(|d| d.decision_id == *decision_id && d.workflow_id == workflow_id),
            })
            .collect();
        let connections: Vec<ConnectionSummary> = data
            .connections
            .iter()
            .filter(|c| workflow_uses_connection(&data, wf, &c.info.id))
            .map(|c| build_connection_summary(&data, c, &scope))
            .collect();
        let reads: Vec<TableSummary> = data
            .tables
            .iter()
            .filter(|t| wf.reads_tables.iter().any(|r| table_matches_ref(t, r)))
            .map(|t| build_table_summary(&data, t, &scope))
            .collect();
        let writes: Vec<TableSummary> = data
            .tables
            .iter()
            .filter(|t| wf.writes_tables.iter().any(|r| table_matches_ref(t, r)))
            .map(|t| build_table_summary(&data, t, &scope))
            .collect();
        let hands_work_to = wf
            .hands_work_to
            .iter()
            .find_map(|target_id| data.workflow_by_id.get(target_id))
            .map(|&idx| build_workflow_summary(&data, &data.workflows[idx], &ws.top_space_id));
        let started_from: Vec<WorkflowSummary> = data
            .workflows
            .iter()
            .filter(|other| other.hands_work_to.iter().any(|id| id == workflow_id))
            .map(|other| build_workflow_summary(&data, other, &ws.top_space_id))
            .collect();

        Ok(Some(WorkflowOverviewData {
            workflow,
            version: wf.record.version,
            steps: wf
                .record
                .lisp_source
                .as_deref()
                .and_then(flow_steps)
                .unwrap_or_else(|| wf.steps.clone()),
            attention,
            connections,
            reads,
            writes,
            hands_work_to,
            started_from,
        }))
    }

    async fn load_telemetry_context(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        space_id: &str,
        cut: Option<&str>,
    ) -> Result<TelemetryContext, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let spaces = self.repo.list_spaces(tenant_id).await?;
        let dims = self.repo.list_dimensions(tenant_id).await?;
        let tree = SpaceTree::from_records(&spaces, &dims)?;

        if tree.get(space_id).is_none() {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }
        if let Some(cut_id) = cut
            && tree.get(cut_id).is_none()
        {
            return Err(SpaceError::NotFound("No such space.".to_string()));
        }

        let raw_workflows = self.repo.list_workflow_records(tenant_id).await?;
        let raw_triggers = self.repo.list_workflow_triggers(tenant_id).await?;
        let members = self.repo.list_members(tenant_id).await?;

        let (today_start_utc, hour_buckets_utc) =
            compute_timezone_window(&ws.time_zone, Utc::now());

        let (raw_conns, raw_tables, runtime_telemetry) = tokio::join!(
            engine.space_connections(tenant_id),
            engine.space_tables(tenant_id),
            engine.space_runtime_telemetry(tenant_id, today_start_utc, hour_buckets_utc)
        );

        let raw_conns = raw_conns.unwrap_or_else(|e| {
            tracing::warn!(tenant = %tenant_id, error = %e, "space_connections unavailable");
            Vec::new()
        });
        let raw_tables = raw_tables.unwrap_or_else(|e| {
            tracing::warn!(tenant = %tenant_id, error = %e, "space_tables unavailable");
            Vec::new()
        });
        let telemetry = runtime_telemetry.unwrap_or_else(|e| {
            tracing::warn!(tenant = %tenant_id, error = %e, "space_runtime_telemetry unavailable");
            Default::default()
        });

        let mut triggers_by_wf: HashMap<String, Vec<WorkflowTriggerRecord>> = HashMap::new();
        for t in raw_triggers {
            triggers_by_wf
                .entry(t.workflow_id.clone())
                .or_default()
                .push(t);
        }

        let conn_by_id: HashMap<String, &SpaceConnectionInfo> =
            raw_conns.iter().map(|c| (c.id.clone(), c)).collect();

        let workflows: Vec<WorkflowContext> = raw_workflows
            .into_iter()
            .map(|wf| {
                let effective_space_id = wf
                    .space_id
                    .clone()
                    .filter(|s| tree.get(s).is_some())
                    .unwrap_or_else(|| tree.top.id.clone());
                let inspected =
                    inspect_workflow_full(wf.definition.as_ref(), wf.lisp_source.as_deref());
                let wf_triggers = triggers_by_wf.remove(&wf.workflow_id).unwrap_or_default();
                let samples_received = wf_triggers
                    .iter()
                    .filter(|t| t.sample_status.as_deref() == Some("received"))
                    .count() as i64;
                let start = wf_triggers.first().map(|t| trigger_to_start(tenant_id, t));
                let app_trigger_names: Vec<String> = wf_triggers
                    .iter()
                    .filter(|t| {
                        t.start_source.as_deref() == Some("app") || t.trigger_type == "APPLICATION"
                    })
                    .filter_map(|t| t.app.clone())
                    .filter(|a| !a.trim().is_empty())
                    .collect();

                let needs_connection = inspected
                    .referenced_connections
                    .iter()
                    .find_map(|cid| match conn_by_id.get(cid) {
                        None => Some(format_connection_display_name(cid)),
                        Some(c) if c.status != "ACTIVE" => Some(format_connection_display_name(
                            c.integration_id.as_deref().unwrap_or(&c.title),
                        )),
                        _ => None,
                    })
                    .or_else(|| {
                        app_trigger_names.iter().find_map(|app_name| {
                            let has_active = raw_conns.iter().any(|c| {
                                c.status == "ACTIVE" && app_matches_connection(app_name, c)
                            });
                            (!has_active).then(|| format_connection_display_name(app_name))
                        })
                    });

                let tags = wf.tags.clone();
                WorkflowContext {
                    record: wf,
                    effective_space_id,
                    tags,
                    step_count: inspected.step_count,
                    steps: inspected.steps,
                    referenced_connections: inspected.referenced_connections,
                    reads_tables: inspected.reads,
                    writes_tables: inspected.writes,
                    hands_work_to: inspected.hands_work_to,
                    embed_steps: inspected.embed_steps,
                    app_triggers: app_trigger_names,
                    needs_connection,
                    start,
                    samples_received,
                }
            })
            .collect();

        let connections: Vec<ConnectionContext> = raw_conns
            .into_iter()
            .map(|c| {
                let effective_space_id = c
                    .space_id
                    .clone()
                    .filter(|s| tree.get(s).is_some())
                    .unwrap_or_else(|| tree.top.id.clone());
                ConnectionContext {
                    effective_space_id,
                    tags: c.tags.clone(),
                    info: c,
                }
            })
            .collect();

        let tables: Vec<TableContext> = raw_tables
            .into_iter()
            .map(|t| {
                let effective_space_id = t
                    .space_id
                    .clone()
                    .filter(|s| tree.get(s).is_some())
                    .unwrap_or_else(|| tree.top.id.clone());
                TableContext {
                    effective_space_id,
                    tags: t.tags.clone(),
                    info: t,
                }
            })
            .collect();

        let member_names: HashMap<String, String> = members
            .into_iter()
            .map(|m| {
                let display = m.name.filter(|s| !s.trim().is_empty()).unwrap_or(m.email);
                (m.user_id, display)
            })
            .collect();

        let workflow_by_id: HashMap<String, usize> = workflows
            .iter()
            .enumerate()
            .map(|(i, w)| (w.record.workflow_id.clone(), i))
            .collect();

        Ok(TelemetryContext {
            tree,
            workflows,
            workflow_by_id,
            connections,
            tables,
            telemetry,
            member_names,
        })
    }

    pub(crate) async fn project_rollups_for_placements(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        placements: &[(String, Vec<String>)],
        cut_scopes: &[Scope],
    ) -> Result<Vec<Rollup>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        Ok(collect_affected_rollups(&data, placements, cut_scopes))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn project_workflow_live_bundle(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        workflow_id: &str,
        prev_space_id: Option<&str>,
        prev_tags: &[String],
        extra_table_refs: &[String],
        cut_scopes: &[Scope],
    ) -> Result<Option<WorkflowLiveBundle>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let Some(&wf_idx) = data.workflow_by_id.get(workflow_id) else {
            return Ok(None);
        };
        let wf = &data.workflows[wf_idx];
        let summary = build_workflow_summary(&data, wf, &data.tree.top.id);
        let (scope_ctx, space_paths) = build_scope_match_and_paths(
            &data.tree,
            &wf.effective_space_id,
            &wf.tags,
            prev_space_id,
            prev_tags,
        );

        let mut placements = vec![(wf.effective_space_id.clone(), wf.tags.clone())];
        if let Some(ps) = prev_space_id {
            placements.push((ps.to_string(), prev_tags.to_vec()));
        }

        let mut table_refs: Vec<String> = wf
            .writes_tables
            .iter()
            .chain(wf.reads_tables.iter())
            .chain(extra_table_refs.iter())
            .cloned()
            .collect();
        table_refs.sort();
        table_refs.dedup();

        let top_scope = Scope {
            space_id: data.tree.top.id.clone(),
            cut: None,
        };
        let mut affected_tables = Vec::new();
        for t in &data.tables {
            if table_refs.iter().any(|r| table_matches_ref(t, r)) {
                let (t_ctx, t_paths) = build_scope_match_and_paths(
                    &data.tree,
                    &t.effective_space_id,
                    &t.tags,
                    None,
                    &[],
                );
                affected_tables.push(TableLivePayload {
                    table: build_table_summary(&data, t, &top_scope),
                    space_paths: t_paths,
                    scope_ctx: t_ctx,
                });
            }
        }

        let rollups = collect_affected_rollups(&data, &placements, cut_scopes);
        Ok(Some(WorkflowLiveBundle {
            workflow: summary,
            space_paths,
            scope_ctx,
            affected_tables,
            rollups,
        }))
    }

    pub(crate) async fn project_connection_live_bundle(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        connection_id: &str,
        prev_space_id: Option<&str>,
        prev_tags: &[String],
        cut_scopes: &[Scope],
    ) -> Result<Option<ConnectionLiveBundle>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let Some(conn) = data.connections.iter().find(|c| c.info.id == connection_id) else {
            return Ok(None);
        };
        let top_scope = Scope {
            space_id: data.tree.top.id.clone(),
            cut: None,
        };
        let connection = build_connection_summary(&data, conn, &top_scope);
        let (scope_ctx, space_paths) = build_scope_match_and_paths(
            &data.tree,
            &conn.effective_space_id,
            &conn.tags,
            prev_space_id,
            prev_tags,
        );
        let mut used_by_placements = Vec::new();
        let mut affected_workflows = Vec::new();
        let mut placements = vec![(conn.effective_space_id.clone(), conn.tags.clone())];
        if let Some(ps) = prev_space_id {
            placements.push((ps.to_string(), prev_tags.to_vec()));
        }

        for wf in &data.workflows {
            let uses_conn = workflow_uses_connection(&data, wf, connection_id);
            let app_matches = !wf.app_triggers.is_empty()
                && wf
                    .app_triggers
                    .iter()
                    .any(|app_name| app_matches_connection(app_name, &conn.info));
            if uses_conn || app_matches {
                let (wf_ctx, wf_paths) = build_scope_match_and_paths(
                    &data.tree,
                    &wf.effective_space_id,
                    &wf.tags,
                    None,
                    &[],
                );
                if uses_conn {
                    used_by_placements.push(wf_ctx.clone());
                }
                affected_workflows.push((
                    build_workflow_summary(&data, wf, &data.tree.top.id),
                    wf_paths,
                    wf_ctx,
                ));
                placements.push((wf.effective_space_id.clone(), wf.tags.clone()));
            }
        }

        let rollups = collect_affected_rollups(&data, &placements, cut_scopes);
        Ok(Some(ConnectionLiveBundle {
            connection,
            space_paths,
            used_by_placements,
            scope_ctx,
            affected_workflows,
            rollups,
        }))
    }

    pub(crate) async fn project_table_live_bundle(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        table_id_or_name: &str,
        prev_space_id: Option<&str>,
        prev_tags: &[String],
        cut_scopes: &[Scope],
    ) -> Result<Option<TableLiveBundle>, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let Some(table) = data
            .tables
            .iter()
            .find(|t| table_matches_ref(t, table_id_or_name))
        else {
            return Ok(None);
        };
        let top_scope = Scope {
            space_id: data.tree.top.id.clone(),
            cut: None,
        };
        let summary = build_table_summary(&data, table, &top_scope);
        let (scope_ctx, space_paths) = build_scope_match_and_paths(
            &data.tree,
            &table.effective_space_id,
            &table.tags,
            prev_space_id,
            prev_tags,
        );
        let mut placements = vec![(table.effective_space_id.clone(), table.tags.clone())];
        if let Some(ps) = prev_space_id {
            placements.push((ps.to_string(), prev_tags.to_vec()));
        }
        let rollups = collect_affected_rollups(&data, &placements, cut_scopes);
        Ok(Some(TableLiveBundle {
            table: TableLivePayload {
                table: summary,
                space_paths,
                scope_ctx,
            },
            rollups,
        }))
    }

    pub(crate) async fn project_tables_and_rollups_bundle(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        table_refs: &[String],
        extra_placements: &[(String, Vec<String>)],
        cut_scopes: &[Scope],
    ) -> Result<(Vec<TableLivePayload>, Vec<Rollup>), SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let top_scope = Scope {
            space_id: data.tree.top.id.clone(),
            cut: None,
        };
        let mut tables = Vec::new();
        let mut placements: Vec<(String, Vec<String>)> = extra_placements.to_vec();
        for t in &data.tables {
            if table_refs.iter().any(|r| table_matches_ref(t, r)) {
                let (scope_ctx, space_paths) = build_scope_match_and_paths(
                    &data.tree,
                    &t.effective_space_id,
                    &t.tags,
                    None,
                    &[],
                );
                tables.push(TableLivePayload {
                    table: build_table_summary(&data, t, &top_scope),
                    space_paths,
                    scope_ctx,
                });
                placements.push((t.effective_space_id.clone(), t.tags.clone()));
            }
        }
        let rollups = collect_affected_rollups(&data, &placements, cut_scopes);
        Ok((tables, rollups))
    }

    /// The live events for items moved between spaces, or whose shown paths
    /// changed when a space moved or was renamed, projected at once: the data
    /// is read once and each rollup is computed once.
    ///
    /// `before` is the space tree as it was, and each item in `items` is
    /// placed as it was: where it was is read against that tree, so the views
    /// it left are found even when its space has since moved or gone.
    /// `extra_before` and `extra_now` are further placements, in the old tree
    /// and the current one, whose rollups changed: a parent that lost a space
    /// or gained one.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn project_placements_live_bundle(
        &self,
        tenant_id: &str,
        engine: &dyn Engine,
        before: &SpaceTree,
        items: &PlacedItems,
        extra_before: &[(String, Vec<String>)],
        extra_now: &[(String, Vec<String>)],
        cut_scopes: &[Scope],
    ) -> Result<PlacementsLiveBundle, SpaceError> {
        let ws = self.repo.ensure_workspace_and_top_space(tenant_id).await?;
        let data = self
            .load_telemetry_context(tenant_id, engine, &ws.top_space_id, None)
            .await?;
        let top_scope = Scope {
            space_id: data.tree.top.id.clone(),
            cut: None,
        };
        let mut was: Vec<(String, Vec<String>)> = extra_before.to_vec();
        let mut now: Vec<(String, Vec<String>)> = extra_now.to_vec();
        let mut bundle = PlacementsLiveBundle::default();

        for item in &items.workflows {
            let Some(&idx) = data.workflow_by_id.get(&item.id) else {
                continue;
            };
            let wf = &data.workflows[idx];
            let (scope_ctx, space_paths) =
                scope_since(&data.tree, &wf.effective_space_id, &wf.tags, before, item);
            bundle.workflows.push((
                build_workflow_summary(&data, wf, &data.tree.top.id),
                space_paths,
                scope_ctx,
            ));
            was.push(placed_in(before, item));
            now.push((wf.effective_space_id.clone(), wf.tags.clone()));
        }
        for item in &items.connections {
            let Some(conn) = data.connections.iter().find(|c| c.info.id == item.id) else {
                continue;
            };
            let (scope_ctx, space_paths) = scope_since(
                &data.tree,
                &conn.effective_space_id,
                &conn.tags,
                before,
                item,
            );
            let used_by_placements = data
                .workflows
                .iter()
                .filter(|wf| workflow_uses_connection(&data, wf, &item.id))
                .map(|wf| {
                    build_scope_match_and_paths(
                        &data.tree,
                        &wf.effective_space_id,
                        &wf.tags,
                        None,
                        &[],
                    )
                    .0
                })
                .collect();
            bundle.connections.push(ConnectionLivePayload {
                connection: build_connection_summary(&data, conn, &top_scope),
                space_paths,
                used_by_placements,
                scope_ctx,
            });
            was.push(placed_in(before, item));
            now.push((conn.effective_space_id.clone(), conn.tags.clone()));
        }
        for item in &items.tables {
            let Some(table) = data.tables.iter().find(|t| t.info.id == item.id) else {
                continue;
            };
            let (scope_ctx, space_paths) = scope_since(
                &data.tree,
                &table.effective_space_id,
                &table.tags,
                before,
                item,
            );
            bundle.tables.push(TableLivePayload {
                table: build_table_summary(&data, table, &top_scope),
                space_paths,
                scope_ctx,
            });
            was.push(placed_in(before, item));
            now.push((table.effective_space_id.clone(), table.tags.clone()));
        }

        bundle.rollups = collect_rollups_since(&data, before, &was, &now, cut_scopes);
        Ok(bundle)
    }

    pub(crate) async fn workflow_placement_and_table_refs(
        &self,
        tenant_id: &str,
        workflow_id: &str,
    ) -> (Option<String>, Vec<String>, Vec<String>) {
        let Ok(records) = self.repo.list_workflow_records(tenant_id).await else {
            return (None, Vec::new(), Vec::new());
        };
        let Some(wf) = records.into_iter().find(|r| r.workflow_id == workflow_id) else {
            return (None, Vec::new(), Vec::new());
        };
        let inspected = inspect_workflow_full(wf.definition.as_ref(), wf.lisp_source.as_deref());
        let mut refs: Vec<String> = inspected
            .reads
            .into_iter()
            .chain(inspected.writes)
            .collect();
        refs.sort();
        refs.dedup();
        (wf.space_id, wf.tags, refs)
    }
}

pub(crate) struct TableLivePayload {
    pub table: TableSummary,
    pub space_paths: std::collections::BTreeMap<String, String>,
    pub scope_ctx: crate::valkey::live_bus::ScopeMatchInfo,
}

pub(crate) struct ConnectionLivePayload {
    pub connection: ConnectionSummary,
    pub space_paths: std::collections::BTreeMap<String, String>,
    pub used_by_placements: Vec<crate::valkey::live_bus::ScopeMatchInfo>,
    pub scope_ctx: crate::valkey::live_bus::ScopeMatchInfo,
}

/// What `SpaceService::project_placements_live_bundle` projects.
#[derive(Default)]
pub(crate) struct PlacementsLiveBundle {
    pub workflows: Vec<(
        WorkflowSummary,
        std::collections::BTreeMap<String, String>,
        crate::valkey::live_bus::ScopeMatchInfo,
    )>,
    pub connections: Vec<ConnectionLivePayload>,
    pub tables: Vec<TableLivePayload>,
    pub rollups: Vec<Rollup>,
}

pub(crate) struct TableLiveBundle {
    pub table: TableLivePayload,
    pub rollups: Vec<Rollup>,
}

pub(crate) struct WorkflowLiveBundle {
    pub workflow: WorkflowSummary,
    pub space_paths: std::collections::BTreeMap<String, String>,
    pub scope_ctx: crate::valkey::live_bus::ScopeMatchInfo,
    pub affected_tables: Vec<TableLivePayload>,
    pub rollups: Vec<Rollup>,
}

pub(crate) struct ConnectionLiveBundle {
    pub connection: ConnectionSummary,
    pub space_paths: std::collections::BTreeMap<String, String>,
    pub used_by_placements: Vec<crate::valkey::live_bus::ScopeMatchInfo>,
    pub scope_ctx: crate::valkey::live_bus::ScopeMatchInfo,
    pub affected_workflows: Vec<(
        WorkflowSummary,
        std::collections::BTreeMap<String, String>,
        crate::valkey::live_bus::ScopeMatchInfo,
    )>,
    pub rollups: Vec<Rollup>,
}

pub(crate) fn build_scope_match_and_paths(
    tree: &SpaceTree,
    space_id: &str,
    tags: &[String],
    prev_space_id: Option<&str>,
    prev_tags: &[String],
) -> (
    crate::valkey::live_bus::ScopeMatchInfo,
    std::collections::BTreeMap<String, String>,
) {
    let eff_space = if tree.get(space_id).is_some() {
        space_id
    } else {
        &tree.top.id
    };
    let mut belongs_set = std::collections::BTreeSet::new();
    let mut space_paths = std::collections::BTreeMap::new();
    for anc in tree.ancestors_and_self(eff_space) {
        space_paths.insert(anc.clone(), tree.path_below(eff_space, &anc));
        belongs_set.insert(anc);
    }
    space_paths
        .entry(tree.top.id.clone())
        .or_insert_with(|| tree.path_below(eff_space, &tree.top.id));
    for tag in tags {
        for anc in tree.ancestors_and_self(tag) {
            belongs_set.insert(anc);
        }
    }

    let mut prev_belongs_set = std::collections::BTreeSet::new();
    let effective_prev = prev_space_id.map(|ps| {
        if tree.get(ps).is_some() {
            ps.to_string()
        } else {
            tree.top.id.clone()
        }
    });
    if let Some(ref ps) = effective_prev {
        for anc in tree.ancestors_and_self(ps) {
            prev_belongs_set.insert(anc);
        }
        for pt in prev_tags {
            for anc in tree.ancestors_and_self(pt) {
                prev_belongs_set.insert(anc);
            }
        }
    }

    (
        crate::valkey::live_bus::ScopeMatchInfo {
            space_id: eff_space.to_string(),
            tags: tags.to_vec(),
            belongs_set,
            prev_space_id: effective_prev,
            prev_belongs_set,
        },
        space_paths,
    )
}

/// Where an item was: its home in `before`, or that tree's top when it had
/// none there, and its tags.
fn placed_in(before: &SpaceTree, item: &Placed) -> (String, Vec<String>) {
    let home = item
        .space_id
        .as_deref()
        .filter(|s| before.get(s).is_some())
        .unwrap_or(&before.top.id);
    (home.to_string(), item.tags.clone())
}

/// The scope of an item placed at `space_id` with `tags` now, which was
/// placed as `was` in the tree `before`: where it was is read against the
/// old tree, so a space that moved or is gone still names the views it left.
fn scope_since(
    tree: &SpaceTree,
    space_id: &str,
    tags: &[String],
    before: &SpaceTree,
    was: &Placed,
) -> (
    crate::valkey::live_bus::ScopeMatchInfo,
    std::collections::BTreeMap<String, String>,
) {
    let (mut scope_ctx, space_paths) = build_scope_match_and_paths(tree, space_id, tags, None, &[]);
    let (home, was_tags) = placed_in(before, was);
    let mut prev_belongs_set: std::collections::BTreeSet<String> =
        before.ancestors_and_self(&home).into_iter().collect();
    for tag in &was_tags {
        prev_belongs_set.extend(before.ancestors_and_self(tag));
    }
    scope_ctx.prev_space_id = Some(home);
    scope_ctx.prev_belongs_set = prev_belongs_set;
    (scope_ctx, space_paths)
}

/// The rollups that changed when placements `was`, in the tree `before`,
/// became `now`, in the current tree: each one once. A rollup of a space that
/// is gone is not computed.
fn collect_rollups_since(
    data: &TelemetryContext,
    before: &SpaceTree,
    was: &[(String, Vec<String>)],
    now: &[(String, Vec<String>)],
    cut_scopes: &[Scope],
) -> Vec<Rollup> {
    let mut seen = std::collections::BTreeSet::new();
    let mut scopes = Vec::new();
    let mut add = |space_id: String, scopes: &mut Vec<Scope>| {
        if data.tree.get(&space_id).is_some() && seen.insert(space_id.clone()) {
            scopes.push(Scope {
                space_id,
                cut: None,
            });
        }
    };
    for (tree, placements) in [(&data.tree, now), (before, was)] {
        for (sid, tags) in placements {
            let home = if tree.get(sid).is_some() {
                sid.as_str()
            } else {
                tree.top.id.as_str()
            };
            for anc in tree.ancestors_and_self(home) {
                add(anc, &mut scopes);
            }
            for tag in tags {
                for anc in tree.ancestors_and_self(tag) {
                    add(anc, &mut scopes);
                }
            }
        }
    }
    let mut seen_cuts = std::collections::BTreeSet::new();
    for cs in cut_scopes {
        if data.tree.get(&cs.space_id).is_none()
            || cs
                .cut
                .as_deref()
                .is_some_and(|c| data.tree.get(c).is_none())
        {
            continue;
        }
        let touched = now
            .iter()
            .any(|(sid, tags)| data.tree.in_scope(sid, tags, cs))
            || was.iter().any(|(sid, tags)| before.in_scope(sid, tags, cs));
        if touched && seen_cuts.insert(crate::valkey::live_bus::scope_key(cs)) {
            scopes.push(cs.clone());
        }
    }
    scopes
        .into_iter()
        .map(|s| compute_rollup_for_scope(data, &s, None))
        .collect()
}

fn collect_affected_rollups(
    data: &TelemetryContext,
    placements: &[(String, Vec<String>)],
    cut_scopes: &[Scope],
) -> Vec<Rollup> {
    let mut seen = std::collections::BTreeSet::new();
    let mut scopes = Vec::new();
    for (sid, tags) in placements {
        let eff = if data.tree.get(sid).is_some() {
            sid.as_str()
        } else {
            data.tree.top.id.as_str()
        };
        for anc in data.tree.ancestors_and_self(eff) {
            if seen.insert(anc.clone()) {
                scopes.push(Scope {
                    space_id: anc,
                    cut: None,
                });
            }
        }
        for tag in tags {
            for anc in data.tree.ancestors_and_self(tag) {
                if seen.insert(anc.clone()) {
                    scopes.push(Scope {
                        space_id: anc,
                        cut: None,
                    });
                }
            }
        }
    }
    for cs in cut_scopes {
        if data.tree.get(&cs.space_id).is_none() {
            continue;
        }
        if let Some(cut) = cs.cut.as_deref()
            && data.tree.get(cut).is_none()
        {
            continue;
        }
        let key = crate::valkey::live_bus::scope_key(cs);
        if placements
            .iter()
            .any(|(sid, tags)| data.tree.in_scope(sid, tags, cs))
            && seen.insert(key)
        {
            scopes.push(cs.clone());
        }
    }
    scopes
        .into_iter()
        .map(|s| compute_rollup_for_scope(data, &s, None))
        .collect()
}

struct WorkflowContext {
    record: WorkflowRecord,
    effective_space_id: String,
    tags: Vec<String>,
    step_count: i64,
    steps: Vec<WorkflowStepSummary>,
    referenced_connections: Vec<String>,
    reads_tables: Vec<String>,
    writes_tables: Vec<String>,
    hands_work_to: Vec<String>,
    embed_steps: HashMap<String, String>,
    app_triggers: Vec<String>,
    needs_connection: Option<String>,
    start: Option<Start>,
    samples_received: i64,
}

struct ConnectionContext {
    info: SpaceConnectionInfo,
    effective_space_id: String,
    tags: Vec<String>,
}

struct TableContext {
    info: SpaceTableInfo,
    effective_space_id: String,
    tags: Vec<String>,
}

struct TelemetryContext {
    tree: SpaceTree,
    workflows: Vec<WorkflowContext>,
    workflow_by_id: HashMap<String, usize>,
    connections: Vec<ConnectionContext>,
    tables: Vec<TableContext>,
    telemetry: runtara_environment::operations::SpaceRuntimeTelemetry,
    member_names: HashMap<String, String>,
}

fn compute_rollup_for_scope(
    data: &TelemetryContext,
    scope: &Scope,
    no_value_of: Option<&str>,
) -> Rollup {
    let is_member = |sid: &str, tags: &[String]| -> bool {
        if let Some(dim_id) = no_value_of {
            data.tree.belongs(sid, tags, &scope.space_id)
                && data.tree.has_no_value_of(sid, tags, dim_id)
        } else {
            data.tree.in_scope(sid, tags, scope)
        }
    };

    let matching_wfs: Vec<&WorkflowContext> = data
        .workflows
        .iter()
        .filter(|w| is_member(&w.effective_space_id, &w.tags))
        .collect();
    let wf_id_set: HashSet<&str> = matching_wfs
        .iter()
        .map(|w| w.record.workflow_id.as_str())
        .collect();

    let mut runs_today = 0i64;
    let mut failing = 0i64;
    let mut running = 0i64;
    let mut waiting = 0i64;

    for wf in &matching_wfs {
        let wid = wf.record.workflow_id.as_str();
        runs_today += data
            .telemetry
            .workflow_runs_today
            .get(wid)
            .copied()
            .unwrap_or(0);
        running += data
            .telemetry
            .workflow_running
            .get(wid)
            .copied()
            .unwrap_or(0);
        if data.telemetry.latest_failed_workflows.contains(wid) {
            failing += 1;
        }
    }

    for dec in &data.telemetry.open_decisions {
        if wf_id_set.contains(dec.workflow_id.as_str()) {
            waiting += 1;
        }
    }

    let mut series24h = vec![0i64; 24];
    for bucket in &data.telemetry.hourly_counts {
        if wf_id_set.contains(bucket.workflow_id.as_str()) && bucket.bucket_idx < 24 {
            series24h[bucket.bucket_idx] += bucket.count;
        }
    }

    let mut handoffs_today = 0i64;
    let mut handoff_targets: HashMap<String, Handoff> = HashMap::new();
    let mut record_handoff =
        |parent_workflow_id: &str, child_workflow_id: &str, count_today: i64| {
            if !wf_id_set.contains(parent_workflow_id) {
                return;
            }
            let Some(&parent_idx) = data.workflow_by_id.get(parent_workflow_id) else {
                return;
            };
            let Some(&child_idx) = data.workflow_by_id.get(child_workflow_id) else {
                return;
            };
            let parent_wf = &data.workflows[parent_idx];
            let child_wf = &data.workflows[child_idx];
            if child_wf.effective_space_id != parent_wf.effective_space_id {
                handoffs_today += count_today;
                if !is_member(&child_wf.effective_space_id, &child_wf.tags) {
                    let to_space_name = data
                        .tree
                        .get(&child_wf.effective_space_id)
                        .map(|s| s.name.clone())
                        .unwrap_or_default();
                    let entry = handoff_targets
                        .entry(child_wf.record.workflow_id.clone())
                        .or_insert_with(|| Handoff {
                            to_space_id: child_wf.effective_space_id.clone(),
                            to_space_name,
                            workflow_id: child_wf.record.workflow_id.clone(),
                            workflow_name: child_wf.record.name.clone(),
                            count_today: 0,
                        });
                    entry.count_today += count_today;
                }
            }
        };
    for h in &data.telemetry.handoffs_today {
        record_handoff(&h.parent_workflow_id, &h.child_workflow_id, h.count_today);
    }
    for e in &data.telemetry.embed_step_runs_today {
        if let Some(&parent_idx) = data.workflow_by_id.get(&e.workflow_id)
            && let Some(child_wf_id) = data.workflows[parent_idx].embed_steps.get(&e.step_id)
        {
            record_handoff(&e.workflow_id, child_wf_id, e.count_today);
        }
    }

    let mut hands_work_to: Vec<Handoff> = handoff_targets.into_values().collect();
    hands_work_to.sort_by(|a, b| {
        b.count_today
            .cmp(&a.count_today)
            .then_with(|| a.workflow_name.cmp(&b.workflow_name))
    });

    let connections_count = data
        .connections
        .iter()
        .filter(|c| is_member(&c.effective_space_id, &c.tags))
        .count() as i64;
    let tables_count = data
        .tables
        .iter()
        .filter(|t| is_member(&t.effective_space_id, &t.tags))
        .count() as i64;
    let workflows_count = matching_wfs.len() as i64;
    let spaces_count = if scope.cut.is_some() || no_value_of.is_some() {
        0
    } else {
        data.tree.visible_children(&scope.space_id).len() as i64
    };

    Rollup {
        scope: scope.clone(),
        runs_today,
        failing,
        waiting,
        running,
        handoffs_today,
        workflows: workflows_count,
        connections: connections_count,
        tables: tables_count,
        spaces: spaces_count,
        series24h,
        hands_work_to,
        status: space_status(failing, waiting, workflows_count),
    }
}

/// What an open decision on an overview asks: what its request names it, or
/// else its workflow and the run's label.
fn attention_question(
    dec: &runtara_environment::operations::RuntimeOpenDecision,
    workflow_name: &str,
) -> String {
    if !dec.question.trim().is_empty() {
        return dec.question.clone();
    }
    match dec.run_label.as_deref().map(str::trim) {
        Some(label) if !label.is_empty() => format!("{workflow_name} · {label}"),
        _ => workflow_name.to_owned(),
    }
}

fn compute_attention_items(data: &TelemetryContext, scope: &Scope) -> Vec<AttentionItem> {
    let wf_in_scope: HashSet<&str> = data
        .workflows
        .iter()
        .filter(|w| data.tree.in_scope(&w.effective_space_id, &w.tags, scope))
        .map(|w| w.record.workflow_id.as_str())
        .collect();

    let mut items = Vec::new();
    for f in &data.telemetry.recent_failures {
        if !wf_in_scope.contains(f.workflow_id.as_str()) {
            continue;
        }
        let Some(&idx) = data.workflow_by_id.get(&f.workflow_id) else {
            continue;
        };
        let wf = &data.workflows[idx];
        items.push(AttentionItem::Failure {
            at: f.at,
            run_id: f.run_id.clone(),
            workflow_id: f.workflow_id.clone(),
            workflow_name: wf.record.name.clone(),
            space_path: data
                .tree
                .path_below(&wf.effective_space_id, &scope.space_id),
            text: f.error.clone(),
        });
    }

    for dec in &data.telemetry.open_decisions {
        if !wf_in_scope.contains(dec.workflow_id.as_str()) {
            continue;
        }
        let Some(&idx) = data.workflow_by_id.get(&dec.workflow_id) else {
            continue;
        };
        let wf = &data.workflows[idx];
        items.push(AttentionItem::Decision {
            at: dec.asked_at,
            decision_id: dec.decision_id.clone(),
            question: attention_question(dec, &wf.record.name),
            space_path: data
                .tree
                .path_below(&wf.effective_space_id, &scope.space_id),
            run_id: dec.instance_id.clone(),
            workflow_id: dec.workflow_id.clone(),
            workflow_name: wf.record.name.clone(),
        });
    }

    items.sort_by(|a, b| {
        let at_a = match a {
            AttentionItem::Failure { at, .. } | AttentionItem::Decision { at, .. } => at,
        };
        let at_b = match b {
            AttentionItem::Failure { at, .. } | AttentionItem::Decision { at, .. } => at,
        };
        at_b.cmp(at_a)
    });
    items
}

fn build_workflow_summary(
    data: &TelemetryContext,
    wf: &WorkflowContext,
    scope_space_id: &str,
) -> WorkflowSummary {
    let wid = wf.record.workflow_id.as_str();
    let is_failing = data.telemetry.latest_failed_workflows.contains(wid);
    let is_waiting = data
        .telemetry
        .open_decisions
        .iter()
        .any(|d| d.workflow_id == wid);
    let last_run = data
        .telemetry
        .workflow_last_run
        .get(wid)
        .map(|lr| LastRunSummary {
            id: lr.run_id.clone(),
            at: lr.at,
            status: lr.status.clone(),
        });
    let latest_failed_run_id = if is_failing {
        last_run.as_ref().map(|r| r.id.clone())
    } else {
        None
    };
    let real_runs = data
        .telemetry
        .workflow_total_runs
        .get(wid)
        .copied()
        .unwrap_or(0);
    let runs_today = data
        .telemetry
        .workflow_runs_today
        .get(wid)
        .copied()
        .unwrap_or(0);
    let owner = wf.record.created_by.as_ref().map(|uid| OwnerRef::Person {
        id: uid.clone(),
        name: data
            .member_names
            .get(uid)
            .cloned()
            .unwrap_or_else(|| uid.clone()),
    });

    WorkflowSummary {
        id: wf.record.workflow_id.clone(),
        name: wf.record.name.clone(),
        space_id: wf.effective_space_id.clone(),
        space_path: data.tree.path_below(&wf.effective_space_id, scope_space_id),
        tags: wf.tags.clone(),
        shares: Vec::new(),
        owner,
        start: wf.start.clone(),
        step_count: wf.step_count,
        needs_connection: wf.needs_connection.clone(),
        samples_received: wf.samples_received,
        last_run,
        latest_failed_run_id,
        status: workflow_status(
            is_failing,
            is_waiting,
            wf.step_count,
            wf.needs_connection.as_deref(),
            real_runs,
            wf.samples_received,
            wf.start.is_some(),
        ),
        needs_attention: is_failing || is_waiting,
        runs_today,
        updated: wf.record.updated_at,
    }
}

fn build_connection_summary(
    data: &TelemetryContext,
    conn: &ConnectionContext,
    scope: &Scope,
) -> ConnectionSummary {
    let used_by = data
        .workflows
        .iter()
        .filter(|w| {
            workflow_uses_connection(data, w, &conn.info.id)
                && data.tree.in_scope(&w.effective_space_id, &w.tags, scope)
        })
        .count() as i64;
    let health = connection_health_at(&conn.info.status, conn.info.valid_until, Utc::now());
    let needs_attention = health.tone != Tone::Ok;
    let app = conn
        .info
        .integration_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(format_connection_display_name)
        .unwrap_or_else(|| "Custom".to_string());

    ConnectionSummary {
        id: conn.info.id.clone(),
        title: conn.info.title.clone(),
        app,
        space_id: conn.effective_space_id.clone(),
        space_path: data
            .tree
            .path_below(&conn.effective_space_id, &scope.space_id),
        tags: conn.tags.clone(),
        shares: Vec::new(),
        owner: None,
        used_by,
        credentials: "Key sealed".to_string(),
        health,
        needs_attention,
        status: conn.info.status.clone(),
        valid_until: conn.info.valid_until,
    }
}

fn build_table_summary(
    data: &TelemetryContext,
    table: &TableContext,
    scope: &Scope,
) -> TableSummary {
    let mut used_by = 0i64;
    let mut any_usage = false;
    let mut written_by_failing = false;

    for wf in &data.workflows {
        let reads = wf.reads_tables.iter().any(|r| table_matches_ref(table, r));
        let writes = wf.writes_tables.iter().any(|r| table_matches_ref(table, r));
        if reads || writes {
            any_usage = true;
            if data.tree.in_scope(&wf.effective_space_id, &wf.tags, scope) {
                used_by += 1;
            }
            if writes
                && data
                    .telemetry
                    .latest_failed_workflows
                    .contains(&wf.record.workflow_id)
            {
                written_by_failing = true;
            }
        }
    }

    TableSummary {
        id: table.info.id.clone(),
        name: table.info.name.clone(),
        space_id: table.effective_space_id.clone(),
        space_path: data
            .tree
            .path_below(&table.effective_space_id, &scope.space_id),
        tags: table.tags.clone(),
        shares: Vec::new(),
        owner: None,
        used_by,
        rows: table.info.rows,
        size: format_table_size(table.info.rows, table.info.size_bytes),
        last_written_at: table.info.last_written_at,
        unused: !any_usage,
        written_by_failing,
    }
}

fn item_matches_scope(
    tree: &SpaceTree,
    space_id: &str,
    tags: &[String],
    scope: &Scope,
    deep: bool,
) -> bool {
    if deep {
        tree.in_scope(space_id, tags, scope)
    } else {
        let direct = space_id == scope.space_id || tags.iter().any(|t| t == &scope.space_id);
        direct
            && scope
                .cut
                .as_deref()
                .is_none_or(|cut| tree.belongs(space_id, tags, cut))
    }
}

fn tone_priority(tone: Tone) -> u8 {
    match tone {
        Tone::Failed => 0,
        Tone::Waiting => 1,
        Tone::Running => 2,
        Tone::Muted => 3,
        Tone::Ok => 4,
    }
}

fn normalize_app_key(raw: &str) -> String {
    raw.trim().to_ascii_lowercase().replace(['-', ' '], "_")
}

pub(crate) fn app_matches_connection(app_name: &str, conn: &SpaceConnectionInfo) -> bool {
    let key = normalize_app_key(app_name);
    if key.is_empty() {
        return false;
    }
    if let Some(int_id) = conn.integration_id.as_deref() {
        let int_key = normalize_app_key(int_id);
        if int_key == key
            || int_key.starts_with(&format!("{key}_"))
            || key.starts_with(&format!("{int_key}_"))
        {
            return true;
        }
    }
    normalize_app_key(&conn.title) == key
}

fn workflow_uses_connection(
    data: &TelemetryContext,
    wf: &WorkflowContext,
    connection_id: &str,
) -> bool {
    if wf.referenced_connections.iter().any(|c| c == connection_id) {
        return true;
    }
    if !wf.app_triggers.is_empty()
        && let Some(conn) = data.connections.iter().find(|c| c.info.id == connection_id)
    {
        return wf
            .app_triggers
            .iter()
            .any(|app_name| app_matches_connection(app_name, &conn.info));
    }
    false
}

fn table_matches_ref(table: &TableContext, reference: &str) -> bool {
    let r = reference.trim();
    if r.is_empty() {
        return false;
    }
    table.info.id.eq_ignore_ascii_case(r)
        || table.info.name.eq_ignore_ascii_case(r)
        || table.info.table_name.eq_ignore_ascii_case(r)
}

#[derive(Debug, Default)]
struct InspectedWorkflow {
    step_count: i64,
    steps: Vec<WorkflowStepSummary>,
    referenced_connections: Vec<String>,
    reads: Vec<String>,
    writes: Vec<String>,
    hands_work_to: Vec<String>,
    embed_steps: HashMap<String, String>,
}

fn push_unique(vec: &mut Vec<String>, seen: &mut HashSet<String>, value: &str) {
    let trimmed = value.trim();
    if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
        vec.push(trimmed.to_string());
    }
}

fn classify_object_model_op(op: &str) -> (bool, bool) {
    let lower = op.trim().to_ascii_lowercase().replace('-', "_");
    let is_write = matches!(
        lower.as_str(),
        "create_instance"
            | "create_if_not_exists"
            | "upsert_instance"
            | "upsert_if_not_exists"
            | "update_instance"
            | "delete_instance"
            | "bulk_create_instances"
            | "bulk_update_instances"
            | "bulk_delete_instances"
            | "save_memory"
            | "execute_sql"
            | "write"
            | "create"
            | "update"
            | "upsert"
            | "delete"
            | "insert"
            | "bulk_create"
            | "bulk_update"
            | "bulk_delete"
    );
    let is_read = matches!(
        lower.as_str(),
        "query_instances"
            | "check_instance_exists"
            | "query_aggregate"
            | "get_instance"
            | "load_memory"
            | "query_sql"
            | "read"
            | "get"
            | "query"
            | "list"
            | "select"
            | "aggregate"
    );
    (is_read, is_write)
}

fn unwrap_value_source_str(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        return None;
    }
    if let Some(obj) = val.as_object()
        && obj.get("valueType").and_then(Value::as_str) == Some("immediate")
        && let Some(inner) = obj.get("value").and_then(Value::as_str)
    {
        let trimmed = inner.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

fn extract_schema_ref_json(step: &Value) -> Option<String> {
    let keys = [
        "schema_name",
        "schemaName",
        "schema_id",
        "schemaId",
        "table_name",
        "tableName",
        "table",
        "schema",
    ];
    for container in [
        Some(step),
        step.get("inputMapping"),
        step.get("config"),
        step.get("input"),
        step.get("parameters"),
    ]
    .into_iter()
    .flatten()
    {
        for key in keys {
            if let Some(val) = container.get(key).and_then(unwrap_value_source_str) {
                return Some(val);
            }
        }
    }
    None
}

fn extract_schema_ref_lisp(
    input: &BTreeMap<String, runtara_lisp::Spanned<runtara_lisp::ast::Expr>>,
) -> Option<String> {
    let keys = [
        "schema_name",
        "schema-name",
        "schemaName",
        "schema_id",
        "schema-id",
        "schemaId",
        "table_name",
        "table-name",
        "tableName",
        "table",
        "schema",
    ];
    for key in keys {
        if let Some(expr) = input.get(key)
            && let runtara_lisp::ast::Expr::Str(s) = &expr.node
            && !s.trim().is_empty()
        {
            return Some(s.trim().to_string());
        }
    }
    None
}

/// A workflow's steps as its flow graph draws them: every step of its source, pure ones
/// included, in order; not only those that leave a runtime record.
fn flow_steps(src: &str) -> Option<Vec<WorkflowStepSummary>> {
    use runtara_dsl::lisp_steps::flow_projection::FlowNodeKind as K;
    let wf = runtara_lisp::parse_workflow(src).ok()?;
    let graph = runtara_dsl::lisp_steps::flow_projection::project_flow_graph(&wf, None);
    let steps: Vec<WorkflowStepSummary> = graph
        .nodes
        .iter()
        .filter(|node| !matches!(node.kind, K::Start | K::Finish | K::Merge))
        .enumerate()
        .map(|(i, node)| WorkflowStepSummary {
            number: i + 1,
            name: flow_step_name(node),
            kind_label: match node.kind {
                K::Binding => "Value".to_string(),
                K::AiAgent => "AI Agent".to_string(),
                K::EmbedWorkflow => "Workflow".to_string(),
                K::WaitForSignal => "Decision".to_string(),
                other => format!("{other:?}"),
            },
        })
        .collect();
    Some(steps)
}

/// The longest a step's name is shown, in characters.
const STEP_NAME_CHARS: usize = 40;

/// A flow step's name: the author's (`:name`, a `let` binding), or else words for what it
/// does, never its internal `kind:N` id. Cut to [`STEP_NAME_CHARS`].
fn flow_step_name(node: &runtara_dsl::lisp_steps::flow_projection::FlowNode) -> String {
    use runtara_dsl::lisp_steps::flow_projection::{FlowNodeDetail, FlowNodeKind as K};
    let label = node.label.trim();
    // A binding's node is named after it; any other node's id is no name.
    let internal = label.is_empty()
        || (!matches!(node.kind, K::Binding) && label == node.id)
        || node.runtime_step_id.as_deref() == Some(label)
        || label
            .split_once(':')
            .is_some_and(|(kind, n)| !kind.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let name = if !internal {
        label.to_string()
    } else {
        match (&node.kind, &node.detail) {
            (K::Error, FlowNodeDetail::Error { code, .. }) if !code.trim().is_empty() => {
                format!("Fail · {}", code.trim())
            }
            (K::Error, _) => "Stop with an error".to_string(),
            (K::Log, _) => "Log a message".to_string(),
            (K::SetState, _) => "Save the run's state".to_string(),
            (K::GetState, _) => "Read the run's state".to_string(),
            (K::Delay, _) => "Wait".to_string(),
            (K::WaitForSignal, _) => "Ask a person".to_string(),
            (K::WaitForInstances, _) => "Wait for other runs".to_string(),
            (K::EmbedWorkflow, _) => "Run another workflow".to_string(),
            (K::AiAgent, _) => "Ask the AI agent".to_string(),
            (K::Split, _) => "For each item".to_string(),
            (K::Loop, _) => "Repeat".to_string(),
            (K::Parallel, _) => "Do these at once".to_string(),
            (K::Try, _) => "Try, and handle a failure".to_string(),
            _ => node
                .subtitle
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("{:?}", node.kind)),
        }
    };
    let one_line = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if one_line.chars().count() <= STEP_NAME_CHARS {
        one_line
    } else {
        let mut cut: String = one_line.chars().take(STEP_NAME_CHARS - 1).collect();
        cut.push('…');
        cut
    }
}

fn inspect_lisp_workflow(src: &str) -> Option<InspectedWorkflow> {
    use runtara_lisp::ast::Expr;

    let wf = runtara_lisp::parse_workflow(src).ok()?;
    let mut out = InspectedWorkflow::default();
    let mut seen_conns = HashSet::new();
    let mut seen_reads = HashSet::new();
    let mut seen_writes = HashSet::new();
    let mut seen_handoffs = HashSet::new();

    for c in runtara_dsl::lisp_steps::summary::collect_static_connections(&wf) {
        if let Some(cid) = c.connection_id {
            push_unique(&mut out.referenced_connections, &mut seen_conns, &cid);
        }
    }
    for e in runtara_dsl::lisp_steps::summary::collect_embed_steps(&wf) {
        out.embed_steps
            .entry(e.step_id)
            .or_insert_with(|| e.child_workflow_id.clone());
        push_unique(
            &mut out.hands_work_to,
            &mut seen_handoffs,
            &e.child_workflow_id,
        );
    }

    fn walk_expr(
        expr: &Expr,
        out: &mut InspectedWorkflow,
        seen_reads: &mut HashSet<String>,
        seen_writes: &mut HashSet<String>,
    ) {
        // A call, or `fail`: the step Runtara makes of it.
        if let Some(node) = runtara_dsl::lisp_steps::read::step_of_node(expr) {
            use runtara_dsl::lisp_steps::model::{Await, Effect, StepNode};
            match &node {
                StepNode::Effect(Effect::Agent(a)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    let canonical = runtara_dsl::agent_meta::canonical_agent_id(&a.agent_id);
                    let name = a
                        .name
                        .clone()
                        .or_else(|| a.id.clone())
                        .unwrap_or_else(|| format!("{canonical}:{}", a.capability_id));
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name,
                        kind_label: format_connection_display_name(&canonical),
                    });
                    if canonical == "object-model"
                        && let Some(schema_ref) = extract_schema_ref_lisp(&a.input)
                    {
                        let (is_read, is_write) = classify_object_model_op(&a.capability_id);
                        if is_read {
                            push_unique(&mut out.reads, seen_reads, &schema_ref);
                        }
                        if is_write {
                            push_unique(&mut out.writes, seen_writes, &schema_ref);
                        }
                    }
                    for v in a.input.values() {
                        walk_expr(&v.node, out, seen_reads, seen_writes);
                    }
                }
                StepNode::Effect(Effect::AiAgent(ai)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: ai
                            .name
                            .clone()
                            .or_else(|| ai.id.clone())
                            .unwrap_or_else(|| "AI Agent".to_string()),
                        kind_label: "AI Agent".to_string(),
                    });
                    for tool in ai.tools.values() {
                        if let runtara_dsl::lisp_steps::model::LispAiTool::Agent {
                            agent_id,
                            capability_id,
                            fixed_inputs,
                            ..
                        } = tool
                            && runtara_dsl::agent_meta::canonical_agent_id(agent_id)
                                == "object-model"
                            && let Some(schema_ref) = extract_schema_ref_lisp(fixed_inputs)
                        {
                            let (is_read, is_write) = classify_object_model_op(capability_id);
                            if is_read {
                                push_unique(&mut out.reads, seen_reads, &schema_ref);
                            }
                            if is_write {
                                push_unique(&mut out.writes, seen_writes, &schema_ref);
                            }
                        }
                    }
                }
                StepNode::Effect(Effect::EmbedWorkflow(ew)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: ew
                            .name
                            .clone()
                            .or_else(|| ew.id.clone())
                            .unwrap_or_else(|| ew.child_workflow_id.clone()),
                        kind_label: "Workflow".to_string(),
                    });
                    for v in ew.input.values() {
                        walk_expr(&v.node, out, seen_reads, seen_writes);
                    }
                }
                StepNode::Await(Await::WaitForSignal(w)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: w
                            .name
                            .clone()
                            .or_else(|| w.id.clone())
                            .unwrap_or_else(|| "Wait for decision".to_string()),
                        kind_label: "Decision".to_string(),
                    });
                    if let Some(ow) = &w.on_wait {
                        walk_expr(&ow.body.node, out, seen_reads, seen_writes);
                    }
                }
                StepNode::Await(Await::Delay(d)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: d
                            .name
                            .clone()
                            .or_else(|| d.id.clone())
                            .unwrap_or_else(|| "Delay".to_string()),
                        kind_label: "Delay".to_string(),
                    });
                }
                StepNode::Effect(Effect::SetState(s)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: s
                            .name
                            .clone()
                            .or_else(|| s.id.clone())
                            .unwrap_or_else(|| "SetState".to_string()),
                        kind_label: "SetState".to_string(),
                    });
                    for v in s.values.values() {
                        walk_expr(&v.node, out, seen_reads, seen_writes);
                    }
                }
                StepNode::Effect(Effect::GetState(g)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: g
                            .name
                            .clone()
                            .or_else(|| g.id.clone())
                            .unwrap_or_else(|| "GetState".to_string()),
                        kind_label: "GetState".to_string(),
                    });
                }
                StepNode::Effect(Effect::Log(l)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: l
                            .name
                            .clone()
                            .or_else(|| l.id.clone())
                            .unwrap_or_else(|| "Log".to_string()),
                        kind_label: "Log".to_string(),
                    });
                }
                StepNode::Effect(Effect::Journal(j)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: j
                            .name
                            .clone()
                            .or_else(|| j.id.clone())
                            .unwrap_or_else(|| "Journal".to_string()),
                        kind_label: "Journal".to_string(),
                    });
                }
                StepNode::Await(Await::WaitForInstances(w)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: w
                            .name
                            .clone()
                            .or_else(|| w.id.clone())
                            .unwrap_or_else(|| "WaitForInstances".to_string()),
                        kind_label: "WaitForInstances".to_string(),
                    });
                }
                StepNode::Effect(Effect::Fail(e)) => {
                    out.step_count += 1;
                    let idx = out.steps.len() + 1;
                    out.steps.push(WorkflowStepSummary {
                        number: idx,
                        name: e
                            .name
                            .clone()
                            .or_else(|| e.id.clone())
                            .unwrap_or_else(|| "Error".to_string()),
                        kind_label: "Error".to_string(),
                    });
                }
            }
            return;
        }
        match expr {
            Expr::Split(s) => {
                out.step_count += 1;
                let idx = out.steps.len() + 1;
                out.steps.push(WorkflowStepSummary {
                    number: idx,
                    name: s
                        .name
                        .clone()
                        .or_else(|| s.id.clone())
                        .unwrap_or_else(|| "Split".to_string()),
                    kind_label: "Split".to_string(),
                });
                walk_expr(&s.collection.node, out, seen_reads, seen_writes);
                walk_expr(&s.body.node, out, seen_reads, seen_writes);
            }
            Expr::Loop(l) => {
                out.step_count += 1;
                let idx = out.steps.len() + 1;
                out.steps.push(WorkflowStepSummary {
                    number: idx,
                    name: l
                        .name
                        .clone()
                        .or_else(|| l.id.clone())
                        .unwrap_or_else(|| "Loop".to_string()),
                    kind_label: "Loop".to_string(),
                });
                for b in &l.bindings {
                    walk_expr(&b.value.node, out, seen_reads, seen_writes);
                }
                walk_expr(&l.body.node, out, seen_reads, seen_writes);
            }
            Expr::Recur(args) => {
                for a in args {
                    walk_expr(&a.node, out, seen_reads, seen_writes);
                }
            }
            Expr::Let { bindings, body } => {
                for b in bindings {
                    walk_expr(&b.value.node, out, seen_reads, seen_writes);
                }
                walk_expr(&body.node, out, seen_reads, seen_writes);
            }
            Expr::Do(xs) => {
                for x in xs {
                    walk_expr(&x.node, out, seen_reads, seen_writes);
                }
            }
            Expr::Parallel { branches } => {
                for br in branches {
                    walk_expr(&br.value.node, out, seen_reads, seen_writes);
                }
            }
            Expr::If {
                then_branch,
                else_branch,
                ..
            } => {
                walk_expr(&then_branch.node, out, seen_reads, seen_writes);
                if let Some(el) = else_branch {
                    walk_expr(&el.node, out, seen_reads, seen_writes);
                }
            }
            Expr::Case {
                arms, else_branch, ..
            } => {
                for (_, b) in arms {
                    walk_expr(&b.node, out, seen_reads, seen_writes);
                }
                if let Some(el) = else_branch {
                    walk_expr(&el.node, out, seen_reads, seen_writes);
                }
            }
            Expr::Cond { arms, else_branch } => {
                for (_, b) in arms {
                    walk_expr(&b.node, out, seen_reads, seen_writes);
                }
                if let Some(el) = else_branch {
                    walk_expr(&el.node, out, seen_reads, seen_writes);
                }
            }
            Expr::Try {
                body,
                catch_arms,
                else_branch,
                ..
            } => {
                walk_expr(&body.node, out, seen_reads, seen_writes);
                for (_, h) in catch_arms {
                    walk_expr(&h.node, out, seen_reads, seen_writes);
                }
                if let Some(el) = else_branch {
                    walk_expr(&el.node, out, seen_reads, seen_writes);
                }
            }
            _ => {}
        }
    }

    walk_expr(&wf.body.node, &mut out, &mut seen_reads, &mut seen_writes);
    Some(out)
}

fn inspect_workflow_full(def: Option<&Value>, lisp_source: Option<&str>) -> InspectedWorkflow {
    if let Some(src) = lisp_source.filter(|s| !s.trim().is_empty())
        && let Some(lisp_info) = inspect_lisp_workflow(src)
    {
        return lisp_info;
    }

    let mut out = InspectedWorkflow::default();
    let Some(def) = def else {
        return out;
    };
    let mut seen_conns = HashSet::new();
    let mut seen_reads = HashSet::new();
    let mut seen_writes = HashSet::new();
    let mut seen_handoffs = HashSet::new();

    #[allow(clippy::too_many_arguments)]
    fn walk_json(
        graph: &Value,
        out: &mut InspectedWorkflow,
        seen_conns: &mut HashSet<String>,
        seen_reads: &mut HashSet<String>,
        seen_writes: &mut HashSet<String>,
        seen_handoffs: &mut HashSet<String>,
    ) {
        let Some(steps) = graph.get("steps").and_then(Value::as_object) else {
            return;
        };
        for (step_key, step) in steps {
            out.step_count += 1;
            let idx = out.steps.len() + 1;
            let step_type = step
                .get("stepType")
                .and_then(Value::as_str)
                .unwrap_or("Step");
            let agent_id = step
                .get("agentId")
                .or_else(|| step.get("operator"))
                .or_else(|| step.pointer("/config/agentId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let capability = step
                .get("capabilityId")
                .or_else(|| step.get("capability"))
                .or_else(|| step.get("operation"))
                .or_else(|| step.get("action"))
                .or_else(|| step.pointer("/config/capabilityId"))
                .or_else(|| step.pointer("/config/operation"))
                .or_else(|| step.pointer("/input/operation"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = step
                .get("name")
                .or_else(|| step.get("stepName"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(step_key)
                .to_string();
            let kind_label = if !agent_id.is_empty() {
                format_connection_display_name(agent_id)
            } else {
                step_type.to_string()
            };
            out.steps.push(WorkflowStepSummary {
                number: idx,
                name,
                kind_label,
            });

            if let Some(cid) = step
                .get("connectionId")
                .or_else(|| step.pointer("/config/connectionId"))
                .or_else(|| step.pointer("/input/connectionId"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    step.get("connectionRef")
                        .or_else(|| step.pointer("/inputMapping/connectionId"))
                        .and_then(unwrap_value_source_str)
                })
            {
                push_unique(&mut out.referenced_connections, seen_conns, &cid);
            }

            let canonical_agent = runtara_dsl::agent_meta::canonical_agent_id(agent_id);
            let is_object_model =
                canonical_agent == "object-model" || step_type.eq_ignore_ascii_case("ObjectModel");
            if is_object_model && let Some(schema_ref) = extract_schema_ref_json(step) {
                let (is_read, is_write) = classify_object_model_op(capability);
                if is_read {
                    push_unique(&mut out.reads, seen_reads, &schema_ref);
                }
                if is_write {
                    push_unique(&mut out.writes, seen_writes, &schema_ref);
                }
                if !is_read && !is_write {
                    push_unique(&mut out.reads, seen_reads, &schema_ref);
                }
            }

            if let Some(child_wf) = step
                .get("childWorkflowId")
                .or_else(|| step.get("targetWorkflowId"))
                .or_else(|| step.get("workflowId"))
                .or_else(|| step.pointer("/config/childWorkflowId"))
                .or_else(|| step.pointer("/config/workflowId"))
                .and_then(Value::as_str)
                .filter(|_| {
                    matches!(
                        step_type,
                        "EmbedWorkflow" | "Subflow" | "SubWorkflow" | "InvokeWorkflow" | "Workflow"
                    )
                })
            {
                let embed_step_id = step
                    .get("id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(step_key);
                out.embed_steps
                    .entry(embed_step_id.to_string())
                    .or_insert_with(|| child_wf.to_string());
                push_unique(&mut out.hands_work_to, seen_handoffs, child_wf);
            }

            if let Some(sub) = step.get("subgraph") {
                walk_json(sub, out, seen_conns, seen_reads, seen_writes, seen_handoffs);
            }
            if let Some(on_wait) = step.get("onWait") {
                walk_json(
                    on_wait,
                    out,
                    seen_conns,
                    seen_reads,
                    seen_writes,
                    seen_handoffs,
                );
            }
        }
    }

    walk_json(
        def,
        &mut out,
        &mut seen_conns,
        &mut seen_reads,
        &mut seen_writes,
        &mut seen_handoffs,
    );
    out
}

fn trigger_to_start(tenant_id: &str, t: &WorkflowTriggerRecord) -> Start {
    let kind = match t.start_source.as_deref() {
        Some("request") => StartType::Request,
        Some("schedule") => StartType::Schedule,
        Some("email") => StartType::Email,
        Some("app") => StartType::App,
        Some("workflow") => StartType::Workflow,
        _ => match t.trigger_type.as_str() {
            "CRON" => StartType::Schedule,
            "EMAIL" => StartType::Email,
            "APPLICATION" => StartType::App,
            _ => StartType::Request,
        },
    };
    let label = t
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| match kind {
            StartType::Request => "An HTTP request".to_string(),
            StartType::Schedule => "A schedule".to_string(),
            StartType::Email => "An email".to_string(),
            StartType::App => t
                .app
                .as_deref()
                .map(|a| format!("Another app · {a}"))
                .unwrap_or_else(|| "Another app".to_string()),
            StartType::Workflow => "Another workflow".to_string(),
        });
    let address = match kind {
        StartType::Request => Some(request_start_address(tenant_id, &t.id)),
        _ => t
            .configuration
            .as_ref()
            .and_then(|c| c.get("address"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    };
    Start {
        id: t.id.clone(),
        kind,
        label,
        address,
    }
}

/// Static metadata for one workflow step in topological/execution-plan order.
#[derive(Debug, Clone)]
pub(crate) struct OrderedWorkflowStep {
    pub step_id: String,
    pub number: i32,
    pub step_name: String,
    pub step_type: String,
    pub kind_label: String,
    pub connection_id: Option<String>,
    /// Enclosing root-level step ID (`step_id` itself for root steps, or the
    /// outermost `Split`/`While` step ID for subgraph steps).
    pub root_step_id: String,
    /// Enclosing `(step_type, step_id)` chain from outermost `Split`/`While` to
    /// innermost for subgraph steps; empty for root steps.
    pub loop_path: Vec<(String, String)>,
    /// The nested graphs the step is in, outermost first, as `(role, owner step)`: a split's
    /// or while's body, an `onWait` handler. Its durable keys' scope.
    pub graph_scope: Vec<(String, String)>,
}

/// Extract workflow steps in deterministic execution-plan order starting from
/// `entryPoint` (`true` branch before normal/switch routes, normal before
/// `false`, `false` before `onError`), traversing `Split.subgraph` and
/// `While.subgraph`, or AST walk order for Lisp workflows.
pub(crate) fn ordered_workflow_steps(
    def: Option<&Value>,
    lisp_source: Option<&str>,
) -> Vec<OrderedWorkflowStep> {
    if let Some(src) = lisp_source.filter(|s| !s.trim().is_empty())
        && let Ok(wf) = runtara_lisp::parse_workflow(src)
    {
        use runtara_dsl::lisp_steps::kernel::{Await, Control, Effect, KExpr, expand};
        use runtara_dsl::lisp_steps::model::{JournalKind, LispAiTool};
        use runtara_lisp::ast::{LetBinding, LetPattern};

        #[derive(Default)]
        struct LispStepIds {
            counter: usize,
            used: HashSet<String>,
        }

        impl LispStepIds {
            fn fresh_id(&mut self, prefix: &str) -> String {
                loop {
                    self.counter += 1;
                    let candidate = format!("{prefix}_{}", self.counter);
                    if !self.used.contains(&candidate) {
                        return candidate;
                    }
                }
            }

            fn alloc_id(&mut self, preferred: Option<&str>, fallback_prefix: &str) -> String {
                if let Some(name) = preferred {
                    if !self.used.contains(name) {
                        return name.to_string();
                    }
                    let mut n = 2usize;
                    loop {
                        let candidate = format!("{name}__{n}");
                        if !self.used.contains(&candidate) {
                            return candidate;
                        }
                        n += 1;
                    }
                }
                self.fresh_id(fallback_prefix)
            }

            fn reserve(&mut self, id: &str) {
                self.used.insert(id.to_string());
            }

            fn unique_step_id(&mut self, preferred: Option<&str>, fallback_prefix: &str) -> String {
                let id = self.alloc_id(preferred, fallback_prefix);
                self.reserve(&id);
                id
            }
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum LispTarget {
            Finish,
            BindAndJoin,
            Join,
        }

        fn emit_return_value(ids: &mut LispStepIds, target: LispTarget) {
            if target == LispTarget::Finish {
                let _ = ids.unique_step_id(None, "finish");
            }
        }

        fn push_lisp_step(
            out: &mut Vec<OrderedWorkflowStep>,
            step_id: String,
            step_name: String,
            step_type: &str,
            kind_label: String,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
        ) {
            let root_step_id = root_override.unwrap_or(&step_id).to_string();
            out.push(OrderedWorkflowStep {
                step_id,
                number: (out.len() + 1) as i32,
                step_name,
                step_type: step_type.to_string(),
                kind_label,
                connection_id: None,
                root_step_id,
                loop_path: loop_path.to_vec(),
                graph_scope: Vec::new(),
            });
        }

        /// Put the steps walked since `start` inside the nested graph `role` of `owner`.
        fn enter_graph(out: &mut [OrderedWorkflowStep], start: usize, role: &str, owner: &str) {
            for step in &mut out[start..] {
                step.graph_scope
                    .insert(0, (role.to_string(), owner.to_string()));
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_error_step(
            e: &runtara_dsl::lisp_steps::model::ErrorExpr<KExpr>,
            binding_name: Option<&str>,
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            let id = ids.unique_step_id(e.id.as_deref().or(binding_name), "error");
            let name = e
                .name
                .clone()
                .filter(|v| !v.trim().is_empty())
                .unwrap_or_else(|| id.clone());
            push_lisp_step(
                out,
                id,
                name,
                "Error",
                "Error".to_string(),
                root_override,
                loop_path,
            );
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_direct_step(
            expr: &KExpr,
            binding_name: Option<&str>,
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            match expr {
                KExpr::Effect(Effect::Agent(a)) => {
                    let canonical = runtara_dsl::agent_meta::canonical_agent_id(&a.agent_id);
                    let id = ids.unique_step_id(a.id.as_deref().or(binding_name), "agent");
                    let name = a
                        .name
                        .clone()
                        .or_else(|| a.id.clone())
                        .unwrap_or_else(|| format!("{canonical}:{}", a.capability_id));
                    let conn_id = a
                        .connection
                        .as_deref()
                        .and_then(|e| {
                            if let KExpr::Lit(runtara_dsl::lisp_steps::kernel::Lit::Str(s)) =
                                &e.node
                            {
                                Some(s.clone())
                            } else {
                                None
                            }
                        })
                        .or_else(|| {
                            a.input.get("connectionId").and_then(|e| {
                                if let KExpr::Lit(runtara_dsl::lisp_steps::kernel::Lit::Str(s)) =
                                    &e.node
                                {
                                    Some(s.clone())
                                } else {
                                    None
                                }
                            })
                        });
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "Agent",
                        format_connection_display_name(&canonical),
                        root_override,
                        loop_path,
                    );
                    if let Some(last) = out.last_mut() {
                        last.connection_id = conn_id;
                    }
                }
                KExpr::Effect(Effect::AiAgent(ai)) => {
                    let id = ids.unique_step_id(ai.id.as_deref().or(binding_name), "ai_agent");
                    let mut tool_steps = Vec::with_capacity(ai.tools.len());
                    for (tool_name, tool) in &ai.tools {
                        let tid = ids.unique_step_id(None, &format!("{id}_tool_{tool_name}"));
                        tool_steps.push((tid, tool));
                    }
                    let name = ai
                        .name
                        .clone()
                        .or_else(|| ai.id.clone())
                        .unwrap_or_else(|| "AI Agent".to_string());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "AiAgent",
                        "AI Agent".to_string(),
                        root_override,
                        loop_path,
                    );
                    for (tid, tool) in tool_steps {
                        match tool {
                            LispAiTool::Agent {
                                description,
                                agent_id,
                                capability_id,
                                connection,
                                ..
                            } => {
                                let canonical =
                                    runtara_dsl::agent_meta::canonical_agent_id(agent_id);
                                let tname = description
                                    .clone()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| format!("{canonical}:{capability_id}"));
                                let conn_id = connection.as_deref().and_then(|e| {
                                    if let KExpr::Lit(runtara_dsl::lisp_steps::kernel::Lit::Str(
                                        s,
                                    )) = &e.node
                                    {
                                        Some(s.clone())
                                    } else {
                                        None
                                    }
                                });
                                push_lisp_step(
                                    out,
                                    tid,
                                    tname,
                                    "Agent",
                                    format_connection_display_name(&canonical),
                                    root_override,
                                    loop_path,
                                );
                                if let Some(last) = out.last_mut() {
                                    last.connection_id = conn_id;
                                }
                            }
                            LispAiTool::EmbedWorkflow {
                                description,
                                child_workflow_id,
                                ..
                            } => {
                                let tname = description
                                    .clone()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| child_workflow_id.clone());
                                push_lisp_step(
                                    out,
                                    tid,
                                    tname,
                                    "EmbedWorkflow",
                                    "Workflow".to_string(),
                                    root_override,
                                    loop_path,
                                );
                            }
                            LispAiTool::WaitForSignal { description, .. } => {
                                let tname = description
                                    .clone()
                                    .filter(|s| !s.trim().is_empty())
                                    .unwrap_or_else(|| "Wait for decision".to_string());
                                push_lisp_step(
                                    out,
                                    tid,
                                    tname,
                                    "WaitForSignal",
                                    "Decision".to_string(),
                                    root_override,
                                    loop_path,
                                );
                            }
                        }
                    }
                }
                KExpr::Effect(Effect::EmbedWorkflow(ew)) => {
                    let id = ids.unique_step_id(ew.id.as_deref().or(binding_name), "embed");
                    let name = ew
                        .name
                        .clone()
                        .or_else(|| ew.id.clone())
                        .unwrap_or_else(|| ew.child_workflow_id.clone());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "EmbedWorkflow",
                        "Workflow".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Await(Await::WaitForSignal(w)) => {
                    let id = ids.unique_step_id(w.id.as_deref().or(binding_name), "wait_signal");
                    let name = w
                        .name
                        .clone()
                        .or_else(|| w.id.clone())
                        .unwrap_or_else(|| "Wait for decision".to_string());
                    if let Some(ow) = &w.on_wait {
                        // In `lisp_lower.rs`, `lower_nested_subgraph` runs before `register_step(step_id)`,
                        // using a fresh `GraphBuilder` (`sub_ids`) and `ReturnTarget::Finish`.
                        push_lisp_step(
                            out,
                            id.clone(),
                            name,
                            "WaitForSignal",
                            "Decision".to_string(),
                            root_override,
                            loop_path,
                        );
                        let mut sub_ids = LispStepIds::default();
                        let start = out.len();
                        walk_expr_to_target(
                            &ow.body.node,
                            None,
                            LispTarget::Finish,
                            &mut sub_ids,
                            root_override,
                            loop_path,
                            out,
                        );
                        enter_graph(out, start, "waitForSignal.onWait", &id);
                    } else {
                        push_lisp_step(
                            out,
                            id,
                            name,
                            "WaitForSignal",
                            "Decision".to_string(),
                            root_override,
                            loop_path,
                        );
                    }
                }
                KExpr::Await(Await::Delay(d)) => {
                    let id = ids.unique_step_id(d.id.as_deref().or(binding_name), "delay");
                    let name = d
                        .name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .or_else(|| d.id.clone())
                        .unwrap_or_else(|| "Delay".to_string());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "Delay",
                        "Delay".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Effect(Effect::Journal(j)) => {
                    let prefix = match j.kind {
                        JournalKind::Now => "now",
                        _ => "rand",
                    };
                    let id = ids.unique_step_id(j.id.as_deref().or(binding_name), prefix);
                    let name = j
                        .name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "Journal",
                        "Journal".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Await(Await::WaitForInstances(w)) => {
                    let id = ids.unique_step_id(w.id.as_deref().or(binding_name), "wait_instances");
                    let name = w
                        .name
                        .clone()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "WaitForInstances",
                        "WaitForInstances".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Effect(Effect::SetState(s)) => {
                    let id = ids.unique_step_id(s.id.as_deref().or(binding_name), "set_state");
                    let name = s
                        .name
                        .clone()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "SetState",
                        "SetState".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Effect(Effect::GetState(g)) => {
                    let id = ids.unique_step_id(g.id.as_deref().or(binding_name), "get_state");
                    let name = g
                        .name
                        .clone()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "GetState",
                        "GetState".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Effect(Effect::Log(l)) => {
                    let id = ids.unique_step_id(l.id.as_deref().or(binding_name), "log");
                    let name = l
                        .name
                        .clone()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    push_lisp_step(
                        out,
                        id,
                        name,
                        "Log",
                        "Log".to_string(),
                        root_override,
                        loop_path,
                    );
                }
                KExpr::Effect(Effect::Fail(e)) => {
                    walk_error_step(e, binding_name, ids, root_override, loop_path, out);
                }
                KExpr::Control(Control::Split(s)) => {
                    let id = ids.unique_step_id(s.id.as_deref().or(binding_name), "split");
                    let name = s
                        .name
                        .clone()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    let effective_root = root_override.unwrap_or(&id).to_string();
                    push_lisp_step(
                        out,
                        id.clone(),
                        name,
                        "Split",
                        "Split".to_string(),
                        Some(&effective_root),
                        loop_path,
                    );
                    let mut child_loop_path = loop_path.to_vec();
                    child_loop_path.push(("Split".to_string(), id.clone()));
                    let mut sub_ids = LispStepIds::default();
                    let start = out.len();
                    walk_expr_to_target(
                        &s.body.node,
                        None,
                        LispTarget::Finish,
                        &mut sub_ids,
                        Some(&effective_root),
                        &child_loop_path,
                        out,
                    );
                    enter_graph(out, start, "split.subgraph", &id);
                }
                KExpr::Control(Control::While(w)) => {
                    let id = ids.unique_step_id(w.id.as_deref().or(binding_name), "while");
                    let name = w
                        .name
                        .clone()
                        .filter(|v| !v.trim().is_empty())
                        .unwrap_or_else(|| id.clone());
                    let effective_root = root_override.unwrap_or(&id).to_string();
                    push_lisp_step(
                        out,
                        id.clone(),
                        name,
                        "While",
                        "While".to_string(),
                        Some(&effective_root),
                        loop_path,
                    );
                    let mut child_loop_path = loop_path.to_vec();
                    child_loop_path.push(("While".to_string(), id.clone()));
                    let mut sub_ids = LispStepIds::default();
                    let start = out.len();
                    walk_expr_to_target(
                        &w.body.node,
                        None,
                        LispTarget::Finish,
                        &mut sub_ids,
                        Some(&effective_root),
                        &child_loop_path,
                        out,
                    );
                    enter_graph(out, start, "while.subgraph", &id);
                }
                _ => {}
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_parallel_block(
            branches: &[runtara_lisp::ast::ParallelBinding<KExpr>],
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            for br in branches {
                let rhs = &br.value.node;
                if !rhs.is_effectful() {
                    continue;
                }
                if let Some(step) = runtara_dsl::lisp_steps::kernel::single_step_future(br) {
                    // The step a future that calls one step runs, after the step that keeps
                    // its error (`lower_parallel_block`).
                    let _ = ids.unique_step_id(None, "future_error");
                    walk_direct_step(
                        &step.node,
                        Some(br.name.node.as_str()),
                        ids,
                        root_override,
                        loop_path,
                        out,
                    );
                } else if rhs.is_effect_step() && !matches!(rhs, KExpr::Effect(Effect::Fail(_))) {
                    walk_direct_step(
                        rhs,
                        Some(br.name.node.as_str()),
                        ids,
                        root_override,
                        loop_path,
                        out,
                    );
                } else {
                    let bind_id = ids.unique_step_id(
                        runtara_dsl::lisp_steps::kernel::branch_value_name(br),
                        "par",
                    );
                    let _ = bind_id;
                    walk_expr_to_target(
                        rhs,
                        None,
                        LispTarget::BindAndJoin,
                        ids,
                        root_override,
                        loop_path,
                        out,
                    );
                }
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_catch_route(
            handler: &KExpr,
            target: LispTarget,
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            // The step the handler keeps the error it caught in (`lower_handler`).
            let _ = ids.unique_step_id(None, "caught_error");
            walk_expr_to_target(handler, None, target, ids, root_override, loop_path, out);
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_catch_route_with_cont(
            handler: &runtara_lisp::Spanned<KExpr>,
            pattern: &LetPattern<KExpr>,
            rest_bindings: &[LetBinding<KExpr>],
            body: &KExpr,
            target: LispTarget,
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            let _ = ids.unique_step_id(None, "caught_error");
            let mut all = Vec::with_capacity(1 + rest_bindings.len());
            all.push(LetBinding {
                pattern: pattern.clone(),
                value: handler.clone(),
            });
            all.extend(rest_bindings.iter().cloned());
            walk_let_chain(&all, body, target, ids, root_override, loop_path, out);
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_let_chain(
            bindings: &[LetBinding<KExpr>],
            body: &KExpr,
            target: LispTarget,
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            let Some((first, rest)) = bindings.split_first() else {
                walk_expr_to_target(body, None, target, ids, root_override, loop_path, out);
                return;
            };

            let rhs = &first.value.node;

            if !rhs.is_effectful() {
                walk_let_chain(rest, body, target, ids, root_override, loop_path, out);
                return;
            }

            if let KExpr::Control(Control::Parallel(branches)) = rhs {
                walk_parallel_block(branches, ids, root_override, loop_path, out);
                walk_let_chain(rest, body, target, ids, root_override, loop_path, out);
                return;
            }

            if rhs.is_effect_step() {
                if matches!(rhs, KExpr::Effect(Effect::Fail(_))) {
                    walk_expr_to_target(
                        rhs,
                        first.pattern.step_name(),
                        target,
                        ids,
                        root_override,
                        loop_path,
                        out,
                    );
                    return;
                }
                walk_direct_step(
                    rhs,
                    first.pattern.step_name(),
                    ids,
                    root_override,
                    loop_path,
                    out,
                );
                walk_let_chain(rest, body, target, ids, root_override, loop_path, out);
                return;
            }

            if let KExpr::Control(Control::Try {
                body: try_body,
                handler,
                error_var,
            }) = rhs
            {
                let _bind_id = ids.unique_step_id(
                    runtara_dsl::lisp_steps::kernel::try_value_name(
                        &first.pattern,
                        &error_var.node,
                    ),
                    "try_val",
                );
                let mut cont_steps = Vec::new();
                walk_let_chain(
                    rest,
                    body,
                    target,
                    ids,
                    root_override,
                    loop_path,
                    &mut cont_steps,
                );
                let mut catch_steps = Vec::new();
                walk_catch_route_with_cont(
                    handler,
                    &first.pattern,
                    rest,
                    body,
                    target,
                    ids,
                    root_override,
                    loop_path,
                    &mut catch_steps,
                );
                let mut try_steps = Vec::new();
                walk_expr_to_target(
                    &try_body.node,
                    None,
                    LispTarget::BindAndJoin,
                    ids,
                    root_override,
                    loop_path,
                    &mut try_steps,
                );
                out.extend(try_steps);
                out.extend(catch_steps);
                out.extend(cont_steps);
                return;
            }

            let bind_id = ids.alloc_id(first.pattern.step_name(), "bind");
            let arm_target = if matches!(first.pattern, LetPattern::Wildcard) {
                LispTarget::Join
            } else {
                ids.reserve(&bind_id);
                LispTarget::BindAndJoin
            };
            walk_expr_to_target(rhs, None, arm_target, ids, root_override, loop_path, out);
            walk_let_chain(rest, body, target, ids, root_override, loop_path, out);
        }

        #[allow(clippy::too_many_arguments)]
        fn walk_expr_to_target(
            expr: &KExpr,
            binding_name: Option<&str>,
            target: LispTarget,
            ids: &mut LispStepIds,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            if !expr.is_effectful() {
                emit_return_value(ids, target);
                return;
            }

            match expr {
                KExpr::Let { bindings, body } => walk_let_chain(
                    bindings,
                    &body.node,
                    target,
                    ids,
                    root_override,
                    loop_path,
                    out,
                ),
                KExpr::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    let cond_id = ids.unique_step_id(binding_name, "cond");
                    push_lisp_step(
                        out,
                        cond_id.clone(),
                        cond_id,
                        "Conditional",
                        "Conditional".to_string(),
                        root_override,
                        loop_path,
                    );
                    walk_expr_to_target(
                        &then_branch.node,
                        None,
                        target,
                        ids,
                        root_override,
                        loop_path,
                        out,
                    );
                    match else_branch {
                        Some(el) => walk_expr_to_target(
                            &el.node,
                            None,
                            target,
                            ids,
                            root_override,
                            loop_path,
                            out,
                        ),
                        None => emit_return_value(ids, target),
                    }
                }
                KExpr::Control(Control::Parallel(branches)) => {
                    walk_parallel_block(branches, ids, root_override, loop_path, out);
                    emit_return_value(ids, target);
                }
                KExpr::Control(Control::Try { body, handler, .. }) => {
                    let mut catch_steps = Vec::new();
                    walk_catch_route(
                        &handler.node,
                        target,
                        ids,
                        root_override,
                        loop_path,
                        &mut catch_steps,
                    );
                    let mut body_steps = Vec::new();
                    walk_expr_to_target(
                        &body.node,
                        binding_name,
                        target,
                        ids,
                        root_override,
                        loop_path,
                        &mut body_steps,
                    );
                    out.extend(body_steps);
                    out.extend(catch_steps);
                }
                KExpr::Effect(Effect::Fail(e)) => {
                    walk_error_step(e, binding_name, ids, root_override, loop_path, out);
                }
                _ => {
                    walk_direct_step(expr, binding_name, ids, root_override, loop_path, out);
                    emit_return_value(ids, target);
                }
            }
        }

        let mut out = Vec::new();
        let mut ids = LispStepIds::default();
        let body = expand(&wf.body);
        walk_expr_to_target(
            &body.node,
            None,
            LispTarget::Finish,
            &mut ids,
            None,
            &[],
            &mut out,
        );
        for (i, step) in out.iter_mut().enumerate() {
            step.number = (i + 1) as i32;
        }
        if !out.is_empty() {
            return out;
        }
    }

    let Some(def_val) = def else {
        return Vec::new();
    };
    let graph = if def_val.get("steps").is_some() {
        def_val
    } else {
        def_val.get("executionGraph").unwrap_or(def_val)
    };

    fn switch_route_ranks(step: &Value) -> HashMap<&str, usize> {
        let mut ranks = HashMap::new();
        if let Some(cases) = step.pointer("/config/cases").and_then(Value::as_array) {
            for (i, c) in cases.iter().enumerate() {
                if let Some(route) = c
                    .get("route")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    ranks.entry(route).or_insert(i);
                }
            }
            ranks.entry("default").or_insert(cases.len());
        }
        ranks
    }

    fn build_step_meta(
        step_key: &str,
        step: &Value,
        root_step_id: &str,
        loop_path: &[(String, String)],
    ) -> OrderedWorkflowStep {
        let step_type = step
            .get("stepType")
            .and_then(Value::as_str)
            .unwrap_or("Step")
            .to_string();
        let agent_id = step
            .get("agentId")
            .or_else(|| step.get("operator"))
            .or_else(|| step.pointer("/config/agentId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let step_name = step
            .get("name")
            .or_else(|| step.get("stepName"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(step_key)
            .to_string();
        let kind_label = if !agent_id.is_empty() {
            format_connection_display_name(agent_id)
        } else {
            match step_type.as_str() {
                "AiAgent" => "AI Agent".to_string(),
                "EmbedWorkflow" => "Workflow".to_string(),
                "WaitForSignal" => "Decision".to_string(),
                _ => step_type.clone(),
            }
        };
        let connection_id = step
            .get("connectionId")
            .or_else(|| step.pointer("/config/connectionId"))
            .or_else(|| step.pointer("/input/connectionId"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                step.get("connectionRef")
                    .or_else(|| step.pointer("/inputMapping/connectionId"))
                    .and_then(unwrap_value_source_str)
            });
        OrderedWorkflowStep {
            step_id: step_key.to_string(),
            number: 0,
            step_name,
            step_type,
            kind_label,
            connection_id,
            root_step_id: root_step_id.to_string(),
            loop_path: loop_path.to_vec(),
            graph_scope: Vec::new(),
        }
    }

    fn traverse_graph(
        graph: &Value,
        root_override: Option<&str>,
        loop_path: &[(String, String)],
        out: &mut Vec<OrderedWorkflowStep>,
    ) {
        use std::cmp::Reverse;
        use std::collections::BinaryHeap;

        let Some(steps_map) = graph.get("steps").and_then(Value::as_object) else {
            return;
        };
        let switch_routes: HashMap<&str, HashMap<&str, usize>> = steps_map
            .iter()
            .filter_map(|(k, v)| {
                if v.get("stepType").and_then(Value::as_str) == Some("Switch") {
                    Some((k.as_str(), switch_route_ranks(v)))
                } else {
                    None
                }
            })
            .collect();

        let mut outgoing: HashMap<&str, Vec<(u8, usize, usize, &str)>> = HashMap::new();
        if let Some(plan) = graph.get("executionPlan").and_then(Value::as_array) {
            for (idx, edge) in plan.iter().enumerate() {
                let Some(from) = edge.get("fromStep").and_then(Value::as_str) else {
                    continue;
                };
                let Some(to) = edge.get("toStep").and_then(Value::as_str) else {
                    continue;
                };
                if from == to || !steps_map.contains_key(from) || !steps_map.contains_key(to) {
                    continue;
                }
                let label = edge
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty());

                let (rank, subrank) = if let Some(lbl) = label {
                    if lbl.eq_ignore_ascii_case("true") {
                        (0u8, 0usize)
                    } else if lbl.eq_ignore_ascii_case("false") {
                        (2u8, 0usize)
                    } else if lbl.eq_ignore_ascii_case("onError")
                        || lbl.eq_ignore_ascii_case("on_error")
                        || lbl.eq_ignore_ascii_case("error")
                    {
                        (3u8, 0usize)
                    } else if let Some(routes) = switch_routes.get(from) {
                        (1u8, routes.get(lbl).copied().unwrap_or(usize::MAX))
                    } else {
                        (1u8, 0usize)
                    }
                } else {
                    // Fallback only when canonical `label` is absent.
                    let edge_type = edge
                        .get("edgeType")
                        .and_then(Value::as_str)
                        .unwrap_or("normal");
                    let cond_str = edge.get("condition").and_then(|c| match c {
                        Value::String(s) => Some(s.as_str()),
                        Value::Bool(true) => Some("true"),
                        Value::Bool(false) => Some("false"),
                        _ => None,
                    });
                    if edge_type.eq_ignore_ascii_case("error")
                        || edge_type.eq_ignore_ascii_case("on_error")
                    {
                        (3u8, 0usize)
                    } else if cond_str == Some("true") {
                        (0u8, 0usize)
                    } else if cond_str == Some("false") {
                        (2u8, 0usize)
                    } else {
                        (1u8, 0usize)
                    }
                };
                outgoing
                    .entry(from)
                    .or_default()
                    .push((rank, subrank, idx, to));
            }
            for targets in outgoing.values_mut() {
                targets.sort_by_key(|(rank, subrank, idx, _)| (*rank, *subrank, *idx));
                let mut seen_targets = HashSet::new();
                targets.retain(|(_, _, _, to)| seen_targets.insert(*to));
            }
        }

        #[derive(Default)]
        struct DfsState<'a> {
            visited: HashSet<&'a str>,
            on_stack: HashSet<&'a str>,
            discovery: HashMap<&'a str, usize>,
            back_edges: HashSet<(&'a str, &'a str)>,
            next_id: usize,
        }

        // Run DFS on a seed list within `allowed` (or all nodes if `allowed` is None)
        // to compute branch-priority discovery order and detect any cycle back-edges.
        fn dfs_discover<'a>(
            node: &'a str,
            allowed: Option<&HashSet<&'a str>>,
            outgoing: &HashMap<&'a str, Vec<(u8, usize, usize, &'a str)>>,
            state: &mut DfsState<'a>,
        ) {
            if allowed.is_some_and(|set| !set.contains(node)) {
                return;
            }
            if !state.visited.insert(node) {
                return;
            }
            state.discovery.insert(node, state.next_id);
            state.next_id += 1;
            state.on_stack.insert(node);
            if let Some(neighbors) = outgoing.get(node) {
                for &(_, _, _, next) in neighbors {
                    if allowed.is_some_and(|set| !set.contains(next)) {
                        continue;
                    }
                    if state.on_stack.contains(next) {
                        state.back_edges.insert((node, next));
                    } else if !state.visited.contains(next) {
                        dfs_discover(next, allowed, outgoing, state);
                    }
                }
            }
            state.on_stack.remove(node);
        }

        #[allow(clippy::too_many_arguments)]
        fn emit_kahn_component<'a>(
            nodes: &HashSet<&'a str>,
            discovery: &HashMap<&'a str, usize>,
            outgoing: &HashMap<&'a str, Vec<(u8, usize, usize, &'a str)>>,
            back_edges: &HashSet<(&'a str, &'a str)>,
            steps_map: &'a serde_json::Map<String, Value>,
            emitted: &mut HashSet<&'a str>,
            root_override: Option<&str>,
            loop_path: &[(String, String)],
            out: &mut Vec<OrderedWorkflowStep>,
        ) {
            if nodes.is_empty() {
                return;
            }
            let mut in_degree: HashMap<&'a str, usize> =
                nodes.iter().map(|&n| (n, 0usize)).collect();
            let mut dag_outgoing: HashMap<&'a str, Vec<&'a str>> = HashMap::new();
            for &u in nodes {
                if let Some(neighbors) = outgoing.get(u) {
                    for &(_, _, _, v) in neighbors {
                        if nodes.contains(v) && !back_edges.contains(&(u, v)) {
                            dag_outgoing.entry(u).or_default().push(v);
                            *in_degree.entry(v).or_insert(0) += 1;
                        }
                    }
                }
            }

            let mut ready: BinaryHeap<Reverse<(usize, &'a str)>> = BinaryHeap::new();
            for (&node, &deg) in &in_degree {
                if deg == 0 {
                    let rank = discovery.get(node).copied().unwrap_or(usize::MAX);
                    ready.push(Reverse((rank, node)));
                }
            }

            #[allow(clippy::too_many_arguments)]
            fn emit_node<'a>(
                node: &'a str,
                steps_map: &'a serde_json::Map<String, Value>,
                emitted: &mut HashSet<&'a str>,
                root_override: Option<&str>,
                loop_path: &[(String, String)],
                out: &mut Vec<OrderedWorkflowStep>,
            ) {
                let Some(step) = steps_map.get(node) else {
                    return;
                };
                if !emitted.insert(node) {
                    return;
                }
                let effective_root = root_override.unwrap_or(node);
                let meta = build_step_meta(node, step, effective_root, loop_path);
                let step_type = meta.step_type.clone();
                out.push(meta);

                if matches!(step_type.as_str(), "Split" | "While")
                    && let Some(sub) = step.get("subgraph")
                {
                    let mut child_loop_path = loop_path.to_vec();
                    child_loop_path.push((step_type, node.to_string()));
                    traverse_graph(sub, Some(effective_root), &child_loop_path, out);
                }
            }

            while let Some(Reverse((_, node))) = ready.pop() {
                emit_node(node, steps_map, emitted, root_override, loop_path, out);
                if let Some(nexts) = dag_outgoing.get(node) {
                    for &next in nexts {
                        if let Some(deg) = in_degree.get_mut(next) {
                            *deg = deg.saturating_sub(1);
                            if *deg == 0 {
                                let rank = discovery.get(next).copied().unwrap_or(usize::MAX);
                                ready.push(Reverse((rank, next)));
                            }
                        }
                    }
                }
            }

            // Defensive fallback if any node in `nodes` was not emitted.
            let mut leftover: Vec<&'a str> = nodes
                .iter()
                .copied()
                .filter(|n| !emitted.contains(n))
                .collect();
            if !leftover.is_empty() {
                leftover.sort_by_key(|n| (discovery.get(n).copied().unwrap_or(usize::MAX), *n));
                for node in leftover {
                    emit_node(node, steps_map, emitted, root_override, loop_path, out);
                }
            }
        }

        let mut emitted: HashSet<&str> = HashSet::new();

        // Phase 1: Topological ordering on the reachable subgraph from `entryPoint`.
        if let Some(entry) = graph
            .get("entryPoint")
            .and_then(Value::as_str)
            .filter(|e| steps_map.contains_key(*e))
        {
            let mut dfs = DfsState::default();
            dfs_discover(entry, None, &outgoing, &mut dfs);
            emit_kahn_component(
                &dfs.visited,
                &dfs.discovery,
                &outgoing,
                &dfs.back_edges,
                steps_map,
                &mut emitted,
                root_override,
                loop_path,
                out,
            );
        }

        // Phase 2: Any disconnected / unreachable steps remaining in `steps_map`.
        let remaining: HashSet<&str> = steps_map
            .keys()
            .map(String::as_str)
            .filter(|k| !emitted.contains(*k))
            .collect();
        if !remaining.is_empty() {
            let mut dfs = DfsState::default();
            for key in steps_map.keys() {
                let k = key.as_str();
                if remaining.contains(k) && !dfs.visited.contains(k) {
                    dfs_discover(k, Some(&remaining), &outgoing, &mut dfs);
                }
            }
            emit_kahn_component(
                &remaining,
                &dfs.discovery,
                &outgoing,
                &dfs.back_edges,
                steps_map,
                &mut emitted,
                root_override,
                loop_path,
                out,
            );
        }
    }

    let mut out = Vec::new();
    traverse_graph(graph, None, &[], &mut out);
    for (i, step) in out.iter_mut().enumerate() {
        step.number = (i + 1) as i32;
    }
    out
}

/// Compute the retry truncation targets starting from 1-based `from_step`:
/// when `from_step > 1` and a JSON `executionPlan` is available, targets are
/// computed via forward graph reachability from the `from_step`'s root step
/// (plus any nested subgraph steps inside reachable container steps), so
/// retrying one branch or a downstream merge never truncates unrelated sibling
/// branches.
pub(crate) fn reachable_retry_steps<'a>(
    def: Option<&Value>,
    ordered_steps: &'a [OrderedWorkflowStep],
    from_step: i32,
) -> (Vec<&'a OrderedWorkflowStep>, Vec<String>) {
    use std::collections::VecDeque;

    let mut target_root_ids: HashSet<String> = HashSet::new();
    let mut target_step_id_set: HashSet<String> = HashSet::new();

    if from_step <= 1 {
        for s in ordered_steps {
            target_root_ids.insert(s.root_step_id.clone());
            target_step_id_set.insert(s.step_id.clone());
            target_step_id_set.insert(s.root_step_id.clone());
        }
        let target_steps: Vec<&OrderedWorkflowStep> = ordered_steps.iter().collect();
        let mut target_step_ids: Vec<String> = target_step_id_set.into_iter().collect();
        target_step_ids.sort();
        return (target_steps, target_step_ids);
    }

    let Some(start_step) = ordered_steps.iter().find(|s| s.number == from_step) else {
        return (Vec::new(), Vec::new());
    };

    let graph_opt = def.map(|d| {
        if d.get("steps").is_some() {
            d
        } else {
            d.get("executionGraph").unwrap_or(d)
        }
    });

    if let Some(graph) = graph_opt
        && graph.get("steps").and_then(Value::as_object).is_some()
    {
        let mut outgoing: HashMap<&str, Vec<&str>> = HashMap::new();
        if let Some(plan) = graph.get("executionPlan").and_then(Value::as_array) {
            for edge in plan {
                if let (Some(from), Some(to)) = (
                    edge.get("fromStep").and_then(Value::as_str),
                    edge.get("toStep").and_then(Value::as_str),
                ) {
                    outgoing.entry(from).or_default().push(to);
                }
            }
        }
        let mut queue = VecDeque::new();
        let start_root = start_step.root_step_id.as_str();
        if target_root_ids.insert(start_root.to_string()) {
            queue.push_back(start_root);
        }
        while let Some(curr) = queue.pop_front() {
            if let Some(nexts) = outgoing.get(curr) {
                for &next in nexts {
                    if target_root_ids.insert(next.to_string()) {
                        queue.push_back(next);
                    }
                }
            }
        }
    } else {
        for s in ordered_steps.iter().filter(|s| s.number >= from_step) {
            target_root_ids.insert(s.root_step_id.clone());
        }
    }

    let target_steps: Vec<&OrderedWorkflowStep> = ordered_steps
        .iter()
        .filter(|s| target_root_ids.contains(&s.root_step_id))
        .collect();
    for s in &target_steps {
        target_step_id_set.insert(s.step_id.clone());
        target_step_id_set.insert(s.root_step_id.clone());
    }
    for root_id in &target_root_ids {
        target_step_id_set.insert(root_id.clone());
    }
    let mut target_step_ids: Vec<String> = target_step_id_set.into_iter().collect();
    target_step_ids.sort();
    (target_steps, target_step_ids)
}

/// Build scope-qualified `(step_id, loop_path)` truncation targets for
/// [`runtara_core::persistence::RetryTruncationPlan`].
pub(crate) fn retry_step_targets(
    target_steps: &[&OrderedWorkflowStep],
) -> Vec<runtara_core::persistence::RetryStepTarget> {
    target_steps
        .iter()
        .map(|s| runtara_core::persistence::RetryStepTarget {
            step_id: s.step_id.clone(),
            loop_path: s.loop_path.clone(),
        })
        .collect()
}

/// Compute the `SetState` `operation_id` hash for a looped `SetState` step
/// given its enclosing `(step_type, step_id)` chain and runtime `loop_indices`.
pub(crate) fn set_state_operation_id_for_loop(
    workflow_id: &str,
    step_id: &str,
    loop_path: &[(String, String)],
    graph_scope: &[(String, String)],
    loop_indices: &[u32],
) -> Option<String> {
    if loop_path.is_empty() || loop_path.len() != loop_indices.len() {
        return None;
    }
    let path_json: Vec<Value> = loop_path
        .iter()
        .zip(loop_indices.iter())
        .map(|((kind, loop_step), idx)| serde_json::json!([kind, loop_step, idx]))
        .collect();
    let scope = scope_json(graph_scope);
    let key = format!(
        "runtara:v2:{}",
        serde_json::json!(["state", workflow_id, [], path_json, [scope, step_id]])
    );
    Some(runtara_core::persistence::checkpoint_scope::state_operation_id_hash(&key))
}

/// Precompute both possible root `SetState` `operation_id` hashes for a step
/// so `prepare_retry_from_step` clears `instance_state_writes` regardless of
/// whether `_loop_path` evaluated to `null` or `[]`.
/// A step's graph scope as its durable keys hold it: `[[role, owner], ...]`.
fn scope_json(graph_scope: &[(String, String)]) -> Value {
    Value::Array(
        graph_scope
            .iter()
            .map(|(role, owner)| serde_json::json!([role, owner]))
            .collect(),
    )
}

pub(crate) fn set_state_operation_ids(
    workflow_id: &str,
    step_id: &str,
    graph_scope: &[(String, String)],
) -> [String; 2] {
    let scope = scope_json(graph_scope);
    use sha2::{Digest, Sha256};

    let hash_for = |loop_path: Value| {
        let key = format!(
            "runtara:v2:{}",
            serde_json::json!(["state", workflow_id, [], loop_path, [scope, step_id]])
        );
        let digest = Sha256::digest(key.as_bytes());
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    };
    [hash_for(Value::Null), hash_for(Value::Array(Vec::new()))]
}

trait GroupingStore: Send + Sync {
    fn load_tree<'a>(&'a self, tenant_id: &'a str) -> BoxFuture<'a, Result<SpaceTree, SpaceError>>;

    fn commit_grouping_records<'a>(
        &'a self,
        created_dim: Option<&'a DimensionRow>,
        spaces: &'a [SpaceRowRecord],
    ) -> BoxFuture<'a, Result<(), SpaceError>>;

    fn rollback_grouping_records<'a>(
        &'a self,
        tenant_id: &'a str,
        created_space_ids: &'a [String],
        created_dim_id: Option<&'a str>,
    ) -> BoxFuture<'a, ()>;

    fn dismiss_grouping<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: &'a str,
    ) -> BoxFuture<'a, Result<(), SpaceError>>;
}

impl GroupingStore for SpaceRepository {
    fn load_tree<'a>(&'a self, tenant_id: &'a str) -> BoxFuture<'a, Result<SpaceTree, SpaceError>> {
        Box::pin(async move {
            let _ws = self.ensure_workspace_and_top_space(tenant_id).await?;
            let spaces = self.list_spaces(tenant_id).await?;
            let dims = self.list_dimensions(tenant_id).await?;
            SpaceTree::from_records(&spaces, &dims)
        })
    }

    fn commit_grouping_records<'a>(
        &'a self,
        created_dim: Option<&'a DimensionRow>,
        spaces: &'a [SpaceRowRecord],
    ) -> BoxFuture<'a, Result<(), SpaceError>> {
        Box::pin(async move {
            let mut tx = self.pool().begin().await?;
            if let Some(dim) = created_dim {
                self.insert_dimension_tx(&mut tx, dim).await?;
            }
            for rec in spaces {
                self.insert_space_tx(&mut tx, rec).await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }

    fn rollback_grouping_records<'a>(
        &'a self,
        tenant_id: &'a str,
        created_space_ids: &'a [String],
        created_dim_id: Option<&'a str>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if let Err(cleanup_err) = self
                .delete_spaces_by_ids(tenant_id, created_space_ids)
                .await
            {
                tracing::error!(error = %cleanup_err, "failed to clean up spaces after grouping failure");
            }
            if let Some(dim_id) = created_dim_id
                && let Err(cleanup_err) = self.delete_dimension_by_id(tenant_id, dim_id).await
            {
                tracing::error!(error = %cleanup_err, "failed to clean up dimension after grouping failure");
            }
        })
    }

    fn dismiss_grouping<'a>(
        &'a self,
        tenant_id: &'a str,
        space_id: &'a str,
    ) -> BoxFuture<'a, Result<(), SpaceError>> {
        Box::pin(async move {
            self.dismiss_grouping(tenant_id, space_id).await?;
            Ok(())
        })
    }
}

async fn apply_grouping_with_store(
    store: &impl GroupingStore,
    tenant_id: &str,
    engine: &dyn Engine,
    space_id: &str,
    req: ApplyGroupingRequest,
) -> Result<ApplyGroupingResponse, SpaceError> {
    if let Some(snap) = crate::config::try_entitlements_for(tenant_id) {
        snap.require_feature(crate::entitlements::FeatureKey::Database)
            .map_err(crate::entitlement_error::EntitlementDenial::from)?;
    }
    let mut tree = store.load_tree(tenant_id).await?;
    let parent = tree
        .get(space_id)
        .ok_or_else(|| SpaceError::NotFound("No such space.".to_string()))?
        .clone();

    if req.groups.is_empty() {
        return Err(SpaceError::Validation {
            code: "nothing_chosen",
            message: "Choose at least one group.".to_string(),
        });
    }

    let mut seen_names = HashSet::new();
    let mut prepared_groups = Vec::new();
    for g in req.groups {
        let name = g.name.trim().to_string();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(SpaceError::Validation {
                code: "invalid_name",
                message: "Give each space a name.".to_string(),
            });
        }
        if g.table_ids.is_empty() {
            return Err(SpaceError::Validation {
                code: "empty_group",
                message: format!("{name} has no tables."),
            });
        }
        let lower = name.to_lowercase();
        if !seen_names.insert(lower) {
            return Err(SpaceError::Conflict {
                code: "duplicate_name",
                message: format!("{name} is there twice."),
            });
        }
        prepared_groups.push((name, g.table_ids));
    }

    let mut created_dim: Option<DimensionRow> = None;
    let target_dim_id = if let Some(dim) = parent.dimension_id.clone() {
        dim
    } else if let Some(first) = tree.first_dimension() {
        first.id.clone()
    } else {
        let dim = DimensionRow {
            id: format!("dim_{}", Uuid::new_v4().simple()),
            org_id: tenant_id.to_string(),
            key: "function".to_string(),
            name: "Function".to_string(),
            noun: "team".to_string(),
            none_label: "No function".to_string(),
            position: 0,
            created_at: Utc::now(),
        };
        created_dim = Some(dim.clone());
        dim.id
    };

    if created_dim.is_none() {
        for (name, _) in &prepared_groups {
            check_space_name(&tree, name, &parent.id, &target_dim_id)?;
        }
    }

    let mut created_records = Vec::with_capacity(prepared_groups.len());
    let mut created_ids = Vec::with_capacity(prepared_groups.len());
    let mut assignments = Vec::with_capacity(prepared_groups.len());
    for (name, table_ids) in prepared_groups {
        let sibling_slugs: Vec<&str> = tree
            .children_of(&parent.id)
            .iter()
            .map(|s| s.slug.as_str())
            .collect();
        let slug = unique_slug(&slugify(&name), &sibling_slugs);
        let now = Utc::now();
        let id = format!("sp_{}", Uuid::new_v4().simple());

        let rec = SpaceRowRecord {
            id: id.clone(),
            org_id: tenant_id.to_string(),
            name: name.clone(),
            slug: slug.clone(),
            parent_id: Some(parent.id.clone()),
            dimension_id: Some(target_dim_id.clone()),
            icon: None,
            created_at: now,
        };
        created_records.push(rec);

        let mut path = parent.path.clone();
        path.push(SpaceRef {
            id: parent.id.clone(),
            name: parent.name.clone(),
            slug: parent.slug.clone(),
        });
        let space_dto = Space {
            id: id.clone(),
            name: name.clone(),
            slug,
            parent_id: Some(parent.id.clone()),
            dimension_id: Some(target_dim_id.clone()),
            path,
            icon: None,
            created_at: now,
        };
        tree.by_id.insert(id.clone(), space_dto.clone());
        tree.children
            .entry(parent.id.clone())
            .or_default()
            .push(space_dto.clone());
        tree.spaces.push(space_dto);

        created_ids.push(id.clone());
        assignments.push(TableSpaceGroupAssignment {
            group_name: name,
            target_space_id: id,
            table_ids,
        });
    }

    store
        .commit_grouping_records(created_dim.as_ref(), &created_records)
        .await?;

    let moved = match engine
        .assign_tables_space(tenant_id, &parent.id, &tree.top.id, assignments)
        .await
    {
        Ok(moved) => moved,
        Err(err) => {
            store
                .rollback_grouping_records(
                    tenant_id,
                    &created_ids,
                    created_dim.as_ref().map(|d| d.id.as_str()),
                )
                .await;
            return Err(match err {
                TableAssignmentError::EmptyGroup(msg) => SpaceError::Validation {
                    code: "empty_group",
                    message: msg,
                },
                TableAssignmentError::NotFound(msg) => SpaceError::NotFound(msg),
                TableAssignmentError::Database(msg) => SpaceError::Internal(msg),
            });
        }
    };

    store.dismiss_grouping(tenant_id, space_id).await?;
    let final_tree = store.load_tree(tenant_id).await?;
    let spaces = created_ids
        .into_iter()
        .filter_map(|id| final_tree.get(&id).cloned())
        .collect();

    Ok(ApplyGroupingResponse { spaces, moved })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_start_is_an_absolute_url_naming_its_tenant() {
        let address = request_start_address("acme", "trig_1");
        assert!(address.starts_with("http"), "{address}");
        assert!(
            address.ends_with("/api/runtime/acme/events/http/trig_1/run"),
            "{address}"
        );
    }

    #[test]
    fn an_overview_lists_every_step_of_the_flow_pure_ones_too() {
        let src = r#"
(ns wf.reconcile (:require [runtara.core :as wf]))
(defn run [data]
  (let [amount (:amount data)
        total (* amount 2)
        _ (wf/log :info "reconciled")]
    {:total total}))
"#;
        let steps = flow_steps(src).expect("valid lisp");
        let inspected = inspect_lisp_workflow(src).expect("valid lisp");
        assert!(
            steps.len() > inspected.steps.len(),
            "{steps:?} vs {:?}",
            inspected.steps
        );
        assert!(steps.iter().any(|s| s.kind_label == "Value"), "{steps:?}");
        // A let binding keeps its name.
        assert!(steps.iter().any(|s| s.name == "total"), "{steps:?}");
        assert!(steps.iter().any(|s| s.kind_label == "Log"), "{steps:?}");
        assert_eq!(
            steps.iter().map(|s| s.number).collect::<Vec<_>>(),
            (1..=steps.len()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn an_unnamed_flow_step_is_worded_not_its_internal_id() {
        let src = r#"
(ns wf.words (:require [runtara.core :as wf]))
(defn run [data]
  (let [unmatched (:unmatched data)]
    (if (> (count unmatched) (+ 2 (count (:expected data)) (count (:extra data))))
      (fail {:category :permanent :code "TOO_MANY" :message "Too many unmatched"})
      (do (wf/log :info "fine") {:ok true}))))
"#;
        let steps = flow_steps(src).expect("valid lisp");
        let names: Vec<&str> = steps.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Fail · TOO_MANY"), "{names:?}");
        assert!(names.contains(&"Log a message"), "{names:?}");
        assert!(names.contains(&"unmatched"), "{names:?}");
        let cond = names
            .iter()
            .find(|n| n.starts_with("If "))
            .unwrap_or_else(|| panic!("an If in {names:?}"));
        assert!(cond.chars().count() <= STEP_NAME_CHARS, "{cond}");
        for name in &names {
            assert!(
                !name
                    .split_once(':')
                    .is_some_and(|(_, n)| n.bytes().all(|b| b.is_ascii_digit())),
                "{name} is an internal id"
            );
        }
    }

    #[test]
    fn a_workspace_name_too_long_says_so() {
        assert_eq!(
            workspace_name_problem("").as_deref(),
            Some("Give the workspace a name.")
        );
        assert_eq!(
            workspace_name_problem(&"a".repeat(300)).as_deref(),
            Some("Keep the name to 60 characters or fewer.")
        );
        assert_eq!(workspace_name_problem(&"a".repeat(60)), None);
    }

    #[test]
    fn an_unnamed_open_decision_is_named_by_its_workflow_and_run() {
        let mut dec = runtara_environment::operations::RuntimeOpenDecision {
            decision_id: "req".into(),
            workflow_id: "wf".into(),
            instance_id: "run".into(),
            question: String::new(),
            asked_at: Utc::now(),
            run_label: Some("Order 1042".into()),
        };
        assert_eq!(
            attention_question(&dec, "Order intake"),
            "Order intake · Order 1042"
        );
        dec.run_label = None;
        assert_eq!(attention_question(&dec, "Order intake"), "Order intake");
        dec.question = "Large order approval".into();
        assert_eq!(
            attention_question(&dec, "Order intake"),
            "Large order approval"
        );
    }

    fn mk_space(
        id: &str,
        name: &str,
        parent_id: Option<&str>,
        dimension_id: Option<&str>,
    ) -> SpaceRowRecord {
        SpaceRowRecord {
            id: id.to_string(),
            org_id: "acme".to_string(),
            name: name.to_string(),
            slug: if parent_id.is_none() {
                String::new()
            } else {
                slugify(name)
            },
            parent_id: parent_id.map(str::to_string),
            dimension_id: dimension_id.map(str::to_string),
            icon: None,
            created_at: Utc::now(),
        }
    }

    fn mk_dim(id: &str, key: &str, noun: &str, pos: i32) -> DimensionRow {
        DimensionRow {
            id: id.to_string(),
            org_id: "acme".to_string(),
            key: key.to_string(),
            name: title_case(key),
            noun: noun.to_string(),
            none_label: format!("No {key}"),
            position: pos,
            created_at: Utc::now(),
        }
    }

    /// Teams `sales` > `eu` and `ops` below `top`; region `emea` > `de`.
    fn tree_with(eu_parent: &str, with_de: bool) -> SpaceTree {
        let mut spaces = vec![
            mk_space("top", "Acme", None, None),
            mk_space("sales", "Sales", Some("top"), Some("team")),
            mk_space("ops", "Ops", Some("top"), Some("team")),
            mk_space("eu", "EU", Some(eu_parent), Some("team")),
            mk_space("emea", "EMEA", Some("top"), Some("region")),
        ];
        if with_de {
            spaces.push(mk_space("de", "Germany", Some("emea"), Some("region")));
        }
        SpaceTree::from_records(
            &spaces,
            &[
                mk_dim("team", "team", "team", 0),
                mk_dim("region", "region", "region", 1),
            ],
        )
        .unwrap()
    }

    #[test]
    fn where_an_item_was_is_read_in_the_tree_as_it_was() {
        let item = Placed {
            id: "w".into(),
            space_id: Some("eu".into()),
            tags: vec!["de".into()],
        };
        // `eu` moved from below `sales` to below `ops`.
        let (before, now) = (tree_with("sales", true), tree_with("ops", true));
        let (ctx, _) = scope_since(&now, "eu", &item.tags, &before, &item);
        assert!(ctx.belongs_set.contains("ops") && !ctx.belongs_set.contains("sales"));
        assert!(ctx.prev_belongs_set.contains("sales"), "the views it left");
        assert!(ctx.in_scope("sales", None));
        assert!(ctx.in_scope("sales", Some("de")), "a cut of the old parent");

        // `de` was removed, and its items moved to `emea`.
        let now = {
            let mut t = tree_with("sales", false);
            t.spaces.retain(|s| s.id != "de");
            t
        };
        let after = ["emea".to_string()];
        let (ctx, _) = scope_since(&now, "eu", &after, &before, &item);
        assert_eq!(ctx.prev_space_id.as_deref(), Some("eu"));
        assert!(ctx.prev_belongs_set.contains("de"));
        assert!(
            !ctx.matches_direct_contents("top", None),
            "an item that left a nested space is not news to the top's own list"
        );

        // An item placed at the top keeps the tag it lost in where it was.
        let at_top = Placed {
            id: "c".into(),
            space_id: None,
            tags: vec!["de".into()],
        };
        let (ctx, _) = scope_since(&now, "top", &[], &before, &at_top);
        assert!(ctx.prev_belongs_set.contains("de"));
    }

    #[test]
    fn parse_icon_accepts_all_suggested_icons_and_rejects_invalid() {
        let suggested = [
            "📣", "💼", "📦", "💶", "🎧", "👥", "🛠️", "⚙️", "📊", "📈", "🧾", "🏦", "🚚", "🏭",
            "🛒", "🏷️", "✉️", "💬", "📅", "📝", "📚", "🔒", "🧪", "🤖", "🌍", "🇪🇺", "🇺🇸", "🏢",
            "🎯", "🚀", "⭐", "❤️",
        ];
        for icon in suggested {
            assert_eq!(
                parse_icon(Some(icon)).unwrap(),
                Some(icon.to_string()),
                "failed on suggested icon {icon}"
            );
        }
        assert_eq!(parse_icon(Some("👨‍👩‍👧‍👦")).unwrap(), Some("👨‍👩‍👧‍👦".to_string()));
        assert_eq!(parse_icon(Some("👍🏽")).unwrap(), Some("👍🏽".to_string()));
        assert_eq!(parse_icon(Some("1️⃣")).unwrap(), Some("1️⃣".to_string()));
        assert_eq!(parse_icon(Some("")).unwrap(), None);
        assert_eq!(parse_icon(Some("   ")).unwrap(), None);
        assert_eq!(parse_icon(None).unwrap(), None);

        for invalid in ["a", "1", "AB", "★", "🚀a", "🚀 a", "🚀🚀", "🇪🇺🇺🇸", "🇺🇸🇪"]
        {
            let err = parse_icon(Some(invalid)).expect_err(&format!("should reject {invalid}"));
            assert!(matches!(
                err,
                SpaceError::Validation {
                    code: "invalid_icon",
                    ..
                }
            ));
        }
    }

    #[test]
    fn slugify_and_unique_slug_handle_diacritics_and_collisions() {
        assert_eq!(slugify("Paid Media & Search!"), "paid-media-search");
        assert_eq!(slugify("Café Zürich"), "cafe-zurich");
        assert_eq!(slugify("   ---   "), "space");
        assert_eq!(unique_slug("finance", &["marketing"]), "finance");
        assert_eq!(
            unique_slug("finance", &["finance", "finance-2"]),
            "finance-3"
        );
    }

    #[test]
    fn check_space_name_enforces_sibling_and_cross_dimension_rules() {
        let dims = vec![
            mk_dim("d_fn", "function", "team", 0),
            mk_dim("d_reg", "region", "region", 1),
        ];
        let spaces = vec![
            mk_space("top", "Acme", None, None),
            mk_space("s_fin", "Finance", Some("top"), Some("d_fn")),
            mk_space("s_dach", "DACH", Some("top"), Some("d_reg")),
        ];
        let tree = SpaceTree::from_records(&spaces, &dims).unwrap();

        // Sibling duplicate
        let err = check_space_name(&tree, "finance", "top", "d_fn").unwrap_err();
        assert!(matches!(
            err,
            SpaceError::Conflict {
                code: "duplicate_name",
                ..
            }
        ));

        // Cross-dimension clash: creating region named Finance -> name_is_other_space
        let err = check_space_name(&tree, "Finance", "top", "d_reg").unwrap_err();
        assert!(matches!(
            err,
            SpaceError::Conflict {
                code: "name_is_other_space",
                ..
            }
        ));

        // Reverse is allowed: creating function named DACH
        assert!(check_space_name(&tree, "DACH", "top", "d_fn").is_ok());
    }

    #[test]
    fn space_tree_preorder_paths_cuts_and_visible_children() {
        let dims = vec![
            mk_dim("d_fn", "function", "team", 0),
            mk_dim("d_reg", "region", "region", 1),
        ];
        let spaces = vec![
            mk_space("top", "Acme", None, None),
            mk_space("s_mkt", "Marketing", Some("top"), Some("d_fn")),
            mk_space("s_paid", "Paid", Some("s_mkt"), Some("d_fn")),
            mk_space("s_dach", "DACH", Some("top"), Some("d_reg")),
        ];
        let tree = SpaceTree::from_records(&spaces, &dims).unwrap();

        let ids: Vec<&str> = tree.spaces.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["top", "s_mkt", "s_paid", "s_dach"]);

        assert!(tree.get("top").unwrap().path.is_empty());
        assert_eq!(
            tree.get("s_paid")
                .unwrap()
                .path
                .iter()
                .map(|r| r.id.as_str())
                .collect::<Vec<_>>(),
            vec!["top", "s_mkt"]
        );

        let vis_top: Vec<String> = tree
            .visible_children("top")
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(vis_top, vec!["s_mkt"]);

        assert_eq!(tree.path_below("s_paid", "top"), "Marketing › Paid");
        assert_eq!(tree.path_below("s_paid", "s_mkt"), "Paid");
        assert_eq!(tree.path_below("s_paid", "s_paid"), "");

        let scope = Scope {
            space_id: "s_mkt".to_string(),
            cut: Some("s_dach".to_string()),
        };
        assert!(tree.in_scope("s_paid", &["s_dach".to_string()], &scope));
        assert!(!tree.in_scope("s_paid", &[], &scope));
        assert!(tree.has_no_value_of("s_paid", &[], "d_reg"));
        assert!(!tree.has_no_value_of("s_paid", &["s_dach".to_string()], "d_reg"));
    }

    #[test]
    fn space_status_and_workflow_status_match_spec() {
        assert_eq!(
            space_status(1, 2, 5),
            StatusLabel {
                tone: Tone::Failed,
                text: "1 failing · 2 waiting".to_string()
            }
        );
        assert_eq!(
            space_status(0, 2, 5),
            StatusLabel {
                tone: Tone::Waiting,
                text: "2 waiting".to_string()
            }
        );
        assert_eq!(
            space_status(0, 0, 3),
            StatusLabel {
                tone: Tone::Ok,
                text: "All healthy".to_string()
            }
        );
        assert_eq!(
            space_status(0, 0, 0),
            StatusLabel {
                tone: Tone::Muted,
                text: "Nothing here yet".to_string()
            }
        );

        assert_eq!(
            workflow_status(false, false, 3, None, 0, 1, true).text,
            "Listening · 1 sample received"
        );
        assert_eq!(
            workflow_status(false, false, 3, None, 0, 2, true).text,
            "Listening · 2 samples received"
        );
        assert_eq!(
            workflow_status(false, false, 3, Some("Shopify"), 0, 0, true).text,
            "Needs Shopify connected"
        );
        // Never run: listening only with a start.
        assert_eq!(
            workflow_status(false, false, 3, None, 0, 0, true).text,
            "Listening"
        );
        assert_eq!(
            workflow_status(false, false, 3, None, 0, 0, false),
            StatusLabel {
                tone: Tone::Muted,
                text: "Not run yet".to_string()
            }
        );
        // Ran, and the last did not fail: healthy, even with no effect steps.
        for steps in [0, 3] {
            assert_eq!(
                workflow_status(false, false, steps, None, 4, 0, false),
                StatusLabel {
                    tone: Tone::Ok,
                    text: "Healthy".to_string()
                }
            );
        }
        assert_eq!(
            workflow_status(false, false, 0, None, 0, 0, true).text,
            "No steps yet"
        );
    }

    #[test]
    fn grouping_suggestion_triggers_at_20_direct_tables_and_clusters_by_prefix() {
        let mut tables = Vec::new();
        for i in 0..19 {
            tables.push(SpaceTableInfo {
                id: format!("t_{i}"),
                name: format!("orders_item_{i}"),
                table_name: format!("orders_item_{i}"),
                space_id: Some("top".to_string()),
                tags: vec![],
                updated_at: Utc::now(),
                rows: 0,
                size_bytes: 0,
                last_written_at: None,
            });
        }
        assert!(compute_grouping_suggestion("top", "top", &tables, false).is_none());

        tables.push(SpaceTableInfo {
            id: "t_19".to_string(),
            name: "customers_main".to_string(),
            table_name: "customers_main".to_string(),
            space_id: None, // defaults to top space
            tags: vec![],
            updated_at: Utc::now(),
            rows: 0,
            size_bytes: 0,
            last_written_at: None,
        });
        tables.push(SpaceTableInfo {
            id: "t_20".to_string(),
            name: "customer_addresses".to_string(),
            table_name: "customer_addresses".to_string(),
            space_id: Some("top".to_string()),
            tags: vec![],
            updated_at: Utc::now(),
            rows: 0,
            size_bytes: 0,
            last_written_at: None,
        });
        let sug = compute_grouping_suggestion("top", "top", &tables, false).unwrap();
        assert_eq!(sug.direct_count, 21);
        assert_eq!(sug.kind, "tables");
        assert_eq!(sug.groups.len(), 2);
        assert_eq!(sug.groups[0].name, "Orders");
        assert_eq!(sug.groups[0].count, 19);
        assert_eq!(sug.groups[1].name, "Customers");
        assert_eq!(sug.groups[1].count, 2);

        assert!(compute_grouping_suggestion("top", "top", &tables, true).is_none());
    }

    #[test]
    fn timezone_window_me_display_and_workflow_inspection() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-29T14:35:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let (today_start, buckets) = compute_timezone_window("America/New_York", now);
        assert_eq!(buckets.len(), 24);
        assert_eq!(buckets[23].to_rfc3339(), "2026-11-29T14:00:00+00:00");
        assert_eq!(buckets[0].to_rfc3339(), "2026-11-28T15:00:00+00:00");
        // 2026-11-29T00:00:00-05:00 == 2026-11-29T05:00:00Z
        assert_eq!(today_start.to_rfc3339(), "2026-11-29T05:00:00+00:00");

        let mut auth = AuthContext::new(
            "acme".to_string(),
            "u_1".to_string(),
            crate::auth::AuthMethod::Jwt,
        );
        auth.name = Some("Lena Fischer".to_string());
        auth.email = Some("Lena@Acme.com".to_string());
        auth.role = Some(Role::Admin);
        let (name, initials, email, role) = derive_me_display(&auth);
        assert_eq!(name, "Lena Fischer");
        assert_eq!(initials, "LF");
        assert_eq!(email, "lena@acme.com");
        assert_eq!(role, MemberRole::Admin);

        let local_auth = AuthContext::new(
            "acme".to_string(),
            "local".to_string(),
            crate::auth::AuthMethod::Unauthenticated,
        );
        let (local_name, local_initials, local_email, local_role) = derive_me_display(&local_auth);
        assert_eq!(local_name, "Local User");
        assert_eq!(local_initials, "LU");
        assert_eq!(local_email, "local@local.invalid");
        assert_eq!(local_role, MemberRole::Owner);

        let def = serde_json::json!({
            "steps": {
                "s1": { "stepType": "Agent", "connectionId": "conn_1" },
                "s2": {
                    "stepType": "Split",
                    "subgraph": {
                        "steps": {
                            "s3": { "stepType": "Agent", "config": { "connectionId": "conn_2" } }
                        }
                    }
                }
            }
        });
        let inspected = inspect_workflow_full(Some(&def), None);
        assert_eq!(inspected.step_count, 3);
        assert_eq!(inspected.referenced_connections, vec!["conn_1", "conn_2"]);
    }

    #[test]
    fn connection_health_maps_reconnection_pending_and_expiring_to_waiting() {
        let now = Utc::now();
        let rec = connection_health_at("REQUIRES_RECONNECTION", None, now);
        assert_eq!(rec.tone, Tone::Waiting);
        assert_eq!(rec.text, "Needs reconnection");

        let pend = connection_health_at("PENDING_CONFIRMATION", None, now);
        assert_eq!(pend.tone, Tone::Waiting);
        assert_eq!(pend.text, "Not connected yet");

        let exp = connection_health_at("ACTIVE", Some(now + Duration::days(3)), now);
        assert_eq!(exp.tone, Tone::Waiting);
        assert_eq!(exp.text, "Sign-in expires in 3 days");

        let ok = connection_health_at("ACTIVE", Some(now + Duration::days(90)), now);
        assert_eq!(ok.tone, Tone::Ok);
        assert_eq!(ok.text, "Healthy");
    }

    #[test]
    fn format_table_size_and_connection_display_name() {
        assert_eq!(format_table_size(0, 0), "0 rows · 0 KB");
        assert_eq!(format_table_size(1, 512), "1 row · 1 KB");
        assert_eq!(format_table_size(5, 2048), "5 rows · 2 KB");
        assert_eq!(format_table_size(10, 3 * 1024 * 1024), "10 rows · 3.0 MB");
        assert_eq!(format_connection_display_name("stripe"), "Stripe");
        assert_eq!(
            format_connection_display_name("google-sheets"),
            "Google Sheets"
        );
    }

    #[test]
    fn inspect_workflow_full_extracts_object_model_reads_writes_and_handoffs_from_json_and_lisp() {
        let json_def = serde_json::json!({
            "steps": {
                "read_step": {
                    "stepType": "Agent",
                    "name": "Load orders",
                    "agentId": "object-model",
                    "capabilityId": "query-instances",
                    "config": { "schema": "orders" }
                },
                "write_step": {
                    "stepType": "Agent",
                    "name": "Save invoice",
                    "agentId": "object-model",
                    "capabilityId": "create-instance",
                    "config": { "schema_name": "invoices" }
                },
                "handoff": {
                    "stepType": "SubWorkflow",
                    "name": "Notify",
                    "workflowId": "wf_notify"
                }
            }
        });
        let inspected = inspect_workflow_full(Some(&json_def), None);
        assert_eq!(inspected.reads, vec!["orders"]);
        assert_eq!(inspected.writes, vec!["invoices"]);
        assert_eq!(inspected.hands_work_to, vec!["wf_notify"]);
        assert_eq!(inspected.steps.len(), 3);

        let lisp = r#"
            (ns test.orders
              (:require [runtara.core :as wf]
                        [object-model :as om]
                        [workflow.wf_followup :as followup]))

            (def config {:name "Orders Flow"})

            (defn run [data]
              (let [c (om/get-instance {:schema "customers"})
                    _ (om/upsert-instance {:schemaName "ledger"})]
                (followup/run {:id (:id c)})))
        "#;
        let lisp_inspected = inspect_workflow_full(None, Some(lisp));
        assert_eq!(lisp_inspected.reads, vec!["customers"]);
        assert_eq!(lisp_inspected.writes, vec!["ledger"]);
        assert_eq!(lisp_inspected.hands_work_to, vec!["wf_followup"]);
        assert!(!lisp_inspected.steps.is_empty());
    }

    #[tokio::test]
    async fn apply_grouping_cleans_up_auto_created_dimension_and_spaces_on_assign_failure() {
        use std::sync::Mutex;

        struct MockGroupingStore {
            dims: Mutex<Vec<DimensionRow>>,
            spaces: Mutex<Vec<SpaceRowRecord>>,
        }

        impl GroupingStore for MockGroupingStore {
            fn load_tree<'a>(
                &'a self,
                _tenant_id: &'a str,
            ) -> BoxFuture<'a, Result<SpaceTree, SpaceError>> {
                Box::pin(async move {
                    let spaces = self.spaces.lock().unwrap().clone();
                    let dims = self.dims.lock().unwrap().clone();
                    SpaceTree::from_records(&spaces, &dims)
                })
            }

            fn commit_grouping_records<'a>(
                &'a self,
                created_dim: Option<&'a DimensionRow>,
                spaces: &'a [SpaceRowRecord],
            ) -> BoxFuture<'a, Result<(), SpaceError>> {
                let created_dim = created_dim.cloned();
                let spaces = spaces.to_vec();
                Box::pin(async move {
                    if let Some(dim) = created_dim {
                        self.dims.lock().unwrap().push(dim);
                    }
                    self.spaces.lock().unwrap().extend(spaces);
                    Ok(())
                })
            }

            fn rollback_grouping_records<'a>(
                &'a self,
                _tenant_id: &'a str,
                created_space_ids: &'a [String],
                created_dim_id: Option<&'a str>,
            ) -> BoxFuture<'a, ()> {
                let created_space_ids = created_space_ids.to_vec();
                let created_dim_id = created_dim_id.map(str::to_owned);
                Box::pin(async move {
                    self.spaces
                        .lock()
                        .unwrap()
                        .retain(|s| !created_space_ids.contains(&s.id));
                    if let Some(dim_id) = created_dim_id {
                        self.dims.lock().unwrap().retain(|d| d.id != dim_id);
                    }
                })
            }

            fn dismiss_grouping<'a>(
                &'a self,
                _tenant_id: &'a str,
                _space_id: &'a str,
            ) -> BoxFuture<'a, Result<(), SpaceError>> {
                Box::pin(async { Ok(()) })
            }
        }

        let store = MockGroupingStore {
            dims: Mutex::new(vec![]),
            spaces: Mutex::new(vec![mk_space("top", "Acme", None, None)]),
        };
        let engine = crate::engine::without_runtime();
        let err = apply_grouping_with_store(
            &store,
            "acme",
            engine.as_ref(),
            "top",
            ApplyGroupingRequest {
                groups: vec![ApplyGroupingGroupRequest {
                    name: "Invoices".to_string(),
                    table_ids: vec!["tbl_missing".to_string()],
                }],
            },
        )
        .await
        .expect_err("without_runtime assign_tables_space must fail");

        assert!(matches!(err, SpaceError::Internal(_)));
        assert!(
            store.dims.lock().unwrap().is_empty(),
            "auto-created dimension must be deleted in compensating cleanup"
        );
        let remaining_spaces = store.spaces.lock().unwrap();
        assert_eq!(remaining_spaces.len(), 1);
        assert_eq!(remaining_spaces[0].id, "top");
    }

    #[test]
    fn inspect_workflow_full_extracts_canonical_execution_graph_input_mapping() {
        use runtara_dsl::{
            AgentStep, ExecutionGraph, ExecutionPlanEdge, ImmediateValue, MappingValue, Step,
        };

        let mut graph = ExecutionGraph {
            name: Some("Canonical OBM".to_string()),
            entry_point: "read_orders".to_string(),
            ..Default::default()
        };

        graph.steps.insert(
            "read_orders".to_string(),
            Step::Agent(AgentStep {
                id: "read_orders".to_string(),
                name: Some("Read Orders".to_string()),
                agent_id: "object_model".to_string(),
                capability_id: "query-instances".to_string(),
                connection_id: Some("conn_obm".to_string()),
                connection_ref: None,
                input_mapping: Some(HashMap::from([(
                    "schema_name".to_string(),
                    MappingValue::Immediate(ImmediateValue {
                        value: serde_json::json!("orders"),
                    }),
                )])),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        graph.steps.insert(
            "write_invoices".to_string(),
            Step::Agent(AgentStep {
                id: "write_invoices".to_string(),
                name: Some("Write Invoices".to_string()),
                agent_id: "object-model".to_string(),
                capability_id: "create-instance".to_string(),
                connection_id: Some("conn_obm".to_string()),
                connection_ref: None,
                input_mapping: Some(HashMap::from([(
                    "schema_name".to_string(),
                    MappingValue::Immediate(ImmediateValue {
                        value: serde_json::json!("invoices"),
                    }),
                )])),
                max_retries: None,
                retry_delay: None,
                timeout: None,
                breakpoint: None,
                durable: None,
            }),
        );
        graph.execution_plan.push(ExecutionPlanEdge {
            from_step: "read_orders".to_string(),
            to_step: "write_invoices".to_string(),
            condition: None,
            label: None,
            priority: None,
        });

        let json_def = serde_json::to_value(&graph).unwrap();
        assert!(json_def["steps"]["read_orders"].get("config").is_none());

        let inspected = inspect_workflow_full(Some(&json_def), None);
        assert_eq!(inspected.step_count, 2);
        assert_eq!(inspected.steps.len(), 2);
        assert_eq!(inspected.reads, vec!["orders"]);
        assert_eq!(inspected.writes, vec!["invoices"]);
        assert_eq!(inspected.referenced_connections, vec!["conn_obm"]);
    }

    #[test]
    fn connection_summary_formats_app_display_name_and_custom_fallback() {
        let tree = SpaceTree::from_records(&[mk_space("top", "Acme", None, None)], &[]).unwrap();
        let data = TelemetryContext {
            tree,
            workflows: vec![],
            workflow_by_id: HashMap::new(),
            connections: vec![],
            tables: vec![],
            telemetry: Default::default(),
            member_names: HashMap::new(),
        };
        let scope = Scope {
            space_id: "top".to_string(),
            cut: None,
        };

        let stripe_conn = ConnectionContext {
            info: SpaceConnectionInfo {
                id: "c_stripe".to_string(),
                title: "Stripe Prod".to_string(),
                integration_id: Some("stripe_api_key".to_string()),
                status: "ACTIVE".to_string(),
                space_id: Some("top".to_string()),
                tags: vec![],
                valid_until: None,
            },
            effective_space_id: "top".to_string(),
            tags: vec![],
        };
        let custom_conn = ConnectionContext {
            info: SpaceConnectionInfo {
                id: "c_custom".to_string(),
                title: "Custom App".to_string(),
                integration_id: None,
                status: "PENDING_CONFIRMATION".to_string(),
                space_id: Some("top".to_string()),
                tags: vec![],
                valid_until: None,
            },
            effective_space_id: "top".to_string(),
            tags: vec![],
        };

        let stripe_summary = build_connection_summary(&data, &stripe_conn, &scope);
        assert_eq!(stripe_summary.app, "Stripe");
        let custom_summary = build_connection_summary(&data, &custom_conn, &scope);
        assert_eq!(custom_summary.app, "Custom");
    }

    #[test]
    fn table_summary_respects_cut_in_used_by_and_workflow_overview_attention_is_array() {
        let dims = vec![
            mk_dim("d_fn", "function", "team", 0),
            mk_dim("d_reg", "region", "region", 1),
        ];
        let spaces = vec![
            mk_space("top", "Acme", None, None),
            mk_space("s_sales", "Sales", Some("top"), Some("d_fn")),
            mk_space("s_eu", "EU", Some("top"), Some("d_reg")),
            mk_space("s_us", "US", Some("top"), Some("d_reg")),
        ];
        let tree = SpaceTree::from_records(&spaces, &dims).unwrap();
        let now = Utc::now();

        let wf_eu = WorkflowContext {
            record: WorkflowRecord {
                workflow_id: "wf_eu".to_string(),
                name: "EU Orders".to_string(),
                space_id: Some("s_sales".to_string()),
                tags: vec!["s_eu".to_string()],
                created_by: None,
                created_at: now,
                updated_at: now,
                definition: None,
                lisp_source: None,
                version: 1,
            },
            effective_space_id: "s_sales".to_string(),
            tags: vec!["s_eu".to_string()],
            step_count: 1,
            steps: vec![],
            referenced_connections: vec![],
            reads_tables: vec!["orders".to_string()],
            writes_tables: vec![],
            hands_work_to: vec![],
            embed_steps: HashMap::new(),
            app_triggers: vec![],
            needs_connection: None,
            start: None,
            samples_received: 0,
        };
        let wf_us = WorkflowContext {
            record: WorkflowRecord {
                workflow_id: "wf_us".to_string(),
                name: "US Orders".to_string(),
                space_id: Some("s_sales".to_string()),
                tags: vec!["s_us".to_string()],
                created_by: None,
                created_at: now,
                updated_at: now,
                definition: None,
                lisp_source: None,
                version: 1,
            },
            effective_space_id: "s_sales".to_string(),
            tags: vec!["s_us".to_string()],
            step_count: 1,
            steps: vec![],
            referenced_connections: vec![],
            reads_tables: vec!["orders".to_string()],
            writes_tables: vec![],
            hands_work_to: vec![],
            embed_steps: HashMap::new(),
            app_triggers: vec![],
            needs_connection: None,
            start: None,
            samples_received: 0,
        };
        let table = TableContext {
            info: SpaceTableInfo {
                id: "tbl_orders".to_string(),
                name: "orders".to_string(),
                table_name: "orders".to_string(),
                space_id: Some("s_sales".to_string()),
                tags: vec!["s_eu".to_string(), "s_us".to_string()],
                updated_at: now,
                rows: 42,
                size_bytes: 2048,
                last_written_at: None,
            },
            effective_space_id: "s_sales".to_string(),
            tags: vec!["s_eu".to_string(), "s_us".to_string()],
        };

        let data = TelemetryContext {
            tree,
            workflows: vec![wf_eu, wf_us],
            workflow_by_id: HashMap::from([("wf_eu".to_string(), 0), ("wf_us".to_string(), 1)]),
            connections: vec![],
            tables: vec![table],
            telemetry: Default::default(),
            member_names: HashMap::new(),
        };

        let cut_scope = Scope {
            space_id: "s_sales".to_string(),
            cut: Some("s_eu".to_string()),
        };
        let cut_summary = build_table_summary(&data, &data.tables[0], &cut_scope);
        assert_eq!(cut_summary.used_by, 1);

        let full_scope = Scope {
            space_id: "s_sales".to_string(),
            cut: None,
        };
        let full_summary = build_table_summary(&data, &data.tables[0], &full_scope);
        assert_eq!(full_summary.used_by, 2);

        let wf_summary = build_workflow_summary(&data, &data.workflows[0], "top");
        let ov = WorkflowOverviewData {
            workflow: wf_summary,
            version: 1,
            steps: vec![],
            attention: vec![],
            connections: vec![],
            reads: vec![],
            writes: vec![],
            hands_work_to: None,
            started_from: vec![],
        };
        let json_ov = serde_json::to_value(&ov).unwrap();
        assert!(json_ov["attention"].is_array());
    }

    #[test]
    fn ordered_workflow_steps_traverses_true_branch_before_false_and_hashes_set_state() {
        // Put "false" and "onError" BEFORE "true" in executionPlan to verify canonical
        // `ExecutionPlanEdge.label` ranking: true (0) < normal (1) < false (2) < onError (3).
        let graph = serde_json::json!({
            "entryPoint": "entry",
            "steps": {
                "alt_finish": { "stepType": "Finish", "name": "Alt Finish" },
                "alt_log": { "stepType": "Log", "name": "Alt Log" },
                "decide": { "stepType": "Conditional", "name": "Decide" },
                "entry": { "stepType": "SetState", "name": "Set Flag" },
                "err_finish": { "stepType": "Finish", "name": "Error Finish" },
                "main_finish": { "stepType": "Finish", "name": "Main Finish" }
            },
            "executionPlan": [
                { "fromStep": "entry", "toStep": "decide" },
                { "fromStep": "decide", "toStep": "err_finish", "label": "onError" },
                { "fromStep": "decide", "toStep": "alt_log", "label": "false" },
                { "fromStep": "decide", "toStep": "main_finish", "label": "true" },
                { "fromStep": "alt_log", "toStep": "alt_finish" }
            ]
        });
        let steps = ordered_workflow_steps(Some(&graph), None);
        let ids: Vec<&str> = steps.iter().map(|s| s.step_id.as_str()).collect();
        let nums: Vec<i32> = steps.iter().map(|s| s.number).collect();
        assert_eq!(
            ids,
            vec![
                "entry",
                "decide",
                "main_finish",
                "alt_log",
                "alt_finish",
                "err_finish"
            ]
        );
        assert_eq!(nums, vec![1, 2, 3, 4, 5, 6]);

        let op_ids = set_state_operation_ids("wf_1", "entry", &[]);
        assert_eq!(op_ids[0].len(), 64);
        assert_eq!(op_ids[1].len(), 64);
        assert_ne!(op_ids[0], op_ids[1]);
    }

    /// A step's state key holds the graph it is in, as the stdlib's does
    /// (`_manifest_graph_path`): an `onWait` handler's state write is told apart from the
    /// main graph's, and a retry from it clears the right one.
    #[test]
    fn a_state_write_is_keyed_by_the_graph_it_is_in() {
        use sha2::{Digest, Sha256};
        let src = r#"(ns t.scope (:require [runtara.core :as wf] [http :as http]))
(def config {:name "Scope" :state {:k {:type :string}}})
(defn run [data]
  (let [d (wf/wait-for-signal {}
                              {:id "approve"
                               :on-wait (fn [sig] (wf/set-state {:k "waiting"} {:id "mark"}))})
        r (mapv (fn [x] (wf/set-state {:k x} {:id "each"})) (:items data))]
    [d r]))"#;
        let steps = ordered_workflow_steps(None, Some(src));
        let step = |id: &str| steps.iter().find(|s| s.step_id == id).expect(id).clone();
        let mark = step("mark");
        let on_wait = vec![("waitForSignal.onWait".to_string(), "approve".to_string())];
        assert_eq!(mark.graph_scope, on_wait);
        assert!(mark.loop_path.is_empty());
        let each = step("each");
        assert_eq!(
            each.graph_scope,
            vec![("split.subgraph".to_string(), "r".to_string())]
        );

        let hash = |key: Value| {
            let digest = Sha256::digest(format!("runtara:v2:{key}").as_bytes());
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let ids = set_state_operation_ids("wf", "mark", &mark.graph_scope);
        assert_eq!(
            ids[1],
            hash(serde_json::json!([
                "state",
                "wf",
                [],
                [],
                [[["waitForSignal.onWait", "approve"]], "mark"]
            ]))
        );
        assert_ne!(ids, set_state_operation_ids("wf", "mark", &[]));
    }

    #[test]
    fn ordered_workflow_steps_traverses_subgraphs_and_switch_routes() {
        let graph = serde_json::json!({
            "entryPoint": "loop",
            "steps": {
                "loop": {
                    "stepType": "While",
                    "name": "Loop",
                    "subgraph": {
                        "entryPoint": "inner_set",
                        "steps": {
                            "inner_set": { "stepType": "SetState", "name": "Inner Set" },
                            "inner_done": { "stepType": "Finish", "name": "Inner Done" }
                        },
                        "executionPlan": [
                            { "fromStep": "inner_set", "toStep": "inner_done" }
                        ]
                    }
                },
                "route": {
                    "stepType": "Switch",
                    "name": "Route",
                    "config": {
                        "value": { "valueType": "reference", "value": "data.tier" },
                        "cases": [
                            { "matchType": "exact", "match": "vip", "output": {}, "route": "vip" },
                            { "matchType": "exact", "match": "std", "output": {}, "route": "standard" }
                        ]
                    }
                },
                "vip_split": {
                    "stepType": "Split",
                    "name": "VIP Split",
                    "subgraph": {
                        "entryPoint": "vip_call",
                        "steps": {
                            "vip_call": { "stepType": "Agent", "name": "VIP Call", "agentId": "http" }
                        },
                        "executionPlan": []
                    }
                },
                "std_finish": { "stepType": "Finish", "name": "Standard Finish" },
                "def_finish": { "stepType": "Finish", "name": "Default Finish" }
            },
            "executionPlan": [
                { "fromStep": "loop", "toStep": "route" },
                { "fromStep": "route", "toStep": "def_finish", "label": "default" },
                { "fromStep": "route", "toStep": "std_finish", "label": "standard" },
                { "fromStep": "route", "toStep": "vip_split", "label": "vip" }
            ]
        });
        let steps = ordered_workflow_steps(Some(&graph), None);
        let ids: Vec<&str> = steps.iter().map(|s| s.step_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "loop",
                "inner_set",
                "inner_done",
                "route",
                "vip_split",
                "vip_call",
                "std_finish",
                "def_finish"
            ]
        );
        let inner_set = &steps[1];
        assert_eq!(inner_set.root_step_id, "loop");
        assert_eq!(
            inner_set.loop_path,
            vec![("While".to_string(), "loop".to_string())]
        );
        let loop_op = set_state_operation_id_for_loop(
            "wf_1",
            &inner_set.step_id,
            &inner_set.loop_path,
            &inner_set.graph_scope,
            &[2],
        )
        .expect("looped op id");
        assert_eq!(loop_op.len(), 64);
    }

    #[test]
    fn ordered_workflow_steps_topological_diamond_switch_parallel_and_cycle() {
        // 1. Classic diamond DAG: cond -> {true: main_step, false: alt_step} -> join_step -> finish
        // Put false branch first in executionPlan to prove edge-label ordering + Kahn topological sort.
        let diamond = serde_json::json!({
            "entryPoint": "cond",
            "steps": {
                "cond": { "stepType": "Conditional", "name": "Branch" },
                "main_step": { "stepType": "Agent", "name": "Main", "agentId": "http" },
                "alt_step": { "stepType": "Agent", "name": "Alt", "agentId": "http" },
                "join_step": { "stepType": "Log", "name": "Join" },
                "finish": { "stepType": "Finish", "name": "Done" }
            },
            "executionPlan": [
                { "fromStep": "cond", "toStep": "alt_step", "label": "false" },
                { "fromStep": "cond", "toStep": "main_step", "label": "true" },
                { "fromStep": "main_step", "toStep": "join_step" },
                { "fromStep": "alt_step", "toStep": "join_step" },
                { "fromStep": "join_step", "toStep": "finish" }
            ]
        });
        let steps = ordered_workflow_steps(Some(&diamond), None);
        let numbered: Vec<(&str, i32)> = steps
            .iter()
            .map(|s| (s.step_id.as_str(), s.number))
            .collect();
        assert_eq!(
            numbered,
            vec![
                ("cond", 1),
                ("main_step", 2),
                ("alt_step", 3),
                ("join_step", 4),
                ("finish", 5),
            ]
        );

        let (_, targets_from_2) = reachable_retry_steps(Some(&diamond), &steps, 2);
        assert_eq!(targets_from_2, vec!["finish", "join_step", "main_step"]);

        let (_, targets_from_3) = reachable_retry_steps(Some(&diamond), &steps, 3);
        assert_eq!(targets_from_3, vec!["alt_step", "finish", "join_step"]);

        let (_, targets_from_4) = reachable_retry_steps(Some(&diamond), &steps, 4);
        assert_eq!(targets_from_4, vec!["finish", "join_step"]);

        // 2. Switch fanout-merge with Split subgraph inside first route + Parallel fanout-merge
        let switch_and_parallel = serde_json::json!({
            "entryPoint": "sw",
            "steps": {
                "sw": {
                    "stepType": "Switch",
                    "config": {
                        "value": { "valueType": "reference", "value": "data.tier" },
                        "cases": [
                            { "matchType": "exact", "match": "vip", "output": {}, "route": "vip" },
                            { "matchType": "exact", "match": "std", "output": {}, "route": "std" }
                        ]
                    }
                },
                "vip_split": {
                    "stepType": "Split",
                    "subgraph": {
                        "entryPoint": "vip_sub",
                        "steps": {
                            "vip_sub": { "stepType": "Agent", "agentId": "http" }
                        },
                        "executionPlan": []
                    }
                },
                "std_step": { "stepType": "Log" },
                "def_step": { "stepType": "Log" },
                "sw_join": { "stepType": "Log" },
                "par_a": { "stepType": "Log" },
                "par_a2": { "stepType": "Log" },
                "par_b": { "stepType": "Log" },
                "par_merge": { "stepType": "Finish" }
            },
            "executionPlan": [
                { "fromStep": "sw", "toStep": "def_step", "label": "default" },
                { "fromStep": "sw", "toStep": "std_step", "label": "std" },
                { "fromStep": "sw", "toStep": "vip_split", "label": "vip" },
                { "fromStep": "vip_split", "toStep": "sw_join" },
                { "fromStep": "std_step", "toStep": "sw_join" },
                { "fromStep": "def_step", "toStep": "sw_join" },
                { "fromStep": "sw_join", "toStep": "par_a" },
                { "fromStep": "sw_join", "toStep": "par_b" },
                { "fromStep": "par_a", "toStep": "par_a2" },
                { "fromStep": "par_a2", "toStep": "par_merge" },
                { "fromStep": "par_b", "toStep": "par_merge" }
            ]
        });
        let sw_steps = ordered_workflow_steps(Some(&switch_and_parallel), None);
        let sw_ids: Vec<&str> = sw_steps.iter().map(|s| s.step_id.as_str()).collect();
        assert_eq!(
            sw_ids,
            vec![
                "sw",
                "vip_split",
                "vip_sub",
                "std_step",
                "def_step",
                "sw_join",
                "par_a",
                "par_a2",
                "par_b",
                "par_merge",
            ]
        );

        // 3. Cycle back-edge breaking completes deterministically without dropping steps.
        let cyclic = serde_json::json!({
            "entryPoint": "a",
            "steps": {
                "a": { "stepType": "Log" },
                "b": { "stepType": "Log" },
                "c": { "stepType": "Finish" }
            },
            "executionPlan": [
                { "fromStep": "a", "toStep": "b" },
                { "fromStep": "b", "toStep": "a" },
                { "fromStep": "b", "toStep": "c" }
            ]
        });
        let cyc_steps = ordered_workflow_steps(Some(&cyclic), None);
        let cyc_ids: Vec<&str> = cyc_steps.iter().map(|s| s.step_id.as_str()).collect();
        assert_eq!(cyc_ids, vec!["a", "b", "c"]);
    }

    #[test]
    fn compute_rollup_counts_cross_space_embed_workflow_handoffs() {
        let dims = vec![mk_dim("d_fn", "function", "team", 0)];
        let spaces = vec![
            mk_space("top", "Acme", None, None),
            mk_space("sp_a", "Sales", Some("top"), Some("d_fn")),
            mk_space("sp_b", "Finance", Some("top"), Some("d_fn")),
        ];
        let tree = SpaceTree::from_records(&spaces, &dims).unwrap();
        let now = Utc::now();

        let parent_def = serde_json::json!({
            "entryPoint": "handoff",
            "steps": {
                "handoff": {
                    "id": "handoff",
                    "stepType": "EmbedWorkflow",
                    "childWorkflowId": "wf_child"
                },
                "done": { "id": "done", "stepType": "Finish" }
            },
            "executionPlan": [{ "fromStep": "handoff", "toStep": "done" }]
        });
        let inspected_parent = inspect_workflow_full(Some(&parent_def), None);
        assert_eq!(
            inspected_parent
                .embed_steps
                .get("handoff")
                .map(String::as_str),
            Some("wf_child")
        );

        let wf_parent = WorkflowContext {
            record: WorkflowRecord {
                workflow_id: "wf_parent".to_string(),
                name: "Parent Flow".to_string(),
                space_id: Some("sp_a".to_string()),
                tags: vec![],
                created_by: None,
                created_at: now,
                updated_at: now,
                definition: Some(parent_def),
                lisp_source: None,
                version: 1,
            },
            effective_space_id: "sp_a".to_string(),
            tags: vec![],
            step_count: inspected_parent.step_count,
            steps: inspected_parent.steps,
            referenced_connections: vec![],
            reads_tables: vec![],
            writes_tables: vec![],
            hands_work_to: inspected_parent.hands_work_to,
            embed_steps: inspected_parent.embed_steps,
            app_triggers: vec![],
            needs_connection: None,
            start: None,
            samples_received: 0,
        };
        let wf_child = WorkflowContext {
            record: WorkflowRecord {
                workflow_id: "wf_child".to_string(),
                name: "Child Flow".to_string(),
                space_id: Some("sp_b".to_string()),
                tags: vec![],
                created_by: None,
                created_at: now,
                updated_at: now,
                definition: None,
                lisp_source: None,
                version: 1,
            },
            effective_space_id: "sp_b".to_string(),
            tags: vec![],
            step_count: 1,
            steps: vec![],
            referenced_connections: vec![],
            reads_tables: vec![],
            writes_tables: vec![],
            hands_work_to: vec![],
            embed_steps: HashMap::new(),
            app_triggers: vec![],
            needs_connection: None,
            start: None,
            samples_received: 0,
        };

        let mut telemetry = runtara_environment::operations::SpaceRuntimeTelemetry::default();
        telemetry.embed_step_runs_today.push(
            runtara_environment::operations::RuntimeEmbedStepCount {
                workflow_id: "wf_parent".to_string(),
                step_id: "handoff".to_string(),
                count_today: 2,
            },
        );

        let data = TelemetryContext {
            tree,
            workflows: vec![wf_parent, wf_child],
            workflow_by_id: HashMap::from([
                ("wf_parent".to_string(), 0),
                ("wf_child".to_string(), 1),
            ]),
            connections: vec![],
            tables: vec![],
            telemetry,
            member_names: HashMap::new(),
        };

        let rollup = compute_rollup_for_scope(
            &data,
            &Scope {
                space_id: "sp_a".to_string(),
                cut: None,
            },
            None,
        );
        assert_eq!(rollup.handoffs_today, 2);
        assert_eq!(rollup.hands_work_to.len(), 1);
        assert_eq!(rollup.hands_work_to[0].to_space_id, "sp_b");
        assert_eq!(rollup.hands_work_to[0].workflow_id, "wf_child");
        assert_eq!(rollup.hands_work_to[0].count_today, 2);
    }

    #[test]
    fn reachable_retry_steps_and_targets_disambiguate_duplicate_step_ids() {
        let graph = serde_json::json!({
            "entryPoint": "dup",
            "steps": {
                "dup": { "stepType": "SetState", "name": "Root Dup" },
                "split_1": {
                    "stepType": "Split",
                    "name": "Split 1",
                    "subgraph": {
                        "entryPoint": "dup",
                        "steps": {
                            "dup": { "stepType": "SetState", "name": "Sub Dup" }
                        },
                        "executionPlan": []
                    }
                }
            },
            "executionPlan": [
                { "fromStep": "dup", "toStep": "split_1" }
            ]
        });

        let ordered = ordered_workflow_steps(Some(&graph), None);
        assert_eq!(ordered.len(), 3);
        assert_eq!(ordered[0].step_id, "dup");
        assert!(ordered[0].loop_path.is_empty());
        assert_eq!(ordered[1].step_id, "split_1");
        assert_eq!(ordered[2].step_id, "dup");
        assert_eq!(
            ordered[2].loop_path,
            vec![("Split".to_string(), "split_1".to_string())]
        );

        let (targets_from_2, _) = reachable_retry_steps(Some(&graph), &ordered, 2);
        let scopes = retry_step_targets(&targets_from_2);
        assert_eq!(scopes.len(), 2);
        assert!(
            scopes
                .iter()
                .any(|t| t.step_id == "split_1" && t.loop_path.is_empty())
        );
        assert!(
            scopes
                .iter()
                .any(|t| t.step_id == "dup" && !t.loop_path.is_empty())
        );
        assert!(
            !scopes
                .iter()
                .any(|t| t.step_id == "dup" && t.loop_path.is_empty())
        );

        // Also when Split precedes a root step sharing the same id, retrying from the
        // later root step must NOT pull in the earlier Split's substep.
        let graph2 = serde_json::json!({
            "entryPoint": "split_0",
            "steps": {
                "split_0": {
                    "stepType": "Split",
                    "name": "Split 0",
                    "subgraph": {
                        "entryPoint": "dup",
                        "steps": {
                            "dup": { "stepType": "SetState", "name": "Sub Dup" }
                        },
                        "executionPlan": []
                    }
                },
                "dup": { "stepType": "SetState", "name": "Later Root Dup" }
            },
            "executionPlan": [
                { "fromStep": "split_0", "toStep": "dup" }
            ]
        });
        let ordered2 = ordered_workflow_steps(Some(&graph2), None);
        let later_root_num = ordered2
            .iter()
            .find(|s| s.step_id == "dup" && s.loop_path.is_empty())
            .unwrap()
            .number;
        let (targets_from_root, _) =
            reachable_retry_steps(Some(&graph2), &ordered2, later_root_num);
        let scopes2 = retry_step_targets(&targets_from_root);
        assert_eq!(scopes2.len(), 1);
        assert_eq!(scopes2[0].step_id, "dup");
        assert!(scopes2[0].loop_path.is_empty());
    }

    #[test]
    fn ordered_workflow_steps_emits_lisp_split_and_while_containers_with_loop_paths() {
        let src = r#"
(ns wf.loop-probe
  (:require [runtara.core :as wf]))

(defn run [data]
  (do
    ^{:id "my_split" :name "My Split"} (map-indexed (fn [idx item] ^{:id "inner_while" :name "Inner While"} (loop [prev nil i 0] (if (and (< i 10) (< i 2)) (recur (wf/set-state {:k item :i i} {:id "inner_set" :name "Inner Set"}) (inc i)) prev))) (:items data))
    ^{:name "Auto While"} (loop [prev nil i 0] (if (and (< i 10) (< i 1)) (recur (wf/set-state {:done true} {:name "Auto Set"}) (inc i)) prev))))
"#;
        let parsed = runtara_lisp::parse_workflow(src).expect("valid lisp");
        let tmp = tempfile::tempdir().expect("tempdir");
        let compiled = runtara_workflows::direct_wasm::compile_direct_lisp_workflow(
            runtara_workflows::direct_wasm::DirectLispCompilationInput {
                workflow_id: "wf-lisp-loops".to_string(),
                version: 1,
                source_checksum: Some("test-checksum".to_string()),
                workflow: parsed,
                child_workflows: vec![],
                agent_id_map: HashMap::new(),
                output_dir: tmp.path().to_path_buf(),
                track_events: true,
                agent_catalog: None,
                agent_slug: None,
            },
            runtara_workflows::direct_wasm::WorkflowRole::Root,
            true,
        )
        .expect("compile_direct_lisp_workflow");
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(&compiled.manifest_path).expect("read manifest.json"),
        )
        .expect("parse manifest.json");

        let ordered = ordered_workflow_steps(None, Some(src));
        // Each loop's body is an `if`: continue with `recur`, or end. Its condition is a step.
        let shape: Vec<(&str, &str, &str)> = ordered
            .iter()
            .map(|s| {
                (
                    s.step_id.as_str(),
                    s.step_type.as_str(),
                    s.root_step_id.as_str(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                ("my_split", "Split", "my_split"),
                ("inner_while", "While", "my_split"),
                ("cond_1", "Conditional", "my_split"),
                ("inner_set", "SetState", "my_split"),
                ("while_1", "While", "while_1"),
                ("cond_1", "Conditional", "while_1"),
                ("set_state_2", "SetState", "while_1"),
            ],
            "{ordered:?}"
        );
        assert_eq!(ordered[0].step_name, "My Split");
        assert!(ordered[0].loop_path.is_empty());
        assert_eq!(ordered[1].step_name, "Inner While");
        assert_eq!(
            ordered[1].loop_path,
            vec![("Split".to_string(), "my_split".to_string())]
        );
        assert_eq!(ordered[3].step_name, "Inner Set");
        assert_eq!(
            ordered[3].loop_path,
            vec![
                ("Split".to_string(), "my_split".to_string()),
                ("While".to_string(), "inner_while".to_string()),
            ]
        );
        assert_eq!(ordered[4].step_name, "Auto While");
        assert!(ordered[4].loop_path.is_empty());
        assert_eq!(ordered[6].step_name, "Auto Set");
        assert_eq!(
            ordered[6].loop_path,
            vec![("While".to_string(), "while_1".to_string())]
        );

        // Verify parity against the compiler's own manifest graph & nested subgraphs.
        let manifest_steps = manifest
            .pointer("/graph/steps")
            .and_then(Value::as_array)
            .expect("manifest.graph.steps");
        let root_split = manifest_steps
            .iter()
            .find(|s| s["id"] == "my_split")
            .expect("manifest has my_split");
        assert_eq!(root_split["stepType"], "Split");
        let split_sub_steps = root_split
            .pointer("/nestedGraphs/0/graph/steps")
            .and_then(Value::as_array)
            .expect("split nested steps");
        let inner_while = split_sub_steps
            .iter()
            .find(|s| s["id"] == "inner_while")
            .expect("split subgraph has inner_while");
        assert_eq!(inner_while["stepType"], "While");
        let while_sub_steps = inner_while
            .pointer("/nestedGraphs/0/graph/steps")
            .and_then(Value::as_array)
            .expect("while nested steps");
        assert!(while_sub_steps.iter().any(|s| s["id"] == "inner_set"));

        let auto_while = manifest_steps
            .iter()
            .find(|s| s["id"] == "while_1")
            .expect("manifest has auto while_1");
        assert_eq!(auto_while["stepType"], "While");
        let auto_while_steps = auto_while
            .pointer("/nestedGraphs/0/graph/steps")
            .and_then(Value::as_array)
            .expect("auto while nested steps");
        assert!(auto_while_steps.iter().any(|s| s["id"] == "set_state_2"));
    }

    #[test]
    fn ordered_workflow_steps_aligns_let_bound_if_with_lisp_lower() {
        let src = r#"
(ns wf.let-if-probe
  (:require [runtara.core :as wf]))

(defn run [data]
  (let [decision (if (:ok data)
                   (wf/set-state {:branch "then"})
                   (wf/set-state {:branch "else"}))]
    (wf/log :info (str decision))))
"#;
        let parsed = runtara_lisp::parse_workflow(src).expect("valid lisp");
        let tmp = tempfile::tempdir().expect("tempdir");
        let compiled = runtara_workflows::direct_wasm::compile_direct_lisp_workflow(
            runtara_workflows::direct_wasm::DirectLispCompilationInput {
                workflow_id: "wf-let-if".to_string(),
                version: 1,
                source_checksum: Some("test-checksum".to_string()),
                workflow: parsed,
                child_workflows: vec![],
                agent_id_map: HashMap::new(),
                output_dir: tmp.path().to_path_buf(),
                track_events: true,
                agent_catalog: None,
                agent_slug: None,
            },
            runtara_workflows::direct_wasm::WorkflowRole::Root,
            true,
        )
        .expect("compile_direct_lisp_workflow");
        let manifest: Value = serde_json::from_str(
            &std::fs::read_to_string(&compiled.manifest_path).expect("read manifest.json"),
        )
        .expect("parse manifest.json");
        let manifest_steps = manifest
            .pointer("/graph/steps")
            .and_then(Value::as_array)
            .expect("manifest.graph.steps");

        let ordered = ordered_workflow_steps(None, Some(src));
        let step_ids: Vec<&str> = ordered.iter().map(|s| s.step_id.as_str()).collect();
        assert_eq!(step_ids, ["cond_1", "set_state_2", "set_state_3", "log_4"]);
        assert_eq!(ordered[0].step_type, "Conditional");

        for expected_id in step_ids {
            assert!(
                manifest_steps.iter().any(|s| s["id"] == expected_id),
                "manifest steps missing {expected_id}: {manifest_steps:?}"
            );
        }
        assert!(
            manifest_steps
                .iter()
                .any(|s| s["id"] == "decision" && s["stepType"] == "BindExpr"),
            "manifest should reserve `decision` as BindExpr: {manifest_steps:?}"
        );
    }

    fn compile_manifest_for_test(src: &str, workflow_id: &str) -> Value {
        let parsed = runtara_lisp::parse_workflow(src).expect("valid lisp");
        let tmp = tempfile::tempdir().expect("tempdir");
        let compiled = runtara_workflows::direct_wasm::compile_direct_lisp_workflow(
            runtara_workflows::direct_wasm::DirectLispCompilationInput {
                workflow_id: workflow_id.to_string(),
                version: 1,
                source_checksum: Some("test-checksum".to_string()),
                workflow: parsed,
                child_workflows: vec![],
                agent_id_map: HashMap::new(),
                output_dir: tmp.path().to_path_buf(),
                track_events: true,
                agent_catalog: None,
                agent_slug: None,
            },
            runtara_workflows::direct_wasm::WorkflowRole::Root,
            true,
        )
        .expect("compile_direct_lisp_workflow");
        serde_json::from_str(
            &std::fs::read_to_string(&compiled.manifest_path).expect("read manifest.json"),
        )
        .expect("parse manifest.json")
    }

    fn non_plumbing_manifest_steps(graph: &Value) -> std::collections::BTreeMap<String, String> {
        graph
            .get("steps")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| {
                        let st = v.get("stepType").and_then(Value::as_str).unwrap_or("");
                        if matches!(st, "Finish" | "BindExpr") {
                            None
                        } else {
                            Some((k.clone(), st.to_string()))
                        }
                    })
                    .collect()
            })
            .unwrap_or_else(|| {
                graph
                    .get("steps")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| {
                                let id = v.get("id").and_then(Value::as_str)?;
                                let st = v.get("stepType").and_then(Value::as_str)?;
                                if matches!(st, "Finish" | "BindExpr") {
                                    None
                                } else {
                                    Some((id.to_string(), st.to_string()))
                                }
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            })
    }

    #[test]
    fn ordered_workflow_steps_aligns_all_seven_lisp_control_flow_patterns_with_manifest() {
        type PatternCase<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);
        let cases: &[PatternCase<'_>] = &[
            (
                "do_if",
                r#"
(ns wf.do-if
  (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (if (:flag data)
      (wf/log :info "a")
      (wf/log :info "b"))
    (wf/set-state {:x 1})))
"#,
                &[
                    ("cond_2", "Conditional"),
                    ("log_3", "Log"),
                    ("log_4", "Log"),
                    ("set_state_5", "SetState"),
                ],
            ),
            (
                "tail_if_pure_then",
                r#"
(ns wf.tail-if-pure
  (:require [runtara.core :as wf]))
(defn run [data]
  (if (:flag data)
    {:ok true}
    (wf/set-state {:branch "else"})))
"#,
                &[("cond_1", "Conditional"), ("set_state_3", "SetState")],
            ),
            (
                "tail_if_both",
                r#"
(ns wf.tail-if-both
  (:require [runtara.core :as wf]))
(defn run [data]
  (if (:flag data)
    (wf/log :info "then")
    (wf/set-state {:branch "else"})))
"#,
                &[
                    ("cond_1", "Conditional"),
                    ("log_2", "Log"),
                    ("set_state_4", "SetState"),
                ],
            ),
            (
                "cond_multi",
                r#"
(ns wf.cond-multi
  (:require [runtara.core :as wf]))
(defn run [data]
  (cond
    (= (:x data) 1) (wf/log :info "arm1")
    (= (:x data) 2) (wf/log :info "arm2")
    :else (wf/set-state {:branch "else"})))
"#,
                &[
                    ("cond_1", "Conditional"),
                    ("log_2", "Log"),
                    ("cond_4", "Conditional"),
                    ("log_5", "Log"),
                    ("set_state_7", "SetState"),
                ],
            ),
            (
                "case_multi",
                r#"
(ns wf.case-multi
  (:require [runtara.core :as wf]))
(defn run [data]
  (case (:k data)
    "a" (wf/log :info "arm1")
    "b" (wf/log :info "arm2")
    (wf/set-state {:branch "else"})))
"#,
                &[
                    ("cond_1", "Conditional"),
                    ("log_2", "Log"),
                    ("cond_4", "Conditional"),
                    ("log_5", "Log"),
                    ("set_state_7", "SetState"),
                ],
            ),
            (
                "try_fail",
                r#"
(ns wf.try-fail
  (:require [runtara.core :as wf]))
(defn run [data]
  (try
    (fn []
      (wf/log :info "try"))
    (fn [err]
      (wf/log :error "caught"))))
"#,
                &[("log_4", "Log"), ("log_2", "Log")],
            ),
            (
                "try_with_wf_fail",
                r#"
(ns wf.try-with-fail
  (:require [runtara.core :as wf]))
(defn run [data]
  (try
    (fn []
      (do
        (wf/log :info "try")
        (fail {:category :permanent :code "BOOM" :message "boom"})))
    (fn [err]
      (wf/log :error "caught"))))
"#,
                &[("log_4", "Log"), ("error_5", "Error"), ("log_2", "Log")],
            ),
        ];

        for &(label, src, expected) in cases {
            let manifest = compile_manifest_for_test(src, label);
            let ordered = ordered_workflow_steps(None, Some(src));
            let actual: Vec<(&str, &str)> = ordered
                .iter()
                .map(|s| (s.step_id.as_str(), s.step_type.as_str()))
                .collect();
            assert_eq!(actual, expected, "mismatch for {label}");

            let manifest_map =
                non_plumbing_manifest_steps(manifest.pointer("/graph").expect("manifest.graph"));
            let ordered_map: std::collections::BTreeMap<String, String> = ordered
                .iter()
                .map(|s| (s.step_id.clone(), s.step_type.clone()))
                .collect();
            assert_eq!(
                ordered_map, manifest_map,
                "1:1 manifest parity failed for {label}"
            );
        }

        // Pattern 7: split_tail_if (nested Split subgraph in tail position)
        let split_tail_if_src = r#"
(ns wf.split-tail-if
  (:require [runtara.core :as wf]))
(defn run [data]
  ^{:id "sp"} (mapv (fn [item] (if (:ok item)
        (wf/log :info "ok")
        (wf/set-state {:bad item}))) (:items data)))
"#;
        let split_manifest = compile_manifest_for_test(split_tail_if_src, "split_tail_if");
        let split_ordered = ordered_workflow_steps(None, Some(split_tail_if_src));
        let split_actual: Vec<(&str, &str)> = split_ordered
            .iter()
            .map(|s| (s.step_id.as_str(), s.step_type.as_str()))
            .collect();
        assert_eq!(
            split_actual,
            [
                ("sp", "Split"),
                ("cond_1", "Conditional"),
                ("log_2", "Log"),
                ("set_state_4", "SetState"),
            ]
        );
        let root_steps = split_manifest
            .pointer("/graph/steps")
            .and_then(Value::as_array)
            .expect("root manifest steps");
        let sp = root_steps
            .iter()
            .find(|s| s["id"] == "sp")
            .expect("sp in manifest");
        let nested_graph = sp
            .pointer("/nestedGraphs/0/graph")
            .expect("sp nested graph");
        let nested_map = non_plumbing_manifest_steps(nested_graph);
        let ordered_nested_map: std::collections::BTreeMap<String, String> = split_ordered[1..]
            .iter()
            .map(|s| (s.step_id.clone(), s.step_type.clone()))
            .collect();
        assert_eq!(ordered_nested_map, nested_map);
    }

    #[test]
    fn inspect_lisp_workflow_counts_all_effectful_step_forms_and_avoids_no_steps_yet() {
        let split_src = r#"
(ns wf.split-inspect
  (:require [runtara.core :as wf]))
(defn run [data]
  ^{:id "sp"} (mapv (fn [item] (wf/set-state {:k item})) (:items data)))
"#;
        let inspected = inspect_lisp_workflow(split_src).expect("valid lisp");
        assert_eq!(inspected.step_count, 2);
        assert_eq!(inspected.steps.len(), 2);
        assert_eq!(inspected.steps[0].kind_label, "Split");
        assert_eq!(inspected.steps[1].kind_label, "SetState");

        let label = workflow_status(false, false, inspected.step_count, None, 0, 0, true);
        assert_ne!(label.text, "No steps yet");
        assert_eq!(label.text, "Listening");

        // All 13 effectful Lisp forms increment step_count.
        let all_forms_src = r#"
(ns wf.all-forms
  (:require [runtara.core :as wf]))
(defn run [data]
  (do
    ^{:id "wh"} (loop [p nil i 0] (if (and (< i 10) (< i 1)) (recur (wf/get-state) (inc i)) p))
    (wf/now)
    (wf/log :info "hi")
    (wf/wait-for-instances ["id-1"] {})
    (fail {:category :permanent :code "E" :message "m"})))
"#;
        let all_inspected = inspect_lisp_workflow(all_forms_src).expect("valid lisp");
        // While + GetState + Journal + Log + WaitForInstances + Error = 6
        assert_eq!(all_inspected.step_count, 6);
    }

    type ManifestStepTuple = (Vec<(String, String)>, String, String);

    fn collect_manifest_steps_with_loop_path(
        graph: &Value,
        loop_path: &[(String, String)],
        out: &mut Vec<ManifestStepTuple>,
    ) {
        let steps_iter: Vec<(String, &Value)> =
            if let Some(m) = graph.get("steps").and_then(Value::as_object) {
                m.iter().map(|(k, v)| (k.clone(), v)).collect()
            } else if let Some(arr) = graph.get("steps").and_then(Value::as_array) {
                arr.iter()
                    .filter_map(|v| {
                        let id = v.get("id").and_then(Value::as_str)?.to_string();
                        Some((id, v))
                    })
                    .collect()
            } else {
                Vec::new()
            };
        for (id, step) in steps_iter {
            let step_type = step
                .get("stepType")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if matches!(step_type.as_str(), "Finish" | "BindExpr") {
                continue;
            }
            out.push((loop_path.to_vec(), id.clone(), step_type.clone()));
            if let Some(nested) = step.get("nestedGraphs").and_then(Value::as_array) {
                for ng in nested {
                    let role = ng.get("role").and_then(Value::as_str).unwrap_or("");
                    if let Some(sub_graph) = ng.get("graph") {
                        let mut child_path = loop_path.to_vec();
                        if matches!(role, "split.subgraph" | "while.subgraph") {
                            child_path.push((step_type.clone(), id.clone()));
                        }
                        collect_manifest_steps_with_loop_path(sub_graph, &child_path, out);
                    }
                }
            }
        }
    }

    #[test]
    fn ordered_workflow_steps_matches_manifest_on_catch_cont_on_wait_try_and_ai_agent_tools() {
        let cases: &[(&str, &str)] = &[
            (
                "do_try",
                r#"
(ns wf.do-try
  (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (try
      (fn [] (wf/log :info "try"))
      (fn [err] (wf/log :error "catch")))
    (wf/set-state {:after true})))
"#,
            ),
            (
                "let_try_with_rest",
                r#"
(ns wf.let-try-with-rest
  (:require [runtara.core :as wf]))
(defn run [data]
  (let [x (try
            (fn [] (wf/log :info "try"))
            (fn [err] (wf/log :error "catch")))
        y (wf/log :info (str x))]
    (wf/set-state {:y y})))
"#,
            ),
            (
                "let_try_fail_with_rest",
                r#"
(ns wf.let-try-fail-with-rest
  (:require [runtara.core :as wf]))
(defn run [data]
  (let [x (try
            (fn []
              (do
                (wf/log :info "try")
                (fail {:category :permanent :code "BOOM" :message "boom"})))
            (fn [err] (wf/log :error "catch")))
        y (wf/log :info (str x))]
    (wf/set-state {:y y})))
"#,
            ),
            (
                "let_try_multi_cond_with_rest",
                r#"
(ns wf.let-try-multi-cond-with-rest
  (:require [runtara.core :as wf]))
(defn run [data]
  (let [x (try
            (fn []
              (do
                (wf/log :info "try")
                (fail {:category :permanent :code "E1" :message "m1"})))
            (fn [err]
              (cond
                (= (:code err) "E1") (wf/log :warn "arm1")
                (= (:code err) "E2") (wf/log :warn "arm2")
                :else (wf/log :error "else"))))
        y (wf/log :info (str x))]
    (wf/set-state {:y y})))
"#,
            ),
            (
                "wait_on_wait_in_try",
                r#"
(ns wf.wait-on-wait-in-try
  (:require [runtara.core :as wf]))
(defn run [data]
  (try
    (fn []
      (wf/wait-for-signal
        {}
        {:id "wait_1"
         :on-wait (fn [sig]
                    (do
                      (wf/log :info "waiting")
                      (fail {:category :permanent :code "WAIT_FAIL" :message "boom"})))}))
    (fn [err] (wf/log :error "caught"))))
"#,
            ),
            (
                "ai_agent_with_agent_tool",
                r#"
(ns wf.ai-agent-with-agent-tool
  (:require [runtara.core :as wf]))
(defn run [data]
  (do
    (wf/ai-agent
      {:id "ai1"
       :connection "conn-llm"
       :system "sys"
       :user "usr"
       :tools {:lookup {:tool-type :agent
                        :description "Lookup"
                        :agent-id "http"
                        :capability-id "request"
                        :connection "conn-http"}}})
    (wf/log :info "done")))
"#,
            ),
        ];

        for &(label, src) in cases {
            let manifest = compile_manifest_for_test(src, label);
            let ordered = ordered_workflow_steps(None, Some(src));

            for (idx, step) in ordered.iter().enumerate() {
                assert_eq!(
                    step.number,
                    (idx + 1) as i32,
                    "step numbers must be contiguous 1..=N for {label}"
                );
            }

            let mut manifest_tuples = Vec::new();
            collect_manifest_steps_with_loop_path(
                manifest.pointer("/graph").expect("manifest.graph"),
                &[],
                &mut manifest_tuples,
            );
            manifest_tuples.sort();

            let mut ordered_tuples: Vec<ManifestStepTuple> = ordered
                .iter()
                .map(|s| (s.loop_path.clone(), s.step_id.clone(), s.step_type.clone()))
                .collect();
            ordered_tuples.sort();

            assert_eq!(
                ordered_tuples, manifest_tuples,
                "1:1 (loop_path, step_id, step_type) parity failed for {label}"
            );
        }

        // Verify natural ordering and specific details on key cases:
        let do_try_ordered = ordered_workflow_steps(None, Some(cases[0].1));
        let do_try_ids: Vec<(&str, &str)> = do_try_ordered
            .iter()
            .map(|s| (s.step_id.as_str(), s.step_type.as_str()))
            .collect();
        assert_eq!(
            do_try_ids,
            [
                ("log_8", "Log"),
                ("log_5", "Log"),
                ("set_state_6", "SetState"),
                ("set_state_2", "SetState"),
            ]
        );

        let wait_ordered = ordered_workflow_steps(None, Some(cases[4].1));
        let wait_ids: Vec<(&str, &str)> = wait_ordered
            .iter()
            .map(|s| (s.step_id.as_str(), s.step_type.as_str()))
            .collect();
        assert_eq!(
            wait_ids,
            [
                ("wait_1", "WaitForSignal"),
                ("log_1", "Log"),
                ("error_2", "Error"),
                ("log_2", "Log"),
            ]
        );

        let ai_ordered = ordered_workflow_steps(None, Some(cases[5].1));
        let ai_ids: Vec<(&str, &str)> = ai_ordered
            .iter()
            .map(|s| (s.step_id.as_str(), s.step_type.as_str()))
            .collect();
        assert_eq!(
            ai_ids,
            [
                ("ai1", "AiAgent"),
                ("ai1_tool_lookup_1", "Agent"),
                ("log_2", "Log"),
            ]
        );
        assert_eq!(ai_ordered[1].connection_id.as_deref(), Some("conn-http"));
    }
}
