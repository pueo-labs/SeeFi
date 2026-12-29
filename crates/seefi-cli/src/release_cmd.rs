//! Offline release-manifest verifier CLI command (`seefi verify-release-manifest`, #42).

use std::fs;
use std::path::PathBuf;

use seefi_core::release_manifest::{
    ReleaseManifest, ReleaseTarget, SemVer, TrustRootStore, UnlinkedPqBackend, VerificationMode,
    VerificationPolicy, verify_release_manifest,
};

/// Verify a release manifest offline against an archive and trust-root file.
///
/// Uses `UnlinkedPqBackend` by default so the zero-dependency CLI never claims a
/// cryptographic FIPS 204 ML-DSA-87 signature check was performed without a reviewed
/// PQ verifier linked.
pub fn cmd_verify_release_manifest(args: &[String]) -> Result<(), String> {
    let manifest_path = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .ok_or_else(|| {
            "usage: seefi verify-release-manifest <MANIFEST_JSON> --archive <FILE> --trust-roots <ROOTS_JSON> [--target <TARGET>] [--min-version <SEMVER>] [--legacy]".to_owned()
        })?;
    let archive_path = flag_value(args, "--archive")
        .map(PathBuf::from)
        .ok_or_else(|| "missing required --archive <FILE>".to_owned())?;
    let roots_path = flag_value(args, "--trust-roots")
        .map(PathBuf::from)
        .ok_or_else(|| "missing required --trust-roots <ROOTS_JSON>".to_owned())?;

    let required_target = match flag_value(args, "--target") {
        Some(raw) => Some(
            ReleaseTarget::parse(raw).ok_or_else(|| format!("unknown release target '{raw}'"))?,
        ),
        None => None,
    };
    let min_version = match flag_value(args, "--min-version") {
        Some(raw) => Some(SemVer::parse(raw).map_err(|e| e.to_string())?),
        None => None,
    };
    let legacy = args.iter().any(|a| a == "--legacy");

    let manifest_text = fs::read_to_string(&manifest_path)
        .map_err(|e| format!("failed to read manifest {}: {e}", manifest_path.display()))?;
    let roots_text = fs::read_to_string(&roots_path)
        .map_err(|e| format!("failed to read trust roots {}: {e}", roots_path.display()))?;
    let archive_bytes = fs::read(&archive_path)
        .map_err(|e| format!("failed to read archive {}: {e}", archive_path.display()))?;

    let manifest = ReleaseManifest::parse_json(&manifest_text).map_err(|e| e.to_string())?;
    let trust_roots = TrustRootStore::parse_json(&roots_text).map_err(|e| e.to_string())?;
    let policy = VerificationPolicy {
        mode: if legacy {
            VerificationMode::LegacyCompatible
        } else {
            VerificationMode::StrictPq
        },
        expected_package: "seefi".to_owned(),
        expected_repo: "pueo-labs/SeeFi".to_owned(),
        required_target,
        min_version,
        allow_retired_for_historical: false,
    };

    let receipt = verify_release_manifest(
        &manifest,
        &archive_bytes,
        &trust_roots,
        &policy,
        &UnlinkedPqBackend,
    )
    .map_err(|e| e.to_string())?;

    println!(
        "PASS: release manifest verified (trust={}, package={}, version={}, target={}, digests={})",
        receipt.trust_level.as_str(),
        receipt.package_name,
        receipt.version,
        receipt.target.as_str(),
        receipt.verified_digests.join("+"),
    );
    println!("Note: {}", receipt.note);
    Ok(())
}

fn flag_value<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2)
        .find(|w| w[0] == name)
        .map(|w| w[1].as_str())
}
