//! `zefir-agent` binary entry point.
//!
//! Remote agents (dialing the Control Plane over gRPC/mTLS) arrive in milestone M6.
//! Until then the agent runs embedded in the Control Plane:
//! `zefir-control serve --with-agent`.

fn main() -> anyhow::Result<()> {
    anyhow::bail!(
        "the standalone agent arrives with multi-server support (M6); \
         run `zefir-control serve --with-agent` for all-in-one mode"
    )
}
