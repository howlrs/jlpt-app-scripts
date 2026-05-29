//! Remove invalid questions from output/new_level/questions files.
//!
//! Invalid rows are saved to reports/new_level_pruned_rejected.json.

use log::{error, info};
use serde::Serialize;
use std::{fs, path::PathBuf};

mod quality_contracts;
mod utils;

#[derive(Debug, Serialize)]
struct RejectedQuestion {
    level: String,
    file: String,
    question_index: usize,
    reasons: Vec<String>,
    question: utils::Question,
}

#[derive(Debug, Serialize)]
struct PruneReport {
    generated_at: String,
    files_seen: usize,
    kept: usize,
    rejected: usize,
    rejected_questions: Vec<RejectedQuestion>,
}

fn main() {
    utils::init_logger();

    let root = PathBuf::from("output").join("new_level").join("questions");
    let mut rejected_questions = Vec::new();
    let mut files_seen = 0usize;
    let mut kept_total = 0usize;

    for level in utils::LEVELS {
        let level_dir = root.join(level);
        let Ok(entries) = fs::read_dir(&level_dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            files_seen += 1;
            let file = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let questions = match fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| serde_json::from_str::<Vec<utils::Question>>(&text).map_err(|e| e.to_string()))
            {
                Ok(rows) => rows,
                Err(e) => {
                    error!("{} parse failed: {}", path.display(), e);
                    continue;
                }
            };

            let mut kept = Vec::new();
            for (idx, question) in questions.into_iter().enumerate() {
                let reasons = row_errors(level, &question);
                if reasons.is_empty() {
                    kept.push(question);
                } else {
                    rejected_questions.push(RejectedQuestion {
                        level: level.to_string(),
                        file: file.clone(),
                        question_index: idx,
                        reasons,
                        question,
                    });
                }
            }

            kept_total += kept.len();
            if let Ok(json) = serde_json::to_string_pretty(&kept) {
                if let Err(e) = fs::write(&path, json) {
                    error!("write {} failed: {}", path.display(), e);
                }
            }
        }
    }

    let report = PruneReport {
        generated_at: chrono::Utc::now().to_rfc3339(),
        files_seen,
        kept: kept_total,
        rejected: rejected_questions.len(),
        rejected_questions,
    };

    if let Err(e) = fs::create_dir_all("reports")
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::to_string_pretty(&report).map_err(|e| e.to_string()))
        .and_then(|json| fs::write("reports/new_level_pruned_rejected.json", json).map_err(|e| e.to_string()))
    {
        error!("write report failed: {}", e);
        return;
    }

    info!("files_seen: {}", report.files_seen);
    info!("kept: {}", report.kept);
    info!("rejected: {}", report.rejected);
    info!("output: reports/new_level_pruned_rejected.json");
}

fn row_errors(level: &str, question: &utils::Question) -> Vec<String> {
    let mut errors = Vec::new();
    if question.level_name.to_lowercase() != level {
        errors.push(format!(
            "level_name='{}' expected='{}'",
            question.level_name, level
        ));
    }
    if question.category_id.is_none() {
        errors.push("missing category_id".to_string());
    }
    if question.category_name.trim().is_empty() {
        errors.push("missing category_name".to_string());
    }
    if question.sub_questions.is_empty() {
        errors.push("no sub_questions".to_string());
    }
    for (s_idx, sub) in question.sub_questions.iter().enumerate() {
        if sub.select_answer.len() != 4 {
            errors.push(format!(
                "sub{} select_answer_count={} expected=4",
                s_idx,
                sub.select_answer.len()
            ));
        }
        if !["1", "2", "3", "4"].contains(&sub.answer.as_str()) {
            errors.push(format!("sub{} invalid answer='{}'", s_idx, sub.answer));
        }
        if !sub.select_answer.iter().any(|sa| sa.key == sub.answer) {
            errors.push(format!("sub{} answer key not in options", s_idx));
        }
        if sub.select_answer.iter().any(|sa| sa.value.trim().is_empty()) {
            errors.push(format!("sub{} empty option", s_idx));
        }
    }
    errors.extend(quality_contracts::validate_quality_contracts(question));
    errors
}
