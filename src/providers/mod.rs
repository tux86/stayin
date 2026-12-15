//! One module per provider. A provider owns everything specific to where its
//! sessions come from; nothing outside its module knows those details.

use std::sync::Arc;

use crate::core::provider::Provider;

pub mod aws;

/// Every provider stayin ships with. Adding one is a new module and a line here.
pub fn all() -> Vec<Arc<dyn Provider>> {
    vec![Arc::new(aws::AwsProvider::from_env())]
}
