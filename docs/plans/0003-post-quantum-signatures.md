# 0003 — Post-quantum certificate signatures for the internal PKI

**Status: DRAFT, awaiting the owner's approval. Nothing here is implemented.**

## Context

Zefir's cryptography today:

| Use | Algorithm | Post-quantum? |
|---|---|---|
| Secrets at rest (`cp.db`, `agent.db`, sealed CA key) | XChaCha20-Poly1305, 256-bit keys | Yes for practical purposes (Grover only halves the margin to 128 bits). |
| Passwords | Argon2 | Yes (hash-based). |
| Webhooks | HMAC-SHA256 | Yes (symmetric). |
| Agent ↔ Control Plane key exchange | `X25519MLKEM768` (hybrid) | **Yes.** Verified from the rustls 0.23.49 source (`DEFAULT_KX_GROUPS` starts with `X25519MLKEM768`) and pinned by `tests/pki.rs::the_grpc_link_negotiates_the_hybrid_post_quantum_key_exchange`. |
| Agent ↔ Control Plane authentication | ECDSA P-256 certificates from the internal CA (`crates/zefir-adapters/src/pki.rs`) | **No.** |

So recorded gRPC traffic is already protected against "harvest now, decrypt later". What remains classical is **authentication**: a party with a cryptographically relevant quantum computer (CRQC) could forge ECDSA P-256 signatures, i.e. impersonate the Control Plane to agents, impersonate a node to the Control Plane, or — worst — recover the CA key from the CA certificate and mint certificates for both.

Signatures have no "harvest now" problem: a signature only has to be unforgeable while it is being relied upon. The urgency is therefore lower than for key exchange and is driven by lifetimes: node and server certificates live 30 days, but the CA is valid **10 years** (`CA_LIFETIME`), and its public key is handed to every agent. The CA is the part worth moving first.

Where the code fixes the algorithm today:

- `CertificateAuthority::generate` — the CA key is ECDSA P-256 (`pki.rs` ~149).
- `CertificateAuthority::issue_server_certificate` — the Control Plane's server key is ECDSA P-256 (~246).
- `node_csr` — the agent's key and CSR are ECDSA P-256 (~113).
- `issue_node_certificate` — CSRs with any other key algorithm are refused (~293); the CSR is parsed and its signature verified by rcgen (`CertificateSigningRequestParams::from_pem`, which calls x509-parser).
- `cp.db` table `pki` holds exactly one CA (`CHECK (id = 1)`, migration `0008_enrollment.sql`); `RenewResponse` carries no CA certificate, so agents can never learn a new CA after enrollment.
- The Control Plane already accepts client certificates from **several** CAs (`tls::server_config(…, client_cas)`), and `PinnedCaVerifier` accepts a chain if **any** certificate matches the pinned fingerprint.

### Scope

In scope: Zefir's own PKI — the internal CA, the Control Plane's gRPC server certificate, node client certificates, the enrollment CSR flow, renewal at two thirds of the lifetime, and the manual-PKI option (`grpc.cert_file`/`client_ca_file`).

Out of scope: public HTTPS served by Caddy (ACME certificates). Their algorithms depend on public CAs and browsers; Zefir cannot change them. Also out of scope: the dashboard/API listener's optional built-in TLS (`[tls]`, operator-provided files).

## State of the ecosystem (researched 2026-12-22)

"Verified" means read in the crate sources under `~/.cargo/registry` (the versions Zefir locks, which are also the latest stable releases on crates.io on that date) or exercised by a throw-away probe test that was run and deleted. "Reported" means read on a web page and not independently checked.

### Crates

