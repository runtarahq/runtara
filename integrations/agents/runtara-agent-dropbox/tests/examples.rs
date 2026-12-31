// Copyright (C) 2025 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Verifies the Dropbox agent's generated metadata, response fixtures, and
//! request builders (both generated RPCs and hand-written content/paging
//! capabilities).

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use runtara_agent_dropbox::kit::AgentError;
use runtara_agent_dropbox::{
    CheckSaveUrlStatusInput, CopyItemInput, CreateFolderInput, CreateFolderResult,
    CreateSharedLinkInput, DOWNLOAD_HEADER_HEADROOM_BYTES, DeleteItemInput, DeleteResult,
    DownloadFileInput, FileMetadata, FullAccount, GetCurrentAccountInput, GetMetadataInput,
    GetSpaceUsageInput, GetTemporaryLinkInput, GetTemporaryLinkResult, ListAllFilesInput,
    ListFolderContinueInput, ListFolderInput, ListFolderResult, ListRevisionsInput,
    ListRevisionsResult, ListSharedLinksInput, ListSharedLinksResult, MAX_UPLOAD_BYTES, Metadata,
    MoveItemInput, RelocationResult, RevokeSharedLinkInput, SaveUrlInput, SaveUrlJobStatus,
    SaveUrlResult, SearchFilesContinueInput, SearchFilesInput, SearchV2Result, SharedLinkMetadata,
    SpaceUsage, UploadFileInput, agent_info, collect_list_pages, decode_download_response,
    list_all_first_page_input, map_download_error, upload_timeout_ms, validate_max_entries,
};

fn block_on_ready<F: Future>(fut: F) -> F::Output {
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut pinned = pin!(fut);
    match pinned.as_mut().poll(&mut cx) {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("test future unexpectedly returned Pending"),
    }
}

fn fixture(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path).expect("fixture readable");
    serde_json::from_str(&text).expect("fixture valid JSON")
}

fn round_trip<T: DeserializeOwned + Serialize>(name: &str) -> T {
    let raw = fixture(name);
    let typed: T = serde_json::from_value(raw.clone())
        .unwrap_or_else(|e| panic!("fixture `{name}` failed to deserialize: {e}"));
    let back = serde_json::to_value(&typed)
        .unwrap_or_else(|e| panic!("fixture `{name}` failed to serialize back: {e}"));
    assert_eq!(back, raw, "fixture `{name}` lost or changed fields");
    typed
}

