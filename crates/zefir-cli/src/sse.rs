//! An incremental Server-Sent Events parser (the `text/event-stream` format of
//! the HTML Living Standard), fed with arbitrary chunks of bytes.
//!
//! Chunks may split lines (and `\r\n` pairs, and UTF-8 sequences) anywhere;
//! lines end with `\n`, `\r\n` or `\r`; `data:` lines accumulate with `\n`;
//! lines starting with `:` are comments; an empty line dispatches the event.

/// One dispatched event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    /// The `event:` name (`message` when none was given).
    pub event: String,
    /// The `data:` lines joined with `\n`.
    pub data: String,
    /// The last `id:` seen, if any.
    pub id: Option<String>,
}

/// Incremental parser state. Feed it with [`SseParser::push`].
#[derive(Debug, Default)]
pub struct SseParser {
    line: Vec<u8>,
    after_cr: bool,
    started: bool,
    event: Option<String>,
    data: String,
    has_data: bool,
    id: Option<String>,
}

impl SseParser {
    /// A parser at the start of a stream.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds a chunk and returns the events it completed, in order.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        for &byte in chunk {
            if self.after_cr {
                self.after_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\n' => self.end_line(&mut events),
                b'\r' => {
                    self.after_cr = true;
                    self.end_line(&mut events);
                }
                _ => self.line.push(byte),
            }
        }
        events
    }

    fn end_line(&mut self, events: &mut Vec<SseEvent>) {
        let mut raw = std::mem::take(&mut self.line);
        if !self.started {
            self.started = true;
            if raw.starts_with(b"\xEF\xBB\xBF") {
                raw.drain(..3);
            }
        }
        let line = String::from_utf8_lossy(&raw);
        if line.is_empty() {
            self.dispatch(events);
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line.as_ref(), ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                if self.has_data {
                    self.data.push('\n');
                }
                self.data.push_str(value);
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            _ => {}
        }
    }

    fn dispatch(&mut self, events: &mut Vec<SseEvent>) {
        let event = self.event.take();
        if !self.has_data {
            return;
        }
        self.has_data = false;
        events.push(SseEvent {
            event: event
                .filter(|e| !e.is_empty())
                .unwrap_or_else(|| "message".to_owned()),
            data: std::mem::take(&mut self.data),
            id: self.id.clone(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed_all(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut parser = SseParser::new();
        chunks.iter().flat_map(|c| parser.push(c)).collect()
    }

    fn ev(event: &str, data: &str) -> SseEvent {
        SseEvent {
            event: event.into(),
            data: data.into(),
            id: None,
        }
    }

    #[test]
    fn parses_named_events() {
        let events = feed_all(&[b"event: log\ndata: {\"line\":\"a\"}\n\nevent: end\ndata: {}\n\n"]);
        assert_eq!(events, [ev("log", "{\"line\":\"a\"}"), ev("end", "{}")]);
    }

    #[test]
    fn handles_every_split_point() {
        let stream: &[u8] =
            b": keep-alive\r\nevent: log\r\ndata: one\r\ndata:two\r\n\r\nevent: end\rdata: x\r\r";
        let expected = [ev("log", "one\ntwo"), ev("end", "x")];
        for split in 0..=stream.len() {
            let (a, b) = stream.split_at(split);
            assert_eq!(feed_all(&[a, b]), expected, "split at {split}");
        }
        let bytes: Vec<&[u8]> = stream.chunks(1).collect();
        assert_eq!(feed_all(&bytes), expected);
    }

    #[test]
    fn ignores_comments_unknown_fields_and_empty_events() {
        let events = feed_all(&[b":comment\n\nretry: 10\nfoo: bar\n\nevent: x\n\ndata\n\n"]);
        assert_eq!(events, [ev("message", "")]);
    }

    #[test]
    fn keeps_ids_and_strips_only_one_space() {
        let events = feed_all(&[b"\xEF\xBB\xBFid: 7\ndata:  indented\n\n"]);
        assert_eq!(
            events,
            [SseEvent {
                event: "message".into(),
                data: " indented".into(),
                id: Some("7".into()),
            }]
        );
    }

    #[test]
    fn keeps_utf8_split_across_chunks() {
        let text = "data: café ✓\n\n".as_bytes();
        let events = feed_all(&[&text[..10], &text[10..13], &text[13..]]);
        assert_eq!(events, [ev("message", "café ✓")]);
    }

    #[test]
    fn drops_an_incomplete_trailing_event() {
        assert_eq!(
            feed_all(&[b"event: log\ndata: partial"]),
            Vec::<SseEvent>::new()
        );
    }
}
