//! The agent catalog as summaries: listed, searched and paged without any
//! capability's schema.
//!
//! What agents there are is the engine's to say ([`crate::engine::Engine::agent_catalog`]
//! answers a [`CatalogSnapshot`]); everything here is a pure function over
//! that snapshot. Ranking is simple and deterministic: an exact id or name,
//! then a prefix, then a word prefix, then a substring of a name, then of a
//! description; ties by id. Matching ignores case and diacritics. Pages are
//! cut by an opaque cursor over that order, so a catalog that changes while it
//! is paged (a tenant publishes an agent) neither repeats nor skips an entry
//! that was there before.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use runtara_dsl::agent_meta::{AgentInfo, CapabilityInfo, canonical_agent_id};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::api::dto::operators::{
    AgentCapabilitiesPage, AgentsPage, CapabilitySearchGroup, CapabilitySearchResponse,
    CapabilitySummary, CatalogAgentSummary, ConnectionTypeRef,
};

/// Page size when none is given.
pub const DEFAULT_LIMIT: usize = 50;
/// The largest page.
pub const MAX_LIMIT: usize = 200;
/// Capabilities per search group when none is given.
pub const DEFAULT_PER_AGENT: usize = 5;
/// The most capabilities per search group.
pub const MAX_PER_AGENT: usize = 50;
/// The longest query, in characters.
pub const MAX_QUERY_CHARS: usize = 200;
/// The most capabilities one schema batch asks for.
pub const MAX_SCHEMA_PAIRS: usize = 100;

/// One agent of the catalog: its summary, its capabilities' summaries, and a
/// digest of its full metadata (schemas included), which changes whenever
/// anything an answer about it would carry changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogAgent {
    pub summary: CatalogAgentSummary,
    /// Ordered by id.
    pub capabilities: Vec<CapabilitySummary>,
    pub digest: String,
}

/// The agents a tenant may use, ordered by id: the server's own and the
/// tenant's published ones (a built-in id wins over a published one).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CatalogSnapshot {
    pub agents: Vec<CatalogAgent>,
}

/// Why a catalog request cannot be answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogError {
    QueryTooLong,
    BadCursor,
    TooManyPairs,
}

impl std::fmt::Display for CatalogError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::QueryTooLong => write!(f, "q is longer than {MAX_QUERY_CHARS} characters"),
            Self::BadCursor => write!(f, "cursor is not one this catalog gave"),
            Self::TooManyPairs => {
                write!(
                    f,
                    "at most {MAX_SCHEMA_PAIRS} capabilities can be asked for at once"
                )
            }
        }
    }
}

// ---- Building the snapshot -----------------------------------------------------

/// The summary of a capability of `agent`.
pub fn capability_summary(agent: &AgentInfo, capability: &CapabilityInfo) -> CapabilitySummary {
    CapabilitySummary {
        id: capability.id.clone(),
        name: capability.name.clone(),
        display_name: capability.display_name.clone(),
        description: capability.description.clone(),
        summary: capability.summary.clone(),
        tags: capability.tags.clone(),
        has_side_effects: capability.has_side_effects,
        connection_types: connection_types_for(agent, capability),
    }
}

/// The tag a capability carries for each connection type it takes.
const CONNECTION_TAG: &str = "connection:";

/// The connection types `capability` of `agent` takes: those its
/// `connection:<id>` tags name, else its agent's `integration_ids`, in order
/// and once each. A type this deployment does not offer is left out: no
/// connection of it can be made here.
pub fn connection_types_for(
    agent: &AgentInfo,
    capability: &CapabilityInfo,
) -> Vec<ConnectionTypeRef> {
    let tagged: Vec<&str> = capability
        .tags
        .iter()
        .filter_map(|tag| tag.strip_prefix(CONNECTION_TAG))
        .collect();
    let ids: Vec<&str> = if tagged.is_empty() {
        agent.integration_ids.iter().map(String::as_str).collect()
    } else {
        tagged
    };
    let mut seen = std::collections::HashSet::new();
    ids.into_iter()
        .filter(|id| seen.insert(*id))
        .filter_map(|id| {
            runtara_connections::registry::find_connection_type(id).map(|meta| ConnectionTypeRef {
                integration_id: id.to_owned(),
                display_name: meta.display_name.to_owned(),
            })
        })
        .collect()
}

