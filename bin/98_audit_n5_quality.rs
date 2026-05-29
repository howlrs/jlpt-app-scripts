//! Firestore 上の N5 問題を品質監査し、必要に応じて soft quarantine する。
//!
//! デフォルトは dry-run。`--execute` 指定時のみ quality_status 系フィールドを更新する。
//! 物理削除はしない。

use futures_util::StreamExt;
use log::{error, info};
use serde::Serialize;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

mod utils;

#[derive(Clone, Debug, Serialize)]
struct AuditItem {
    doc_id: String,
    level_id: u32,
    level_name: String,
    category_id: u32,
    category_name: String,
    quality_status: String,
    quality_source: String,
    flags: Vec<String>,
    reason: String,
    sentence_preview: String,
    prerequisites_preview: String,
}

#[derive(Debug, Serialize)]
struct Report {
    generated_at: String,
    mode: String,
    total_questions: usize,
    n5_questions: usize,
    already_flagged: usize,
    audit_candidates: usize,
    quarantine_candidates: usize,
    human_review_candidates: usize,
    executed_updates: usize,
    errors: Vec<String>,
    by_flag: BTreeMap<String, usize>,
    items: Vec<AuditItem>,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let args: Vec<String> = env::args().collect();
    let execute = args.iter().any(|arg| arg == "--execute");
    let quarantine_grammar2 = args.iter().any(|arg| arg == "--quarantine-grammar2");
    let mode = if execute { "EXECUTE" } else { "DRY-RUN" };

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

    let mut n5_questions = 0usize;
    let mut already_flagged = 0usize;
    let mut items = Vec::new();
    for doc in &questions {
        let level_id = extract_int(doc, "level_id").unwrap_or(0) as u32;
        if level_id != 5 {
            continue;
        }
        n5_questions += 1;
        if is_already_quality_flagged(doc) {
            already_flagged += 1;
            continue;
        }
        if let Some(item) = audit_question(doc, quarantine_grammar2) {
            items.push(item);
        }
    }

    let mut errors = Vec::new();
    let mut executed_updates = 0usize;
    if execute {
        for item in &items {
            match apply_quality_status(&db, &questions, item).await {
                Ok(_) => executed_updates += 1,
                Err(e) => errors.push(e),
            }
        }
    }

    let mut by_flag = BTreeMap::new();
    for item in &items {
        for flag in &item.flags {
            *by_flag.entry(flag.clone()).or_insert(0) += 1;
        }
    }

    let report = Report {
        generated_at: chrono::Utc::now().to_rfc3339(),
        mode: mode.to_string(),
        total_questions: questions.len(),
        n5_questions,
        already_flagged,
        audit_candidates: items.len(),
        quarantine_candidates: items
            .iter()
            .filter(|item| item.quality_status == "quarantine")
            .count(),
        human_review_candidates: items
            .iter()
            .filter(|item| item.quality_status == "needs_human_review")
            .count(),
        executed_updates,
        errors,
        by_flag,
        items,
    };

    if let Err(e) = write_report(&report) {
        error!("write report failed: {}", e);
        return;
    }

    info!("=== audit_n5_quality [{}] ===", mode);
    info!("total_questions: {}", report.total_questions);
    info!("n5_questions: {}", report.n5_questions);
    info!("already_flagged: {}", report.already_flagged);
    info!("audit_candidates: {}", report.audit_candidates);
    info!("quarantine_candidates: {}", report.quarantine_candidates);
    info!("human_review_candidates: {}", report.human_review_candidates);
    info!("executed_updates: {}", report.executed_updates);
    info!("errors: {}", report.errors.len());
    info!("出力: reports/n5_quality_audit.json");
}

