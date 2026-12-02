//! Shared NewLevel level/category targets.
#![allow(dead_code)]

pub const DEFAULT_QUESTIONS_PER_CATEGORY: usize = 10;

pub const STANDARD_CATS: &[(&str, &[(u32, &str)])] = &[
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

pub fn target_per_category(
    level: &str,
    profile: Option<&str>,
    override_target: Option<usize>,
) -> usize {
    if let Some(target) = override_target {
        return target;
    }

    match profile.unwrap_or("base") {
        "balanced_10x" => match level {
            "n1" => 140,
            "n2" => 120,
            "n3" => 100,
            "n4" => 70,
            "n5" => 60,
            _ => DEFAULT_QUESTIONS_PER_CATEGORY,
        },
        _ => DEFAULT_QUESTIONS_PER_CATEGORY,
    }
}

pub fn level_id(level: &str) -> Option<u32> {
    level.strip_prefix('n')?.parse().ok()
}

pub fn category_name(level: &str, category_id: u32) -> Option<&'static str> {
    STANDARD_CATS
        .iter()
        .find(|(candidate, _)| *candidate == level)?
        .1
        .iter()
        .find(|(id, _)| *id == category_id)
        .map(|(_, name)| *name)
}

pub fn expected_total(profile: Option<&str>, override_target: Option<usize>) -> usize {
    STANDARD_CATS
        .iter()
        .map(|(level, cats)| target_per_category(level, profile, override_target) * cats.len())
        .sum()
}

/// Firestore document id of a NewLevel row. It is derived from the row's position
/// in its source file, so those files must not be reordered or pruned after import.
pub fn question_doc_id(dataset: &str, level: &str, file_stem: &str, index: usize) -> String {
    format!(
        "{}__{}__{}__q{:02}",
        sanitize_id(dataset),
        level,
        sanitize_id(file_stem),
        index + 1
    )
}

pub fn sanitize_id(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}