| Component | Version | ML-DSA (FIPS 204) | Status |
|---|---|---|---|
| aws-lc-rs | 1.20.0 | `PqdsaKeyPair`, `ML_DSA_{44,65,87}` and `ML_DSA_*_SIGNING` are stable in `aws_lc_rs::signature` (the `unstable` re-exports are deprecated "since 1.18.0"). Pure ML-DSA only; no HashML-DSA. Its FIPS test suite asserts the FIPS service indicator is `Approved` for ML-DSA keygen/sign/verify in the FIPS build. | Verified (source) |
| rustls | 0.23.49 | `SignatureScheme::ML_DSA_{44,65,87}` = `0x0904..0x0906`; the aws-lc-rs provider's `SUPPORTED_SIG_ALGS` verifies them and maps them for TLS 1.3; `any_supported_type` loads ML-DSA PKCS#8 private keys (`PqdsaSigningKey`). Enabled by default, no feature flag. Consequence: **every current Zefir agent already advertises and can verify ML-DSA** in its `signature_algorithms`. | Verified (source) |
| rustls-webpki | 0.103.17 | `aws_lc_rs::ML_DSA_{44,65,87}` verification algorithms, included in `ALL_VERIFICATION_ALGS` with the `aws-lc-rs` feature. | Verified (source) |
| rustls-pki-types | 1.16.0 | `alg_id::ML_DSA_{44,65,87}`. | Verified (source) |
| rcgen | 0.14.12 | `PKCS_ML_DSA_{44,65,87}` (OIDs 2.16.840.1.101.3.4.3.17–19) under `aws_lc_rs`; `KeyPair::generate_for` works and serializes a seed-only PKCS#8 key (128-byte PEM). Signs certificates and CSRs. | Verified (probe) |
| rcgen + x509-parser | 0.14.12 + 0.18.1 | **Gap:** `CertificateSigningRequestParams::from_der` fails on an ML-DSA CSR with `InvalidCertificationRequestSignature`, because x509-parser's `verify_signature` knows only RSA, ECDSA and Ed25519. `rcgen::SubjectPublicKeyInfo::from_pem` on an ML-DSA key also fails (`UnsupportedSignatureAlgorithm`; cause not investigated). | Verified (probe) |
| Workaround for the gap | — | Parse the CSR with x509-parser (parsing works), verify its signature with rustls' webpki `ML_DSA_65` (`SignatureVerificationAlgorithm::verify_signature` over `certification_request_info.raw`), then sign over a small `rcgen::PublicKeyData` implementation holding the raw public key. No new dependency. | Verified (probe) |
| Composite ML-DSA | — | No support in any of the crates above (no "composite" anywhere in their sources). | Verified (source) |

The probe also completed real in-memory mTLS handshakes through Zefir's unchanged `TlsFiles::{server_config, client_config}` with (1) ML-DSA-65 CA and leaves, (2) an ECDSA CA issuing ML-DSA-65 leaves and (3) an ML-DSA-65 CA issuing ECDSA leaves. **The TLS layer needs no code change to accept ML-DSA**; the work is in key generation, CSR handling, CA storage and rollover.

Not verified: whether OpenSSL-generated ML-DSA keys (OpenSSL 3.5+, relevant to manual PKI) load in rustls — OpenSSL's default PKCS#8 encoding carries both seed and expanded key and the probe only used rcgen's seed-only format.

### Standards

| Document | Status | Source |
|---|---|---|
| FIPS 204 (ML-DSA) | Final standard (August 2024). | Well established. |
| RFC 9881, ML-DSA algorithm identifiers in X.509 | Proposed Standard, October 2025. OIDs `id-ml-dsa-{44,65,87}`, parameters absent; private key as seed, expanded key or both (seed recommended); HashML-DSA not allowed in certificates. | Reported (datatracker) |
| draft-ietf-tls-mldsa-06, ML-DSA in TLS 1.3 | Not yet an RFC: approved by the IESG, in the RFC Editor queue. Code points `0x0904`–`0x0906`, which rustls already uses. | Reported (datatracker) |
| Composite ML-DSA (draft-ietf-lamps-pq-composite-sigs) | Reported as published as RFC 10073 (November 2026), with e.g. `id-MLDSA65-ECDSA-P256-SHA512`. Its use in TLS 1.3 needs separate code points; their status is **uncertain** and no Rust stack implements either. | Reported (datatracker); TLS part uncertain |

