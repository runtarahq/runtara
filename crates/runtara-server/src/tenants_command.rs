// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants this server serves, from the command line ([`crate::tenants`]):
//!
//! ```text
//! runtara-server tenants list [--json]
//! runtara-server tenants add TENANT [SETTING]...
//! runtara-server tenants set TENANT SETTING...
//! runtara-server tenants remove TENANT
//! ```
//!
//! A SETTING is one of the tenant's limits ([`crate::limits::Limit`]) in
//! kebab-case with a value, or `null` for the server's default
//! (`RUNTARA_DEFAULT_<LIMIT>`): `--max-workflows 5`,
//! `--api-requests-per-minute null`. `--oauth-apps a,b` names the platform
//! OAuth apps the tenant may use, `--oauth-apps ''` none, and
//! `--oauth-apps '*'` (or `null`) every one.
//!
//! Each prints the tenants afterwards, one per line with the settings its row
//! holds (`TENANT key=value ...`). A running server follows within seconds:
//! a tenant added is served, one removed is no longer, and a setting applies.
//! Removing a tenant keeps its data. The primary tenant (`TENANT_ID`, which
//! `remove` reads as the server does) cannot be removed: the server answers
//! for it wherever a request names no tenant.

use std::ffi::OsString;

use sqlx::PgPool;

use crate::limits::Limit;
use crate::tenants::Changes;

pub const COMMAND: &str = "tenants";

const USAGE: &str = "usage:\n  \
    runtara-server tenants list [--json]\n  \
    runtara-server tenants add TENANT [SETTING]...\n  \
    runtara-server tenants set TENANT SETTING...\n  \
    runtara-server tenants remove TENANT\n\
    a SETTING is --LIMIT VALUE, or --LIMIT null for the server's default, where LIMIT is one of\n  \
    max-concurrent-executions, api-requests-per-minute, compilations-per-hour,\n  \
    workflow-calls-per-minute, max-workflows,\n  \
    max-api-keys\n\
    or --oauth-apps APP,APP (none: '', every one: '*' or null)";

#[derive(Debug, PartialEq, Eq)]
pub enum TenantsCommand {
    List { json: bool },
    Add(String, Changes),
    Set(String, Changes),
    Remove(String),
}

/// The command `args` (the process's own) asks for, if it is this one.
pub fn parse_args(
    mut args: impl Iterator<Item = OsString>,
) -> Option<Result<TenantsCommand, String>> {
    let _program = args.next();
    let rest: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    let (first, rest) = rest.split_first()?;
    if first != COMMAND {
        return None;
    }
    Some(parse(rest))
}

fn parse(rest: &[String]) -> Result<TenantsCommand, String> {
    let usage = |error: String| format!("{error}\n{USAGE}");
    match rest {
        [action] if action == "list" => Ok(TenantsCommand::List { json: false }),
        [action, json] if action == "list" && json == "--json" => {
            Ok(TenantsCommand::List { json: true })
        }
        [action, tenant, settings @ ..] if action == "add" && !tenant.starts_with("--") => {
            let changes = parse_settings(settings).map_err(usage)?;
            Ok(TenantsCommand::Add(tenant.trim().to_owned(), changes))
        }
        [action, tenant, settings @ ..] if action == "set" && !tenant.starts_with("--") => {
            let changes = parse_settings(settings).map_err(usage)?;
            if changes.is_empty() {
                return Err(usage("`tenants set` needs at least one setting".to_owned()));
            }
            Ok(TenantsCommand::Set(tenant.trim().to_owned(), changes))
        }
        [action, tenant] if action == "remove" => {
            Ok(TenantsCommand::Remove(tenant.trim().to_owned()))
        }
        _ => Err(USAGE.to_owned()),
    }
}

