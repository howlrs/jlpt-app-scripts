//! Validate exact, structural, and near-duplicate risk in output/new_level/questions.
//!
//! Exact and structural duplicates are errors. Near duplicates are warnings by
//! default; set STRICT_NEAR_DUP=1 to fail on them as well.
//!
//! The exact/structural/near_similarity checks compare rows of one category and
//! include the instruction in the comparison. The `duplicate.*` checks compare
//! what the learner reads (passage, or stem when there is no passage) across all
//! categories of a level; see `content_similarity`.

use log::{error, info};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    path::Path,
};
use unicode_normalization::UnicodeNormalization;

mod content_similarity;
mod new_level_common;
mod quality_contracts;
mod utils;

#[derive(Debug, Clone)]
struct Row {
    locator: String,
    level: String,
    level_id: u32,
    category_id: String,
    question: utils::Question,
}

#[derive(Debug, Serialize)]
struct DuplicateIssue {
    issue_type: String,
    severity: String,
    key: String,
    similarity: Option<f64>,
    rows: Vec<String>,
}

#[derive(Debug, Serialize)]
struct CountIssue {
    level: String,
    category_id: u32,
    category_name: String,
    actual: usize,
    target: usize,
}

#[derive(Debug, Serialize)]
struct UniquenessReport {
    generated_at: String,
    profile: String,
    strict_near_dup: bool,
    total_questions: usize,
    error_count: usize,
    warning_count: usize,
    exact_duplicate_groups: usize,
    structural_duplicate_groups: usize,
    near_duplicate_pairs: usize,
    /// Rows whose content repeats an earlier row of the same level, in any category.
    content_duplicates: usize,
    by_level: BTreeMap<String, usize>,
    count_issues: Vec<CountIssue>,
    issues: Vec<DuplicateIssue>,
}

fn main() {
    utils::init_logger();

    let profile = env::var("NEW_LEVEL_TARGET_PROFILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "base".to_string());
    let override_target = env::var("NEW_LEVEL_PER_CATEGORY")
        .ok()
        .and_then(|v| v.parse::<usize>().ok());
    let strict_near_dup = env::var("STRICT_NEAR_DUP")
        .ok()
        .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "TRUE" | "yes"));
    let near_limit = env::var("NEAR_DUP_REPORT_LIMIT")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(500);

    let rows = match read_rows(Path::new("output/new_level/questions")) {
        Ok(rows) => rows,
        Err(e) => {
            error!("{}", e);
            std::process::exit(1);
        }
    };

    let mut by_level = BTreeMap::new();
    let mut by_category = HashMap::<(String, String), Vec<usize>>::new();
    for (idx, row) in rows.iter().enumerate() {
        *by_level.entry(row.level.clone()).or_insert(0) += 1;
        by_category
            .entry((row.level.clone(), row.category_id.clone()))
            .or_default()
            .push(idx);
    }

    let count_issues = count_issues(&by_category, &profile, override_target);
    let mut issues = Vec::new();
    issues.extend(exact_duplicate_issues(&rows));
    issues.extend(structural_duplicate_issues(&rows));
    issues.extend(near_duplicate_issues(
        &rows,
        &by_category,
        near_limit,
        strict_near_dup,
    ));

    issues.extend(content_identity_issues(&rows, near_limit, strict_near_dup));

    let exact_duplicate_groups = issues
        .iter()
        .filter(|issue| issue.issue_type == "exact_content_signature")
        .count();
    let structural_duplicate_groups = issues
        .iter()
        .filter(|issue| issue.issue_type == "structural_signature")
        .count();
    let near_duplicate_pairs = issues
        .iter()
        .filter(|issue| issue.issue_type == "near_similarity")
        .count();
    let content_duplicates = issues
        .iter()
        .filter(|issue| issue.issue_type.starts_with("duplicate."))
        .count();
    let error_count = issues
        .iter()
        .filter(|issue| issue.severity == "error")
        .count();
    let warning_count = issues
        .iter()
        .filter(|issue| issue.severity == "warning")
        .count()
        + count_issues.len();

    let report = UniquenessReport {
        generated_at: chrono::Utc::now().to_rfc3339(),
        profile,
        strict_near_dup,
        total_questions: rows.len(),
        error_count,
        warning_count,
        exact_duplicate_groups,
        structural_duplicate_groups,
        near_duplicate_pairs,
        content_duplicates,
        by_level,
        count_issues,
        issues,
    };

    fs::create_dir_all("reports").expect("create reports");
    fs::write(
        "reports/new_level_uniqueness.json",
        serde_json::to_string_pretty(&report).expect("serialize report"),
    )
    .expect("write report");

    info!("total_questions: {}", report.total_questions);
    info!("error_count: {}", report.error_count);
    info!("warning_count: {}", report.warning_count);
    info!("exact_duplicate_groups: {}", report.exact_duplicate_groups);
    info!(
        "structural_duplicate_groups: {}",
        report.structural_duplicate_groups
    );
    info!("near_duplicate_pairs: {}", report.near_duplicate_pairs);
    info!("content_duplicates: {}", report.content_duplicates);
    info!("output: reports/new_level_uniqueness.json");

    if report.error_count > 0 {
        std::process::exit(1);
    }
}