/// The catalog's entry for an agent.
pub fn catalog_agent(info: &AgentInfo, published: bool) -> CatalogAgent {
    let mut capabilities: Vec<CapabilitySummary> = info
        .capabilities
        .iter()
        .map(|capability| capability_summary(info, capability))
        .collect();
    capabilities.sort_by(|a, b| a.id.cmp(&b.id));
    let mut hasher = Sha256::new();
    hasher.update([u8::from(published)]);
    // Serializing an AgentInfo cannot fail: it is strings, numbers and JSON.
    hasher.update(serde_json::to_vec(info).unwrap_or_default());
    CatalogAgent {
        summary: CatalogAgentSummary {
            id: info.id.clone(),
            name: info.name.clone(),
            description: info.description.clone(),
            supports_connections: info.supports_connections,
            integration_ids: info.integration_ids.clone(),
            has_side_effects: info.has_side_effects,
            capability_count: capabilities.len(),
            published,
        },
        capabilities,
        digest: hex(&hasher.finalize()[..16]),
    }
}

/// The snapshot of `built_in` and `published` agents, ordered by id. A
/// published agent whose id is a built-in one's is left out: the built-in
/// wins, as it does when an agent is looked up.
pub fn snapshot(
    built_in: impl IntoIterator<Item = CatalogAgent>,
    published: impl IntoIterator<Item = CatalogAgent>,
) -> CatalogSnapshot {
    let mut agents: Vec<CatalogAgent> = built_in.into_iter().collect();
    let built_in_ids: std::collections::HashSet<String> = agents
        .iter()
        .map(|agent| canonical_agent_id(&agent.summary.id))
        .collect();
    agents.extend(
        published
            .into_iter()
            .filter(|agent| !built_in_ids.contains(&canonical_agent_id(&agent.summary.id))),
    );
    agents.sort_by(|a, b| a.summary.id.cmp(&b.summary.id));
    CatalogSnapshot { agents }
}

impl CatalogSnapshot {
    /// The agent named `id`, matched as agents are (`-`/`_` and ASCII case
    /// alike).
    pub fn agent(&self, id: &str) -> Option<&CatalogAgent> {
        let query = canonical_agent_id(id);
        self.agents
            .iter()
            .find(|agent| canonical_agent_id(&agent.summary.id) == query)
    }

    /// The catalog's version: changes when any answer about it would, and
    /// with the server's build. An `ETag`'s value.
    pub fn version(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(env!("BUILD_COMMIT").as_bytes());
        for agent in &self.agents {
            hasher.update([0]);
            hasher.update(agent.summary.id.as_bytes());
            hasher.update([0]);
            hasher.update(agent.digest.as_bytes());
        }
        hex(&hasher.finalize()[..16])
    }
}