## Design options

### (a) Pure ML-DSA-65 certificates

CA, server and node keys all become ML-DSA-65 (NIST category 3, the usual default; ML-DSA-44 is category 2, ML-DSA-87 category 5).

- Pros: supported end to end by the crates Zefir already uses; the probe handshake works with unchanged TLS code. Smallest code surface. Zefir controls both ends of the link, so there is no third-party client to keep compatible.
- Cons: relies on ML-DSA alone — if a classical break of ML-DSA were found, authentication would fall with it (mitigated: lattice schemes are well studied, FIPS-standardized, and the key exchange stays hybrid). Larger certificates and handshakes (below).

### (b) Dual chains (ECDSA and ML-DSA), negotiated per handshake

The Control Plane holds both an ECDSA and an ML-DSA certificate and picks one per ClientHello; nodes might hold two certificates.

- Pros: an old agent keeps its classical chain while a new one gets ML-DSA.
- Cons: **the negotiation cannot work as hoped**: every current Zefir agent already advertises ML-DSA in `signature_algorithms` (verified), so the scheme list does not tell the server whether the agent *trusts the ML-DSA root*. The TLS extension that would (`certificate_authorities` in the ClientHello) is readable by a rustls server but never sent by the rustls 0.23.49 client (verified: absent from `src/client`). Two certificates per node also doubles the renewal and fingerprint bookkeeping (`nodes.cert_fingerprint`). An attacker with a CRQC simply forces the classical chain, so the security gain only arrives when the classical chain is retired — which is option (a).

### (c) Composite ML-DSA + ECDSA signatures

One certificate whose signature is valid only if both component signatures are.

- Pros: secure as long as either algorithm holds; the conservative choice favoured by some agencies for long-lived roots.
- Cons: no implementation in aws-lc-rs, rustls, webpki or rcgen; TLS 1.3 code points not settled. Zefir would have to write and maintain its own signature scheme in rustls' `SigningKey`/`SignatureVerificationAlgorithm` and its own certificate encoding — custom cryptographic code, which this project should not own.

### Recommendation

**(a) pure ML-DSA-65, introduced through a staged CA rollover** (below) in which both CAs are trusted during the transition. This gives (b)'s compatibility without per-handshake negotiation: trust is distributed first, issuance switches second, the server certificate switches last, and the old CA is retired only when nothing depends on it. Revisit (c) for the CA alone when composite signatures land in aws-lc-rs and rustls (tracked as an open decision).

## Design

### Domain (`zefir-domain`, pure)

- `KeyAlgorithm { EcdsaP256, MlDsa65 }` with `Display`/`FromStr` (config and storage names `ecdsa-p256`, `ml-dsa-65`).
- `CaRollover` state machine over the fleet's CAs, driven by an injected `Clock`:
  1. `Single { active }` — today.
  2. `Staged { active, next }` — the next CA exists and is distributed in the trust bundle; the active CA still issues.
  3. `Issuing { previous, active }` — the new CA issues every new certificate; the previous CA is still trusted (its certificates are still valid).
  4. `Retiring { previous, active }` — the Control Plane's server certificate comes from the new CA; the previous CA stays in the bundle until the last certificate it issued expires (≤ 30 days + skew).
  5. Back to `Single { active }`.
  Transitions are explicit operator commands except `Retiring → Single`, which happens when `now ≥ previous_last_not_after`. Each transition has a precondition checked purely (e.g. `Issuing → Retiring` requires every active, non-revoked node to have acknowledged the current bundle). Rollback transitions are defined for every step before `Single`.
