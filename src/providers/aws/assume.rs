//! `sts:AssumeRole` for profiles that chain off another profile
//! (`role_arn` + `source_profile`), optionally gated on an MFA code.

use super::api::{Api, ApiError, AssumeRoleRequest};
use super::creds::{Credentials, Failure};
use super::profiles::AssumeProfile;

/// STS accepts `[\w+=,.@-]{2,64}` here and rejects the whole call otherwise.
pub fn role_session_name(profile: &AssumeProfile) -> String {
    if let Some(name) = &profile.role_session_name {
        return name.clone();
    }
    format!("stayin-{}", profile.name)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_+=,.@-".contains(c) {
                c
            } else {
                '-'
            }
        })
        .take(64)
        .collect()
}

pub fn request(profile: &AssumeProfile, mfa_code: Option<&str>) -> AssumeRoleRequest {
    AssumeRoleRequest {
        role_arn: profile.role_arn.clone(),
        role_session_name: role_session_name(profile),
        duration_seconds: profile.duration_seconds,
        external_id: profile.external_id.clone(),
        serial_number: profile.mfa_serial.clone(),
        token_code: mfa_code.map(str::to_string),
    }
}

/// Errors STS raises about the *source* credentials rather than the role.
const SOURCE_ERRORS: &[&str] = &[
    "ExpiredToken",
    "ExpiredTokenException",
    "InvalidClientTokenId",
    "UnrecognizedClientException",
];

pub fn classify_error(error: &ApiError, profile: &AssumeProfile) -> Failure {
    if SOURCE_ERRORS.contains(&error.code.as_str()) {
        return Failure::Denied(format!(
            "credentials from {} were rejected: {}",
            profile.source_profile, error.message
        ));
    }
    if error.code.starts_with("AccessDenied") {
        // STS answers a missing or wrong MFA code with a plain AccessDenied.
        // Reported as "no access", it is the one message guaranteed to stop
        // the user entering the code that would have worked.
        let message = error.message.to_ascii_lowercase();
        if message.contains("multifactorauthentication") || message.contains("mfa") {
            return Failure::MfaRequired(error.message.clone());
        }
        return Failure::Denied(format!(
            "cannot assume {}: {}",
            profile.role_arn, error.message
        ));
    }
    if error.message.is_empty() {
        Failure::Unavailable("could not reach AWS STS".to_string())
    } else {
        Failure::Unavailable(error.message.clone())
    }
}

/// Exchange the source profile's credentials for the chained role's.
pub fn assume(
    api: &dyn Api,
    profile: &AssumeProfile,
    source: &Credentials,
    region: &str,
    mfa_code: Option<&str>,
) -> Result<Credentials, Failure> {
    api.assume_role(region, source, &request(profile, mfa_code))
        .map_err(|error| classify_error(&error, profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> AssumeProfile {
        AssumeProfile {
            name: "prod admin/eu".into(),
            role_arn: "arn:aws:iam::3:role/Admin".into(),
            source_profile: "dev".into(),
            region: None,
            mfa_serial: Some("arn:aws:iam::3:mfa/me".into()),
            external_id: None,
            role_session_name: None,
            duration_seconds: Some(900),
        }
    }

    #[test]
    fn the_session_name_is_made_safe_for_sts() {
        assert_eq!(role_session_name(&profile()), "stayin-prod-admin-eu");
        let long = AssumeProfile {
            name: "x".repeat(100),
            ..profile()
        };
        assert_eq!(role_session_name(&long).len(), 64);
        let named = AssumeProfile {
            role_session_name: Some("mine".into()),
            ..profile()
        };
        assert_eq!(role_session_name(&named), "mine");
    }

    #[test]
    fn the_request_carries_the_mfa_device_and_code() {
        let built = request(&profile(), Some("123456"));
        assert_eq!(
            built.serial_number.as_deref(),
            Some("arn:aws:iam::3:mfa/me")
        );
        assert_eq!(built.token_code.as_deref(), Some("123456"));
        assert_eq!(built.duration_seconds, Some(900));
        assert_eq!(request(&profile(), None).token_code, None);
    }

    #[test]
    fn failures_are_attributed_to_the_right_cause() {
        let classify =
            |code: &str, message: &str| classify_error(&ApiError::new(code, message), &profile());
        assert!(
            matches!(classify("ExpiredToken", "expired"), Failure::Denied(m) if m.starts_with("credentials from dev were rejected"))
        );
        assert!(matches!(
            classify(
                "AccessDenied",
                "MultiFactorAuthentication failed with invalid MFA one time pass code"
            ),
            Failure::MfaRequired(_)
        ));
        assert!(
            matches!(classify("AccessDenied", "not authorized to perform sts:AssumeRole"), Failure::Denied(m) if m.starts_with("cannot assume arn:aws:iam::3:role/Admin"))
        );
        assert_eq!(
            classify("", ""),
            Failure::Unavailable("could not reach AWS STS".into())
        );
    }
}