#[test]
fn every_fixture_round_trips_into_its_generated_type() {
    let list: ListFolderResult = round_trip("listFolder");
    assert_eq!(list.entries.as_ref().unwrap().len(), 2);
    assert_eq!(
        list.entries.as_ref().unwrap()[0]._tag.as_deref(),
        Some("file")
    );
    assert_eq!(
        list.entries.as_ref().unwrap()[1]._tag.as_deref(),
        Some("folder")
    );

    let cont: ListFolderResult = round_trip("listFolderContinue");
    assert_eq!(
        cont.entries.as_ref().unwrap()[0]._tag.as_deref(),
        Some("deleted")
    );

    let meta: Metadata = round_trip("getMetadata");
    assert_eq!(meta._tag.as_deref(), Some("file"));
    assert_eq!(meta.name.as_deref(), Some("report.txt"));

    let folder: CreateFolderResult = round_trip("createFolder");
    assert_eq!(
        folder.metadata.as_ref().unwrap().path_display.as_deref(),
        Some("/Projects/Q1")
    );

    let deleted: DeleteResult = round_trip("deleteItem");
    assert_eq!(
        deleted.metadata.as_ref().unwrap().name.as_deref(),
        Some("report.txt")
    );

    let moved: RelocationResult = round_trip("moveItem");
    assert_eq!(
        moved.metadata.as_ref().unwrap().path_display.as_deref(),
        Some("/Archive/report-final.txt")
    );

    let copied: RelocationResult = round_trip("copyItem");
    assert_eq!(
        copied.metadata.as_ref().unwrap().path_display.as_deref(),
        Some("/Archive/report-copy.txt")
    );

    let search: SearchV2Result = round_trip("searchFiles");
    assert_eq!(search.matches.as_ref().unwrap().len(), 1);
    assert_eq!(
        search.matches.as_ref().unwrap()[0]
            .metadata
            .as_ref()
            .unwrap()
            .metadata
            .as_ref()
            .unwrap()
            .name
            .as_deref(),
        Some("report.txt")
    );

    let search_cont: SearchV2Result = round_trip("searchFilesContinue");
    assert!(search_cont.matches.as_ref().unwrap().is_empty());

    let revisions: ListRevisionsResult = round_trip("listRevisions");
    assert_eq!(revisions.entries.as_ref().unwrap().len(), 1);

    let temp: GetTemporaryLinkResult = round_trip("getTemporaryLink");
    assert!(temp.link.as_deref().unwrap().starts_with("https://"));

    let save: SaveUrlResult = round_trip("saveUrl");
    assert_eq!(save._tag.as_deref(), Some("async_job_id"));
    assert!(save.async_job_id.is_some());

    let status: SaveUrlJobStatus = round_trip("checkSaveUrlStatus");
    assert_eq!(status._tag.as_deref(), Some("complete"));
    assert_eq!(status.name.as_deref(), Some("fetched.txt"));

    let link: SharedLinkMetadata = round_trip("createSharedLink");
    assert_eq!(link._tag.as_deref(), Some("file"));
    assert_eq!(
        link.link_permissions
            .as_ref()
            .unwrap()
            .resolved_visibility
            .as_ref()
            .unwrap()
            ._tag
            .as_deref(),
        Some("public")
    );

    let links: ListSharedLinksResult = round_trip("listSharedLinks");
    assert_eq!(links.links.as_ref().unwrap().len(), 1);

    let account: FullAccount = round_trip("getCurrentAccount");
    assert_eq!(
        account.account_type.as_ref().unwrap()._tag.as_deref(),
        Some("basic")
    );
    assert_eq!(
        account.root_info.as_ref().unwrap()._tag.as_deref(),
        Some("user")
    );

    let usage: SpaceUsage = round_trip("getSpaceUsage");
    assert_eq!(usage.used, Some(1_048_576));
    assert_eq!(
        usage.allocation.as_ref().unwrap()._tag.as_deref(),
        Some("individual")
    );
}

#[test]
fn undeclared_fields_pass_through_unchanged() {
    let mut raw = fixture("getMetadata");
    raw["future_dropbox_field"] = json!({"nested": true});
    let meta: Metadata = serde_json::from_value(raw.clone()).unwrap();
    assert_eq!(serde_json::to_value(&meta).unwrap(), raw);
}

