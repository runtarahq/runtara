// Copyright (C) 2026 SyncMyOrders Sp. z o.o.
// SPDX-License-Identifier: AGPL-3.0-or-later
//! `runtara-server oauth-apps <put|list|remove>`
//!
//! The platform's OAuth apps: those it registered with a provider, for
//! tenants to connect with instead of registering their own. They are kept
//! in the database with each client secret sealed by seal, to be sent only
//! to that app's token endpoint. A secret is entered here once and can never
//! be read back: to change one, enter the app again.
//!
//! - `put` stores an app, in place of any with its id. The client secret is
//!   read from standard input, so that it is in no argument list or history.
//! - `list` names the stored apps. No secrets.
//! - `remove` deletes one. Connections on it stop working.
//!
//! A running server sees a change within a minute.

use std::ffi::OsString;
use std::io::{BufRead, IsTerminal, Write};

use runtara_connections::NewOAuthApp;
use runtara_connections::oauth_apps;
use sqlx::PgPool;
use zeroize::Zeroizing;

/// The argv[1] that selects this command.
pub const COMMAND: &str = "oauth-apps";

const USAGE: &str = "Usage:
  runtara-server oauth-apps put --id <id> --integration <connection type> --client-id <id> \\
      --scopes \"<scopes>\" [--required-scopes \"<scopes>\"] [--display-name <name>] \\
      [--parameters '<json object>']        (the client secret is read from standard input)
  runtara-server oauth-apps list
  runtara-server oauth-apps remove --id <id>";

#[derive(Debug, PartialEq, Eq)]
pub enum AppsArgs {
    Put(NewOAuthApp),
    List,
    Remove { id: String },
}

/// Parse the process arguments. Returns `None` when they don't select this
/// command, so the caller falls through to starting the server.
pub fn parse_args(mut args: impl Iterator<Item = OsString>) -> Option<Result<AppsArgs, String>> {
    let _program = args.next();
    if args.next()?.to_str() != Some(COMMAND) {
        return None;
    }
    Some(parse_action(args))
}

fn parse_action(mut args: impl Iterator<Item = OsString>) -> Result<AppsArgs, String> {
    let action = args
        .next()
        .and_then(|action| action.into_string().ok())
        .ok_or_else(|| USAGE.to_string())?;
    match action.as_str() {
        "list" => match args.next() {
            None => Ok(AppsArgs::List),
            Some(_) => Err(format!("list takes no arguments\n{USAGE}")),
        },
        "put" => {
            let mut options = parse_options(
                args,
                &[
                    "--id",
                    "--integration",
                    "--client-id",
                    "--scopes",
                    "--required-scopes",
                    "--display-name",
                    "--parameters",
                ],
            )?;
            let mut required = |name: &str| {
                options
                    .remove(name)
                    .ok_or_else(|| format!("{name} is required\n{USAGE}"))
            };
            let id = required("--id")?;
            let integration_id = required("--integration")?;
            let client_id = required("--client-id")?;
            let scopes = required("--scopes")?;
            let parameters = match options.remove("--parameters") {
                Some(json) => serde_json::from_str::<serde_json::Value>(&json)
                    .ok()
                    .filter(serde_json::Value::is_object)
                    .ok_or_else(|| format!("--parameters must be a JSON object\n{USAGE}"))?,
                None => serde_json::json!({}),
            };
            Ok(AppsArgs::Put(NewOAuthApp {
                display_name: options
                    .remove("--display-name")
                    .unwrap_or_else(|| id.clone()),
                required_scopes: options.remove("--required-scopes").unwrap_or_default(),
                id,
                integration_id,
                client_id,
                scopes,
                parameters,
            }))
        }
        "remove" => {
            let mut options = parse_options(args, &["--id"])?;
            let id = options
                .remove("--id")
                .ok_or_else(|| format!("--id is required\n{USAGE}"))?;
            Ok(AppsArgs::Remove { id })
        }
        other => Err(format!("unknown action '{other}'\n{USAGE}")),
    }
}

/// `--name value` and `--name=value` pairs, each of `allowed` at most once.
fn parse_options(
    mut args: impl Iterator<Item = OsString>,
    allowed: &[&str],
) -> Result<std::collections::HashMap<String, String>, String> {
    let mut options = std::collections::HashMap::new();
    while let Some(arg) = args.next() {
        let arg = arg
            .into_string()
            .map_err(|_| format!("arguments must be valid UTF-8\n{USAGE}"))?;
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
            None => (arg, None),
        };
        if !allowed.contains(&name.as_str()) {
            return Err(format!("unexpected argument '{name}'\n{USAGE}"));
        }
        let value = match inline {
            Some(value) => value,
            None => args
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(|| format!("{name} needs a value\n{USAGE}"))?,
        };
        if value.trim().is_empty() {
            return Err(format!("{name} needs a value\n{USAGE}"));
        }
        if options.insert(name.clone(), value).is_some() {
            return Err(format!("{name} is given twice\n{USAGE}"));
        }
    }
    Ok(options)
}

