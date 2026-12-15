//! The real `Api`: plain HTTPS to AWS, with no SDK in between.
//!
//! The SSO and OIDC endpoints are unsigned JSON; STS is a signed form POST
//! answering in XML. Each method is a thin request plus a pure parser, and the
//! parsers are what the tests exercise.

use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};

use super::api::*;
use super::creds::{Credentials, parse_iso};
use super::sigv4::{self, percent_encode};

const FORM: &str = "application/x-www-form-urlencoded; charset=utf-8";

pub struct HttpApi {
    agent: ureq::Agent,
}

impl Default for HttpApi {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpApi {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("stayin/", env!("CARGO_PKG_VERSION")))
            .build();
        Self { agent }
    }

    fn post_json(&self, url: &str, body: &Value) -> ApiResult<Value> {
        let response = self
            .agent
            .post(url)
            .set("content-type", "application/json")
            .send_string(&body.to_string());
        parse_json(read(response)?)
    }

    fn get_json(&self, url: &str, access_token: &str) -> ApiResult<Value> {
        let response = self
            .agent
            .get(url)
            .set("x-amz-sso_bearer_token", access_token)
            .call();
        parse_json(read(response)?)
    }
}

/// `amazonaws.com`, or the China partition's own domain.
fn domain(region: &str) -> &'static str {
    if region.starts_with("cn-") {
        "amazonaws.com.cn"
    } else {
        "amazonaws.com"
    }
}

/// A region comes from a hand-edited file and goes into a hostname, so it is
/// checked rather than trusted.
fn host(service: &str, region: &str) -> ApiResult<String> {
    let valid = !region.is_empty()
        && region.len() <= 32
        && region
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !valid {
        return Err(ApiError::transport(format!(
            "'{region}' is not a valid AWS region"
        )));
    }
    Ok(format!("{service}.{region}.{}", domain(region)))
}

/// Set to print every failed AWS call to stderr: the error's name and
/// message, never a request or a token. For bug reports.
const DEBUG_VARIABLE: &str = "STAYIN_DEBUG";

/// A response body, or the AWS error it carries.
fn read(response: Result<ureq::Response, ureq::Error>) -> ApiResult<String> {
    let result = read_response(response);
    if let Err(error) = &result
        && std::env::var_os(DEBUG_VARIABLE).is_some()
    {
        eprintln!("stayin: AWS call failed: {error}");
    }
    result
}

fn read_response(response: Result<ureq::Response, ureq::Error>) -> ApiResult<String> {
    match response {
        Ok(response) => response
            .into_string()
            .map_err(|e| ApiError::transport(e.to_string())),
        Err(ureq::Error::Status(status, response)) => {
            let header = response.header("x-amzn-errortype").map(str::to_string);
            let body = response.into_string().unwrap_or_default();
            Err(error_from(status, header.as_deref(), &body))
        }
        Err(ureq::Error::Transport(transport)) => {
            Err(ApiError::transport(transport_message(&transport)))
        }
    }
}

/// Why a request never got an answer, without the URL it was for.
///
/// ureq's own text includes the full URL, and the console sign-in call
/// carries the credentials in its query string. This message reaches the
/// status line and stderr, so it is built from the kind of failure alone.
fn transport_message(transport: &ureq::Transport) -> String {
    match transport.message() {
        Some(detail) => format!("could not reach AWS: {}: {detail}", transport.kind()),
        None => format!("could not reach AWS: {}", transport.kind()),
    }
}

fn parse_json(body: String) -> ApiResult<Value> {
    serde_json::from_str(&body)
        .map_err(|_| ApiError::transport("AWS returned a response that is not JSON"))
}

/// OAuth error strings, as the names the AWS SDKs give the same failures.
fn oauth_error_name(error: &str) -> Option<&'static str> {
    Some(match error {
        "authorization_pending" => "AuthorizationPendingException",
        "slow_down" => "SlowDownException",
        "expired_token" => "ExpiredTokenException",
        "invalid_grant" => "InvalidGrantException",
        "access_denied" => "AccessDeniedException",
        "invalid_client" => "InvalidClientException",
        "unauthorized_client" => "UnauthorizedClientException",
        "invalid_request" => "InvalidRequestException",
        "invalid_scope" => "InvalidScopeException",
        "unsupported_grant_type" => "UnsupportedGrantTypeException",
        _ => return None,
    })
}

