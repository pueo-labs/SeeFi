//! Pure-Rust zero-dependency algorithm-agile release manifest schema and verifier (#42).
//!
//! Keeps release authenticity strictly in the distribution layer without adding
//! cryptographic dependencies to SeeFi's sensing, visualization, or analysis core.
//!
//! Honest boundaries:
//! - Archive integrity uses real pure-Rust FIPS 180-4 SHA-256, SHA-384, and SHA-512.
//! - Public-key verification is pluggable via [`SignatureBackend`] so no bespoke
//!   asymmetric crypto is ever implemented in `seefi-core`.
//! - The default [`UnlinkedPqBackend`] validates all digests, canonical bindings,
//!   key status, anti-rollback floors, platform targets, and FIPS 204 / RFC 10073
//!   envelope byte lengths, then fails closed in strict mode instead of claiming a
//!   cryptographic signature verification that was not performed.

use crate::error::CoreError;
use crate::json::Json;
use crate::sha256::sha256_hex;
use crate::sha512::{sha384_hex, sha512_hex};

/// Versioned schema identifier for SeeFi release manifests.
pub const RELEASE_MANIFEST_SCHEMA: &str = "seefi.release-manifest.v1";
/// Versioned schema identifier for independently provisioned release trust roots.
pub const TRUST_ROOTS_SCHEMA: &str = "seefi.trust-roots.v1";
/// Required key purpose tag for release-manifest trust roots.
pub const RELEASE_SIGNING_PURPOSE: &str = "seefi-release-manifest";
/// Domain separation prefix for canonical manifest signing payloads.
pub const CANONICAL_DOMAIN_PREFIX: &str = "seefi-release-manifest-v1\n";

/// FIPS 204 ML-DSA-87 (CNSA 2.0 Cat 5) exact public key length in bytes.
pub const MLDSA87_PUBLIC_KEY_BYTES: usize = 2_592;
/// FIPS 204 ML-DSA-87 (CNSA 2.0 Cat 5) exact signature length in bytes.
pub const MLDSA87_SIGNATURE_BYTES: usize = 4_627;
/// RFC 10073 composite ML-DSA-87 + Ed25519 public key length in bytes (2592 + 32).
pub const COMPOSITE_MLDSA87_ED25519_PUBLIC_KEY_BYTES: usize = 2_624;
/// RFC 10073 composite ML-DSA-87 + Ed25519 signature length in bytes (4627 + 64).
pub const COMPOSITE_MLDSA87_ED25519_SIGNATURE_BYTES: usize = 4_691;
/// Legacy Ed25519 public key length in bytes.
pub const ED25519_PUBLIC_KEY_BYTES: usize = 32;
/// Legacy Ed25519 signature length in bytes.
pub const ED25519_SIGNATURE_BYTES: usize = 64;

const MAX_MANIFEST_BYTES: usize = 256 * 1024;
const MAX_SIGNATURES: usize = 8;
const MAX_TRUST_ROOTS: usize = 32;

/// Release signature algorithms recognized by the manifest schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureAlgorithm {
    /// NIST FIPS 204 ML-DSA-87 (CNSA 2.0 Category 5).
    MlDsa87,
    /// RFC 10073 composite ML-DSA-87 + Ed25519.
    Rfc10073MlDsa87Ed25519,
    /// Legacy classical Ed25519 (refused in strict PQ mode).
    Ed25519Legacy,
}

impl SignatureAlgorithm {
    /// Parse canonical wire algorithm identifier.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ml-dsa-87" => Some(Self::MlDsa87),
            "rfc10073-mldsa87-ed25519" => Some(Self::Rfc10073MlDsa87Ed25519),
            "ed25519" => Some(Self::Ed25519Legacy),
            _ => None,
        }
    }

    /// Canonical wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MlDsa87 => "ml-dsa-87",
            Self::Rfc10073MlDsa87Ed25519 => "rfc10073-mldsa87-ed25519",
            Self::Ed25519Legacy => "ed25519",
        }
    }

    /// Whether this algorithm meets the post-quantum strict profile.
    #[must_use]
    pub const fn is_post_quantum(self) -> bool {
        matches!(self, Self::MlDsa87 | Self::Rfc10073MlDsa87Ed25519)
    }

    /// Exact normative public key byte length.
    #[must_use]
    pub const fn public_key_bytes(self) -> usize {
        match self {
            Self::MlDsa87 => MLDSA87_PUBLIC_KEY_BYTES,
            Self::Rfc10073MlDsa87Ed25519 => COMPOSITE_MLDSA87_ED25519_PUBLIC_KEY_BYTES,
            Self::Ed25519Legacy => ED25519_PUBLIC_KEY_BYTES,
        }
    }

    /// Exact normative signature byte length.
    #[must_use]
    pub const fn signature_bytes(self) -> usize {
        match self {
            Self::MlDsa87 => MLDSA87_SIGNATURE_BYTES,
            Self::Rfc10073MlDsa87Ed25519 => COMPOSITE_MLDSA87_ED25519_SIGNATURE_BYTES,
            Self::Ed25519Legacy => ED25519_SIGNATURE_BYTES,
        }
    }
}

/// Lifecycle state of an independently provisioned publisher trust root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustKeyState {
    /// Eligible to verify new and historical release manifests.
    Active,
    /// Retired from signing new releases; refused under strict current-release verification.
    Retired,
    /// Revoked due to compromise or policy; refused unconditionally.
    Revoked,
}

impl TrustKeyState {
    #[must_use]
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "active" => Some(Self::Active),
            "retired" => Some(Self::Retired),
            "revoked" => Some(Self::Revoked),
            _ => None,
        }
    }

    /// Canonical wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Retired => "retired",
            Self::Revoked => "revoked",
        }
    }
}

/// Strictly ordered `MAJOR.MINOR.PATCH` version for anti-rollback comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    /// Major release number.
    pub major: u64,
    /// Minor release number.
    pub minor: u64,
    /// Patch release number.
    pub patch: u64,
}

impl SemVer {
    /// Parse `MAJOR.MINOR.PATCH` (optional leading `v` stripped).
    ///
    /// # Errors
    /// Returns [`CoreError::Format`] on malformed or non-numeric components.
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.strip_prefix('v').unwrap_or(raw);
        let mut parts = trimmed.split('.');
        let major_s = parts
            .next()
            .ok_or_else(|| CoreError::Format("missing major version".to_owned()))?;
        let minor_s = parts
            .next()
            .ok_or_else(|| CoreError::Format("missing minor version".to_owned()))?;
        let patch_s = parts
            .next()
            .ok_or_else(|| CoreError::Format("missing patch version".to_owned()))?;
        if parts.next().is_some() {
            return Err(CoreError::Format(format!(
                "invalid semver '{raw}': expected MAJOR.MINOR.PATCH"
            )));
        }
        let major = major_s
            .parse::<u64>()
            .map_err(|_| CoreError::Format(format!("invalid semver major '{major_s}'")))?;
        let minor = minor_s
            .parse::<u64>()
            .map_err(|_| CoreError::Format(format!("invalid semver minor '{minor_s}'")))?;
        let patch = patch_s
            .parse::<u64>()
            .map_err(|_| CoreError::Format(format!("invalid semver patch '{patch_s}'")))?;
        Ok(Self {
            major,
            minor,
            patch,
        })
    }
}