#[test]
fn agent_metadata_exposes_all_capabilities_side_effects_and_typed_outputs() {
    let info = agent_info();
    assert_eq!(info.id, "dropbox");
    assert_eq!(info.name, "Dropbox");
    assert_eq!(info.integration_ids, vec!["dropbox_oauth"]);

    let by_id: BTreeMap<&str, _> = info
        .capabilities
        .iter()
        .map(|cap| (cap.id.as_str(), cap))
        .collect();

    let expected_reads = [
        "list-folder",
        "list-folder-continue",
        "get-metadata",
        "search-files",
        "search-files-continue",
        "list-revisions",
        "get-temporary-link",
        "check-save-url-status",
        "list-shared-links",
        "get-current-account",
        "get-space-usage",
        "download-file",
        "download-to-blob",
        "list-all-files",
    ];
    let expected_writes = [
        "create-folder",
        "delete-item",
        "move-item",
        "copy-item",
        "save-url",
        "create-shared-link",
        "revoke-shared-link",
        "upload-file",
        "upload-from-blob",
    ];

    assert_eq!(by_id.len(), expected_reads.len() + expected_writes.len());
    for id in expected_reads {
        let cap = by_id
            .get(id)
            .unwrap_or_else(|| panic!("missing read capability `{id}`"));
        assert!(!cap.has_side_effects, "`{id}` should be a read");
        assert!(cap.rate_limited, "`{id}` should be rate_limited");
    }
    for id in expected_writes {
        let cap = by_id
            .get(id)
            .unwrap_or_else(|| panic!("missing write capability `{id}`"));
        assert!(cap.has_side_effects, "`{id}` should have side_effects");
        assert!(cap.rate_limited, "`{id}` should be rate_limited");
    }

    // Verify nested output metadata resolves for both generated and custom capabilities.
    let download_fields = by_id["download-file"]
        .output
        .fields
        .as_ref()
        .expect("DownloadFileOutput fields");
    let metadata_field = download_fields
        .iter()
        .find(|f| f.name == "metadata")
        .expect("metadata field on download-file");
    assert!(
        metadata_field
            .fields
            .as_ref()
            .is_some_and(|fields| fields.iter().any(|f| f.name == "rev")),
        "download-file.metadata should resolve FileMetadata fields"
    );

    let list_all_fields = by_id["list-all-files"]
        .output
        .fields
        .as_ref()
        .expect("ListAllFilesOutput fields");
    assert!(list_all_fields.iter().any(|f| f.name == "entries"));
    assert!(list_all_fields.iter().any(|f| f.name == "truncated"));

    // Verify custom capability JSON default values parse cleanly (not dropped to None).
    let upload_mode = by_id["upload-file"]
        .inputs
        .iter()
        .find(|f| f.name == "mode")
        .expect("upload-file.mode input");
    assert_eq!(upload_mode.default_value, Some(json!("add")));
    let upload_b64 = by_id["upload-file"]
        .inputs
        .iter()
        .find(|f| f.name == "is_base64")
        .expect("upload-file.is_base64 input");
    assert_eq!(upload_b64.default_value, Some(json!(true)));

    let list_all_path = by_id["list-all-files"]
        .inputs
        .iter()
        .find(|f| f.name == "path")
        .expect("list-all-files.path input");
    assert_eq!(list_all_path.default_value, Some(json!("")));
    let list_all_max = by_id["list-all-files"]
        .inputs
        .iter()
        .find(|f| f.name == "max_entries")
        .expect("list-all-files.max_entries input");
    assert_eq!(list_all_max.default_value, Some(json!(1000)));
}

#[test]
fn void_rpc_requests_send_no_body_and_no_content_type() {
    for req in [
        GetCurrentAccountInput { _connection: None }
            .request()
            .unwrap(),
        GetSpaceUsageInput { _connection: None }.request().unwrap(),
    ] {
        assert_eq!(req.method(), "POST");
        assert!(req.body_bytes().is_none(), "Void RPC must omit body");
        assert!(
            req.content_type().is_none(),
            "Void RPC must omit Content-Type so Dropbox does not expect JSON"
        );
    }
}