fn audit_question(doc: &serde_json::Value, quarantine_grammar2: bool) -> Option<AuditItem> {
    let doc_id = extract_string(doc, "_firestore_id")
        .or_else(|| extract_string(doc, "id"))
        .unwrap_or_default();
    let level_id = extract_int(doc, "level_id").unwrap_or(0) as u32;
    let level_name = extract_string(doc, "level_name").unwrap_or_else(|| "N5".to_string());
    let category_id = extract_int(doc, "category_id").unwrap_or(0) as u32;
    let category_name = extract_string(doc, "category_name").unwrap_or_default();
    let parent_sentence = extract_string(doc, "sentence").unwrap_or_default();
    let parent_prereq = extract_string(doc, "prerequisites").unwrap_or_default();
    let sub_questions = extract_array(doc, "sub_questions");

    let mut severe = Vec::new();
    let mut review = Vec::new();

    if category_name.contains("違い") {
        severe.push("artifact_category_name".to_string());
    }

    let all_text = collect_visible_text(&parent_sentence, &parent_prereq, &sub_questions);
    let (kanji_count, non_basic_kanji_count) = kanji_stats(&all_text);
    if !matches!(category_id, 2 | 3) {
        if non_basic_kanji_count >= 30 || kanji_count >= 60 {
            severe.push(format!(
                "too_many_or_non_n5_kanji(total={}, non_basic={})",
                kanji_count, non_basic_kanji_count
            ));
        } else if non_basic_kanji_count >= 12 || kanji_count >= 40 {
            review.push(format!(
                "kanji_load_review(total={}, non_basic={})",
                kanji_count, non_basic_kanji_count
            ));
        }
    }

    if matches!(category_id, 11..=13) && missing_reading_context(&parent_sentence, &parent_prereq) {
        severe.push("missing_reading_text".to_string());
    }

    if matches!(category_id, 14..=17) && missing_listening_context(&parent_sentence, &parent_prereq)
    {
        severe.push("missing_listening_context".to_string());
    }

    if category_id == 18 && missing_speaking_situation(&parent_sentence, &parent_prereq) {
        review.push("missing_speaking_situation".to_string());
    }

    if sub_questions.iter().any(is_generic_or_empty_sub_question) {
        severe.push("generic_or_empty_prompt".to_string());
    }

    if has_unbalanced_blank_instruction(&parent_sentence, &sub_questions) {
        review.push("generic_blank_fill_only".to_string());
    }

    if quarantine_grammar2 && (category_id == 9 || category_name.contains("文の文法2")) {
        severe.push("grammar2_temporarily_disabled_for_regeneration".to_string());
    } else {
        severe.extend(grammar2_structure_issues(
            category_id,
            &category_name,
            &parent_sentence,
            &sub_questions,
        ));
    }

    let actionable_review: Vec<String> = review
        .into_iter()
        .filter(|flag| !flag.starts_with("kanji_load_review"))
        .collect();

    if severe.is_empty() && actionable_review.is_empty() {
        return None;
    }

    let (quality_status, flags) = if severe.is_empty() {
        ("needs_human_review".to_string(), actionable_review)
    } else {
        let mut flags = severe;
        flags.extend(actionable_review);
        ("quarantine".to_string(), flags)
    };
    let reason = flags.join("; ");

    Some(AuditItem {
        doc_id,
        level_id,
        level_name,
        category_id,
        category_name,
        quality_status,
        quality_source: "n5_quality_audit".to_string(),
        flags,
        reason,
        sentence_preview: preview(&parent_sentence, 160),
        prerequisites_preview: preview(&parent_prereq, 220),
    })
}

fn is_already_quality_flagged(doc: &serde_json::Value) -> bool {
    matches!(
        extract_string(doc, "quality_status").as_deref(),
        Some("quarantine" | "needs_human_review")
    )
}

fn missing_reading_context(parent_sentence: &str, parent_prereq: &str) -> bool {
    parent_prereq.trim().chars().count() < 35 && parent_sentence.trim().chars().count() < 45
}

