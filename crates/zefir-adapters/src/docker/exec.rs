//! [`ContainerExec`] over the Docker Engine API: binary-safe output streamed
//! frame by frame, optional standard input, nothing buffered but the tail of
//! standard error.

use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use bollard::container::LogOutput;
use bollard::exec::{CreateExecOptions, StartExecOptions, StartExecResults};
use futures_util::future::{Either, select};
use futures_util::{FutureExt as _, StreamExt as _, stream};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use zefir_domain::ports::{
    ByteStream, ContainerExec, EXEC_STDERR_TAIL_BYTES, ExecEvent, ExecOutput, ExecSpec,
    RuntimeError, StoreError,
};

use super::DockerRuntime;
use super::convert::map_err;

/// How long the rest of the input may take to be written once the program has
/// ended (normally there is none left).
const INPUT_DRAIN: Duration = Duration::from_secs(5);

/// The largest frame bollard reads from the connection.
const OUTPUT_CAPACITY: usize = 64 * 1024;

/// Why the input was not written in full.
enum InputError {
    /// The source of the bytes failed: what was written is incomplete.
    Source(StoreError),
    /// The program stopped reading.
    Closed(String),
}

type InputWriter = Pin<Box<dyn Future<Output = Result<(), InputError>> + Send>>;

async fn write_input(
    mut source: ByteStream,
    mut sink: Pin<Box<dyn AsyncWrite + Send>>,
) -> Result<(), InputError> {
    let closed = |e: std::io::Error| InputError::Closed(e.to_string());
    while let Some(chunk) = source.next().await {
        let chunk = chunk.map_err(InputError::Source)?;
        sink.write_all(&chunk).await.map_err(closed)?;
    }
    // The program may already be gone after reading its last byte.
    let _ = sink.shutdown().await;
    Ok(())
}

/// Keeps the last [`EXEC_STDERR_TAIL_BYTES`] bytes.
#[derive(Default)]
struct Tail(Vec<u8>);

impl Tail {
    fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
        let excess = self.0.len().saturating_sub(EXEC_STDERR_TAIL_BYTES);
        self.0.drain(..excess);
    }

    fn into_text(self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }
}

type Frames =
    Pin<Box<dyn futures_util::Stream<Item = Result<LogOutput, bollard::errors::Error>> + Send>>;

struct Running {
    runtime: DockerRuntime,
    exec: String,
    what: String,
    frames: Frames,
    input: Option<InputWriter>,
    /// The program stopped reading before the end of its input.
    unread: Option<String>,
    stderr: Tail,
}

impl Running {
    /// The next event, or `None` when `frames` ended.
    async fn step(&mut self) -> Result<Option<ExecEvent>, RuntimeError> {
        loop {
            let frame = match self.input.take() {
                None => self.frames.next().await,
                Some(writer) => match select(writer, self.frames.next()).await {
                    Either::Left((done, _)) => {
                        self.input_ended(done)?;
                        continue;
                    }
                    Either::Right((frame, writer)) => {
                        self.input = Some(writer);
                        frame
                    }
                },
            };
            match frame {
                None => return Ok(None),
                Some(Err(err)) => return Err(map_err(err, &self.what)),
                Some(Ok(LogOutput::StdOut { message } | LogOutput::Console { message })) => {
                    if !message.is_empty() {
                        return Ok(Some(ExecEvent::Stdout(message.to_vec())));
                    }
                }
                Some(Ok(LogOutput::StdErr { message })) => self.stderr.push(&message),
                Some(Ok(LogOutput::StdIn { .. })) => {}
            }
        }
    }

    fn input_ended(&mut self, done: Result<(), InputError>) -> Result<(), RuntimeError> {
        match done {
            Ok(()) => Ok(()),
            Err(InputError::Closed(reason)) => {
                // The exit code and the errors of the program say why.
                self.unread = Some(reason);
                Ok(())
            }
            Err(InputError::Source(err)) => Err(RuntimeError::Other(format!(
                "{}: its input failed: {err}",
                self.what
            ))),
        }
    }

