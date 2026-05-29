//! Firestore の既存 questions を読み取り、生成改善前の棚卸しレポートを作る。
//!
//! 読み取り専用。既存データを以下の用途に整理する:
//! - level/category 別の母数と構造不備の分布
//! - exact/canonical 類似候補の検出
//! - 次回生成時に anti-dup / few-shot / regression fixture として使える JSONL

use chrono::Utc;
use futures_util::StreamExt;
use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::{env, fs};
use unicode_normalization::UnicodeNormalization;

#[path = "dedup_common.rs"]
mod dedup_common;
mod utils;

use crate::dedup_common::{KeySkipReason, SubLike, dedup_key};

#[derive(Deserialize, Debug)]
struct RestDocument {
    name: String,
    #[serde(default)]
    fields: serde_json::Value,
    #[serde(rename = "createTime")]
    create_time: String,
}

#[derive(Deserialize, Debug)]
struct RestListResponse {
    #[serde(default)]
    documents: Vec<RestDocument>,
    #[serde(rename = "nextPageToken", default)]
    next_page_token: Option<String>,
}

#[derive(Default, Serialize)]
struct CategoryStats {
    level_id: u32,
    level_name: String,
    category_id: u32,
    category_name: String,
    parents: usize,
    sub_questions: usize,
    missing_prerequisites_for_long_form: usize,
    invalid_option_count: usize,
    answer_not_in_options: usize,
    numeric_placeholder_options: usize,
    duplicate_options: usize,
    kanji_reading_without_kanji: usize,
}

#[derive(Serialize)]
struct Summary {
    generated_at: String,
    source: String,
    total_parents: usize,
    total_sub_questions: usize,
    categories: Vec<CategoryStats>,
    category_id_raw_samples: Vec<serde_json::Value>,
    exact_dedup_groups: usize,
    canonical_similarity_groups: usize,
    top_canonical_groups: Vec<SimilarityGroup>,
}

#[derive(Serialize)]
struct SimilarityGroup {
    key: String,
    count: usize,
    samples: Vec<CorpusRow>,
}

