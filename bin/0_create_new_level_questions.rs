//! Generate a clean replacement question set under output/new_level.
//!
//! This command does not touch the current production pipeline output. It creates
//! one raw JSON file per level/category so the set can be validated before any
//! Firestore replacement.

use std::{env, path::PathBuf, time::Instant};

use log::{error, info, warn};

mod utils;

const QUESTIONS_PER_CATEGORY: usize = 10;

const STANDARD_CATS: &[(&str, &[(u32, &str)])] = &[
    (
        "n1",
        &[
            (2, "漢字読み"),
            (3, "表記"),
            (4, "語形成"),
            (5, "文脈規定"),
            (6, "言い換え類義"),
            (7, "用法"),
            (8, "文の文法1 (文法形式の判断)"),
            (9, "文の文法2 (文の組み立て)"),
            (10, "文章の文法"),
            (11, "内容理解 (短文)"),
            (12, "内容理解 (中文)"),
            (13, "統合理解"),
            (14, "主張理解 (長文)"),
            (15, "情報検索"),
            (17, "課題理解"),
            (18, "ポイント理解"),
            (19, "概要理解"),
            (20, "即時応答"),
            (22, "発話表現"),
        ],
    ),
    (
        "n2",
        &[
            (2, "漢字読み"),
            (3, "表記"),
            (4, "語形成"),
            (5, "文脈規定"),
            (6, "言い換え類義"),
            (7, "用法"),
            (8, "文の文法1 (文法形式の判断)"),
            (9, "文の文法2 (文の組み立て)"),
            (10, "文章の文法"),
            (11, "内容理解 (短文)"),
            (12, "内容理解 (中文)"),
            (13, "統合理解"),
            (14, "主張理解 (長文)"),
            (15, "情報検索"),
            (17, "課題理解"),
            (18, "ポイント理解"),
            (19, "概要理解"),
            (20, "即時応答"),
        ],
    ),
    (
        "n3",
        &[
            (2, "漢字読み"),
            (3, "表記"),
            (4, "文脈規定"),
            (5, "言い換え類義"),
            (6, "用法"),
            (8, "文の文法1 (文法形式の判断)"),
            (9, "文の文法2 (文の組み立て)"),
            (10, "文章の文法"),
            (11, "内容理解 (短文)"),
            (12, "内容理解 (中文)"),
            (13, "内容理解 (長文)"),
            (14, "情報検索"),
            (16, "課題理解"),
            (17, "ポイント理解"),
            (18, "概要理解"),
            (19, "発話表現"),
            (20, "即時応答"),
        ],
    ),
    (
        "n4",
        &[
            (2, "漢字読み"),
            (3, "表記"),
            (4, "文脈規定"),
            (5, "言い換え類義"),
            (6, "用法"),
            (8, "文の文法1 (文法形式の判断)"),
            (9, "文の文法2 (文の組み立て)"),
            (10, "文章の文法"),
            (11, "内容理解 (短文)"),
            (12, "内容理解 (中文)"),
            (13, "情報検索"),
            (15, "課題理解"),
            (16, "ポイント理解"),
            (17, "概要理解"),
            (18, "発話表現"),
            (19, "即時応答"),
        ],
    ),
    (
        "n5",
        &[
            (2, "漢字読み"),
            (3, "表記"),
            (4, "文脈規定"),
            (5, "言い換え類義"),
            (6, "用法"),
            (8, "文の文法1 (文法形式の判断)"),
            (9, "文の文法2 (文の組み立て)"),
            (10, "文章の文法"),
            (11, "内容理解 (短文)"),
            (12, "内容理解 (中文)"),
            (13, "情報検索"),
            (15, "課題理解"),
            (16, "ポイント理解"),
            (17, "概要理解"),
            (18, "発話表現"),
            (19, "即時応答"),
        ],
    ),
];

