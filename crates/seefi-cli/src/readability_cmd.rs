//! CLI subcommand for Issue #3 matched-fact modality parity and counterbalanced study scoring.

use std::fs;
use std::path::PathBuf;

use seefi_core::readability_study::{
    score_readability_study_json, verify_canonical_modality_parity,
};

/// Run `seefi readability-study [--score <RESPONSES_JSON>]`.
pub fn cmd_readability_study(args: &[String]) -> Result<(), String> {
    if let Some(pos) = args.iter().position(|a| a == "--score") {
        let path = args
            .get(pos + 1)
            .map(PathBuf::from)
            .ok_or_else(|| "missing path after --score <RESPONSES_JSON>".to_owned())?;
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        let report = score_readability_study_json(&text).map_err(|e| e.to_string())?;
        print!("{}", report.format_text());
        return Ok(());
    }

    let report = verify_canonical_modality_parity().map_err(|e| e.to_string())?;
    print!("{}", report.format_text());
    if !report.all_checks_passed {
        return Err("canonical modality parity check failed".to_owned());
    }
    Ok(())
}