    /// How the program ended, once its output did.
    async fn finish(mut self) -> Result<ExecEvent, RuntimeError> {
        if let Some(writer) = self.input.take() {
            match tokio::time::timeout(INPUT_DRAIN, writer).await {
                Ok(done) => self.input_ended(done)?,
                Err(_) => self.unread = Some("input was left".to_owned()),
            }
        }
        let status = self
            .runtime
            .docker
            .inspect_exec(&self.exec)
            .await
            .map_err(|e| map_err(e, &self.what))?;
        let code = match (status.running, status.exit_code) {
            (Some(true), _) | (_, None) => {
                return Err(RuntimeError::Other(format!(
                    "{}: the connection ended before the program did",
                    self.what
                )));
            }
            (_, Some(code)) => code,
        };
        if code == 0
            && let Some(reason) = self.unread
        {
            return Err(RuntimeError::Other(format!(
                "{}: the program ended without reading all of its input ({reason})",
                self.what
            )));
        }
        Ok(ExecEvent::Exited {
            code,
            stderr: self.stderr.into_text(),
        })
    }
}

/// The output of a started program as a stream: its chunks, then its end or
/// one error.
fn events(running: Running) -> ExecOutput {
    stream::unfold(Some(running), |state| async move {
        let mut running = state?;
        match running.step().await {
            Ok(Some(event)) => Some((Ok(event), Some(running))),
            Ok(None) => Some((running.finish().await, None)),
            Err(err) => Some((Err(err), None)),
        }
    })
    .boxed()
}

#[async_trait]
impl ContainerExec for DockerRuntime {
    async fn exec(
        &self,
        container: &str,
        spec: ExecSpec,
        stdin: Option<ByteStream>,
    ) -> Result<ExecOutput, RuntimeError> {
        let inspect = self.managed_container(container).await?;
        let state = inspect.state.unwrap_or_default();
        if state.running != Some(true) || state.paused == Some(true) {
            return Err(RuntimeError::Conflict(format!(
                "container `{container}` is not running"
            )));
        }
        // Only the program is named in errors, not its arguments.
        let program = spec.argv.first().map_or("", String::as_str);
        let what = format!("exec of `{program}` in container `{container}`");
        let mut env = Vec::with_capacity(spec.env.len());
        for (key, value) in &spec.env {
            let value = std::str::from_utf8(value.expose()).map_err(|_| {
                RuntimeError::Other(format!("{what}: the value of {key} is not UTF-8"))
            })?;
            env.push(format!("{key}={value}"));
        }
        let created = self
            .docker
            .create_exec(
                container,
                CreateExecOptions {
                    attach_stdin: Some(stdin.is_some()),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    env: Some(env),
                    cmd: Some(spec.argv),
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| map_err(e, &what))?;
        let options = StartExecOptions {
            output_capacity: Some(OUTPUT_CAPACITY),
            ..Default::default()
        };
        let started = self
            .docker
            .start_exec(&created.id, Some(options))
            .await
            .map_err(|e| map_err(e, &what))?;
        let StartExecResults::Attached { output, input } = started else {
            return Err(RuntimeError::Other(format!("{what}: did not attach")));
        };
        Ok(events(Running {
            runtime: self.clone(),
            exec: created.id,
            what,
            frames: output.boxed(),
            input: stdin.map(|source| write_input(source, input).boxed()),
            unread: None,
            stderr: Tail::default(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_tail_of_stderr_is_kept() {
        let mut tail = Tail::default();
        tail.push(b"start");
        tail.push(&vec![b'x'; EXEC_STDERR_TAIL_BYTES - 3]);
        tail.push(b"end");
        let text = tail.into_text();
        assert_eq!(text.len(), EXEC_STDERR_TAIL_BYTES);
        assert!(text.starts_with('x') && text.ends_with("xend"));
    }

    #[tokio::test]
    async fn input_is_written_in_order_and_its_failures_are_told_apart() {
        let (mut reader, writer) = tokio::io::duplex(4);
        let source = stream::iter([Ok(b"hello ".to_vec()), Ok(b"world".to_vec())]).boxed();
        let read = async {
            let mut text = String::new();
            tokio::io::AsyncReadExt::read_to_string(&mut reader, &mut text)
                .await
                .unwrap();
            text
        };
        let (written, text) = tokio::join!(write_input(source, Box::pin(writer)), read);
        assert!(written.is_ok());
        assert_eq!(text, "hello world");

        let source = stream::iter([Err(StoreError::Io("gone".into()))]).boxed();
        let (_reader, writer) = tokio::io::duplex(4);
        assert!(matches!(
            write_input(source, Box::pin(writer)).await,
            Err(InputError::Source(_))
        ));

        let (reader, writer) = tokio::io::duplex(4);
        drop(reader);
        let source = stream::iter([Ok(b"hello".to_vec())]).boxed();
        assert!(matches!(
            write_input(source, Box::pin(writer)).await,
            Err(InputError::Closed(_))
        ));
    }
}