#[derive(Clone, Serialize)]
struct CorpusRow {
    parent_id: String,
    sub_idx: usize,
    level_id: u32,
    level_name: String,
    category_id: u32,
    category_name: String,
    quality_status: Option<String>,
    quality_source: Option<String>,
    quality_reason: Option<String>,
    sentence: String,
    prerequisites_preview: String,
    options: Vec<(String, String)>,
    answer: String,
    answer_value: String,
    exact_key: Option<String>,
    canonical_key: String,
    create_time: String,
}

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let project_id = match env::var("PROJECT_ID") {
        Ok(id) => id,
        Err(_) => {
            error!("PROJECT_ID must be set");
            return;
        }
    };
    let token = match get_access_token() {
        Ok(t) => t,
        Err(e) => {
            error!("gcloud auth print-access-token failed: {}", e);
            return;
        }
    };

    info!("=== export_firestore_corpus ===");
    info!("Firestore questions を読み取り専用で取得中...");

    let docs = match fetch_all_questions_rest(&project_id, &token).await {
        Ok(d) => d,
        Err(e) => {
            warn!("REST fetch failed: {}", e);
            warn!("Firestore SDK/ADC 経路にフォールバックします");
            match fetch_all_questions_sdk(&project_id).await {
                Ok(d) => d,
                Err(e2) => {
                    error!("fetch_all_questions failed: {}", e2);
                    return;
                }
            }
        }
    };
    info!("取得完了: {} parents", docs.len());

    let mut stats: BTreeMap<(u32, u32, String), CategoryStats> = BTreeMap::new();
    let mut rows: Vec<CorpusRow> = Vec::new();
    let mut exact_groups: HashMap<String, usize> = HashMap::new();
    let mut canonical_groups: HashMap<String, Vec<CorpusRow>> = HashMap::new();
    let mut category_id_raw_samples: Vec<serde_json::Value> = Vec::new();

    for doc in &docs {
        let fields = &doc.fields;
        let parent_id = extract_string(fields, "id")
            .unwrap_or_else(|| doc.name.rsplit('/').next().unwrap_or("").to_string());
        let level_id = extract_int(fields, "level_id").unwrap_or(0) as u32;
        let level_name =
            extract_string(fields, "level_name").unwrap_or_else(|| format!("N{}", level_id));
        let category_id = extract_int(fields, "category_id").unwrap_or(0) as u32;
        if category_id == 0 && category_id_raw_samples.len() < 20 {
            category_id_raw_samples.push(
                fields
                    .get("category_id")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        let category_name = extract_string(fields, "category_name").unwrap_or_default();
        let quality_status = extract_string(fields, "quality_status");
        let quality_source = extract_string(fields, "quality_source");
        let quality_reason = extract_string(fields, "quality_reason");
        let parent_sentence = extract_string(fields, "sentence").unwrap_or_default();
        let parent_prereq = extract_string(fields, "prerequisites").unwrap_or_default();

        let stat_key = (level_id, category_id, category_name.clone());
        let stat = stats.entry(stat_key).or_insert_with(|| CategoryStats {
            level_id,
            level_name: level_name.clone(),
            category_id,
            category_name: category_name.clone(),
            ..CategoryStats::default()
        });
        stat.parents += 1;

        let subs_arr = extract_array(fields, "sub_questions");
        for (idx, sub_mv) in subs_arr.iter().enumerate() {
            stat.sub_questions += 1;
            let sub_fields = sub_mv
                .get("mapValue")
                .and_then(|m| m.get("fields"))
                .cloned()
                .unwrap_or_else(|| sub_mv.clone());

            let sentence = extract_string(&sub_fields, "sentence").unwrap_or_default();
            let sub_prereq = extract_string(&sub_fields, "prerequisites").unwrap_or_default();
            let answer = extract_string(&sub_fields, "answer").unwrap_or_default();
            let options = extract_options(&sub_fields);

            if options.len() != 4 {
                stat.invalid_option_count += 1;
            }
            if has_duplicate_option_values(&options) {
                stat.duplicate_options += 1;
            }
            if category_id == 2 && !contains_kanji(&sentence) {
                stat.kanji_reading_without_kanji += 1;
            }
            if matches!(category_id, 10..=17)
                && parent_prereq.trim().is_empty()
                && sub_prereq.trim().is_empty()
                && parent_sentence.chars().count() <= 40
                && sentence.chars().count() <= 40
            {
                stat.missing_prerequisites_for_long_form += 1;
            }

            let exact_key = match dedup_key(
                level_id,
                &SubLike {
                    options: options.clone(),
                    answer: answer.clone(),
                },
            ) {
                Ok(k) => {
                    *exact_groups.entry(k.clone()).or_insert(0) += 1;
                    Some(k)
                }
                Err(KeySkipReason::NumericPlaceholder) => {
                    stat.numeric_placeholder_options += 1;
                    None
                }
                Err(KeySkipReason::AnswerNotInOptions) => {
                    stat.answer_not_in_options += 1;
                    None
                }
            };

            let answer_value = options
                .iter()
                .find(|(k, _)| k == &answer)
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            let canonical_key = canonical_similarity_key(
                level_id,
                category_id,
                &parent_sentence,
                &sentence,
                &options,
                &answer_value,
            );

            let row = CorpusRow {
                parent_id: parent_id.clone(),
                sub_idx: idx,
                level_id,
                level_name: level_name.clone(),
                category_id,
                category_name: category_name.clone(),
                quality_status: quality_status.clone(),
                quality_source: quality_source.clone(),
                quality_reason: quality_reason.clone(),
                sentence,
                prerequisites_preview: preview(
                    if sub_prereq.trim().is_empty() {
                        &parent_prereq
                    } else {
                        &sub_prereq
                    },
                    160,
                ),
                options,
                answer,
                answer_value,
                exact_key,
                canonical_key: canonical_key.clone(),
                create_time: doc.create_time.clone(),
            };
            canonical_groups
                .entry(canonical_key)
                .or_default()
                .push(row.clone());
            rows.push(row);
        }
    }

    let exact_dedup_groups = exact_groups.values().filter(|&&n| n > 1).count();

    let mut canonical_dup_groups: Vec<SimilarityGroup> = canonical_groups
        .into_iter()
        .filter_map(|(key, group_rows)| {
            if group_rows.len() <= 1 {
                return None;
            }
            let count = group_rows.len();
            Some(SimilarityGroup {
                key,
                count,
                samples: group_rows.into_iter().take(5).collect(),
            })
        })
        .collect();
    canonical_dup_groups.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));

    let summary = Summary {
        generated_at: Utc::now().to_rfc3339(),
        source: format!("firestore:{}/(default)", project_id),
        total_parents: docs.len(),
        total_sub_questions: rows.len(),
        categories: stats.into_values().collect(),
        category_id_raw_samples,
        exact_dedup_groups,
        canonical_similarity_groups: canonical_dup_groups.len(),
        top_canonical_groups: canonical_dup_groups.into_iter().take(100).collect(),
    };

    if let Err(e) = write_outputs(&summary, &rows) {
        error!("write outputs failed: {}", e);
        return;
    }

    info!("=== Summary ===");
    info!("total_parents:              {}", summary.total_parents);
    info!(
        "total_sub_questions:        {}",
        summary.total_sub_questions
    );
    info!("categories:                 {}", summary.categories.len());
    info!("exact_dedup_groups:         {}", summary.exact_dedup_groups);
    info!(
        "canonical_similarity_groups:{}",
        summary.canonical_similarity_groups
    );
    info!("出力: reports/firestore_corpus_summary.json");
    info!("出力: reports/firestore_corpus_rows.jsonl");
}