/// The error name and message out of a failed response, wherever AWS put them:
/// the `x-amzn-errortype` header, a JSON `__type` / `code` / OAuth `error`
/// field, or an XML `<Error><Code>`.
pub fn error_from(status: u16, header: Option<&str>, body: &str) -> ApiError {
    // `Name:http://…` in the header, `namespace#Name` in the body.
    let short = |name: &str| {
        name.split(':')
            .next()
            .unwrap_or("")
            .rsplit('#')
            .next()
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let mut code = header.map(short).unwrap_or_default();
    let mut message = String::new();

    if let Ok(json) = serde_json::from_str::<Value>(body) {
        let text = |key: &str| json.get(key).and_then(Value::as_str).map(str::to_string);
        if code.is_empty() {
            code = text("__type")
                .or_else(|| text("code"))
                .or_else(|| text("Code"))
                .map(|name| short(&name))
                .or_else(|| {
                    text("error").map(|e| oauth_error_name(&e).map(str::to_string).unwrap_or(e))
                })
                .unwrap_or_default();
        }
        message = text("message")
            .or_else(|| text("Message"))
            .or_else(|| text("error_description"))
            .unwrap_or_default();
    } else if let Some(error) = xml_text(body, "Error") {
        if code.is_empty() {
            code = xml_text(error, "Code")
                .map(xml_unescape)
                .unwrap_or_default();
        }
        message = xml_text(error, "Message")
            .map(xml_unescape)
            .unwrap_or_default();
    }

    if code.is_empty() {
        code = format!("Http{status}");
    }
    ApiError::new(code, message)
}

/// The text between `<tag>` and `</tag>`, first occurrence.
pub fn xml_text<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&format!("</{tag}>"))? + start;
    Some(&xml[start..end])
}

