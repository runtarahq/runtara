// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Zoho CRM's region and organisation.
//!
//! Zoho runs its login and its API per data centre, and binds a token to one
//! organisation in one environment (production, developer or sandbox):
//!
//! - Before the code is exchanged, the hook checks the callback: Zoho names
//!   the account's login server (`accounts-server`), and a code from another
//!   data centre than the connection's cannot be exchanged at its own. The
//!   user is told which data centre the account is in instead.
//! - After, it asks Zoho for the organisation (on the data centre's
//!   production host, which knows it whatever its environment) and writes
//!   its environment, which decides the API host the connection uses, its
//!   ID and its name.

use runtara_connection_hook::{Account, Connection, HookInput, HookOutput, Phase};
use serde_json::{Map, Value};

/// Each data centre: its key, login server and API domain.
pub const DATA_CENTERS: &[(&str, &str, &str)] = &[
    ("us", "accounts.zoho.com", "zohoapis.com"),
    ("eu", "accounts.zoho.eu", "zohoapis.eu"),
    ("in", "accounts.zoho.in", "zohoapis.in"),
    ("au", "accounts.zoho.com.au", "zohoapis.com.au"),
    ("jp", "accounts.zoho.jp", "zohoapis.jp"),
    ("ca", "accounts.zohocloud.ca", "zohoapis.ca"),
    ("sa", "accounts.zoho.sa", "zohoapis.sa"),
    ("uk", "accounts.zoho.uk", "zohoapis.uk"),
    ("cn", "accounts.zoho.com.cn", "zohoapis.com.cn"),
];

fn data_center(input: &HookInput) -> Option<&'static (&'static str, &'static str, &'static str)> {
    let key = input.param("data_center").unwrap_or("us");
    DATA_CENTERS.iter().find(|(known, _, _)| *known == key)
}

/// The data centre whose login server is `server` (a URL such as
/// `https://accounts.zoho.eu`, as Zoho names it on the callback).
pub fn data_center_of(server: &str) -> Option<&'static str> {
    let host = server
        .trim()
        .trim_start_matches("https://")
        .trim_end_matches('/');
    DATA_CENTERS
        .iter()
        .find(|(_, accounts, _)| accounts.eq_ignore_ascii_case(host))
        .map(|(key, _, _)| *key)
}

/// Whether an organisation in `environment` has an API host in `api`'s data
/// centre (China has no developer edition).
fn has_api_host(key: &str, environment: &str) -> bool {
    !(key == "cn" && environment == "developer")
}

pub fn hook(input: &HookInput, connection: &dyn Connection) -> Result<HookOutput, String> {
    match input.phase {
        Phase::Callback => Ok(check_callback(input)),
        Phase::Authorized => Ok(organisation(input, connection)),
    }
}

fn check_callback(input: &HookInput) -> HookOutput {
    let Some(server) = input
        .callback
        .get("accounts-server")
        .and_then(Value::as_str)
    else {
        return HookOutput::default();
    };
    let Some((_, expected, _)) = data_center(input) else {
        return HookOutput::default();
    };
    let actual = server
        .trim()
        .trim_start_matches("https://")
        .trim_end_matches('/');
    if actual.eq_ignore_ascii_case(expected) {
        return HookOutput::default();
    }
    HookOutput::refused(match data_center_of(server) {
        Some(key) => format!(
            "this Zoho account is in the `{key}` data centre; set the connection's \
             data centre to `{key}` and connect again"
        ),
        None => format!(
            "this Zoho account signed in at {actual}, which is no Zoho data centre this \
             connection knows"
        ),
    })
}

