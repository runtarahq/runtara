// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Hand-written Exa capabilities registered via `custom_capabilities` in
//! `connector.yaml`.
//!
//! `search`: Exa's `/search` with what each result should carry (page text,
//! highlights, a summary) as plain inputs rather than the nested `contents`
//! object, answering with typed results. Values go to Exa as given: what
//! Exa allows is Exa's to say. Every option of `/search` (output
//! schemas, decisions, deep-search queries) stays in the generated
//! `search-advanced`.
#![allow(clippy::result_large_err)]

use runtara_agent_macro::{CapabilityInput, capability};
use runtara_dsl::agent_meta::EnumVariants;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::SearchResultsResponse;
use crate::kit::{self, AgentError, RawConnection};

const PREFIX: &str = "EXA";

fn invalid(message: impl Into<String>) -> AgentError {
    AgentError::permanent(format!("{PREFIX}_INVALID_INPUT"), message.into())
}

/// Exa's search types: `auto` (default, ~1s), `lite` (~200ms, fewer options),
/// `deep-lite` (~4s) and `deep` (4–15s).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SearchType {
    #[default]
    Auto,
    Lite,
    DeepLite,
    Deep,
    /// Any other type Exa takes, sent as written.
    #[serde(untagged)]
    Other(String),
}

impl EnumVariants for SearchType {
    fn variant_names() -> &'static [&'static str] {
        &["auto", "lite", "deep-lite", "deep"]
    }
}

/// A category the search focuses on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SearchCategory {
    #[serde(rename = "company")]
    Company,
    #[serde(rename = "people")]
    People,
    #[serde(rename = "news")]
    News,
    #[serde(rename = "publication")]
    Publication,
    #[serde(rename = "personal site")]
    PersonalSite,
    #[serde(rename = "financial report")]
    FinancialReport,
    /// Any other category, which Exa takes as a hint.
    #[serde(untagged)]
    Other(String),
}

impl EnumVariants for SearchCategory {
    fn variant_names() -> &'static [&'static str] {
        &[
            "company",
            "people",
            "news",
            "publication",
            "personal site",
            "financial report",
        ]
    }
}

#[derive(Debug, Default, Serialize, Deserialize, CapabilityInput)]
#[capability_input(display_name = "Search")]
pub struct SearchWebInput {
    #[field(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub _connection: Option<RawConnection>,

    #[field(
        display_name = "Query",
        description = "What to search the web for, written as you would describe the page you want.",
        example = "Recent papers on retrieval-augmented generation"
    )]
    pub query: String,

    #[field(
        display_name = "Search Type",
        description = "auto (the default, about 1s), lite (about 200ms), deep-lite (about 4s), deep (4 to 15s, more thorough), or any other type Exa offers.",
        default = r#""auto""#,
        enum_type = "SearchType"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_type: Option<SearchType>,

    #[field(
        display_name = "Number of Results",
        description = "How many results to return.",
        default = "10"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub num_results: Option<i64>,

    #[field(
        display_name = "Category",
        description = "A kind of page to focus on, or any other category as a hint.",
        enum_type = "SearchCategory"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<SearchCategory>,

    #[field(
        display_name = "Include Domains",
        description = "Only results from these domains or paths (`example.com`, `example.com/blog`, `*.example.com`)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_domains: Option<Vec<String>>,

    #[field(
        display_name = "Exclude Domains",
        description = "No results from these domains or paths."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_domains: Option<Vec<String>>,

    #[field(
        display_name = "Published After",
        description = "Only pages published after this ISO 8601 date or time (`2026-01-01`).",
        example = "2026-01-01"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_after: Option<String>,

    #[field(
        display_name = "Published Before",
        description = "Only pages published before this ISO 8601 date or time."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_before: Option<String>,

    #[field(
        display_name = "Country",
        description = "The searcher's two-letter country code (`US`), to localize results."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,

    #[field(
        display_name = "Include Text",
        description = "Return each result's page text (as markdown).",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_text: Option<bool>,

    #[field(
        display_name = "Max Text Characters",
        description = "Cut each result's text to this many characters. Implies Include Text."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_text_characters: Option<i64>,

    #[field(
        display_name = "Include Highlights",
        description = "Return the passages of each page most relevant to the query (or to Highlights Query).",
        default = "false"
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_highlights: Option<bool>,

    #[field(
        display_name = "Highlights Query",
        description = "What the highlights should be relevant to, when not the search query. Implies Include Highlights."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlights_query: Option<String>,

    #[field(
        display_name = "Max Highlight Characters",
        description = "The most characters of highlights per result. Implies Include Highlights."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_highlight_characters: Option<i64>,

    #[field(
        display_name = "Summary Query",
        description = "Return an LLM-written summary of each page, focused on this (billed per result)."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_query: Option<String>,

    #[field(
        display_name = "Max Age (Hours)",
        description = "How fresh page contents must be: 0 fetches every page live, -1 uses only the cache, left out any cached copy will do."
    )]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age_hours: Option<i64>,
}