impl CatalogAgent {
    /// This agent's version, as [`CatalogSnapshot::version`] for one agent.
    pub fn version(&self) -> String {
        let mut hasher = Sha256::new();
        hasher.update(env!("BUILD_COMMIT").as_bytes());
        hasher.update([0]);
        hasher.update(self.digest.as_bytes());
        hex(&hasher.finalize()[..16])
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

// ---- Queries and ranking -----------------------------------------------------

/// A query as it is matched: folded (see [`fold`]). `None` for no query, or
/// one with nothing to match (only spaces or punctuation).
pub fn parse_query(q: Option<&str>) -> Result<Option<String>, CatalogError> {
    let Some(q) = q else {
        return Ok(None);
    };
    if q.chars().count() > MAX_QUERY_CHARS {
        return Err(CatalogError::QueryTooLong);
    }
    let folded = fold(q);
    Ok((!folded.is_empty()).then_some(folded))
}

/// `text` as it is matched: words split at punctuation, spaces and
/// lower-to-upper case changes (`createInvoice`, `create-invoice` and
/// `Create invoice` are alike), lowercase, diacritics removed, one space
/// between words.
pub fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_lower = false;
    let mut pending_space = false;
    for c in text.nfd().filter(|c| !is_combining_mark(*c)) {
        if c.is_alphanumeric() {
            if c.is_uppercase() && previous_lower {
                pending_space = true;
            }
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            previous_lower = c.is_lowercase() || c.is_numeric();
            out.extend(c.to_lowercase());
        } else {
            pending_space = true;
            previous_lower = false;
        }
    }
    out
}

/// How well `names` (ids, names, display names) and `description` match the
/// folded `query`, best first: 0 an exact name, 1 a name's prefix, 2 a
/// prefix of a word of a name, 3 within a name, 4 within the description.
/// `None` when nothing matches.
pub fn rank(query: &str, names: &[&str], description: Option<&str>) -> Option<u8> {
    let names: Vec<String> = names.iter().map(|name| fold(name)).collect();
    if names.iter().any(|name| name == query) {
        return Some(0);
    }
    if names.iter().any(|name| name.starts_with(query)) {
        return Some(1);
    }
    let word_prefix = |name: &String| {
        name.match_indices(' ')
            .any(|(at, _)| name[at + 1..].starts_with(query))
    };
    if names.iter().any(word_prefix) {
        return Some(2);
    }
    if names.iter().any(|name| name.contains(query)) {
        return Some(3);
    }
    if description.is_some_and(|description| fold(description).contains(query)) {
        return Some(4);
    }
    None
}

fn agent_rank(query: &str, agent: &CatalogAgentSummary) -> Option<u8> {
    rank(query, &[&agent.id, &agent.name], Some(&agent.description))
}

fn capability_rank(query: &str, capability: &CapabilitySummary) -> Option<u8> {
    let mut names = vec![capability.id.as_str(), capability.name.as_str()];
    if let Some(display_name) = &capability.display_name {
        names.push(display_name);
    }
    rank(query, &names, capability.description.as_deref())
}

/// An agent's capabilities that match `query`, with their ranks, in order.
/// A capability of an agent that matches itself matches at least as well as
/// the agent, so that a search for an agent's name answers its capabilities.
/// Without a query every capability matches equally.
fn ranked_capabilities<'a>(
    query: Option<&str>,
    agent: &'a CatalogAgent,
) -> Vec<(Position, &'a CapabilitySummary)> {
    let agent_rank = query.and_then(|query| agent_rank(query, &agent.summary));
    let mut ranked: Vec<(Position, &CapabilitySummary)> = agent
        .capabilities
        .iter()
        .filter_map(|capability| {
            let rank = match query {
                None => Some(0),
                Some(query) => match (capability_rank(query, capability), agent_rank) {
                    (Some(own), Some(agent)) => Some(own.min(agent)),
                    (own, agent) => own.or(agent),
                },
            }?;
            Some((Position::new(rank, &capability.id), capability))
        })
        .collect();
    ranked.sort_by(|a, b| a.0.cmp(&b.0));
    ranked
}

/// How well an agent matches: its own match or its best capability's.
fn best_rank(query: Option<&str>, agent: &CatalogAgent) -> Option<u8> {
    let Some(query) = query else {
        return Some(0);
    };
    let own = agent_rank(query, &agent.summary);
    let capabilities = agent
        .capabilities
        .iter()
        .filter_map(|capability| capability_rank(query, capability))
        .min();
    match (own, capabilities) {
        (Some(own), Some(capability)) => Some(own.min(capability)),
        (own, capability) => own.or(capability),
    }
}

// ---- Cursors -----------------------------------------------------------------

/// A place in the order an answer is in: by rank, then id.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Position {
    rank: u8,
    id: String,
}

impl Position {
    fn new(rank: u8, id: &str) -> Self {
        Self {
            rank,
            id: id.to_owned(),
        }
    }

    /// The opaque cursor of this place.
    pub fn cursor(&self) -> String {
        URL_SAFE_NO_PAD.encode(format!("{}:{}", self.rank, self.id))
    }

    /// The place a cursor names.
    pub fn from_cursor(cursor: &str) -> Result<Self, CatalogError> {
        let bytes = URL_SAFE_NO_PAD
            .decode(cursor.trim())
            .map_err(|_| CatalogError::BadCursor)?;
        let text = String::from_utf8(bytes).map_err(|_| CatalogError::BadCursor)?;
        let (rank, id) = text.split_once(':').ok_or(CatalogError::BadCursor)?;
        let rank = rank.parse().map_err(|_| CatalogError::BadCursor)?;
        if id.is_empty() {
            return Err(CatalogError::BadCursor);
        }
        Ok(Self::new(rank, id))
    }
}

fn parse_cursor(cursor: Option<&str>) -> Result<Option<Position>, CatalogError> {
    cursor
        .filter(|cursor| !cursor.trim().is_empty())
        .map(Position::from_cursor)
        .transpose()
}

