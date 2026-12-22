//! Log streams of a session: per-stream bounded buffers drained by the writer
//! in small chunks, after every message of higher priority.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;
use tokio::task::AbortHandle;
use zefir_domain::ValidationError;
use zefir_domain::ports::LogLine;

use crate::AgentError;
use crate::wire::{AgentMessage, IntoProto as _, LogChunk, LogEnd, proto};

/// The most log streams one session serves at the same time; further
/// `OpenLogs` are answered with a `LogEnd` carrying
/// [`AgentError::Unavailable`].
pub const MAX_LOG_STREAMS: usize = 32;

/// The largest `LogChunk` payload, in bytes (line contents plus a small
/// per-line overhead). A longer line is truncated to fit.
pub const MAX_LOG_CHUNK_BYTES: usize = 64 * 1024;

/// What a buffered line is accounted for, besides its content.
const LINE_OVERHEAD: usize = 16;

/// The accounted size of a line.
fn line_size(line: &LogLine) -> usize {
    line.message.len() + LINE_OVERHEAD
}

/// Cuts `message` to at most `max` bytes, on a character boundary.
fn truncate(message: &mut String, max: usize) {
    if message.len() > max {
        let mut end = max;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
    }
}

/// One open stream: the lines not sent yet, how many were dropped before them
/// and, once the source ended, how it ended.
#[derive(Default)]
struct StreamBuffer {
    lines: VecDeque<LogLine>,
    bytes: usize,
    dropped: u64,
    /// The source ended (with `error`, if it failed).
    ended: bool,
    error: Option<AgentError>,
    reader: Option<AbortHandle>,
}

impl StreamBuffer {
    fn has_output(&self) -> bool {
        !self.lines.is_empty() || self.dropped > 0 || self.ended
    }
}

#[derive(Default)]
struct State {
    streams: BTreeMap<u64, StreamBuffer>,
    /// The stream served last, for round robin.
    cursor: u64,
}

/// Why a log stream could not be opened.
#[derive(Debug)]
pub(super) enum OpenError {
    /// [`MAX_LOG_STREAMS`] are already open.
    TooMany,
    /// The id is already in use: the existing stream was closed too.
    Duplicate,
}

impl OpenError {
    /// The error reported in the stream's `LogEnd`.
    pub(super) fn into_agent_error(self, stream_id: u64) -> AgentError {
        match self {
            Self::TooMany => AgentError::Unavailable(format!(
                "this node already serves {MAX_LOG_STREAMS} log streams"
            )),
            Self::Duplicate => AgentError::Invalid(ValidationError::new(
                "log stream",
                stream_id.to_string(),
                "is already open; both streams are closed",
            )),
        }
    }
}

/// The log streams of one session.
///
/// Readers ([`Self::push`]) never wait for the transport: each stream keeps at
/// most `buffer_bytes` of unsent lines and drops the oldest ones on overflow;
/// the next chunk reports how many were dropped (the "lagged" marker,
/// `LogChunk.dropped`). The writer takes chunks with [`Self::next_message`],
/// one stream after the other, only when nothing of higher priority is waiting.
pub(super) struct LogMux {
    state: Mutex<State>,
    ready: Notify,
    buffer_bytes: usize,
}

