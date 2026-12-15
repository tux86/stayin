//! AWS: the first provider. SSO profiles and `role_arn` chains from
//! `~/.aws/config`, kept fresh in `~/.aws/credentials`.

pub mod add;
pub mod api;
pub mod assume;
pub mod credfile;
pub mod creds;
pub mod demo;
pub mod http;
pub mod ini;
pub mod paths;
pub mod profiles;
pub mod provider;
pub mod resolve;
pub mod sigv4;
pub mod sso;

pub use provider::AwsProvider;

#[cfg(test)]
pub mod testing;