fn write_outputs(summary: &Summary, rows: &[CorpusRow]) -> Result<(), String> {
    let out_dir = PathBuf::from("reports");
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;

    let summary_path = out_dir.join("firestore_corpus_summary.json");
    let summary_json = serde_json::to_string_pretty(summary).map_err(|e| e.to_string())?;
    fs::write(&summary_path, summary_json).map_err(|e| e.to_string())?;

    let rows_path = out_dir.join("firestore_corpus_rows.jsonl");
    let mut rows_out = String::new();
    for row in rows {
        rows_out.push_str(&serde_json::to_string(row).map_err(|e| e.to_string())?);
        rows_out.push('\n');
    }
    fs::write(&rows_path, rows_out).map_err(|e| e.to_string())?;

    Ok(())
}

fn canonical_similarity_key(
    level_id: u32,
    category_id: u32,
    parent_sentence: &str,
    sub_sentence: &str,
    options: &[(String, String)],
    answer_value: &str,
) -> String {
    let mut option_values: Vec<String> = options.iter().map(|(_, v)| canonical_text(v)).collect();
    option_values.sort();
    format!(
        "L{}|C{}|P{}|S{}|O{}|A{}",
        level_id,
        category_id,
        canonical_text(parent_sentence),
        canonical_text(sub_sentence),
        option_values.join(","),
        canonical_text(answer_value),
    )
}

fn canonical_text(s: &str) -> String {
    s.nfkc()
        .flat_map(|c| c.to_lowercase())
        .filter_map(|c| {
            if c.is_whitespace() || is_ignored_punct(c) {
                None
            } else if ('ァ'..='ヶ').contains(&c) {
                // カタカナ/ひらがな揺れだけ吸収。漢字->かな変換は辞書なしでは行わない。
                char::from_u32(c as u32 - 0x60)
            } else {
                Some(c)
            }
        })
        .collect()
}

fn is_ignored_punct(c: char) -> bool {
    matches!(
        c,
        '。' | '、'
            | ','
            | '.'
            | '，'
            | '．'
            | '！'
            | '!'
            | '？'
            | '?'
            | '「'
            | '」'
            | '『'
            | '』'
            | '（'
            | '）'
            | '('
            | ')'
            | '【'
            | '】'
            | '['
            | ']'
            | '・'
            | ':'
            | '：'
            | ';'
            | '；'
            | '＿'
            | '_'
            | '★'
    )
}

fn has_duplicate_option_values(options: &[(String, String)]) -> bool {
    let mut seen = std::collections::HashSet::new();
    options
        .iter()
        .any(|(_, v)| !seen.insert(v.trim().to_string()))
}

fn contains_kanji(s: &str) -> bool {
    s.chars().any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c))
}