/// `limit` as a page size: the default without one, at least 1, at most
/// [`MAX_LIMIT`].
pub fn page_size(limit: Option<usize>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
}

/// `per_agent` as a group size: the default without one, at least 1, at most
/// [`MAX_PER_AGENT`].
pub fn group_size(per_agent: Option<usize>) -> usize {
    per_agent
        .unwrap_or(DEFAULT_PER_AGENT)
        .clamp(1, MAX_PER_AGENT)
}

/// The entries of `ordered` after `after`, at most `size` of them, and the
/// cursor of the last when more follow.
fn page<T>(
    ordered: impl IntoIterator<Item = (Position, T)>,
    after: Option<&Position>,
    size: usize,
) -> (Vec<T>, Option<String>) {
    let mut rest = ordered
        .into_iter()
        .filter(|(position, _)| after.is_none_or(|after| position > after))
        .peekable();
    let mut items = Vec::new();
    let mut last = None;
    while items.len() < size {
        let Some((position, item)) = rest.next() else {
            break;
        };
        items.push(item);
        last = Some(position);
    }
    let next = rest
        .peek()
        .is_some()
        .then(|| last.map(|position| position.cursor()))
        .flatten();
    (items, next)
}

// ---- Answers -----------------------------------------------------------------

/// A page of the agents matching `q`, best first (by id without a query).
pub fn list_agents(
    catalog: &CatalogSnapshot,
    q: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<AgentsPage, CatalogError> {
    let query = parse_query(q)?;
    let after = parse_cursor(cursor)?;
    let mut ordered: Vec<(Position, &CatalogAgent)> = catalog
        .agents
        .iter()
        .filter_map(|agent| {
            best_rank(query.as_deref(), agent)
                .map(|rank| (Position::new(rank, &agent.summary.id), agent))
        })
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let (agents, next_cursor) = page(ordered, after.as_ref(), page_size(limit));
    Ok(AgentsPage {
        agents: agents.into_iter().map(|a| a.summary.clone()).collect(),
        next_cursor,
    })
}

/// A page of `agent`'s capabilities matching `q`, best first (by id without
/// a query). A search group's cursor continues here.
pub fn agent_capabilities(
    agent: &CatalogAgent,
    q: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
) -> Result<AgentCapabilitiesPage, CatalogError> {
    let query = parse_query(q)?;
    let after = parse_cursor(cursor)?;
    let ordered = ranked_capabilities(query.as_deref(), agent);
    let (capabilities, next_cursor) = page(ordered, after.as_ref(), page_size(limit));
    Ok(AgentCapabilitiesPage {
        agent: agent.summary.clone(),
        capabilities: capabilities.into_iter().cloned().collect(),
        next_cursor,
    })
}

/// A page of the search for `q` across every agent, grouped by agent: the
/// agents by their best match, each with its `per_agent` best capabilities
/// and the cursor for more of them.
pub fn search(
    catalog: &CatalogSnapshot,
    q: Option<&str>,
    limit: Option<usize>,
    cursor: Option<&str>,
    per_agent: Option<usize>,
) -> Result<CapabilitySearchResponse, CatalogError> {
    let query = parse_query(q)?;
    let after = parse_cursor(cursor)?;
    let per_agent = group_size(per_agent);
    let mut ordered: Vec<(Position, &CatalogAgent)> = catalog
        .agents
        .iter()
        .filter_map(|agent| {
            best_rank(query.as_deref(), agent)
                .map(|rank| (Position::new(rank, &agent.summary.id), agent))
        })
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let (agents, next_cursor) = page(ordered, after.as_ref(), page_size(limit));
    let groups = agents
        .into_iter()
        .map(|agent| {
            let (capabilities, next_cursor) = page(
                ranked_capabilities(query.as_deref(), agent),
                None,
                per_agent,
            );
            CapabilitySearchGroup {
                agent: agent.summary.clone(),
                capabilities: capabilities.into_iter().cloned().collect(),
                next_cursor,
            }
        })
        .collect();
    Ok(CapabilitySearchResponse {
        groups,
        next_cursor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capability(id: &str, display_name: Option<&str>, description: &str) -> CapabilityInfo {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "name": id.replace('-', "_"),
            "displayName": display_name,
            "description": description,
            "inputType": "Input",
            "inputs": [],
            "output": {"type": "object"},
            "hasSideEffects": false,
            "isIdempotent": true,
            "rateLimited": false,
        }))
        .expect("a capability")
    }

    fn agent(id: &str, name: &str, description: &str, caps: Vec<CapabilityInfo>) -> AgentInfo {
        AgentInfo {
            id: id.to_owned(),
            name: name.to_owned(),
            description: description.to_owned(),
            has_side_effects: true,
            supports_connections: false,
            integration_ids: vec![],
            capabilities: caps,
        }
    }

    fn names(types: &[ConnectionTypeRef]) -> Vec<(&str, &str)> {
        types
            .iter()
            .map(|t| (t.integration_id.as_str(), t.display_name.as_str()))
            .collect()
    }

    #[test]
    fn a_capability_takes_the_connection_types_its_tags_name() {
        let mut chat = capability("chat", None, "");
        chat.tags = vec![
            "ai".into(),
            "connection:anthropic_api_key".into(),
            "connection:mistral_api_key".into(),
            "connection:anthropic_api_key".into(),
        ];
        let mut agent = agent("ai-tools", "AI", "", vec![chat.clone()]);
        agent.integration_ids = vec!["openai_api_key".into()];
        assert_eq!(
            names(&connection_types_for(&agent, &chat)),
            [
                ("anthropic_api_key", "Anthropic"),
                ("mistral_api_key", "Mistral AI")
            ]
        );
    }

    #[test]
    fn without_tags_a_capability_takes_its_agents_connection_types() {
        let query = capability("query", None, "");
        let mut agent = agent("postgres", "PostgreSQL", "", vec![query.clone()]);
        agent.integration_ids = vec!["postgres".into(), "no_such_type".into()];
        let summary = &catalog_agent(&agent, false).capabilities[0];
        assert_eq!(
            names(&summary.connection_types),
            [("postgres", "PostgreSQL Database")],
            "a type this deployment does not offer is left out"
        );
    }

    #[test]
    fn a_capability_of_an_agent_without_connections_takes_none() {
        let hash = capability("hash", None, "");
        let agent = agent("utils", "Utils", "", vec![hash.clone()]);
        assert!(connection_types_for(&agent, &hash).is_empty());
    }

    fn catalog(agents: &[AgentInfo]) -> CatalogSnapshot {
        snapshot(agents.iter().map(|info| catalog_agent(info, false)), [])
    }

    fn sample() -> CatalogSnapshot {
        catalog(&[
            agent(
                "xero",
                "Xero",
                "Accounting with Xero",
                vec![
                    capability(
                        "create-invoice",
                        Some("Create Invoice"),
                        "Creates an invoice",
                    ),
                    capability("get-invoice", Some("Get Invoice"), "Reads an invoice"),
                    capability("list-contacts", Some("List Contacts"), "Lists contacts"),
                ],
            ),
            agent(
                "http",
                "HTTP",
                "Calls web services",
                vec![capability(
                    "http-request",
                    Some("HTTP Request"),
                    "Sends a request",
                )],
            ),
            agent(
                "shopify",
                "Shopify",
                "Store management",
                vec![
                    capability("get-order", Some("Get Order"), "Reads an order"),
                    capability("create-draft-invoice", None, "Drafts an invoice"),
                ],
            ),
            agent(
                "utils",
                "Utilities",
                "Things like the café's invoice numbers",
                vec![capability("random-uuid", None, "A random UUID")],
            ),
        ])
    }

    fn ids(page: &AgentsPage) -> Vec<&str> {
        page.agents.iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn folding_ignores_case_diacritics_punctuation_and_camel_case() {
        assert_eq!(fold("Create-Invoice"), "create invoice");
        assert_eq!(fold("createInvoice"), "create invoice");
        assert_eq!(fold("  Café  crème "), "cafe creme");
        assert_eq!(fold("HTTP_request"), "http request");
        assert_eq!(fold("ÀÉÎÕÜ"), "aeiou");
        assert_eq!(fold("---"), "");
    }

    #[test]
    fn ranks_exact_then_prefix_then_word_prefix_then_substring_then_description() {
        let rank = |q: &str, names: &[&str], d: &str| rank(&fold(q), names, Some(d));
        assert_eq!(rank("http", &["http"], ""), Some(0));
        assert_eq!(rank("HTTP Request", &["http-request"], ""), Some(0));
        assert_eq!(rank("crea", &["create-invoice"], ""), Some(1));
        assert_eq!(rank("inv", &["create-invoice"], ""), Some(2));
        assert_eq!(rank("voic", &["create-invoice"], ""), Some(3));
        assert_eq!(
            rank("money", &["create-invoice"], "Bills for money"),
            Some(4)
        );
        assert_eq!(rank("nothing", &["create-invoice"], "Bills"), None);
    }

    #[test]
    fn without_a_query_agents_are_listed_by_id_in_pages() {
        let catalog = sample();
        let first = list_agents(&catalog, None, Some(2), None).unwrap();
        assert_eq!(ids(&first), ["http", "shopify"]);
        let second = list_agents(&catalog, None, Some(2), first.next_cursor.as_deref()).unwrap();
        assert_eq!(ids(&second), ["utils", "xero"]);
        assert_eq!(second.next_cursor, None);
        assert_eq!(first.agents[0].capability_count, 1);
        assert_eq!(catalog.agent("xero").unwrap().summary.capability_count, 3);
    }

    #[test]
    fn a_query_filters_and_ranks_agents() {
        let catalog = sample();
        // Xero by its name (0), Shopify by a capability's word prefix (2),
        // utils by its description (4).
        let page = list_agents(&catalog, Some("xero"), None, None).unwrap();
        assert_eq!(ids(&page), ["xero"]);
        let page = list_agents(&catalog, Some("invoice"), None, None).unwrap();
        assert_eq!(ids(&page), ["shopify", "xero", "utils"]);
    }

    #[test]
    fn an_agent_published_mid_paging_neither_repeats_nor_skips_an_agent() {
        let before = sample();
        let first = list_agents(&before, None, Some(2), None).unwrap();
        assert_eq!(ids(&first), ["http", "shopify"]);
        // A tenant publishes two agents: one sorting before the cursor, one
        // after it.
        let after = snapshot(
            before.agents.clone(),
            [
                catalog_agent(&agent("aaa", "First", "", vec![]), true),
                catalog_agent(&agent("tax", "Tax", "", vec![]), true),
            ],
        );
        let second = list_agents(&after, None, Some(2), first.next_cursor.as_deref()).unwrap();
        assert_eq!(ids(&second), ["tax", "utils"]);
        let third = list_agents(&after, None, Some(2), second.next_cursor.as_deref()).unwrap();
        assert_eq!(ids(&third), ["xero"]);
        assert_eq!(third.next_cursor, None);
        assert!(second.agents[0].published);
    }

    #[test]
    fn a_built_in_id_wins_over_a_published_one() {
        let built_in = catalog_agent(&agent("http", "HTTP", "", vec![]), false);
        let published = catalog_agent(&agent("HTTP", "Mine", "", vec![]), true);
        let catalog = snapshot([built_in], [published]);
        assert_eq!(catalog.agents.len(), 1);
        assert!(!catalog.agents[0].summary.published);
    }

    #[test]
    fn empty_and_over_long_queries() {
        let catalog = sample();
        let all = list_agents(&catalog, Some(""), None, None).unwrap();
        assert_eq!(all.agents.len(), 4);
        let punctuation = list_agents(&catalog, Some(" -- "), None, None).unwrap();
        assert_eq!(punctuation.agents.len(), 4);
        let long = "x".repeat(MAX_QUERY_CHARS + 1);
        assert_eq!(
            list_agents(&catalog, Some(&long), None, None).unwrap_err(),
            CatalogError::QueryTooLong
        );
        // Counted in characters, not bytes.
        let long_unicode = "é".repeat(MAX_QUERY_CHARS);
        assert!(list_agents(&catalog, Some(&long_unicode), None, None).is_ok());
    }

    #[test]
    fn unicode_queries_match_without_diacritics() {
        let catalog = sample();
        let page = list_agents(&catalog, Some("CAFE"), None, None).unwrap();
        assert_eq!(ids(&page), ["utils"]);
        let page = list_agents(&catalog, Some("xéro"), None, None).unwrap();
        assert_eq!(ids(&page), ["xero"]);
    }

    #[test]
    fn bad_cursors_are_refused() {
        let catalog = sample();
        for cursor in ["!!", "bm9jb2xvbg", &URL_SAFE_NO_PAD.encode("x:y")] {
            assert_eq!(
                list_agents(&catalog, None, None, Some(cursor)).unwrap_err(),
                CatalogError::BadCursor,
                "{cursor}"
            );
        }
    }

    #[test]
    fn limits_are_clamped() {
        assert_eq!(page_size(None), DEFAULT_LIMIT);
        assert_eq!(page_size(Some(0)), 1);
        assert_eq!(page_size(Some(10_000)), MAX_LIMIT);
        assert_eq!(group_size(None), DEFAULT_PER_AGENT);
        assert_eq!(group_size(Some(10_000)), MAX_PER_AGENT);
    }

    #[test]
    fn search_groups_by_agent_and_its_cursor_continues_the_agents_capabilities() {
        let catalog = sample();
        let found = search(&catalog, Some("invoice"), None, None, Some(1)).unwrap();
        let groups: Vec<(&str, Vec<&str>)> = found
            .groups
            .iter()
            .map(|g| {
                (
                    g.agent.id.as_str(),
                    g.capabilities.iter().map(|c| c.id.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                ("shopify", vec!["create-draft-invoice"]),
                ("xero", vec!["create-invoice"]),
                // By its description, which all its capabilities share.
                ("utils", vec!["random-uuid"]),
            ]
        );
        assert_eq!(found.next_cursor, None);
        // Xero has another invoice capability: its group's cursor reaches it.
        let xero = &found.groups[1];
        assert!(found.groups[0].next_cursor.is_none());
        let more = agent_capabilities(
            catalog.agent("xero").unwrap(),
            Some("invoice"),
            None,
            xero.next_cursor.as_deref(),
        )
        .unwrap();
        let more: Vec<&str> = more.capabilities.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(more, ["get-invoice"]);
    }

    #[test]
    fn search_for_an_agents_name_answers_its_capabilities() {
        let catalog = sample();
        let found = search(&catalog, Some("xero"), None, None, Some(2)).unwrap();
        assert_eq!(found.groups.len(), 1);
        let caps: Vec<&str> = found.groups[0]
            .capabilities
            .iter()
            .map(|c| c.id.as_str())
            .collect();
        assert_eq!(caps, ["create-invoice", "get-invoice"]);
        assert!(found.groups[0].next_cursor.is_some());
    }

    #[test]
    fn search_pages_groups() {
        let catalog = sample();
        let first = search(&catalog, Some("e"), Some(2), None, None).unwrap();
        assert_eq!(first.groups.len(), 2);
        let second = search(
            &catalog,
            Some("e"),
            Some(2),
            first.next_cursor.as_deref(),
            None,
        )
        .unwrap();
        let seen: Vec<&str> = first
            .groups
            .iter()
            .chain(&second.groups)
            .map(|g| g.agent.id.as_str())
            .collect();
        let mut unique = seen.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(seen.len(), unique.len(), "{seen:?}");
    }

    #[test]
    fn agent_capabilities_page_by_id_without_a_query() {
        let catalog = sample();
        let xero = catalog.agent("Xero").unwrap();
        let first = agent_capabilities(xero, None, Some(2), None).unwrap();
        let ids: Vec<&str> = first.capabilities.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["create-invoice", "get-invoice"]);
        let second = agent_capabilities(xero, None, Some(2), first.next_cursor.as_deref()).unwrap();
        assert_eq!(second.capabilities[0].id, "list-contacts");
        assert_eq!(second.next_cursor, None);
    }

    #[test]
    fn the_version_changes_with_the_catalog_and_its_schemas() {
        let base = sample();
        assert_eq!(base.version(), sample().version());
        let mut changed_schema = agent(
            "http",
            "HTTP",
            "Calls web services",
            vec![capability(
                "http-request",
                Some("HTTP Request"),
                "Sends a request",
            )],
        );
        changed_schema.capabilities[0].input_type = "Other".into();
        let other = snapshot(
            base.agents
                .iter()
                .filter(|a| a.summary.id != "http")
                .cloned()
                .chain([catalog_agent(&changed_schema, false)]),
            [],
        );
        // The summaries are the same; the schema is not.
        assert_eq!(
            other.agent("http").unwrap().capabilities,
            base.agent("http").unwrap().capabilities
        );
        assert_ne!(base.version(), other.version());
        assert_ne!(
            base.agent("http").unwrap().version(),
            other.agent("http").unwrap().version()
        );
        assert_eq!(
            base.agent("xero").unwrap().version(),
            other.agent("xero").unwrap().version()
        );
    }
}