impl std::fmt::Display for SemVer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Supported SeeFi native and browser release targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseTarget {
    /// Linux x86_64 archive (`seefi-linux-x86_64.tar.gz`).
    LinuxX86_64,
    /// Linux ARM64 archive (`seefi-linux-aarch64.tar.gz`).
    LinuxAarch64,
    /// macOS Apple Silicon archive (`seefi-macos-aarch64.tar.gz`).
    MacosAarch64,
    /// Windows x86_64 archive (`seefi-windows-x86_64.zip`).
    WindowsX86_64,
    /// Single-file offline HTML browser viewer (`seefi-viewer.html`).
    BrowserViewer,
}

impl ReleaseTarget {
    /// Parse canonical release target string.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "linux-x86_64" => Some(Self::LinuxX86_64),
            "linux-aarch64" => Some(Self::LinuxAarch64),
            "macos-aarch64" => Some(Self::MacosAarch64),
            "windows-x86_64" => Some(Self::WindowsX86_64),
            "browser-viewer" => Some(Self::BrowserViewer),
            _ => None,
        }
    }

    /// Canonical wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "linux-x86_64",
            Self::LinuxAarch64 => "linux-aarch64",
            Self::MacosAarch64 => "macos-aarch64",
            Self::WindowsX86_64 => "windows-x86_64",
            Self::BrowserViewer => "browser-viewer",
        }
    }
}

/// Algorithm-agile cryptographic digests for one release archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseDigests {
    /// Required lowercase 64-hex SHA-256 archive digest.
    pub sha256: String,
    /// Optional lowercase 96-hex SHA-384 archive digest (CNSA 2.0 minimum).
    pub sha384: Option<String>,
    /// Optional lowercase 128-hex SHA-512 archive digest.
    pub sha512: Option<String>,
}

/// One detached signature envelope embedded inside a release manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestSignature {
    /// Identifier of the trust-root key that produced this signature.
    pub key_id: String,
    /// Signature algorithm declared by the envelope.
    pub algorithm: SignatureAlgorithm,
    /// Decoded raw signature bytes validated to normative length.
    pub sig_bytes: Vec<u8>,
}

/// Versioned release-authenticity manifest binding archive digests, target, version, and policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseManifest {
    /// Manifest schema tag (`seefi.release-manifest.v1`).
    pub schema: String,
    /// Package identifier (`seefi`).
    pub package_name: String,
    /// Release semantic version.
    pub version: SemVer,
    /// Target platform/architecture bound to this archive.
    pub target: ReleaseTarget,
    /// Plain archive filename (no path separators).
    pub archive_name: String,
    /// Exact archive size in bytes.
    pub archive_bytes: u64,
    /// Canonical repository slug (`pueo-labs/SeeFi`).
    pub source_repo: String,
    /// Lowercase 40-hex Git commit SHA bound to this release.
    pub source_commit: String,
    /// Signing policy identifier (for example `cnsa-2.0-pq-v1`).
    pub signing_policy: String,
    /// UTC creation timestamp string.
    pub created_utc: String,
    /// UTC expiration timestamp string.
    pub expires_utc: String,
    /// Algorithm-agile cryptographic archive digests.
    pub digests: ReleaseDigests,
    /// Zero or more publisher signature envelopes.
    pub signatures: Vec<ManifestSignature>,
}

/// One independently provisioned publisher public key entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRootKey {
    /// Unique identifier for this publisher key.
    pub key_id: String,
    /// Explicit key purpose tag (must be `seefi-release-manifest`).
    pub purpose: String,
    /// Algorithm bound to this public key.
    pub algorithm: SignatureAlgorithm,
    /// Lifecycle state (`active`, `retired`, or `revoked`).
    pub state: TrustKeyState,
    /// Raw public key bytes validated to normative length.
    pub public_key_bytes: Vec<u8>,
    /// Last release version permitted for historical checks once retired.
    pub retired_after_version: Option<SemVer>,
}

/// Independently provisioned trust-root store supporting key rotation and revocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustRootStore {
    /// Trust-root store schema tag (`seefi.trust-roots.v1`).
    pub schema: String,
    /// Monotonic trust-root policy version.
    pub policy_version: u64,
    /// Provisioned trust-root keys.
    pub keys: Vec<TrustRootKey>,
}

/// Verification strictness mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerificationMode {
    /// Strict post-quantum policy: requires SHA-384 or SHA-512, active PQ trust root,
    /// and a cryptographically verified `ml-dsa-87` or `rfc10073-mldsa87-ed25519` signature.
    StrictPq,
    /// Legacy compatibility mode: allows unsigned SHA-256-only or classical Ed25519
    /// manifests while reporting their exact legacy trust tier honestly.
    LegacyCompatible,
}

/// Explicit verification policy supplied by the caller/installer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationPolicy {
    /// Strict PQ or legacy-compatible verification mode.
    pub mode: VerificationMode,
    /// Expected package name (`seefi`).
    pub expected_package: String,
    /// Expected source repository (`pueo-labs/SeeFi`).
    pub expected_repo: String,
    /// Optional required platform/architecture target.
    pub required_target: Option<ReleaseTarget>,
    /// Optional minimum SemVer floor to block version rollbacks.
    pub min_version: Option<SemVer>,
    /// Whether retired keys may verify historical releases at or below `retired_after_version`.
    pub allow_retired_for_historical: bool,
}

/// Pluggable public-key verification backend.
///
/// `seefi-core` intentionally ships no bespoke asymmetric crypto. Callers linking a
/// reviewed FIPS 204 ML-DSA-87 verifier implement this trait; the default
/// [`UnlinkedPqBackend`] honestly reports `BackendOutcome::Unavailable`.
pub trait SignatureBackend {
    /// Verify `signature` over `canonical_payload` under `key`.
    fn verify(
        &self,
        algorithm: SignatureAlgorithm,
        public_key: &[u8],
        canonical_payload: &[u8],
        signature: &[u8],
    ) -> BackendOutcome;
}

/// Result returned by a [`SignatureBackend`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendOutcome {
    /// Cryptographic signature verified by a reviewed implementation.
    Valid,
    /// Signature mathematically failed verification.
    Invalid,
    /// No reviewed cryptographic verifier is linked in this build.
    Unavailable,
}

/// Default zero-dependency backend that never fakes a PQ signature verification.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnlinkedPqBackend;

impl SignatureBackend for UnlinkedPqBackend {
    fn verify(
        &self,
        _algorithm: SignatureAlgorithm,
        _public_key: &[u8],
        _canonical_payload: &[u8],
        _signature: &[u8],
    ) -> BackendOutcome {
        BackendOutcome::Unavailable
    }
}

