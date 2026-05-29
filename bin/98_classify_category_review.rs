//! category_normalization の要レビュー項目を、更新前に分類する読み取り専用ツール。
//!
//! 入力:
//! - reports/category_review_parents.compact.json
//!
//! 出力:
//! - reports/category_review_classification.json
//! - reports/category_review_llm_input.jsonl

use log::{error, info};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;

mod utils;

#[derive(Debug, Deserialize)]
struct ReviewParent {
    parent_id: String,
    level_id: u32,
    level_name: String,
    current_category_id: u32,
    current_category_name: String,
    sub_count: usize,
    prerequisites_preview: String,
    samples: Vec<Sample>,
}

#[derive(Debug, Deserialize)]
struct Sample {
    sentence: String,
    options: Vec<Vec<String>>,
    answer_value: String,
}

#[derive(Clone, Debug, Serialize)]
struct CategoryDef {
    id: u32,
    name: &'static str,
}

#[derive(Debug, Serialize)]
struct SuggestedCategory {
    id: u32,
    name: String,
    basis: String,
}

#[derive(Debug, Serialize)]
struct ClassifiedItem {
    parent_id: String,
    level_id: u32,
    level_name: String,
    current_category_id: u32,
    current_category_name: String,
    sub_count: usize,
    classification: String,
    confidence: f32,
    reason: String,
    suggested_category: Option<SuggestedCategory>,
    candidate_categories: Vec<CategoryDef>,
    signals: Vec<String>,
    prerequisites_preview: String,
    sample_sentences: Vec<String>,
}

#[derive(Debug, Serialize)]
struct Summary {
    total_items: usize,
    by_classification: BTreeMap<String, usize>,
    by_current_category: BTreeMap<String, usize>,
}

#[derive(Debug, Serialize)]
struct Report {
    generated_at: String,
    source: String,
    summary: Summary,
    items: Vec<ClassifiedItem>,
}

#[derive(Debug, Serialize)]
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

#[derive(Debug, Serialize)]
struct LlmSample {
    sentence: String,
    options: Vec<String>,
    answer_value: String,
}

fn main() {
    dotenv::dotenv().ok();
    utils::init_logger();

    let input_path = PathBuf::from("reports/category_review_parents.compact.json");
    let raw = match fs::read_to_string(&input_path) {
        Ok(raw) => raw,
        Err(e) => {
            error!("failed to read {}: {}", input_path.display(), e);
            return;
        }
    };
    let parents: Vec<ReviewParent> = match serde_json::from_str(&raw) {
        Ok(rows) => rows,
        Err(e) => {
            error!("failed to parse {}: {}", input_path.display(), e);
            return;
        }
    };

    let items: Vec<ClassifiedItem> = parents.iter().map(classify).collect();
    let summary = summarize(&items);
    let report = Report {
        generated_at: chrono::Utc::now().to_rfc3339(),
        source: input_path.display().to_string(),
        summary,
        items,
    };

    if let Err(e) = write_outputs(&report, &parents) {
        error!("failed to write outputs: {}", e);
        return;
    }

    info!("=== category review classification ===");
    info!("total_items: {}", report.summary.total_items);
    for (class, count) in &report.summary.by_classification {
        info!("{}: {}", class, count);
    }
    info!("出力: reports/category_review_classification.json");
    info!("LLM入力: reports/category_review_llm_input.jsonl");
}

fn classify(parent: &ReviewParent) -> ClassifiedItem {
    let mut signals = Vec::new();
    let text = evidence_text(parent);
    let sample_sentences: Vec<String> = parent
        .samples
        .iter()
        .map(|s| preview(&s.sentence, 140))
        .collect();

    if is_meta_or_exam_explanation(parent, &text, &mut signals) {
        return ClassifiedItem {
            parent_id: parent.parent_id.clone(),
            level_id: parent.level_id,
            level_name: parent.level_name.clone(),
            current_category_id: parent.current_category_id,
            current_category_name: parent.current_category_name.clone(),
            sub_count: parent.sub_count,
            classification: "quarantine_candidate".to_string(),
            confidence: 0.95,
            reason: "JLPTの実問題ではなく、レベル差・出題意図・カテゴリ説明を問うメタ問題の可能性が高い".to_string(),
            suggested_category: None,
            candidate_categories: Vec::new(),
            signals,
            prerequisites_preview: preview(&parent.prerequisites_preview, 220),
            sample_sentences,
        };
    }

    let candidate_categories = candidate_categories(parent, &text, &mut signals);
    let suggested_category = deterministic_suggestion(parent, &text, &mut signals);
    let (classification, confidence, reason) = if suggested_category.is_some() {
        (
            "safe_category_update_candidate".to_string(),
            0.90,
            "カテゴリ名が一意に復元でき、問題形式も対象カテゴリと矛盾しない".to_string(),
        )
    } else {
        (
            "llm_category_review_needed".to_string(),
            0.55,
            "大分類名だけでは語彙・文法・読解・聴解の細目を安全に決められない".to_string(),
        )
    };

    ClassifiedItem {
        parent_id: parent.parent_id.clone(),
        level_id: parent.level_id,
        level_name: parent.level_name.clone(),
        current_category_id: parent.current_category_id,
        current_category_name: parent.current_category_name.clone(),
        sub_count: parent.sub_count,
        classification,
        confidence,
        reason,
        suggested_category,
        candidate_categories,
        signals,
        prerequisites_preview: preview(&parent.prerequisites_preview, 220),
        sample_sentences,
    }
}

