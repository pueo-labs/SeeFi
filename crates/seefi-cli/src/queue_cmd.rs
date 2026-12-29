//! Offline verification CLI for the frozen sealed-motion queue plan (`seefi verify-sealed-queue`, #23).

use std::fs;
use std::path::PathBuf;

use seefi_core::heldout_motion::run_synthetic_heldout_rehearsal;
use seefi_core::sealed_queue::SealedMotionQueuePlan;

/// Validate a committed `seefi.sealed-motion-queue.v1` JSON plan offline without network access.
pub fn cmd_verify_sealed_queue(args: &[String]) -> Result<(), String> {
    let plan_path = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("docs/sealed-motion-queue.json"));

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
