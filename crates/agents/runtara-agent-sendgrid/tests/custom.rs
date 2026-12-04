// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Unit tests for custom SendGrid mail-sending capabilities (`send-email` and
//! `send-template-email`).

use std::collections::HashMap;

use serde_json::json;

use runtara_agent_sendgrid::custom::{
    GetListInput, GetListOutput, SendEmailInput, SendEmailOutput, SendTemplateEmailInput,
    decode_mail_response, parse_email_object, sender_defaults_from_connection,
};
use runtara_agent_sendgrid::kit::RawConnection;

fn base_send_email() -> SendEmailInput {
    SendEmailInput {
        _connection: None,
        to: vec!["alice@example.com".to_string()],
        subject: "Welcome".to_string(),
        text: Some("Hello Alice".to_string()),
        html: None,
        from: Some("noreply@example.com".to_string()),
        from_name: None,
        cc: None,
        bcc: None,
        reply_to: None,
        reply_to_name: None,
        attachments: None,
        categories: None,
        custom_args: None,
        headers: None,
        send_at: None,
        batch_id: None,
        asm_group_id: None,
        sandbox_mode: None,
        on_behalf_of: None,
    }
}

fn base_template_email() -> SendTemplateEmailInput {
    SendTemplateEmailInput {
        _connection: None,
        to: vec!["bob@example.com".to_string()],
        template_id: "d-0123456789abcdef0123456789abcdef".to_string(),
        dynamic_template_data: Some(json!({"first_name": "Bob", "order_id": 42})),
        subject: None,
        from: None,
        from_name: None,
        cc: None,
        bcc: None,
        reply_to: None,
        reply_to_name: None,
        attachments: None,
        categories: None,
        custom_args: None,
        headers: None,
        send_at: None,
        batch_id: None,
        asm_group_id: None,
        sandbox_mode: None,
        on_behalf_of: None,
    }
}

#[test]
fn parses_plain_and_display_name_email_addresses() {
    assert_eq!(
        parse_email_object("alice@example.com", None, "to").unwrap(),
        json!({"email": "alice@example.com"})
    );
    assert_eq!(
        parse_email_object("Alice Smith <alice@example.com>", None, "to").unwrap(),
        json!({"email": "alice@example.com", "name": "Alice Smith"})
    );
    assert_eq!(
        parse_email_object("\"Acme, Inc.\" <billing@acme.test>", None, "from").unwrap(),
        json!({"email": "billing@acme.test", "name": "Acme, Inc."})
    );
    // Explicit name override takes precedence over embedded display name.
    assert_eq!(
        parse_email_object("Old Name <a@example.com>", Some("New Name"), "from").unwrap(),
        json!({"email": "a@example.com", "name": "New Name"})
    );

    for bad in [
        "",
        "   ",
        "not-an-email",
        "Broken <no-at>",
        "Missing <open@x",
        "Alice <a@example.com>, Bob <b@example.com>",
        "Injected\r\n <a@example.com>",
        "bad\n@example.com",
    ] {
        let err = parse_email_object(bad, None, "to").unwrap_err();
        assert_eq!(err.code, "SENDGRID_INVALID_REQUEST", "input: {bad}");
    }
}