#[tokio::main]
async fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let start = Instant::now();
    let request_interval_secs: u64 = env::var("REQUEST_INTERVAL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(10);
    let max_retries: u32 = env::var("MAX_RETRIES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2);
    let per_category = env::var("NEW_LEVEL_PER_CATEGORY")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(QUESTIONS_PER_CATEGORY);
    let batch_size_override = env::var("NEW_LEVEL_BATCH_SIZE")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|v| *v > 0);
    let level_filter = env::var("NEW_LEVEL_LEVEL").ok().map(|v| v.to_lowercase());
    let category_filter = env::var("NEW_LEVEL_CATEGORY_ID")
        .ok()
        .and_then(|v| v.parse::<u32>().ok());

    let (key, primary_model, fallback_model) = utils::get_key_and_models();
    let out_root = PathBuf::from("output").join("new_level").join("questions");
    let mut success = 0usize;
    let mut skipped = 0usize;
    let mut failed = 0usize;

    info!(
        "=== create_new_level_questions === per_category={}, primary={}, fallback={}, interval={}s",
        per_category, primary_model, fallback_model, request_interval_secs
    );

    for &(level, cats) in STANDARD_CATS {
        if level_filter.as_deref().is_some_and(|wanted| wanted != level) {
            continue;
        }
        let level_upper = level.to_uppercase();
        let level_dir = out_root.join(level);
        if let Err(e) = utils::ensure_dir(&level_dir) {
            error!("[{}] output dir failed: {}", level, e);
            failed += cats.len();
            continue;
        }
        let prompt_base = match build_prompt_base(level) {
            Ok(prompt) => prompt,
            Err(e) => {
                error!("[{}] prompt build failed: {}", level, e);
                failed += cats.len();
                continue;
            }
        };
        let system_instruction = utils::SYSTEM_INSTRUCTION;

        for &(cat_id, cat_name) in cats {
            if category_filter.is_some_and(|wanted| wanted != cat_id) {
                continue;
            }
            let path = level_dir.join(format!("cat_{:02}_{}.json", cat_id, safe_filename(cat_name)));
            let mut existing_rows = read_existing_array(&path);
            if existing_rows.len() >= per_category {
                info!(
                    "[{}/{}] existing file has enough rows, skip: {}",
                    level,
                    cat_id,
                    path.display()
                );
                skipped += 1;
                continue;
            }
            while existing_rows.len() < per_category {
                let effective_batch_size =
                    batch_size_override.unwrap_or_else(|| default_batch_size(cat_id));
                let request_count = effective_batch_size.min(per_category - existing_rows.len());
                let prompt = build_prompt(
                    &prompt_base,
                    &level_upper,
                    level,
                    cat_id,
                    cat_name,
                    request_count,
                );
                info!(
                    "[{}/{} {}] generating batch {} complete questions ({}/{})",
                    level,
                    cat_id,
                    cat_name,
                    request_count,
                    existing_rows.len(),
                    per_category
                );

                let result = utils::request_with_fallback(
                    &key,
                    &primary_model,
                    &fallback_model,
                    &prompt,
                    system_instruction,
                    max_retries,
                )
                .await;

                match result {
                    Some((text, used_model)) => {
                        let cleaned = utils::remove_ai_json_syntax(&text);
                        match serde_json::from_str::<serde_json::Value>(&cleaned) {
                            Ok(mut value) => {
                                annotate_generated_by(&mut value, &used_model);
                                if let Some(rows) = value.as_array_mut() {
                                    existing_rows.append(rows);
                                    if existing_rows.len() > per_category {
                                        existing_rows.truncate(per_category);
                                    }
                                    match serde_json::to_string_pretty(&existing_rows) {
                                        Ok(json) => utils::write_file(path.clone(), &json),
                                        Err(e) => warn!("[{}/{}] serialize failed: {}", level, cat_id, e),
                                    }
                                    success += 1;
                                } else {
                                    warn!("[{}/{}] JSON root is not array", level, cat_id);
                                    failed += 1;
                                    break;
                                }
                            }
                            Err(e) => {
                                warn!("[{}/{}] invalid JSON: {}", level, cat_id, e);
                                let err_path = level_dir.join(format!(
                                    "cat_{:02}_{}_invalid_{}.txt",
                                    cat_id,
                                    safe_filename(cat_name),
                                    chrono::Utc::now().timestamp_millis()
                                ));
                                utils::write_file(err_path, &cleaned);
                                failed += 1;
                                break;
                            }
                        }
                    }
                    None => {
                        failed += 1;
                        break;
                    }
                }

                tokio::time::sleep(std::time::Duration::from_secs(request_interval_secs)).await;
            }
        }
    }

    info!(
        "done: success={}, skipped={}, failed={}, elapsed={:?}",
        success,
        skipped,
        failed,
        start.elapsed()
    );
}

fn build_prompt_base(level: &str) -> Result<String, String> {
    let prompt_dir = PathBuf::from(utils::PROMPT_DIR);
    let level_dir = prompt_dir.join(level);
    let files = [
        prompt_dir.join("create-question_to_json.md"),
        prompt_dir.join("base-info.md"),
        level_dir.join("ja-question.md"),
        level_dir.join("ja-categories.md"),
        level_dir.join("ja-answer.md"),
        level_dir.join("ja-hint.md"),
        level_dir.join("ja-select.md"),
    ];

    let mut parts = Vec::new();
    for file in files {
        if !file.exists() {
            let filename = file.file_name().unwrap_or_default().to_string_lossy();
            if filename.starts_with("ja-answer")
                || filename.starts_with("ja-hint")
                || filename.starts_with("ja-select")
            {
                continue;
            }
            return Err(format!("required prompt missing: {}", file.display()));
        }
        parts.push(std::fs::read_to_string(&file).map_err(|e| format!("{}: {}", file.display(), e))?);
    }

    Ok(parts
        .join("\n\n")
        .replace("**LEVEL**", &format!("**{}**", level.to_uppercase())))
}

