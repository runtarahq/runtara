// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Metadata, request-builder, and official OpenAPI response-fixture round-trip
//! tests for `runtara-agent-sendgrid`.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use runtara_agent_sendgrid::{
    AddGlobalSuppressions201Response, BounceResponse, ContactRequest, CreateTemplateVersionInput,
    DeleteContactsInput, DeleteList200Response, DeleteListInput, GetContactsByEmail200Response,
    GetContactsByEmailInput, GetGlobalSuppressionInput, List,
    ListGlobalSuppressions200ResponseInner, ListLists200Response, ListTemplates200Response,
    ListTemplatesInput, ListVerifiedSenders200Response, ListVerifiedSendersInput,
    RetrieveAGlobalSuppressionResponse, SearchContactsInput, TransactionalTemplate,
    TransactionalTemplateVersionOutput, UpsertContactsInput, agent_info,
};

fn load_fixture<T: DeserializeOwned>(name: &str) -> T {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let raw = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read fixture {}: {e}", path.display()));
    serde_json::from_str(&raw)
        .unwrap_or_else(|e| panic!("failed to parse fixture {}: {e}", path.display()))
}

#[test]
fn metadata_lists_all_27_capabilities_with_expected_side_effects() {
    let info = agent_info();
    assert_eq!(info.id, "sendgrid");
    assert_eq!(info.name, "SendGrid");
    assert!(info.supports_connections);
    assert_eq!(info.integration_ids, vec!["sendgrid_api_key"]);

    let expected: BTreeSet<&str> = [
        // Custom mail send
        "send-email",
        "send-template-email",
        // Templates
        "list-templates",
        "get-template",
        "create-template",
        "update-template",
        "delete-template",
        "create-template-version",
        "activate-template-version",
        // Verified Senders
        "list-verified-senders",
        // Suppressions
        "list-bounces",
        "get-bounce",
        "delete-bounce",
        "list-global-suppressions",
        "add-global-suppressions",
        "get-global-suppression",
        "delete-global-suppression",
        // Marketing Contacts
        "upsert-contacts",
        "search-contacts",
        "get-contacts-by-email",
        "get-contact",
        "delete-contacts",
        // Marketing Lists
        "list-lists",
        "create-list",
        "get-list",
        "update-list",
        "delete-list",
    ]
    .into_iter()
    .collect();

    let actual: BTreeSet<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(actual, expected);

    let read_only: BTreeSet<&str> = [
        "list-templates",
        "get-template",
        "list-verified-senders",
        "list-bounces",
        "get-bounce",
        "list-global-suppressions",
        "get-global-suppression",
        "search-contacts",
        "get-contacts-by-email",
        "get-contact",
        "list-lists",
        "get-list",
    ]
    .into_iter()
    .collect();

    for cap in &info.capabilities {
        let expect_side_effect = !read_only.contains(cap.id.as_str());
        assert_eq!(
            cap.has_side_effects, expect_side_effect,
            "capability `{}` has_side_effects mismatch",
            cap.id
        );
        assert!(
            cap.rate_limited,
            "capability `{}` should be rate_limited",
            cap.id
        );
    }

    // Verify custom capability inputs, defaults, and output metadata.
    let send_email = info
        .capabilities
        .iter()
        .find(|c| c.id == "send-email")
        .expect("send-email exists");
    let sandbox = send_email
        .inputs
        .iter()
        .find(|f| f.name == "sandbox_mode")
        .expect("sandbox_mode input exists");
    assert_eq!(sandbox.default_value, Some(json!(false)));

    let attachments_field = send_email
        .inputs
        .iter()
        .find(|f| f.name == "attachments")
        .expect("attachments input field exists");
    assert_eq!(attachments_field.type_name, "array");
    assert_eq!(
        attachments_field
            .items
            .as_ref()
            .map(|item| item.type_name.as_str()),
        Some("any")
    );

    let output_fields = send_email
        .output
        .fields
        .as_ref()
        .expect("SendEmailOutput fields");
    assert!(output_fields.iter().any(|f| f.name == "message_id"));
    assert!(output_fields.iter().any(|f| f.name == "status_code"));
    assert!(output_fields.iter().any(|f| f.name == "sandbox"));
    assert!(
        send_email.inputs.iter().any(|f| f.name == "on-behalf-of"),
        "send-email should expose hyphenated `on-behalf-of` matching generated capabilities"
    );

    let send_tpl = info
        .capabilities
        .iter()
        .find(|c| c.id == "send-template-email")
        .expect("send-template-email exists");
    assert!(send_tpl.inputs.iter().any(|f| f.name == "on-behalf-of"));

    // Verify `create-template-version.plain_content` has no prose placeholder default.
    let create_ver = info
        .capabilities
        .iter()
        .find(|c| c.id == "create-template-version")
        .expect("create-template-version exists");
    let plain_content = create_ver
        .inputs
        .iter()
        .find(|f| f.name == "plain_content")
        .expect("plain_content input exists");
    assert_eq!(plain_content.default_value, None);

    // Verify `get-list` models `contact_sample` as an array output.
    let get_list = info
        .capabilities
        .iter()
        .find(|c| c.id == "get-list")
        .expect("get-list exists");
    let sample_out = get_list
        .output
        .fields
        .as_ref()
        .expect("GetListOutput fields")
        .iter()
        .find(|f| f.name == "contact_sample")
        .expect("contact_sample output field");
    assert_eq!(sample_out.type_name, "array");
}