#[test]
fn send_email_builds_full_v3_mail_send_payload() {
    let mut input = base_send_email();
    input.to = vec![
        "Alice <alice@example.com>".to_string(),
        "bob@example.com".to_string(),
    ];
    input.cc = Some(vec!["cc@example.com".to_string()]);
    input.bcc = Some(vec!["bcc@example.com".to_string()]);
    input.from = Some("orders@example.com".to_string());
    input.from_name = Some("Acme Orders".to_string());
    input.reply_to = Some("support@example.com".to_string());
    input.reply_to_name = Some("Acme Support".to_string());
    input.html = Some("<p>Hello Alice</p>".to_string());
    input.attachments = Some(vec![
        json!({
            "content": "  SGVsbG8=\n",
            "filename": " hello.txt ",
            "content_type": "text/plain",
            "disposition": "attachment"
        }),
        json!({
            "content": "aW5saW5l",
            "filename": "logo.png",
            "type": "image/png",
            "disposition": "inline",
            "content_id": "logo"
        }),
    ]);
    input.categories = Some(vec!["transactional".to_string(), "welcome".to_string()]);
    input.custom_args = Some(HashMap::from([(
        "order_id".to_string(),
        "1001".to_string(),
    )]));
    input.headers = Some(HashMap::from([(
        "X-Custom-Ref".to_string(),
        "ref-9".to_string(),
    )]));
    input.send_at = Some(1_800_000_000);
    input.batch_id = Some("batch-1".to_string());
    input.asm_group_id = Some(42);
    input.sandbox_mode = Some(true);
    input.on_behalf_of = Some("subuser-eu".to_string());

    let req = input.request(&json!({})).unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/v3/mail/send");
    assert_eq!(
        req.header_pairs(),
        &[("on-behalf-of".to_string(), "subuser-eu".to_string())]
    );
    assert_eq!(
        req.body_json().unwrap(),
        json!({
            "personalizations": [{
                "to": [
                    {"email": "alice@example.com", "name": "Alice"},
                    {"email": "bob@example.com"}
                ],
                "cc": [{"email": "cc@example.com"}],
                "bcc": [{"email": "bcc@example.com"}]
            }],
            "from": {"email": "orders@example.com", "name": "Acme Orders"},
            "reply_to": {"email": "support@example.com", "name": "Acme Support"},
            "subject": "Welcome",
            "content": [
                {"type": "text/plain", "value": "Hello Alice"},
                {"type": "text/html", "value": "<p>Hello Alice</p>"}
            ],
            "attachments": [
                {
                    "content": "SGVsbG8=",
                    "filename": "hello.txt",
                    "type": "text/plain",
                    "disposition": "attachment"
                },
                {
                    "content": "aW5saW5l",
                    "filename": "logo.png",
                    "type": "image/png",
                    "disposition": "inline",
                    "content_id": "logo"
                }
            ],
            "categories": ["transactional", "welcome"],
            "custom_args": {"order_id": "1001"},
            "headers": {"X-Custom-Ref": "ref-9"},
            "send_at": 1_800_000_000,
            "batch_id": "batch-1",
            "asm": {"group_id": 42},
            "mail_settings": {"sandbox_mode": {"enable": true}}
        })
    );
}

#[test]
fn resolves_default_from_and_default_from_name_from_connection() {
    let conn_params = json!({
        "default_from": "noreply@acme.test",
        "default_from_name": "Acme Notifications"
    });

    let mut input = base_send_email();
    input.from = None;
    input.from_name = None;
    let body = input.request(&conn_params).unwrap().body_json().unwrap();
    assert_eq!(
        body["from"],
        json!({"email": "noreply@acme.test", "name": "Acme Notifications"})
    );

    // Explicit `from_name` overrides `default_from_name` when using `default_from`.
    input.from_name = Some("Billing Team".to_string());
    let body = input.request(&conn_params).unwrap().body_json().unwrap();
    assert_eq!(
        body["from"],
        json!({"email": "noreply@acme.test", "name": "Billing Team"})
    );

    // Explicit `from` does not accidentally inherit `default_from_name`.
    input.from = Some("alerts@other.test".to_string());
    input.from_name = None;
    let body = input.request(&conn_params).unwrap().body_json().unwrap();
    assert_eq!(body["from"], json!({"email": "alerts@other.test"}));

    // Omitting both `from` and `default_from` fails cleanly.
    input.from = None;
    let err = input.request(&json!({})).unwrap_err();
    assert_eq!(err.code, "SENDGRID_INVALID_REQUEST");
    assert!(err.message.contains("default_from"));
}

#[test]
fn send_email_validates_required_fields() {
    let mut empty_to = base_send_email();
    empty_to.to.clear();
    assert_eq!(
        empty_to.request(&json!({})).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );

    let mut blank_subject = base_send_email();
    blank_subject.subject = "   ".to_string();
    assert_eq!(
        blank_subject.request(&json!({})).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );

    let mut no_content = base_send_email();
    no_content.text = None;
    no_content.html = None;
    assert_eq!(
        no_content.request(&json!({})).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );

    let mut bad_attachment = base_send_email();
    bad_attachment.attachments = Some(vec![json!({
        "content": "",
        "filename": "empty.txt"
    })]);
    assert_eq!(
        bad_attachment.request(&json!({})).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );

    let mut malformed_attachment = base_send_email();
    malformed_attachment.attachments = Some(vec![json!("not-an-object")]);
    assert_eq!(
        malformed_attachment.request(&json!({})).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );
}

#[test]
fn send_template_email_builds_payload_and_validates_inputs() {
    let conn_params = json!({"default_from": "noreply@acme.test"});
    let mut input = base_template_email();
    input.subject = Some("Order #42".to_string());
    input.sandbox_mode = Some(true);

    let req = input.request(&conn_params).unwrap();
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/v3/mail/send");
    assert_eq!(
        req.body_json().unwrap(),
        json!({
            "personalizations": [{
                "to": [{"email": "bob@example.com"}],
                "dynamic_template_data": {"first_name": "Bob", "order_id": 42}
            }],
            "from": {"email": "noreply@acme.test"},
            "subject": "Order #42",
            "template_id": "d-0123456789abcdef0123456789abcdef",
            "mail_settings": {"sandbox_mode": {"enable": true}}
        })
    );

    let mut blank_template = base_template_email();
    blank_template.template_id = "  ".to_string();
    assert_eq!(
        blank_template.request(&conn_params).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );

    let mut non_object_data = base_template_email();
    non_object_data.dynamic_template_data = Some(json!(["not", "an", "object"]));
    assert_eq!(
        non_object_data.request(&conn_params).unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );
}

