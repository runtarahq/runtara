// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The agent lists what `connector.yaml` lists; messages are composed as
//! mail clients read them and read back as Gmail gives them; replies go to
//! whom they should; Google's errors map to codes a workflow can act on.

use base64::Engine as _;
use runtara_agent_gmail::kit::{self, Protocol};
use runtara_agent_gmail::{
    CreateDraftInput, GetMessageContentInput, ReplyToMessageInput, SendEmailInput, message_content,
    mime,
};
use runtara_agent_kit::testing::response;
use serde_json::{Value, json};

fn decoded_raw(request: &kit::Request) -> (Value, String) {
    let body = request.body_json().expect("a JSON body");
    let raw = body
        .pointer("/raw")
        .or_else(|| body.pointer("/message/raw"))
        .and_then(Value::as_str)
        .expect("raw")
        .to_string();
    let bytes = base64::engine::general_purpose::URL_SAFE
        .decode(raw)
        .expect("base64url");
    (body, String::from_utf8(bytes).expect("ASCII MIME"))
}

fn send_input(value: Value) -> SendEmailInput {
    serde_json::from_value(value).unwrap()
}

#[test]
fn the_agent_lists_its_capabilities_for_the_connection_type() {
    let info = runtara_agent_gmail::agent_info();
    assert_eq!(info.id, "gmail");
    assert_eq!(info.integration_ids, ["google_oauth"]);
    let ids: Vec<&str> = info.capabilities.iter().map(|c| c.id.as_str()).collect();
    for id in [
        "send-email",
        "reply-to-message",
        "create-draft",
        "get-message-content",
        "list-messages",
        "get-message",
        "modify-message",
        "batch-modify-messages",
        "trash-message",
        "untrash-message",
        "get-attachment",
        "list-threads",
        "get-thread",
        "modify-thread",
        "list-labels",
        "create-label",
        "update-label",
        "delete-label",
        "list-drafts",
        "send-draft",
        "list-history",
        "get-profile",
    ] {
        assert!(ids.contains(&id), "{id} in {ids:?}");
    }
    let send = info
        .capabilities
        .iter()
        .find(|c| c.id == "send-email")
        .unwrap();
    assert!(send.has_side_effects);
    let read = info
        .capabilities
        .iter()
        .find(|c| c.id == "get-message-content")
        .unwrap();
    assert!(!read.has_side_effects);
}

#[test]
fn a_plain_message_is_one_text_part() {
    let input = send_input(json!({
        "to": "ada@example.com, \"Babbage, Charles\" <charles@example.com>",
        "subject": "Invoice 1042",
        "text": "Hello",
    }));
    let request = input.request().unwrap();
    assert_eq!(request.method(), "POST");
    assert_eq!(request.path(), "/gmail/v1/users/me/messages/send");
    assert_eq!(request.selected_endpoint(), Some("gmail"));
    let (body, mime) = decoded_raw(&request);
    assert!(body.get("threadId").is_none());
    assert!(mime.contains("To: ada@example.com, \"Babbage, Charles\" <charles@example.com>\r\n"));
    assert!(mime.contains("Subject: Invoice 1042\r\n"));
    assert!(mime.contains("Content-Type: text/plain; charset=\"UTF-8\"\r\n"));
    assert!(mime.contains("\r\n\r\nSGVsbG8=\r\n"));
    assert!(!mime.contains("multipart"));
}