- `CertificatePolicy` gains the leaf key algorithm the Control Plane asks nodes to use.
- `CertificateIssuer` port: `ca_certificate_pem()` becomes `trust_bundle_pem()` (all trusted CAs, issuing CA first) plus `issuing_ca_fingerprint()`; `issue_node_certificate` stays, its CSR check driven by the accepted algorithms.

### Adapters (`zefir-adapters`, `pki`/`tls`)

- `CertificateAuthority::generate(now, KeyAlgorithm)`; `issue_server_certificate(…, KeyAlgorithm)`; `node_csr(name, KeyAlgorithm)`.
- CSR handling for ML-DSA uses the verified workaround (x509-parser parse, webpki verification, `PublicKeyData` over the raw key) until rcgen/x509-parser verify ML-DSA CSRs; ECDSA keeps the current rcgen path. Both refuse any other algorithm, mismatched signature/key algorithms, or a CSR with trailing data.
- `cp.db` migration: `pki` → `pki_cas` (one row per CA: algorithm, certificate, sealed key with its own associated data `zefir:pki:ca-key:<fingerprint>`, state, created/retired timestamps). The existing row is migrated as the active ECDSA CA. Backup stays "`cp.db` + master key".
- `tls`: no protocol change. `provider()` already verifies and signs ML-DSA. A test helper keeps the hybrid key-exchange test and adds the ML-DSA handshake tests.

### Protocol (`zefir.agent.v1`, backward compatible)

- `EnrollResponse.ca_bundle_pem` (new field) — all trusted CAs. `ca_certificate_pem` stays and keeps meaning "the CA whose fingerprint the token showed".
- `RenewResponse.ca_bundle_pem` (new field) — lets an enrolled agent learn a new CA at its next renewal, and `RenewResponse.key_algorithm` / a field on the session handshake tells the agent which algorithm to generate for its next CSR.
- `Hello.trust_bundle_fingerprint` (new field) — the SHA-256 of the bundle the agent has installed, so the Control Plane can show and check rollout progress (`nodes.trust_bundle_fingerprint`).
- Old agents ignore unknown fields (proto3) and keep renewing with ECDSA CSRs, which stay accepted until the operator disables them. Agent and Control Plane major versions must still match (`check_version`).

### Agent

- `TlsFiles::install` writes the bundle to `ca_file` (it already accepts a new CA PEM) and the renewal loop passes the bundle instead of `None`.
- The key algorithm of the next CSR comes from the Control Plane; the default for a fresh enrollment is the Control Plane's current issuing policy.
- `PinnedCaVerifier` is unchanged: it pins whichever fingerprint the token printed and accepts a chain containing it.

### Control Plane

- Client verifier roots = the trust bundle (already supported as `client_cas`).
- `SelfIssuedCertificate` issues from the CA chosen by the rollover state (the issuing CA until `Retiring`, where it switches to the new CA) and presents the chain ending in that CA.
- Configuration: `[pki] key_algorithm = "ecdsa-p256" | "ml-dsa-65"` for new installs (default stays `ecdsa-p256` until the owner flips it, see open decisions) and `accept_csr = ["ecdsa-p256", "ml-dsa-65"]`.
- Operator commands: `zefir-control pki status` (state, CAs, per-node bundle and certificate algorithm), `pki stage --algorithm ml-dsa-65`, `pki issue-with-next`, `pki switch-server`, `pki rollback`. Mirrored in the admin API and later the dashboard's Fleet page.
- Enrollment tokens print the fingerprint of the CA that signs the current server certificate.

### Migration of an existing fleet

