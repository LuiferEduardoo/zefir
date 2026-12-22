//! Build script of `zefir-control`: the release guard of the embedded
//! dashboard.
//!
//! The dashboard (`web/build`) is optional in development: without it the
//! binary serves a placeholder page (see `src/http/dashboard.rs`). A release
//! must never ship without it, so the release workflow sets
//! `ZEFIR_REQUIRE_DASHBOARD=1` and this script fails the build when
//! `web/build/index.html` is missing. With the variable unset (local builds,
//! CI) it does nothing.

use std::io::Write as _;
use std::path::Path;

const REQUIRE: &str = "ZEFIR_REQUIRE_DASHBOARD";

fn main() {
    let mut out = std::io::stdout().lock();
    // Cargo's protocol is lines on stdout; a failed write is not actionable.
    let _ = writeln!(out, "cargo::rerun-if-env-changed={REQUIRE}");
    if std::env::var_os(REQUIRE).is_none_or(|value| value != "1") {
        return;
    }
    let index = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../web/build/index.html");
    // Only watched when required: watching a missing file would rerun this
    // script on every build.
    let _ = writeln!(out, "cargo::rerun-if-changed={}", index.display());
    if !index.is_file() {
        let _ = writeln!(
            out,
            "cargo::error={REQUIRE}=1 but the dashboard is not built ({} is missing): \
             run `npm ci && npm run build` in web/ first",
            index.display()
        );
    }
}
