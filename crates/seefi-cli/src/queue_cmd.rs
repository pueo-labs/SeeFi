//! Offline verification and batch scoring CLI for the frozen sealed-motion queue (#23)
//! and Nexmon `.pcap` Brescia Section 5 rehearsal (#7).

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;

use seefi_core::heldout_motion::run_synthetic_heldout_rehearsal;
use seefi_core::provenance::SourceKind;
use seefi_core::sealed_queue::SealedMotionQueuePlan;
use seefi_core::sealed_queue_batch::{
    BatchEvidenceConfig, MAX_BATCH_RECORDING_BYTES, SealedBatchManifest,
    run_sealed_queue_rehearsal, score_sealed_batch_npz,
};

/// Validate a committed `seefi.sealed-motion-queue.v1` JSON plan offline without network access.
///
/// With `--rehearsal`, also executes the 8-gate offline synthetic batch rehearsal and planted
/// negative-control suite without opening any real unseen recording.
pub fn cmd_verify_sealed_queue(args: &[String]) -> Result<(), String> {
    let mut plan_path: Option<PathBuf> = None;
    let mut run_rehearsal = false;
    for arg in args {
        if arg == "--rehearsal" {
            run_rehearsal = true;
        } else if arg.starts_with("--") {
            return Err(format!("unknown flag '{arg}' for verify-sealed-queue"));
        } else if plan_path.is_none() {
            plan_path = Some(PathBuf::from(arg));
        } else {
            return Err(format!("unexpected extra argument '{arg}'"));
        }
    }
    let plan_path = plan_path.unwrap_or_else(|| PathBuf::from("docs/sealed-motion-queue.json"));

    let text = fs::read_to_string(&plan_path)
        .map_err(|e| format!("failed to read queue plan {}: {e}", plan_path.display()))?;
    let plan = SealedMotionQueuePlan::parse_json(&text).map_err(|e| e.to_string())?;
    let ready = plan.ready_count();
    let go_label = if ready > 0 { "GO" } else { "NO-GO" };

    println!(
        "PASS: sealed motion queue plan verified (issue=#{}, status={}, ready={}/{}, decision={go_label}, unseen_opened={}, plan_sha256={})",
        plan.issue,
        plan.status,
        ready,
        plan.datasets.len(),
        plan.unseen_files_opened,
        &plan.plan_sha256[..16],
    );
    println!(
        "Rule: detector={} motion>={:.0}% empty<={:.0}% brescia_retained={}",
        plan.scoring_rule.detector_id,
        plan.scoring_rule.min_motion_alarm_share * 100.0,
        plan.scoring_rule.max_empty_alarm_share * 100.0,
        plan.scoring_rule.brescia_rule_retained,
    );
    for ds in &plan.datasets {
        println!(
            "  {}. {:<38} reader={:<28} license={:<28} gate={}",
            ds.order,
            ds.id,
            ds.reader_status.as_str(),
            ds.license_status.as_str(),
            ds.gate.as_str(),
        );
    }

    if run_rehearsal {
        let report = run_sealed_queue_rehearsal(&text).map_err(|e| e.to_string())?;
        println!(
            "PASS: sealed queue synthetic rehearsal verified ({}/{} gates passed)",
            report.gates_passed, report.gates_total
        );
        for note in &report.gate_notes {
            println!("  [ok] {note}");
        }
        print!("{}", report.pass_receipt.format_tabular());
    }
    Ok(())
}

