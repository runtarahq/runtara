// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! The tenants this server serves, from the command line ([`crate::tenants`]):
//!
//! ```text
//! runtara-server tenants list
//! runtara-server tenants add TENANT
//! runtara-server tenants remove TENANT
//! ```
//!
//! Each prints the tenants afterwards, one per line. A change is served from
//! the server's next start. Removing a tenant keeps its data.

use std::ffi::OsString;

use sqlx::PgPool;

pub const COMMAND: &str = "tenants";

const USAGE: &str = "usage:\n  \
    runtara-server tenants list\n  \
    runtara-server tenants add TENANT\n  \
    runtara-server tenants remove TENANT";

#[derive(Debug, PartialEq, Eq)]
pub enum TenantsCommand {
    List,
    Add(String),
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
    Some(match rest {
        [action] if action == "list" => Ok(TenantsCommand::List),
        [action, tenant] if action == "add" => Ok(TenantsCommand::Add(tenant.trim().to_owned())),
        [action, tenant] if action == "remove" => {
            Ok(TenantsCommand::Remove(tenant.trim().to_owned()))
        }
        _ => Err(USAGE.to_owned()),
    })
}

/// Runs `command`, printing the tenants afterwards.
pub async fn run(pool: PgPool, command: TenantsCommand) -> Result<(), String> {
    match command {
        TenantsCommand::List => {}
        TenantsCommand::Add(tenant) => {
            if crate::tenants::add(&pool, &tenant).await? {
                eprintln!("added tenant '{tenant}'; it is served from the server's next start");
            } else {
                eprintln!("tenant '{tenant}' was there already");
            }
        }
        TenantsCommand::Remove(tenant) => {
            if crate::tenants::remove(&pool, &tenant).await? {
                eprintln!(
                    "removed tenant '{tenant}', keeping its data; it is not served from the \
                     server's next start"
                );
            } else {
                eprintln!("there was no tenant '{tenant}'");
            }
        }
    }
    for tenant in crate::tenants::list(&pool).await? {
        println!("{tenant}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Result<TenantsCommand, String>> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn the_three_actions_are_read_and_anything_else_is_its_usage() {
        assert_eq!(parse(&["runtara-server"]), None);
        assert_eq!(parse(&["runtara-server", "invite"]), None);
        assert_eq!(
            parse(&["runtara-server", "tenants", "list"]),
            Some(Ok(TenantsCommand::List))
        );
        assert_eq!(
            parse(&["runtara-server", "tenants", "add", "t1"]),
            Some(Ok(TenantsCommand::Add("t1".into())))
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
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad:?}");
        }
    }
}