/// Explicit trust status reported on verification success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustLevel {
    /// Verified by a cryptographically checked FIPS 204 ML-DSA-87 or RFC 10073 signature
    /// plus SHA-384/SHA-512 archive digest.
    PostQuantumVerified,
    /// Verified by a cryptographically checked legacy Ed25519 signature (LegacyCompatible only).
    LegacyEd25519Verified,
    /// Verified by archive digest only with no publisher signature (LegacyCompatible only).
    LegacyDigestOnly,
}

impl TrustLevel {
    /// Honest human-readable trust label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PostQuantumVerified => "post-quantum-verified",
            Self::LegacyEd25519Verified => "legacy-ed25519-only",
            Self::LegacyDigestOnly => "legacy-digest-only-unauthenticated",
        }
    }
}

/// Structured verification receipt naming exact verified parameters and key IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerificationReceipt {
    /// Exact trust tier achieved by this verification run.
    pub trust_level: TrustLevel,
    /// Verified package name.
    pub package_name: String,
    /// Verified release SemVer.
    pub version: SemVer,
    /// Verified target platform/architecture.
    pub target: ReleaseTarget,
    /// Archive digest algorithms verified against the actual archive bytes.
    pub verified_digests: Vec<&'static str>,
    /// Key ID that verified the signature, if any.
    pub verified_key_id: Option<String>,
    /// Signature algorithm verified, if any.
    pub verified_algorithm: Option<SignatureAlgorithm>,
    /// Human-readable status note.
    pub note: String,
}

/// Explicit failure reason returned before any installation or overwrite may proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    /// Manifest or trust-root JSON failed structural validation.
    Malformed(String),
    /// Manifest or trust-root declared an unsupported signature algorithm.
    UnsupportedAlgorithm(String),
    /// Public key or signature byte length did not match normative specification bounds.
    InvalidKeyOrSignatureLength {
        /// Signature algorithm whose length bound was violated.
        algorithm: SignatureAlgorithm,
        /// Required byte length.
        expected: usize,
        /// Observed byte length.
        actual: usize,
    },
    /// Package name or source repository did not match policy.
    PackageOrRepoMismatch {
        /// Policy-required value.
        expected: String,
        /// Manifest-declared value.
        actual: String,
    },
    /// Manifest target did not match required host target.
    PlatformMismatch {
        /// Policy-required release target.
        expected: ReleaseTarget,
        /// Manifest-declared release target.
        actual: ReleaseTarget,
    },
    /// Manifest version was older than the policy anti-rollback floor.
    VersionRollback {
        /// Minimum allowed release version.
        min_version: SemVer,
        /// Manifest-declared release version.
        actual: SemVer,
    },
    /// Archive byte length did not match the manifest.
    ArchiveSizeMismatch {
        /// Expected byte length from manifest.
        expected: u64,
        /// Actual byte length read from archive.
        actual: u64,
    },
    /// Archive digest failed verification against actual bytes.
    DigestMismatch {
        /// Hash algorithm that mismatched.
        algorithm: &'static str,
    },
    /// Strict PQ mode requires SHA-384 or SHA-512 in addition to SHA-256.
    MissingStrongDigest,
    /// Strict PQ mode refused an unsigned manifest.
    MissingSignature,
    /// Signature referenced a `key_id` not present in the trust-root store.
    UnknownSigner(String),
    /// Trust-root key purpose did not equal `seefi-release-manifest`.
    WrongKeyPurpose(String),
    /// Signature algorithm disagreed with the pinned trust-root key algorithm.
    AlgorithmMismatch {
        /// Trust-root key identifier.
        key_id: String,
    },
    /// Signature used a revoked key.
    RevokedKey(String),
    /// Signature used a retired key outside allowed historical scope.
    RetiredKey(String),
    /// Strict PQ mode refused a classical-only signature.
    ClassicalOnlyRejected,
    /// Cryptographic backend reported an invalid signature.
    SignatureInvalid(String),
    /// No reviewed cryptographic PQ verifier is linked in this zero-dependency build.
    CryptoBackendUnavailable {
        /// Algorithm that requires an external reviewed verifier backend.
        algorithm: SignatureAlgorithm,
    },
}

impl std::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for VerifyError {}

impl ReleaseManifest {
    /// Parse a versioned release manifest JSON document under strict bounds.
    ///
    /// # Errors
    /// Fails closed on unknown schemas, unknown algorithms, malformed hex, or wrong byte lengths.
    pub fn parse_json(text: &str) -> Result<Self, VerifyError> {
        if text.len() > MAX_MANIFEST_BYTES || text.as_bytes().contains(&0) {
            return Err(VerifyError::Malformed(
                "manifest exceeds size limit or contains NUL byte".to_owned(),
            ));
        }
        let root = Json::parse(text).map_err(|e| VerifyError::Malformed(e.to_string()))?;
        let schema = req_str(&root, "schema")?;
        if schema != RELEASE_MANIFEST_SCHEMA {
            return Err(VerifyError::Malformed(format!(
                "unsupported manifest schema '{schema}'"
            )));
        }
        let package_name = req_nonempty_str(&root, "package_name")?;
        let version = SemVer::parse(req_str(&root, "version")?)
            .map_err(|e| VerifyError::Malformed(e.to_string()))?;
        let target_raw = req_str(&root, "target")?;
        let target = ReleaseTarget::parse(target_raw)
            .ok_or_else(|| VerifyError::Malformed(format!("unknown target '{target_raw}'")))?;
        let archive_name = req_nonempty_str(&root, "archive_name")?;
        if archive_name.contains('/') || archive_name.contains('\\') || archive_name.contains("..")
        {
            return Err(VerifyError::Malformed(
                "archive_name must be a plain filename".to_owned(),
            ));
        }
        let archive_bytes = req_u64(&root, "archive_bytes")?;
        let source_repo = req_nonempty_str(&root, "source_repo")?;
        let source_commit = req_hex_str(&root, "source_commit", 40)?;
        let signing_policy = req_nonempty_str(&root, "signing_policy")?;
        let created_utc = req_nonempty_str(&root, "created_utc")?;
        let expires_utc = req_nonempty_str(&root, "expires_utc")?;

        let digests_obj = root
            .get("digests")
            .ok_or_else(|| VerifyError::Malformed("missing digests object".to_owned()))?;
        let sha256 = req_hex_str(digests_obj, "sha256", 64)?;
        let sha384 = opt_hex_str(digests_obj, "sha384", 96)?;
        let sha512 = opt_hex_str(digests_obj, "sha512", 128)?;

        let mut signatures = Vec::new();
        if let Some(sig_val) = root.get("signatures") {
            let arr = sig_val
                .arr()
                .ok_or_else(|| VerifyError::Malformed("signatures must be an array".to_owned()))?;
            if arr.len() > MAX_SIGNATURES {
                return Err(VerifyError::Malformed("too many signatures".to_owned()));
            }
            for item in arr {
                let key_id = req_nonempty_str(item, "key_id")?;
                let alg_raw = req_str(item, "algorithm")?;
                let algorithm = SignatureAlgorithm::parse(alg_raw)
                    .ok_or_else(|| VerifyError::UnsupportedAlgorithm(alg_raw.to_owned()))?;
                let sig_hex = req_str(item, "sig_hex")?;
                let sig_bytes = decode_hex(sig_hex)?;
                let expected = algorithm.signature_bytes();
                if sig_bytes.len() != expected {
                    return Err(VerifyError::InvalidKeyOrSignatureLength {
                        algorithm,
                        expected,
                        actual: sig_bytes.len(),
                    });
                }
                signatures.push(ManifestSignature {
                    key_id,
                    algorithm,
                    sig_bytes,
                });
            }
        }

        Ok(Self {
            schema: schema.to_owned(),
            package_name,
            version,
            target,
            archive_name,
            archive_bytes,
            source_repo,
            source_commit,
            signing_policy,
            created_utc,
            expires_utc,
            digests: ReleaseDigests {
                sha256,
                sha384,
                sha512,
            },
            signatures,
        })
    }