fn preview(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn get_access_token() -> Result<String, String> {
    let output = std::process::Command::new("gcloud")
        .args(["auth", "print-access-token"])
        .output()
        .map_err(|e| format!("failed to execute gcloud: {}", e))?;
    if !output.status.success() {
        return Err(format!("gcloud exit status: {}", output.status));
    }
    let s = String::from_utf8(output.stdout).map_err(|e| format!("invalid utf8: {}", e))?;
    Ok(s.trim().to_string())
}

async fn fetch_all_questions_rest(
    project_id: &str,
    initial_token: &str,
) -> Result<Vec<RestDocument>, String> {
    let client = reqwest::Client::new();
    let mut out: Vec<RestDocument> = Vec::new();
    let mut page_token: Option<String> = None;
    let mut token = initial_token.to_string();
    let base_url = format!(
        "https://firestore.googleapis.com/v1/projects/{}/databases/(default)/documents/questions",
        project_id
    );

    loop {
        let mut req = client
            .get(&base_url)
            .bearer_auth(&token)
            .query(&[("pageSize", "300")]);
        if let Some(t) = &page_token {
            req = req.query(&[("pageToken", t.as_str())]);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("HTTP send failed: {:?}", e))?;

        let status = resp.status();
        if status.as_u16() == 401 {
            warn!("401 Unauthorized — gcloud token を再取得して retry");
            token = get_access_token().map_err(|e| format!("token refresh failed: {}", e))?;
            continue;
        }
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("Firestore returned HTTP {}: {}", status, body));
        }

        let body: RestListResponse = resp
            .json()
            .await
            .map_err(|e| format!("JSON parse failed: {:?}", e))?;
        out.extend(body.documents);
        match body.next_page_token {
            Some(ref t) if !t.is_empty() => {
                page_token = Some(t.clone());
            }
            _ => break,
        }
        info!("  取得中... {} docs", out.len());
    }

    Ok(out)
}

async fn fetch_all_questions_sdk(project_id: &str) -> Result<Vec<RestDocument>, String> {
    let db = firestore::FirestoreDb::new(project_id)
        .await
        .map_err(|e| format!("FirestoreDb::new failed: {:?}", e))?;
    let mut stream = db
        .fluent()
        .list()
        .from("questions")
        .obj::<serde_json::Value>()
        .stream_all()
        .await
        .map_err(|e| format!("stream_all failed: {:?}", e))?;

    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        let fields = item;
        let name = extract_string(&fields, "id").unwrap_or_default();
        out.push(RestDocument {
            name,
            fields,
            create_time: String::new(),
        });
        if out.len() % 1000 == 0 {
            info!("  SDK取得中... {} docs", out.len());
        }
    }
    Ok(out)
}

fn extract_string(fields: &serde_json::Value, key: &str) -> Option<String> {
    let value = fields.get(key)?;
    if let Some(s) = value.get("stringValue").and_then(|v| v.as_str()) {
        return Some(s.to_string());
    }
    value.as_str().map(|s| s.to_string())
}

fn extract_int(fields: &serde_json::Value, key: &str) -> Option<i64> {
    let value = fields.get(key)?;
    if let Some(n) = value.get("integerValue").and_then(|v| v.as_str()) {
        return n.parse().ok();
    }
    if let Some(s) = value.get("stringValue").and_then(|v| v.as_str()) {
        return s.parse().ok();
    }
    if let Some(s) = value.as_str() {
        return s.parse().ok();
    }
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| value.as_f64().map(|n| n as i64))
}

fn extract_array(fields: &serde_json::Value, key: &str) -> Vec<serde_json::Value> {
    let Some(value) = fields.get(key) else {
        return Vec::new();
    };
    if let Some(arr) = value.as_array() {
        return arr.clone();
    }
    value
        .get("arrayValue")
        .and_then(|v| v.get("values"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
}

fn extract_options(sub_fields: &serde_json::Value) -> Vec<(String, String)> {
    let values = extract_array(sub_fields, "select_answer");
    values
        .iter()
        .filter_map(|opt| {
            let of = opt
                .get("mapValue")
                .and_then(|m| m.get("fields"))
                .unwrap_or(opt);
            let k = extract_string(of, "key")?;
            let v = extract_string(of, "value")?;
            Some((k, v))
        })
        .collect()
}
