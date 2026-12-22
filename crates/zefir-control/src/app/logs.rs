//! Service logs: bounded, backpressured streams of a service's live containers'
//! output, from one node or merged from every node it runs on.

use std::collections::VecDeque;
use std::sync::Arc;

use futures_util::StreamExt as _;
use futures_util::future::join_all;
use futures_util::stream::SelectAll;
use tokio::sync::OwnedSemaphorePermit;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use zefir_agent::AgentError;
use zefir_domain::ports::{BoxStream, LogLine, LogOptions, LogStream};
use zefir_domain::{NodeName, Timestamp, ValidationError};

use super::placement::placed;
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

/// A line of a service's output and the node it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeLogLine {
    /// The node whose container wrote it (or, for a `[zefir]` notice, the
    /// node it is about).
    pub node: NodeName,
    /// The line.
    pub line: LogLine,
}

/// The lines of a log stream, from one node or merged from every node of the
/// service as they arrive. It ends after the containers' output (with one
/// node, or after the first error, yielded as the last item), or when the
/// server shuts down. Dropping it (a client disconnecting) stops reading from
/// the agents and frees its slots.
pub type ServiceLogs = BoxStream<'static, Result<NodeLogLine, AppError>>;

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

/// A `[zefir]` notice about `node`, on stderr.
fn notice(node: &NodeName, message: impl std::fmt::Display) -> NodeLogLine {
    NodeLogLine {
        node: node.clone(),
        line: LogLine {
            stream: LogStream::Stderr,
            message: format!("[zefir] {message}"),
            at: None,
        },
    }
}

/// One node's lines; its error (if any) is its last item.
type NodeLines = BoxStream<'static, Result<NodeLogLine, (NodeName, AgentError)>>;

fn node_lines(node: NodeName, lines: LogLines) -> NodeLines {
    lines
        .scan(false, move |failed, item| {
            if *failed {
                return std::future::ready(None);
            }
            *failed = item.is_err();
            std::future::ready(Some(match item {
                Ok(line) => Ok(NodeLogLine {
                    node: node.clone(),
                    line: truncate_line(line),
                }),
                Err(err) => Err((node.clone(), err)),
            }))
        })
        .boxed()
}

struct LogState {
    /// Notices to send before any line (nodes that could not be read).
    notices: VecDeque<NodeLogLine>,
    lines: SelectAll<NodeLines>,
    /// With several nodes, a node's failure becomes a notice and the others go
    /// on; with one, it ends the stream.
    merged: bool,
    shutdown: CancellationToken,
    /// One per open node stream, held for as long as the stream lives.
    _slots: OwnedSemaphorePermit,
}

impl LogState {
    async fn next(mut self) -> Option<(Result<NodeLogLine, AppError>, Option<Self>)> {
        if let Some(notice) = self.notices.pop_front() {
            return Some((Ok(notice), Some(self)));
        }
        let next = tokio::select! {
            () = self.shutdown.cancelled() => None,
            next = self.lines.next() => next,
        };
        match next? {
            Ok(line) => Some((Ok(line), Some(self))),
            Err((node, err)) => {
                warn!(node = %node, error = %err, "log stream failed");
                if self.merged {
                    Some((
                        Ok(notice(&node, format_args!("log stream failed: {err}"))),
                        Some(self),
                    ))
                } else {
                    Some((Err(AppError::from(err)), None))
                }
            }
        }
    }
}

impl ControlPlane {
    /// Streams the output of a service's live containers: from `node` only,
    /// or merged from every node the service is placed on, each line tagged
    /// with its node.
    ///
    /// Merged, lines of different nodes interleave as they arrive; a node
    /// that is offline, cannot open its stream or fails midway yields one
    /// `[zefir]` notice on stderr instead of failing the others. The request
    /// fails only when no node can be read.
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Invalid` query, the errors of choosing the nodes
    /// (placement, `?node=`), `Unavailable` when the node (every node) is
    /// offline or when [`MAX_LOG_STREAMS`] streams are already open,
    /// `Conflict` if the service was never deployed on the node (any node).
    pub async fn service_logs(
        &self,
        project: &str,
        service: &str,
        node: Option<&str>,
        input: LogsInput,
    ) -> Result<ServiceLogs, AppError> {
        let options = input.to_options()?;
        let (project, service) = self.find_service(project, service).await?;
        let nodes = if node.is_none() {
            let views = self.node_views().await?;
            let ids = placed(&service, &views)?;
            let mut reachable: Vec<_> = ids.iter().filter_map(|id| self.fleet.get(*id)).collect();
            if reachable.is_empty()
                && let Some(first) = ids.first()
            {
                // None is reachable by this process: the first names the error.
                reachable.push(self.entry(*first, &views)?);
            }
            reachable
        } else {
            self.select_nodes(&service, node).await?.0
        };
        let merged = nodes.len() > 1;
        let (online, offline): (Vec<_>, Vec<_>) =
            nodes.into_iter().partition(|n| n.agent.is_connected());
        let mut notices: VecDeque<NodeLogLine> = offline
            .iter()
            .map(|n| notice(&n.name, "the node is offline: its lines are missing"))
            .collect();
        if online.is_empty() {
            let node = offline
                .first()
                .map_or_else(String::new, |n| n.name.to_string());
            return Err(AppError::Unavailable(format!("node `{node}` is offline")));
        }
        let count = u32::try_from(online.len()).unwrap_or(u32::MAX);
        let slots = Arc::clone(&self.log_slots)
            .try_acquire_many_owned(count)
            .map_err(|_| {
                AppError::Unavailable(format!(
                    "too many log streams are open (at most {MAX_LOG_STREAMS}), retry later"
                ))
            })?;
        let definition = self.definition(project, service).await?;
        let opened = join_all(
            online
                .iter()
                .map(|n| n.agent.logs(definition.clone(), options)),
        )
        .await;
        let mut lines = SelectAll::new();
        let mut first_error = None;
        for (node, result) in online.iter().zip(opened) {
            match result {
                Ok(stream) => lines.push(node_lines(node.name.clone(), stream)),
                Err(err) => {
                    warn!(node = %node.name, error = %err, "cannot read a node's logs");
                    notices.push_back(notice(&node.name, format_args!("cannot read logs: {err}")));
                    first_error.get_or_insert(err);
                }
            }
        }
        if lines.is_empty()
            && let Some(err) = first_error
        {
            return Err(err.into());
        }
        let state = LogState {
            notices,
            lines,
            merged,
            shutdown: self.shutdown.clone(),
            _slots: slots,
        };
        Ok(
            futures_util::stream::unfold(Some(state), |state| async move { state?.next().await })
                .boxed(),
        )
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
