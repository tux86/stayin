//! A scripted `Api` for tests: each call pops the next prepared answer and is
//! recorded, so a test asserts both what came back and what was asked.

use std::collections::VecDeque;
use std::sync::Mutex;

use super::api::*;
use super::creds::Credentials;

#[derive(Default)]
pub struct FakeApi {
    pub role_credentials: Mutex<VecDeque<ApiResult<Credentials>>>,
    pub assume_role: Mutex<VecDeque<ApiResult<Credentials>>>,
    pub create_token: Mutex<VecDeque<ApiResult<TokenResponse>>>,
    pub accounts: Mutex<VecDeque<ApiResult<Page<Account>>>>,
    pub roles: Mutex<VecDeque<ApiResult<Page<String>>>>,
    pub calls: Mutex<Vec<String>>,
}

fn next<T>(queue: &Mutex<VecDeque<ApiResult<T>>>, what: &str) -> ApiResult<T> {
    queue
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| Err(ApiError::transport(format!("unexpected {what} call"))))
}

impl FakeApi {
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

pub fn temporary(key: &str, expires_at: &str) -> Credentials {
    Credentials {
        access_key_id: key.to_string(),
        secret_access_key: "secret".to_string(),
        session_token: Some("token".to_string()),
        expires_at: super::creds::parse_iso(expires_at),
    }
}

impl Api for FakeApi {
    fn register_client(
        &self,
        region: &str,
        scopes: Option<&[String]>,
    ) -> ApiResult<ClientRegistration> {
        self.record(format!(
            "register {region} scopes={}",
            scopes.map(|s| s.join(",")).unwrap_or_else(|| "-".into())
        ));
        Ok(ClientRegistration {
            client_id: "client".into(),
            client_secret: "client-secret".into(),
            expires_at: None,
        })
    }

    fn start_device_authorization(
        &self,
        region: &str,
        _client: &ClientRegistration,
        start_url: &str,
    ) -> ApiResult<DeviceAuthorization> {
        self.record(format!("device {region} {start_url}"));
        Ok(DeviceAuthorization {
            device_code: "device".into(),
            user_code: "ABCD-EFGH".into(),
            verification_uri: format!("{start_url}/#/device?user_code=ABCD-EFGH"),
            expires_in: 600,
            interval: 5,
        })
    }

    fn create_token(
        &self,
        _region: &str,
        _client_id: &str,
        _client_secret: &str,
        grant: Grant<'_>,
    ) -> ApiResult<TokenResponse> {
        self.record(match grant {
            Grant::DeviceCode(code) => format!("token device={code}"),
            Grant::RefreshToken(token) => format!("token refresh={token}"),
        });
        next(&self.create_token, "create_token")
    }

    fn role_credentials(
        &self,
        region: &str,
        access_token: &str,
        account_id: &str,
        role_name: &str,
    ) -> ApiResult<Credentials> {
        self.record(format!(
            "role-credentials {region} {access_token} {account_id} {role_name}"
        ));
        next(&self.role_credentials, "role_credentials")
    }

    fn list_accounts(
        &self,
        _region: &str,
        _access_token: &str,
        next_token: Option<&str>,
    ) -> ApiResult<Page<Account>> {
        self.record(format!("accounts next={}", next_token.unwrap_or("-")));
        next(&self.accounts, "list_accounts")
    }

    fn list_account_roles(
        &self,
        _region: &str,
        _access_token: &str,
        account_id: &str,
        next_token: Option<&str>,
    ) -> ApiResult<Page<String>> {
        self.record(format!(
            "roles {account_id} next={}",
            next_token.unwrap_or("-")
        ));
        next(&self.roles, "list_account_roles")
    }

    fn assume_role(
        &self,
        region: &str,
        source: &Credentials,
        request: &AssumeRoleRequest,
    ) -> ApiResult<Credentials> {
        self.record(format!(
            "assume {region} {} as {} with {} code={}",
            request.role_arn,
            request.role_session_name,
            source.access_key_id,
            request.token_code.as_deref().unwrap_or("-")
        ));
        next(&self.assume_role, "assume_role")
    }

    fn signin_token(&self, credentials: &Credentials) -> ApiResult<String> {
        self.record(format!("signin {}", credentials.access_key_id));
        Ok("signin-token".into())
    }
}
