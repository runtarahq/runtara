// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Moving a connection type out of runtara, provably.
//!
//! ```text
//! connection_conformance skeleton <id>       a declaration's start, from the compiled descriptor
//! connection_conformance golden <dir>...     write <dir>/conformance.json from the compiled type
//! connection_conformance record <dir>...     write <dir>/conformance.json from a declared type
//! connection_conformance check <dir>...      the declaration in <dir> describes as conformance.json
//! ```
//!
//! `<dir>` holds `connection.json` (the declaration) and `samples.json`
//! (`{"samples": [params…], "probes": [{"method", "path"}…]}`, and
//! `"accepted": [{"params", "reason"}…]`: parameters on which the
//! declaration is deliberately stricter than the compiled type was, kept
//! with why and not compared). While the
//! compiled type exists, `check` registers the declaration under another id
//! and compares it with the compiled type live as well.
//!
//! Run with `--features test-util`.

use std::path::{Path, PathBuf};

use runtara_connections::conformance::{self, Probe};
use runtara_dsl::declared_connection::DeclaredConnectionType;
use serde_json::{Value, json};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("skeleton") if args.len() == 2 => skeleton(&args[1]),
        Some("golden") if args.len() >= 2 => {
            args[1..].iter().try_for_each(|dir| golden(Path::new(dir)))
        }
        Some("record") if args.len() >= 2 => {
            args[1..].iter().try_for_each(|dir| record(Path::new(dir)))
        }
        Some("check") if args.len() >= 2 => {
            let mut failed = 0;
            for dir in &args[1..] {
                if let Err(error) = check(Path::new(dir)) {
                    eprintln!("✗ {dir}: {error}");
                    failed += 1;
                } else {
                    eprintln!("✓ {dir}");
                }
            }
            if failed > 0 {
                Err(format!("{failed} failed"))
            } else {
                Ok(())
            }
        }
        _ => Err(
            "usage: connection_conformance skeleton <id> | golden <dir>... | record <dir>... | check <dir>..."
                .into(),
        ),
    };
    if let Err(error) = result {
        eprintln!("{error}");
        std::process::exit(1);
    }
}