fn xml_unescape(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn string(json: &Value, key: &str) -> Option<String> {
    json.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn missing(what: &str) -> ApiError {
    ApiError::transport(format!("AWS returned no {what}"))
}

pub fn parse_registration(json: &Value) -> ApiResult<ClientRegistration> {
    Ok(ClientRegistration {
        client_id: string(json, "clientId").ok_or_else(|| missing("client registration"))?,
        client_secret: string(json, "clientSecret")
            .ok_or_else(|| missing("client registration"))?,
        expires_at: json
            .get("clientSecretExpiresAt")
            .and_then(Value::as_i64)
            .and_then(|s| Utc.timestamp_opt(s, 0).single()),
    })
}

pub fn parse_device_authorization(json: &Value) -> ApiResult<DeviceAuthorization> {
    Ok(DeviceAuthorization {
        device_code: string(json, "deviceCode").ok_or_else(|| missing("device code"))?,
        user_code: string(json, "userCode").ok_or_else(|| missing("device code"))?,
        verification_uri: string(json, "verificationUriComplete")
            .ok_or_else(|| missing("verification URL"))?,
        expires_in: json
            .get("expiresIn")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .unwrap_or(600),
        interval: json
            .get("interval")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .unwrap_or(5),
    })
}

pub fn parse_token(json: &Value) -> ApiResult<TokenResponse> {
    Ok(TokenResponse {
        access_token: string(json, "accessToken").ok_or_else(|| missing("access token"))?,
        expires_in: json
            .get("expiresIn")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0),
        refresh_token: string(json, "refreshToken"),
    })
}

pub fn parse_role_credentials(json: &Value) -> ApiResult<Credentials> {
    let role = json
        .get("roleCredentials")
        .ok_or_else(|| missing("role credentials"))?;
    Ok(Credentials {
        access_key_id: string(role, "accessKeyId").ok_or_else(|| missing("role credentials"))?,
        secret_access_key: string(role, "secretAccessKey")
            .ok_or_else(|| missing("role credentials"))?,
        session_token: string(role, "sessionToken"),
        // Milliseconds since the epoch.
        expires_at: role
            .get("expiration")
            .and_then(Value::as_i64)
            .and_then(|ms| Utc.timestamp_millis_opt(ms).single()),
    })
}

pub fn parse_accounts(json: &Value) -> Page<Account> {
    let items = json
        .get("accountList")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|entry| {
                    Some(Account {
                        id: string(entry, "accountId")?,
                        name: string(entry, "accountName").unwrap_or_default(),
                        email: string(entry, "emailAddress"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Page {
        items,
        next_token: string(json, "nextToken"),
    }
}

pub fn parse_roles(json: &Value) -> Page<String> {
    let items = json
        .get("roleList")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|entry| string(entry, "roleName"))
                .collect()
        })
        .unwrap_or_default();
    Page {
        items,
        next_token: string(json, "nextToken"),
    }
}

pub fn assume_role_body(request: &AssumeRoleRequest) -> String {
    let mut params = vec![
        ("Action", "AssumeRole".to_string()),
        ("Version", "2011-06-15".to_string()),
        ("RoleArn", request.role_arn.clone()),
        ("RoleSessionName", request.role_session_name.clone()),
    ];
    if let Some(seconds) = request.duration_seconds {
        params.push(("DurationSeconds", seconds.to_string()));
    }
    if let Some(id) = &request.external_id {
        params.push(("ExternalId", id.clone()));
    }
    if let Some(serial) = &request.serial_number {
        params.push(("SerialNumber", serial.clone()));
    }
    if let Some(code) = &request.token_code {
        params.push(("TokenCode", code.clone()));
    }
    params
        .iter()
        .map(|(key, value)| format!("{key}={}", percent_encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

pub fn parse_assume_role(xml: &str) -> ApiResult<Credentials> {
    let block = xml_text(xml, "Credentials").ok_or_else(|| missing("role credentials"))?;
    let field = |tag: &str| {
        xml_text(block, tag)
            .map(xml_unescape)
            .filter(|s| !s.is_empty())
    };
    Ok(Credentials {
        access_key_id: field("AccessKeyId").ok_or_else(|| missing("role credentials"))?,
        secret_access_key: field("SecretAccessKey").ok_or_else(|| missing("role credentials"))?,
        session_token: Some(field("SessionToken").ok_or_else(|| missing("role credentials"))?),
        expires_at: field("Expiration").and_then(|at| parse_iso(&at)),
    })
}

fn signin_session(credentials: &Credentials) -> String {
    json!({
        "sessionId": credentials.access_key_id,
        "sessionKey": credentials.secret_access_key,
        "sessionToken": credentials.session_token,
    })
    .to_string()
}

impl Api for HttpApi {
    fn register_client(
        &self,
        region: &str,
        scopes: Option<&[String]>,
    ) -> ApiResult<ClientRegistration> {
        let mut body = json!({ "clientName": "stayin", "clientType": "public" });
        if let Some(scopes) = scopes {
            body["scopes"] = json!(scopes);
        }
        parse_registration(&self.post_json(
            &format!("https://{}/client/register", host("oidc", region)?),
            &body,
        )?)
    }

    fn start_device_authorization(
        &self,
        region: &str,
        client: &ClientRegistration,
        start_url: &str,
    ) -> ApiResult<DeviceAuthorization> {
        let body = json!({ "clientId": client.client_id, "clientSecret": client.client_secret, "startUrl": start_url });
        parse_device_authorization(&self.post_json(
            &format!("https://{}/device_authorization", host("oidc", region)?),
            &body,
        )?)
    }

    fn create_token(
        &self,
        region: &str,
        client_id: &str,
        client_secret: &str,
        grant: Grant<'_>,
    ) -> ApiResult<TokenResponse> {
        let mut body = json!({ "clientId": client_id, "clientSecret": client_secret });
        match grant {
            Grant::DeviceCode(code) => {
                body["grantType"] = json!("urn:ietf:params:oauth:grant-type:device_code");
                body["deviceCode"] = json!(code);
            }
            Grant::RefreshToken(token) => {
                body["grantType"] = json!("refresh_token");
                body["refreshToken"] = json!(token);
            }
        }
        parse_token(&self.post_json(&format!("https://{}/token", host("oidc", region)?), &body)?)
    }

    fn role_credentials(
        &self,
        region: &str,
        access_token: &str,
        account_id: &str,
        role_name: &str,
    ) -> ApiResult<Credentials> {
        let url = format!(
            "https://{}/federation/credentials?role_name={}&account_id={}",
            host("portal.sso", region)?,
            percent_encode(role_name),
            percent_encode(account_id)
        );
        parse_role_credentials(&self.get_json(&url, access_token)?)
    }

    fn list_accounts(
        &self,
        region: &str,
        access_token: &str,
        next_token: Option<&str>,
    ) -> ApiResult<Page<Account>> {
        let mut url = format!(
            "https://{}/assignment/accounts?max_result=100",
            host("portal.sso", region)?
        );
        if let Some(token) = next_token {
            url.push_str(&format!("&next_token={}", percent_encode(token)));
        }
        Ok(parse_accounts(&self.get_json(&url, access_token)?))
    }

    fn list_account_roles(
        &self,
        region: &str,
        access_token: &str,
        account_id: &str,
        next_token: Option<&str>,
    ) -> ApiResult<Page<String>> {
        let mut url = format!(
            "https://{}/assignment/roles?account_id={}&max_result=100",
            host("portal.sso", region)?,
            percent_encode(account_id)
        );
        if let Some(token) = next_token {
            url.push_str(&format!("&next_token={}", percent_encode(token)));
        }
        Ok(parse_roles(&self.get_json(&url, access_token)?))
    }

    fn assume_role(
        &self,
        region: &str,
        source: &Credentials,
        request: &AssumeRoleRequest,
    ) -> ApiResult<Credentials> {
        let host = host("sts", region)?;
        let body = assume_role_body(request);
        let signed = sigv4::sign(
            &sigv4::Request {
                method: "POST",
                host: &host,
                path: "/",
                query: "",
                content_type: FORM,
                body: &body,
                region,
                service: "sts",
            },
            source,
            now(),
        );
        let mut call = self
            .agent
            .post(&format!("https://{host}/"))
            .set("content-type", FORM);
        for (name, value) in &signed {
            call = call.set(name, value);
        }
        parse_assume_role(&read(call.send_string(&body))?)
    }

    fn signin_token(&self, credentials: &Credentials) -> ApiResult<String> {
        let url = format!(
            "https://signin.aws.amazon.com/federation?Action=getSigninToken&Session={}",
            percent_encode(&signin_session(credentials))
        );
        let json = parse_json(read(self.agent.get(&url).call())?)?;
        string(&json, "SigninToken").ok_or_else(|| missing("sign-in token"))
    }
}

fn now() -> DateTime<Utc> {
    Utc::now()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_request_never_repeats_its_url() {
        // Nothing listens on port 1, so this fails at once without leaving the machine.
        let response = ureq::get("http://127.0.0.1:1/federation?Session=TOP-SECRET-VALUE").call();
        let error = read(response).unwrap_err();
        assert!(error.code.is_empty());
        assert!(
            error.message.starts_with("could not reach AWS: "),
            "{}",
            error.message
        );
        assert!(
            !error.message.contains("TOP-SECRET-VALUE"),
            "{}",
            error.message
        );
        assert!(!error.message.contains("127.0.0.1"), "{}", error.message);
    }

    #[test]
    fn hosts_follow_the_partition_and_reject_junk_regions() {
        assert_eq!(
            host("oidc", "eu-west-1").unwrap(),
            "oidc.eu-west-1.amazonaws.com"
        );
        assert_eq!(
            host("portal.sso", "cn-north-1").unwrap(),
            "portal.sso.cn-north-1.amazonaws.com.cn"
        );
        assert!(host("sts", "evil.example.com/x").is_err());
        assert!(host("sts", "").is_err());
    }

    #[test]
    fn errors_are_named_from_the_header_first() {
        let error = error_from(
            401,
            Some("UnauthorizedException:http://internal.amazon.com/"),
            r#"{"message":"Session token not found or invalid"}"#,
        );
        assert_eq!(
            error,
            ApiError::new(
                "UnauthorizedException",
                "Session token not found or invalid"
            )
        );
    }

    #[test]
    fn oauth_errors_get_their_sdk_names() {
        let error = error_from(
            400,
            None,
            r#"{"error":"authorization_pending","error_description":"waiting"}"#,
        );
        assert_eq!(
            error,
            ApiError::new("AuthorizationPendingException", "waiting")
        );
        let error = error_from(
            400,
            None,
            r#"{"__type":"com.amazonaws.sso#ForbiddenException","Message":"No access"}"#,
        );
        assert_eq!(error, ApiError::new("ForbiddenException", "No access"));
    }

    #[test]
    fn sts_errors_come_out_of_the_xml() {
        let xml = "<ErrorResponse><Error><Type>Sender</Type><Code>AccessDenied</Code>\
                   <Message>User: a is not authorized &amp; MultiFactorAuthentication failed</Message></Error></ErrorResponse>";
        let error = error_from(403, None, xml);
        assert_eq!(error.code, "AccessDenied");
        assert_eq!(
            error.message,
            "User: a is not authorized & MultiFactorAuthentication failed"
        );
    }

    #[test]
    fn an_unrecognisable_failure_still_has_a_code() {
        assert_eq!(
            error_from(502, None, "<html>bad gateway</html>"),
            ApiError::new("Http502", "")
        );
    }

    #[test]
    fn role_credentials_carry_a_millisecond_expiry() {
        let json = json!({"roleCredentials": {"accessKeyId": "ASIA", "secretAccessKey": "s", "sessionToken": "t", "expiration": 1781182800000i64}});
        let creds = parse_role_credentials(&json).unwrap();
        assert_eq!(creds.access_key_id, "ASIA");
        assert_eq!(creds.expires_at, parse_iso("2026-06-11T13:00:00Z"));
        assert!(parse_role_credentials(&json!({"roleCredentials": {}})).is_err());
    }

    #[test]
    fn listings_skip_unusable_entries_and_keep_the_next_token() {
        let page = parse_accounts(&json!({
            "accountList": [{"accountId": "1", "accountName": "Dev", "emailAddress": "d@x"}, {"accountName": "no id"}],
            "nextToken": "more"
        }));
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.next_token.as_deref(), Some("more"));
        let roles = parse_roles(&json!({"roleList": [{"roleName": "Admin"}, {}]}));
        assert_eq!(
            roles,
            Page {
                items: vec!["Admin".to_string()],
                next_token: None
            }
        );
    }

    #[test]
    fn device_authorization_defaults_its_timings() {
        let auth = parse_device_authorization(
            &json!({"deviceCode": "d", "userCode": "ABCD", "verificationUriComplete": "https://x"}),
        )
        .unwrap();
        assert_eq!((auth.expires_in, auth.interval), (600, 5));
        assert!(
            parse_device_authorization(&json!({"deviceCode": "d", "userCode": "ABCD"})).is_err()
        );
    }

    #[test]
    fn the_assume_role_body_carries_only_what_is_set() {
        let request = AssumeRoleRequest {
            role_arn: "arn:aws:iam::1:role/Admin".into(),
            role_session_name: "stayin-prod".into(),
            serial_number: Some("arn:aws:iam::1:mfa/me".into()),
            token_code: Some("123456".into()),
            ..Default::default()
        };
        assert_eq!(
            assume_role_body(&request),
            "Action=AssumeRole&Version=2011-06-15&RoleArn=arn%3Aaws%3Aiam%3A%3A1%3Arole%2FAdmin&RoleSessionName=stayin-prod\
             &SerialNumber=arn%3Aaws%3Aiam%3A%3A1%3Amfa%2Fme&TokenCode=123456"
        );
    }

    #[test]
    fn assume_role_credentials_come_out_of_the_xml() {
        let xml = "<AssumeRoleResponse><AssumeRoleResult><Credentials><AccessKeyId>ASIA</AccessKeyId>\
                   <SecretAccessKey>s</SecretAccessKey><SessionToken>t&amp;u</SessionToken>\
                   <Expiration>2026-06-11T13:00:00Z</Expiration></Credentials></AssumeRoleResult></AssumeRoleResponse>";
        let creds = parse_assume_role(xml).unwrap();
        assert_eq!(creds.session_token.as_deref(), Some("t&u"));
        assert_eq!(creds.expires_at, parse_iso("2026-06-11T13:00:00Z"));
        assert!(parse_assume_role("<AssumeRoleResponse/>").is_err());
    }
}