1. Upgrade the Control Plane and the agents (agents first or together; the new fields are optional both ways).
2. `pki stage`: a new ML-DSA-65 CA is generated; the bundle grows to both CAs. Agents receive it at their next renewal (at most ~20 days later with 30-day certificates); `pki status` shows progress. An operator can force earlier renewal per node.
3. `pki issue-with-next`: new node certificates come from the ML-DSA CA, with ML-DSA keys for agents that support it; old agents still get certificates for their ECDSA CSRs, signed by the new CA (mixed chains verified to work). Within one renewal period every node certificate is from the new CA.
4. `pki switch-server`: refused while an active node has not installed the bundle (override with `--force`, which strands those nodes until they re-enroll). The server certificate now chains to the ML-DSA CA.
5. The previous CA leaves the bundle automatically once its last certificate expires; its sealed key is deleted. Only now is the fleet's authentication post-quantum end to end.

**Rollback** is available at every step before 5: `pki rollback` returns issuance and the server certificate to the previous CA; certificates already issued by the new CA stay valid because both CAs remain trusted; nodes renew back into the previous CA at their next renewal. After step 5 a rollback is a new rollover in the other direction.

**Offline nodes**: a node offline past its certificate expiry must re-enroll today, and that does not change. A node that missed the bundle but still holds a valid certificate from the previous CA keeps working until step 4.

### Size and performance (measured by the probe, debug build)

