//! Print NewLevel expansion targets by level/category.

use log::info;
use serde::Serialize;
use std::{collections::BTreeMap, env, fs};

mod new_level_common;
mod utils;

#[derive(Debug, Serialize)]
struct CategoryTarget {
    level: String,
    category_id: u32,
    category_name: String,
    target_questions: usize,
}

#[derive(Debug, Serialize)]
struct LevelTarget {
    level: String,
    category_count: usize,
    target_per_category: usize,
    target_questions: usize,
}

#[derive(Debug, Serialize)]
struct PlanReport {
    profile: String,
    total_questions: usize,
    by_level: Vec<LevelTarget>,
    categories: Vec<CategoryTarget>,
    notes: Vec<String>,
}

fn main() {
    utils::init_logger();

    let profile = env::var("NEW_LEVEL_TARGET_PROFILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "balanced_10x".to_string());
    let override_target = env::var("NEW_LEVEL_PER_CATEGORY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok());

    let mut categories = Vec::new();
    let mut level_totals = BTreeMap::<String, (usize, usize)>::new();

    for &(level, cats) in new_level_common::STANDARD_CATS {
        let target = new_level_common::target_per_category(level, Some(&profile), override_target);
        level_totals.insert(level.to_string(), (cats.len(), target));
        for &(category_id, category_name) in cats {
            categories.push(CategoryTarget {
                level: level.to_string(),
                category_id,
                category_name: category_name.to_string(),
                target_questions: target,
            });
        }
    }

    let by_level = level_totals
        .into_iter()
        .map(
            |(level, (category_count, target_per_category))| LevelTarget {
                level,
                category_count,
                target_per_category,
                target_questions: category_count * target_per_category,
            },
        )
        .collect::<Vec<_>>();
    let total_questions = by_level.iter().map(|row| row.target_questions).sum();
    let report = PlanReport {
        profile: profile.clone(),
        total_questions,
        by_level,
        categories,
        notes: vec![
            "balanced_10x targets roughly ten times the current 860-question set".to_string(),
            "N1/N2 receive more rows per category; N4/N5 are capped lower to reduce repetition risk".to_string(),
            "Run validate_new_level_uniqueness before import_new_level_dataset -- --execute".to_string(),
        ],
    };

    fs::create_dir_all("reports").expect("create reports");
    fs::write(
        "reports/new_level_expansion_plan.json",
        serde_json::to_string_pretty(&report).expect("serialize report"),
    )
    .expect("write report");

    info!("profile: {}", profile);
    info!("total_questions: {}", report.total_questions);
    for row in &report.by_level {
        info!(
            "{}: categories={}, target_per_category={}, total={}",
            row.level, row.category_count, row.target_per_category, row.target_questions
        );
    }
    info!("output: reports/new_level_expansion_plan.json");
}