#[test]
fn text_and_html_with_an_attachment_nest_as_mail_clients_expect() {
    let pdf = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7 fake");
    let input = send_input(json!({
        "to": ["Zoë <zoe@example.com>"],
        "cc": ["copy@example.com"],
        "bcc": "hidden@example.com",
        "subject": "Faktura nr 1042 — zażółć",
        "text": "Plain",
        "html": "<p>Rich</p>",
        "attachments": [{"filename": "faktura ł.pdf", "content": pdf}],
        "thread_id": "18c0ffee",
    }));
    let (body, mime) = decoded_raw(&input.request().unwrap());
    assert_eq!(body["threadId"], "18c0ffee");
    assert!(
        mime.contains("To: =?UTF-8?B?Wm/Dqw==?= <zoe@example.com>\r\n"),
        "{mime}"
    );
    assert!(mime.contains("Cc: copy@example.com\r\n"));
    assert!(mime.contains("Bcc: hidden@example.com\r\n"));
    assert!(mime.contains("Subject: =?UTF-8?B?"));
    assert!(mime.contains("Content-Type: multipart/mixed; boundary=\"=_runtara.mixed\""));
    assert!(
        mime.contains("Content-Type: multipart/alternative; boundary=\"=_runtara.alternative\"")
    );
    assert!(mime.contains("Content-Type: application/pdf; name*=UTF-8''faktura%20%C5%82.pdf\r\n"));
    assert!(
        mime.contains("Content-Disposition: attachment; filename*=UTF-8''faktura%20%C5%82.pdf\r\n")
    );
    // The alternative is the first part of the mixed one, and both close.
    let mixed = mime.find("--=_runtara.mixed\r\n").unwrap();
    let alternative = mime.find("--=_runtara.alternative\r\n").unwrap();
    assert!(mixed < alternative);
    assert!(mime.contains("--=_runtara.alternative--\r\n"));
    assert!(mime.trim_end().ends_with("--=_runtara.mixed--"));

    // Gmail reads the message back as the parts it was given.
    let subject = mime::encode_word("Faktura nr 1042 — zażółć");
    assert!(subject.split("\r\n ").all(|word| word.len() <= 75));
}

#[test]
fn a_header_with_a_line_break_is_refused() {
    for input in [
        json!({"to": "a@example.com", "subject": "Hi\r\nBcc: victim@example.com"}),
        json!({"to": "a@example.com\nBcc: victim@example.com"}),
        json!({"to": "a@example.com", "in_reply_to": "<x>\r\nX: y"}),
        json!({"to": "a@example.com", "attachments": [{"filename": "a\r\n.txt", "content": "AA=="}]}),
    ] {
        let err = send_input(input).request().unwrap_err();
        assert_eq!(err.code, "GMAIL_INVALID_INPUT", "{err:?}");
    }
}

#[test]
fn a_message_needs_a_recipient_but_a_draft_does_not() {
    let err = send_input(json!({"subject": "x"})).request().unwrap_err();
    assert_eq!(err.code, "GMAIL_INVALID_INPUT");
    let err = send_input(json!({"to": "not-an-address"}))
        .request()
        .unwrap_err();
    assert_eq!(err.code, "GMAIL_INVALID_INPUT");

    let draft: CreateDraftInput =
        serde_json::from_value(json!({"subject": "later", "thread_id": "t1"})).unwrap();
    let request = draft.request().unwrap();
    assert_eq!(request.path(), "/gmail/v1/users/me/drafts");
    let (body, mime) = decoded_raw(&request);
    assert_eq!(body["message"]["threadId"], "t1");
    assert!(mime.contains("Subject: later\r\n"));
    assert!(!mime.contains("To:"));
}

#[test]
fn attachments_take_either_base64_alphabet_and_refuse_what_is_not() {
    let bytes = [0xfbu8, 0xff, 0xfe];
    for content in [
        base64::engine::general_purpose::STANDARD.encode(bytes),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
    ] {
        let input = send_input(
            json!({"to": "a@example.com", "attachments": [{"filename": "x.bin", "content": content}]}),
        );
        let (_, mime) = decoded_raw(&input.request().unwrap());
        assert!(mime.contains("Content-Type: application/octet-stream; name=\"x.bin\""));
        assert!(mime.contains("\r\n\r\n+//+\r\n"), "{mime}");
    }
    let err = send_input(
        json!({"to": "a@example.com", "attachments": [{"filename": "x", "content": "@@@"}]}),
    )
    .request()
    .unwrap_err();
    assert_eq!(err.code, "GMAIL_INVALID_INPUT");
    let err = send_input(json!({"to": "a@example.com", "attachments": [{"filename": "x", "content": "AA==", "content_type": "pdf"}]}))
        .request()
        .unwrap_err();
    assert_eq!(err.code, "GMAIL_INVALID_INPUT");
}

#[test]
fn a_message_over_25_mb_is_refused_before_it_is_sent() {
    let big = base64::engine::general_purpose::STANDARD.encode(vec![0u8; 26 * 1024 * 1024]);
    let err = send_input(
        json!({"to": "a@example.com", "attachments": [{"filename": "big.bin", "content": big}]}),
    )
    .request()
    .unwrap_err();
    assert_eq!(err.code, "GMAIL_MESSAGE_TOO_LARGE");
}

