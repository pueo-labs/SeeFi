//! CLI subcommands for Issue #45 offline waterfall change/onset localization queries.

use std::path::PathBuf;

use seefi_core::case_file::Case;
use seefi_core::change_query::{ChangeQueryConfig, ChangeQueryReport, verify_change_query_suite};
use seefi_core::replay::read_paired_replay;

/// Run `seefi ask-changes [--case-001] [--replay <META_JSON>] [--until-ms <MS>] [--threshold-db <DB>] [--delta-db <DB>] [--json]`.
pub fn cmd_ask_changes(args: &[String]) -> Result<(), String> {
    let mut replay_path: Option<PathBuf> = None;
    let mut use_case_001 = false;
    let mut emit_json = false;
    let mut config = ChangeQueryConfig::default();

    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--case-001" => {
                use_case_001 = true;
                i += 1;
            }
            "--replay" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing <META_JSON> path after --replay".to_owned())?;
                replay_path = Some(PathBuf::from(raw));
                i += 2;
            }
            "--until-ms" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing millisecond value after --until-ms".to_owned())?;
                let ms: u64 = raw
                    .parse()
                    .map_err(|_| format!("invalid --until-ms value '{raw}'"))?;
                config.until_ms = Some(ms);
                i += 2;
            }
            "--threshold-db" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing dB value after --threshold-db".to_owned())?;
                let db: f32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --threshold-db value '{raw}'"))?;
                if !db.is_finite() {
                    return Err("--threshold-db must be a finite number".to_owned());
                }
                config.activity_threshold_db = db;
                i += 2;
            }
            "--delta-db" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing dB value after --delta-db".to_owned())?;
                let db: f32 = raw
                    .parse()
                    .map_err(|_| format!("invalid --delta-db value '{raw}'"))?;
                if !db.is_finite() || db <= 0.0 {
                    return Err("--delta-db must be a finite positive number".to_owned());
                }
                config.delta_db = db;
                i += 2;
            }
            "--json" => {
                emit_json = true;
                i += 1;
            }
            other => {
                return Err(format!("unknown flag '{other}' for ask-changes"));
            }
        }
    }

    if use_case_001 && replay_path.is_some() {
        return Err("cannot combine --case-001 with --replay".to_owned());
    }

    let timeline = if let Some(path) = replay_path {
        read_paired_replay(&path).map_err(|e| e.to_string())?
    } else {
        Case::open().map_err(|e| e.to_string())?.1
    };

    let report = ChangeQueryReport::query(&timeline, &config);
    if emit_json {
        println!("{}", report.to_json());
    } else {
        print!("{}", report.format_text());
    }
    Ok(())
}

/// Run `seefi verify-change-query` to exercise Movie Night, two-burst/gap, and planted negative controls.
pub fn cmd_verify_change_query(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err(format!(
            "verify-change-query takes no arguments (unexpected '{}')",
            args[0]
        ));
    }
    let suite = verify_change_query_suite().map_err(|e| e.to_string())?;
    print!("{}", suite.format_text());
    if !suite.all_passed {
        return Err("one or more waterfall change query verification gates failed".to_owned());
    }
    Ok(())
}
