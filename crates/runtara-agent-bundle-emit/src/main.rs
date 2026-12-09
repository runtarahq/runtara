//! `emit-meta` — walks every runtara-agent-* crate's macro-emitted statics and
//! writes a sibling `runtara_agent_<id>.meta.json` next to each `.wasm` in the
//! output directory.
//!
//! Usage:
//!     emit-meta <output-dir>
//!
//! Example:
//!     emit-meta target/wasm32-wasip2/release
//!
//! Run by `scripts/build-agent-components.sh` after `cargo component build`.
//! The agent dispatcher loads each pair (`.wasm` + `.meta.json`) at boot.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use runtara_dsl::agent_meta::AgentInfo;

/// One entry per migrated agent. The wasm filename is derived from the agent
/// id (with hyphens converted to underscores by cargo-component, e.g.
/// `azure-blob-storage` → `runtara_agent_azure_blob_storage.wasm`).
fn agents() -> Vec<(&'static str, AgentInfo)> {
    vec![
        ("ai-tools", runtara_agent_ai_tools::agent_info()),
        (
            "azure-blob-storage",
            runtara_agent_azure_blob_storage::agent_info(),
        ),
        ("bedrock", runtara_agent_bedrock::agent_info()),
        ("bigcommerce", runtara_agent_bigcommerce::agent_info()),
        ("braintree", runtara_agent_braintree::agent_info()),
        ("compression", runtara_agent_compression::agent_info()),
        ("control", runtara_agent_control::agent_info()),
        ("conversation", runtara_agent_conversation::agent_info()),
        ("crypto", runtara_agent_crypto::agent_info()),
        ("csv", runtara_agent_csv::agent_info()),
        ("dropbox", runtara_agent_dropbox::agent_info()),
        ("ebay", runtara_agent_ebay::agent_info()),
        ("freshbooks", runtara_agent_freshbooks::agent_info()),
        ("freshdesk", runtara_agent_freshdesk::agent_info()),
        ("http", runtara_agent_http::agent_info()),
        ("hubspot", runtara_agent_hubspot::agent_info()),
        ("quickbooks", runtara_agent_quickbooks::agent_info()),
        ("mailgun", runtara_agent_mailgun::agent_info()),
        ("jira", runtara_agent_jira::agent_info()),
        ("magento", runtara_agent_magento::agent_info()),
        ("mcp", runtara_agent_mcp::agent_info()),
        ("object-model", runtara_agent_object_model::agent_info()),
        ("openai", runtara_agent_openai::agent_info()),
        ("paypal", runtara_agent_paypal::agent_info()),
        ("pipedrive", runtara_agent_pipedrive::agent_info()),
        ("prestashop", runtara_agent_prestashop::agent_info()),
        ("s3-storage", runtara_agent_s3_storage::agent_info()),
        ("sendgrid", runtara_agent_sendgrid::agent_info()),
        ("sqs", runtara_agent_sqs::agent_info()),
        ("sharepoint", runtara_agent_sharepoint::agent_info()),
        ("shippo", runtara_agent_shippo::agent_info()),
        ("shopify", runtara_agent_shopify::agent_info()),
        ("shopware", runtara_agent_shopware::agent_info()),
        ("slack", runtara_agent_slack::agent_info()),
        ("slack-web-api", runtara_agent_slack_web_api::agent_info()),
        ("teams", runtara_agent_teams::agent_info()),
        ("stripe", runtara_agent_stripe::agent_info()),
        ("text", runtara_agent_text::agent_info()),
        ("transform", runtara_agent_transform::agent_info()),
        ("twilio", runtara_agent_twilio::agent_info()),
        ("ups", runtara_agent_ups::agent_info()),
        ("utils", runtara_agent_utils::agent_info()),
        // Test-only (never staged); see crates/runtara-agent-testkit.
        ("testkit", runtara_agent_testkit::agent_info()),
        ("woocommerce", runtara_agent_woocommerce::agent_info()),
        ("xero", runtara_agent_xero::agent_info()),
        ("xlsx", runtara_agent_xlsx::agent_info()),
        ("xml", runtara_agent_xml::agent_info()),
        ("zapier", runtara_agent_zapier::agent_info()),
        ("zendesk", runtara_agent_zendesk::agent_info()),
        ("zoho-crm", runtara_agent_zoho_crm::agent_info()),
        // Subsequent agents are added here as they migrate to the macro-derived
        // metadata path.
    ]
}