/// `--key value` or `--key=value` pairs, each key at most once.
pub fn parse_settings(args: &[String]) -> Result<Changes, String> {
    let mut changes = Changes::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let Some(option) = arg.strip_prefix("--") else {
            return Err(format!("'{arg}' is not a setting"));
        };
        let (key, value) = match option.split_once('=') {
            Some((key, value)) => (key, value.to_owned()),
            None => {
                let Some(value) = args.next() else {
                    return Err(format!("--{option} needs a value"));
                };
                (option, value.clone())
            }
        };
        if key == "oauth-apps" {
            if changes.oauth_apps.is_some() {
                return Err("--oauth-apps is given twice".to_owned());
            }
            changes.oauth_apps = Some(parse_oauth_apps(&value)?);
            continue;
        }
        let Some(limit) = Limit::from_option(key) else {
            return Err(format!("--{key} is not a setting"));
        };
        if changes.limits.iter().any(|(given, _)| *given == limit) {
            return Err(format!("--{key} is given twice"));
        }
        let value = match value.trim() {
            "null" => None,
            raw => Some(limit.parse(raw)?),
        };
        changes.limits.push((limit, value));
    }
    Ok(changes)
}

/// `a,b` for those apps, `''` for none, `'*'` or `null` for every one.
fn parse_oauth_apps(value: &str) -> Result<Option<Vec<String>>, String> {
    match value.trim() {
        "*" | "null" => Ok(None),
        "" => Ok(Some(Vec::new())),
        list => {
            let apps: Vec<String> = list.split(',').map(|app| app.trim().to_owned()).collect();
            if apps.iter().any(String::is_empty) {
                return Err(format!("--oauth-apps '{list}' names an empty app id"));
            }
            Ok(Some(apps))
        }
    }
}

/// Runs `command`, printing the tenants afterwards.
pub async fn run(pool: PgPool, command: TenantsCommand) -> Result<(), String> {
    match command {
        TenantsCommand::List { json: true } => {
            let tenants: Vec<serde_json::Value> = crate::tenants::list_with_limits(&pool)
                .await?
                .into_iter()
                .map(|(id, limits)| {
                    let mut tenant = serde_json::to_value(limits).unwrap_or_default();
                    tenant["id"] = serde_json::Value::String(id);
                    tenant
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&tenants).map_err(|error| error.to_string())?
            );
            return Ok(());
        }
        TenantsCommand::List { json: false } => {}
        TenantsCommand::Add(tenant, changes) => {
            if crate::tenants::add(&pool, &tenant).await? {
                eprintln!("added tenant '{tenant}'; a running server serves it within seconds");
            } else {
                eprintln!("tenant '{tenant}' was there already");
            }
            if !changes.is_empty() {
                crate::tenants::set(&pool, &tenant, &changes).await?;
            }
        }
        TenantsCommand::Set(tenant, changes) => {
            if !crate::tenants::set(&pool, &tenant, &changes).await? {
                return Err(format!(
                    "there is no tenant '{tenant}'; add it with `runtara-server tenants add {tenant}`"
                ));
            }
            eprintln!("set tenant '{tenant}'; a running server applies it within seconds");
        }
        TenantsCommand::Remove(tenant) => {
            let primary = primary_tenant()?;
            if crate::tenants::remove(&pool, &tenant, primary.as_deref()).await? {
                eprintln!(
                    "removed tenant '{tenant}', keeping its data; a running server stops \
                     serving it within seconds"
                );
            } else {
                eprintln!("there was no tenant '{tenant}'");
            }
        }
    }
    for (tenant, limits) in crate::tenants::list_with_limits(&pool).await? {
        let mut line = tenant;
        for (key, value) in limits.settings() {
            line.push_str(&format!(" {key}={value}"));
        }
        println!("{line}");
    }
    Ok(())
}

