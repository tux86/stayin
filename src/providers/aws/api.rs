//! Every call stayin makes to AWS, as one trait.
//!
//! The implementations are the only code that touches the network, so all the
//! logic around them — caching, chaining, classifying failures — runs in tests
//! against a fake with no network at all.

use chrono::{DateTime, Utc};

use super::creds::Credentials;

/// A failed call. `code` is the AWS error name (`ExpiredTokenException`,
/// `AccessDenied`, …) and is empty when AWS was never reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            code: String::new(),
            message: message.into(),
        }
    }

    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.code.is_empty(), self.message.is_empty()) {
            (false, false) => write!(f, "{}: {}", self.code, self.message),
            (false, true) => write!(f, "{}", self.code),
            _ => write!(f, "{}", self.message),
        }
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientRegistration {
    pub client_id: String,
    pub client_secret: String,
    pub expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthorization {
    pub device_code: String,
    pub user_code: String,
    /// The portal URL with the code already embedded.
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grant<'a> {
    DeviceCode(&'a str),
    RefreshToken(&'a str),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenResponse {
    pub access_token: String,
    pub expires_in: Option<u64>,
    pub refresh_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: String,
    pub name: String,
    pub email: Option<String>,
}

impl Account {
    /// How the account is labelled everywhere it is shown.
    pub fn label(&self) -> &str {
        if !self.name.is_empty() {
            &self.name
        } else {
            self.email
                .as_deref()
                .filter(|e| !e.is_empty())
                .unwrap_or(&self.id)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AssumeRoleRequest {
    pub role_arn: String,
    pub role_session_name: String,
    pub duration_seconds: Option<u64>,
    pub external_id: Option<String>,
    pub serial_number: Option<String>,
    pub token_code: Option<String>,
}

pub trait Api: Send + Sync {
    fn register_client(
        &self,
        region: &str,
        scopes: Option<&[String]>,
    ) -> ApiResult<ClientRegistration>;

    fn start_device_authorization(
        &self,
        region: &str,
        client: &ClientRegistration,
        start_url: &str,
    ) -> ApiResult<DeviceAuthorization>;

    fn create_token(
        &self,
        region: &str,
        client_id: &str,
        client_secret: &str,
        grant: Grant<'_>,
    ) -> ApiResult<TokenResponse>;

    fn role_credentials(
        &self,
        region: &str,
        access_token: &str,
        account_id: &str,
        role_name: &str,
    ) -> ApiResult<Credentials>;

    fn list_accounts(
        &self,
        region: &str,
        access_token: &str,
        next_token: Option<&str>,
    ) -> ApiResult<Page<Account>>;

    fn list_account_roles(
        &self,
        region: &str,
        access_token: &str,
        account_id: &str,
        next_token: Option<&str>,
    ) -> ApiResult<Page<String>>;

    fn assume_role(
        &self,
        region: &str,
        source: &Credentials,
        request: &AssumeRoleRequest,
    ) -> ApiResult<Credentials>;

    /// Exchange credentials for a console sign-in token.
    fn signin_token(&self, credentials: &Credentials) -> ApiResult<String>;
}

/// Walk every page of a paginated listing.
///
/// A caller that forgets `next_token` silently sees only the first hundred
/// accounts, which looks exactly like having no access to the rest. The
/// repeated-token guard is insurance against a server that never advances.
pub fn collect_pages<T>(
    mut fetch: impl FnMut(Option<&str>) -> ApiResult<Page<T>>,
) -> ApiResult<Vec<T>> {
    let mut all = Vec::new();
    let mut next: Option<String> = None;
    loop {
        let page = fetch(next.as_deref())?;
        all.extend(page.items);
        match page.next_token {
            Some(token) if next.as_deref() != Some(token.as_str()) && !token.is_empty() => {
                next = Some(token)
            }
            _ => return Ok(all),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_followed_to_the_end() {
        let mut calls = Vec::new();
        let all = collect_pages(|next| {
            calls.push(next.map(str::to_string));
            Ok(match next {
                None => Page {
                    items: vec![1, 2],
                    next_token: Some("a".into()),
                },
                Some("a") => Page {
                    items: vec![3],
                    next_token: Some("b".into()),
                },
                _ => Page {
                    items: vec![4],
                    next_token: None,
                },
            })
        });
        assert_eq!(all, Ok(vec![1, 2, 3, 4]));
        assert_eq!(calls, [None, Some("a".to_string()), Some("b".to_string())]);
    }

    #[test]
    fn a_server_that_never_advances_does_not_spin_forever() {
        let all = collect_pages(|_| {
            Ok(Page {
                items: vec![1],
                next_token: Some("same".into()),
            })
        });
        assert_eq!(all, Ok(vec![1, 1]));
    }

    #[test]
    fn accounts_fall_back_to_email_then_id_for_a_label() {
        let account = |name: &str, email: Option<&str>| Account {
            id: "1".into(),
            name: name.into(),
            email: email.map(str::to_string),
        };
        assert_eq!(account("Prod", Some("a@b")).label(), "Prod");
        assert_eq!(account("", Some("a@b")).label(), "a@b");
        assert_eq!(account("", None).label(), "1");
    }
}
