//! Import of a Docker Compose file (plan 0013), pure.
//!
//! The file arrives as a tree of [`Node`]s (reading YAML is not the domain's
//! work), next to the env files the user supplied. Values are [`Text`]s: they
//! carry whether a credential went into them, so that one can never end up in
//! a part of a service other users can read.
//!
//! Behaviour the [Compose Specification] leaves open follows
//! `docker compose` 5.1.3; the tests hold results recorded from it.
//!
//! [Compose Specification]: https://github.com/compose-spec/compose-spec/tree/2109aa20513b6aa60c40c994b7b1496911734187

mod env_file;
mod node;
mod text;

pub use env_file::{EnvFileError, EnvFileProblem, EnvFormat, EnvLine, parse_env_file};
pub use node::{Entry, Node, NodeValue, Scalar};
pub use text::{Budget, MAX_NESTED_DEFAULTS, Text, TextError, Variables, interpolate};