fn read_rows(root: &Path) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    for level in utils::LEVELS {
        let level_dir = root.join(level);
        let entries = fs::read_dir(&level_dir)
            .map_err(|e| format!("read {} failed: {}", level_dir.display(), e))?;
        let level_id = new_level_common::level_id(level)
            .ok_or_else(|| format!("invalid level '{}'", level))?;
        let mut files = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("json"))
            .collect::<Vec<_>>();
        files.sort();

        for path in files {
            let file = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("read {} failed: {}", path.display(), e))?;
            let questions = serde_json::from_str::<Vec<utils::Question>>(&text)
                .map_err(|e| format!("parse {} failed: {}", path.display(), e))?;

            for (idx, mut question) in questions.into_iter().enumerate() {
                if question.level_id == 0 {
                    question.level_id = level_id;
                }
                if question.level_name.trim().is_empty() {
                    question.level_name = level.to_string();
                }
                for reason in quality_contracts::validate_quality_contracts(&question) {
                    return Err(format!(
                        "{} q{} failed quality contract: {}",
                        file, idx, reason
                    ));
                }
                let category_id = question.category_id.clone().unwrap_or_default();
                rows.push(Row {
                    locator: format!("{}/{}#q{}", level, file, idx + 1),
                    level: level.to_string(),
                    level_id,
                    category_id,
                    question,
                });
            }
        }
    }

    Ok(rows)
}

fn count_issues(
    by_category: &HashMap<(String, String), Vec<usize>>,
    profile: &str,
    override_target: Option<usize>,
) -> Vec<CountIssue> {
    let mut issues = Vec::new();
    for &(level, cats) in new_level_common::STANDARD_CATS {
        let target = new_level_common::target_per_category(level, Some(profile), override_target);
        for &(category_id, category_name) in cats {
            let actual = by_category
                .get(&(level.to_string(), category_id.to_string()))
                .map(|rows| rows.len())
                .unwrap_or(0);
            if actual != target {
                issues.push(CountIssue {
                    level: level.to_string(),
                    category_id,
                    category_name: category_name.to_string(),
                    actual,
                    target,
                });
            }
        }
    }
    issues
}

fn exact_duplicate_issues(rows: &[Row]) -> Vec<DuplicateIssue> {
    let mut groups = HashMap::<String, Vec<String>>::new();
    for row in rows {
        for sub in &row.question.sub_questions {
            let key = exact_signature(row, sub);
            groups.entry(key).or_default().push(row.locator.clone());
        }
    }

    groups
        .into_iter()
        .filter(|(_, locators)| locators.len() > 1)
        .map(|(key, rows)| DuplicateIssue {
            issue_type: "exact_content_signature".to_string(),
            severity: "error".to_string(),
            key,
            similarity: None,
            rows,
        })
        .collect()
}

fn exact_signature(row: &Row, sub: &utils::SubQuestion) -> String {
    let mut options = sub
        .select_answer
        .iter()
        .map(|sa| {
            format!(
                "{}={}",
                normalize_compact(&sa.key),
                normalize_compact(&sa.value)
            )
        })
        .collect::<Vec<_>>();
    options.sort();
    format!(
        "L{}|C{}|P{}|R{}|S{}|O{}|A{}",
        row.level_id,
        row.category_id,
        normalize_compact(&row.question.sentence),
        normalize_compact(row.question.prerequisites.as_deref().unwrap_or("")),
        normalize_compact(sub.sentence.as_deref().unwrap_or("")),
        options.join(","),
        normalize_compact(&sub.answer)
    )
}

fn structural_duplicate_issues(rows: &[Row]) -> Vec<DuplicateIssue> {
    let mut groups = HashMap::<String, Vec<String>>::new();
    for row in rows {
        for sub in &row.question.sub_questions {
            let key = structural_signature(row, sub);
            groups.entry(key).or_default().push(row.locator.clone());
        }
    }

    groups
        .into_iter()
        .filter(|(_, locators)| locators.len() > 1)
        .map(|(key, rows)| DuplicateIssue {
            issue_type: "structural_signature".to_string(),
            severity: "error".to_string(),
            key,
            similarity: None,
            rows,
        })
        .collect()
}