#[test]
fn all_17_spec_response_fixtures_deserialize() {
    let activated: TransactionalTemplateVersionOutput =
        load_fixture("activateTemplateVersion.json");
    assert!(activated.id.is_some());

    let added: AddGlobalSuppressions201Response = load_fixture("addGlobalSuppressions.json");
    assert!(added.recipient_emails.is_some());

    let created_list: List = load_fixture("createList.json");
    assert!(created_list.id.is_some());

    let created_tpl: TransactionalTemplate = load_fixture("createTemplate.json");
    assert!(created_tpl.id.is_some());

    let created_ver: TransactionalTemplateVersionOutput =
        load_fixture("createTemplateVersion.json");
    assert!(created_ver.template_id.is_some());

    let deleted_list: DeleteList200Response = load_fixture("deleteList.json");
    assert!(deleted_list.job_id.is_some());

    let bounce: Vec<BounceResponse> = load_fixture("getBounce.json");
    assert!(!bounce.is_empty());

    let by_email: GetContactsByEmail200Response = load_fixture("getContactsByEmail.json");
    assert!(by_email.result.is_some());

    let global_sup: RetrieveAGlobalSuppressionResponse = load_fixture("getGlobalSuppression.json");
    assert!(global_sup.recipient_email.is_some());

    let tpl: TransactionalTemplate = load_fixture("getTemplate.json");
    assert!(tpl.id.is_some());

    let bounces: Vec<BounceResponse> = load_fixture("listBounces.json");
    assert!(!bounces.is_empty());

    let globals: Vec<ListGlobalSuppressions200ResponseInner> =
        load_fixture("listGlobalSuppressions.json");
    assert!(!globals.is_empty());

    let lists: ListLists200Response = load_fixture("listLists.json");
    assert!(lists.result.is_some());

    let templates: ListTemplates200Response = load_fixture("listTemplates.json");
    assert!(templates.result.is_some());

    let senders: ListVerifiedSenders200Response = load_fixture("listVerifiedSenders.json");
    assert!(senders.results.is_some());

    let updated_list: List = load_fixture("updateList.json");
    assert!(updated_list.name.is_some());

    let updated_tpl: TransactionalTemplate = load_fixture("updateTemplate.json");
    assert!(updated_tpl.name.is_some());

    // Confirm every JSON file in tests/fixtures was exercised above.
    let fixture_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let count = std::fs::read_dir(fixture_dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "json"))
        .count();
    assert_eq!(count, 17);
}

