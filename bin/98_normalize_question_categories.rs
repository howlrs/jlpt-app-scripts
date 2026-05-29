//! Firestore questions の category_id/category_name を categories マスタに照合する。
//!
//! デフォルトは dry-run。`--execute` 指定時のみ questions を更新する。

use futures_util::StreamExt;
use log::{error, info};
use serde::Serialize;
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::PathBuf;

mod utils;

#[derive(Clone, Debug, Serialize)]
struct CategoryMaster {
    level_id: u32,
    id: u32,
    name: String,
}

#[derive(Clone, Debug, Serialize)]
struct CategoryUpdate {
    doc_id: String,
    question_id: String,
    level_id: u32,
    level_name: String,
    from_category_id: u32,
    from_category_name: String,
    to_category_id: u32,
    to_category_name: String,
    reason: String,
}

#[derive(Clone, Debug, Serialize)]
struct ReviewItem {
    doc_id: String,
    question_id: String,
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
    source: String,
    mode: String,
    total_questions: usize,
    master_categories: usize,
    auto_update_candidates: usize,
    review_items: usize,
    executed_updates: usize,
    errors: Vec<String>,
    updates: Vec<CategoryUpdate>,
    review: Vec<ReviewItem>,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let execute = env::args().any(|a| a == "--execute");
    let mode = if execute { "EXECUTE" } else { "DRY-RUN" };

    let project_id = match env::var("PROJECT_ID") {
        Ok(id) => id,
        Err(_) => {
            error!("PROJECT_ID must be set");
            return;
        }
    };

    info!("=== normalize_question_categories [{}] ===", mode);

    let db = match firestore::FirestoreDb::new(&project_id).await {
        Ok(db) => db,
        Err(e) => {
            error!("FirestoreDb::new failed: {:?}", e);
            return;
        }
    };

    let masters = match fetch_category_masters(&db).await {
        Ok(m) => m,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };
    info!("categories master: {} rows", masters.len());

    let by_id: HashMap<(u32, u32), CategoryMaster> = masters
        .iter()
        .cloned()
        .map(|m| ((m.level_id, m.id), m))
        .collect();
    let by_name = build_unique_name_index(&masters);

    let questions = match fetch_questions(&db).await {
        Ok(q) => q,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };
    info!("questions: {} rows", questions.len());

    let mut updates = Vec::new();
    let mut review = Vec::new();

    for doc in &questions {
        let doc_id = extract_string(doc, "_firestore_id")
            .or_else(|| extract_string(doc, "id"))
            .unwrap_or_default();
        let question_id = extract_string(doc, "id").unwrap_or_else(|| doc_id.clone());
        let level_id = extract_int(doc, "level_id").unwrap_or(0) as u32;
        let level_name =
            extract_string(doc, "level_name").unwrap_or_else(|| format!("N{}", level_id));
        let category_id = extract_int(doc, "category_id").unwrap_or(0) as u32;
        let category_name = extract_string(doc, "category_name").unwrap_or_default();

        let Some(target) =
            resolve_category(level_id, category_id, &category_name, &by_id, &by_name)
        else {
            review.push(ReviewItem {
                doc_id,
                question_id,
                level_id,
                level_name,
                category_id,
                category_name,
                reason: "no safe category master match".to_string(),
                sentence_preview: preview(
                    &extract_string(doc, "sentence").unwrap_or_default(),
                    120,
                ),
            });
            continue;
        };

        if target.id != category_id || target.name != category_name {
            updates.push(CategoryUpdate {
                doc_id,
                question_id,
                level_id,
                level_name,
                from_category_id: category_id,
                from_category_name: category_name,
                to_category_id: target.id,
                to_category_name: target.name,
                reason: "matched categories master by exact/alias name".to_string(),
            });
        }
    }

    let mut executed_updates = 0usize;
    let mut errors = Vec::new();
    if execute {
        for update in &updates {
            let Some(current) = questions.iter().find(|q| {
                extract_string(q, "_firestore_id").as_deref() == Some(update.doc_id.as_str())
                    || extract_string(q, "id").as_deref() == Some(update.question_id.as_str())
            }) else {
                errors.push(format!("not found in local snapshot: {}", update.doc_id));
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
                Ok(_) => executed_updates += 1,
                Err(e) => errors.push(format!("update {} failed: {:?}", update.doc_id, e)),
            }
        }
    }