| | ECDSA P-256 | ML-DSA-65 |
|---|---|---|
| CA certificate (DER) | 384 B | 5 508 B |
| Leaf certificate (DER) | 375 B | 5 500 B (2 259 B for an ML-DSA leaf signed by an ECDSA CA) |
| CSR (DER) | ~ 0.3 KB (not measured) | 5 349 B |
| Private key (PEM, seed-only PKCS#8) | 241 B | 128 B |
| Handshake bytes per direction, leaf only, hybrid key exchange | ~ 2.0 KB | ~ 10.4 KB |
| 50 self-signed certificates | 2.1 ms | 15.7 ms |

The gRPC link is one long-lived stream per node, so ~8 KB more per handshake and sub-millisecond signatures are negligible. Presenting the CA in the server chain (as `SelfIssuedCertificate` does) adds another ~5.5 KB; it can be dropped since agents already hold the CA. All sizes are far below tonic's default 4 MB message limit; the PEM CSR (~7.3 KB) fits the enrollment request. The `pki` row and `ca.pem` grow by a few KB.

## Delivery

Each line is one atomic commit that builds with `CARGO_BUILD_JOBS=4` and passes fmt, clippy and tests. Docs ship with the code they describe.

**P1 — Algorithm-aware PKI (no behavior change by default)**
1. `feat(domain)`: `KeyAlgorithm`; `CertificatePolicy` gains the leaf algorithm; `CertificateIssuer` exposes the trust bundle. Exhaustive unit tests.
2. `feat(adapters)`: `pki` generates CA, server and node keys for a `KeyAlgorithm`; ML-DSA CSR verification via the webpki workaround; CSR algorithm check driven by the accepted set. Tests: ML-DSA and mixed chains issue and verify; tampered, mismatched and unsupported CSRs are refused; handshakes through `TlsFiles` for ML-DSA, mixed, and the existing ECDSA path, each still negotiating `X25519MLKEM768`.
3. `feat(adapters)`: `cp.db` migration `pki` → `pki_cas` with the existing CA migrated; sqlite repository tests (reload, wrong master key, tampered row).

**P2 — Trust bundle distribution**
4. `feat(proto)`: `ca_bundle_pem` on `EnrollResponse`/`RenewResponse`, `key_algorithm`, `Hello.trust_bundle_fingerprint`. Round-trip and old/new decoding tests.
5. `feat(agent)`: install the bundle on enrollment and renewal; generate the requested key algorithm; report the bundle fingerprint. Renewal tests with `ManualClock` and real rustls over loopback.
6. `feat(control)`: serve the bundle, record `nodes.trust_bundle_fingerprint`, client verifier from the bundle.

**P3 — Rollover**
7. `feat(domain)`: `CaRollover` state machine with preconditions and rollback; property tests (the server certificate's CA is always in every active node's bundle unless forced; a CA is never removed while a valid certificate it issued exists).
8. `feat(control)`: `zefir-control pki {status, stage, issue-with-next, switch-server, rollback}` and the admin API; `SelfIssuedCertificate` follows the state; `[pki]` configuration.
9. `test(control)`: mixed-fleet end-to-end over loopback mTLS — one old-behavior agent (ECDSA CSR, ignores the bundle) and one new agent go through every rollover step and a rollback; the forced switch strands only the agent without the bundle.

**P4 — Surfaces and docs**
10. `feat(cli,web)`: `zefir nodes` and the Fleet page show certificate algorithm and bundle status.
11. `docs`: `security.md` (algorithms, threat model, rollover), `multi-server.md` (rollover runbook, manual PKI with ML-DSA via OpenSSL 3.5 if verified), `configuration.md` (`[pki]`), `architecture.md`, `cli.md`, `api.md`, README feature list; close this plan.

## Verification

- **Domain:** `KeyAlgorithm` parsing; `CaRollover` transitions, preconditions and rollback with `ManualClock`; no I/O.
- **Adapters:** issuance and CSR handling per algorithm; in-memory rustls handshakes through `TlsFiles`/`tls::server_config` for every CA × leaf combination; the hybrid key-exchange test stays.
- **Mixed fleet:** loopback mTLS with an agent built to the current behaviour and a new agent, across the full rollover.
- **Manual:** two VMs: upgrade, stage, wait for one renewal (or force it), switch, confirm `pki status`, roll back once.

## Risks

- **Crate maturity.** ML-DSA in rustls/webpki/aws-lc-rs is recent; rcgen's CSR path does not handle it yet (workaround needed and tested). Upgrades may change APIs; the handshake tests catch regressions.
- **Custom CSR verification.** The workaround is small but security-critical (proof of possession). It must verify over the exact `CertificationRequestInfo` bytes, check that the signature algorithm matches the key algorithm, and be replaced by the library path once x509-parser supports ML-DSA.
- **Standards not final for TLS.** draft-ietf-tls-mldsa is in the RFC Editor queue; its code points are unlikely to change, and Zefir talks only to itself, so the impact of a late change is a coordinated upgrade.
- **FIPS.** Zefir does not build aws-lc-rs in FIPS mode. The FIPS build reports ML-DSA as approved in its own tests, but whether a CMVP-validated module covers ML-DSA was not verified; anyone needing FIPS must check separately.
- **Key and certificate sizes.** ~5.5 KB certificates are fine for gRPC but larger in logs, the dashboard and `ca.pem`; nothing truncates PEMs today, but tests should cover it.
- **Operational risk of the rollover.** A forced server switch strands nodes that did not get the bundle; the precondition check and `pki status` exist to prevent it.
- **Build footprint.** No new crates are needed; aws-lc-rs already includes ML-DSA.

## Open decisions for the owner

1. **Option**: approve (a) pure ML-DSA-65 with the staged rollover, or prefer waiting for (c) composite signatures for the CA?
2. **Parameter set**: ML-DSA-65 (recommended) vs ML-DSA-44 (smaller, category 2) vs ML-DSA-87 (category 5) — possibly ML-DSA-87 for the 10-year CA only.
3. **Default for new installs**: keep `ecdsa-p256` until P3 has shipped and been validated on real VMs, or make `ml-dsa-65` the default for fresh installs as soon as P1–P2 land?
4. **CA lifetime**: keep 10 years, or shorten it now that rollover exists (e.g. 5 years), reducing exposure of any single CA key?
5. **Server chain**: stop sending the CA certificate in the server chain to save ~5.5 KB per handshake?
6. **Automation**: should the Control Plane advance the rollover automatically once preconditions hold, or always require an operator command (recommended for the first version)?
7. **Manual PKI**: document ML-DSA for operator-provided certificates only after verifying OpenSSL 3.5 keys load in rustls, or leave manual PKI on ECDSA for now?
