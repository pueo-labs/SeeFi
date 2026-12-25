//! Zero-dependency pure-Rust repository integrity and ADR-2 supply-chain checker.
//!
//! Replaces external scripting runtimes (e.g., Python) so CI and local checks stay
//! 100% pure Rust across Linux, Windows, and macOS.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const FORBIDDEN_CAPTURE_EXTS: &[&str] = &[
    "iq",
    "cfile",
    "cf32",
    "cs8",
    "cu8",
    "cs16",
    "sc16",
    "pcap",
    "pcapng",
    "cap",
    "sigmf-data",
    "seefi-csi",
];

const ZERO_DEP_CRATES: &[&str] = &["seefi-core", "seefi-cli", "seefi-web"];
const UI_MAX_TRANSITIVE_CRATES: usize = 120;

/// Run all repository integrity, privacy, workflow, and zero-dependency Cargo gates.
pub fn run_repo_check(root: &Path) -> Result<String, Vec<String>> {
    let mut errors = Vec::new();
    let md_count = check_markdown_docs(root, &mut errors);
    check_workflows_public_safe(root, &mut errors);
    check_no_raw_captures(root, &mut errors);
    check_installer_msrv(root, &mut errors);
    check_zero_external_crates(root, &mut errors);

    if errors.is_empty() {
        Ok(format!(
            "PASS: repo-check verified ({md_count} markdown docs, public-safe CI runners, privacy capture guard, 0 external crates in seefi-core & seefi-cli)"
        ))
    } else {
        Err(errors)
    }
}

fn collect_markdown_files(dir: &Path, out: &mut Vec<PathBuf>, errors: &mut Vec<String>) {
    let entries = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(err) => {
            errors.push(format!("failed to read directory {}: {err}", dir.display()));
            return;
        }
    };
    let mut paths: Vec<PathBuf> = Vec::new();
    for entry in entries {
        match entry {
            Ok(e) => paths.push(e.path()),
            Err(err) => errors.push(format!("directory entry error in {}: {err}", dir.display())),
        }
    }
    paths.sort();
    for path in paths {
        if path.is_dir() {
            collect_markdown_files(&path, out, errors);
        } else if path.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(path);
        }
    }
}

fn check_markdown_docs(root: &Path, errors: &mut Vec<String>) -> usize {
    let mut md_files = vec![root.join("README.md")];
    let docs_dir = root.join("docs");
    if docs_dir.is_dir() {
        collect_markdown_files(&docs_dir, &mut md_files, errors);
    } else {
        errors.push("missing docs/ directory".to_owned());
    }

    for md in &md_files {
        let rel = md.strip_prefix(root).unwrap_or(md).display().to_string();
        let text = match fs::read_to_string(md) {
            Ok(s) => s,
            Err(err) => {
                errors.push(format!("{rel}: failed to read file: {err}"));
                continue;
            }
        };

        // Strip fenced code blocks and verify balanced fences.
        let mut in_fence = false;
        let mut fence_count: usize = 0;
        let mut stripped_lines = Vec::new();
        for line in text.lines() {
            if line.trim_start().starts_with("```") {
                fence_count += 1;
                in_fence = !in_fence;
                continue;
            }
            if !in_fence {
                stripped_lines.push(line);
            }
        }
        if !fence_count.is_multiple_of(2) {
            errors.push(format!(
                "{rel}: unbalanced fenced code blocks ({fence_count})"
            ));
        }

        let stripped = stripped_lines.join("\n");
        let dd_count = stripped.matches("$$").count();
        if dd_count % 2 != 0 {
            errors.push(format!(
                "{rel}: unbalanced $$ display-math delimiters ({dd_count})"
            ));
        }

        if md == &root.join("README.md") {
            errors.extend(audit_readme_surface(&stripped));
        }

        let prose = strip_math_and_inline_code(&stripped);
        let parent = md.parent().unwrap_or(root);
        for target in extract_markdown_link_targets(&prose) {
            if target.starts_with("http://")
                || target.starts_with("https://")
                || target.starts_with("mailto:")
                || target.starts_with('#')
            {
                continue;
            }
            let path_part = target.split('#').next().unwrap_or(&target);
            if path_part.is_empty() {
                continue;
            }
            let resolved = parent.join(path_part);
            if !resolved.exists() {
                errors.push(format!("{rel}: broken local link -> {target}"));
            }
        }
    }
    md_files.len()
}

