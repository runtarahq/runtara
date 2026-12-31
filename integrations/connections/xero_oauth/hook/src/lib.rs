// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Which Xero organisation an authorization is for.
//!
//! One Xero token reaches every organisation its user authorized, and each
//! request names the one the connection uses (`xero-tenant-id`, from the
//! `tenant_id` this hook writes). After the code exchange the hook asks Xero
//! for the organisations the app is connected to, and picks the one this
//! consent named: the organisation whose `authEventId` is the access
//! token's `authentication_event_id` claim, which seal read out.

use runtara_connection_hook::{Account, Connection, HookInput, HookOutput, Phase};
use serde_json::{Map, Value};

/// Xero's list of the organisations a user has authorized for the app.
pub const CONNECTIONS_URL: &str = "https://api.xero.com/connections";

/// The access token's claim naming the consent it came from.
pub const EVENT_CLAIM: &str = "authentication_event_id";

pub fn hook(input: &HookInput, connection: &dyn Connection) -> Result<HookOutput, String> {
    if input.phase != Phase::Authorized {
        return Ok(HookOutput::default());
    }
    let refused = |cause: String| Ok(HookOutput::refused(format!("Xero organisations: {cause}")));
    let reply = match connection.get(CONNECTIONS_URL) {
        Ok(reply) => reply,
        Err(error) => return refused(error),
    };
    if !(200..300).contains(&reply.status) {
        return refused(format!("HTTP {}", reply.status));
    }
    let connections = match reply.json() {
        Ok(connections) => connections,
        Err(error) => return refused(error),
    };
    let event = input
        .claims
        .get(EVENT_CLAIM)
        .and_then(Value::as_str)
        .map(str::to_owned);
    match select_tenant_of_event(&connections, event, input.param("tenant_id")) {
        Ok((tenant_id, tenant_name)) => {
            let mut fields = Map::new();
            fields.insert("tenant_id".into(), Value::String(tenant_id.clone()));
            // Always written, `null` when Xero gives none, so a name from an
            // earlier organisation does not stay.
            fields.insert(
                "tenant_name".into(),
                tenant_name.clone().map_or(Value::Null, Value::String),
            );
            let name = tenant_name.unwrap_or_else(|| tenant_id.clone());
            Ok(HookOutput {
                fields,
                account: Some(Account {
                    id: Some(tenant_id),
                    display: format!("Xero organisation {name}"),
                }),
                error: None,
            })
        }
        Err(message) => Ok(HookOutput::refused(message)),
    }
}