    let report = Report {
        generated_at: chrono::Utc::now().to_rfc3339(),
        source: format!("firestore:{}/(default)", project_id),
        mode: mode.to_string(),
        total_questions: questions.len(),
        master_categories: masters.len(),
        auto_update_candidates: updates.len(),
        review_items: review.len(),
        executed_updates,
        errors,
        updates,
        review,
    };

    if let Err(e) = write_report(&report) {
        error!("write report failed: {}", e);
        return;
    }

    info!("=== Report ===");
    info!("total_questions:         {}", report.total_questions);
    info!("master_categories:      {}", report.master_categories);
    info!("auto_update_candidates: {}", report.auto_update_candidates);
    info!("review_items:           {}", report.review_items);
    info!("executed_updates:       {}", report.executed_updates);
    info!("errors:                 {}", report.errors.len());
    info!("出力: reports/category_normalization.json");
}

fn resolve_category(
    level_id: u32,
    category_id: u32,
    category_name: &str,
    by_id: &HashMap<(u32, u32), CategoryMaster>,
    by_name: &HashMap<(u32, String), CategoryMaster>,
) -> Option<CategoryMaster> {
    let name_key = normalize_name(category_name);
    if let Some(current_by_id) = by_id.get(&(level_id, category_id)) {
        if normalize_name(&current_by_id.name) == name_key {
            return Some(current_by_id.clone());
        }
    }

    if let Some(m) = by_name.get(&(level_id, name_key.clone())) {
        return Some(m.clone());
    }

    let alias_key = alias_name(level_id, category_id, category_name).map(|s| normalize_name(&s));
    if let Some(alias_key) = alias_key {
        if let Some(m) = by_name.get(&(level_id, alias_key)) {
            return Some(m.clone());
        }
    }
    None
}

fn build_unique_name_index(masters: &[CategoryMaster]) -> HashMap<(u32, String), CategoryMaster> {
    let mut grouped: HashMap<(u32, String), Vec<CategoryMaster>> = HashMap::new();
    for master in masters {
        grouped
            .entry((master.level_id, normalize_name(&master.name)))
            .or_default()
            .push(master.clone());
    }
    grouped
        .into_iter()
        .filter_map(|(key, rows)| {
            if rows.len() == 1 {
                Some((key, rows[0].clone()))
            } else {
                None
            }
        })
        .collect()
}

fn alias_name(level_id: u32, category_id: u32, name: &str) -> Option<String> {
    let n = normalize_name(name);
    if level_id == 2 && category_id == 17 && (n == "聴解課題理解" || n == "聴解-課題理解")
    {
        return Some("課題理解".to_string());
    }
    if n == "発話表明" {
        return Some("発話表現".to_string());
    }
    if n == "言語知識文字語彙-文脈規定" {
        return Some("文脈規定".to_string());
    }
    if level_id == 5 && category_id == 4 && n == "文脈規定" {
        return Some("言語知識（文字・語彙）-文脈規定".to_string());
    }
    None
}

fn normalize_name(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '（' | '）' | '(' | ')' | '・' | ' ' | '　'))
        .collect()
}

async fn fetch_category_masters(
    db: &firestore::FirestoreDb,
) -> Result<Vec<CategoryMaster>, String> {
    let mut stream = db
        .fluent()
        .list()
        .from("categories")
        .obj::<serde_json::Value>()
        .stream_all()
        .await
        .map_err(|e| format!("fetch categories failed: {:?}", e))?;
    let mut out = Vec::new();
    while let Some(doc) = stream.next().await {
        let level_id = extract_int(&doc, "level_id").unwrap_or(0) as u32;
        let id = extract_int(&doc, "id").unwrap_or(0) as u32;
        let name = extract_string(&doc, "name").unwrap_or_default();
        if level_id > 0 && id > 0 && !name.is_empty() {
            out.push(CategoryMaster { level_id, id, name });
        }
    }
    Ok(out)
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
    let out_dir = PathBuf::from("reports");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;
    let path = out_dir.join("category_normalization.json");
    let json = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| e.to_string())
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