fn is_meta_or_exam_explanation(
    parent: &ReviewParent,
    text: &str,
    signals: &mut Vec<String>,
) -> bool {
    if parent.current_category_name.contains("全体的な難易度の違い") {
        signals.push("current category is meta difficulty-difference label".to_string());
    }

    let has_level_comparison = [
        "N1とN2",
        "N2とN1",
        "N1レベルとN2",
        "N2レベルとN1",
        "N1レベルの読解問題",
        "N1・N2",
        "N1/N2",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    let has_exam_meta_word = [
        "難易度の違い",
        "違いについて",
        "出題意図",
        "出題傾向",
        "測定する能力",
        "問題形式",
        "カテゴリ",
        "特徴として",
        "求められる能力",
    ]
    .iter()
    .any(|needle| text.contains(needle));

    let has_level_marker = [
        "N1では",
        "N1で",
        "N1の",
        "N1が",
        "N1レベル",
        "N2では",
        "N2で",
        "N2の",
        "N2レベル",
    ]
    .iter()
    .any(|needle| text.contains(needle));

    if (has_level_comparison || has_level_marker) && has_exam_meta_word {
        signals.push("level comparison plus exam-description wording".to_string());
        return true;
    }
    false
}

fn deterministic_suggestion(
    parent: &ReviewParent,
    _text: &str,
    signals: &mut Vec<String>,
) -> Option<SuggestedCategory> {
    if parent.current_category_name == "統合理解"
        && parent.level_id == 1
        && parent.current_category_id != 13
    {
        signals.push("ambiguous 統合理解: reading id=13 and listening id=21 both exist".to_string());
        return None;
    }
    None
}

fn candidate_categories(
    parent: &ReviewParent,
    text: &str,
    signals: &mut Vec<String>,
) -> Vec<CategoryDef> {
    let has_prereq = !parent.prerequisites_preview.trim().is_empty();
    let has_reading_prompt = ["次の文章を読", "文章を読み", "本文", "筆者", "内容として"]
        .iter()
        .any(|needle| text.contains(needle));
    let has_blank = ["＿＿＿", "（　　）", "(    )", "____"]
        .iter()
        .any(|needle| text.contains(needle));
    let has_dialogue = ["A：", "B：", "A:", "B:", "男の人", "女の人", "会話"]
        .iter()
        .any(|needle| text.contains(needle));
    let has_star = text.contains('★') || text.contains("並べ替");

    if has_prereq {
        signals.push("has prerequisites".to_string());
    }
    if has_reading_prompt {
        signals.push("reading-style prompt".to_string());
    }
    if has_blank {
        signals.push("blank-fill format".to_string());
    }
    if has_dialogue {
        signals.push("dialogue/listening-style wording".to_string());
    }
    if has_star {
        signals.push("sentence ordering marker".to_string());
    }

    let level_cats = standard_categories(parent.level_id);
    if has_dialogue {
        return level_cats
            .into_iter()
            .filter(|c| {
                matches!(
                    c.name,
                    "課題理解" | "ポイント理解" | "概要理解" | "発話表現" | "発話表明" | "即時応答"
                )
            })
            .collect();
    }
    if has_prereq || has_reading_prompt {
        return level_cats
            .into_iter()
            .filter(|c| {
                matches!(
                    c.name,
                    "内容理解 (短文)" | "内容理解 (中文)" | "内容理解 (長文)" | "統合理解" | "主張理解 (長文)" | "情報検索"
                )
            })
            .collect();
    }
    if has_star {
        return level_cats
            .into_iter()
            .filter(|c| c.name == "文の文法2 (文の組み立て)")
            .collect();
    }
    if has_blank {
        return level_cats
            .into_iter()
            .filter(|c| {
                matches!(
                    c.name,
                    "文脈規定"
                        | "用法"
                        | "文の文法1 (文法形式の判断)"
                        | "文章の文法"
                )
            })
            .collect();
    }

    level_cats
}

fn standard_categories(level_id: u32) -> Vec<CategoryDef> {
    match level_id {
        1 => vec![
            cat(2, "漢字読み"),
            cat(3, "表記"),
            cat(4, "語形成"),
            cat(5, "文脈規定"),
            cat(6, "言い換え類義"),
            cat(7, "用法"),
            cat(8, "文の文法1 (文法形式の判断)"),
            cat(9, "文の文法2 (文の組み立て)"),
            cat(10, "文章の文法"),
            cat(11, "内容理解 (短文)"),
            cat(12, "内容理解 (中文)"),
            cat(13, "統合理解"),
            cat(14, "主張理解 (長文)"),
            cat(15, "情報検索"),
            cat(17, "課題理解"),
            cat(18, "ポイント理解"),
            cat(19, "概要理解"),
            cat(20, "即時応答"),
            cat(21, "統合理解"),
            cat(22, "発話表明"),
        ],
        5 => vec![
            cat(2, "漢字読み"),
            cat(3, "表記"),
            cat(4, "文脈規定"),
            cat(5, "言い換え類義"),
            cat(6, "用法"),
            cat(8, "文の文法1 (文法形式の判断)"),
            cat(9, "文の文法2 (文の組み立て)"),
            cat(10, "文章の文法"),
            cat(11, "内容理解 (短文)"),
            cat(12, "内容理解 (中文)"),
            cat(13, "情報検索"),
            cat(15, "課題理解"),
            cat(16, "ポイント理解"),
            cat(17, "概要理解"),
            cat(18, "発話表現"),
            cat(19, "即時応答"),
        ],
        _ => Vec::new(),
    }
}

fn cat(id: u32, name: &'static str) -> CategoryDef {
    CategoryDef { id, name }
}

fn summarize(items: &[ClassifiedItem]) -> Summary {
    let mut by_classification = BTreeMap::new();
    let mut by_current_category = BTreeMap::new();
    for item in items {
        *by_classification
            .entry(item.classification.clone())
            .or_insert(0) += 1;
        *by_current_category
            .entry(format!(
                "N{}:{}:{}",
                item.level_id, item.current_category_id, item.current_category_name
            ))
            .or_insert(0) += 1;
    }
    Summary {
        total_items: items.len(),
        by_classification,
        by_current_category,
    }
}

fn write_outputs(report: &Report, parents: &[ReviewParent]) -> Result<(), String> {
    fs::create_dir_all("reports").map_err(|e| e.to_string())?;

    let report_json = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
    fs::write("reports/category_review_classification.json", report_json)
        .map_err(|e| e.to_string())?;

    let llm_path = "reports/category_review_llm_input.jsonl";
    let mut writer = BufWriter::new(File::create(llm_path).map_err(|e| e.to_string())?);
    for parent in parents {
        let Some(classified) = report.items.iter().find(|i| i.parent_id == parent.parent_id)
        else {
            continue;
        };
        if classified.classification != "llm_category_review_needed" {
            continue;
        }
        let input = LlmInput {
            parent_id: parent.parent_id.clone(),
            level_id: parent.level_id,
            level_name: parent.level_name.clone(),
            current_category_id: parent.current_category_id,
            current_category_name: parent.current_category_name.clone(),
            allowed_categories: if classified.candidate_categories.is_empty() {
                standard_categories(parent.level_id)
            } else {
                classified.candidate_categories.clone()
            },
            prerequisites_preview: preview(&parent.prerequisites_preview, 1000),
            samples: parent
                .samples
                .iter()
                .map(|sample| LlmSample {
                    sentence: sample.sentence.clone(),
                    options: sample
                        .options
                        .iter()
                        .filter_map(|row| row.get(1).cloned())
                        .collect(),
                    answer_value: sample.answer_value.clone(),
                })
                .collect(),
            instruction: "allowed_categories から最も妥当な category_id/name を1つ選ぶ。JLPT実問題ではない場合は quarantine を返す。根拠と confidence も返す。".to_string(),
        };
        let line = serde_json::to_string(&input).map_err(|e| e.to_string())?;
        writeln!(writer, "{}", line).map_err(|e| e.to_string())?;
    }
    writer.flush().map_err(|e| e.to_string())?;
    Ok(())
}

fn evidence_text(parent: &ReviewParent) -> String {
    let mut parts = vec![
        parent.current_category_name.clone(),
        parent.prerequisites_preview.clone(),
    ];
    for sample in &parent.samples {
        parts.push(sample.sentence.clone());
        parts.push(sample.answer_value.clone());
        for option in &sample.options {
            for value in option {
                parts.push(value.clone());
            }
        }
    }
    parts.join("\n")
}

fn preview(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}
