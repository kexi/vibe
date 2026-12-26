//! Upgrade check and npm registry metadata handling for vibe.

pub mod command;
pub mod http;
pub mod upgrade_meta;

pub use command::{upgrade_command_run, UpgradeEnv};
#[cfg(any(test, feature = "test-util"))]
pub use http::FakeHttpClient;
pub use http::{HttpClient, HttpResponse, UreqClient, MAX_RESPONSE_SIZE};