fn organisation(input: &HookInput, connection: &dyn Connection) -> HookOutput {
    let refused = |cause: String| HookOutput::refused(format!("Zoho CRM organisation: {cause}"));
    let Some((key, _, api)) = data_center(input) else {
        return refused("the connection names no Zoho data centre".into());
    };
    let reply = match connection.get(&format!("https://www.{api}/crm/v8/org")) {
        Ok(reply) => reply,
        Err(error) => return refused(error),
    };
    if !(200..300).contains(&reply.status) {
        let status = reply.status;
        return refused(match status {
            401 | 403 => format!(
                "HTTP {status}; the connection's scopes must include ZohoCRM.org.READ, \
                 which the organisation lookup needs"
            ),
            _ => format!("HTTP {status}"),
        });
    }
    let org = match reply.json() {
        Ok(org) => org,
        Err(error) => return refused(error),
    };
    match account_fields(&org, key) {
        Ok(fields) => {
            let environment = fields["environment"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let id = fields["org_id"].as_str().map(str::to_owned);
            let name = fields["org_name"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| id.clone())
                .unwrap_or_else(|| "?".to_owned());
            HookOutput {
                fields,
                account: Some(Account {
                    id,
                    display: format!("Zoho CRM organisation {name} ({environment})"),
                }),
                error: None,
            }
        }
        // As the compiled lookup said it: the message alone.
        Err(message) => HookOutput::refused(message),
    }
}

/// The fields a Zoho connection stores for the organisation its token is
/// bound to: the environment its API calls go to, and the organisation's ID
/// and name. All are always written, so nothing of an earlier one stays.
pub fn account_fields(org: &Value, data_center: &str) -> Result<Map<String, Value>, String> {
    let org = org["org"]
        .as_array()
        .and_then(|orgs| orgs.first())
        .ok_or("Zoho named no organisation for this authorization")?;
    let environment = org["type"]
        .as_str()
        .filter(|kind| matches!(*kind, "production" | "developer" | "sandbox"))
        .ok_or(
            "Zoho named no environment (production, developer or sandbox) for the organisation",
        )?;
    if !has_api_host(data_center, environment) {
        return Err(format!(
            "Zoho has no API host for a {environment} organisation in the `{data_center}` data centre"
        ));
    }
    let id = match &org["id"] {
        Value::String(id) => Value::String(id.clone()),
        Value::Number(id) => Value::String(id.to_string()),
        _ => Value::Null,
    };
    let mut fields = Map::new();
    fields.insert(
        "environment".to_string(),
        Value::String(environment.to_owned()),
    );
    fields.insert("org_id".to_string(), id);
    fields.insert(
        "org_name".to_string(),
        org["company_name"]
            .as_str()
            .map_or(Value::Null, |name| Value::String(name.to_owned())),
    );
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_connection_hook::{Recorded, input};
    use serde_json::json;

    #[test]
    fn a_callback_from_another_data_centre_says_which() {
        let at = |server: &str, dc: Option<&str>| {
            let params = dc.map_or(json!({}), |dc| json!({"data_center": dc}));
            hook(
                &input(
                    Phase::Callback,
                    params,
                    json!({"accounts-server": server}),
                    json!({}),
                ),
                &Recorded::default(),
            )
            .unwrap()
        };
        assert_eq!(at("https://accounts.zoho.com", None), HookOutput::default());
        assert_eq!(
            at("https://accounts.zoho.eu/", Some("eu")),
            HookOutput::default()
        );
        assert!(
            at("https://accounts.zoho.eu", None)
                .error
                .unwrap()
                .message
                .contains("`eu` data centre")
        );
        assert!(
            at("https://evil.example", None)
                .error
                .unwrap()
                .message
                .contains("no Zoho data centre")
        );
    }

    #[test]
    fn the_organisation_decides_the_environment() {
        let zoho = Recorded::default().answer(
            "https://www.zohoapis.eu/crm/v8/org",
            200,
            json!({"org": [{"id": 1234, "type": "sandbox", "company_name": "Acme"}]}),
        );
        let out = hook(
            &input(
                Phase::Authorized,
                json!({"data_center": "eu"}),
                json!({}),
                json!({}),
            ),
            &zoho,
        )
        .unwrap();
        assert_eq!(out.fields["environment"], "sandbox");
        assert_eq!(out.fields["org_id"], "1234");
        assert_eq!(
            out.account.unwrap().display,
            "Zoho CRM organisation Acme (sandbox)"
        );
    }

    #[test]
    fn china_has_no_developer_edition() {
        let org = json!({"org": [{"id": "1", "type": "developer"}]});
        assert!(account_fields(&org, "cn").is_err());
        assert!(account_fields(&org, "us").is_ok());
        assert!(account_fields(&json!({"org": []}), "us").is_err());
    }
}
