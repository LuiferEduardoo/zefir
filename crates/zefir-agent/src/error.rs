//! Agent use case errors.

use thiserror::Error;
use zefir_domain::ports::{CipherError, ProxyError, RepositoryError, RuntimeError};
use zefir_domain::{EnvKey, InvalidTransition, ValidationError};

/// A use case failure.
#[derive(Debug, Error)]
pub enum AgentError {
    /// The service definition or request is invalid.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// The container runtime failed.
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    /// The proxy failed.
    #[error(transparent)]
    Proxy(#[from] ProxyError),
    /// Persistence failed.
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    /// A secret could not be decrypted.
    #[error("secret `{key}`: {source}")]
    Secret {
        /// The secret key.
        key: EnvKey,
        /// The cipher failure (never carries plaintext).
        #[source]
        source: CipherError,
    },
    /// A secret value is not valid UTF-8 and cannot be passed as an environment
    /// variable.
    #[error("secret `{0}` is not valid UTF-8")]
    SecretEncoding(EnvKey),
    /// The service has never been deployed on this node.
    #[error("service `{0}` has not been deployed yet")]
    NotDeployed(String),
    /// A deployment step was attempted out of order.
    #[error(transparent)]
    Transition(#[from] InvalidTransition),
    /// A deployment step failed (migration, readiness...).
    #[error("{0}")]
    Step(String),
    /// The agent cannot serve this request (for example monitoring is disabled).
    #[error("{0}")]
    Unavailable(String),
    /// The request never reached its node: a remote node had no session when
    /// it was to be sent. Unlike [`Self::Unavailable`] after a send, nothing
    /// ran on the node. Raised by the Control Plane's remote agent only; it
    /// never crosses the wire.
    #[error("{0}")]
    Offline(String),
    /// Any other failure, reported by a remote agent: only its message crosses
    /// the wire (see [`crate::wire`]).
    #[error("{0}")]
    Remote(String),
}