    /// Deterministic canonical payload signed by every publisher signature.
    ///
    /// Binds every security-relevant manifest field and excludes the `signatures` array
    /// itself so multi-signature rotation (`root-v1` + `root-v2`) signs the exact same bytes.
    #[must_use]
    pub fn canonical_signing_payload(&self) -> Vec<u8> {
        let mut out = String::with_capacity(512);
        out.push_str(CANONICAL_DOMAIN_PREFIX);
        out.push_str("schema=");
        out.push_str(&self.schema);
        out.push_str("\npackage_name=");
        out.push_str(&self.package_name);
        out.push_str("\nversion=");
        out.push_str(&self.version.to_string());
        out.push_str("\ntarget=");
        out.push_str(self.target.as_str());
        out.push_str("\narchive_name=");
        out.push_str(&self.archive_name);
        out.push_str("\narchive_bytes=");
        out.push_str(&self.archive_bytes.to_string());
        out.push_str("\nsource_repo=");
        out.push_str(&self.source_repo);
        out.push_str("\nsource_commit=");
        out.push_str(&self.source_commit);
        out.push_str("\nsigning_policy=");
        out.push_str(&self.signing_policy);
        out.push_str("\ncreated_utc=");
        out.push_str(&self.created_utc);
        out.push_str("\nexpires_utc=");
        out.push_str(&self.expires_utc);
        out.push_str("\nsha256=");
        out.push_str(&self.digests.sha256);
        out.push_str("\nsha384=");
        out.push_str(self.digests.sha384.as_deref().unwrap_or("none"));
        out.push_str("\nsha512=");
        out.push_str(self.digests.sha512.as_deref().unwrap_or("none"));
        out.push('\n');
        out.into_bytes()
    }
}

impl TrustRootStore {
    /// Parse an independently provisioned trust-root store JSON document.
    ///
    /// # Errors
    /// Fails closed on unknown schema, unknown algorithms/states, or bad public key lengths.
    pub fn parse_json(text: &str) -> Result<Self, VerifyError> {
        if text.len() > MAX_MANIFEST_BYTES || text.as_bytes().contains(&0) {
            return Err(VerifyError::Malformed(
                "trust-root store exceeds size limit or contains NUL byte".to_owned(),
            ));
        }
        let root = Json::parse(text).map_err(|e| VerifyError::Malformed(e.to_string()))?;
        let schema = req_str(&root, "schema")?;
        if schema != TRUST_ROOTS_SCHEMA {
            return Err(VerifyError::Malformed(format!(
                "unsupported trust-roots schema '{schema}'"
            )));
        }
        let policy_version = req_u64(&root, "policy_version")?;
        let arr = root
            .get("keys")
            .and_then(Json::arr)
            .ok_or_else(|| VerifyError::Malformed("missing keys array".to_owned()))?;
        if arr.len() > MAX_TRUST_ROOTS {
            return Err(VerifyError::Malformed("too many trust roots".to_owned()));
        }
        let mut keys = Vec::with_capacity(arr.len());
        for item in arr {
            let key_id = req_nonempty_str(item, "key_id")?;
            let purpose = req_nonempty_str(item, "purpose")?;
            let alg_raw = req_str(item, "algorithm")?;
            let algorithm = SignatureAlgorithm::parse(alg_raw)
                .ok_or_else(|| VerifyError::UnsupportedAlgorithm(alg_raw.to_owned()))?;
            let state_raw = req_str(item, "state")?;
            let state = TrustKeyState::parse(state_raw).ok_or_else(|| {
                VerifyError::Malformed(format!("unknown key state '{state_raw}'"))
            })?;
            let pk_bytes = decode_hex(req_str(item, "public_key_hex")?)?;
            let expected = algorithm.public_key_bytes();
            if pk_bytes.len() != expected {
                return Err(VerifyError::InvalidKeyOrSignatureLength {
                    algorithm,
                    expected,
                    actual: pk_bytes.len(),
                });
            }
            let retired_after_version = match item.get("retired_after_version") {
                None | Some(Json::Null) => None,
                Some(v) => {
                    let s = v.str().ok_or_else(|| {
                        VerifyError::Malformed("retired_after_version must be string".to_owned())
                    })?;
                    Some(SemVer::parse(s).map_err(|e| VerifyError::Malformed(e.to_string()))?)
                }
            };
            keys.push(TrustRootKey {
                key_id,
                purpose,
                algorithm,
                state,
                public_key_bytes: pk_bytes,
                retired_after_version,
            });
        }
        Ok(Self {
            schema: schema.to_owned(),
            policy_version,
            keys,
        })
    }

    fn find_key(&self, key_id: &str) -> Option<&TrustRootKey> {
        self.keys.iter().find(|k| k.key_id == key_id)
    }
}

