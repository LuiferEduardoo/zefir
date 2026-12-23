//! Self-update support (feature `update`).
//!
//! - [`GithubReleases`]: the [`ReleaseFeed`](zefir_domain::ports::ReleaseFeed)
//!   port over the GitHub Releases API (the Control Plane's periodic check).
//! - [`ReleaseDownloader`] and [`Checksums`]: downloads release assets and
//!   verifies them against the release's `SHA256SUMS`, the same check
//!   `deploy/install.sh` performs (used by the privileged updater,
//!   `zefir update apply-staged`).
//! - [`write_request`]: how the unprivileged services ask the updater for a
//!   version.
//! - [`encode_run`] / [`decode_run`]: the JSON status file the updater writes
//!   and the Control Plane reads.
//!
//! See `docs/updates.md`.

mod download;
mod github;
mod request;
mod status;

pub use download::{
    BINARIES, Checksums, DownloadError, MAX_ASSET_BYTES, RELEASE_BASE_URL, ReleaseDownloader,
    asset_name, host_target,
};
pub use github::{GITHUB_REPOSITORY_API, GithubReleases};
pub use request::write_request;
pub use status::{StatusError, decode_run, encode_run};
