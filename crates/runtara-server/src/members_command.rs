// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! Seating people from the command line, as the platform: the first owner of a self-hosted
//! install, or the owner a provisioning plane was given.
//!
//! ```text
//! runtara-server invite --tenant T --email E [--role owner|admin|member|viewer]
//! runtara-server members add --tenant T --subject S --email E [--name N] [--role R]
//! ```
//!
//! `invite` prints the accept link once (and emails it, where a relay is configured); asked
//! again for the same email, it replaces the open invitation, whose link stops working.
//! `members add` seats a subject already known, such as a paid signup's payer.

use std::ffi::OsString;

use sqlx::PgPool;

use crate::api::dto::people::InviteRequest;
use crate::authz::Role;

const USAGE: &str = "usage:\n  \
    runtara-server invite --tenant TENANT --email EMAIL [--role ROLE]\n  \
    runtara-server members add --tenant TENANT --subject SUBJECT --email EMAIL [--name NAME] [--role ROLE]\n\
    ROLE is owner (the default), admin, member or viewer.";

#[derive(Debug, PartialEq, Eq)]
pub enum MembersCommand {
    Invite {
        tenant: String,
        email: String,
        role: Role,
    },
    Add {
        tenant: String,
        subject: String,
        email: String,
        name: Option<String>,
        role: Role,
    },
}

/// The command `args` (the process's own) asks for, if it is one of these.
pub fn parse_args(
    mut args: impl Iterator<Item = OsString>,
) -> Option<Result<MembersCommand, String>> {
    let _program = args.next();
    let rest: Vec<String> = args.map(|a| a.to_string_lossy().into_owned()).collect();
    let (adding, options) = match rest.split_first()? {
        (first, options) if first == "invite" => (false, options),
        (first, more) if first == "members" => match more.split_first() {
            Some((action, options)) if action == "add" => (true, options),
            _ => return Some(Err(USAGE.to_owned())),
        },
        _ => return None,
    };
    Some(parse(adding, options))
}

fn parse(adding: bool, options: &[String]) -> Result<MembersCommand, String> {
    let mut found = std::collections::HashMap::new();
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let (name, value) = match option.split_once('=') {
            Some((name, value)) => (name.to_owned(), value.to_owned()),
            None => (option.clone(), options.next().cloned().ok_or(USAGE)?),
        };
        let known = ["--tenant", "--email", "--role", "--subject", "--name"];
        if !known.contains(&name.as_str()) || value.trim().is_empty() {
            return Err(USAGE.to_owned());
        }
        found.insert(name, value.trim().to_owned());
    }
    let mut take = |name: &str| found.remove(name);
    let tenant = take("--tenant").ok_or(USAGE)?;
    let email = take("--email").ok_or(USAGE)?;
    let role = match take("--role") {
        Some(role) => Role::from_wire(&role).ok_or(USAGE)?,
        None => Role::Owner,
    };
    if adding {
        Ok(MembersCommand::Add {
            tenant,
            subject: take("--subject").ok_or(USAGE)?,
            email,
            name: take("--name"),
            role,
        })
    } else if take("--subject").is_some() || take("--name").is_some() {
        Err(USAGE.to_owned())
    } else {
        Ok(MembersCommand::Invite {
            tenant,
            email,
            role,
        })
    }
}

/// Run `command` as the platform, printing what was done.
pub async fn run(pool: PgPool, command: MembersCommand) -> Result<(), String> {
    let tenant = match &command {
        MembersCommand::Invite { tenant, .. } | MembersCommand::Add { tenant, .. } => {
            tenant.clone()
        }
    };
    runtara_store_postgres::tenant_scope::scoped(tenant.clone(), async move {
        match command {
            MembersCommand::Invite {
                tenant,
                email,
                role,
            } => {
                let (answer, made) = crate::members::invite(
                    &pool,
                    &tenant,
                    None,
                    InviteRequest {
                        emails: vec![email],
                        role: role.as_str().into(),
                        space_id: None,
                    },
                )
                .await
                .map_err(|error| format!("{error:?}"))?;
                if let Some(skipped) = answer.skipped.first() {
                    return Err(format!(
                        "{} was not invited: {:?}",
                        skipped.email, skipped.reason
                    ));
                }
                let emailed = crate::members::email_invitations(&pool, &tenant, &made).await;
                for ((invitation, _), emailed) in answer.invitations.iter().zip(&made).zip(emailed)
                {
                    println!(
                        "Invited {} to {tenant} as {}{}.\nAccept link (shown once): {}",
                        invitation.email,
                        invitation.role.as_str(),
                        if emailed { ", by email" } else { "" },
                        invitation.link.as_deref().unwrap_or_default()
                    );
                }
                Ok(())
            }
            MembersCommand::Add {
                tenant,
                subject,
                email,
                name,
                role,
            } => {
                crate::members::seat(&pool, &tenant, &subject, &email, name.as_deref(), role)
                    .await
                    .map_err(|error| format!("{error:?}"))?;
                println!("{subject} is a member of {tenant} as {}.", role.as_str());
                Ok(())
            }
        }
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Option<Result<MembersCommand, String>> {
        parse_args(
            std::iter::once("runtara-server")
                .chain(args.iter().copied())
                .map(OsString::from),
        )
    }

    #[test]
    fn invite_and_add_are_read_and_nothing_else_is() {
        assert_eq!(
            parsed(&["invite", "--tenant", "acme", "--email=ada@acme.test"]),
            Some(Ok(MembersCommand::Invite {
                tenant: "acme".into(),
                email: "ada@acme.test".into(),
                role: Role::Owner
            }))
        );
        assert_eq!(
            parsed(&[
                "members",
                "add",
                "--tenant",
                "acme",
                "--subject",
                "auth0|1",
                "--email",
                "a@b.co",
                "--role",
                "viewer"
            ]),
            Some(Ok(MembersCommand::Add {
                tenant: "acme".into(),
                subject: "auth0|1".into(),
                email: "a@b.co".into(),
                name: None,
                role: Role::Viewer
            }))
        );
        assert!(parsed(&["invite", "--tenant", "acme"]).unwrap().is_err());
        assert!(
            parsed(&[
                "invite", "--tenant", "acme", "--email", "a@b.co", "--role", "god"
            ])
            .unwrap()
            .is_err()
        );
        assert!(parsed(&["members", "remove"]).unwrap().is_err());
        assert!(parsed(&["object-model", "set"]).is_none());
        assert!(parsed(&[]).is_none());
    }
}