/// Verify a release manifest against actual archive bytes, trust roots, and policy.
///
/// Fails closed before installation on any digest, target, rollback, key-lifecycle,
/// algorithm, signature, or unlinked-crypto-backend violation.
///
/// # Errors
/// Returns an explicit [`VerifyError`] describing the exact rejected invariant.
pub fn verify_release_manifest(
    manifest: &ReleaseManifest,
    archive_bytes: &[u8],
    trust_roots: &TrustRootStore,
    policy: &VerificationPolicy,
    backend: &dyn SignatureBackend,
) -> Result<VerificationReceipt, VerifyError> {
    check_manifest_bindings(manifest, archive_bytes, policy)?;
    let verified_digests = verify_archive_digests(manifest, archive_bytes, policy.mode)?;

    if manifest.signatures.is_empty() {
        return match policy.mode {
            VerificationMode::StrictPq => Err(VerifyError::MissingSignature),
            VerificationMode::LegacyCompatible => Ok(VerificationReceipt {
                trust_level: TrustLevel::LegacyDigestOnly,
                package_name: manifest.package_name.clone(),
                version: manifest.version,
                target: manifest.target,
                verified_digests,
                verified_key_id: None,
                verified_algorithm: None,
                note: "Verified archive digest only; no publisher signature present (legacy mode)."
                    .to_owned(),
            }),
        };
    }

    let payload = manifest.canonical_signing_payload();
    let mut best_legacy: Option<(String, SignatureAlgorithm)> = None;
    let mut first_pq_error: Option<VerifyError> = None;
    let mut saw_any_pq_sig = false;

    for sig in &manifest.signatures {
        match evaluate_one_signature(
            sig,
            &payload,
            manifest.version,
            trust_roots,
            policy,
            backend,
        ) {
            Ok((key_id, alg)) if alg.is_post_quantum() => {
                return Ok(VerificationReceipt {
                    trust_level: TrustLevel::PostQuantumVerified,
                    package_name: manifest.package_name.clone(),
                    version: manifest.version,
                    target: manifest.target,
                    verified_digests,
                    verified_key_id: Some(key_id),
                    verified_algorithm: Some(alg),
                    note: format!(
                        "Verified {} signature and strong archive digest under independently provisioned trust roots.",
                        alg.as_str()
                    ),
                });
            }
            Ok((key_id, alg)) => {
                if best_legacy.is_none() {
                    best_legacy = Some((key_id, alg));
                }
            }
            Err(err) => {
                if sig.algorithm.is_post_quantum() {
                    saw_any_pq_sig = true;
                }
                if first_pq_error.is_none() || sig.algorithm.is_post_quantum() {
                    // Preserve the most specific error (prioritizing PQ/revoked/invalid reasons).
                    if first_pq_error.is_none() {
                        first_pq_error = Some(err);
                    }
                }
            }
        }
    }

    match policy.mode {
        VerificationMode::StrictPq => {
            if !saw_any_pq_sig && best_legacy.is_some() {
                return Err(VerifyError::ClassicalOnlyRejected);
            }
            Err(first_pq_error.unwrap_or(VerifyError::ClassicalOnlyRejected))
        }
        VerificationMode::LegacyCompatible => {
            if let Some((key_id, alg)) = best_legacy {
                Ok(VerificationReceipt {
                    trust_level: TrustLevel::LegacyEd25519Verified,
                    package_name: manifest.package_name.clone(),
                    version: manifest.version,
                    target: manifest.target,
                    verified_digests,
                    verified_key_id: Some(key_id),
                    verified_algorithm: Some(alg),
                    note: "Verified classical Ed25519 signature only (legacy compatibility mode; not post-quantum).".to_owned(),
                })
            } else {
                Err(first_pq_error.unwrap_or(VerifyError::MissingSignature))
            }
        }
    }
}

fn check_manifest_bindings(
    manifest: &ReleaseManifest,
    archive_bytes: &[u8],
    policy: &VerificationPolicy,
) -> Result<(), VerifyError> {
    if manifest.package_name != policy.expected_package {
        return Err(VerifyError::PackageOrRepoMismatch {
            expected: policy.expected_package.clone(),
            actual: manifest.package_name.clone(),
        });
    }
    if manifest.source_repo != policy.expected_repo {
        return Err(VerifyError::PackageOrRepoMismatch {
            expected: policy.expected_repo.clone(),
            actual: manifest.source_repo.clone(),
        });
    }
    if let Some(req_target) = policy.required_target
        && manifest.target != req_target
    {
        return Err(VerifyError::PlatformMismatch {
            expected: req_target,
            actual: manifest.target,
        });
    }
    if let Some(min_ver) = policy.min_version
        && manifest.version < min_ver
    {
        return Err(VerifyError::VersionRollback {
            min_version: min_ver,
            actual: manifest.version,
        });
    }
    let actual_len = archive_bytes.len() as u64;
    if manifest.archive_bytes != actual_len {
        return Err(VerifyError::ArchiveSizeMismatch {
            expected: manifest.archive_bytes,
            actual: actual_len,
        });
    }
    Ok(())
}

fn verify_archive_digests(
    manifest: &ReleaseManifest,
    archive_bytes: &[u8],
    mode: VerificationMode,
) -> Result<Vec<&'static str>, VerifyError> {
    let mut checked = Vec::with_capacity(3);
    if sha256_hex(archive_bytes) != manifest.digests.sha256 {
        return Err(VerifyError::DigestMismatch {
            algorithm: "sha256",
        });
    }
    checked.push("sha256");

    let mut has_strong = false;
    if let Some(expected_384) = &manifest.digests.sha384 {
        if sha384_hex(archive_bytes) != *expected_384 {
            return Err(VerifyError::DigestMismatch {
                algorithm: "sha384",
            });
        }
        checked.push("sha384");
        has_strong = true;
    }
    if let Some(expected_512) = &manifest.digests.sha512 {
        if sha512_hex(archive_bytes) != *expected_512 {
            return Err(VerifyError::DigestMismatch {
                algorithm: "sha512",
            });
        }
        checked.push("sha512");
        has_strong = true;
    }
    if mode == VerificationMode::StrictPq && !has_strong {
        return Err(VerifyError::MissingStrongDigest);
    }
    Ok(checked)
}

fn evaluate_one_signature(
    sig: &ManifestSignature,
    payload: &[u8],
    manifest_version: SemVer,
    trust_roots: &TrustRootStore,
    policy: &VerificationPolicy,
    backend: &dyn SignatureBackend,
) -> Result<(String, SignatureAlgorithm), VerifyError> {
    let key = trust_roots
        .find_key(&sig.key_id)
        .ok_or_else(|| VerifyError::UnknownSigner(sig.key_id.clone()))?;
    if key.purpose != RELEASE_SIGNING_PURPOSE {
        return Err(VerifyError::WrongKeyPurpose(key.purpose.clone()));
    }
    if key.algorithm != sig.algorithm {
        return Err(VerifyError::AlgorithmMismatch {
            key_id: sig.key_id.clone(),
        });
    }
    match key.state {
        TrustKeyState::Revoked => return Err(VerifyError::RevokedKey(sig.key_id.clone())),
        TrustKeyState::Retired => {
            let historical_ok = policy.allow_retired_for_historical
                && key
                    .retired_after_version
                    .is_some_and(|cutoff| manifest_version <= cutoff);
            if !historical_ok {
                return Err(VerifyError::RetiredKey(sig.key_id.clone()));
            }
        }
        TrustKeyState::Active => {}
    }

    match backend.verify(
        sig.algorithm,
        &key.public_key_bytes,
        payload,
        &sig.sig_bytes,
    ) {
        BackendOutcome::Valid => Ok((sig.key_id.clone(), sig.algorithm)),
        BackendOutcome::Invalid => Err(VerifyError::SignatureInvalid(sig.key_id.clone())),
        BackendOutcome::Unavailable => Err(VerifyError::CryptoBackendUnavailable {
            algorithm: sig.algorithm,
        }),
    }
}

fn req_str<'a>(obj: &'a Json, key: &str) -> Result<&'a str, VerifyError> {
    obj.get(key)
        .and_then(Json::str)
        .ok_or_else(|| VerifyError::Malformed(format!("missing or non-string field '{key}'")))
}