#[test]
fn generated_request_builders_encode_paths_queries_headers_and_bodies() {
    let list_tpl = ListTemplatesInput {
        _connection: None,
        page_size: 25,
        generations: Some("dynamic".to_string()),
        page_token: None,
        on_behalf_of: Some("subuser-1".to_string()),
    };
    let req = list_tpl.request().unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.path(), "/v3/templates");
    assert!(
        req.query_pairs()
            .contains(&("page_size".to_string(), "25".to_string()))
    );
    assert!(
        req.query_pairs()
            .contains(&("generations".to_string(), "dynamic".to_string()))
    );
    assert_eq!(
        req.header_pairs(),
        &[("on-behalf-of".to_string(), "subuser-1".to_string())]
    );

    let get_sup = GetGlobalSuppressionInput {
        _connection: None,
        email: "alice+test@example.com".to_string(),
        on_behalf_of: None,
    };
    let req = get_sup.request().unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(
        req.path(),
        "/v3/asm/suppressions/global/alice%2Btest%40example.com"
    );

    let create_ver = CreateTemplateVersionInput {
        _connection: None,
        template_id: "d-123".to_string(),
        on_behalf_of: None,
        active: Some(1),
        editor: Some("code".to_string()),
        generate_plain_content: Some(true),
        html_content: Some("<h1>Hello {{name}}</h1>".to_string()),
        name: "v1".to_string(),
        plain_content: None,
        subject: "Hi {{name}}".to_string(),
        test_data: None,
    };
    let req = create_ver.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/v3/templates/d-123/versions");
    assert_eq!(req.body_json().unwrap()["subject"], json!("Hi {{name}}"));

    let del_list = DeleteListInput {
        _connection: None,
        id: "list-99".to_string(),
        delete_contacts: Some(false),
    };
    let req = del_list.request().unwrap();
    assert_eq!(req.method(), "DELETE");
    assert_eq!(req.path(), "/v3/marketing/lists/list-99");
    assert_eq!(
        req.query_pairs(),
        &[("delete_contacts".to_string(), "false".to_string())]
    );

    let upsert = UpsertContactsInput {
        _connection: None,
        list_ids: Some(vec!["list-1".to_string()]),
        contacts: vec![ContactRequest {
            email: Some("alice@example.com".to_string()),
            first_name: Some("Alice".to_string()),
            custom_fields: Some(HashMap::from([("e1_T".to_string(), Value::from("vip"))])),
            ..Default::default()
        }],
    };
    let req = upsert.request().unwrap();
    assert_eq!(req.method(), "PUT");
    assert_eq!(req.path(), "/v3/marketing/contacts");
    let body = req.body_json().unwrap();
    assert_eq!(body["contacts"][0]["custom_fields"]["e1_T"], json!("vip"));

    let search = SearchContactsInput {
        _connection: None,
        query: "email LIKE '%@example.com'".to_string(),
    };
    let req = search.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/v3/marketing/contacts/search");

    let by_email = GetContactsByEmailInput {
        _connection: None,
        emails: vec!["alice@example.com".to_string()],
        anonymous_id: None,
        external_id: None,
        phone_number_id: None,
    };
    let req = by_email.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/v3/marketing/contacts/search/emails");

    let del_contacts = DeleteContactsInput {
        _connection: None,
        delete_all_contacts: Some(true),
        ids: None,
    };
    let req = del_contacts.request().unwrap();
    assert_eq!(req.method(), "DELETE");
    assert_eq!(req.path(), "/v3/marketing/contacts");
    assert_eq!(
        req.query_pairs(),
        &[("delete_all_contacts".to_string(), "true".to_string())]
    );

    let senders = ListVerifiedSendersInput {
        _connection: None,
        limit: Some(50),
        last_seen_id: Some(9_000_000_000_i64),
        id: None,
    };
    let req = senders.request().unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.path(), "/v3/verified_senders");
    assert!(
        req.query_pairs()
            .contains(&("lastSeenID".to_string(), "9000000000".to_string()))
    );
}
