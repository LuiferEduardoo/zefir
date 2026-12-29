//! Mapping between the `zefir.agent.v1` protocol ([`zefir_proto::v1`]) and the
//! domain and application types the agent and the Control Plane work with.
//!
//! Both sides use this module: the agent decodes [`ControlMessage`]s and encodes
//! [`AgentMessage`]s, the Control Plane does the opposite.
//!
//! # Conversions
//!
//! Most mapped types live in `zefir-domain` and the generated types in
//! `zefir-proto`, so the orphan rule forbids `From`/`TryFrom` between them. The
//! mapping therefore goes through two local traits:
//!
//! - [`FromProto`]: decodes and validates a generated message, failing with a
//!   [`WireError`] on a bad UUID, an unknown or unspecified enum value, a missing
//!   required field or oneof, an invalid name or an out-of-range number.
//! - [`IntoProto`]: encodes a value; it cannot fail.
//!
//! The envelope types of this module ([`AgentMessage`], [`ControlMessage`],
//! [`Command`], [`Query`], [`Reply`], ...) also implement the standard `TryFrom`
//! (proto → app) and `From` (app → proto).
//!
//! Decoding is structural: every field is a valid value of its type, but
//! cross-field rules ([`zefir_domain::Service::validate`],
//! [`zefir_domain::DesiredSnapshot::validate`], ...) stay with the use cases.
//!
//! # Conventions
//!
//! - Identifiers are canonical UUID strings; instants are [`Timestamp`]
//!   milliseconds; durations are whole milliseconds (sub-millisecond parts are
//!   truncated on encode, and durations beyond `u64::MAX` ms saturate).
//! - The node is never named on the wire (its identity comes from the mTLS peer
//!   certificate), so node-scoped values ([`NodeMetrics`]) carry no node name.
//!
//! # Secrets
//!
//! Plaintext secret values travel only inside the mTLS stream ([`PlainDefinition`],
//! [`zefir_domain::DesiredSnapshot`]). On decode they are moved straight into a
//! zeroizing [`zefir_domain::SecretValue`]; the `Debug` output of every type here
//! (and of the generated `Secret` message) redacts them.
//!
//! [`Timestamp`]: zefir_domain::Timestamp

use std::str::FromStr;
use std::time::Duration;

use thiserror::Error;
use zefir_domain::{Timestamp, ValidationError};

mod backup;
mod deploy;
mod monitor;
mod service;
mod session;
mod shedding;

#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;

pub use monitor::NodeMetrics;
pub use service::PlainDefinition;
pub use session::{
    AgentMessage, Command, CommandKind, ControlMessage, Hello, LogChunk, LogEnd, OpenLogs, Query,
    QueryKind, Reply, ReplyResult, RequestId, Welcome,
};

/// The generated protocol types (`zefir.agent.v1`).
pub use zefir_proto::v1 as proto;

/// A protocol message could not be decoded into a valid value.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WireError {
    /// A required message field or oneof is not set.
    #[error("missing required field `{0}`")]
    Missing(&'static str),
    /// An enum field holds `*_UNSPECIFIED` or a value this version does not know.
    #[error("field `{field}`: unknown or unspecified enum value {value}")]
    UnknownEnum {
        /// The field.
        field: &'static str,
        /// The raw value received.
        value: i32,
    },
    /// A field does not hold a valid value of its type (a malformed UUID, an
    /// invalid name, hostname, image reference or environment variable name...).
    #[error("field `{field}`: {source}")]
    Invalid {
        /// The field.
        field: &'static str,
        /// What is wrong with it.
        #[source]
        source: ValidationError,
    },
    /// A number is outside the range its domain type allows (a port of 0 or above
    /// 65535, a zero threshold...).
    #[error("field `{field}`: {value} is out of range ({expected})")]
    OutOfRange {
        /// The field.
        field: &'static str,
        /// The value received.
        value: u64,
        /// The allowed range.
        expected: &'static str,
    },
}

/// Decodes a generated protocol message into a validated value.
pub trait FromProto<P>: Sized {
    /// Decodes `proto`.
    ///
    /// # Errors
    ///
    /// Returns a [`WireError`] naming the first invalid field.
    fn from_proto(proto: P) -> Result<Self, WireError>;
}

/// Encodes a value as a generated protocol message.
pub trait IntoProto<P> {
    /// Encodes `self`.
    fn into_proto(self) -> P;
}

/// Unwraps a required message field or oneof.
fn required<T>(field: &'static str, value: Option<T>) -> Result<T, WireError> {
    value.ok_or(WireError::Missing(field))
}

/// Parses an identifier, name or other validated string.
fn parse<T: FromStr<Err = ValidationError>>(
    field: &'static str,
    value: &str,
) -> Result<T, WireError> {
    value
        .parse()
        .map_err(|source| WireError::Invalid { field, source })
}

/// Decodes every element of a repeated field.
fn decode_all<T: FromProto<P>, P>(items: Vec<P>) -> Result<Vec<T>, WireError> {
    items.into_iter().map(T::from_proto).collect()
}

/// Encodes every element of a list.
fn encode_all<T: IntoProto<P>, P>(items: Vec<T>) -> Vec<P> {
    items.into_iter().map(IntoProto::into_proto).collect()
}

/// A duration as whole milliseconds (saturating).
fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// An instant from milliseconds since the epoch.
const fn at(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis)
}

/// Maps a protocol enum to a domain enum both ways; `*_UNSPECIFIED` and unknown
/// values are rejected on decode.
macro_rules! enum_mapping {
    (
        $(#[$meta:meta])*
        $decode:ident, $encode:ident, $proto:ty => $domain:ty {
            $($wire:ident <=> $value:path),+ $(,)?
        }
    ) => {
        $(#[$meta])*
        pub(crate) fn $decode(field: &'static str, value: i32) -> Result<$domain, WireError> {
            type Proto = $proto;
            match Proto::try_from(value) {
                $(Ok(Proto::$wire) => Ok($value),)+
                _ => Err(WireError::UnknownEnum { field, value }),
            }
        }

        $(#[$meta])*
        pub(crate) fn $encode(value: $domain) -> i32 {
            type Proto = $proto;
            match value {
                $($value => Proto::$wire as i32,)+
            }
        }
    };
}

pub(crate) use enum_mapping;

impl FromProto<i64> for Timestamp {
    fn from_proto(proto: i64) -> Result<Self, WireError> {
        Ok(at(proto))
    }
}

impl IntoProto<i64> for Timestamp {
    fn into_proto(self) -> i64 {
        self.as_millis()
    }
}
