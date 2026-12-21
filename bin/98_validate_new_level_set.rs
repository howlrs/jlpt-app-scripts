//! Validate generated NewLevel raw files under output/new_level/questions.

use log::{error, info};
use serde::Serialize;
use std::{collections::BTreeMap, fs, path::PathBuf};

mod new_level_common;
mod quality_contracts;
mod utils;

#[derive(Debug, Serialize)]
struct FileReport {
    level: String,
    file: String,
    question_count: usize,
    errors: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ValidationReport {
    generated_at: String,
    files: usize,
    total_questions: usize,
    error_files: usize,
    error_count: usize,
    by_level: BTreeMap<String, usize>,
    reports: Vec<FileReport>,
}

fn main() {
    utils::init_logger();

    let target_profile = std::env::var("NEW_LEVEL_TARGET_PROFILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    let target_override = std::env::var("NEW_LEVEL_PER_CATEGORY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok());
    let root = PathBuf::from("output").join("new_level").join("questions");
    let mut reports = Vec::new();
    let mut total_questions = 0usize;
    let mut by_level = BTreeMap::new();

    for level in utils::LEVELS {
        let level_dir = root.join(level);
        let Ok(entries) = fs::read_dir(&level_dir) else {
            reports.push(FileReport {
                level: level.to_string(),
                file: level_dir.display().to_string(),
                question_count: 0,
                errors: vec!["level directory missing".to_string()],
            });
            continue;
        };

        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            let file = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let mut errors = Vec::new();
            let questions = match fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    serde_json::from_str::<Vec<utils::Question>>(&text).map_err(|e| e.to_string())
                }) {
                Ok(rows) => rows,
                Err(e) => {
                    reports.push(FileReport {
                        level: level.to_string(),
                        file,
                        question_count: 0,
                        errors: vec![format!("parse failed: {}", e)],
                    });
                    continue;
                }
            };

            let expected_count = new_level_common::target_per_category(
                level,
                target_profile.as_deref(),
                target_override,
            );
            if questions.len() != expected_count {
                errors.push(format!(
                    "question_count={} expected={}",
                    questions.len(),
                    expected_count
                ));
            }

            for (q_idx, question) in questions.iter().enumerate() {
                if question.level_name.to_lowercase() != *level {
                    errors.push(format!(
                        "q{} level_name='{}' expected='{}'",
                        q_idx, question.level_name, level
                    ));
                }
                match question.category_id.as_deref() {
                    None => errors.push(format!("q{} missing category_id", q_idx)),
                    Some(id) => {
                        let known = id
                            .parse::<u32>()
                            .ok()
                            .and_then(|id| new_level_common::category_name(level, id));
                        if known.is_none() {
                            errors.push(format!(
                                "q{} category.unknown_id (level={}, category_id='{}')",
                                q_idx, level, id
                            ));
                        }
                    }
                }
                if question.category_name.trim().is_empty() {
                    errors.push(format!("q{} missing category_name", q_idx));
                }
                if question.sub_questions.is_empty() {
                    errors.push(format!("q{} no sub_questions", q_idx));
                }
                for (s_idx, sub) in question.sub_questions.iter().enumerate() {
                    if sub.select_answer.len() != 4 {
                        errors.push(format!(
                            "q{} sub{} select_answer_count={} expected=4",
                            q_idx,
                            s_idx,
                            sub.select_answer.len()
                        ));
                    }
                    if !["1", "2", "3", "4"].contains(&sub.answer.as_str()) {
                        errors.push(format!(
                            "q{} sub{} invalid answer='{}'",
                            q_idx, s_idx, sub.answer
                        ));
                    }
                    if !sub.select_answer.iter().any(|sa| sa.key == sub.answer) {
                        errors.push(format!("q{} sub{} answer key not in options", q_idx, s_idx));
                    }
                    if sub
                        .select_answer
                        .iter()
                        .any(|sa| sa.value.trim().is_empty())
                    {
                        errors.push(format!("q{} sub{} empty option", q_idx, s_idx));
                    }
                }
                for reason in quality_contracts::validate_quality_contracts(question) {
                    errors.push(format!("q{} {}", q_idx, reason));
                }
            }

            total_questions += questions.len();
            *by_level.entry(level.to_string()).or_insert(0) += questions.len();
            reports.push(FileReport {
                level: level.to_string(),
                file,
                question_count: questions.len(),
                errors,
            });
        }
    }

    let error_files = reports.iter().filter(|r| !r.errors.is_empty()).count();
    let error_count = reports.iter().map(|r| r.errors.len()).sum();
    let report = ValidationReport {
        generated_at: chrono::Utc::now().to_rfc3339(),
        files: reports.len(),
        total_questions,
        error_files,
        error_count,
        by_level,
        reports,
    };

    if let Err(e) = fs::create_dir_all("reports")
        .map_err(|e| e.to_string())
        .and_then(|_| serde_json::to_string_pretty(&report).map_err(|e| e.to_string()))
        .and_then(|json| {
            fs::write("reports/new_level_validation.json", json).map_err(|e| e.to_string())
        })
    {
        error!("write report failed: {}", e);
        std::process::exit(1);
    }

    info!("files: {}", report.files);
    info!("total_questions: {}", report.total_questions);
    info!("error_files: {}", report.error_files);
    info!("error_count: {}", report.error_count);
    info!("output: reports/new_level_validation.json");
    // The pre-import gate: a nonzero exit is what stops a chained import.
    if report.error_count > 0 {
        error!("{} validation errors", report.error_count);
        std::process::exit(1);
    }
}