/// The root README keeps the hero and at most one more still. The six 3D mode
/// images live on the spatial verification page.
fn audit_readme_surface(stripped: &str) -> Vec<String> {
    let mut errors = Vec::new();
    // `#![forbid(...)]` contains the characters `![` and is not an image.
    let images = stripped.matches("![").count() - stripped.matches("#![").count();
    if images > 2 {
        errors.push(format!(
            "README.md: {images} images; keep at most 2 and move the rest into docs/spatial-3d-verification.md"
        ));
    }
    if !stripped.contains("docs/spatial-3d-verification.md") {
        errors
            .push("README.md: missing relative link to docs/spatial-3d-verification.md".to_owned());
    }
    errors
}

/// Remove `$$...$$` display math, `` `...` `` inline code, and `$...$` inline math
/// so LaTeX terms like `](\omega)` are not misread as Markdown links.
fn strip_math_and_inline_code(input: &str) -> String {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len);
    let mut i = 0;
    let mut in_display_math = false;
    let mut in_inline_code = false;
    let mut in_inline_math = false;

    while i < len {
        if !in_inline_code
            && !in_inline_math
            && i + 1 < len
            && bytes[i] == b'$'
            && bytes[i + 1] == b'$'
        {
            in_display_math = !in_display_math;
            i += 2;
            continue;
        }
        if in_display_math {
            i += 1;
            continue;
        }
        if !in_inline_math && bytes[i] == b'`' {
            in_inline_code = !in_inline_code;
            i += 1;
            continue;
        }
        if in_inline_code {
            i += 1;
            continue;
        }
        if bytes[i] == b'$' && (i == 0 || bytes[i - 1] != b'\\') {
            if in_inline_math {
                in_inline_math = false;
                i += 1;
                continue;
            }
            // Only enter inline math if a matching unescaped '$' exists later on the same line
            // (so prose currency like "$0 hardware [link](path.md)" never blinds link checks).
            let mut k = i + 1;
            let mut has_close = false;
            while k < len && bytes[k] != b'\n' {
                if bytes[k] == b'$' && bytes[k - 1] != b'\\' {
                    has_close = true;
                    break;
                }
                k += 1;
            }
            if has_close {
                in_inline_math = true;
                i += 1;
                continue;
            }
        }
        if in_inline_math {
            if bytes[i] == b'\n' {
                in_inline_math = false;
                out.push('\n');
            }
            i += 1;
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn extract_markdown_link_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b']' && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut end = start;
            let mut depth: usize = 0;
            while end < bytes.len() {
                match bytes[end] {
                    b'(' => depth += 1,
                    b')' if depth == 0 => break,
                    b')' => depth -= 1,
                    b'\n' | b'\r' => break,
                    _ => {}
                }
                end += 1;
            }
            if end < bytes.len() && bytes[end] == b')' {
                let raw = text[start..end].trim();
                let target = raw.split_whitespace().next().unwrap_or("");
                if !target.is_empty() {
                    targets.push(target.to_owned());
                }
                i = end + 1;
                continue;
            }
        }
        i += 1;
    }
    targets
}

