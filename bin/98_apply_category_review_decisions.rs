//! category review decisions の Firestore 反映計画を作る。
//!
//! デフォルトは dry-run。
//! - `--execute` 指定時のみ category_id/category_name を更新する。
//! - `--quarantine` 指定時のみ隔離候補/人手確認に quality_status を付ける。
//! 隔離候補は物理削除しない。

use futures_util::StreamExt;
use log::{error, info};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

mod utils;

#[derive(Clone, Debug, Deserialize)]
struct ClassifiedReport {
    items: Vec<ClassifiedItem>,
}

#[derive(Clone, Debug, Deserialize)]
struct ClassifiedItem {
    parent_id: String,
    classification: String,
    reason: String,
}

#[derive(Clone, Debug, Deserialize)]
struct LlmDecision {
    parent_id: String,
    decision: String,
    category_id: Option<u32>,
    category_name: Option<String>,
    confidence: f32,
    reason: String,
    validation_status: String,
}

#[derive(Clone, Debug, Serialize)]
struct CategoryUpdatePlan {
    doc_id: String,
    level_id: u32,
    level_name: String,
    from_category_id: u32,
    from_category_name: String,
    to_category_id: u32,
    to_category_name: String,
    confidence: f32,
    reason: String,
}

#[derive(Clone, Debug, Serialize)]
struct QuarantinePlan {
    doc_id: String,
    level_id: u32,
    level_name: String,
    category_id: u32,
    category_name: String,
    source: String,
    reason: String,
    sentence_preview: String,
}

#[derive(Clone, Debug, Serialize)]
struct HumanReviewPlan {
    doc_id: String,
    level_id: u32,
    level_name: String,
    category_id: u32,
    category_name: String,
    reason: String,
    sentence_preview: String,
}

#[derive(Debug, Serialize)]
struct Report {
    generated_at: String,
    mode: String,
    total_questions: usize,
    category_update_candidates: usize,
    quarantine_candidates: usize,
    human_review_items: usize,
    executed_category_updates: usize,
    executed_quarantine_updates: usize,
    errors: Vec<String>,
    category_updates: Vec<CategoryUpdatePlan>,
    quarantine: Vec<QuarantinePlan>,
    human_review: Vec<HumanReviewPlan>,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let execute = env::args().any(|arg| arg == "--execute");
    let quarantine_execute = env::args().any(|arg| arg == "--quarantine");
    let mode = match (execute, quarantine_execute) {
        (true, true) => "EXECUTE+QUARANTINE",
        (true, false) => "EXECUTE",
        (false, true) => "QUARANTINE",
        (false, false) => "DRY-RUN",
    };

    let project_id = match env::var("PROJECT_ID") {
        Ok(id) => id,
        Err(_) => {
            error!("PROJECT_ID must be set");
            return;
        }
    };

    let db = match firestore::FirestoreDb::new(&project_id).await {
        Ok(db) => db,
        Err(e) => {
            error!("FirestoreDb::new failed: {:?}", e);
            return;
        }
    };

    let questions = match fetch_questions(&db).await {
        Ok(rows) => rows,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };
    let by_id: HashMap<String, serde_json::Value> = questions
        .iter()
        .filter_map(|doc| extract_string(doc, "_firestore_id").map(|id| (id, doc.clone())))
        .collect();

    let deterministic_quarantine = match read_deterministic_quarantine() {
        Ok(ids) => ids,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };
    let llm_decisions = match read_llm_decisions() {
        Ok(rows) => rows,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };

    let mut category_updates = Vec::new();
    let mut quarantine = Vec::new();
    let mut human_review = Vec::new();
    let mut errors = Vec::new();

    for (doc_id, reason) in deterministic_quarantine {
        if let Some(doc) = by_id.get(&doc_id) {
            quarantine.push(quarantine_plan(doc, "rule", reason));
        } else {
            errors.push(format!("rule quarantine doc not found: {}", doc_id));
        }
    }