fn original(headers: &[(&str, &str)]) -> Value {
    json!({
        "id": "m1",
        "threadId": "t1",
        "payload": {
            "headers": headers.iter().map(|(n, v)| json!({"name": n, "value": v})).collect::<Vec<_>>(),
        },
    })
}

fn reply(input: Value, original: &Value, own: &str) -> mime::Email {
    let input: ReplyToMessageInput = serde_json::from_value(input).unwrap();
    input.reply(original, own).unwrap().0
}

#[test]
fn a_reply_answers_the_sender_in_the_thread() {
    let message = original(&[
        ("From", "Ada <ada@example.com>"),
        ("To", "Me <me@example.com>, bob@example.com"),
        ("Cc", "carol@example.com"),
        ("Subject", "Invoice 1042"),
        ("Message-ID", "<abc@mail.example.com>"),
        ("References", "<root@mail.example.com>"),
    ]);
    let input: ReplyToMessageInput =
        serde_json::from_value(json!({"message_id": "m1", "text": "Thanks"})).unwrap();
    let original_request = input.original_request().unwrap();
    assert_eq!(original_request.path(), "/gmail/v1/users/me/messages/m1");
    assert_eq!(original_request.selected_endpoint(), Some("gmail"));
    assert_eq!(
        runtara_agent_gmail::profile_request().selected_endpoint(),
        Some("gmail")
    );
    // The generated operations go to Gmail's endpoint too.
    let listed: runtara_agent_gmail::ListMessagesInput = serde_json::from_value(json!({})).unwrap();
    assert_eq!(listed.request().unwrap().selected_endpoint(), Some("gmail"));
    assert!(
        original_request
            .query_pairs()
            .contains(&("format".into(), "metadata".into()))
    );
    assert!(
        original_request
            .query_pairs()
            .contains(&("metadataHeaders".into(), "Message-ID".into()))
    );

    let (email, thread) = input.reply(&message, "ME@example.com").unwrap();
    assert_eq!(thread.as_deref(), Some("t1"));
    assert_eq!(email.to, ["Ada <ada@example.com>"]);
    assert!(email.cc.is_empty());
    assert_eq!(email.subject.as_deref(), Some("Re: Invoice 1042"));
    assert_eq!(email.in_reply_to.as_deref(), Some("<abc@mail.example.com>"));
    assert_eq!(
        email.references.as_deref(),
        Some("<root@mail.example.com> <abc@mail.example.com>")
    );

    let request = input.send_request(&message, "me@example.com").unwrap();
    let (body, mime) = decoded_raw(&request);
    assert_eq!(body["threadId"], "t1");
    assert!(mime.contains("In-Reply-To: <abc@mail.example.com>\r\n"));
}

#[test]
fn reply_all_answers_everyone_but_this_mailbox_once() {
    let message = original(&[
        ("From", "Ada <ada@example.com>"),
        (
            "To",
            "Me <me@example.com>, bob@example.com, ADA@example.com",
        ),
        ("Cc", "carol@example.com, me@example.com"),
        ("Subject", "RE: Invoice"),
        ("Message-ID", "<abc@x>"),
    ]);
    let email = reply(
        json!({"message_id": "m1", "reply_all": true, "cc": ["dave@example.com", "bob@example.com"]}),
        &message,
        "me@example.com",
    );
    assert_eq!(email.to, ["Ada <ada@example.com>", "bob@example.com"]);
    assert_eq!(email.cc, ["carol@example.com", "dave@example.com"]);
    assert_eq!(email.subject.as_deref(), Some("RE: Invoice"));
    assert_eq!(email.references.as_deref(), Some("<abc@x>"));
}