fn req_nonempty_str(obj: &Json, key: &str) -> Result<String, VerifyError> {
    let s = req_str(obj, key)?.trim();
    if s.is_empty() || s.len() > 256 {
        return Err(VerifyError::Malformed(format!(
            "field '{key}' must be 1..=256 characters"
        )));
    }
    Ok(s.to_owned())
}

fn req_u64(obj: &Json, key: &str) -> Result<u64, VerifyError> {
    let n = obj
        .get(key)
        .and_then(Json::num)
        .ok_or_else(|| VerifyError::Malformed(format!("missing numeric field '{key}'")))?;
    if !n.is_finite() || n < 0.0 || n.fract() != 0.0 || n > ((1u64 << 53) as f64) {
        return Err(VerifyError::Malformed(format!(
            "field '{key}' must be an exact non-negative integer"
        )));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(n as u64)
}

fn req_hex_str(obj: &Json, key: &str, expected_chars: usize) -> Result<String, VerifyError> {
    let raw = req_str(obj, key)?;
    validate_lower_hex(raw, expected_chars, key)?;
    Ok(raw.to_owned())
}

fn opt_hex_str(
    obj: &Json,
    key: &str,
    expected_chars: usize,
) -> Result<Option<String>, VerifyError> {
    match obj.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(val) => {
            let raw = val
                .str()
                .ok_or_else(|| VerifyError::Malformed(format!("field '{key}' must be string")))?;
            validate_lower_hex(raw, expected_chars, key)?;
            Ok(Some(raw.to_owned()))
        }
    }
}

fn validate_lower_hex(raw: &str, expected_chars: usize, field: &str) -> Result<(), VerifyError> {
    if raw.len() != expected_chars || !raw.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return Err(VerifyError::Malformed(format!(
            "field '{field}' must be {expected_chars} lowercase hex characters"
        )));
    }
    Ok(())
}