fn build_prompt(
    prompt_base: &str,
    level_upper: &str,
    level_lower: &str,
    cat_id: u32,
    cat_name: &str,
    count: usize,
) -> String {
    let seed: u32 = rand::random();
    format!(
        r#"{prompt_base}

---

今回の生成対象は次の1カテゴリだけです。

- レベル: {level_upper}
- level_name: "{level_lower}"
- category_id: "{cat_id}"
- category_name: "{cat_name}"
- 必須件数: {count}問

必ず {count} 個の親 Question を出力してください。各 Question は単独で出題可能な完全な問題にしてください。
他カテゴリの問題、未完成問題、選択肢不足、答え不明、本文不足、台本不足は出力しないでください。

NewLevel 置き換え候補の初期セットなので、量より品質を優先してください。
同じ文型・同じ語彙・同じ選択肢セットの微差重複は禁止です。
sub_questions[].sentence は必ず具体的な設問文を入れてください。空文字は禁止です。

{extra_contract}

カテゴリID 9「文の文法2」の場合:
- quality_meta.completed_sentence と quality_meta.star_term を必ず入れる
- prerequisites に完成文や星の語句を書かない
- answer は quality_meta.star_term と同じ select_answer.value の key にする

多様性シード: {seed}

JSON配列のみを出力してください。"#,
        extra_contract = category_extra_contract(level_upper, cat_id, cat_name),
    )
}

fn category_extra_contract(level_upper: &str, _cat_id: u32, cat_name: &str) -> String {
    let mut lines = Vec::new();
    if level_upper == "N5" {
        lines.push("N5では、読ませる漢字問題以外はひらがな中心にしてください。読解本文・聴解台本・選択肢で漢字を多用しないでください。".to_string());
        lines.push("N5では会社・会議・書類・上司・部下などのビジネス場面を避け、家族・学校・店・駅・友だちなど身近な場面にしてください。".to_string());
    } else if level_upper == "N4" {
        lines.push("N4では漢字を使いすぎず、初級後半として自然な短い文を中心にしてください。長い本文でも未習漢字語の連続は避けてください。".to_string());
    }
    if cat_name.contains("課題理解")
        || cat_name.contains("ポイント理解")
        || cat_name.contains("概要理解")
    {
        lines.push("聴解カテゴリでは prerequisites に必ず会話台本または明確な状況説明を入れてください。会話台本は「男：」「女：」または「A：」「B：」で発話者を明示してください。".to_string());
        lines.push("聴解カテゴリで prerequisites が空、または「次の問題を聞いて」だけの問題は禁止です。".to_string());
    }
    if cat_name.contains("発話表現") || cat_name.contains("発話表明") {
        lines.push("発話表現カテゴリでは prerequisites に必ず具体的な場面・状況を入れてください。例: 「友だちの家で」「駅で」「店で」「先生に聞くとき」。".to_string());
        lines.push("発話表現カテゴリの選択肢は、その場面で実際に言う発話文にしてください。".to_string());
    }
    if cat_name.contains("内容理解")
        || cat_name.contains("情報検索")
        || cat_name.contains("統合理解")
        || cat_name.contains("主張理解")
    {
        lines.push("読解カテゴリでは prerequisites に本文を必ず入れ、正解は本文から直接分かる内容にしてください。".to_string());
    }
    lines.join("\n")
}

fn annotate_generated_by(value: &mut serde_json::Value, model: &str) {
    if let Some(rows) = value.as_array_mut() {
        for row in rows {
            if let Some(obj) = row.as_object_mut() {
                obj.insert(
                    "generated_by".to_string(),
                    serde_json::Value::String(model.to_string()),
                );
            }
        }
    }
}

fn safe_filename(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect::<String>()
        .trim_matches('_')
        .to_lowercase()
}

fn default_batch_size(cat_id: u32) -> usize {
    match cat_id {
        // Reading / integrated / information-search prompts often include long texts.
        11..=15 => 2,
        // Listening / speaking prompts include scripts or situations.
        16..=22 => 4,
        // Vocabulary and grammar categories are short enough to request at once.
        _ => 10,
    }
}

fn read_existing_array(path: &PathBuf) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<serde_json::Value>(&text)
        .ok()
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
}