#[test]
fn generated_rpc_request_builders_match_dropbox_wire_shapes() {
    let list_req = ListFolderInput {
        _connection: None,
        path: String::new(),
        recursive: Some(false),
        include_deleted: None,
        include_has_explicit_shared_members: None,
        include_mounted_folders: None,
        limit: Some(50),
        shared_link: None,
        include_non_downloadable_files: None,
    }
    .request()
    .unwrap();
    assert_eq!(list_req.method(), "POST");
    assert_eq!(list_req.path(), "/2/files/list_folder");
    assert_eq!(list_req.content_type(), Some("application/json"));
    assert_eq!(
        list_req.body_json(),
        Some(json!({"path": "", "recursive": false, "limit": 50}))
    );

    let move_req = MoveItemInput {
        _connection: None,
        from_path: "/a.txt".into(),
        to_path: "/b.txt".into(),
        autorename: Some(true),
        allow_ownership_transfer: None,
    }
    .request()
    .unwrap();
    assert_eq!(move_req.path(), "/2/files/move_v2");
    assert_eq!(
        move_req.body_json(),
        Some(json!({"from_path": "/a.txt", "to_path": "/b.txt", "autorename": true}))
    );

    let revoke_req = RevokeSharedLinkInput {
        _connection: None,
        url: "https://www.dropbox.com/scl/fi/abc/file.txt?dl=0".into(),
    }
    .request()
    .unwrap();
    assert_eq!(revoke_req.path(), "/2/sharing/revoke_shared_link");
    assert_eq!(
        revoke_req.body_json(),
        Some(json!({"url": "https://www.dropbox.com/scl/fi/abc/file.txt?dl=0"}))
    );

    // Smoke-build the remaining generated requests so every struct stays wired.
    assert_eq!(
        ListFolderContinueInput {
            _connection: None,
            cursor: "cur".into()
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/list_folder/continue"
    );
    assert_eq!(
        GetMetadataInput {
            _connection: None,
            path: "/a.txt".into(),
            include_deleted: None,
            include_has_explicit_shared_members: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/get_metadata"
    );
    assert_eq!(
        CreateFolderInput {
            _connection: None,
            path: "/folder".into(),
            autorename: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/create_folder_v2"
    );
    assert_eq!(
        DeleteItemInput {
            _connection: None,
            path: "/a.txt".into(),
            parent_rev: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/delete_v2"
    );
    assert_eq!(
        CopyItemInput {
            _connection: None,
            from_path: "/a.txt".into(),
            to_path: "/b.txt".into(),
            autorename: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/copy_v2"
    );
    assert_eq!(
        SearchFilesInput {
            _connection: None,
            query: "report".into(),
            options: None,
            match_field_options: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/search_v2"
    );
    assert_eq!(
        SearchFilesContinueInput {
            _connection: None,
            cursor: "cur".into(),
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/search/continue_v2"
    );
    assert_eq!(
        ListRevisionsInput {
            _connection: None,
            path: "/a.txt".into(),
            mode: None,
            limit: None,
            before_rev: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/list_revisions"
    );
    assert_eq!(
        GetTemporaryLinkInput {
            _connection: None,
            path: "/a.txt".into(),
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/get_temporary_link"
    );
    assert_eq!(
        SaveUrlInput {
            _connection: None,
            path: "/a.txt".into(),
            url: "https://example.com/a.txt".into(),
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/save_url"
    );
    assert_eq!(
        CheckSaveUrlStatusInput {
            _connection: None,
            async_job_id: "dbjid:1".into(),
        }
        .request()
        .unwrap()
        .path(),
        "/2/files/save_url/check_job_status"
    );
    assert_eq!(
        CreateSharedLinkInput {
            _connection: None,
            path: "/a.txt".into(),
            settings: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/sharing/create_shared_link_with_settings"
    );
    assert_eq!(
        ListSharedLinksInput {
            _connection: None,
            path: None,
            cursor: None,
            direct_only: None,
        }
        .request()
        .unwrap()
        .path(),
        "/2/sharing/list_shared_links"
    );
}

#[test]
fn upload_file_request_targets_content_endpoint_and_escapes_unicode_header() {
    let req = UploadFileInput {
        _connection: None,
        path: "/Документи/café.txt".into(),
        content: "hello dropbox".into(),
        is_base64: Some(false),
        mode: Some("update".into()),
        update_rev: Some("015e9c2a".into()),
        autorename: Some(true),
        mute: Some(true),
        strict_conflict: None,
        client_modified: None,
    }
    .request()
    .unwrap();

    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/2/files/upload");
    assert_eq!(req.selected_endpoint(), Some("content"));
    assert_eq!(req.content_type(), Some("application/octet-stream"));
    assert_eq!(req.body_bytes(), Some(b"hello dropbox".as_slice()));

    let (_, header_val) = req
        .header_pairs()
        .iter()
        .find(|(k, _)| k == "Dropbox-API-Arg")
        .expect("Dropbox-API-Arg header");
    assert!(
        header_val.is_ascii(),
        "Dropbox-API-Arg header must be strict ASCII: {header_val}"
    );
    let parsed: Value = serde_json::from_str(header_val).unwrap();
    assert_eq!(parsed["path"], "/Документи/café.txt");
    assert_eq!(
        parsed["mode"],
        json!({".tag": "update", "update": "015e9c2a"})
    );
    assert_eq!(parsed["autorename"], true);
    assert_eq!(parsed["mute"], true);
}

#[test]
fn upload_file_validates_path_base64_and_mode_before_network() {
    let base = || UploadFileInput {
        _connection: None,
        path: "/ok.txt".into(),
        content: "aGVsbG8=".into(),
        is_base64: Some(true),
        mode: None,
        update_rev: None,
        autorename: None,
        mute: None,
        strict_conflict: None,
        client_modified: None,
    };

    // Valid base64 decodes cleanly.
    let ok = base().request().unwrap();
    assert_eq!(ok.body_bytes(), Some(b"hello".as_slice()));

    let mut bad_path = base();
    bad_path.path = "no-leading-slash.txt".into();
    assert_eq!(
        bad_path.request().err().unwrap().code,
        "DROPBOX_INVALID_PATH"
    );

    // Leading whitespace is rejected explicitly rather than silently trimmed.
    let mut leading_ws = base();
    leading_ws.path = " /reports/final.txt".into();
    assert_eq!(
        leading_ws.request().err().unwrap().code,
        "DROPBOX_INVALID_PATH"
    );

    // Valid id: and ns: WritePathOrId targets are accepted and preserved verbatim.
    for valid_path in [
        "/reports/final.txt ",
        "id:a4ayc_80_OEAAAAAAAAAXw",
        "ns:12345/docs/report.txt",
        "ns:12345",
    ] {
        let mut input = base();
        input.path = valid_path.into();
        let req = input.request().unwrap_or_else(|e| {
            panic!(
                "expected `{valid_path}` to be accepted, got {}: {}",
                e.code, e.message
            )
        });
        let (_, arg) = req
            .header_pairs()
            .iter()
            .find(|(k, _)| k == "Dropbox-API-Arg")
            .unwrap();
        let parsed: Value = serde_json::from_str(arg).unwrap();
        assert_eq!(parsed["path"], valid_path);
    }

    // Bare id: and non-numeric ns: prefixes are rejected.
    for invalid_path in ["", "id:", "ns:", "ns:abc/file.txt", "ns:123abc/file.txt"] {
        let mut input = base();
        input.path = invalid_path.into();
        assert_eq!(
            input.request().err().unwrap().code,
            "DROPBOX_INVALID_PATH",
            "expected `{invalid_path}` to be rejected"
        );
    }

    // Upload timeout scales from 60 s up to 120 s (host MAX_TIMEOUT) with body size.
    assert_eq!(upload_timeout_ms(0), 60_000);
    assert_eq!(upload_timeout_ms(10 * 1024 * 1024), 70_000);
    assert_eq!(upload_timeout_ms(50 * 1024 * 1024), 110_000);
    assert_eq!(upload_timeout_ms(MAX_UPLOAD_BYTES), 120_000);
    assert_eq!(upload_timeout_ms(MAX_UPLOAD_BYTES * 2), 120_000);
    assert_eq!(ok.configured_timeout_ms(), 60_000);

    let mut bad_b64 = base();
    bad_b64.content = "!!!not-base64!!!".into();
    assert_eq!(
        bad_b64.request().err().unwrap().code,
        "DROPBOX_INVALID_BASE64"
    );

    let mut missing_rev = base();
    missing_rev.mode = Some("update".into());
    assert_eq!(
        missing_rev.request().err().unwrap().code,
        "DROPBOX_INVALID_REQUEST"
    );

    let mut bad_mode = base();
    bad_mode.mode = Some("append".into());
    assert_eq!(
        bad_mode.request().err().unwrap().code,
        "DROPBOX_INVALID_REQUEST"
    );
}

#[test]
fn download_file_request_and_response_decoding() {
    let (req, limit) = DownloadFileInput {
        _connection: None,
        path: "/Documents/café.txt".into(),
        as_text: Some(true),
        max_bytes: Some(1024),
    }
    .request()
    .unwrap();
    assert_eq!(limit, 1024);
    assert_eq!(
        req.max_response_bytes_limit(),
        Some(1024 + DOWNLOAD_HEADER_HEADROOM_BYTES)
    );
    assert_eq!(req.method(), "POST");
    assert_eq!(req.path(), "/2/files/download");
    assert_eq!(req.selected_endpoint(), Some("content"));
    assert!(req.body_bytes().is_none());
    assert!(req.content_type().is_none());
    let (_, arg) = req
        .header_pairs()
        .iter()
        .find(|(k, _)| k == "Dropbox-API-Arg")
        .unwrap();
    assert!(arg.is_ascii());

    // Trailing whitespace in download paths is preserved verbatim (matching get-metadata).
    let (ws_req, _) = DownloadFileInput {
        _connection: None,
        path: "/reports/final.txt ".into(),
        as_text: None,
        max_bytes: None,
    }
    .request()
    .unwrap();
    let (_, ws_arg) = ws_req
        .header_pairs()
        .iter()
        .find(|(k, _)| k == "Dropbox-API-Arg")
        .unwrap();
    let ws_parsed: Value = serde_json::from_str(ws_arg).unwrap();
    assert_eq!(ws_parsed["path"], "/reports/final.txt ");

    let meta_json = serde_json::to_string(&FileMetadata {
        name: Some("café.txt".into()),
        size: Some(5),
        rev: Some("rev123".into()),
        ..Default::default()
    })
    .unwrap();

    let resp = runtara_http::HttpResponse {
        status: 200,
        body: b"hello".to_vec(),
        headers: HashMap::from([("dropbox-api-result".into(), meta_json.clone())]),
    };
    let as_b64 = decode_download_response(&resp, 1024, false).unwrap();
    assert_eq!(as_b64.content, "aGVsbG8=");
    assert_eq!(as_b64.size, 5);
    assert_eq!(as_b64.metadata.rev.as_deref(), Some("rev123"));

    let as_txt = decode_download_response(&resp, 1024, true).unwrap();
    assert_eq!(as_txt.content, "hello");

    let binary_resp = runtara_http::HttpResponse {
        status: 200,
        body: vec![0xff, 0xfe, 0x00],
        headers: HashMap::from([("dropbox-api-result".into(), meta_json)]),
    };
    assert_eq!(
        decode_download_response(&binary_resp, 1024, true)
            .unwrap_err()
            .code,
        "DROPBOX_INVALID_UTF8"
    );
    assert_eq!(
        decode_download_response(&binary_resp, 2, false)
            .unwrap_err()
            .code,
        "DROPBOX_DOWNLOAD_TOO_LARGE"
    );

    let no_header_resp = runtara_http::HttpResponse {
        status: 200,
        body: b"hi".to_vec(),
        headers: HashMap::new(),
    };
    assert_eq!(
        decode_download_response(&no_header_resp, 1024, false)
            .unwrap_err()
            .code,
        "DROPBOX_INVALID_RESPONSE"
    );

    let bad_header_resp = runtara_http::HttpResponse {
        status: 200,
        body: b"hi".to_vec(),
        headers: HashMap::from([("dropbox-api-result".into(), "{not-json".into())]),
    };
    assert_eq!(
        decode_download_response(&bad_header_resp, 1024, false)
            .unwrap_err()
            .code,
        "DROPBOX_INVALID_RESPONSE"
    );

    let remapped = map_download_error(
        AgentError::permanent("DROPBOX_RESPONSE_TOO_LARGE", "too large"),
        2048,
    );
    assert_eq!(remapped.code, "DROPBOX_DOWNLOAD_TOO_LARGE");
    assert_eq!(remapped.category, "permanent");
    assert!(remapped.message.contains("2048"));

    let passthrough = map_download_error(AgentError::permanent("DROPBOX_NOT_FOUND", "missing"), 64);
    assert_eq!(passthrough.code, "DROPBOX_NOT_FOUND");
}

#[test]
fn upload_file_supports_add_overwrite_empty_and_optional_flags() {
    let add_req = UploadFileInput {
        _connection: None,
        path: "/Docs/empty.bin".into(),
        content: "".into(),
        is_base64: Some(true),
        mode: None,
        update_rev: None,
        autorename: None,
        mute: None,
        strict_conflict: Some(true),
        client_modified: Some("2026-01-15T10:30:00Z".into()),
    }
    .request()
    .unwrap();
    assert_eq!(add_req.body_bytes(), Some(&[][..]));
    let (_, arg) = add_req
        .header_pairs()
        .iter()
        .find(|(k, _)| k == "Dropbox-API-Arg")
        .unwrap();
    let parsed: Value = serde_json::from_str(arg).unwrap();
    assert_eq!(parsed["mode"], "add");
    assert_eq!(parsed["strict_conflict"], true);
    assert_eq!(parsed["client_modified"], "2026-01-15T10:30:00Z");

    let overwrite_req = UploadFileInput {
        _connection: None,
        path: "/Docs/note.txt".into(),
        content: "hello".into(),
        is_base64: Some(false),
        mode: Some("overwrite".into()),
        update_rev: None,
        autorename: Some(false),
        mute: Some(true),
        strict_conflict: None,
        client_modified: None,
    }
    .request()
    .unwrap();
    assert_eq!(overwrite_req.body_bytes(), Some(&b"hello"[..]));
    let (_, ow_arg) = overwrite_req
        .header_pairs()
        .iter()
        .find(|(k, _)| k == "Dropbox-API-Arg")
        .unwrap();
    let parsed_ow: Value = serde_json::from_str(ow_arg).unwrap();
    assert_eq!(parsed_ow["mode"], "overwrite");
    assert_eq!(parsed_ow["mute"], true);
}

#[test]
fn download_and_list_all_validate_limits() {
    assert_eq!(
        DownloadFileInput {
            _connection: None,
            path: "".into(),
            as_text: None,
            max_bytes: None,
        }
        .request()
        .err()
        .unwrap()
        .code,
        "DROPBOX_INVALID_PATH"
    );
    assert_eq!(
        DownloadFileInput {
            _connection: None,
            path: "/a.txt".into(),
            as_text: None,
            max_bytes: Some(0),
        }
        .request()
        .err()
        .unwrap()
        .code,
        "DROPBOX_INVALID_DOWNLOAD_LIMIT"
    );
    assert_eq!(
        DownloadFileInput {
            _connection: None,
            path: "/a.txt".into(),
            as_text: None,
            max_bytes: Some(5 * 1024 * 1024 + 1),
        }
        .request()
        .err()
        .unwrap()
        .code,
        "DROPBOX_INVALID_DOWNLOAD_LIMIT"
    );

    assert_eq!(validate_max_entries(None).unwrap(), 1_000);
    assert_eq!(validate_max_entries(Some(250)).unwrap(), 250);
    assert_eq!(
        validate_max_entries(Some(0)).unwrap_err().code,
        "DROPBOX_INVALID_REQUEST"
    );
    assert_eq!(
        validate_max_entries(Some(10_001)).unwrap_err().code,
        "DROPBOX_INVALID_REQUEST"
    );

    // Ensure ListAllFilesInput defaults path to "" and clamps first page limit to 2000.
    let parsed: ListAllFilesInput = serde_json::from_value(json!({})).unwrap();
    assert!(parsed.path.is_none());
    let first = list_all_first_page_input(&parsed, 5_000);
    assert_eq!(first.path, "");
    assert_eq!(first.limit, Some(2_000));
    let small = list_all_first_page_input(&parsed, 50);
    assert_eq!(small.limit, Some(50));
}

fn entry(name: &str) -> Metadata {
    Metadata {
        _tag: Some("file".into()),
        name: Some(name.into()),
        ..Default::default()
    }
}

#[test]
fn list_all_files_pagination_accumulates_truncates_and_guards_edges() {
    // 1. Multi-page accumulation until has_more=false.
    let p1 = ListFolderResult {
        entries: Some(vec![entry("a.txt"), entry("b.txt")]),
        cursor: Some("cur-1".into()),
        has_more: Some(true),
        ..Default::default()
    };
    let mut seen_cursors = Vec::new();
    let mut pages = std::collections::VecDeque::from([
        ListFolderResult {
            entries: Some(vec![entry("c.txt")]),
            cursor: Some("cur-2".into()),
            has_more: Some(true),
            ..Default::default()
        },
        ListFolderResult {
            entries: Some(vec![entry("d.txt")]),
            cursor: Some("cur-3".into()),
            has_more: Some(false),
            ..Default::default()
        },
    ]);
    let all = block_on_ready(collect_list_pages(p1, 10, 10, |cur| {
        seen_cursors.push(cur);
        let next = pages.pop_front().unwrap();
        async move { Ok(next) }
    }))
    .unwrap();
    assert_eq!(seen_cursors, vec!["cur-1", "cur-2"]);
    assert_eq!(all.count, 4);
    assert_eq!(all.cursor, "cur-3");
    assert!(!all.has_more);
    assert!(!all.truncated);

    // 2. Truncation keeps the whole last page so cursor stays aligned for list-folder-continue.
    let p1_trunc = ListFolderResult {
        entries: Some(vec![entry("1.txt"), entry("2.txt")]),
        cursor: Some("cur-a".into()),
        has_more: Some(true),
        ..Default::default()
    };
    let trunc = block_on_ready(collect_list_pages(p1_trunc, 3, 10, |cur| {
        assert_eq!(cur, "cur-a");
        async move {
            Ok(ListFolderResult {
                entries: Some(vec![entry("3.txt"), entry("4.txt")]),
                cursor: Some("cur-b".into()),
                has_more: Some(true),
                ..Default::default()
            })
        }
    }))
    .unwrap();
    assert_eq!(trunc.count, 4);
    assert_eq!(trunc.cursor, "cur-b");
    assert!(trunc.has_more);
    assert!(trunc.truncated);

    // 3. Page-cap exhaustion stops and reports truncated=true.
    let empty_p1 = ListFolderResult {
        entries: Some(vec![]),
        cursor: Some("loop-1".into()),
        has_more: Some(true),
        ..Default::default()
    };
    let mut calls = 0usize;
    let capped = block_on_ready(collect_list_pages(empty_p1, 100, 3, |_| {
        calls += 1;
        async move {
            Ok(ListFolderResult {
                entries: Some(vec![]),
                cursor: Some(format!("loop-{}", calls + 1)),
                has_more: Some(true),
                ..Default::default()
            })
        }
    }))
    .unwrap();
    assert_eq!(calls, 2); // page 1 + 2 follow-up pages = 3 total pages
    assert!(capped.has_more);
    assert!(capped.truncated);

    // 4. Empty cursor with has_more=true fails with DROPBOX_INVALID_RESPONSE (page 1 & page 2).
    let bad_p1 = ListFolderResult {
        entries: Some(vec![entry("a.txt")]),
        cursor: None,
        has_more: Some(true),
        ..Default::default()
    };
    let err1 = block_on_ready(collect_list_pages(bad_p1, 10, 10, |_| async {
        unreachable!("must not fetch with empty cursor")
    }))
    .unwrap_err();
    assert_eq!(err1.code, "DROPBOX_INVALID_RESPONSE");

    let good_p1 = ListFolderResult {
        entries: Some(vec![entry("a.txt")]),
        cursor: Some("ok-cur".into()),
        has_more: Some(true),
        ..Default::default()
    };
    let err2 = block_on_ready(collect_list_pages(good_p1, 10, 10, |_| async {
        Ok(ListFolderResult {
            entries: Some(vec![entry("b.txt")]),
            cursor: Some(String::new()),
            has_more: Some(true),
            ..Default::default()
        })
    }))
    .unwrap_err();
    assert_eq!(err2.code, "DROPBOX_INVALID_RESPONSE");
}