/// The server's primary tenant, `TENANT_ID`, as the server reads it.
/// Returns `Ok(None)` when `RUNTARA_MULTI_TENANT=true` and `TENANT_ID` is
/// unset.
fn primary_tenant() -> Result<Option<String>, String> {
    match std::env::var("TENANT_ID") {
        Ok(primary) if !primary.trim().is_empty() => Ok(Some(primary)),
        _ => {
            let multi_tenant = std::env::var("RUNTARA_MULTI_TENANT").ok().is_some_and(|v| {
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
            });
            if multi_tenant {
                Ok(None)
            } else {
                Err(
                    "TENANT_ID is not set: it names the server's primary tenant, which cannot be \
                     removed; set it as the server has it (or set RUNTARA_MULTI_TENANT=true)"
                        .to_owned(),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Result<TenantsCommand, String>> {
        parse_args(args.iter().map(OsString::from))
    }

    fn settings(args: &[&str]) -> Result<Changes, String> {
        parse_settings(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn the_actions_are_read_and_anything_else_is_its_usage() {
        assert_eq!(parse(&["runtara-server"]), None);
        assert_eq!(parse(&["runtara-server", "invite"]), None);
        assert_eq!(
            parse(&["runtara-server", "tenants", "list"]),
            Some(Ok(TenantsCommand::List { json: false }))
        );
        assert_eq!(
            parse(&["runtara-server", "tenants", "list", "--json"]),
            Some(Ok(TenantsCommand::List { json: true }))
        );
        assert_eq!(
            parse(&["runtara-server", "tenants", "add", "t1"]),
            Some(Ok(TenantsCommand::Add("t1".into(), Changes::default())))
        );
        assert_eq!(
            parse(&["runtara-server", "tenants", "remove", "t1"]),
            Some(Ok(TenantsCommand::Remove("t1".into())))
        );
        for bad in [
            &["runtara-server", "tenants"][..],
            &["runtara-server", "tenants", "add"],
            &["runtara-server", "tenants", "add", "a", "b"],
            &["runtara-server", "tenants", "rename", "a"],
            &["runtara-server", "tenants", "list", "--yaml"],
            &["runtara-server", "tenants", "set", "a"],
            &["runtara-server", "tenants", "set", "--max-workflows", "1"],
            &[
                "runtara-server",
                "tenants",
                "remove",
                "a",
                "--max-workflows",
                "1",
            ],
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn add_and_set_take_settings() {
        assert_eq!(
            parse(&[
                "runtara-server",
                "tenants",
                "set",
                "t1",
                "--max-workflows",
                "5",
                "--api-requests-per-minute=null",
                "--oauth-apps",
                "hubspot,slack",
            ]),
            Some(Ok(TenantsCommand::Set(
                "t1".into(),
                Changes {
                    limits: vec![
                        (Limit::MaxWorkflows, Some(5)),
                        (Limit::ApiRequestsPerMinute, None),
                    ],
                    oauth_apps: Some(Some(vec!["hubspot".into(), "slack".into()])),
                }
            )))
        );
        assert_eq!(
            parse(&[
                "runtara-server",
                "tenants",
                "add",
                "t2",
                "--max-api-keys",
                "0"
            ]),
            Some(Ok(TenantsCommand::Add(
                "t2".into(),
                Changes {
                    limits: vec![(Limit::MaxApiKeys, Some(0))],
                    oauth_apps: None,
                }
            )))
        );
    }

    #[test]
    fn every_limit_is_a_setting_by_its_kebab_case_name() {
        for limit in Limit::ALL {
            let option = format!("--{}", limit.option());
            assert_eq!(
                settings(&[&option, "7"]).unwrap().limits,
                [(limit, Some(7))],
                "{option}"
            );
            assert_eq!(
                settings(&[&option, "null"]).unwrap().limits,
                [(limit, None)]
            );
        }
        // The column's spelling is not an option.
        assert!(settings(&["--max_workflows", "1"]).is_err());
    }

    #[test]
    fn oauth_apps_are_a_list_none_or_every_one() {
        let apps = |value: &str| settings(&["--oauth-apps", value]).unwrap().oauth_apps;
        assert_eq!(apps("a"), Some(Some(vec!["a".into()])));
        assert_eq!(apps(" a , b "), Some(Some(vec!["a".into(), "b".into()])));
        assert_eq!(apps(""), Some(Some(Vec::new())));
        assert_eq!(apps("*"), Some(None));
        assert_eq!(apps("null"), Some(None));
        assert!(settings(&["--oauth-apps", "a,,b"]).is_err());
    }

    #[test]
    fn a_bad_setting_is_refused_with_its_reason() {
        for (bad, says) in [
            (&["--max-workflows"][..], "needs a value"),
            (&["--max-workflows", "-1"], "max-workflows"),
            (&["--compilations-per-hour", "0"], "at least 1"),
            (&["--max-tiers", "1"], "not a setting"),
            (&["max-workflows", "1"], "not a setting"),
            (&["--max-workflows", "1", "--max-workflows", "2"], "twice"),
            (&["--oauth-apps", "a", "--oauth-apps=b"], "twice"),
        ] {
            let error = settings(bad).unwrap_err();
            assert!(error.contains(says), "{bad:?}: {error}");
        }
    }
}