/// One line of standard input, without its line ending: the client secret.
fn read_secret() -> Result<Zeroizing<String>, String> {
    let stdin = std::io::stdin();
    if stdin.is_terminal() {
        eprint!("Client secret (it is shown as you type; pipe it in to avoid that): ");
        let _ = std::io::stderr().flush();
    }
    let mut line = Zeroizing::new(String::new());
    stdin
        .lock()
        .read_line(&mut line)
        .map_err(|error| format!("the client secret could not be read: {error}"))?;
    let secret = Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_owned());
    if secret.is_empty() {
        return Err("no client secret was given on standard input".to_string());
    }
    Ok(secret)
}

pub async fn run(pool: PgPool, args: AppsArgs) -> Result<(), String> {
    match args {
        AppsArgs::List => {
            let apps = oauth_apps::entered(&pool).await?;
            if apps.is_empty() {
                println!("No platform OAuth apps are stored.");
            }
            for app in apps {
                println!(
                    "{}\t{}\tclient {}\tscopes: {}\tparameters: {}",
                    app.id, app.integration_id, app.client_id, app.scopes, app.parameters
                );
            }
            Ok(())
        }
        AppsArgs::Remove { id } => {
            if oauth_apps::remove(&pool, &id).await? {
                println!("Removed '{id}'. Connections on it no longer work.");
                Ok(())
            } else {
                Err(format!("there is no platform OAuth app '{id}'"))
            }
        }
        AppsArgs::Put(app) => {
            // A vendor's connection type is the release's, declared: known
            // once the release's components are read.
            let components = std::env::var_os("RUNTARA_AGENT_COMPONENTS_DIR")
                .filter(|dir| !dir.is_empty())
                .map(std::path::PathBuf::from);
            if let Some(dir) = &components {
                runtara_admin::oauth_apps::register_connection_types_from_dir(dir)?;
            }
            // Checked before the secret is asked for.
            oauth_apps::check_app(&app).map_err(|error| {
                if components.is_none()
                    && runtara_connections::registry::find_connection_type(&app.integration_id)
                        .is_none()
                {
                    format!(
                        "{error} (a vendor's connection type is the release's: set \
                         RUNTARA_AGENT_COMPONENTS_DIR to its components directory)"
                    )
                } else {
                    error
                }
            })?;
            let secret = read_secret()?;
            let sealed =
                runtara_connections::sealed::ready_from_env(pool.clone(), crate::seal_allowances())
                    .await?;
            oauth_apps::put(&pool, &sealed, &app, &secret).await?;
            println!("Stored '{}', with its client secret sealed.", app.id);
            Ok(())
        }
    }
}

/// The platform's apps, each tenant offered those its row allows
/// (`tenants.oauth_apps`, [`crate::limits`]): every one when it says none.
pub struct TenantOAuthApps {
    apps: std::sync::Arc<dyn oauth_apps::OAuthApps>,
}

impl TenantOAuthApps {
    pub fn new(apps: std::sync::Arc<dyn oauth_apps::OAuthApps>) -> Self {
        Self { apps }
    }
}

impl oauth_apps::OAuthApps for TenantOAuthApps {
    fn get(
        &self,
        tenant: &str,
        app_id: &str,
    ) -> Option<std::sync::Arc<runtara_connections::OAuthAppCredentials>> {
        if !crate::limits::for_tenant(tenant).allows_oauth_app(app_id) {
            return None;
        }
        self.apps.get(tenant, app_id)
    }

