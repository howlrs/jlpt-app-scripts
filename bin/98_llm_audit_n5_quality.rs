//! Firestore 上の N5 active 問題を Gemini で自然性/レベル適合監査する。
//!
//! デフォルトは判定結果の保存のみ。`--execute` 指定時のみ quarantine/needs_human_review を反映する。

use futures_util::StreamExt;
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::time::Duration;

mod utils;

#[derive(Clone, Debug, Serialize)]
struct AuditInput {
    parent_id: String,
    category_id: u32,
    category_name: String,
    sentence: String,
    prerequisites: String,
    sub_questions: Vec<AuditSubQuestion>,
    precheck_flags: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
struct AuditSubQuestion {
    sentence: String,
    options: Vec<String>,
    answer_value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct LlmDecision {
    parent_id: String,
    decision: String,
    confidence: f32,
    flags: Vec<String>,
    reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ValidatedDecision {
    parent_id: String,
    decision: String,
    confidence: f32,
    flags: Vec<String>,
    reason: String,
    model: String,
    validation_status: String,
    validation_note: String,
}

#[derive(Debug, Serialize)]
struct Summary {
    generated_at: String,
    input_count: usize,
    already_done: usize,
    processed_now: usize,
    output_count: usize,
    by_decision: BTreeMap<String, usize>,
    by_validation_status: BTreeMap<String, usize>,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let batch_size = arg_usize("--batch-size").unwrap_or(4).max(1);
    let limit_batches = arg_usize("--limit-batches");
    let execute = env::args().any(|arg| arg == "--execute");
    let request_interval = env::var("LLM_REQUEST_INTERVAL")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(1);
    let max_retries = env::var("LLM_MAX_RETRIES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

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
    let docs = match fetch_questions(&db).await {
        Ok(rows) => rows,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };
    let by_id: HashMap<String, serde_json::Value> = docs
        .iter()
        .filter_map(|doc| extract_string(doc, "_firestore_id").map(|id| (id, doc.clone())))
        .collect();
    if execute {
        let mut applied_existing = 0usize;
        for row in read_latest_results().values() {
            if matches!(
                row.validation_status.as_str(),
                "valid_quarantine_candidate" | "valid_human_review"
            ) {
                match apply_quality_status(&db, &by_id, row).await {
                    Ok(_) => applied_existing += 1,
                    Err(e) => error!("{}", e),
                }
            }
        }
        info!("applied_existing_results: {}", applied_existing);
    }
    let inputs: Vec<AuditInput> = docs.iter().filter_map(build_audit_input).collect();
    let done = read_done_ids();
    let pending: Vec<AuditInput> = inputs
        .iter()
        .filter(|input| !done.contains(&input.parent_id))
        .cloned()
        .collect();

    let (key, primary, fallback) = utils::get_key_and_models();
    let mut writer = match open_results_writer() {
        Ok(writer) => writer,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };

    info!("inputs: {}", inputs.len());
    info!("already_done: {}", done.len());
    info!("pending: {}", pending.len());
    info!("batch_size: {}", batch_size);
    info!("execute: {}", execute);

    let mut processed_now = 0usize;
    for (batch_index, batch) in pending.chunks(batch_size).enumerate() {
        if limit_batches.is_some_and(|limit| batch_index >= limit) {
            break;
        }
        info!("batch {}: {} items", batch_index + 1, batch.len());
        let prompt = build_prompt(batch);
        let Some((text, model)) =
            utils::request_with_fallback(&key, &primary, &fallback, &prompt, SYSTEM, max_retries)
                .await
        else {
            error!("batch {} failed", batch_index + 1);
            continue;
        };

        let parsed = match parse_decisions(&text) {
            Ok(rows) => rows,
            Err(e) => {
                error!("batch {} parse failed: {}", batch_index + 1, e);
                warn!("raw response preview: {}", preview(&text, 1000));
                continue;
            }
        };
        let validated = validate_decisions(batch, parsed, &model);
        for row in &validated {
            if execute
                && matches!(
                    row.validation_status.as_str(),
                    "valid_quarantine_candidate" | "valid_human_review"
                )
            {
                if let Err(e) = apply_quality_status(&db, &by_id, row).await {
                    error!("{}", e);
                }
            }
            let line = match serde_json::to_string(row) {
                Ok(line) => line,
                Err(e) => {
                    error!("serialize failed: {}", e);
                    continue;
                }
            };
            if let Err(e) = writeln!(writer, "{}", line) {
                error!("write result failed: {}", e);
                return;
            }
        }
        if let Err(e) = writer.flush() {
            error!("flush failed: {}", e);
            return;
        }
        processed_now += validated.len();

        if request_interval > 0 {
            tokio::time::sleep(Duration::from_secs(request_interval)).await;
        }
    }

    if let Err(e) = write_summary(inputs.len(), done.len(), processed_now) {
        error!("write summary failed: {}", e);
        return;
    }
    info!("processed_now: {}", processed_now);
    info!("出力: reports/n5_llm_quality_results.jsonl");
    info!("集計: reports/n5_llm_quality_summary.json");
}

const SYSTEM: &str = r#"あなたはJLPT N5問題の品質管理者です。
必ず有効なJSON配列だけを返してください。Markdownや説明文は禁止です。

各入力について、N5学習者に実際に出題してよい品質かを判定してください。

decision:
- pass: N5として自然で、出題してよい
- needs_human_review: 軽微な不自然さ/漢字量/カテゴリ迷いがあり、人手確認が望ましい
- quarantine: ユーザーに出すべきではない

quarantine の基準:
- てにをは、語順、文としての自然さが明らかにおかしい
- N5として漢字・語彙・文法が明らかに難しすぎる
- 読解/聴解なのに本文・会話・状況説明が不十分
- 正解が本文から導けない、または複数選択肢が成立する
- 選択肢が雑、品詞が揃っていない、誤答が明確に不正解でない
- 「（　　）に入れてください」だけなど、出題として成立していない

出力形式:
{
  "parent_id": "...",
  "decision": "pass" | "needs_human_review" | "quarantine",
  "confidence": 0.0-1.0,
  "flags": ["unnatural_japanese", "level_mismatch", "weak_distractors", "missing_context", "too_many_kanji", "ambiguous_answer", "generic_prompt"],
  "reason": "短い日本語の根拠"
}

N5として許容される簡単な漢字（日本、学校、先生、友達、電車、時間、今日など）は、それだけで落とさないでください。
ただし、ビジネス敬語、抽象語、N3以上の文法、長い複文はN5不適合です。"#;

fn build_audit_input(doc: &serde_json::Value) -> Option<AuditInput> {
    if extract_int(doc, "level_id")? as u32 != 5 {
        return None;
    }
    if matches!(
        extract_string(doc, "quality_status").as_deref(),
        Some("quarantine" | "needs_human_review")
    ) {
        return None;
    }
    let doc_id = extract_string(doc, "_firestore_id").or_else(|| extract_string(doc, "id"))?;
    let category_id = extract_int(doc, "category_id").unwrap_or(0) as u32;
    let category_name = extract_string(doc, "category_name").unwrap_or_default();
    let sentence = extract_string(doc, "sentence").unwrap_or_default();
    let prerequisites = extract_string(doc, "prerequisites").unwrap_or_default();
    let subs = extract_array(doc, "sub_questions");
    let sub_questions: Vec<AuditSubQuestion> = subs
        .iter()
        .take(4)
        .map(|sub| {
            let fields = sub
                .get("mapValue")
                .and_then(|m| m.get("fields"))
                .unwrap_or(sub);
            let options = extract_options(fields);
            let answer = extract_string(fields, "answer").unwrap_or_default();
            let answer_value = options
                .iter()
                .find(|(k, _)| k == &answer)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            AuditSubQuestion {
                sentence: extract_string(fields, "sentence").unwrap_or_default(),
                options: options.into_iter().map(|(_, v)| v).collect(),
                answer_value,
            }
        })
        .collect();
    let precheck_flags = precheck_flags(category_id, &sentence, &prerequisites, &sub_questions);

    // 全 active N5 を対象にすると重いので、まず品質リスクがあるものに絞る。
    if precheck_flags.is_empty() && !matches!(category_id, 10..=18) {
        return None;
    }

    Some(AuditInput {
        parent_id: doc_id,
        category_id,
        category_name,
        sentence: preview(&sentence, 300),
        prerequisites: preview(&prerequisites, 700),
        sub_questions,
        precheck_flags,
    })
}

fn precheck_flags(
    category_id: u32,
    sentence: &str,
    prerequisites: &str,
    subs: &[AuditSubQuestion],
) -> Vec<String> {
    let mut flags = Vec::new();
    let text = format!(
        "{}\n{}\n{}",
        sentence,
        prerequisites,
        subs.iter()
            .map(|s| format!("{}\n{}", s.sentence, s.options.join("\n")))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let kanji_count = text.chars().filter(|c| is_kanji(*c)).count();
    if kanji_count >= 18 {
        flags.push(format!("kanji_count={}", kanji_count));
    }
    if ["会議", "上司", "部下", "書類", "報告", "提出", "確認", "連絡", "資料"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        flags.push("business_or_abstract_context".to_string());
    }
    if matches!(category_id, 14..=17)
        && !["男", "女", "A：", "B：", "A:", "B:", "先生", "学生"]
            .iter()
            .any(|needle| prerequisites.contains(needle) || sentence.contains(needle))
    {
        flags.push("listening_context_check".to_string());
    }
    if subs.iter().any(|s| {
        s.options.len() == 4
            && s.options
                .iter()
                .map(|o| o.chars().count())
                .max()
                .unwrap_or(0)
                >= 14
    }) {
        flags.push("long_options".to_string());
    }
    flags
}

fn build_prompt(batch: &[AuditInput]) -> String {
    serde_json::to_string(&json!(batch)).unwrap_or_else(|_| "[]".to_string())
}

fn parse_decisions(text: &str) -> Result<Vec<LlmDecision>, String> {
    let cleaned = strip_code_fence(text.trim());
    let value: serde_json::Value =
        serde_json::from_str(cleaned).map_err(|e| format!("invalid decision JSON: {}", e))?;
    let rows = value
        .as_array()
        .ok_or_else(|| "decision JSON must be an array".to_string())?;
    rows.iter()
        .cloned()
        .map(|row| serde_json::from_value(row).map_err(|e| format!("invalid row: {}", e)))
        .collect()
}

fn validate_decisions(
    batch: &[AuditInput],
    decisions: Vec<LlmDecision>,
    model: &str,
) -> Vec<ValidatedDecision> {
    let requested: BTreeSet<&str> = batch.iter().map(|i| i.parent_id.as_str()).collect();
    decisions
        .into_iter()
        .map(|row| {
            let (status, note) = if !requested.contains(row.parent_id.as_str()) {
                ("invalid_parent_id", "response parent_id is not in request batch")
            } else {
                match row.decision.as_str() {
                    "pass" => ("valid_pass", "active"),
                    "quarantine" if row.confidence >= 0.70 => {
                        ("valid_quarantine_candidate", "safe to soft quarantine")
                    }
                    "quarantine" => ("valid_human_review", "low confidence quarantine"),
                    "needs_human_review" => ("valid_human_review", "needs human review"),
                    _ => ("invalid", "unknown decision"),
                }
            };
            ValidatedDecision {
                parent_id: row.parent_id,
                decision: row.decision,
                confidence: row.confidence,
                flags: row.flags,
                reason: row.reason,
                model: model.to_string(),
                validation_status: status.to_string(),
                validation_note: note.to_string(),
            }
        })
        .collect()
}

async fn apply_quality_status(
    db: &firestore::FirestoreDb,
    by_id: &HashMap<String, serde_json::Value>,
    row: &ValidatedDecision,
) -> Result<(), String> {
    let Some(current) = by_id.get(&row.parent_id) else {
        return Err(format!("doc not found: {}", row.parent_id));
    };
    let mut new_doc = current.clone();
    let status = if row.validation_status == "valid_quarantine_candidate" {
        "quarantine"
    } else {
        "needs_human_review"
    };
    if let Some(obj) = new_doc.as_object_mut() {
        obj.insert(
            "quality_status".to_string(),
            serde_json::Value::String(status.to_string()),
        );
        obj.insert(
            "quality_source".to_string(),
            serde_json::Value::String("n5_llm_quality_audit".to_string()),
        );
        obj.insert(
            "quality_flags".to_string(),
            serde_json::Value::Array(
                row.flags
                    .iter()
                    .map(|flag| serde_json::Value::String(flag.clone()))
                    .collect(),
            ),
        );
        obj.insert(
            "quality_reason".to_string(),
            serde_json::Value::String(row.reason.clone()),
        );
        obj.insert(
            "quality_reviewed_at".to_string(),
            serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
        );
    }
    db.fluent()
        .update()
        .in_col("questions")
        .document_id(&row.parent_id)
        .object(&new_doc)
        .execute::<serde_json::Value>()
        .await
        .map(|_| ())
        .map_err(|e| format!("update {} failed: {:?}", row.parent_id, e))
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

fn read_done_ids() -> BTreeSet<String> {
    read_latest_results()
        .into_values()
        .filter(|row| row.validation_status != "invalid")
        .map(|row| row.parent_id)
        .collect()
}

fn read_latest_results() -> BTreeMap<String, ValidatedDecision> {
    let Ok(file) = fs::File::open("reports/n5_llm_quality_results.jsonl") else {
        return BTreeMap::new();
    };
    let mut latest = BTreeMap::new();
    for line in BufReader::new(file).lines().map_while(Result::ok) {
        if let Ok(row) = serde_json::from_str::<ValidatedDecision>(&line) {
            latest.insert(row.parent_id.clone(), row);
        }
    }
    latest
}

fn open_results_writer() -> Result<BufWriter<fs::File>, String> {
    fs::create_dir_all("reports").map_err(|e| e.to_string())?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open("reports/n5_llm_quality_results.jsonl")
        .map_err(|e| e.to_string())?;
    Ok(BufWriter::new(file))
}

fn write_summary(input_count: usize, already_done: usize, processed_now: usize) -> Result<(), String> {
    let mut latest = BTreeMap::new();
    if let Ok(file) = fs::File::open("reports/n5_llm_quality_results.jsonl") {
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(row) = serde_json::from_str::<ValidatedDecision>(&line) else {
                continue;
            };
            latest.insert(row.parent_id.clone(), row);
        }
    }
    let mut by_decision = BTreeMap::new();
    let mut by_validation_status = BTreeMap::new();
    for row in latest.values() {
        *by_decision.entry(row.decision.clone()).or_insert(0) += 1;
        *by_validation_status
            .entry(row.validation_status.clone())
            .or_insert(0) += 1;
    }
    let summary = Summary {
        generated_at: chrono::Utc::now().to_rfc3339(),
        input_count,
        already_done,
        processed_now,
        output_count: latest.len(),
        by_decision,
        by_validation_status,
    };
    let json = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
    fs::write("reports/n5_llm_quality_summary.json", json).map_err(|e| e.to_string())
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

fn is_kanji(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

fn arg_usize(name: &str) -> Option<usize> {
    let args: Vec<String> = env::args().collect();
    args.windows(2)
        .find(|window| window[0] == name)
        .and_then(|window| window[1].parse().ok())
}

fn strip_code_fence(s: &str) -> &str {
    let fenced = s.strip_prefix("```json").or_else(|| s.strip_prefix("```"));
    if let Some(fenced) = fenced {
        return fenced.strip_suffix("```").unwrap_or(fenced).trim();
    }
    s
}

fn preview(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
