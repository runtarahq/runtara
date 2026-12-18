//! What a provider's answer to a request says about the credentials it was
//! sent with.
//!
//! Only a type whose credentials are entered and sent as they are (a key, a
//! password, a bearer token) is judged by its answers. An authorization-code
//! connection's status is its authorization flow's, and a client-credentials
//! connection's is its token endpoint's (`ConnectionsFacade`'s mint): an API
//! answering one of their tokens 401 may mean the token, not the credentials.

use crate::auth::provider_auth::is_client_credentials;
use crate::types::ConnectionStatus;

/// The statuses with which a type's API refuses its credentials when its
/// declaration names none.
const DEFAULT_REFUSED_ON: &[u16] = &[401];

/// What an answer says about the credentials a request was sent with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialsVerdict {
    /// The provider took them: a 2xx.
    Accepted,
    /// The provider refused them: a status the type names for it.
    Refused,
}

/// What an answer with HTTP `status`, to a request made with a connection
/// of `integration_id`, says about its credentials: nothing (`None`) unless
/// the type is judged by its answers and the status is a success or one the
/// type refuses credentials with.
pub fn credentials_verdict(integration_id: &str, status: u16) -> Option<CredentialsVerdict> {
    let meta = crate::registry::find_connection_type(integration_id)?;
    if meta.oauth_config.is_some() || is_client_credentials(Some(meta)) {
        return None;
    }
    if (200..300).contains(&status) {
        return Some(CredentialsVerdict::Accepted);
    }
    let declared = crate::declared::find(integration_id)
        .and_then(|declared| declared.declaration.credentials_refused_on.clone());
    let refused = match &declared {
        Some(statuses) => statuses.contains(&status),
        None => DEFAULT_REFUSED_ON.contains(&status),
    };
    refused.then_some(CredentialsVerdict::Refused)
}

/// The status an answer with HTTP `status` moves a connection of
/// `integration_id` to from `held`, if it moves it: a success makes an
/// untried or refused connection `ACTIVE`, a refusal makes an untried or
/// working one `INVALID_CREDENTIALS`. Any other answer, or a connection
/// waiting on a member (a reconnect, a confirmation), stays as it is.
pub fn status_after(
    integration_id: &str,
    status: u16,
    held: &ConnectionStatus,
) -> Option<ConnectionStatus> {
    match (credentials_verdict(integration_id, status)?, held) {
        (
            CredentialsVerdict::Accepted,
            ConnectionStatus::Unknown | ConnectionStatus::InvalidCredentials,
        ) => Some(ConnectionStatus::Active),
        (CredentialsVerdict::Refused, ConnectionStatus::Unknown | ConnectionStatus::Active) => {
            Some(ConnectionStatus::InvalidCredentials)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_change_of_status_is_written() {
        use ConnectionStatus::*;
        let key = "http_api_key";
        assert_eq!(status_after(key, 200, &Unknown), Some(Active));
        assert_eq!(status_after(key, 200, &InvalidCredentials), Some(Active));
        assert_eq!(status_after(key, 200, &Active), None);
        assert_eq!(status_after(key, 401, &Unknown), Some(InvalidCredentials));
        assert_eq!(status_after(key, 401, &Active), Some(InvalidCredentials));
        assert_eq!(status_after(key, 401, &InvalidCredentials), None);
        for waiting in [RequiresReconnection, PendingConfirmation] {
            assert_eq!(status_after(key, 200, &waiting), None);
            assert_eq!(status_after(key, 401, &waiting), None);
        }
    }

    #[test]
    fn a_key_is_accepted_by_a_success_and_refused_by_a_401() {
        assert_eq!(
            credentials_verdict("http_api_key", 200),
            Some(CredentialsVerdict::Accepted)
        );
        assert_eq!(
            credentials_verdict("http_api_key", 204),
            Some(CredentialsVerdict::Accepted)
        );
        assert_eq!(
            credentials_verdict("http_api_key", 401),
            Some(CredentialsVerdict::Refused)
        );
    }

    #[test]
    fn other_answers_say_nothing_about_the_key() {
        // A 403 is most often a missing permission, a 404 a wrong path, a
        // 429 or 5xx the provider's own trouble.
        for status in [301, 400, 403, 404, 429, 500, 503] {
            assert_eq!(
                credentials_verdict("http_api_key", status),
                None,
                "{status}"
            );
        }
    }

    #[test]
    fn oauth_types_are_judged_by_their_flows_not_their_answers() {
        for integration_id in [
            "http_oauth2_client_credentials",
            "http_oauth2_authorization_code",
        ] {
            for status in [200, 401] {
                assert_eq!(
                    credentials_verdict(integration_id, status),
                    None,
                    "{integration_id} {status}"
                );
            }
        }
    }

    #[test]
    fn an_unknown_type_says_nothing() {
        assert_eq!(credentials_verdict("no_such_type", 401), None);
    }
}
