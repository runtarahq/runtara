// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every official response fixture in `tests/fixtures/` must deserialize into
//! the generated output type and round-trip without losing a field. Every
//! capability's input must build the exact path, query, named endpoint, and
//! form-urlencoded body Twilio expects, with `AccountSid` supplied by the
//! connection rather than as a step input.

use runtara_agent_twilio::{
    ApiV2010AccountCall, ApiV2010AccountIncomingPhoneNumber, ApiV2010AccountMessage,
    CheckVerificationInput, CreateCallInput, CreateVerificationInput, CreateVerifyServiceInput,
    DeleteCallInput, DeleteMessageInput, DeleteVerifyServiceInput, GetCallInput,
    GetIncomingPhoneNumberInput, GetMessageInput, GetVerificationInput, GetVerifyServiceInput,
    ListCallResponse, ListCallsInput, ListIncomingPhoneNumberResponse,
    ListIncomingPhoneNumbersInput, ListMessageResponse, ListMessagesInput, ListServiceResponse,
    ListVerifyServicesInput, LookupPhoneNumberInput, LookupResponse, SendMessageInput,
    UpdateCallInput, UpdateMessageInput, UpdateVerificationInput, VerifyV2Service,
    VerifyV2ServiceVerification, VerifyV2ServiceVerificationCheck, agent_info,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn lost_paths(original: &Value, round_tripped: &Value, at: &str, lost: &mut Vec<String>) {
    match (original, round_tripped) {
        (Value::Object(a), Value::Object(b)) => {
            for (key, value) in a {
                let path = format!("{at}.{key}");
                match b.get(key) {
                    Some(other) => lost_paths(value, other, &path, lost),
                    None if !value.is_null() => lost.push(path),
                    None => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            for (i, (x, y)) in a.iter().zip(b).enumerate() {
                lost_paths(x, y, &format!("{at}[{i}]"), lost);
            }
        }
        _ => {}
    }
}

fn check_fixture<T: DeserializeOwned + Serialize>(name: &str, raw: &str) {
    let original: Value =
        serde_json::from_str(raw).unwrap_or_else(|e| panic!("{name}: invalid fixture JSON: {e}"));
    let typed: T = serde_json::from_value(original.clone())
        .unwrap_or_else(|e| panic!("{name}: fixture does not deserialize: {e}"));
    let round_tripped = serde_json::to_value(&typed).unwrap();
    let mut lost = Vec::new();
    lost_paths(&original, &round_tripped, name, &mut lost);
    assert!(
        lost.is_empty(),
        "{name}: fields dropped by typed output: {lost:?}"
    );
}

#[test]
fn all_response_fixtures_round_trip() {
    check_fixture::<ApiV2010AccountMessage>(
        "sendMessage",
        include_str!("fixtures/sendMessage.json"),
    );
    check_fixture::<ApiV2010AccountMessage>("getMessage", include_str!("fixtures/getMessage.json"));
    check_fixture::<ListMessageResponse>(
        "listMessages",
        include_str!("fixtures/listMessages.json"),
    );
    check_fixture::<ApiV2010AccountMessage>(
        "updateMessage",
        include_str!("fixtures/updateMessage.json"),
    );
    check_fixture::<ApiV2010AccountCall>("createCall", include_str!("fixtures/createCall.json"));
    check_fixture::<ApiV2010AccountCall>("getCall", include_str!("fixtures/getCall.json"));
    check_fixture::<ListCallResponse>("listCalls", include_str!("fixtures/listCalls.json"));
    check_fixture::<ApiV2010AccountCall>("updateCall", include_str!("fixtures/updateCall.json"));
    check_fixture::<ListIncomingPhoneNumberResponse>(
        "listIncomingPhoneNumbers",
        include_str!("fixtures/listIncomingPhoneNumbers.json"),
    );
    check_fixture::<ApiV2010AccountIncomingPhoneNumber>(
        "getIncomingPhoneNumber",
        include_str!("fixtures/getIncomingPhoneNumber.json"),
    );
    check_fixture::<LookupResponse>(
        "lookupPhoneNumber",
        include_str!("fixtures/lookupPhoneNumber.json"),
    );
    check_fixture::<ListServiceResponse>(
        "listVerifyServices",
        include_str!("fixtures/listVerifyServices.json"),
    );
    check_fixture::<VerifyV2Service>(
        "createVerifyService",
        include_str!("fixtures/createVerifyService.json"),
    );
    check_fixture::<VerifyV2Service>(
        "getVerifyService",
        include_str!("fixtures/getVerifyService.json"),
    );
    check_fixture::<VerifyV2ServiceVerification>(
        "createVerification",
        include_str!("fixtures/createVerification.json"),
    );
    check_fixture::<VerifyV2ServiceVerification>(
        "getVerification",
        include_str!("fixtures/getVerification.json"),
    );
    check_fixture::<VerifyV2ServiceVerification>(
        "updateVerification",
        include_str!("fixtures/updateVerification.json"),
    );
    check_fixture::<VerifyV2ServiceVerificationCheck>(
        "checkVerification",
        include_str!("fixtures/checkVerification.json"),
    );
}

#[test]
fn agent_metadata_exposes_all_21_capabilities_and_strips_account_sid() {
    let info = agent_info();
    assert_eq!(info.id, "twilio");
    assert_eq!(info.integration_ids, vec!["twilio_credentials"]);
    assert_eq!(info.capabilities.len(), 21);

    let mut ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        vec![
            "check-verification",
            "create-call",
            "create-verification",
            "create-verify-service",
            "delete-call",
            "delete-message",
            "delete-verify-service",
            "get-call",
            "get-incoming-phone-number",
            "get-message",
            "get-verification",
            "get-verify-service",
            "list-calls",
            "list-incoming-phone-numbers",
            "list-messages",
            "list-verify-services",
            "lookup-phone-number",
            "send-message",
            "update-call",
            "update-message",
            "update-verification",
        ]
    );

    let reads = [
        "get-call",
        "get-incoming-phone-number",
        "get-message",
        "get-verification",
        "get-verify-service",
        "list-calls",
        "list-incoming-phone-numbers",
        "list-messages",
        "list-verify-services",
        "lookup-phone-number",
    ];
    for cap in &info.capabilities {
        assert!(cap.rate_limited, "{} should be rate_limited", cap.id);
        let expect_side_effects = !reads.contains(&cap.id.as_str());
        assert_eq!(cap.has_side_effects, expect_side_effects, "{}", cap.id);
        // `AccountSid` is supplied by the connection's base URL, never a step input.
        assert!(
            !cap.inputs.iter().any(|p| p.name == "AccountSid"),
            "{} must not expose AccountSid as an input",
            cap.id
        );
    }

    let list_messages = info
        .capabilities
        .iter()
        .find(|c| c.id == "list-messages")
        .unwrap();
    let date_before = list_messages
        .inputs
        .iter()
        .find(|p| p.name == "DateSent<")
        .expect("DateSent< input should stay unescaped");
    assert_eq!(
        date_before.display_name.as_deref(),
        Some("Date Sent Before")
    );
}

#[test]
fn send_message_encodes_form_body_and_repeated_media_urls() {
    let input: SendMessageInput = serde_json::from_value(json!({
        "To": "+15558675310",
        "From": "+15005550006",
        "Body": "Hello & welcome!",
        "MediaUrl": [
            "https://example.com/a.png",
            "https://example.com/b.png"
        ],
        "ContentVariables": "{\"1\":\"Order #42\"}"
    }))
    .unwrap();
    let req = input.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/Messages.json");
    assert_eq!(req.selected_endpoint(), None);
    assert_eq!(
        req.content_type(),
        Some("application/x-www-form-urlencoded")
    );
    let form = req.body_form().expect("form body");
    assert!(form.contains("To=%2B15558675310"), "{form}");
    assert!(form.contains("From=%2B15005550006"), "{form}");
    assert!(form.contains("Body=Hello%20%26%20welcome%21"), "{form}");
    assert!(
        form.contains(
            "MediaUrl=https%3A%2F%2Fexample.com%2Fa.png&MediaUrl=https%3A%2F%2Fexample.com%2Fb.png"
        ),
        "{form}"
    );
}

#[test]
fn list_messages_and_calls_preserve_comparison_query_params() {
    let msg: ListMessagesInput = serde_json::from_value(json!({
        "To": "+15558675310",
        "DateSent<": "2026-12-03T00:00:00Z",
        "DateSent>": "2026-12-01T00:00:00Z",
        "PageSize": 20
    }))
    .unwrap();
    let req = msg.request().unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.path(), "/Messages.json");
    assert_eq!(req.selected_endpoint(), None);
    assert!(
        req.query_pairs()
            .contains(&("DateSent<".into(), "2026-12-03T00:00:00Z".into()))
    );
    assert!(
        req.query_pairs()
            .contains(&("DateSent>".into(), "2026-12-01T00:00:00Z".into()))
    );
    assert!(
        req.query_pairs()
            .contains(&("PageSize".into(), "20".into()))
    );

    let call: ListCallsInput = serde_json::from_value(json!({
        "StartTime>": "2026-12-01T00:00:00Z",
        "EndTime<": "2026-12-03T00:00:00Z"
    }))
    .unwrap();
    let req = call.request().unwrap();
    assert_eq!(req.path(), "/Calls.json");
    assert!(
        req.query_pairs()
            .contains(&("StartTime>".into(), "2026-12-01T00:00:00Z".into()))
    );
    assert!(
        req.query_pairs()
            .contains(&("EndTime<".into(), "2026-12-03T00:00:00Z".into()))
    );
}

#[test]
fn message_call_and_phone_number_paths_encode_sids() {
    let get_msg: GetMessageInput = serde_json::from_value(json!({"Sid": "SM123"})).unwrap();
    assert_eq!(get_msg.request().unwrap().path(), "/Messages/SM123.json");

    let upd_msg: UpdateMessageInput =
        serde_json::from_value(json!({"Sid": "SM123", "Body": ""})).unwrap();
    let req = upd_msg.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/Messages/SM123.json");
    assert_eq!(req.body_form(), Some("Body="));

    let del_msg: DeleteMessageInput = serde_json::from_value(json!({"Sid": "SM123"})).unwrap();
    let req = del_msg.request().unwrap();
    assert_eq!(req.method(), "DELETE");
    assert_eq!(req.path(), "/Messages/SM123.json");

    let create_call: CreateCallInput = serde_json::from_value(json!({
        "To": "+15558675310",
        "From": "+15005550006",
        "Twiml": "<Response><Say>Hi</Say></Response>"
    }))
    .unwrap();
    let req = create_call.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/Calls.json");
    assert!(
        req.body_form()
            .unwrap()
            .contains("Twiml=%3CResponse%3E%3CSay%3EHi%3C%2FSay%3E%3C%2FResponse%3E")
    );

    let get_call: GetCallInput = serde_json::from_value(json!({"Sid": "CA123"})).unwrap();
    assert_eq!(get_call.request().unwrap().path(), "/Calls/CA123.json");

    let upd_call: UpdateCallInput =
        serde_json::from_value(json!({"Sid": "CA123", "Status": "completed"})).unwrap();
    let req = upd_call.request().unwrap();
    assert_eq!(req.body_form(), Some("Status=completed"));

    let del_call: DeleteCallInput = serde_json::from_value(json!({"Sid": "CA123"})).unwrap();
    assert_eq!(del_call.request().unwrap().method(), "DELETE");

    let list_pn: ListIncomingPhoneNumbersInput =
        serde_json::from_value(json!({"PageSize": 5})).unwrap();
    assert_eq!(
        list_pn.request().unwrap().path(),
        "/IncomingPhoneNumbers.json"
    );

    let get_pn: GetIncomingPhoneNumberInput =
        serde_json::from_value(json!({"Sid": "PN123"})).unwrap();
    assert_eq!(
        get_pn.request().unwrap().path(),
        "/IncomingPhoneNumbers/PN123.json"
    );
}

#[test]
fn lookups_and_verify_route_to_named_endpoints() {
    let lookup: LookupPhoneNumberInput = serde_json::from_value(json!({
        "PhoneNumber": "+14155552671",
        "Fields": "line_type_intelligence"
    }))
    .unwrap();
    let req = lookup.request().unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.selected_endpoint(), Some("lookups"));
    assert_eq!(req.path(), "/v2/PhoneNumbers/%2B14155552671");
    assert_eq!(
        req.query_pairs(),
        vec![("Fields".into(), "line_type_intelligence".into())]
    );

    let list_svc: ListVerifyServicesInput =
        serde_json::from_value(json!({"PageSize": 10})).unwrap();
    let req = list_svc.request().unwrap();
    assert_eq!(req.selected_endpoint(), Some("verify"));
    assert_eq!(req.path(), "/v2/Services");

    let create_svc: CreateVerifyServiceInput = serde_json::from_value(json!({
        "FriendlyName": "Runtara Verify",
        "CodeLength": 6,
        "Totp.Issuer": "Runtara"
    }))
    .unwrap();
    let req = create_svc.request().unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.selected_endpoint(), Some("verify"));
    assert_eq!(req.path(), "/v2/Services");
    let form = req.body_form().unwrap();
    assert!(form.contains("FriendlyName=Runtara%20Verify"), "{form}");
    assert!(form.contains("CodeLength=6"), "{form}");
    assert!(form.contains("Totp.Issuer=Runtara"), "{form}");

    let get_svc: GetVerifyServiceInput = serde_json::from_value(json!({"Sid": "VA123"})).unwrap();
    assert_eq!(
        get_svc.request().unwrap().selected_endpoint(),
        Some("verify")
    );
    assert_eq!(get_svc.request().unwrap().path(), "/v2/Services/VA123");

    let del_svc: DeleteVerifyServiceInput =
        serde_json::from_value(json!({"Sid": "VA123"})).unwrap();
    assert_eq!(
        del_svc.request().unwrap().selected_endpoint(),
        Some("verify")
    );
    assert_eq!(del_svc.request().unwrap().method(), "DELETE");

    let create_ver: CreateVerificationInput = serde_json::from_value(json!({
        "ServiceSid": "VA123",
        "To": "+15558675310",
        "Channel": "sms",
        "ChannelConfiguration": {"from": "noreply@example.com"}
    }))
    .unwrap();
    let req = create_ver.request().unwrap();
    assert_eq!(req.selected_endpoint(), Some("verify"));
    assert_eq!(req.path(), "/v2/Services/VA123/Verifications");
    let form = req.body_form().unwrap();
    assert!(form.contains("Channel=sms"), "{form}");
    assert!(form.contains("To=%2B15558675310"), "{form}");
    assert!(
        form.contains("ChannelConfiguration=%7B%22from%22%3A%22noreply%40example.com%22%7D"),
        "{form}"
    );

    let get_ver: GetVerificationInput =
        serde_json::from_value(json!({"ServiceSid": "VA123", "Sid": "VE123"})).unwrap();
    assert_eq!(
        get_ver.request().unwrap().selected_endpoint(),
        Some("verify")
    );
    assert_eq!(
        get_ver.request().unwrap().path(),
        "/v2/Services/VA123/Verifications/VE123"
    );

    let upd_ver: UpdateVerificationInput = serde_json::from_value(json!({
        "ServiceSid": "VA123",
        "Sid": "VE123",
        "Status": "canceled"
    }))
    .unwrap();
    let req = upd_ver.request().unwrap();
    assert_eq!(req.selected_endpoint(), Some("verify"));
    assert_eq!(req.body_form(), Some("Status=canceled"));

    let check_ver: CheckVerificationInput = serde_json::from_value(json!({
        "ServiceSid": "VA123",
        "To": "+15558675310",
        "Code": "123456"
    }))
    .unwrap();
    let req = check_ver.request().unwrap();
    assert_eq!(req.selected_endpoint(), Some("verify"));
    assert_eq!(req.path(), "/v2/Services/VA123/VerificationCheck");
    let form = req.body_form().unwrap();
    assert!(form.contains("Code=123456"), "{form}");
    assert!(form.contains("To=%2B15558675310"), "{form}");
}
