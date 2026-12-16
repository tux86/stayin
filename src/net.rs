//! The HTTPS client every network call is made with.
//!
//! One place decides how stayin talks to the outside: how it names itself,
//! how long it waits, and what an error message may contain. TLS is ureq's
//! default: rustls, with the roots bundled in the binary.
//! Who is called stays with the callers: a provider's own module, and
//! `update` for GitHub.

use std::time::Duration;

use ureq::config::ConfigBuilder;
use ureq::typestate::AgentScope;

/// The settings shared by every agent; the caller adds what is its own (a
/// time limit, a redirect policy) and builds it.
///
/// A 4xx or 5xx answer is a response, not an error: its body and headers say
/// what went wrong, and the callers read them.
pub fn agent_config() -> ConfigBuilder<AgentScope> {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(10)))
        .user_agent(concat!("stayin/", env!("CARGO_PKG_VERSION")))
}

/// Why a request never got an answer, without the URL it was for.
///
/// Some of ureq's own messages quote the URL, and the AWS console sign-in
/// call carries credentials in its query string. This text reaches the
/// status line and stderr, so it is built from the kind of failure alone;
/// a kind not listed here says nothing more than that it failed.
pub fn failure(error: &ureq::Error) -> String {
    match error {
        ureq::Error::Io(io) => io.kind().to_string(),
        ureq::Error::Timeout(timeout) => format!("timed out ({timeout})"),
        ureq::Error::HostNotFound => "host not found".to_string(),
        ureq::Error::ConnectionFailed => "connection failed".to_string(),
        ureq::Error::Rustls(tls) => format!("TLS: {tls}"),
        ureq::Error::Tls(tls) => format!("TLS: {tls}"),
        ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => {
            "unexpected redirect".to_string()
        }
        ureq::Error::BodyExceedsLimit(_) => "the answer is too large".to_string(),
        ureq::Error::Protocol(_) => "the answer is not valid HTTP".to_string(),
        _ => "the request failed".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_never_repeats_the_url_it_was_for() {
        let agent = agent_config().build().new_agent();
        // Nothing listens on port 1, so this fails at once without leaving the machine.
        let refused = agent
            .get("http://127.0.0.1:1/federation?Session=TOP-SECRET-VALUE")
            .call()
            .unwrap_err();
        // ureq quotes a URL it cannot parse.
        let unparsable = agent
            .get("not a url ?Session=TOP-SECRET-VALUE")
            .call()
            .unwrap_err();
        for error in [refused, unparsable] {
            let text = failure(&error);
            assert!(!text.is_empty());
            assert!(!text.contains("TOP-SECRET-VALUE"), "{text}");
            assert!(!text.contains("127.0.0.1"), "{text}");
        }
    }

    #[test]
    fn an_error_status_is_an_answer_to_read() {
        assert!(!agent_config().build().http_status_as_error());
    }
}
