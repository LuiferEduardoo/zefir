//! Import of a Docker Compose file (plan 0013), pure.
//!
//! The file arrives as a tree of [`Node`]s (reading YAML is not the domain's
//! work), next to the env files and the decisions of the user. [`plan`] turns
//! them into a [`ComposePlan`]: the services to create, their order and what
//! there is to say about the file as [`Finding`]s.
//!
//! - Nothing is dropped in silence. [`TOP_LEVEL_KEYS`] and [`SERVICE_KEYS`] hold
//!   the decision about every key of the [Compose Specification]; an unknown key
//!   is a blocker.
//! - Values are [`Text`]s: they carry whether a credential went into them, so
//!   that one can never end up in a part of a service other users can read.
//!   Findings never quote the value of a variable or a command.
//! - A path of the server is only mounted if the bind-mount policy allows it and
//!   the user confirmed that very path.
//!
//! Behaviour the specification leaves open follows `docker compose` 5.1.3; the
//! tests hold results recorded from it.
//!
//! [Compose Specification]: https://github.com/compose-spec/compose-spec/tree/2109aa20513b6aa60c40c994b7b1496911734187

mod env_file;
mod finding;
mod keys;
mod node;
mod plan;
mod planner;
mod scalar;
mod service;
mod text;
mod volumes;

#[cfg(test)]
mod test_yaml;
#[cfg(test)]
mod tests;

pub use env_file::{EnvFileError, EnvFileProblem, EnvFormat, EnvLine, parse_env_file};
pub use finding::{Code, Finding, Level, Reason};
pub use keys::{Decision, SERVICE_KEYS, TOP_LEVEL_KEYS};
pub use node::{Entry, Node, NodeValue, Scalar};
pub use plan::{
    Choices, ComposePlan, EnvFileUse, PlannedService, PlannedVariable, SecretReason, ServiceChoices,
};
pub use planner::{DOTENV, Import, MAX_FINDINGS, MAX_SERVICES, MAX_TEXT, plan};
pub use text::{Budget, MAX_NESTED_DEFAULTS, Text, TextError, Variables, interpolate};
