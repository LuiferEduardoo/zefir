//! [`ImageBuilder`] with the Docker Engine API (plan 0009).
//!
//! The default builder is **BuildKit** (`version=2`), driven over a build
//! session on the Docker socket so `RUN --mount=type=secret` works: secrets
//! are written to `0600` files in the build's private directory and served
//! through the session. Verified in the moby source: a BuildKit build through
//! the Engine API ignores the `memory`, `memswap`, `cpu*` options, so
//! [`BuilderMode::Classic`] (the legacy builder, which applies them but has no
//! BuildKit features and no secrets) exists for operators who need hard
//! limits. Neither ever uses the host network or privileged steps.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bollard::Docker;
use bollard::grpc::build::{ImageBuildSessionProviders, SecretSource};
use bollard::models::{BuildInfo, BuildInfoAux};
use bollard::query_parameters::{
    BuildImageOptions, BuilderVersion, InspectImageOptions, PruneBuildOptions, RemoveImageOptions,
};
use futures_util::StreamExt as _;
use tokio_util::io::ReaderStream;
use zefir_domain::ImageRef;
use zefir_domain::ports::{BuildError, BuildLogSink, BuildSecrets, BuildSpec, ImageBuilder};

use super::context::prepare_context;

/// Which Docker builder runs the builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuilderMode {
    /// BuildKit (the default): modern Dockerfiles, build secrets; CPU and
    /// memory limits are not enforced by Docker.
    #[default]
    BuildKit,
    /// The legacy builder: CPU and memory limits, no BuildKit features, no
    /// secrets.
    Classic,
}

/// Resource limits of the classic builder (`0` = unlimited).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ClassicLimits {
    /// Memory limit in bytes.
    pub memory_bytes: u64,
    /// CPUs (for example `1.5`).
    pub cpus: f64,
}

/// Builds images on the local Docker daemon.
#[derive(Debug, Clone)]
pub struct DockerBuilder {
    docker: Docker,
    mode: BuilderMode,
    limits: ClassicLimits,
}

/// Distinguishes the build sessions of one process.
static SESSIONS: AtomicU64 = AtomicU64::new(0);

/// The CFS period the classic builder's CPU quota is expressed in.
const CPU_PERIOD: i64 = 100_000;

fn unavailable(err: &bollard::errors::Error) -> BuildError {
    BuildError::Unavailable(err.to_string())
}

impl DockerBuilder {
    /// Connects to the local Docker daemon with a request timeout of
    /// `timeout` (the longest build plus a margin).
    ///
    /// # Errors
    ///
    /// [`BuildError::Unavailable`] if the client cannot be configured.
    pub fn connect_local(
        mode: BuilderMode,
        limits: ClassicLimits,
        timeout: Duration,
    ) -> Result<Self, BuildError> {
        let docker = Docker::connect_with_local_defaults()
            .map_err(|e| unavailable(&e))?
            .with_timeout(timeout);
        Ok(Self::new(docker, mode, limits))
    }

    /// Wraps an existing bollard client.
    #[must_use]
    pub fn new(docker: Docker, mode: BuilderMode, limits: ClassicLimits) -> Self {
        Self {
            docker,
            mode,
            limits,
        }
    }

    fn options(&self, spec: &BuildSpec, session: Option<String>) -> BuildImageOptions {
        let mut options = BuildImageOptions {
            dockerfile: spec.dockerfile.clone(),
            t: Some(spec.tag.as_str().to_owned()),
            rm: true,
            forcerm: true,
            buildargs: Some(spec.build_args.clone().into_iter().collect()),
            labels: Some(spec.labels.clone().into_iter().collect()),
            version: match self.mode {
                BuilderMode::BuildKit => BuilderVersion::BuilderBuildKit,
                BuilderMode::Classic => BuilderVersion::BuilderV1,
            },
            session,
            ..Default::default()
        };
        if self.mode == BuilderMode::Classic {
            if self.limits.memory_bytes > 0 {
                let memory = i64::try_from(self.limits.memory_bytes).unwrap_or(i64::MAX);
                options.memory = Some(memory);
                // No swap beyond the memory limit.
                options.memswap = Some(memory);
            }
            if self.limits.cpus > 0.0 {
                options.cpuperiod = Some(CPU_PERIOD);
                options.cpuquota = Some(cpu_quota(self.limits.cpus));
            }
        }
        options
    }