impl SearchWebInput {
    /// The `/search` body these inputs describe.
    pub fn body(&self) -> Result<Value, AgentError> {
        let query = self.query.trim();
        if query.is_empty() {
            return Err(invalid("`query` is empty: say what to search for"));
        }
        let mut body = Map::new();
        body.insert("query".into(), json!(query));
        if let Some(kind) = &self.search_type {
            body.insert("type".into(), json!(kind));
        }
        if let Some(n) = self.num_results {
            body.insert("numResults".into(), json!(n));
        }
        if let Some(category) = &self.category {
            body.insert("category".into(), json!(category));
        }
        for (key, domains) in [
            ("includeDomains", &self.include_domains),
            ("excludeDomains", &self.exclude_domains),
        ] {
            let domains: Vec<&str> = domains
                .iter()
                .flatten()
                .map(|d| d.trim())
                .filter(|d| !d.is_empty())
                .collect();
            if !domains.is_empty() {
                body.insert(key.into(), json!(domains));
            }
        }
        for (key, date) in [
            ("startPublishedDate", &self.published_after),
            ("endPublishedDate", &self.published_before),
        ] {
            if let Some(date) = date.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
                body.insert(key.into(), json!(date));
            }
        }
        if let Some(country) = self
            .country
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
        {
            body.insert("userLocation".into(), json!(country.to_ascii_uppercase()));
        }

        let mut contents = Map::new();
        match (self.include_text.unwrap_or(false), self.max_text_characters) {
            (_, Some(max)) => {
                contents.insert("text".into(), json!({"maxCharacters": max}));
            }
            (true, None) => {
                contents.insert("text".into(), json!(true));
            }
            (false, None) => {}
        }
        let highlights_query = self
            .highlights_query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty());
        if self.include_highlights.unwrap_or(false)
            || highlights_query.is_some()
            || self.max_highlight_characters.is_some()
        {
            let mut highlights = Map::new();
            if let Some(q) = highlights_query {
                highlights.insert("query".into(), json!(q));
            }
            if let Some(max) = self.max_highlight_characters {
                highlights.insert("maxCharacters".into(), json!(max));
            }
            contents.insert(
                "highlights".into(),
                if highlights.is_empty() {
                    json!(true)
                } else {
                    Value::Object(highlights)
                },
            );
        }
        if let Some(q) = self
            .summary_query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
        {
            contents.insert("summary".into(), json!({"query": q}));
        }
        if let Some(hours) = self.max_age_hours {
            contents.insert("maxAgeHours".into(), json!(hours));
        }
        if !contents.is_empty() {
            body.insert("contents".into(), Value::Object(contents));
        }
        Ok(Value::Object(body))
    }

    /// The request this capability sends; the connection supplies host and key.
    pub fn request(&self) -> Result<kit::Request, AgentError> {
        kit::Request::new("POST", "/search".to_string()).json(&self.body()?, PREFIX)
    }
}

#[capability(
    module = "exa",
    display_name = "Search",
    summary = "Search the web with Exa and get the best matching pages.",
    description = "Search the web with Exa: ranked pages for a query, optionally with each page's text, highlights or summary.",
    side_effects = false,
    rate_limited = true
)]
pub async fn search(input: SearchWebInput) -> Result<SearchResultsResponse, AgentError> {
    let connection = kit::require_connection(&input._connection, PREFIX)?;
    input.request()?.send(connection, PREFIX).await
}