fn read(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

fn samples(dir: &Path) -> Result<(Vec<Value>, Vec<Probe>), String> {
    let doc = read(&dir.join("samples.json"))?;
    let samples = doc["samples"].as_array().cloned().unwrap_or_default();
    let probes = serde_json::from_value(doc["probes"].clone()).unwrap_or_default();
    Ok((samples, probes))
}

fn declaration(dir: &Path) -> Result<DeclaredConnectionType, String> {
    serde_json::from_value(read(&dir.join("connection.json"))?)
        .map_err(|e| format!("{}/connection.json: {e}", dir.display()))
}

fn golden(dir: &Path) -> Result<(), String> {
    let declared = declaration(dir)?;
    let id = &declared.integration_id;
    if runtara_connections::registry::find_compiled_connection_type(id).is_none() {
        return Err(format!("`{id}` is not compiled into this runtara"));
    }
    let (samples, probes) = samples(dir)?;
    let doc = conformance::describe(id, &samples, &probes);
    write(&dir.join("conformance.json"), &doc)
}

fn record(dir: &Path) -> Result<(), String> {
    let declared = declaration(dir)?;
    let id = declared.integration_id.clone();
    if runtara_connections::registry::find_compiled_connection_type(&id).is_some() {
        return Err(format!(
            "`{id}` is compiled into this runtara; use `golden` instead"
        ));
    }
    let (samples, probes) = samples(dir)?;
    conformance::add_declared(declared)?;
    let doc = conformance::describe(&id, &samples, &probes);
    write(&dir.join("conformance.json"), &doc)
}

fn write(path: &PathBuf, doc: &Value) -> Result<(), String> {
    let text = serde_json::to_string_pretty(doc).map_err(|e| e.to_string())? + "\n";
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn check(dir: &Path) -> Result<(), String> {
    let mut declared = declaration(dir)?;
    let id = declared.integration_id.clone();
    let (samples, probes) = samples(dir)?;
    let expected = read(&dir.join("conformance.json"))?;
    let compiled = runtara_connections::registry::find_compiled_connection_type(&id).is_some();
    // While the compiled type is here, the declaration is registered beside
    // it, under another id.
    let registered = if compiled {
        format!("{id}_declared")
    } else {
        id.clone()
    };
    declared.integration_id = registered.clone();
    conformance::add_declared(declared)?;
    let actual = conformance::describe(&registered, &samples, &probes);
    let mut problems = conformance::differences(&expected, &actual);
    if compiled {
        let live = conformance::describe(&id, &samples, &probes);
        problems.extend(
            conformance::differences(&live, &expected)
                .into_iter()
                .map(|d| format!("conformance.json is stale: {d}")),
        );
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("\n  "))
    }
}

fn skeleton(id: &str) -> Result<(), String> {
    let meta = runtara_connections::registry::find_compiled_connection_type(id)
        .ok_or_else(|| format!("`{id}` is not compiled into this runtara"))?;
    let fields: Vec<Value> = meta
        .fields
        .iter()
        .map(|f| {
            let mut field = json!({"name": f.name});
            let o = field.as_object_mut().unwrap();
            if f.type_name != "String" {
                o.insert("typeName".into(), json!(f.type_name));
            }
            if f.is_optional {
                o.insert("optional".into(), json!(true));
            }
            for (key, value) in [
                ("displayName", f.display_name),
                ("description", f.description),
                ("placeholder", f.placeholder),
                ("default", f.default_value),
                ("section", f.section),
            ] {
                if let Some(value) = value {
                    o.insert(key.into(), json!(value));
                }
            }
            for (key, value) in [
                ("secret", f.is_secret),
                ("trim", f.trims),
                ("url", f.is_url),
                ("required", f.is_required),
                ("clearable", f.behavior.clearable),
                (
                    "requiresReauthorization",
                    f.behavior.requires_reauthorization,
                ),
            ] {
                if value {
                    o.insert(key.into(), json!(true));
                }
            }
            if let Some(values) = f.enum_values {
                o.insert("enumValues".into(), json!(values));
            }
            if f.access != Default::default() {
                o.insert("access".into(), serde_json::to_value(f.access).unwrap());
            }
            if f.control.is_some()
                || f.conditions.visible.is_some()
                || f.conditions.enabled.is_some()
                || f.conditions.required.is_some()
            {
                o.insert(
                    "_unsupported".into(),
                    json!("control or conditions: not declarable"),
                );
            }
            field
        })
        .collect();
    let mut doc = json!({
        "integrationId": meta.integration_id,
        "displayName": meta.display_name,
        "description": meta.description,
        "category": meta.category.map(|c| c.to_string()),
        "authType": meta.auth_type.map(|a| a.to_string()),
        "fields": fields,
        "sections": meta.sections.iter().map(|s| json!({"id": s.id, "label": s.label, "description": s.description, "order": s.order, "advanced": s.advanced})).collect::<Vec<_>>(),
        "baseUrl": "TODO",
        "secrets": meta.fields.iter().filter(|f| f.is_secret).map(|f| json!({"field": f.name, "send": {"inject": "bearer"}})).collect::<Vec<_>>(),
        "rateLimit": runtara_connections::util::rate_limit_defaults::get_default_rate_limit_config(id),
    });
    if let Some(config) = meta.oauth_config {
        doc["oauth"] = json!({
            "authUrl": config.auth_url,
            "tokenUrl": config.token_url,
            "defaultScopes": config.default_scopes,
            "tokenEndpointAuth": match config.token_endpoint_auth {
                runtara_dsl::agent_meta::TokenEndpointAuth::FormBody => "form_body",
                runtara_dsl::agent_meta::TokenEndpointAuth::HttpBasic => "http_basic",
            },
            "refreshTokenRotates": config.refresh_token_rotates,
            "apiUrl": if config.base_url_path_template.is_empty() { config.base_url.to_owned() } else { format!("{}{}", config.base_url, config.base_url_path_template) },
            "extraCallbackParams": config.extra_callback_params.iter().map(|p| json!({"queryName": p.query_name, "field": p.param_name, "required": p.required})).collect::<Vec<_>>(),
            "reauthOnErrorCodes": config.reauth_on_error_codes,
            "revocationUrl": (!config.revocation_endpoint.is_empty()).then_some(config.revocation_endpoint),
            "pkceRequired": config.pkce_required,
            "authorizeParams": config.authorize_params,
            "tokenHeaderPrefix": config.token_header_prefix,
            "redirectUriField": config.redirect_uri_param,
            "_sandbox": (!config.sandbox_base_url.is_empty()).then_some(config.sandbox_base_url),
        });
    }
    if !meta.named_endpoints.is_empty() {
        doc["namedEndpoints"] = json!(meta.named_endpoints.iter().map(|e| json!({
            "name": e.name, "url": e.url,
            "_sandbox": (!e.sandbox_url.is_empty()).then_some(e.sandbox_url),
            "headers": e.headers.iter().map(|(n, v)| json!({"name": n, "value": v})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>());
    }
    println!("{}", strip_nulls(doc));
    Ok(())
}

fn strip_nulls(value: Value) -> String {
    fn strip(value: Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k, strip(v)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(strip).collect()),
            other => other,
        }
    }
    serde_json::to_string_pretty(&strip(value)).unwrap()
}
