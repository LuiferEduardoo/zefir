//! Running a program inside a managed container.

use async_trait::async_trait;

use super::{BoxStream, ByteStream, RuntimeError};
use crate::SecretValue;

/// How much of a program's standard error is kept.
pub const EXEC_STDERR_TAIL_BYTES: usize = 8 * 1024;

/// A program to run inside a running container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecSpec {
    /// The program and its arguments. Anyone who can list processes or read
    /// Docker's events sees them: never put a secret here.
    pub argv: Vec<String>,
    /// Extra environment, which is where secrets go.
    pub env: Vec<(String, SecretValue)>,
}

/// One item of an [`ExecOutput`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecEvent {
    /// Bytes of standard output, unmodified and in order.
    Stdout(Vec<u8>),
    /// The program ended. Always the last item of a complete output.
    Exited {
        /// Its exit code.
        code: i64,
        /// The last [`EXEC_STDERR_TAIL_BYTES`] of standard error,
        /// lossily decoded and **not** redacted.
        stderr: String,
    },
}

/// The output of a program. It is complete only if it ends with
/// [`ExecEvent::Exited`]: a stream that just stops was cut.
pub type ExecOutput = BoxStream<'static, Result<ExecEvent, RuntimeError>>;

/// Runs programs inside the containers Zefir manages on one node.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ContainerExec: Send + Sync {
    /// Starts `spec` in the container named `container` and streams its output. With `stdin`, its
    /// bytes are written to standard input, which is then closed; if that
    /// stream fails, so does the output (the program may still be running).
    ///
    /// Dropping the output detaches from the program, which then fails to
    /// write or reads the end of its input.
    ///
    /// # Errors
    ///
    /// [`RuntimeError::NotManaged`] for a container that is not Zefir's,
    /// [`RuntimeError::Conflict`] when it is not running.
    async fn exec(
        &self,
        container: &str,
        spec: ExecSpec,
        stdin: Option<ByteStream>,
    ) -> Result<ExecOutput, RuntimeError>;
}