fn check_workflows_public_safe(root: &Path, errors: &mut Vec<String>) {
    let wf_dir = root.join(".github").join("workflows");
    let entries = match fs::read_dir(&wf_dir) {
        Ok(rd) => rd,
        Err(err) => {
            errors.push(format!("missing .github/workflows directory: {err}"));
            return;
        }
    };

    let mut checked = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        if ext != "yml" && ext != "yaml" {
            continue;
        }
        checked += 1;
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        match fs::read_to_string(&path) {
            Ok(text) => {
                if text.contains("self-hosted") {
                    errors.push(format!(
                        "{rel}: references a self-hosted runner; this public repo must use GitHub-hosted runners"
                    ));
                }
            }
            Err(err) => errors.push(format!("{rel}: failed to read workflow: {err}")),
        }
    }
    if checked == 0 {
        errors.push("no YAML workflows found under .github/workflows".to_owned());
    }
}

fn check_no_raw_captures(root: &Path, errors: &mut Vec<String>) {
    let output = match Command::new("git")
        .args(["ls-files"])
        .current_dir(root)
        .output()
    {
        Ok(out) => out,
        Err(err) => {
            errors.push(format!("failed to execute `git ls-files`: {err}"));
            return;
        }
    };
    if !output.status.success() {
        errors.push("`git ls-files` returned non-zero status".to_owned());
        return;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let p = Path::new(line);
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            let lower = ext.to_ascii_lowercase();
            if lower == "py" {
                errors.push(format!(
                    "{line}: Python file tracked in git (pure-Rust policy forbids Python)"
                ));
            }
            if FORBIDDEN_CAPTURE_EXTS.contains(&lower.as_str()) {
                errors.push(format!(
                    "{line}: forbidden raw RF/packet capture file tracked in git"
                ));
            }
        }
    }
}

fn check_zero_external_crates(root: &Path, errors: &mut Vec<String>) {
    for &crate_name in ZERO_DEP_CRATES {
        let output = match Command::new("cargo")
            .args([
                "tree", "--locked", "--edges", "all", "--prefix", "none", "--format", "{p}", "-p",
                crate_name,
            ])
            .current_dir(root)
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                errors.push(format!(
                    "failed to execute `cargo tree` for {crate_name}: {err}"
                ));
                return;
            }
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            errors.push(format!(
                "`cargo tree` failed for {crate_name}: {}",
                stderr.trim()
            ));
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        for line in stdout.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let pkg_name = trimmed.split_whitespace().next().unwrap_or("");
            if !ZERO_DEP_CRATES.contains(&pkg_name) {
                errors.push(format!(
                    "ADR-2 violation: {crate_name} resolved external crate '{trimmed}'"
                ));
            }
        }
    }

    // Enforce bounded minimal dependency ceiling on optional desktop `seefi-ui`.
    let ui_dir = root.join("crates").join("seefi-ui");
    if ui_dir.is_dir() {
        let output = match Command::new("cargo")
            .args([
                "tree", "--locked", "--edges", "normal", "--prefix", "none", "--format", "{p}",
                "-p", "seefi-ui",
            ])
            .current_dir(root)
            .output()
        {
            Ok(out) => out,
            Err(err) => {
                errors.push(format!(
                    "failed to execute `cargo tree` for seefi-ui: {err}"
                ));
                return;
            }
        };
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            errors.push(format!(
                "`cargo tree` failed for seefi-ui: {}",
                stderr.trim()
            ));
            return;
        }
        let mut unique_pkgs = std::collections::BTreeSet::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                unique_pkgs.insert(trimmed.to_owned());
            }
        }
        if unique_pkgs.len() > UI_MAX_TRANSITIVE_CRATES {
            errors.push(format!(
                "ADR-2 violation: seefi-ui resolved {} crates (ceiling: {UI_MAX_TRANSITIVE_CRATES})",
                unique_pkgs.len()
            ));
        }
    }
}