/// Score a checksum-pinned unseen-recording `.npz` batch manifest against a frozen queue plan.
///
/// Usage:
/// `seefi score-sealed-queue <PLAN_JSON> --manifest <BATCH_JSON> --data-dir <DIR> [--json] [--out <RECEIPT_JSON>] [--rehearsal]`
pub fn cmd_score_sealed_queue(args: &[String]) -> Result<(), String> {
    let mut plan_path: Option<PathBuf> = None;
    let mut manifest_path: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut out_path: Option<PathBuf> = None;
    let mut emit_json = false;
    let mut is_rehearsal = false;

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--manifest" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing <BATCH_JSON> after --manifest".to_owned())?;
                manifest_path = Some(PathBuf::from(raw));
                i += 2;
            }
            "--data-dir" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing <DIR> after --data-dir".to_owned())?;
                data_dir = Some(PathBuf::from(raw));
                i += 2;
            }
            "--out" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing <RECEIPT_JSON> after --out".to_owned())?;
                out_path = Some(PathBuf::from(raw));
                i += 2;
            }
            "--json" => {
                emit_json = true;
                i += 1;
            }
            "--rehearsal" => {
                is_rehearsal = true;
                i += 1;
            }
            other if other.starts_with("--") => {
                return Err(format!("unknown flag '{other}' for score-sealed-queue"));
            }
            pos => {
                if plan_path.is_none() {
                    plan_path = Some(PathBuf::from(pos));
                    i += 1;
                } else {
                    return Err(format!("unexpected positional argument '{pos}'"));
                }
            }
        }
    }

    let plan_path = plan_path.ok_or_else(|| "missing <PLAN_JSON> path".to_owned())?;
    let manifest_path =
        manifest_path.ok_or_else(|| "missing --manifest <BATCH_JSON>".to_owned())?;
    let data_dir = data_dir.ok_or_else(|| "missing --data-dir <DIR>".to_owned())?;

    let plan_text = fs::read_to_string(&plan_path)
        .map_err(|e| format!("failed to read queue plan {}: {e}", plan_path.display()))?;
    let plan = SealedMotionQueuePlan::parse_json(&plan_text).map_err(|e| e.to_string())?;

    let manifest_text = fs::read_to_string(&manifest_path).map_err(|e| {
        format!(
            "failed to read batch manifest {}: {e}",
            manifest_path.display()
        )
    })?;
    let manifest =
        SealedBatchManifest::parse_json(&manifest_text, &plan).map_err(|e| e.to_string())?;

    let mut owned_bytes: Vec<Vec<u8>> = Vec::with_capacity(manifest.entries.len());
    for entry in &manifest.entries {
        let file_path = data_dir.join(&entry.path);
        let meta = fs::metadata(&file_path)
            .map_err(|e| format!("failed to stat {}: {e}", file_path.display()))?;
        if meta.len() > MAX_BATCH_RECORDING_BYTES as u64 {
            return Err(format!(
                "recording '{}' exceeds {} byte cap",
                entry.path, MAX_BATCH_RECORDING_BYTES
            ));
        }
        let raw = fs::read(&file_path)
            .map_err(|e| format!("failed to read {}: {e}", file_path.display()))?;
        owned_bytes.push(raw);
    }
    let slices: Vec<&[u8]> = owned_bytes.iter().map(Vec::as_slice).collect();
    let source = if is_rehearsal {
        SourceKind::Synthetic
    } else {
        SourceKind::Replay
    };

    let receipt = score_sealed_batch_npz(
        &plan,
        &manifest,
        &slices,
        BatchEvidenceConfig::default(),
        source,
        is_rehearsal,
    )
    .map_err(|e| e.to_string())?;

    if let Some(out_file) = out_path {
        if let Some(parent) = out_file.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&out_file)
            .map_err(|e| {
                format!(
                    "refusing to overwrite or open receipt {}: {e}",
                    out_file.display()
                )
            })?;
        f.write_all(receipt.to_json().as_bytes())
            .map_err(|e| format!("failed to write receipt {}: {e}", out_file.display()))?;
    }

    if emit_json {
        println!("{}", receipt.to_json());
    } else {
        print!("{}", receipt.format_tabular());
    }
    Ok(())
}

/// Run the offline pure-Rust Nexmon `.pcap` reader and Brescia/Monash Section 5 synthetic rehearsal (#7).
pub fn cmd_verify_nexmon_pcap(args: &[String]) -> Result<(), String> {
    let plan_path = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/sealed-motion-queue.json"));

    let text = fs::read_to_string(&plan_path)
        .map_err(|e| format!("failed to read queue plan {}: {e}", plan_path.display()))?;
    let plan = SealedMotionQueuePlan::parse_json(&text).map_err(|e| e.to_string())?;
    let report = run_synthetic_heldout_rehearsal(&plan).map_err(|e| e.to_string())?;
    println!(
        "PASS: Nexmon .pcap reader and Brescia Section 5 synthetic rehearsal verified (negative_controls=4/4)"
    );
    print!("{}", report.format_table());
    Ok(())
}