    /// Writes each secret to a `0600` file under `dir` and returns the
    /// session providers serving them.
    fn secret_files(
        dir: &Path,
        secrets: &BuildSecrets,
    ) -> Result<ImageBuildSessionProviders, BuildError> {
        let mut providers = ImageBuildSessionProviders::default();
        if secrets.is_empty() {
            return Ok(providers);
        }
        let secrets_dir = dir.join("secrets");
        std::fs::create_dir_all(&secrets_dir)
            .map_err(|e| BuildError::Unavailable(format!("cannot prepare secrets: {e}")))?;
        for (index, (id, value)) in secrets.iter().enumerate() {
            let path = secrets_dir.join(index.to_string());
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| BuildError::Unavailable(format!("cannot prepare secrets: {e}")))?;
            std::io::Write::write_all(&mut file, value.expose())
                .map_err(|e| BuildError::Unavailable(format!("cannot prepare secrets: {e}")))?;
            providers = providers.set_secret(id, &SecretSource::File(path));
        }
        Ok(providers)
    }

    async fn image_id(&self, tag: &ImageRef) -> Result<ImageRef, BuildError> {
        let inspect = self
            .docker
            .inspect_image(tag.as_str(), None::<InspectImageOptions>)
            .await
            .map_err(|e| unavailable(&e))?;
        let id = inspect
            .id
            .ok_or_else(|| BuildError::Unavailable(format!("{tag} has no image id")))?;
        ImageRef::image_id(&id).map_err(|e| BuildError::Unavailable(e.to_string()))
    }
}

/// The CFS quota of `cpus` CPUs over [`CPU_PERIOD`] (at least 1 ms).
fn cpu_quota(cpus: f64) -> i64 {
    // Bounded to 1024 CPUs, so the product fits an i64 exactly.
    #[allow(clippy::cast_possible_truncation)]
    let quota = (cpus.clamp(0.01, 1024.0) * 100_000.0).round() as i64;
    quota.max(1_000)
}

/// Turns the builder's progress into log lines: BuildKit vertices numbered
/// `#n` in order of appearance with their output, or the classic builder's
/// `stream` text.
#[derive(Debug, Default)]
struct Progress {
    vertices: HashMap<String, usize>,
    started: HashSet<usize>,
    finished: HashSet<usize>,
    partial: String,
}

impl Progress {
    fn number(&mut self, digest: &str) -> usize {
        let next = self.vertices.len() + 1;
        *self.vertices.entry(digest.to_owned()).or_insert(next)
    }

    fn lines(&mut self, info: &BuildInfo, out: &mut Vec<String>) {
        if let Some(stream) = &info.stream {
            self.partial.push_str(stream);
            while let Some(end) = self.partial.find('\n') {
                let line: String = self.partial.drain(..=end).collect();
                out.push(line.trim_end().to_owned());
            }
        }
        if let Some(status) = &info.status
            && info.aux.is_none()
            && info.stream.is_none()
            && !status.is_empty()
        {
            out.push(status.clone());
        }
        let Some(BuildInfoAux::BuildKit(response)) = &info.aux else {
            return;
        };
        for vertex in &response.vertexes {
            let n = self.number(&vertex.digest);
            if (vertex.started.is_some() || vertex.cached) && self.started.insert(n) {
                out.push(format!("#{n} {}", vertex.name));
            }
        }
        for log in &response.logs {
            let n = self.number(&log.vertex);
            let text = String::from_utf8_lossy(&log.msg);
            for line in text.lines() {
                out.push(format!("#{n} {line}"));
            }
        }
        for vertex in &response.vertexes {
            let n = self.number(&vertex.digest);
            let finished = vertex.completed.is_some() || !vertex.error.is_empty();
            if !finished || !self.finished.insert(n) {
                continue;
            }
            if !vertex.error.is_empty() {
                out.push(format!("#{n} ERROR: {}", vertex.error));
            } else if vertex.cached {
                out.push(format!("#{n} CACHED"));
            } else {
                out.push(format!("#{n} DONE"));
            }
        }
        for warning in &response.warnings {
            out.push(format!(
                "WARNING: {}",
                String::from_utf8_lossy(&warning.short)
            ));
        }
    }