/// The organisation a Xero consent authorized, from Xero's connections list:
/// the organisation whose `authEventId` is `event`.
///
/// Reconnecting authorizes no organisation anew: Xero's consent screen shows
/// those already connected as fixed, and the token's event names none of them.
/// The connection then keeps the organisation it had (`previous`) while Xero
/// still lists it, and fails once Xero does not: it never moves to another
/// organisation the consent did not name. A new connection whose consent named
/// none takes the only organisation Xero lists, as does one whose token does
/// not say. One consent can authorize several organisations, but a connection
/// works with one, so several (none of them the connection's own) is an error.
pub fn select_tenant_of_event(
    connections: &Value,
    event: Option<String>,
    previous: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let organisations: Vec<&Value> = connections
        .as_array()
        .ok_or("Xero's connections list is not a list")?
        .iter()
        .filter(|c| c["tenantType"].as_str() == Some("ORGANISATION"))
        .collect();
    let previous = previous.filter(|tenant| !tenant.is_empty());
    let authorized: Vec<&Value> = match event {
        Some(event) => organisations
            .iter()
            .copied()
            .filter(|c| c["authEventId"].as_str() == Some(event.as_str()))
            .collect(),
        None => Vec::new(),
    };
    fn listed<'a>(list: &[&'a Value], tenant: Option<&str>) -> Option<&'a Value> {
        let tenant = tenant?;
        list.iter()
            .copied()
            .find(|c| c["tenantId"].as_str() == Some(tenant))
    }
    let chosen = match (authorized.as_slice(), previous) {
        ([one], _) => *one,
        ([_, _, ..], _) => listed(&authorized, previous).ok_or_else(|| {
            format!(
                "{} Xero organisations were authorized at once; a connection uses one, \
                 so authorize again and choose only the organisation this connection is for",
                authorized.len()
            )
        })?,
        ([], Some(_)) => listed(&organisations, previous).ok_or(
            "Xero no longer lists the organisation this connection used; \
             authorize again and choose it",
        )?,
        ([], None) => match organisations.as_slice() {
            [only] => *only,
            [] => {
                return Err(
                    "the authorization named no Xero organisation; authorize again and choose one"
                        .to_string(),
                );
            }
            several => {
                return Err(format!(
                    "the authorization named no new Xero organisation, and the app is already \
                     connected to {}, which Xero does not offer to choose again; to use one of \
                     them here, disconnect it in Xero under Settings → Connected apps, then \
                     authorize again and choose it",
                    several.len()
                ));
            }
        },
    };
    let tenant_id = chosen["tenantId"]
        .as_str()
        .filter(|id| uuid::Uuid::parse_str(id).is_ok())
        .ok_or("Xero's connection has no valid tenantId")?;
    Ok((
        tenant_id.to_string(),
        chosen["tenantName"].as_str().map(str::to_string),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use runtara_connection_hook::{Recorded, input};
    use serde_json::json;

    const ORG_A: &str = "3f2a1c4e-8b7d-4e6f-9a0b-1c2d3e4f5a6b";
    const ORG_B: &str = "9b8a7c6d-5e4f-4a3b-8c2d-1e0f9a8b7c6d";

    fn org(id: &str, name: &str, event: &str) -> Value {
        json!({"tenantId": id, "tenantName": name, "tenantType": "ORGANISATION", "authEventId": event})
    }

    #[test]
    fn the_organisation_the_consent_named_is_chosen() {
        let xero = Recorded::default().answer(
            CONNECTIONS_URL,
            200,
            json!([org(ORG_A, "Acme", "e1"), org(ORG_B, "Beta", "e2"),
                   {"tenantId": "x", "tenantType": "PRACTICEMANAGER", "authEventId": "e2"}]),
        );
        let out = hook(
            &input(
                Phase::Authorized,
                json!({}),
                json!({}),
                json!({"authentication_event_id": "e2"}),
            ),
            &xero,
        )
        .unwrap();
        assert_eq!(out.fields["tenant_id"], ORG_B);
        assert_eq!(out.fields["tenant_name"], "Beta");
        assert_eq!(out.account.unwrap().display, "Xero organisation Beta");
        assert_eq!(xero.asked(), [CONNECTIONS_URL]);
    }

    #[test]
    fn a_reconnection_keeps_its_organisation_while_xero_lists_it() {
        let listed = json!([org(ORG_A, "Acme", "old"), org(ORG_B, "Beta", "old")]);
        let previous = Some(ORG_A);
        assert_eq!(
            select_tenant_of_event(&listed, Some("new".into()), previous)
                .unwrap()
                .0,
            ORG_A
        );
        let gone = json!([org(ORG_B, "Beta", "old")]);
        assert!(select_tenant_of_event(&gone, Some("new".into()), previous).is_err());
    }

    #[test]
    fn several_new_organisations_or_none_are_refused() {
        let two = json!([org(ORG_A, "Acme", "e"), org(ORG_B, "Beta", "e")]);
        assert!(
            select_tenant_of_event(&two, Some("e".into()), None)
                .unwrap_err()
                .contains("2 Xero organisations")
        );
        assert!(select_tenant_of_event(&json!([]), None, None).is_err());
        let one = json!([org(ORG_A, "Acme", "x")]);
        assert_eq!(select_tenant_of_event(&one, None, None).unwrap().0, ORG_A);
        assert!(
            select_tenant_of_event(
                &json!([org("not-a-uuid", "X", "e")]),
                Some("e".into()),
                None
            )
            .is_err()
        );
    }

    #[test]
    fn a_refusal_from_xero_is_said() {
        let xero = Recorded::default().answer(CONNECTIONS_URL, 403, json!({}));
        let out = hook(
            &input(Phase::Authorized, json!({}), json!({}), json!({})),
            &xero,
        )
        .unwrap();
        assert_eq!(out.error.unwrap().message, "Xero organisations: HTTP 403");
        // Before the exchange it checks nothing and asks nothing.
        let quiet = Recorded::default();
        assert_eq!(
            hook(
                &input(Phase::Callback, json!({}), json!({}), json!({})),
                &quiet
            )
            .unwrap(),
            HookOutput::default()
        );
        assert!(quiet.asked().is_empty());
    }
}