#[test]
fn a_reply_to_what_this_mailbox_sent_goes_to_its_recipients_and_reply_to_wins() {
    let sent = original(&[
        ("From", "me@example.com"),
        ("To", "ada@example.com"),
        ("Subject", "Hi"),
    ]);
    assert_eq!(
        reply(json!({"message_id": "m1"}), &sent, "me@example.com").to,
        ["ada@example.com"]
    );

    let with_reply_to = original(&[
        ("From", "noreply@shop.example.com"),
        ("Reply-To", "support@shop.example.com"),
        ("Subject", "Order"),
    ]);
    assert_eq!(
        reply(
            json!({"message_id": "m1"}),
            &with_reply_to,
            "me@example.com"
        )
        .to,
        ["support@shop.example.com"]
    );

    let to_self = original(&[("From", "me@example.com"), ("To", "me@example.com")]);
    assert_eq!(
        reply(
            json!({"message_id": "m1", "reply_all": true}),
            &to_self,
            "Me@example.com"
        )
        .to,
        ["Me@example.com"],
        "a note to self is answered to self"
    );

    let only_me = original(&[("From", "ada@example.com"), ("Reply-To", "me@example.com")]);
    let input: ReplyToMessageInput = serde_json::from_value(json!({"message_id": "m1"})).unwrap();
    assert_eq!(
        input.reply(&only_me, "me@example.com").unwrap_err().code,
        "GMAIL_INVALID_INPUT"
    );
}

fn b64url(text: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text.as_bytes())
}

#[test]
fn message_content_reads_the_part_tree() {
    let message = json!({
        "id": "m1",
        "threadId": "t1",
        "labelIds": ["INBOX", "UNREAD"],
        "snippet": "Hello",
        "internalDate": "1765880000000",
        "payload": {
            "mimeType": "multipart/mixed",
            "headers": [
                {"name": "From", "value": "Ada <ada@example.com>"},
                {"name": "to", "value": "me@example.com, \"B, C\" <bc@example.com>"},
                {"name": "Subject", "value": "Zoë's invoice"},
                {"name": "Message-Id", "value": "<abc@x>"},
            ],
            "parts": [
                {
                    "partId": "0",
                    "mimeType": "multipart/alternative",
                    "filename": "",
                    "parts": [
                        {"partId": "0.0", "mimeType": "text/plain", "filename": "",
                         "headers": [{"name": "Content-Type", "value": "text/plain; charset=\"iso-8859-1\""}],
                         "body": {"size": 4, "data": base64::engine::general_purpose::URL_SAFE.encode([b'Z', b'o', 0xeb, b'!'])}},
                        {"partId": "0.1", "mimeType": "text/html", "filename": "",
                         "body": {"size": 12, "data": b64url("<p>Zoë</p>")}},
                    ],
                },
                {"partId": "1", "mimeType": "image/png", "filename": "logo.png",
                 "headers": [{"name": "Content-Disposition", "value": "inline; filename=logo.png"},
                             {"name": "Content-ID", "value": "<logo@x>"}],
                 "body": {"size": 3, "data": "AAAA"}},
                {"partId": "2", "mimeType": "application/pdf", "filename": "invoice.pdf",
                 "headers": [{"name": "Content-Disposition", "value": "attachment; filename=invoice.pdf"}],
                 "body": {"size": 2048, "attachmentId": "ANGjdJ"}},
            ],
        },
    });
    let content = message_content(&message);
    assert_eq!(content.id, "m1");
    assert_eq!(content.thread_id.as_deref(), Some("t1"));
    assert_eq!(content.label_ids, ["INBOX", "UNREAD"]);
    assert_eq!(content.from.as_deref(), Some("Ada <ada@example.com>"));
    assert_eq!(content.to, ["me@example.com", "\"B, C\" <bc@example.com>"]);
    assert_eq!(content.subject.as_deref(), Some("Zoë's invoice"));
    assert_eq!(content.message_id_header.as_deref(), Some("<abc@x>"));
    assert_eq!(content.text.as_deref(), Some("Zoë!"));
    assert_eq!(content.html.as_deref(), Some("<p>Zoë</p>"));
    assert_eq!(content.attachments.len(), 2);
    let logo = &content.attachments[0];
    assert!(logo.inline);
    assert_eq!(logo.content_id.as_deref(), Some("logo@x"));
    assert_eq!(logo.data.as_deref(), Some("AAAA"));
    let pdf = &content.attachments[1];
    assert!(!pdf.inline);
    assert_eq!(pdf.attachment_id.as_deref(), Some("ANGjdJ"));
    assert_eq!(pdf.data, None);
    assert_eq!(pdf.size, Some(2048));
    assert_eq!(pdf.content_type.as_deref(), Some("application/pdf"));

    let request = serde_json::from_value::<GetMessageContentInput>(json!({"message_id": "m1"}))
        .unwrap()
        .request()
        .unwrap();
    assert_eq!(request.path(), "/gmail/v1/users/me/messages/m1");
    assert!(
        request
            .query_pairs()
            .contains(&("format".into(), "full".into()))
    );
}

