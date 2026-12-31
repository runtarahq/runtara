// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The capabilities the agent offers and the requests they send.

use runtara_agent_exa::{
    GetContentsInput, SearchAdvancedInput, SearchResultsResponse, SearchWebInput,
    WebsetsItemsListInput,
};
use serde_json::{Value, json};

fn capability_ids() -> Vec<String> {
    runtara_agent_exa::agent_info()
        .capabilities
        .iter()
        .map(|c| c.id.clone())
        .collect()
}

fn inputs(id: &str) -> Vec<String> {
    let info = runtara_agent_exa::agent_info();
    let capability = info.capabilities.iter().find(|c| c.id == id).unwrap();
    capability.inputs.iter().map(|i| i.name.clone()).collect()
}

#[test]
fn metadata_lists_every_capability() {
    let mut ids = capability_ids();
    ids.sort();
    assert_eq!(
        ids,
        [
            "answer",
            "cancel-agent-run",
            "create-agent-run",
            "get-agent-run",
            "get-contents",
            "list-agent-run-events",
            "list-agent-runs",
            "search",
            "search-advanced",
            "websets-cancel",
            "websets-create",
            "websets-delete",
            "websets-enrichments-create",
            "websets-enrichments-get",
            "websets-get",
            "websets-items-get",
            "websets-items-list",
            "websets-list",
            "websets-searches-create",
            "websets-searches-get",
        ]
    );
    let info = runtara_agent_exa::agent_info();
    let reads: Vec<&str> = ["search", "search-advanced", "get-contents", "answer"]
        .into_iter()
        .filter(|id| {
            !info
                .capabilities
                .iter()
                .find(|c| c.id == *id)
                .unwrap()
                .has_side_effects
        })
        .collect();
    assert_eq!(
        reads,
        ["search", "search-advanced", "get-contents", "answer"]
    );
}

#[test]
fn streaming_and_deprecated_fields_are_no_inputs() {
    for id in [
        "search-advanced",
        "get-contents",
        "answer",
        "create-agent-run",
    ] {
        let names = inputs(id);
        for gone in [
            "stream",
            "context",
            "livecrawl",
            "crawledBeforeDate",
            "startCrawlDate",
            "endCrawlDate",
            "includeText",
            "excludeText",
            "Accept",
            "Last-Event-ID",
            "Exa-Beta",
        ] {
            assert!(!names.iter().any(|n| n == gone), "{id} takes `{gone}`");
        }
    }
}

#[test]
fn websets_go_under_their_own_server_path() {
    let input: WebsetsItemsListInput =
        serde_json::from_value(json!({"webset": "ws_1", "limit": 5})).unwrap();
    let request = input.request().unwrap();
    assert_eq!(request.method(), "GET");
    assert_eq!(request.path(), "/websets/v0/websets/ws_1/items");
}

#[test]
fn contents_of_urls() {
    let input: GetContentsInput =
        serde_json::from_value(json!({"urls": ["https://exa.ai"], "text": true})).unwrap();
    let request = input.request().unwrap();
    assert_eq!(request.path(), "/contents");
    assert_eq!(
        request.body_json().unwrap(),
        json!({"urls": ["https://exa.ai"], "text": true})
    );
}

#[test]
fn advanced_search_takes_contents_as_written() {
    let input: SearchAdvancedInput = serde_json::from_value(json!({
        "query": "rust wasm",
        "contents": {"text": {"maxCharacters": 500}, "highlights": true},
    }))
    .unwrap();
    let request = input.request().unwrap();
    assert_eq!(request.path(), "/search");
    assert_eq!(
        request.body_json().unwrap(),
        json!({"query": "rust wasm", "contents": {"text": {"maxCharacters": 500}, "highlights": true}})
    );
}

fn search_body(input: Value) -> Result<Value, String> {
    let input: SearchWebInput = serde_json::from_value(input).map_err(|e| e.to_string())?;
    input.body().map_err(|e| e.message.clone())
}