fn meta_path_for(out_dir: &Path, agent_id: &str) -> PathBuf {
    let filename = format!("runtara_agent_{}.meta.json", agent_id.replace('-', "_"));
    out_dir.join(filename)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 2 {
        eprintln!("usage: emit-meta <output-dir>");
        std::process::exit(2);
    }
    let out_dir = PathBuf::from(&args[1]);
    if !out_dir.is_dir() {
        anyhow::bail!("output directory does not exist: {}", out_dir.display());
    }

    let mut written = 0usize;
    for (agent_id, info) in agents() {
        let path = meta_path_for(&out_dir, agent_id);
        let json = serde_json::to_string_pretty(&info)
            .with_context(|| format!("serialize AgentInfo for `{agent_id}`"))?;
        std::fs::write(&path, json)
            .with_context(|| format!("write meta.json for `{agent_id}` to {}", path.display()))?;
        written += 1;
        eprintln!("  wrote {}", path.display());
    }

    eprintln!(
        "✓ Emitted {written} meta.json file(s) into {}",
        out_dir.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    //! Every agent's capability outputs are compact (each nested object type
    //! defined once and referred to by name) and expand to exactly the
    //! schemas the agents had when they were written inline.

    use super::*;
    use runtara_dsl::agent_meta::FieldTypeInfo;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    /// `<agent id> <sha256 of its expanded AgentInfo's JSON>`, one per line:
    /// the schemas as they were inline. An agent whose schema changes on
    /// purpose updates its line: `UPDATE_SCHEMA_DIGESTS=1 cargo test -p
    /// runtara-agent-bundle-emit`.
    const DIGESTS: &str = include_str!("../tests/expanded_schema_digests.txt");

    /// No agent's catalog entry is larger than this.
    const MAX_META_JSON_BYTES: usize = 1024 * 1024;

    fn expanded_digests() -> BTreeMap<&'static str, String> {
        agents()
            .into_iter()
            .map(|(id, info)| {
                let json = serde_json::to_vec(&info.expanded()).unwrap();
                (id, format!("{:x}", Sha256::digest(&json)))
            })
            .collect()
    }

    #[test]
    fn expanded_schemas_are_what_they_were() {
        let actual = expanded_digests();
        if std::env::var_os("UPDATE_SCHEMA_DIGESTS").is_some() {
            let lines: String = actual
                .iter()
                .map(|(id, digest)| format!("{id} {digest}\n"))
                .collect();
            let path =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/expanded_schema_digests.txt");
            std::fs::write(path, lines).unwrap();
            return;
        }
        let expected: BTreeMap<&str, String> = DIGESTS
            .lines()
            .filter_map(|line| line.split_once(' '))
            .map(|(id, digest)| (id, digest.to_string()))
            .collect();
        let changed: Vec<&str> = actual
            .iter()
            .filter(|(id, digest)| expected.get(*id) != Some(digest))
            .map(|(id, _)| *id)
            .chain(
                expected
                    .keys()
                    .filter(|id| !actual.contains_key(*id))
                    .copied(),
            )
            .collect();
        assert!(
            changed.is_empty(),
            "the expanded schemas of {changed:?} changed; if on purpose, \
             UPDATE_SCHEMA_DIGESTS=1 cargo test -p runtara-agent-bundle-emit"
        );
    }

    #[test]
    fn every_agent_s_metadata_is_compact() {
        for (id, info) in agents() {
            let size = serde_json::to_vec(&info).unwrap().len();
            assert!(
                size <= MAX_META_JSON_BYTES,
                "{id}'s metadata is {size} bytes, over {MAX_META_JSON_BYTES}"
            );
        }
    }

    /// With `RUNTARA_SCHEMA_BASELINE_DIR` set to a directory of `emit-meta`
    /// output (from any revision, compact or inline), each agent there
    /// expands to what this revision's does, capability by capability.
    #[test]
    fn expanded_schemas_match_a_baseline_directory() {
        let Some(dir) = std::env::var_os("RUNTARA_SCHEMA_BASELINE_DIR") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let mut compared = 0;
        for (id, info) in agents() {
            let Ok(bytes) = std::fs::read(meta_path_for(&dir, id)) else {
                continue;
            };
            // Compared as JSON: a round trip through `AgentInfo` would drop
            // what it reads as absent (an input's `"default": null`).
            let mut baseline: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            for capability in baseline["capabilities"].as_array_mut().unwrap() {
                let output: FieldTypeInfo =
                    serde_json::from_value(capability["output"].take()).unwrap();
                capability["output"] = serde_json::to_value(output.expanded()).unwrap();
            }
            let current = serde_json::to_value(info.expanded()).unwrap();
            for (before, now) in baseline["capabilities"]
                .as_array()
                .unwrap()
                .iter()
                .zip(current["capabilities"].as_array().unwrap())
            {
                assert_eq!(before, now, "{id}/{}", now["id"]);
            }
            assert_eq!(baseline, current, "{id}");
            compared += 1;
        }
        assert!(compared > 0, "no meta.json in {}", dir.display());
    }
}
