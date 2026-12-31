// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Which FreshBooks business an authorization is for.
//!
//! A FreshBooks token reaches every business its login belongs to, and the
//! base URL names the one the connection uses (`/accounting/account/{account_id}`).
//! After the code exchange the hook asks FreshBooks who the login is, and
//! takes the business the connection names (its Account ID, if the user gave
//! one), or the login's only business.

use runtara_connection_hook::{Account, Connection, HookInput, HookOutput, Phase};
use serde_json::{Map, Value};

/// Who the token's login is, with its businesses.
pub const ME_URL: &str = "https://api.freshbooks.com/auth/api/v1/users/me";

pub fn hook(input: &HookInput, connection: &dyn Connection) -> Result<HookOutput, String> {
    if input.phase != Phase::Authorized {
        return Ok(HookOutput::default());
    }
    let unresolved = |cause: String| {
        Ok(HookOutput::refused(format!(
            "FreshBooks business: {cause}. FreshBooks keeps only the latest authorization of a \
             login and app, so an earlier one of this connection no longer works: authorize \
             again once this is fixed"
        )))
    };
    let reply = match connection.get(ME_URL) {
        Ok(reply) => reply,
        Err(error) => return unresolved(error),
    };
    if !(200..300).contains(&reply.status) {
        let status = reply.status;
        return unresolved(match status {
            401 | 403 => format!(
                "HTTP {status}; the connection's scopes must include user:profile:read, \
                 which finding the business's account needs"
            ),
            _ => format!("HTTP {status}"),
        });
    }
    let me = match reply.json() {
        Ok(me) => me,
        Err(error) => return unresolved(error),
    };
    let configured = input
        .param("account_id")
        .map(str::trim)
        .filter(|account| !account.is_empty());
    match account_fields(&me, configured) {
        Ok(fields) => {
            let account = fields["account_id"].as_str().unwrap_or_default().to_owned();
            let name = fields["business_name"]
                .as_str()
                .map_or_else(|| account.clone(), str::to_owned);
            Ok(HookOutput {
                fields,
                account: Some(Account {
                    id: Some(account),
                    display: format!("FreshBooks business {name}"),
                }),
                error: None,
            })
        }
        Err(cause) => unresolved(cause),
    }
}

/// Whether `account` is spelled as FreshBooks spells an account ID.
pub fn is_account_id(account: &str) -> bool {
    !account.is_empty() && account.len() <= 64 && account.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The account and name of the business a connection uses, from the login's
/// memberships (a client's is none of its own).
pub fn account_fields(me: &Value, configured: Option<&str>) -> Result<Map<String, Value>, String> {
    let memberships = me["response"]["business_memberships"]
        .as_array()
        .ok_or("FreshBooks named no businesses for this login")?;
    let mut businesses: Vec<(&str, Option<&str>)> = Vec::new();
    for membership in memberships {
        if membership["role"].as_str() == Some("client") {
            continue;
        }
        let business = &membership["business"];
        let Some(account) = business["account_id"]
            .as_str()
            .filter(|account| is_account_id(account))
        else {
            continue;
        };
        if !businesses.iter().any(|(listed, _)| *listed == account) {
            businesses.push((account, business["name"].as_str()));
        }
    }
    let listing = || {
        businesses
            .iter()
            .map(|(account, name)| match name {
                Some(name) => format!("{name} ({account})"),
                None => (*account).to_string(),
            })
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (account, name) = match (configured, businesses.as_slice()) {
        (Some(wanted), _) => *businesses
            .iter()
            .find(|(account, _)| *account == wanted)
            .ok_or_else(|| match businesses.as_slice() {
                [] => format!(
                    "the connection's account ID is {wanted}, and this FreshBooks login has no \
                     business account"
                ),
                _ => format!(
                    "the connection's account ID is {wanted}, which is none of this FreshBooks \
                     login's businesses: {}; correct the Account ID, or clear it if the login \
                     has one business, and authorize again",
                    listing()
                ),
            })?,
        (None, [only]) => *only,
        (None, []) => {
            return Err(
                "this FreshBooks login belongs to no business it works in (it is only a \
                 client of some); authorize as the business's owner or a member of its team"
                    .to_string(),
            );
        }
        (None, several) => {
            return Err(format!(
                "this FreshBooks login belongs to {} businesses: {}; enter the account ID of \
                 the one this connection is for in the connection's Account ID and authorize \
                 again. A connection for another of them needs another FreshBooks app: \
                 authorizing it with this app would end this connection's authorization",
                several.len(),
                listing()
            ));
        }
    };
    let mut fields = Map::new();
    fields.insert("account_id".to_string(), Value::String(account.to_owned()));
    fields.insert(
        "business_name".to_string(),
        name.map_or(Value::Null, |name| Value::String(name.to_owned())),
    );
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_connection_hook::{Recorded, input};
    use serde_json::json;

    fn me(businesses: &[(&str, Option<&str>)]) -> Value {
        let memberships: Vec<Value> = businesses
            .iter()
            .map(|(account, name)| json!({"role": "owner", "business": {"account_id": account, "name": name}}))
            .collect();
        json!({"response": {"business_memberships": memberships}})
    }

    #[test]
    fn the_logins_only_business_is_taken() {
        let fb = Recorded::default().answer(ME_URL, 200, me(&[("zDmNq", Some("BillSpring"))]));
        let out = hook(
            &input(Phase::Authorized, json!({}), json!({}), json!({})),
            &fb,
        )
        .unwrap();
        assert_eq!(out.fields["account_id"], "zDmNq");
        assert_eq!(out.fields["business_name"], "BillSpring");
        assert_eq!(
            out.account.unwrap().display,
            "FreshBooks business BillSpring"
        );
        // A business without a name writes null over an earlier one.
        assert_eq!(
            account_fields(&me(&[("zDmNq", None)]), None).unwrap()["business_name"],
            Value::Null
        );
    }

    #[test]
    fn a_client_membership_or_an_odd_account_is_no_choice() {
        let me = json!({"response": {"business_memberships": [
            {"role": "client", "business": {"name": "Someone else's", "account_id": "x1"}},
            {"role": "owner", "business": {"name": "Odd", "account_id": "a/b"}},
            {"role": "owner", "business": {"name": "Mine", "account_id": "e6Wmk"}},
        ]}});
        assert_eq!(account_fields(&me, None).unwrap()["account_id"], "e6Wmk");
    }

    #[test]
    fn several_businesses_need_the_account_id() {
        let two = me(&[("aaa", Some("A")), ("bbb", Some("B"))]);
        assert!(
            account_fields(&two, None)
                .unwrap_err()
                .contains("belongs to 2 businesses")
        );
        assert_eq!(
            account_fields(&two, Some("bbb")).unwrap()["account_id"],
            "bbb"
        );
        assert!(
            account_fields(&two, Some("ccc"))
                .unwrap_err()
                .contains("none of this FreshBooks")
        );
    }

    #[test]
    fn a_missing_scope_is_said() {
        let fb = Recorded::default().answer(ME_URL, 403, json!({}));
        let out = hook(
            &input(Phase::Authorized, json!({}), json!({}), json!({})),
            &fb,
        )
        .unwrap();
        assert!(out.error.unwrap().message.contains("user:profile:read"));
    }
}