    fn available(&self, tenant: &str) -> Vec<runtara_connections::OAuthAppSummary> {
        let limits = crate::limits::for_tenant(tenant);
        self.apps
            .available(tenant)
            .into_iter()
            .filter(|app| limits.allows_oauth_app(&app.id))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Option<Result<AppsArgs, String>> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn other_invocations_fall_through_to_the_server() {
        assert_eq!(parse(&["runtara-server"]), None);
        assert_eq!(parse(&["runtara-server", "object-model"]), None);
    }

    #[test]
    fn an_app_is_entered_without_its_secret_among_the_arguments() {
        let put = parse(&[
            "runtara-server",
            COMMAND,
            "put",
            "--id",
            "crm-eu",
            "--integration=example_crm",
            "--client-id",
            "1000.abc",
            "--scopes",
            "crm.read",
            "--parameters",
            r#"{"region":"eu"}"#,
        ]);
        assert_eq!(
            put,
            Some(Ok(AppsArgs::Put(NewOAuthApp {
                id: "crm-eu".into(),
                integration_id: "example_crm".into(),
                display_name: "crm-eu".into(),
                client_id: "1000.abc".into(),
                scopes: "crm.read".into(),
                required_scopes: String::new(),
                parameters: serde_json::json!({"region": "eu"}),
            })))
        );
        for bad in [
            &["runtara-server", COMMAND][..],
            &["runtara-server", COMMAND, "put"][..],
            &["runtara-server", COMMAND, "put", "--id", "a"][..],
            &[
                "runtara-server",
                COMMAND,
                "put",
                "--id=a",
                "--integration=x",
                "--client-id=c",
                "--scopes=s",
                "--client-secret=s",
            ][..],
            &[
                "runtara-server",
                COMMAND,
                "put",
                "--id=a",
                "--integration=x",
                "--client-id=c",
                "--scopes=s",
                "--parameters=[1]",
            ][..],
            &["runtara-server", COMMAND, "put", "--id=a", "--id=b"][..],
            &["runtara-server", COMMAND, "seal"][..],
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad:?}");
        }
    }

    #[test]
    fn the_other_actions_take_what_they_name() {
        assert_eq!(
            parse(&["runtara-server", COMMAND, "list"]),
            Some(Ok(AppsArgs::List))
        );
        assert_eq!(
            parse(&["runtara-server", COMMAND, "remove", "--id", "books"]),
            Some(Ok(AppsArgs::Remove { id: "books".into() }))
        );
        for bad in [
            &["runtara-server", COMMAND, "list", "--all"][..],
            &["runtara-server", COMMAND, "remove"][..],
            &["runtara-server", COMMAND, "import", "apps.json"][..],
        ] {
            assert!(matches!(parse(bad), Some(Err(_))), "{bad:?}");
        }
    }

    struct Platform;
    impl oauth_apps::OAuthApps for Platform {
        fn get(
            &self,
            _tenant: &str,
            app_id: &str,
        ) -> Option<std::sync::Arc<runtara_connections::OAuthAppCredentials>> {
            Some(std::sync::Arc::new(
                runtara_connections::OAuthAppCredentials {
                    app_id: app_id.into(),
                    integration_id: "example_books".into(),
                    display_name: app_id.into(),
                    client_id: "platform-client".into(),
                    client_secret: serde_json::json!({}),
                    parameters: serde_json::json!({}),
                    scopes: "oauth".into(),
                    required_scopes: "oauth".into(),
                },
            ))
        }
        fn available(&self, _tenant: &str) -> Vec<runtara_connections::OAuthAppSummary> {
            ["books", "slack"]
                .into_iter()
                .map(|id| runtara_connections::OAuthAppSummary {
                    id: id.into(),
                    integration_id: id.into(),
                    display_name: id.into(),
                    scopes: String::new(),
                    required_scopes: String::new(),
                })
                .collect()
        }
    }

    #[test]
    fn a_tenant_is_offered_the_apps_its_row_allows() {
        use oauth_apps::OAuthApps as _;
        let rows = [
            ("oauth-null", None),
            ("oauth-list", Some(vec!["books".to_string()])),
            ("oauth-empty", Some(Vec::new())),
        ];
        for (tenant, oauth_apps) in &rows {
            crate::limits::cache().put(
                tenant,
                Some(crate::limits::TenantLimits {
                    oauth_apps: oauth_apps.clone(),
                    ..Default::default()
                }),
            );
        }
        let apps = TenantOAuthApps::new(std::sync::Arc::new(Platform));
        let offered = |tenant: &str| {
            apps.available(tenant)
                .into_iter()
                .map(|app| app.id)
                .collect::<Vec<_>>()
        };
        assert_eq!(offered("oauth-null"), ["books", "slack"]);
        assert_eq!(offered("oauth-list"), ["books"]);
        assert!(offered("oauth-empty").is_empty());
        assert!(apps.get("oauth-null", "slack").is_some());
        assert!(apps.get("oauth-list", "books").is_some());
        assert!(apps.get("oauth-list", "slack").is_none());
        assert!(apps.get("oauth-empty", "books").is_none());
    }
}
