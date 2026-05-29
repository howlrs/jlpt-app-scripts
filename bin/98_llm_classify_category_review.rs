//! category_review_llm_input.jsonl を Gemini でカテゴリ判定する読み取り専用ツール。
//!
//! 出力:
//! - reports/category_review_llm_results.jsonl
//! - reports/category_review_llm_summary.json
//!
//! オプション:
//! - --limit-batches N   先頭 N バッチだけ処理
//! - --batch-size N      1リクエストの件数 (default: 20)

use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::time::Duration;

mod utils;

#[derive(Clone, Debug, Deserialize, Serialize)]
struct CategoryDef {
    id: u32,
    name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct LlmInput {
    parent_id: String,
    level_id: u32,
    level_name: String,
    current_category_id: u32,
    current_category_name: String,
    allowed_categories: Vec<CategoryDef>,
    prerequisites_preview: String,
    samples: Vec<LlmSample>,
    instruction: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct LlmSample {
    sentence: String,
    options: Vec<String>,
    answer_value: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct LlmDecision {
    parent_id: String,
    decision: String,
    category_id: Option<u32>,
    category_name: Option<String>,
    confidence: f32,
    reason: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct ValidatedDecision {
    parent_id: String,
    decision: String,
    category_id: Option<u32>,
    category_name: Option<String>,
    confidence: f32,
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

    let batch_size = arg_usize("--batch-size").unwrap_or(20).max(1);
    let limit_batches = arg_usize("--limit-batches");
    let request_interval = env::var("LLM_REQUEST_INTERVAL")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(2);
    let max_retries = env::var("LLM_MAX_RETRIES")
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(0);

    let inputs = match read_inputs() {
        Ok(inputs) => inputs,
        Err(e) => {
            error!("{}", e);
            return;
        }
    };
    let done = read_done_ids();
    let pending: Vec<LlmInput> = inputs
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

    let mut processed_now = 0usize;
    for (batch_index, batch) in pending.chunks(batch_size).enumerate() {
        if limit_batches.is_some_and(|limit| batch_index >= limit) {
            break;
        }

        let prompt = build_prompt(batch);
        info!("batch {}: {} items", batch_index + 1, batch.len());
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
    info!("出力: reports/category_review_llm_results.jsonl");
    info!("集計: reports/category_review_llm_summary.json");
}

const SYSTEM: &str = r#"あなたはJLPT問題データの品質管理者です。
必ず有効なJSON配列だけを返してください。Markdownや説明文は禁止です。

各入力について、allowed_categories だけから最も妥当なカテゴリを1つ選んでください。
ただし、JLPTの実問題ではなく、試験制度・レベル差・カテゴリ説明・出題意図そのものを問うメタ問題なら decision="quarantine" とし、category_id/category_name は null にしてください。
判断不能なら decision="needs_human_review" とし、category_id/category_name は null にしてください。

出力要素の形式:
{
  "parent_id": "...",
  "decision": "category_update" | "quarantine" | "needs_human_review",
  "category_id": number | null,
  "category_name": string | null,
  "confidence": 0.0-1.0,
  "reason": "短い日本語の根拠"
}

注意:
- category_update の category_id/category_name は allowed_categories に存在する組み合わせだけ。
- 読解は本文/prerequisites を読む設問、聴解は会話・聞き取り場面、語彙文法は空欄補充・言い換え・用法などから判定。
- N1の「統合理解」は読解 id=13 と聴解 id=21 があるため、本文読解なら13、聞き取り/会話なら21。
- 確信が低いのに無理にカテゴリ更新しない。"#;

fn build_prompt(batch: &[LlmInput]) -> String {
    let compact: Vec<_> = batch
        .iter()
        .map(|input| {
            json!({
                "parent_id": input.parent_id,
                "level": input.level_name,
                "current_category": {
                    "id": input.current_category_id,
                    "name": input.current_category_name,
                },
                "allowed_categories": input.allowed_categories,
                "prerequisites": input.prerequisites_preview,
                "samples": input.samples,
            })
        })
        .collect();
    serde_json::to_string(&compact).unwrap_or_else(|_| "[]".to_string())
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
        .map(|row| {
            serde_json::from_value::<LlmDecision>(row)
                .map_err(|e| format!("invalid decision row: {}", e))
        })
        .collect()
}

fn validate_decisions(
    batch: &[LlmInput],
    decisions: Vec<LlmDecision>,
    model: &str,
) -> Vec<ValidatedDecision> {
    let by_parent: BTreeMap<&str, &LlmInput> = batch
        .iter()
        .map(|input| (input.parent_id.as_str(), input))
        .collect();
    let mut out = Vec::new();

    for mut decision in decisions {
        let Some(input) = by_parent.get(decision.parent_id.as_str()) else {
            out.push(to_validated(
                decision,
                model,
                "invalid_parent_id",
                "response parent_id is not in request batch",
            ));
            continue;
        };

        canonicalize_category_name(input, &mut decision);
        let (status, note) = validate_decision(input, &decision);
        out.push(to_validated(decision, model, status, note));
    }
    out
}

fn canonicalize_category_name(input: &LlmInput, decision: &mut LlmDecision) {
    if decision.decision != "category_update" {
        return;
    }
    let Some(id) = decision.category_id else {
        return;
    };
    if let Some(allowed) = input.allowed_categories.iter().find(|cat| cat.id == id) {
        decision.category_name = Some(allowed.name.clone());
    }
}

fn validate_decision(input: &LlmInput, decision: &LlmDecision) -> (&'static str, &'static str) {
    match decision.decision.as_str() {
        "category_update" => {
            let Some(id) = decision.category_id else {
                return ("invalid", "category_update missing category_id");
            };
            let Some(name) = decision.category_name.as_deref() else {
                return ("invalid", "category_update missing category_name");
            };
            let allowed = input
                .allowed_categories
                .iter()
                .any(|cat| cat.id == id && cat.name == name);
            if !allowed {
                return ("invalid", "category is not in allowed_categories");
            }
            if decision.confidence < 0.70 {
                return ("low_confidence", "confidence below update threshold");
            }
            ("valid_update_candidate", "safe to review for dry-run update")
        }
        "quarantine" => ("valid_quarantine_candidate", "candidate for non-JLPT quarantine"),
        "needs_human_review" => ("valid_human_review", "LLM could not decide safely"),
        _ => ("invalid", "unknown decision"),
    }
}

fn to_validated(
    decision: LlmDecision,
    model: &str,
    validation_status: &str,
    validation_note: &str,
) -> ValidatedDecision {
    ValidatedDecision {
        parent_id: decision.parent_id,
        decision: decision.decision,
        category_id: decision.category_id,
        category_name: decision.category_name,
        confidence: decision.confidence,
        reason: decision.reason,
        model: model.to_string(),
        validation_status: validation_status.to_string(),
        validation_note: validation_note.to_string(),
    }
}

fn read_inputs() -> Result<Vec<LlmInput>, String> {
    let path = PathBuf::from("reports/category_review_llm_input.jsonl");
    let file = fs::File::open(&path).map_err(|e| format!("open {} failed: {}", path.display(), e))?;
    let reader = BufReader::new(file);
    let mut inputs = Vec::new();
    for (line_no, line) in reader.lines().enumerate() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let input: LlmInput = serde_json::from_str(&line)
            .map_err(|e| format!("{}:{} invalid JSONL: {}", path.display(), line_no + 1, e))?;
        inputs.push(input);
    }
    Ok(inputs)
}

fn read_done_ids() -> BTreeSet<String> {
    let path = PathBuf::from("reports/category_review_llm_results.jsonl");
    let Ok(file) = fs::File::open(path) else {
        return BTreeSet::new();
    };
    let reader = BufReader::new(file);
    reader
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<ValidatedDecision>(&line).ok())
        .filter(|row| row.validation_status != "invalid")
        .map(|row| row.parent_id)
        .collect()
}

fn open_results_writer() -> Result<BufWriter<fs::File>, String> {
    fs::create_dir_all("reports").map_err(|e| e.to_string())?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open("reports/category_review_llm_results.jsonl")
        .map_err(|e| e.to_string())?;
    Ok(BufWriter::new(file))
}

fn write_summary(input_count: usize, already_done: usize, processed_now: usize) -> Result<(), String> {
    let path = PathBuf::from("reports/category_review_llm_results.jsonl");
    let mut by_decision = BTreeMap::new();
    let mut by_validation_status = BTreeMap::new();
    let mut latest_by_parent: BTreeMap<String, ValidatedDecision> = BTreeMap::new();
    if let Ok(file) = fs::File::open(path) {
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(row) = serde_json::from_str::<ValidatedDecision>(&line) else {
                continue;
            };
            latest_by_parent.insert(row.parent_id.clone(), row);
        }
    }
    let output_count = latest_by_parent.len();
    for row in latest_by_parent.into_values() {
        *by_decision.entry(row.decision).or_insert(0) += 1;
        *by_validation_status
            .entry(row.validation_status)
            .or_insert(0) += 1;
    }
    let summary = Summary {
        generated_at: chrono::Utc::now().to_rfc3339(),
        input_count,
        already_done,
        processed_now,
        output_count,
        by_decision,
        by_validation_status,
    };
    let json = serde_json::to_string_pretty(&summary).map_err(|e| e.to_string())?;
    fs::write("reports/category_review_llm_summary.json", json).map_err(|e| e.to_string())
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
