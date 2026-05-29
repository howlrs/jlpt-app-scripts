//! Generate a clean replacement question set under output/new_level.
//!
//! This command does not touch the current production pipeline output. It creates
//! one raw JSON file per level/category so the set can be validated before any
//! Firestore replacement.

use std::{env, path::PathBuf, time::Instant};

use log::{error, info, warn};

mod new_level_common;
mod quality_contracts;
mod utils;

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
    let per_category_override = env::var("NEW_LEVEL_PER_CATEGORY")
        .ok()
        .and_then(|v| v.parse().ok());
    let target_profile = env::var("NEW_LEVEL_TARGET_PROFILE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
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
        "=== create_new_level_questions === profile={}, override_per_category={:?}, expected_total={}, primary={}, fallback={}, interval={}s",
        target_profile.as_deref().unwrap_or("base"),
        per_category_override,
        new_level_common::expected_total(target_profile.as_deref(), per_category_override),
        primary_model,
        fallback_model,
        request_interval_secs
    );

    for &(level, cats) in new_level_common::STANDARD_CATS {
        if level_filter
            .as_deref()
            .is_some_and(|wanted| wanted != level)
        {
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
            let per_category = new_level_common::target_per_category(
                level,
                target_profile.as_deref(),
                per_category_override,
            );
            let path = level_dir.join(format!(
                "cat_{:02}_{}.json",
                cat_id,
                safe_filename(cat_name)
            ));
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
                        let cleaned =
                            repair_common_json_typos(&utils::remove_ai_json_syntax(&text));
                        match serde_json::from_str::<serde_json::Value>(&cleaned) {
                            Ok(mut value) => {
                                annotate_generated_by(&mut value, &used_model);
                                if let Some(rows) = value.as_array_mut() {
                                    let before = rows.len();
                                    let accepted = filter_acceptable_rows(
                                        rows,
                                        &existing_rows,
                                        level,
                                        cat_id,
                                        cat_name,
                                    );
                                    let rejected = before.saturating_sub(accepted.len());
                                    if rejected > 0 {
                                        warn!(
                                            "[{}/{}] rejected {} generated rows by quality contract",
                                            level,
                                            cat_id,
                                            rejected
                                        );
                                    }
                                    existing_rows.extend(accepted);
                                    if existing_rows.len() > per_category {
                                        existing_rows.truncate(per_category);
                                    }
                                    match serde_json::to_string_pretty(&existing_rows) {
                                        Ok(json) => utils::write_file(path.clone(), &json),
                                        Err(e) => {
                                            warn!("[{}/{}] serialize failed: {}", level, cat_id, e)
                                        }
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

fn filter_acceptable_rows(
    rows: &mut Vec<serde_json::Value>,
    existing_rows: &[serde_json::Value],
    level: &str,
    cat_id: u32,
    cat_name: &str,
) -> Vec<serde_json::Value> {
    let mut accepted = Vec::new();
    let mut seen_questions = existing_rows
        .iter()
        .filter_map(|row| serde_json::from_value::<utils::Question>(row.clone()).ok())
        .collect::<Vec<_>>();
    for mut row in rows.drain(..) {
        normalize_generated_metadata(&mut row, level, cat_id, cat_name);
        let question = match serde_json::from_value::<utils::Question>(row.clone()) {
            Ok(question) => question,
            Err(e) => {
                warn!("[{}/{}] generated row schema rejected: {}", level, cat_id, e);
                continue;
            }
        };
        let mut errors = Vec::new();
        if question.level_name.to_lowercase() != level {
            errors.push(format!(
                "level_name='{}' expected='{}'",
                question.level_name, level
            ));
        }
        if question
            .category_id
            .as_deref()
            .and_then(|v| v.parse::<u32>().ok())
            != Some(cat_id)
        {
            errors.push(format!(
                "category_id='{}' expected='{}'",
                question.category_id.as_deref().unwrap_or(""),
                cat_id
            ));
        }
        if question.category_name.trim() != cat_name {
            errors.push(format!(
                "category_name='{}' expected='{}'",
                question.category_name, cat_name
            ));
        }
        if question.sub_questions.is_empty() {
            errors.push("no_sub_questions".to_string());
        }
        for (s_idx, sub) in question.sub_questions.iter().enumerate() {
            if sub.select_answer.len() != 4 {
                errors.push(format!(
                    "sub{} select_answer_count={} expected=4",
                    s_idx,
                    sub.select_answer.len()
                ));
            }
            if !["1", "2", "3", "4"].contains(&sub.answer.as_str()) {
                errors.push(format!("sub{} invalid answer='{}'", s_idx, sub.answer));
            }
            if !sub.select_answer.iter().any(|sa| sa.key == sub.answer) {
                errors.push(format!("sub{} answer key not in options", s_idx));
            }
            if sub.select_answer.iter().any(|sa| sa.value.trim().is_empty()) {
                errors.push(format!("sub{} empty option", s_idx));
            }
        }
        errors.extend(quality_contracts::validate_quality_contracts(&question));
        if let Some(reason) = duplicate_rejection_reason(&question, &seen_questions, level) {
            errors.push(reason);
        }
        if errors.is_empty() {
            seen_questions.push(question);
            accepted.push(row);
        } else {
            warn!(
                "[{}/{}] generated row quality rejected: {}",
                level,
                cat_id,
                errors.join("; ")
            );
        }
    }
    accepted
}

fn normalize_generated_metadata(
    row: &mut serde_json::Value,
    level: &str,
    cat_id: u32,
    cat_name: &str,
) {
    let Some(obj) = row.as_object_mut() else {
        return;
    };
    obj.insert(
        "level_name".to_string(),
        serde_json::Value::String(level.to_string()),
    );
    if let Some(level_id) = new_level_common::level_id(level) {
        obj.insert(
            "level_id".to_string(),
            serde_json::Value::Number(serde_json::Number::from(level_id)),
        );
    }
    obj.insert(
        "category_id".to_string(),
        serde_json::Value::String(cat_id.to_string()),
    );
    obj.insert(
        "category_name".to_string(),
        serde_json::Value::String(cat_name.to_string()),
    );
}

fn duplicate_rejection_reason(
    question: &utils::Question,
    existing_questions: &[utils::Question],
    level: &str,
) -> Option<String> {
    let question_exact = exact_signatures(question);
    let question_structural = structural_signatures(question);
    let question_near = near_signature(question);
    let threshold = near_threshold(level);

    for existing in existing_questions {
        if exact_signatures(existing)
            .iter()
            .any(|sig| question_exact.contains(sig))
        {
            return Some("duplicate.exact_content_signature".to_string());
        }
        if structural_signatures(existing)
            .iter()
            .any(|sig| question_structural.contains(sig))
        {
            return Some("duplicate.structural_signature".to_string());
        }
        let existing_near = near_signature(existing);
        if !question_near.is_empty()
            && !existing_near.is_empty()
            && length_similarity_ceiling(&question_near, &existing_near) >= threshold
            && normalized_similarity(&question_near, &existing_near) >= threshold
        {
            return Some(format!("duplicate.near_similarity>={:.2}", threshold));
        }
    }

    None
}

fn exact_signatures(question: &utils::Question) -> Vec<String> {
    question
        .sub_questions
        .iter()
        .map(|sub| {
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
                "P{}|R{}|S{}|O{}|A{}",
                normalize_compact(&question.sentence),
                normalize_compact(question.prerequisites.as_deref().unwrap_or("")),
                normalize_compact(sub.sentence.as_deref().unwrap_or("")),
                options.join(","),
                normalize_compact(&sub.answer)
            )
        })
        .collect()
}

fn structural_signatures(question: &utils::Question) -> Vec<String> {
    question
        .sub_questions
        .iter()
        .map(|sub| {
            let answer_value = sub
                .select_answer
                .iter()
                .find(|sa| sa.key == sub.answer)
                .map(|sa| normalize_compact(&sa.value))
                .unwrap_or_default();
            format!(
                "P{}|R{}|S{}|A{}",
                normalize_compact(&question.sentence),
                normalize_compact(question.prerequisites.as_deref().unwrap_or("")),
                normalize_compact(sub.sentence.as_deref().unwrap_or("")),
                answer_value
            )
        })
        .collect()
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
        parts.push(
            std::fs::read_to_string(&file).map_err(|e| format!("{}: {}", file.display(), e))?,
        );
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
        lines.push("N5では、漢字読み・表記カテゴリ以外は、親Question全体の漢字数を20字未満にしてください。迷う語は必ずひらがなで書いてください。".to_string());
        lines.push("N5では読解本文・聴解台本・選択肢を短くし、会社・会議・書類・上司・部下・資料・報告・提出・確認・連絡などのビジネス語とビジネス場面を禁止します。家族・学校・店・駅・友だちなど身近な場面にしてください。".to_string());
    } else if level_upper == "N4" {
        lines.push("N4では、漢字読み・表記カテゴリ以外は、親Question全体の漢字数を80字未満にしてください。初級後半として自然な短い文を中心にし、未習漢字語の連続は避けてください。".to_string());
    }
    if cat_name.contains("課題理解")
        || cat_name.contains("ポイント理解")
        || cat_name.contains("概要理解")
    {
        lines.push("聴解カテゴリでは prerequisites に必ず会話台本または明確な状況説明を入れてください。会話台本は「男：」「女：」または「A：」「B：」で発話者を明示してください。".to_string());
        lines.push(
            "聴解カテゴリで prerequisites が空、または「次の問題を聞いて」だけの問題は禁止です。"
                .to_string(),
        );
    }
    if cat_name.contains("発話表現") || cat_name.contains("発話表明") {
        lines.push("発話表現カテゴリでは prerequisites に必ず具体的な場面・状況を入れてください。例: 「友だちの家で」「駅で」「店で」「先生に聞くとき」。".to_string());
        lines.push(
            "発話表現カテゴリの選択肢は、その場面で実際に言う発話文にしてください。".to_string(),
        );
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

fn repair_common_json_typos(text: &str) -> String {
    let mut repaired = text.to_string();
    for key in ["1", "2", "3", "4"] {
        let replacements = [
            (
                format!("\"key\": \"{}\": \"", key),
                format!("\"key\": \"{}\", \"value\": \"", key),
            ),
            (
                format!("\"key\":\"{}\":\"", key),
                format!("\"key\":\"{}\",\"value\":\"", key),
            ),
            (
                format!("\"key\": \"{}\":\"", key),
                format!("\"key\": \"{}\", \"value\":\"", key),
            ),
            (
                format!("\"key\":\"{}\": \"", key),
                format!("\"key\":\"{}\", \"value\": \"", key),
            ),
        ];
        for (needle, replacement) in replacements {
            repaired = repaired.replace(&needle, &replacement);
        }
    }
    repaired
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
