//! The error type returned by every command.

use crate::client::ApiError;
use crate::config::ConfigError;

/// Why a command failed. Every variant makes the binary exit with status 1.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The server answered with an error status or could not be reached.
    #[error(transparent)]
    Api(#[from] ApiError),
    /// The configuration file could not be read or written.
    #[error(transparent)]
    Config(#[from] ConfigError),
    /// The command line is valid for `clap` but not usable (conflicting or
    /// missing values, bad files…).
    #[error("{0}")]
    Usage(String),
    /// The command ran but the outcome is a failure (a deployment failed, a log
    /// stream ended with an error…).
    #[error("{0}")]
    Failed(String),
    /// Writing the output or reading the terminal failed.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
}

impl CliError {
    /// A usage error with the given message.
    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    /// A hint printed after the error, if any (for example "run `zefir login`"
    /// after a `401`).
    #[must_use]
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::Api(ApiError::Status { status: 401, .. }) => {
                Some("run `zefir login` to save a valid token, or set ZEFIR_TOKEN / --token")
            }
            Self::Api(ApiError::Status { status: 403, .. }) => Some(
                "the token lacks the required scope (read < deploy < admin): create one with \
                     the right scope in the dashboard or with `zefir-control token create --scope`",
            ),
            Self::Api(ApiError::Status {
                status: 400,
                message,
                ..
            }) if message.contains("specify a node") => {
                Some("pass --node <name> (see `zefir nodes list`)")
            }
            Self::Config(ConfigError::NoUrl { .. }) => {
                Some("run `zefir login --url https://zefir.example.com`")
            }
            _ => None,
        }
    }
}