    for decision in llm_decisions.values() {
        let Some(doc) = by_id.get(&decision.parent_id) else {
            errors.push(format!("llm decision doc not found: {}", decision.parent_id));
            continue;
        };

        match decision.validation_status.as_str() {
            "valid_update_candidate" => {
                let Some(to_category_id) = decision.category_id else {
                    errors.push(format!("missing category_id: {}", decision.parent_id));
                    continue;
                };
                let Some(to_category_name) = decision.category_name.clone() else {
                    errors.push(format!("missing category_name: {}", decision.parent_id));
                    continue;
                };
                let from_category_id = extract_int(doc, "category_id").unwrap_or(0) as u32;
                let from_category_name = extract_string(doc, "category_name").unwrap_or_default();
                if from_category_id == to_category_id && from_category_name == to_category_name {
                    continue;
                }
                category_updates.push(CategoryUpdatePlan {
                    doc_id: decision.parent_id.clone(),
                    level_id: extract_int(doc, "level_id").unwrap_or(0) as u32,
                    level_name: extract_string(doc, "level_name").unwrap_or_default(),
                    from_category_id,
                    from_category_name,
                    to_category_id,
                    to_category_name,
                    confidence: decision.confidence,
                    reason: decision.reason.clone(),
                });
            }
            "valid_quarantine_candidate" => {
                quarantine.push(quarantine_plan(doc, "llm", decision.reason.clone()));
            }
            "valid_human_review" | "low_confidence" => {
                human_review.push(HumanReviewPlan {
                    doc_id: decision.parent_id.clone(),
                    level_id: extract_int(doc, "level_id").unwrap_or(0) as u32,
                    level_name: extract_string(doc, "level_name").unwrap_or_default(),
                    category_id: extract_int(doc, "category_id").unwrap_or(0) as u32,
                    category_name: extract_string(doc, "category_name").unwrap_or_default(),
                    reason: decision.reason.clone(),
                    sentence_preview: preview(
                        &extract_string(doc, "sentence").unwrap_or_default(),
                        140,
                    ),
                });
            }
            other => errors.push(format!(
                "unsupported validation_status {} for {}",
                other, decision.parent_id
            )),
        }
    }

    dedup_quarantine(&mut quarantine);

    let mut executed_category_updates = 0usize;
    let mut executed_quarantine_updates = 0usize;
    if execute {
        for update in &category_updates {
            let Some(current) = by_id.get(&update.doc_id) else {
                errors.push(format!("update doc not found: {}", update.doc_id));
                continue;
            };
            let mut new_doc = current.clone();
            if let Some(obj) = new_doc.as_object_mut() {
                obj.insert(
                    "category_id".to_string(),
                    serde_json::Value::Number(update.to_category_id.into()),
                );
                obj.insert(
                    "category_name".to_string(),
                    serde_json::Value::String(update.to_category_name.clone()),
                );
            }
            match db
                .fluent()
                .update()
                .in_col("questions")
                .document_id(&update.doc_id)
                .object(&new_doc)
                .execute::<serde_json::Value>()
                .await
            {
                Ok(_) => executed_category_updates += 1,
                Err(e) => errors.push(format!("update {} failed: {:?}", update.doc_id, e)),
            }
        }
    }
    if quarantine_execute {
        for row in &quarantine {
            match apply_quality_status(
                &db,
                &by_id,
                &row.doc_id,
                "quarantine",
                &row.source,
                &row.reason,
            )
            .await
            {
                Ok(_) => executed_quarantine_updates += 1,
                Err(e) => errors.push(e),
            }
        }
        for row in &human_review {
            match apply_quality_status(
                &db,
                &by_id,
                &row.doc_id,
                "needs_human_review",
                "llm",
                &row.reason,
            )
            .await
            {
                Ok(_) => executed_quarantine_updates += 1,
                Err(e) => errors.push(e),
            }
        }
    }

    let report = Report {
        generated_at: chrono::Utc::now().to_rfc3339(),
        mode: mode.to_string(),
        total_questions: questions.len(),
        category_update_candidates: category_updates.len(),
        quarantine_candidates: quarantine.len(),
        human_review_items: human_review.len(),
        executed_category_updates,
        executed_quarantine_updates,
        errors,
        category_updates,
        quarantine,
        human_review,
    };

    if let Err(e) = write_report(&report) {
        error!("write report failed: {}", e);
        return;
    }

    info!("=== apply category review decisions [{}] ===", mode);
    info!("total_questions: {}", report.total_questions);
    info!(
        "category_update_candidates: {}",
        report.category_update_candidates
    );
    info!("quarantine_candidates: {}", report.quarantine_candidates);
    info!("human_review_items: {}", report.human_review_items);
    info!(
        "executed_category_updates: {}",
        report.executed_category_updates
    );
    info!(
        "executed_quarantine_updates: {}",
        report.executed_quarantine_updates
    );
    info!("errors: {}", report.errors.len());
    info!("出力: reports/category_review_apply_plan.json");
}

fn read_deterministic_quarantine() -> Result<BTreeMap<String, String>, String> {
    let raw = fs::read_to_string("reports/category_review_classification.json")
        .map_err(|e| format!("read category_review_classification.json failed: {}", e))?;
    let report: ClassifiedReport =
        serde_json::from_str(&raw).map_err(|e| format!("classification JSON failed: {}", e))?;
    Ok(report
        .items
        .into_iter()
        .filter(|item| item.classification == "quarantine_candidate")
        .map(|item| (item.parent_id, item.reason))
        .collect())
}