#[test]
fn search_with_only_a_query() {
    assert_eq!(
        search_body(json!({"query": "  exa  "})).unwrap(),
        json!({"query": "exa"})
    );
}

#[test]
fn search_inputs_become_the_nested_body() {
    let body = search_body(json!({
        "query": "AI startups",
        "search_type": "deep-lite",
        "num_results": 25,
        "category": "personal site",
        "include_domains": ["example.com", " "],
        "published_after": "2026-01-01",
        "country": "us",
        "include_text": true,
        "max_text_characters": 2000,
        "highlights_query": "funding",
        "summary_query": "What does it do?",
        "max_age_hours": 0,
    }))
    .unwrap();
    assert_eq!(
        body,
        json!({
            "query": "AI startups",
            "type": "deep-lite",
            "numResults": 25,
            "category": "personal site",
            "includeDomains": ["example.com"],
            "startPublishedDate": "2026-01-01",
            "userLocation": "US",
            "contents": {
                "text": {"maxCharacters": 2000},
                "highlights": {"query": "funding"},
                "summary": {"query": "What does it do?"},
                "maxAgeHours": 0,
            },
        })
    );
}

#[test]
fn plain_flags_ask_for_defaults() {
    assert_eq!(
        search_body(json!({"query": "q", "include_text": true, "include_highlights": true}))
            .unwrap(),
        json!({"query": "q", "contents": {"text": true, "highlights": true}})
    );
}

#[test]
fn only_an_empty_query_is_refused() {
    let error = search_body(json!({"query": " "})).unwrap_err();
    assert!(error.contains("query"), "{error}");
}

#[test]
fn values_go_to_exa_as_given() {
    // What Exa allows is Exa's to say: other types and categories, any
    // numbers, a summary on any type.
    assert_eq!(
        search_body(json!({
            "query": "q",
            "search_type": "neural",
            "category": "research paper",
            "num_results": 500,
            "max_text_characters": 0,
            "max_age_hours": 9999,
            "summary_query": "s",
        }))
        .unwrap(),
        json!({
            "query": "q",
            "type": "neural",
            "category": "research paper",
            "numResults": 500,
            "contents": {"text": {"maxCharacters": 0}, "summary": {"query": "s"}, "maxAgeHours": 9999},
        })
    );
    assert_eq!(
        search_body(json!({"query": "q", "search_type": "lite", "summary_query": "s"})).unwrap(),
        json!({"query": "q", "type": "lite", "contents": {"summary": {"query": "s"}}})
    );
}

#[test]
fn search_inputs_offer_their_choices() {
    let info = runtara_agent_exa::agent_info();
    let search = info.capabilities.iter().find(|c| c.id == "search").unwrap();
    let field = |name: &str| search.inputs.iter().find(|i| i.name == name).unwrap();
    let choices = |name: &str| field(name).enum_values.clone().unwrap();
    assert_eq!(
        choices("search_type"),
        ["auto", "lite", "deep-lite", "deep"]
    );
    assert!(choices("category").contains(&"personal site".to_string()));
    assert_eq!(field("query").display_name.as_deref(), Some("Query"));
}

#[test]
fn search_results_are_typed() {
    let body = json!({
        "requestId": "r1",
        "results": [{
            "id": "https://exa.ai",
            "url": "https://exa.ai",
            "title": "Exa",
            "publishedDate": "2026-01-01T00:00:00.000Z",
            "author": null,
            "text": "…",
            "highlights": ["a"],
            "summary": "s",
        }],
        "searchTime": 812.5,
        "costDollars": {"total": 0.007},
    });
    let typed: SearchResultsResponse = serde_json::from_value(body.clone()).unwrap();
    let back = serde_json::to_value(&typed).unwrap();
    assert_eq!(back["results"][0]["title"], "Exa");
    assert_eq!(back["costDollars"]["total"], 0.007);
    assert_eq!(back["searchTime"], 812.5);
}
