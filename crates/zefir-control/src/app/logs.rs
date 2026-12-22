//! Service logs: bounded, backpressured streams of a live container's output.

use std::sync::Arc;

use futures_util::StreamExt as _;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use zefir_domain::ports::{BoxStream, LogLine, LogOptions};
use zefir_domain::{Timestamp, ValidationError};

use super::{AppError, ControlPlane};
use crate::agent::LogLines;

/// Log streams served at once; more answer `503`.
pub const MAX_LOG_STREAMS: usize = 32;
/// Longer lines are truncated to this many bytes (plus `…`).
pub const MAX_LOG_LINE_BYTES: usize = 16 * 1024;
/// Existing lines returned when the request does not say.
pub const DEFAULT_LOG_TAIL: u32 = 200;
/// The largest `tail` accepted.
pub const MAX_LOG_TAIL: u32 = 10_000;

/// What logs to stream (the query of `GET …/logs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogsInput {
    /// Keep streaming new output.
    pub follow: bool,
    /// Only the last `n` existing lines (default [`DEFAULT_LOG_TAIL`]).
    pub tail: Option<u32>,
    /// Only output after this time, in Unix milliseconds.
    pub since: Option<i64>,
}

impl LogsInput {
    fn to_options(self) -> Result<LogOptions, ValidationError> {
        let tail = self.tail.unwrap_or(DEFAULT_LOG_TAIL);
        if tail > MAX_LOG_TAIL {
            return Err(ValidationError::new(
                "tail",
                tail.to_string(),
                format!("must be 0-{MAX_LOG_TAIL}"),
            ));
        }
        let since = match self.since {
            Some(ms) if ms < 0 => {
                return Err(ValidationError::new(
                    "since",
                    ms.to_string(),
                    "must not be negative",
                ));
            }
            since => since.map(Timestamp::from_millis),
        };
        Ok(LogOptions {
            follow: self.follow,
            tail: Some(tail),
            since,
        })
    }
}

/// The lines of a log stream. It ends after the container's output (or the
/// first error, yielded as the last item), or when the server shuts down.
/// Dropping it (a client disconnecting) stops reading from the agent and frees
/// its slot.
pub type ServiceLogs = BoxStream<'static, Result<LogLine, AppError>>;

/// Truncates `message` to [`MAX_LOG_LINE_BYTES`] (on a character boundary) and
/// marks it with `…`.
fn truncate_line(mut line: LogLine) -> LogLine {
    if line.message.len() > MAX_LOG_LINE_BYTES {
        let mut cut = MAX_LOG_LINE_BYTES;
        while !line.message.is_char_boundary(cut) {
            cut -= 1;
        }
        line.message.truncate(cut);
        line.message.push('…');
    }
    line
}

struct LogState {
    lines: LogLines,
    shutdown: CancellationToken,
    /// Held for as long as the stream lives.
    _slot: OwnedSemaphorePermit,
}

impl ControlPlane {
    /// Streams the output of a service's live container, from the agent of the
    /// first node it is placed on.
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Invalid` query, `Unavailable` without an agent or when
    /// [`MAX_LOG_STREAMS`] streams are already open, `Conflict` if the service was
    /// never deployed.
    pub async fn service_logs(
        &self,
        project: &str,
        service: &str,
        input: LogsInput,
    ) -> Result<ServiceLogs, AppError> {
        let options = input.to_options()?;
        let (project, service) = self.find_service(project, service).await?;
        let agent = self.primary_node(&service).await?.agent;
        let slot = Arc::clone(&self.log_slots)
            .try_acquire_owned()
            .map_err(|_| {
                AppError::Unavailable(format!(
                    "too many log streams are open (at most {MAX_LOG_STREAMS}), retry later"
                ))
            })?;
        let name = service.name.clone();
        let definition = self.definition(project, service).await?;
        let lines = agent.logs(definition, options).await?;
        let state = LogState {
            lines,
            shutdown: self.shutdown.clone(),
            _slot: slot,
        };
        Ok(futures_util::stream::unfold(Some(state), move |state| {
            let name = name.clone();
            async move {
                let mut state = state?;
                let next = tokio::select! {
                    () = state.shutdown.cancelled() => None,
                    next = state.lines.next() => next,
                };
                match next? {
                    Ok(line) => Some((Ok(truncate_line(line)), Some(state))),
                    Err(err) => {
                        warn!(service = %name, error = %err, "log stream failed");
                        Some((Err(AppError::from(err)), None))
                    }
                }
            }
        })
        .boxed())
    }
}

#[cfg(test)]
mod tests {
    use zefir_domain::ports::LogStream;

    use super::*;

    fn line(message: &str) -> LogLine {
        LogLine {
            stream: LogStream::Stdout,
            message: message.to_owned(),
            at: None,
        }
    }

    #[test]
    fn long_lines_are_truncated_on_a_char_boundary() {
        assert_eq!(truncate_line(line("short")).message, "short");
        let exact = "a".repeat(MAX_LOG_LINE_BYTES);
        assert_eq!(truncate_line(line(&exact)).message, exact);

        let long = truncate_line(line(&"b".repeat(MAX_LOG_LINE_BYTES + 1))).message;
        assert_eq!(long, format!("{}…", "b".repeat(MAX_LOG_LINE_BYTES)));

        // A 3-byte character straddling the limit is dropped whole.
        let wide = format!("{}€€", "c".repeat(MAX_LOG_LINE_BYTES - 1));
        let cut = truncate_line(line(&wide)).message;
        assert_eq!(cut, format!("{}…", "c".repeat(MAX_LOG_LINE_BYTES - 1)));
    }

    #[test]
    fn log_queries_are_validated() {
        let options = LogsInput::default().to_options().unwrap();
        assert_eq!(options.tail, Some(DEFAULT_LOG_TAIL));
        assert!(!options.follow);
        assert_eq!(options.since, None);

        let options = LogsInput {
            follow: true,
            tail: Some(0),
            since: Some(1_500),
        }
        .to_options()
        .unwrap();
        assert_eq!(
            options,
            LogOptions {
                follow: true,
                tail: Some(0),
                since: Some(Timestamp::from_millis(1_500)),
            }
        );
        assert!(
            LogsInput {
                tail: Some(MAX_LOG_TAIL + 1),
                ..LogsInput::default()
            }
            .to_options()
            .is_err()
        );
        assert!(
            LogsInput {
                since: Some(-1),
                ..LogsInput::default()
            }
            .to_options()
            .is_err()
        );
    }
}