fn decode_hex(raw: &str) -> Result<Vec<u8>, VerifyError> {
    if !raw.len().is_multiple_of(2) {
        return Err(VerifyError::Malformed("odd-length hex string".to_owned()));
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Result<u8, VerifyError> {
    match b {
        b'0'..=b'9' => Ok(b - b'0'),
        b'a'..=b'f' => Ok(b - b'a' + 10),
        b'A'..=b'F' => Ok(b - b'A' + 10),
        _ => Err(VerifyError::Malformed("invalid hex character".to_owned())),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::sha256::bytes_to_hex;

    /// Deterministic offline test-only signature double binding exact key, algorithm,
    /// and canonical payload digests into exact normative byte lengths.
    /// Never used in production paths (`UnlinkedPqBackend` is the production default).
    struct SyntheticTestBackend;

    impl SyntheticTestBackend {
        fn sign(alg: SignatureAlgorithm, public_key: &[u8], payload: &[u8]) -> Vec<u8> {
            let mut tag_input = Vec::with_capacity(public_key.len() + payload.len() + 32);
            tag_input.extend_from_slice(alg.as_str().as_bytes());
            tag_input.push(0);
            tag_input.extend_from_slice(public_key);
            tag_input.push(0);
            tag_input.extend_from_slice(payload);
            let mut h = crate::sha512::Sha512::new();
            h.update(&tag_input);
            let tag = h.finalize();
            let mut sig = vec![0x5Au8; alg.signature_bytes()];
            sig[..tag.len()].copy_from_slice(&tag);
            sig
        }
    }

    impl SignatureBackend for SyntheticTestBackend {
        fn verify(
            &self,
            algorithm: SignatureAlgorithm,
            public_key: &[u8],
            canonical_payload: &[u8],
            signature: &[u8],
        ) -> BackendOutcome {
            if public_key.len() != algorithm.public_key_bytes()
                || signature.len() != algorithm.signature_bytes()
            {
                return BackendOutcome::Invalid;
            }
            if Self::sign(algorithm, public_key, canonical_payload) == signature {
                BackendOutcome::Valid
            } else {
                BackendOutcome::Invalid
            }
        }
    }

    fn make_key(
        id: &str,
        alg: SignatureAlgorithm,
        state: TrustKeyState,
        seed: u8,
        retired_after: Option<SemVer>,
    ) -> TrustRootKey {
        let mut pk = vec![seed; alg.public_key_bytes()];
        pk[0] = seed.wrapping_add(1);
        TrustRootKey {
            key_id: id.to_owned(),
            purpose: RELEASE_SIGNING_PURPOSE.to_owned(),
            algorithm: alg,
            state,
            public_key_bytes: pk,
            retired_after_version: retired_after,
        }
    }

    fn sample_manifest(archive: &[u8], version: SemVer, target: ReleaseTarget) -> ReleaseManifest {
        ReleaseManifest {
            schema: RELEASE_MANIFEST_SCHEMA.to_owned(),
            package_name: "seefi".to_owned(),
            version,
            target,
            archive_name: format!("seefi-{}.tar.gz", target.as_str()),
            archive_bytes: archive.len() as u64,
            source_repo: "pueo-labs/SeeFi".to_owned(),
            source_commit: "a".repeat(40),
            signing_policy: "cnsa-2.0-pq-v1".to_owned(),
            created_utc: "2026-12-28T00:00:00Z".to_owned(),
            expires_utc: "2027-06-28T00:00:00Z".to_owned(),
            digests: ReleaseDigests {
                sha256: sha256_hex(archive),
                sha384: Some(sha384_hex(archive)),
                sha512: Some(sha512_hex(archive)),
            },
            signatures: Vec::new(),
        }
    }

    fn sign_manifest(manifest: &mut ReleaseManifest, key: &TrustRootKey) {
        let payload = manifest.canonical_signing_payload();
        let sig = SyntheticTestBackend::sign(key.algorithm, &key.public_key_bytes, &payload);
        manifest.signatures.push(ManifestSignature {
            key_id: key.key_id.clone(),
            algorithm: key.algorithm,
            sig_bytes: sig,
        });
    }

    fn strict_policy(target: ReleaseTarget, min_ver: SemVer) -> VerificationPolicy {
        VerificationPolicy {
            mode: VerificationMode::StrictPq,
            expected_package: "seefi".to_owned(),
            expected_repo: "pueo-labs/SeeFi".to_owned(),
            required_target: Some(target),
            min_version: Some(min_ver),
            allow_retired_for_historical: false,
        }
    }

    #[test]
    fn qualifies_valid_mldsa87_and_composite_and_honest_unlinked_refusal() {
        let archive = b"synthetic-seefi-release-archive-bytes-v0.15.2";
        let v152 = SemVer::parse("0.15.2").unwrap();
        let mldsa_key = make_key(
            "root-pq-2026",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Active,
            0x11,
            None,
        );
        let comp_key = make_key(
            "root-comp-2026",
            SignatureAlgorithm::Rfc10073MlDsa87Ed25519,
            TrustKeyState::Active,
            0x22,
            None,
        );
        let store = TrustRootStore {
            schema: TRUST_ROOTS_SCHEMA.to_owned(),
            policy_version: 1,
            keys: vec![mldsa_key.clone(), comp_key.clone()],
        };
        let policy = strict_policy(ReleaseTarget::LinuxX86_64, SemVer::parse("0.15.1").unwrap());

        let mut m1 = sample_manifest(archive, v152, ReleaseTarget::LinuxX86_64);
        sign_manifest(&mut m1, &mldsa_key);
        let r1 =
            verify_release_manifest(&m1, archive, &store, &policy, &SyntheticTestBackend).unwrap();
        assert_eq!(r1.trust_level, TrustLevel::PostQuantumVerified);
        assert_eq!(r1.verified_key_id.as_deref(), Some("root-pq-2026"));
        assert_eq!(r1.verified_algorithm, Some(SignatureAlgorithm::MlDsa87));
        assert_eq!(r1.verified_digests, vec!["sha256", "sha384", "sha512"]);

        // Default zero-dep build MUST fail closed honestly when no PQ verifier library is linked.
        assert_eq!(
            verify_release_manifest(&m1, archive, &store, &policy, &UnlinkedPqBackend),
            Err(VerifyError::CryptoBackendUnavailable {
                algorithm: SignatureAlgorithm::MlDsa87,
            })
        );

        let mut m2 = sample_manifest(archive, v152, ReleaseTarget::LinuxX86_64);
        sign_manifest(&mut m2, &comp_key);
        let r2 =
            verify_release_manifest(&m2, archive, &store, &policy, &SyntheticTestBackend).unwrap();
        assert_eq!(r2.trust_level, TrustLevel::PostQuantumVerified);
        assert_eq!(
            r2.verified_algorithm,
            Some(SignatureAlgorithm::Rfc10073MlDsa87Ed25519)
        );
    }

    #[test]
    fn rejects_wrong_signer_tamper_retired_revoked_rollback_platform_and_missing_sig() {
        let archive = b"synthetic-seefi-archive-v0.15.2";
        let v152 = SemVer::parse("0.15.2").unwrap();
        let active_key = make_key(
            "root-v1",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Active,
            0x33,
            None,
        );
        let retired_key = make_key(
            "root-old",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Retired,
            0x44,
            Some(SemVer::parse("0.15.1").unwrap()),
        );
        let revoked_key = make_key(
            "root-bad",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Revoked,
            0x55,
            None,
        );
        let rogue_key = make_key(
            "rogue",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Active,
            0x66,
            None,
        );
        let legacy_key = make_key(
            "legacy-ed",
            SignatureAlgorithm::Ed25519Legacy,
            TrustKeyState::Active,
            0x77,
            None,
        );
        let store = TrustRootStore {
            schema: TRUST_ROOTS_SCHEMA.to_owned(),
            policy_version: 2,
            keys: vec![
                active_key.clone(),
                retired_key.clone(),
                revoked_key.clone(),
                legacy_key.clone(),
            ],
        };
        let policy = strict_policy(
            ReleaseTarget::WindowsX86_64,
            SemVer::parse("0.15.2").unwrap(),
        );

        // 1. Wrong/unknown signer
        let mut m_rogue = sample_manifest(archive, v152, ReleaseTarget::WindowsX86_64);
        sign_manifest(&mut m_rogue, &rogue_key);
        assert_eq!(
            verify_release_manifest(&m_rogue, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::UnknownSigner("rogue".to_owned()))
        );

        // 2. Tampered archive (1 bit flipped, same length)
        let mut m_ok = sample_manifest(archive, v152, ReleaseTarget::WindowsX86_64);
        sign_manifest(&mut m_ok, &active_key);
        let mut tampered_archive = archive.to_vec();
        tampered_archive[0] ^= 0x01;
        assert_eq!(
            verify_release_manifest(
                &m_ok,
                &tampered_archive,
                &store,
                &policy,
                &SyntheticTestBackend
            ),
            Err(VerifyError::DigestMismatch {
                algorithm: "sha256"
            })
        );

        // 3. Tampered manifest field after signing
        let mut m_tampered = m_ok.clone();
        m_tampered.source_commit = "b".repeat(40);
        assert_eq!(
            verify_release_manifest(&m_tampered, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::SignatureInvalid("root-v1".to_owned()))
        );

        // 4. Retired key rejected for newer release
        let mut m_ret = sample_manifest(archive, v152, ReleaseTarget::WindowsX86_64);
        sign_manifest(&mut m_ret, &retired_key);
        assert_eq!(
            verify_release_manifest(&m_ret, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::RetiredKey("root-old".to_owned()))
        );

        // 5. Revoked key rejected unconditionally
        let mut m_rev = sample_manifest(archive, v152, ReleaseTarget::WindowsX86_64);
        sign_manifest(&mut m_rev, &revoked_key);
        assert_eq!(
            verify_release_manifest(&m_rev, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::RevokedKey("root-bad".to_owned()))
        );

        // 6. Rollback rejected (0.15.1 < min 0.15.2)
        let mut m_old = sample_manifest(
            archive,
            SemVer::parse("0.15.1").unwrap(),
            ReleaseTarget::WindowsX86_64,
        );
        sign_manifest(&mut m_old, &active_key);
        assert_eq!(
            verify_release_manifest(&m_old, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::VersionRollback {
                min_version: v152,
                actual: SemVer::parse("0.15.1").unwrap(),
            })
        );

        // 7. Platform mismatch rejected
        let mut m_plat = sample_manifest(archive, v152, ReleaseTarget::MacosAarch64);
        sign_manifest(&mut m_plat, &active_key);
        assert_eq!(
            verify_release_manifest(&m_plat, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::PlatformMismatch {
                expected: ReleaseTarget::WindowsX86_64,
                actual: ReleaseTarget::MacosAarch64,
            })
        );

        // 8. Missing signature rejected in strict mode, readable with honest label in legacy mode
        let mut m_unsigned = sample_manifest(archive, v152, ReleaseTarget::WindowsX86_64);
        m_unsigned.digests.sha384 = None;
        m_unsigned.digests.sha512 = None;
        assert_eq!(
            verify_release_manifest(&m_unsigned, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::MissingStrongDigest)
        );
        let mut legacy_policy = policy.clone();
        legacy_policy.mode = VerificationMode::LegacyCompatible;
        let legacy_r = verify_release_manifest(
            &m_unsigned,
            archive,
            &store,
            &legacy_policy,
            &SyntheticTestBackend,
        )
        .unwrap();
        assert_eq!(legacy_r.trust_level, TrustLevel::LegacyDigestOnly);

        // 9. Classical Ed25519-only rejected in StrictPq, readable with honest label in LegacyCompatible
        let mut m_ed = sample_manifest(archive, v152, ReleaseTarget::WindowsX86_64);
        sign_manifest(&mut m_ed, &legacy_key);
        assert_eq!(
            verify_release_manifest(&m_ed, archive, &store, &policy, &SyntheticTestBackend),
            Err(VerifyError::ClassicalOnlyRejected)
        );
        let ed_r = verify_release_manifest(
            &m_ed,
            archive,
            &store,
            &legacy_policy,
            &SyntheticTestBackend,
        )
        .unwrap();
        assert_eq!(ed_r.trust_level, TrustLevel::LegacyEd25519Verified);
    }

    #[test]
    fn simulated_trust_root_rotation_and_json_envelope_bounds() {
        let archive = b"synthetic-seefi-rotation-archive";
        let v152 = SemVer::parse("0.15.2").unwrap();
        let v153 = SemVer::parse("0.15.3").unwrap();
        let root1 = make_key(
            "root-2026",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Active,
            0xA1,
            None,
        );
        let root2 = make_key(
            "root-2027",
            SignatureAlgorithm::MlDsa87,
            TrustKeyState::Active,
            0xB2,
            None,
        );

        // Transition release v0.15.2 dual-signed by root-2026 and root-2027.
        let mut m_dual = sample_manifest(archive, v152, ReleaseTarget::LinuxAarch64);
        sign_manifest(&mut m_dual, &root1);
        sign_manifest(&mut m_dual, &root2);

        // Client with only root-2026 trusts v0.15.2; client with root-2026 retired + root-2027 active trusts v0.15.2 via root-2027.
        let store_old = TrustRootStore {
            schema: TRUST_ROOTS_SCHEMA.to_owned(),
            policy_version: 1,
            keys: vec![root1.clone()],
        };
        let mut root1_retired = root1.clone();
        root1_retired.state = TrustKeyState::Retired;
        root1_retired.retired_after_version = Some(v152);
        let store_rotated = TrustRootStore {
            schema: TRUST_ROOTS_SCHEMA.to_owned(),
            policy_version: 2,
            keys: vec![root1_retired, root2.clone()],
        };
        let pol = strict_policy(ReleaseTarget::LinuxAarch64, v152);
        assert_eq!(
            verify_release_manifest(&m_dual, archive, &store_old, &pol, &SyntheticTestBackend)
                .unwrap()
                .verified_key_id
                .as_deref(),
            Some("root-2026")
        );
        assert_eq!(
            verify_release_manifest(
                &m_dual,
                archive,
                &store_rotated,
                &pol,
                &SyntheticTestBackend
            )
            .unwrap()
            .verified_key_id
            .as_deref(),
            Some("root-2027")
        );

        // Subsequent v0.15.3 signed only by retired root-2026 is rejected; signed by root-2027 passes.
        let mut m_next_old = sample_manifest(archive, v153, ReleaseTarget::LinuxAarch64);
        sign_manifest(&mut m_next_old, &root1);
        assert_eq!(
            verify_release_manifest(
                &m_next_old,
                archive,
                &store_rotated,
                &pol,
                &SyntheticTestBackend
            ),
            Err(VerifyError::RetiredKey("root-2026".to_owned()))
        );
        let mut m_next_new = sample_manifest(archive, v153, ReleaseTarget::LinuxAarch64);
        sign_manifest(&mut m_next_new, &root2);
        assert_eq!(
            verify_release_manifest(
                &m_next_new,
                archive,
                &store_rotated,
                &pol,
                &SyntheticTestBackend
            )
            .unwrap()
            .verified_key_id
            .as_deref(),
            Some("root-2027")
        );

        // JSON parsing enforces unsupported algorithm refusal and exact 4,627-byte ML-DSA-87 length.
        let bad_alg = format!(
            r#"{{"schema":"{RELEASE_MANIFEST_SCHEMA}","package_name":"seefi","version":"0.15.2","target":"linux-x86_64","archive_name":"seefi-linux-x86_64.tar.gz","archive_bytes":32,"source_repo":"pueo-labs/SeeFi","source_commit":"{}","signing_policy":"cnsa-2.0-pq-v1","created_utc":"2026-12-28T00:00:00Z","expires_utc":"2027-06-28T00:00:00Z","digests":{{"sha256":"{}"}},"signatures":[{{"key_id":"k1","algorithm":"ml-dsa-44","sig_hex":"aa"}}]}}"#,
            "a".repeat(40),
            sha256_hex(archive)
        );
        assert_eq!(
            ReleaseManifest::parse_json(&bad_alg),
            Err(VerifyError::UnsupportedAlgorithm("ml-dsa-44".to_owned()))
        );

        let wrong_len = format!(
            r#"{{"schema":"{RELEASE_MANIFEST_SCHEMA}","package_name":"seefi","version":"0.15.2","target":"linux-x86_64","archive_name":"seefi-linux-x86_64.tar.gz","archive_bytes":32,"source_repo":"pueo-labs/SeeFi","source_commit":"{}","signing_policy":"cnsa-2.0-pq-v1","created_utc":"2026-12-28T00:00:00Z","expires_utc":"2027-06-28T00:00:00Z","digests":{{"sha256":"{}"}},"signatures":[{{"key_id":"k1","algorithm":"ml-dsa-87","sig_hex":"{}"}}]}}"#,
            "a".repeat(40),
            sha256_hex(archive),
            bytes_to_hex(&vec![0xAAu8; MLDSA87_SIGNATURE_BYTES - 1])
        );
        assert_eq!(
            ReleaseManifest::parse_json(&wrong_len),
            Err(VerifyError::InvalidKeyOrSignatureLength {
                algorithm: SignatureAlgorithm::MlDsa87,
                expected: MLDSA87_SIGNATURE_BYTES,
                actual: MLDSA87_SIGNATURE_BYTES - 1,
            })
        );

        // Valid JSON round-trip for manifest + trust-root store.
        let valid_manifest_json = format!(
            r#"{{"schema":"{RELEASE_MANIFEST_SCHEMA}","package_name":"seefi","version":"0.15.2","target":"linux-aarch64","archive_name":"seefi-linux-aarch64.tar.gz","archive_bytes":{},"source_repo":"pueo-labs/SeeFi","source_commit":"{}","signing_policy":"cnsa-2.0-pq-v1","created_utc":"2026-12-28T00:00:00Z","expires_utc":"2027-06-28T00:00:00Z","digests":{{"sha256":"{}","sha384":"{}","sha512":"{}"}},"signatures":[{{"key_id":"root-2027","algorithm":"ml-dsa-87","sig_hex":"{}"}}]}}"#,
            archive.len(),
            "a".repeat(40),
            sha256_hex(archive),
            sha384_hex(archive),
            sha512_hex(archive),
            bytes_to_hex(&m_dual.signatures[1].sig_bytes)
        );
        let valid_roots_json = format!(
            r#"{{"schema":"{TRUST_ROOTS_SCHEMA}","policy_version":2,"keys":[{{"key_id":"root-2027","purpose":"{RELEASE_SIGNING_PURPOSE}","algorithm":"ml-dsa-87","state":"active","public_key_hex":"{}"}}]}}"#,
            bytes_to_hex(&root2.public_key_bytes)
        );
        let parsed_m = ReleaseManifest::parse_json(&valid_manifest_json).unwrap();
        let parsed_r = TrustRootStore::parse_json(&valid_roots_json).unwrap();
        let receipt =
            verify_release_manifest(&parsed_m, archive, &parsed_r, &pol, &SyntheticTestBackend)
                .unwrap();
        assert_eq!(receipt.trust_level, TrustLevel::PostQuantumVerified);
    }
}