#[test]
fn decodes_live_and_sandbox_mail_responses() {
    let live = runtara_http::HttpResponse {
        status: 202,
        body: Vec::new(),
        headers: HashMap::from([("X-Message-Id".to_string(), "sg-msg-12345".to_string())]),
    };
    assert_eq!(
        decode_mail_response(&live, false),
        SendEmailOutput {
            message_id: Some("sg-msg-12345".to_string()),
            status_code: 202,
            sandbox: false,
        }
    );

    let sandbox = runtara_http::HttpResponse {
        status: 200,
        body: Vec::new(),
        headers: HashMap::new(),
    };
    assert_eq!(
        decode_mail_response(&sandbox, true),
        SendEmailOutput {
            message_id: None,
            status_code: 200,
            sandbox: true,
        }
    );
}

#[test]
fn reads_default_sender_from_guest_metadata_when_parameters_are_empty() {
    let conn = RawConnection {
        connection_id: "conn-1".to_string(),
        connection_subtype: None,
        integration_id: "sendgrid_api_key".to_string(),
        parameters: json!({}),
        metadata: Some(json!({
            "default_from": "noreply@acme.test",
            "default_from_name": "Acme Guest Metadata"
        })),
        rate_limit_config: None,
    };
    let defaults = sender_defaults_from_connection(&conn).expect("metadata defaults present");
    let mut input = base_send_email();
    input.from = None;
    input.from_name = None;
    let body = input.request(defaults).unwrap().body_json().unwrap();
    assert_eq!(
        body["from"],
        json!({"email": "noreply@acme.test", "name": "Acme Guest Metadata"})
    );
}

#[test]
fn send_email_and_template_use_hyphenated_on_behalf_of() {
    let mail: SendEmailInput = serde_json::from_value(json!({
        "to": ["alice@example.com"],
        "subject": "Hi",
        "text": "Body",
        "from": "noreply@example.com",
        "on-behalf-of": "subuser-mail"
    }))
    .unwrap();
    assert_eq!(mail.on_behalf_of.as_deref(), Some("subuser-mail"));

    let tpl: SendTemplateEmailInput = serde_json::from_value(json!({
        "to": ["alice@example.com"],
        "template_id": "d-123",
        "from": "noreply@example.com",
        "on-behalf-of": "subuser-tpl"
    }))
    .unwrap();
    assert_eq!(tpl.on_behalf_of.as_deref(), Some("subuser-tpl"));
}

#[test]
fn get_list_builds_request_and_deserializes_contact_sample_array() {
    let input = GetListInput {
        _connection: None,
        id: "list/1".to_string(),
        contact_sample: Some(true),
    };
    let req = input.request().unwrap();
    assert_eq!(req.method(), "GET");
    assert_eq!(req.path(), "/v3/marketing/lists/list%2F1");
    assert_eq!(
        req.query_pairs(),
        &[("contact_sample".to_string(), "true".to_string())]
    );

    let blank = GetListInput {
        _connection: None,
        id: "  ".to_string(),
        contact_sample: None,
    };
    assert_eq!(
        blank.request().unwrap_err().code,
        "SENDGRID_INVALID_REQUEST"
    );

    let sample_payload = json!({
        "id": "list-1",
        "name": "VIP Customers",
        "contact_count": 2,
        "_metadata": {"self": "https://api.sendgrid.com/v3/marketing/lists/list-1"},
        "contact_sample": [
            {
                "id": "contact-1",
                "email": "alice@example.com",
                "first_name": "Alice"
            },
            {
                "id": "contact-2",
                "email": "bob@example.com",
                "first_name": "Bob"
            }
        ]
    });
    let parsed: GetListOutput = serde_json::from_value(sample_payload).unwrap();
    assert_eq!(parsed.id.as_deref(), Some("list-1"));
    assert_eq!(parsed.contact_count, Some(2));
    let sample = parsed.contact_sample.expect("contact_sample array");
    assert_eq!(sample.len(), 2);
    assert_eq!(sample[0].email.as_deref(), Some("alice@example.com"));
    assert_eq!(sample[1].email.as_deref(), Some("bob@example.com"));
}