fn near_duplicate_issues(
    rows: &[Row],
    by_category: &HashMap<(String, String), Vec<usize>>,
    limit: usize,
    strict: bool,
) -> Vec<DuplicateIssue> {
    let mut issues = Vec::new();
    // The cap keeps a report of warnings readable. An error must never be cut off:
    // under strict mode every near match is an error.
    let limit = if strict { usize::MAX } else { limit };
    let signatures = rows
        .iter()
        .map(|row| near_signature(&row.question))
        .collect::<Vec<_>>();

    for ((level, category_id), indices) in by_category {
        let threshold = near_threshold(level);
        for (left_pos, &left_idx) in indices.iter().enumerate() {
            for &right_idx in indices.iter().skip(left_pos + 1) {
                if issues.len() >= limit {
                    return issues;
                }
                let left = &rows[left_idx];
                let right = &rows[right_idx];
                let left_sig = &signatures[left_idx];
                let right_sig = &signatures[right_idx];
                if left_sig.is_empty() || right_sig.is_empty() {
                    continue;
                }
                if length_similarity_ceiling(left_sig, right_sig) < threshold {
                    continue;
                }
                let similarity = normalized_similarity(&left_sig, &right_sig);
                if similarity >= threshold {
                    issues.push(DuplicateIssue {
                        issue_type: "near_similarity".to_string(),
                        severity: if strict { "error" } else { "warning" }.to_string(),
                        key: format!("L{}|C{}|threshold={:.2}", level, category_id, threshold),
                        similarity: Some((similarity * 10000.0).round() / 10000.0),
                        rows: vec![left.locator.clone(), right.locator.clone()],
                    });
                }
            }
        }
    }
    issues
}

/// Rows that repeat the content of an earlier row of the same level, whatever
/// their category. An identical stem or passage is an error; a reworded one is
/// a warning unless `strict`.
fn content_identity_issues(rows: &[Row], limit: usize, strict: bool) -> Vec<DuplicateIssue> {
    let mut issues = Vec::new();
    let mut index_by_level: HashMap<&str, content_similarity::ContentIndex> = HashMap::new();

    for (idx, row) in rows.iter().enumerate() {
        let index = index_by_level.entry(row.level.as_str()).or_default();
        if let Some(duplicate) = index.find_duplicate(&row.question) {
            let exact = duplicate.kind.is_exact();
            // Exact matches are errors and are always recorded; the cap applies to warnings.
            if exact || strict || issues.len() < limit {
                issues.push(DuplicateIssue {
                    issue_type: duplicate.kind.reason().to_string(),
                    severity: if exact || strict { "error" } else { "warning" }.to_string(),
                    key: format!("L{}", row.level),
                    similarity: Some((duplicate.similarity * 10000.0).round() / 10000.0),
                    rows: vec![rows[duplicate.owner].locator.clone(), row.locator.clone()],
                });
            }
            continue;
        }
        index.insert(&row.question, idx);
    }
    issues
}

fn length_similarity_ceiling(left: &str, right: &str) -> f64 {
    let left_len = left.chars().count();
    let right_len = right.chars().count();
    let max_len = left_len.max(right_len);
    if max_len == 0 {
        return 1.0;
    }
    let min_len = left_len.min(right_len);
    min_len as f64 / max_len as f64
}

fn structural_signature(row: &Row, sub: &utils::SubQuestion) -> String {
    let answer_value = sub
        .select_answer
        .iter()
        .find(|sa| sa.key == sub.answer)
        .map(|sa| normalize_compact(&sa.value))
        .unwrap_or_default();
    format!(
        "L{}|C{}|P{}|R{}|S{}|A{}",
        row.level_id,
        row.category_id,
        normalize_compact(&row.question.sentence),
        normalize_compact(row.question.prerequisites.as_deref().unwrap_or("")),
        normalize_compact(sub.sentence.as_deref().unwrap_or("")),
        answer_value
    )
}

fn near_signature(question: &utils::Question) -> String {
    let mut parts = vec![
        question.sentence.as_str(),
        question.prerequisites.as_deref().unwrap_or(""),
    ];
    for sub in &question.sub_questions {
        parts.push(sub.sentence.as_deref().unwrap_or(""));
        for option in &sub.select_answer {
            parts.push(&option.value);
        }
    }
    normalize_compact(&parts.join("|"))
}

fn normalize_compact(value: &str) -> String {
    value
        .nfkc()
        .collect::<String>()
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    *c,
                    '（' | '）'
                        | '('
                        | ')'
                        | '＿'
                        | '_'
                        | '★'
                        | '。'
                        | '、'
                        | ','
                        | '.'
                        | '・'
                        | '|'
                        | ':'
                        | '：'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                )
        })
        .collect()
}

fn near_threshold(level: &str) -> f64 {
    match level {
        "n5" => 0.88,
        "n4" => 0.90,
        "n3" => 0.92,
        "n2" => 0.94,
        "n1" => 0.95,
        _ => 0.92,
    }
}

fn normalized_similarity(left: &str, right: &str) -> f64 {
    let left_chars = left.chars().collect::<Vec<_>>();
    let right_chars = right.chars().collect::<Vec<_>>();
    let max_len = left_chars.len().max(right_chars.len());
    if max_len == 0 {
        return 1.0;
    }
    let distance = levenshtein(&left_chars, &right_chars);
    1.0 - (distance as f64 / max_len as f64)
}

fn levenshtein(left: &[char], right: &[char]) -> usize {
    if left.is_empty() {
        return right.len();
    }
    if right.is_empty() {
        return left.len();
    }

    let mut prev = (0..=right.len()).collect::<Vec<_>>();
    let mut curr = vec![0; right.len() + 1];
    for (i, left_char) in left.iter().enumerate() {
        curr[0] = i + 1;
        for (j, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }

    prev[right.len()]
}