impl LogMux {
    /// Streams that buffer at most `buffer_bytes` each (at least one chunk).
    pub(super) fn new(buffer_bytes: usize) -> Self {
        Self {
            state: Mutex::new(State::default()),
            ready: Notify::new(),
            buffer_bytes: buffer_bytes.max(MAX_LOG_CHUNK_BYTES),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Registers a stream.
    pub(super) fn open(&self, stream_id: u64) -> Result<(), OpenError> {
        let mut state = self.state();
        if let Some(existing) = state.streams.remove(&stream_id) {
            if let Some(reader) = existing.reader {
                reader.abort();
            }
            return Err(OpenError::Duplicate);
        }
        if state.streams.len() >= MAX_LOG_STREAMS {
            return Err(OpenError::TooMany);
        }
        state.streams.insert(stream_id, StreamBuffer::default());
        Ok(())
    }

    /// Attaches the task reading a stream, aborted when the stream closes. A
    /// stream closed in the meantime aborts it at once.
    pub(super) fn set_reader(&self, stream_id: u64, reader: AbortHandle) {
        match self.state().streams.get_mut(&stream_id) {
            Some(stream) => stream.reader = Some(reader),
            None => reader.abort(),
        }
    }

    /// Buffers a line; returns `false` when the stream is closed (the reader
    /// stops).
    pub(super) fn push(&self, stream_id: u64, mut line: LogLine) -> bool {
        truncate(&mut line.message, MAX_LOG_CHUNK_BYTES - LINE_OVERHEAD);
        {
            let mut state = self.state();
            let Some(stream) = state.streams.get_mut(&stream_id) else {
                return false;
            };
            stream.bytes += line_size(&line);
            stream.lines.push_back(line);
            while stream.bytes > self.buffer_bytes {
                let Some(oldest) = stream.lines.pop_front() else {
                    break;
                };
                stream.bytes -= line_size(&oldest);
                stream.dropped += 1;
            }
        }
        self.ready.notify_one();
        true
    }

    /// Marks the end of a stream's source; its `LogEnd` follows its last line.
    pub(super) fn finish(&self, stream_id: u64, error: Option<AgentError>) {
        if let Some(stream) = self.state().streams.get_mut(&stream_id) {
            stream.ended = true;
            stream.error = error;
            stream.reader = None;
        }
        self.ready.notify_one();
    }

    /// Closes a stream at the Control Plane's request: its reader stops and
    /// unsent lines are discarded, without a `LogEnd`.
    pub(super) fn close(&self, stream_id: u64) {
        if let Some(stream) = self.state().streams.remove(&stream_id)
            && let Some(reader) = stream.reader
        {
            reader.abort();
        }
    }

    /// Closes every stream (the session ended).
    pub(super) fn close_all(&self) {
        for (_, stream) in std::mem::take(&mut self.state().streams) {
            if let Some(reader) = stream.reader {
                reader.abort();
            }
        }
    }

    /// Number of open streams (including ended ones whose `LogEnd` is not sent
    /// yet).
    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.state().streams.len()
    }

    /// Resolves after a stream got output since the last call (or right away
    /// if it did before this call).
    pub(super) async fn ready(&self) {
        self.ready.notified().await;
    }

    /// The next message to send: a chunk of at most [`MAX_LOG_CHUNK_BYTES`] of
    /// the next stream (round robin) with output, or its `LogEnd` once every
    /// line was taken. `None` when no stream has output.
    pub(super) fn next_message(&self) -> Option<proto::AgentMessage> {
        let mut state = self.state();
        let cursor = state.cursor;
        let id = state
            .streams
            .range(cursor.saturating_add(1)..)
            .chain(state.streams.range(..=cursor))
            .find(|(_, stream)| stream.has_output())
            .map(|(id, _)| *id)?;
        state.cursor = id;
        let stream = state.streams.get_mut(&id)?;
        if stream.lines.is_empty() && stream.dropped == 0 {
            let error = stream.error.take();
            state.streams.remove(&id);
            return Some(
                AgentMessage::LogEnd(LogEnd {
                    stream_id: id,
                    error,
                })
                .into_proto(),
            );
        }
        let mut lines = Vec::new();
        let mut bytes = 0;
        while let Some(line) = stream.lines.front() {
            let size = line_size(line);
            if !lines.is_empty() && bytes + size > MAX_LOG_CHUNK_BYTES {
                break;
            }
            bytes += size;
            stream.bytes -= size;
            lines.extend(stream.lines.pop_front());
        }
        let dropped = std::mem::take(&mut stream.dropped);
        Some(
            AgentMessage::LogChunk(LogChunk {
                stream_id: id,
                lines,
                dropped,
            })
            .into_proto(),
        )
    }
}
