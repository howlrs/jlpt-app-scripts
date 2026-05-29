//! Import validated NewLevel questions into Firestore as an additive dataset.
//!
//! Dry-run by default. Use `--execute` to write.

use log::{error, info, warn};
use serde::Serialize;
use std::{collections::BTreeMap, env, fs, path::PathBuf};

mod quality_contracts;
mod utils;

use utils::DBInsertTrait;

#[derive(Debug, Serialize)]
struct ImportReport {
    dataset: String,
    execute: bool,
    total_questions: usize,
    planned: usize,
    inserted: usize,
    failed: usize,
    by_level: BTreeMap<String, usize>,
    errors: Vec<String>,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let execute = env::args().any(|arg| arg == "--execute");
    let dataset = env::var("NEW_LEVEL_DATASET")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "new_level_20260529".to_string());

    let mut report = ImportReport {
        dataset: dataset.clone(),
        execute,
        total_questions: 0,
        planned: 0,
        inserted: 0,
        failed: 0,
        by_level: BTreeMap::new(),
        errors: Vec::new(),
    };

    let mut questions = Vec::new();
    for level in utils::LEVELS {
        match read_level_questions(level, &dataset) {
            Ok(mut rows) => {
                report.total_questions += rows.len();
                report.by_level.insert(level.to_string(), rows.len());
                questions.append(&mut rows);
            }
            Err(e) => report.errors.push(e),
        }
    }

    if !report.errors.is_empty() {
        for error in &report.errors {
            error!("{}", error);
        }
        write_report(&report);
        return;
    }

    info!(
        "dataset={}, execute={}, questions={}",
        dataset, execute, report.total_questions
    );
    report.planned = report.total_questions;

    if !execute {
        for question in questions.iter().take(5) {
            info!("[dry-run] insert {} dataset={}", question.id(), dataset);
        }
        write_report(&report);
        info!("dry-run complete. Re-run with --execute to write Firestore.");
        return;
    }

    let failed = utils::to_database(true, "questions", questions).await;
    report.failed = failed.len();
    report.inserted = report.total_questions.saturating_sub(report.failed);

    if !failed.is_empty() {
        warn!("{} rows failed. See output/new_level/import_failed.json", failed.len());
        if let Ok(json) = serde_json::to_string_pretty(&failed) {
            let _ = fs::create_dir_all("output/new_level");
            let _ = fs::write("output/new_level/import_failed.json", json);
        }
    }

    write_report(&report);
    info!("done");
}

fn read_level_questions(level: &str, dataset: &str) -> Result<Vec<utils::Question>, String> {
    let level_dir = PathBuf::from("output")
        .join("new_level")
        .join("questions")
        .join(level);
    let entries = fs::read_dir(&level_dir)
        .map_err(|e| format!("read {} failed: {}", level_dir.display(), e))?;

    let mut files = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("json"))
        .collect::<Vec<_>>();
    files.sort();

    let mut out = Vec::new();
    for path in files {
        let file_stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("read {} failed: {}", path.display(), e))?;
        let mut questions = serde_json::from_str::<Vec<utils::Question>>(&text)
            .map_err(|e| format!("parse {} failed: {}", path.display(), e))?;

        for (idx, question) in questions.iter_mut().enumerate() {
            let errors = quality_contracts::validate_quality_contracts(question);
            if !errors.is_empty() {
                return Err(format!(
                    "{} q{} failed quality contracts: {}",
                    path.display(),
                    idx,
                    errors.join(", ")
                ));
            }

            question.level_id = level_id(level)?;
            question.level_name = level.to_string();
            question.dataset = Some(dataset.to_string());
            question.quality_status = Some("approved".to_string());
            if question.id.is_none() {
                question.id = Some(format!(
                    "{}__{}__{}__q{:02}",
                    sanitize_id(dataset),
                    level,
                    sanitize_id(&file_stem),
                    idx + 1
                ));
            }
        }

        out.extend(questions);
    }

    Ok(out)
}

fn level_id(level: &str) -> Result<u32, String> {
    level
        .strip_prefix('n')
        .ok_or_else(|| format!("invalid level '{}'", level))
        .and_then(|s| {
            s.parse::<u32>()
                .map_err(|e| format!("invalid level '{}': {}", level, e))
        })
}

fn sanitize_id(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn write_report(report: &ImportReport) {
    let _ = fs::create_dir_all("reports");
    match serde_json::to_string_pretty(report)
        .map_err(|e| e.to_string())
        .and_then(|json| {
            fs::write("reports/new_level_import.json", json).map_err(|e| e.to_string())
        })
    {
        Ok(_) => info!("output: reports/new_level_import.json"),
        Err(e) => error!("write report failed: {}", e),
    }
}