fn read_llm_decisions() -> Result<BTreeMap<String, LlmDecision>, String> {
    let file = fs::File::open("reports/category_review_llm_results.jsonl")
        .map_err(|e| format!("read category_review_llm_results.jsonl failed: {}", e))?;
    let mut latest = BTreeMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let decision: LlmDecision =
            serde_json::from_str(&line).map_err(|e| format!("llm result JSONL failed: {}", e))?;
        if decision.validation_status != "invalid" {
            latest.insert(decision.parent_id.clone(), decision);
        }
    }
    Ok(latest)
}

fn quarantine_plan(doc: &serde_json::Value, source: &str, reason: String) -> QuarantinePlan {
    let doc_id = extract_string(doc, "_firestore_id")
        .or_else(|| extract_string(doc, "id"))
        .unwrap_or_default();
    QuarantinePlan {
        doc_id,
        level_id: extract_int(doc, "level_id").unwrap_or(0) as u32,
        level_name: extract_string(doc, "level_name").unwrap_or_default(),
        category_id: extract_int(doc, "category_id").unwrap_or(0) as u32,
        category_name: extract_string(doc, "category_name").unwrap_or_default(),
        source: source.to_string(),
        reason,
        sentence_preview: preview(&extract_string(doc, "sentence").unwrap_or_default(), 140),
    }
}

fn dedup_quarantine(rows: &mut Vec<QuarantinePlan>) {
    let mut seen = BTreeSet::new();
    rows.retain(|row| seen.insert(row.doc_id.clone()));
}

async fn apply_quality_status(
    db: &firestore::FirestoreDb,
    by_id: &HashMap<String, serde_json::Value>,
    doc_id: &str,
    quality_status: &str,
    quality_source: &str,
    quality_reason: &str,
) -> Result<(), String> {
    let Some(current) = by_id.get(doc_id) else {
        return Err(format!("quality status doc not found: {}", doc_id));
    };
    let mut new_doc = current.clone();
    if let Some(obj) = new_doc.as_object_mut() {
        obj.insert(
            "quality_status".to_string(),
            serde_json::Value::String(quality_status.to_string()),
        );
        obj.insert(
            "quality_source".to_string(),
            serde_json::Value::String(quality_source.to_string()),
        );
        obj.insert(
            "quality_reason".to_string(),
            serde_json::Value::String(quality_reason.to_string()),
        );
        obj.insert(
            "quality_reviewed_at".to_string(),
            serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
        );
    }

    db.fluent()
        .update()
        .in_col("questions")
        .document_id(doc_id)
        .object(&new_doc)
        .execute::<serde_json::Value>()
        .await
        .map(|_| ())
        .map_err(|e| format!("quality status update {} failed: {:?}", doc_id, e))
}

async fn fetch_questions(db: &firestore::FirestoreDb) -> Result<Vec<serde_json::Value>, String> {
    let mut stream = db
        .fluent()
        .list()
        .from("questions")
        .obj::<serde_json::Value>()
        .stream_all()
        .await
        .map_err(|e| format!("fetch questions failed: {:?}", e))?;
    let mut out = Vec::new();
    while let Some(doc) = stream.next().await {
        out.push(doc);
        if out.len() % 1000 == 0 {
            info!("  questions fetched... {}", out.len());
        }
    }
    Ok(out)
}

fn write_report(report: &Report) -> Result<(), String> {
    fs::create_dir_all("reports").map_err(|e| e.to_string())?;
    let json = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
    fs::write(PathBuf::from("reports/category_review_apply_plan.json"), json)
        .map_err(|e| e.to_string())
}

fn extract_string(fields: &serde_json::Value, key: &str) -> Option<String> {
    let value = fields.get(key)?;
    value.as_str().map(|s| s.to_string()).or_else(|| {
        value
            .get("stringValue")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
    })
}

fn extract_int(fields: &serde_json::Value, key: &str) -> Option<i64> {
    let value = fields.get(key)?;
    if let Some(n) = value.as_i64() {
        return Some(n);
    }
    if let Some(n) = value.as_u64() {
        return i64::try_from(n).ok();
    }
    if let Some(n) = value.as_f64() {
        return Some(n as i64);
    }
    if let Some(s) = value.as_str() {
        return s.parse().ok();
    }
    if let Some(s) = value.get("integerValue").and_then(|v| v.as_str()) {
        return s.parse().ok();
    }
    if let Some(s) = value.get("stringValue").and_then(|v| v.as_str()) {
        return s.parse().ok();
    }
    None
}

fn preview(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
