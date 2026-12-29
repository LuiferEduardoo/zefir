//! Generates the `zefir.agent.v1` protocol code with a vendored `protoc`, so
//! building needs no system protobuf compiler.

use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let proto = "proto/zefir/agent/v1/agent.proto";
    let mut config = tonic_prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure()
        // Transport-agnostic stubs: the applications pick the transport (mTLS
        // listener, in-memory duplex in tests).
        .build_transport(false)
        // Deterministic map ordering, like the domain's `BTreeMap`s.
        .btree_map(".")
        // Messages carrying plaintext secrets get a hand-written, redacting
        // `Debug` in `lib.rs`.
        .skip_debug([
            ".zefir.agent.v1.Secret",
            ".zefir.agent.v1.EnrollRequest",
            ".zefir.agent.v1.RegistryAuth",
            ".zefir.agent.v1.S3Access",
        ])
        .compile_with_config(config, &[proto], &["proto"])?;
    Ok(())
}