/// Ensures both installers advertise the exact `rust-version` declared in the workspace `Cargo.toml`.
fn check_installer_msrv(root: &Path, errors: &mut Vec<String>) {
    let cargo_path = root.join("Cargo.toml");
    let cargo_text = match fs::read_to_string(&cargo_path) {
        Ok(s) => s,
        Err(err) => {
            errors.push(format!("Cargo.toml: failed to read for MSRV check: {err}"));
            return;
        }
    };
    let Some(msrv) = cargo_text.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("rust-version")?;
        let val = rest.trim_start().strip_prefix('=')?.trim();
        let unquoted = val.trim_matches('"').trim_matches('\'').trim();
        (!unquoted.is_empty()).then_some(unquoted.to_owned())
    }) else {
        errors.push("Cargo.toml: missing workspace rust-version for installer check".to_owned());
        return;
    };

    let expected = format!("(>= {msrv})");
    for rel in ["scripts/install.sh", "scripts/install.ps1"] {
        let path = root.join(rel);
        match fs::read_to_string(&path) {
            Ok(text) => {
                if !text.contains(&expected) {
                    errors.push(format!(
                        "{rel}: expected Rust version hint '{expected}' to match Cargo.toml rust-version = \"{msrv}\""
                    ));
                }
            }
            Err(err) => errors.push(format!("{rel}: failed to read for MSRV check: {err}")),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::{audit_readme_surface, check_installer_msrv, check_workflows_public_safe};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("seefi-wf-{name}-{nanos}"));
        fs::create_dir_all(dir.join(".github/workflows")).unwrap();
        dir
    }

    #[test]
    fn readme_keeps_at_most_two_images() {
        let ok = "![hero](docs/assets/hero.png)\n![terrain](docs/assets/terrain-3d.png)\n`#![forbid(unsafe_code)]`\nSee [3D](docs/spatial-3d-verification.md).\n";
        assert!(audit_readme_surface(ok).is_empty(), "{ok}");
        let crowded = format!("{ok}\n![rti](docs/assets/rti-through-wall-3d.png)\n");
        let errors = audit_readme_surface(&crowded);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("3 images"));
    }

    #[test]
    fn self_hosted_workflow_is_rejected() {
        let root = scratch("fleet");
        fs::write(
            root.join(".github/workflows/linux-floor.yml"),
            "runs-on: [self-hosted, Linux, X64]\ncontainer: ubuntu:22.04\n",
        )
        .unwrap();
        let mut errors = Vec::new();
        check_workflows_public_safe(&root, &mut errors);
        assert_eq!(errors.len(), 1, "{errors:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pull_request_workflow_cannot_use_the_runner_fleet() {
        let root = scratch("pr");
        fs::write(
            root.join(".github/workflows/ci.yml"),
            "on:\n  pull_request:\njobs:\n  t:\n    runs-on: [self-hosted, Linux, X64, pueo-linux]\n    container: ubuntu:22.04\n",
        )
        .unwrap();
        let mut errors = Vec::new();
        check_workflows_public_safe(&root, &mut errors);
        assert_eq!(errors.len(), 1, "{errors:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn hosted_workflows_stay_free_of_the_runner_fleet() {
        let root = scratch("hosted");
        fs::write(
            root.join(".github/workflows/ci.yml"),
            "on:\n  pull_request:\njobs:\n  t:\n    runs-on: ubuntu-latest\n",
        )
        .unwrap();
        let mut errors = Vec::new();
        check_workflows_public_safe(&root, &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn installer_msrv_matches_workspace_rust_version() {
        let root = scratch("msrv");
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace.package]\nrust-version = \"1.88\"\n",
        )
        .unwrap();
        fs::write(
            root.join("scripts/install.sh"),
            "echo \"Install Rust (>= 1.88)\"\n",
        )
        .unwrap();
        fs::write(
            root.join("scripts/install.ps1"),
            "throw \"Install Rust (>= 1.85)\"\n",
        )
        .unwrap();
        let mut errors = Vec::new();
        check_installer_msrv(&root, &mut errors);
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("install.ps1"));

        fs::write(
            root.join("scripts/install.ps1"),
            "throw \"Install Rust (>= 1.88)\"\n",
        )
        .unwrap();
        errors.clear();
        check_installer_msrv(&root, &mut errors);
        assert!(errors.is_empty(), "{errors:?}");
        fs::remove_dir_all(root).unwrap();
    }
}