fn missing_listening_context(parent_sentence: &str, parent_prereq: &str) -> bool {
    let combined = format!("{}\n{}", parent_sentence, parent_prereq);
    let has_script_marker = ["男", "女", "A：", "B：", "A:", "B:", "先生", "学生", "店員", "客"]
        .iter()
        .any(|needle| combined.contains(needle));
    parent_prereq.trim().chars().count() < 30 || !has_script_marker
}

fn missing_speaking_situation(parent_sentence: &str, parent_prereq: &str) -> bool {
    let combined = format!("{}\n{}", parent_sentence, parent_prereq);
    combined.trim().chars().count() < 25
        || !["A", "B", "場面", "状況", "とき", "時", "友だち", "先生", "店"]
            .iter()
            .any(|needle| combined.contains(needle))
}

fn is_generic_or_empty_sub_question(sub: &serde_json::Value) -> bool {
    let fields = sub
        .get("mapValue")
        .and_then(|m| m.get("fields"))
        .unwrap_or(sub);
    let sentence = extract_string(fields, "sentence").unwrap_or_default();
    let s = sentence.trim();
    s.is_empty()
        || matches!(
            s,
            "（　　）に入れてください。"
                | "（　　）に入るものを選びなさい。"
                | "次の文の（　　）に入るものを選びなさい。"
        )
}

fn has_unbalanced_blank_instruction(parent_sentence: &str, subs: &[serde_json::Value]) -> bool {
    let parent_generic = parent_sentence.contains("（　　）")
        && parent_sentence.chars().count() <= 28
        && (parent_sentence.contains("入れ") || parent_sentence.contains("選"));
    if !parent_generic {
        return false;
    }
    subs.iter().any(|sub| {
        let fields = sub
            .get("mapValue")
            .and_then(|m| m.get("fields"))
            .unwrap_or(sub);
        extract_string(fields, "sentence")
            .map(|s| s.chars().count() <= 20)
            .unwrap_or(true)
    })
}

fn grammar2_structure_issues(
    category_id: u32,
    category_name: &str,
    parent_sentence: &str,
    subs: &[serde_json::Value],
) -> Vec<String> {
    if category_id != 9 && !category_name.contains("文の文法2") {
        return Vec::new();
    }

    let mut flags = Vec::new();
    for sub in subs {
        let fields = sub
            .get("mapValue")
            .and_then(|m| m.get("fields"))
            .unwrap_or(sub);
        let sentence = extract_string(fields, "sentence").unwrap_or_else(|| parent_sentence.into());
        let sentence = sentence.trim();
        let options = extract_options(fields);
        let answer = extract_string(fields, "answer").unwrap_or_default();
        let answer_value = options
            .iter()
            .find(|(key, _)| key == &answer)
            .map(|(_, value)| value.as_str())
            .unwrap_or_default();

        if sentence.is_empty() || sentence == "星に入るものを選びなさい。" {
            flags.push("grammar2_missing_sentence".to_string());
        }
        if sentence.starts_with("1.") && !sentence.contains('★') {
            flags.push("grammar2_word_list_as_sentence".to_string());
        }
        if !sentence.contains('★') {
            flags.push("grammar2_missing_star_marker".to_string());
        }
        if sentence.contains('★') && !has_visible_blank_marker(sentence) {
            flags.push("grammar2_space_only_blanks".to_string());
        }
        if options.iter().any(|(_, value)| value.trim() == "★") || answer_value == "★" {
            flags.push("grammar2_star_in_options".to_string());
        }
        if options
            .iter()
            .any(|(_, value)| looks_like_order_sequence(value.trim()))
        {
            flags.push("grammar2_order_sequence_as_option".to_string());
        }
    }

    flags.sort();
    flags.dedup();
    flags
}

fn has_visible_blank_marker(sentence: &str) -> bool {
    sentence.contains('＿') || sentence.contains('_') || sentence.contains("（") || sentence.contains('(')
}