#[test]
fn a_single_part_message_has_its_body_in_the_payload() {
    let message = json!({
        "id": "m2",
        "payload": {"mimeType": "text/plain", "filename": "", "headers": [], "body": {"size": 5, "data": b64url("plain")}},
    });
    let content = message_content(&message);
    assert_eq!(content.text.as_deref(), Some("plain"));
    assert_eq!(content.html, None);
    assert!(content.attachments.is_empty());
}

fn google_error(status: u16, reason: &str, message: &str) -> runtara_http::HttpResponse {
    let body = json!({"error": {"code": status, "message": message, "status": "X",
        "errors": [{"reason": reason, "domain": "global", "message": message}]}});
    response(
        status,
        &body.to_string(),
        &[("content-type", "application/json")],
    )
}

#[test]
fn google_errors_map_to_codes_a_workflow_can_act_on() {
    let path = "/gmail/v1/users/me/messages/m1";
    let cases = [
        (403, "rateLimitExceeded", "GMAIL_RATE_LIMITED", true),
        (403, "userRateLimitExceeded", "GMAIL_RATE_LIMITED", true),
        (429, "rateLimitExceeded", "GMAIL_RATE_LIMITED", true),
        (403, "insufficientPermissions", "GMAIL_FORBIDDEN", false),
        (403, "dailyLimitExceeded", "GMAIL_QUOTA_EXCEEDED", false),
        (403, "accessNotConfigured", "GMAIL_API_DISABLED", false),
        (404, "notFound", "GMAIL_NOT_FOUND", false),
        (
            400,
            "failedPrecondition",
            "GMAIL_FAILED_PRECONDITION",
            false,
        ),
        (400, "invalidArgument", "GMAIL_REQUEST_FAILED", false),
        (401, "authError", "GMAIL_UNAUTHORIZED", false),
        (503, "backendError", "GMAIL_UPSTREAM_ERROR", true),
    ];
    for (status, reason, code, transient) in cases {
        let err = kit::Gmail::decode_error(
            &google_error(status, reason, "Nope"),
            "GET",
            path,
            "GMAIL",
            true,
        );
        assert_eq!(err.code, code, "{status} {reason}");
        assert_eq!(
            err.category == "transient",
            transient,
            "{status} {reason}: {err:?}"
        );
        assert!(err.message.contains("Nope"), "{}", err.message);
    }
    // A missing scope says how to fix it.
    let body = json!({"error": {"code": 403, "message": "Request had insufficient authentication scopes.",
        "status": "PERMISSION_DENIED",
        "details": [{"@type": "type.googleapis.com/google.rpc.ErrorInfo", "reason": "ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}});
    let err = kit::Gmail::decode_error(
        &response(403, &body.to_string(), &[]),
        "POST",
        "/gmail/v1/users/me/messages/send",
        "GMAIL",
        false,
    );
    assert_eq!(err.code, "GMAIL_FORBIDDEN");
    assert!(err.message.contains("gmail.modify"));
}

#[test]
fn only_what_gives_the_same_result_twice_is_sent_again() {
    assert!(kit::is_repeatable("GET", "/gmail/v1/users/me/messages"));
    assert!(kit::is_repeatable(
        "POST",
        "/gmail/v1/users/me/messages/m1/modify"
    ));
    assert!(kit::is_repeatable(
        "POST",
        "/gmail/v1/users/me/threads/t1/trash"
    ));
    assert!(kit::is_repeatable(
        "POST",
        "/gmail/v1/users/me/messages/batchModify"
    ));
    assert!(!kit::is_repeatable(
        "POST",
        "/gmail/v1/users/me/messages/send"
    ));
    assert!(!kit::is_repeatable(
        "POST",
        "/gmail/v1/users/me/drafts/send"
    ));
    assert!(!kit::is_repeatable("POST", "/gmail/v1/users/me/labels"));
    // A send whose answer never came may have gone out.
    let err = kit::network_error(
        "POST",
        "/gmail/v1/users/me/messages/send",
        "GMAIL",
        "timed out",
    );
    assert_eq!(err.code, "GMAIL_OUTCOME_UNKNOWN");
}