    fn finish(&mut self, out: &mut Vec<String>) {
        if !self.partial.trim().is_empty() {
            out.push(std::mem::take(&mut self.partial).trim_end().to_owned());
        }
    }
}

#[async_trait]
impl ImageBuilder for DockerBuilder {
    async fn build(
        &self,
        spec: &BuildSpec,
        secrets: &BuildSecrets,
        log: &dyn BuildLogSink,
    ) -> Result<ImageRef, BuildError> {
        if self.mode == BuilderMode::Classic && !secrets.is_empty() {
            return Err(BuildError::InvalidSource(
                "build secrets need the BuildKit builder ([builds] builder = \"buildkit\")"
                    .to_owned(),
            ));
        }
        let context = spec.work_dir.join("context.tar");
        {
            let (archive, dir, dockerfile, out, max) = (
                spec.source_archive.clone(),
                spec.context.clone(),
                spec.dockerfile.clone(),
                context.clone(),
                spec.max_context_bytes,
            );
            tokio::task::spawn_blocking(move || {
                prepare_context(&archive, &dir, &dockerfile, &out, max)
            })
            .await
            .map_err(|e| BuildError::Unavailable(e.to_string()))??;
        }
        log.line(&format!(
            "build context `{}`, Dockerfile `{}`",
            spec.context, spec.dockerfile
        ));
        let file = tokio::fs::File::open(&context)
            .await
            .map_err(|e| BuildError::Unavailable(format!("cannot read the build context: {e}")))?;
        let body = bollard::body_try_stream(ReaderStream::new(file));
        let (session, providers) = match self.mode {
            BuilderMode::BuildKit => {
                let n = SESSIONS.fetch_add(1, Ordering::Relaxed);
                (
                    Some(format!("zefir-build-{}-{n}", std::process::id())),
                    Self::secret_files(&spec.work_dir, secrets)?,
                )
            }
            BuilderMode::Classic => (None, ImageBuildSessionProviders::default()),
        };
        let options = self.options(spec, session);
        let mut stream =
            self.docker
                .build_image_with_session_providers(options, None, Some(body), providers);
        let mut progress = Progress::default();
        let mut lines = Vec::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(info) => {
                    progress.lines(&info, &mut lines);
                    for line in lines.drain(..) {
                        log.line(&line);
                    }
                }
                Err(bollard::errors::Error::DockerStreamError { error }) => {
                    progress.finish(&mut lines);
                    for line in lines.drain(..) {
                        log.line(&line);
                    }
                    log.line(&format!("ERROR: {error}"));
                    return Err(BuildError::Failed(error));
                }
                Err(err) => return Err(unavailable(&err)),
            }
        }
        progress.finish(&mut lines);
        for line in lines {
            log.line(&line);
        }
        let id = self.image_id(&spec.tag).await?;
        log.line(&format!("built {} ({id})", spec.tag));
        Ok(id)
    }

    async fn remove_image(&self, image: &ImageRef) -> Result<bool, BuildError> {
        match self
            .docker
            .remove_image(image.as_str(), None::<RemoveImageOptions>, None)
            .await
        {
            Ok(_) => Ok(true),
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 404 | 409,
                ..
            }) => Ok(false),
            Err(err) => Err(unavailable(&err)),
        }
    }

    async fn prune_cache(&self, max_bytes: u64) -> Result<u64, BuildError> {
        let response = self
            .docker
            .prune_build(Some(PruneBuildOptions {
                max_used_space: Some(i64::try_from(max_bytes).unwrap_or(i64::MAX)),
                ..Default::default()
            }))
            .await
            .map_err(|e| unavailable(&e))?;
        Ok(response
            .space_reclaimed
            .and_then(|b| u64::try_from(b).ok())
            .unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use bollard::moby::buildkit::v1::{StatusResponse, Vertex, VertexLog};

    use super::*;

    #[test]
    fn buildkit_progress_becomes_numbered_lines() {
        let mut progress = Progress::default();
        let mut out = Vec::new();
        let step = |name: &str, started: bool, completed: bool, cached: bool, error: &str| Vertex {
            digest: format!("sha256:{name}"),
            name: name.to_owned(),
            started: started.then(Default::default),
            completed: completed.then(Default::default),
            cached,
            error: error.to_owned(),
            ..Default::default()
        };
        let info = |response: StatusResponse| BuildInfo {
            aux: Some(BuildInfoAux::BuildKit(response)),
            ..Default::default()
        };
        progress.lines(
            &info(StatusResponse {
                vertexes: vec![
                    step("[1/2] FROM base", true, true, true, ""),
                    step("[2/2] RUN make", true, false, false, ""),
                ],
                ..Default::default()
            }),
            &mut out,
        );
        progress.lines(
            &info(StatusResponse {
                logs: vec![VertexLog {
                    vertex: "sha256:[2/2] RUN make".into(),
                    msg: b"compiling\nlinking\n".to_vec(),
                    ..Default::default()
                }],
                vertexes: vec![step("[2/2] RUN make", true, true, false, "exit code: 2")],
                ..Default::default()
            }),
            &mut out,
        );
        assert_eq!(
            out,
            [
                "#1 [1/2] FROM base",
                "#2 [2/2] RUN make",
                "#1 CACHED",
                "#2 compiling",
                "#2 linking",
                "#2 ERROR: exit code: 2",
            ]
        );
    }

    #[test]
    fn classic_output_is_split_into_lines() {
        let mut progress = Progress::default();
        let mut out = Vec::new();
        for chunk in [
            "Step 1/2 : FROM x\n ---> ab",
            "c\nSuccessfully built",
            " abc\n",
        ] {
            progress.lines(
                &BuildInfo {
                    stream: Some(chunk.to_owned()),
                    ..Default::default()
                },
                &mut out,
            );
        }
        progress.finish(&mut out);
        assert_eq!(
            out,
            ["Step 1/2 : FROM x", " ---> abc", "Successfully built abc"]
        );
    }

    #[test]
    fn classic_limits_become_engine_options() {
        let docker = Docker::connect_with_local_defaults().unwrap();
        let builder = DockerBuilder::new(
            docker,
            BuilderMode::Classic,
            ClassicLimits {
                memory_bytes: 512 << 20,
                cpus: 1.5,
            },
        );
        let spec = BuildSpec {
            source_archive: "/nonexistent".into(),
            work_dir: "/nonexistent".into(),
            context: zefir_domain::RepoPath::root(),
            dockerfile: "Dockerfile".into(),
            tag: ImageRef::new("zefir-build/p/s:abc").unwrap(),
            labels: zefir_domain::ports::Labels::new(),
            build_args: std::collections::BTreeMap::from([("A".into(), "1".into())]),
            max_context_bytes: 1,
        };
        let options = builder.options(&spec, None);
        assert_eq!(options.version, BuilderVersion::BuilderV1);
        assert_eq!(options.memory, Some(512 << 20));
        assert_eq!(options.memswap, Some(512 << 20));
        assert_eq!(
            (options.cpuperiod, options.cpuquota),
            (Some(100_000), Some(150_000))
        );
        assert_eq!(options.networkmode, None);
        let buildkit = DockerBuilder::new(
            Docker::connect_with_local_defaults().unwrap(),
            BuilderMode::BuildKit,
            ClassicLimits {
                memory_bytes: 1,
                cpus: 1.0,
            },
        )
        .options(&spec, Some("s".into()));
        assert_eq!(buildkit.version, BuilderVersion::BuilderBuildKit);
        assert_eq!((buildkit.memory, buildkit.cpuquota), (None, None));
        assert_eq!(buildkit.session.as_deref(), Some("s"));
    }

    #[test]
    fn cpu_quotas_are_bounded() {
        assert_eq!(cpu_quota(2.0), 200_000);
        assert_eq!(cpu_quota(0.001), 1_000);
    }
}