fn looks_like_order_sequence(value: &str) -> bool {
    let normalized = value.replace('→', " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| matches!(*part, "1" | "2" | "3" | "4"))
}

fn collect_visible_text(
    parent_sentence: &str,
    parent_prereq: &str,
    subs: &[serde_json::Value],
) -> String {
    let mut parts = vec![parent_sentence.to_string(), parent_prereq.to_string()];
    for sub in subs {
        let fields = sub
            .get("mapValue")
            .and_then(|m| m.get("fields"))
            .unwrap_or(sub);
        if let Some(sentence) = extract_string(fields, "sentence") {
            parts.push(sentence);
        }
        if let Some(prereq) = extract_string(fields, "prerequisites") {
            parts.push(prereq);
        }
        for (_, value) in extract_options(fields) {
            parts.push(value);
        }
    }
    parts.join("\n")
}

fn kanji_stats(s: &str) -> (usize, usize) {
    let mut total = 0usize;
    let mut non_basic = 0usize;
    for c in s.chars().filter(|c| is_kanji(*c)) {
        total += 1;
        if !N5_BASIC_KANJI.contains(c) {
            non_basic += 1;
        }
    }
    (total, non_basic)
}

fn is_kanji(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

const N5_BASIC_KANJI: &str = "日一国人年大十二本中長出三時行見月後前生五間上東四今金九入学高円子外八六下来気小七山話女北午百書先名川千水半男西電校語土木聞食車何南万毎白天母火右読友左休父雨日本学校友達電気先生学生料理店員客駅会社仕事書類会議";

async fn apply_quality_status(
    db: &firestore::FirestoreDb,
    questions: &[serde_json::Value],
    item: &AuditItem,
) -> Result<(), String> {
    let Some(current) = questions.iter().find(|doc| {
        extract_string(doc, "_firestore_id").as_deref() == Some(item.doc_id.as_str())
            || extract_string(doc, "id").as_deref() == Some(item.doc_id.as_str())
    }) else {
        return Err(format!("doc not found: {}", item.doc_id));
    };

    let mut new_doc = current.clone();
    if let Some(obj) = new_doc.as_object_mut() {
        obj.insert(
            "quality_status".to_string(),
            serde_json::Value::String(item.quality_status.clone()),
        );
        obj.insert(
            "quality_source".to_string(),
            serde_json::Value::String(item.quality_source.clone()),
        );
        obj.insert(
            "quality_flags".to_string(),
            serde_json::Value::Array(
                item.flags
                    .iter()
                    .map(|flag| serde_json::Value::String(flag.clone()))
                    .collect(),
            ),
        );
        obj.insert(
            "quality_reason".to_string(),
            serde_json::Value::String(item.reason.clone()),
        );
        obj.insert(
            "quality_reviewed_at".to_string(),
            serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
        );
    }

    db.fluent()
        .update()
        .in_col("questions")
        .document_id(&item.doc_id)
        .object(&new_doc)
        .execute::<serde_json::Value>()
        .await
        .map(|_| ())
        .map_err(|e| format!("update {} failed: {:?}", item.doc_id, e))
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
    fs::write(PathBuf::from("reports/n5_quality_audit.json"), json).map_err(|e| e.to_string())
}

fn extract_array(fields: &serde_json::Value, key: &str) -> Vec<serde_json::Value> {
    fields
        .get(key)
        .and_then(|v| v.as_array())
        .cloned()
        .or_else(|| {
            fields
                .get(key)
                .and_then(|v| v.get("arrayValue"))
                .and_then(|v| v.get("values"))
                .and_then(|v| v.as_array())
                .cloned()
        })
        .unwrap_or_default()
}

fn extract_options(fields: &serde_json::Value) -> Vec<(String, String)> {
    extract_array(fields, "select_answer")
        .into_iter()
        .filter_map(|v| {
            let f = v
                .get("mapValue")
                .and_then(|m| m.get("fields"))
                .unwrap_or(&v);
            let key = extract_string(f, "key")?;
            let value = extract_string(f, "value")?;
            Some((key, value))
        })
        .collect()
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
