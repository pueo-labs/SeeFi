# Release Authenticity and Post-Quantum Manifest Readiness

This document inventories SeeFi's current distribution layer and specifies the opt-in, independently rooted post-quantum release-authenticity profile tracked in [issue #42](https://github.com/pueo-labs/SeeFi/issues/42).

## Honest status and non-claims

- **No live keys issued:** no production ML-DSA-87 or RFC 10073 release signing keys have been generated, enrolled, or wired into `.github/workflows/release.yml` yet.
- **Zero-dependency core preserved:** `seefi-core`, `seefi-cli`, and `seefi-web` remain strictly zero external crates (`#![forbid(unsafe_code)]`). No cryptography or network dependency was added to local radio sensing, visualization, or analysis.
- **Not a certification claim:** SeeFi is an education, science, and hobby radio project. It is not represented as a National Security System or as FIPS 140-3 certified.

## Current release inventory (`v0.17.0` baseline)

| Artifact | Target | Format | Current integrity & provenance |
| --- | --- | --- | --- |
| `seefi-linux-x86_64.tar.gz` | `linux-x86_64` | tar.gz (`seefi`, `seefi-ui`) | `.sha256` file + `actions/attest-build-provenance` |
| `seefi-linux-aarch64.tar.gz` | `linux-aarch64` | tar.gz (`seefi`, `seefi-ui`) | `.sha256` file + `actions/attest-build-provenance` |
| `seefi-macos-aarch64.tar.gz` | `macos-aarch64` | tar.gz (`seefi`, `seefi-ui`) | `.sha256` file + `actions/attest-build-provenance` |
| `seefi-windows-x86_64.zip` | `windows-x86_64` | zip (`seefi.exe`, `seefi-ui.exe`) | `.sha256` file + `actions/attest-build-provenance` |
| `seefi-viewer.html` | `browser-viewer` | Single offline HTML | `.sha256` file + `actions/attest-build-provenance` |

Installers (`scripts/install.sh` and `scripts/install.ps1`) currently verify:
1. **Artifact digest:** SHA-256 checksum (`sha256sum` / `shasum -a 256` / `Get-FileHash`).
2. **Build provenance (when `gh` is authenticated):** `gh attestation verify` against `pueo-labs/SeeFi/.github/workflows/release.yml`.

These controls remain distinct from **independently rooted publisher signing**:
- An **artifact digest** detects accidental corruption and binds bytes to a manifest.
- **GitHub build provenance** attests that a GitHub-hosted workflow run built the bytes, rooted in GitHub OIDC / Sigstore infrastructure.
- An **independently rooted publisher signature** authenticates that the project's own offline release key approved the exact archive, version, target, and signing policy, surviving host or CI compromises over long horizons.

## Standards horizon

- **NSA CNSA 2.0 (CNSS Policy 15):** acquisition gate Jan 1, 2027; legacy retirement Dec 31, 2030; operational mandate Dec 31, 2031. Software/firmware signing targets **FIPS 204 ML-DSA-87** (Category 5: 2,592-byte public key, 4,627-byte signature) or SP 800-208 LMS/XMSS with **SHA-384** or **SHA-512** digests.
- **NIST IR 8547 (Oct 2026):** classical public-key algorithms deprecated after 2030 and disallowed after 2035.
- **RFC 10073 composite signatures:** combines FIPS 204 ML-DSA-87 with classical Ed25519 (2,624-byte public key, 4,691-byte signature) for transition environments requiring both components.

## Implemented offline schema and verifier (`seefi-core::release_manifest`)

`crates/seefi-core/src/release_manifest.rs` and `crates/seefi-core/src/sha512.rs` implement the pure-Rust, zero-dependency distribution contract:

- **Algorithm-agile digests:** pure-Rust FIPS 180-4 `SHA-256`, `SHA-384`, and `SHA-512` (verified against NIST FIPS 180-4 vectors) bound into `seefi.release-manifest.v1`. Strict PQ mode requires at least `sha384` or `sha512` alongside `sha256`.
- **Canonical signing payload:** domain-separated (`seefi-release-manifest-v1\n`) serialization binding `schema`, `package_name`, `version`, `target`, `archive_name`, `archive_bytes`, `source_repo`, `source_commit`, `signing_policy`, `created_utc`, `expires_utc`, and all archive digests. Because `signatures` are excluded from the canonical payload, dual-signed rotation manifests (`root-v1` + `root-v2`) sign identical bytes.
- **Envelope and algorithm bounds:** accepts only `ml-dsa-87` (4,627 B sig / 2,592 B key), `rfc10073-mldsa87-ed25519` (4,691 B sig / 2,624 B key), and legacy `ed25519` (64 B sig / 32 B key, refused in `StrictPq` mode). Rejects unknown algorithms and wrong lengths fail-closed.
- **Independently provisioned trust roots (`seefi.trust-roots.v1`):** enforces key purpose separation (`seefi-release-manifest`), `active` / `retired` / `revoked` lifecycle states, `min_version` anti-rollback, `required_target` platform binding, and dual-key rotation without silently downgrading strict verification.
- **No bespoke asymmetric crypto:** `SignatureBackend` separates manifest/policy enforcement from cryptographic signature verification. The default zero-dep `UnlinkedPqBackend` used by `seefi verify-release-manifest` checks every digest, target, rollback floor, key state, and FIPS 204 byte length, then returns `CryptoBackendUnavailable` in strict mode rather than fabricating a PQ verification pass.

## Evaluated reviewed verifier crates for future standalone rollout

When an approved rollout adds cryptographic ML-DSA-87 verification, it should live in an optional standalone release-verifier tool outside `seefi-core`/`seefi-cli`/`seefi-web` so core crates remain at zero external dependencies:

| Candidate | Scope | Notes |
| --- | --- | --- |
| `ml-dsa` (RustCrypto) / `fips204` | Pure Rust FIPS 204 ML-DSA-87 | Compact standalone verifier binary; inspect audit/release status before pinning. |
| `aws-lc-rs` | FIPS 204 ML-DSA + TLS/X.509 | Broad C/assembly footprint (CMake/NASM build requirements); keep isolated from zero-dep core. |

## Offline verification command

```sh
seefi verify-release-manifest <MANIFEST_JSON> \
  --archive <FILE> \
  --trust-roots <ROOTS_JSON> \
  [--target linux-x86_64|linux-aarch64|macos-aarch64|windows-x86_64|browser-viewer] \
  [--min-version 0.17.0] \
  [--legacy]
```

- In default strict mode, `seefi verify-release-manifest` fails closed with `CryptoBackendUnavailable` on a valid `ml-dsa-87` manifest because no external PQ cryptographic verifier is linked into the zero-dep CLI.
- With `--legacy`, an unsigned SHA-256 manifest passes only with the explicit label `legacy-digest-only-unauthenticated` and still enforces archive size, SHA-256 digest, target, package/repo, and anti-rollback checks.
