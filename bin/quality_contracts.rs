//! Category-specific quality contracts for generated JLPT questions.
//!
//! These checks run before Firestore insertion. They intentionally reject
//! ambiguous data instead of trying to repair it after publication.

use crate::utils::Question;

pub fn validate_quality_contracts(question: &Question) -> Vec<String> {
    let mut reasons = Vec::new();
    let category_id = category_id(question);
    let category_kind = CategoryKind::from_question(question);

    reasons.extend(validate_common_contract(question, category_id));

    if is_beginner_level(question) {
        reasons.extend(validate_beginner_contract(question, category_id));
    }

    if category_id == 9 || question.category_name.contains("文の文法2") {
        reasons.extend(validate_grammar2_contract(question));
    }
    match category_kind {
        CategoryKind::Reading => reasons.extend(validate_reading_contract(question, category_id)),
        CategoryKind::Listening => reasons.extend(validate_listening_contract(question, category_id)),
        CategoryKind::Speaking => reasons.extend(validate_speaking_contract(question)),
        CategoryKind::Other => {}
    }

    reasons
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CategoryKind {
    Reading,
    Listening,
    Speaking,
    Other,
}

impl CategoryKind {
    fn from_question(question: &Question) -> Self {
        let name = question.category_name.as_str();
        if name.contains("発話表現") || name.contains("発話表明") {
            return Self::Speaking;
        }
        if name.contains("課題理解") || name.contains("ポイント理解") || name.contains("概要理解") {
            return Self::Listening;
        }
        if name.contains("内容理解")
            || name.contains("情報検索")
            || name.contains("統合理解")
            || name.contains("主張理解")
        {
            return Self::Reading;
        }
        Self::Other
    }
}

fn validate_common_contract(question: &Question, category_id: u32) -> Vec<String> {
    let mut reasons = Vec::new();
    if question.sub_questions.is_empty() {
        reasons.push("quality.common.no_sub_questions".to_string());
    }
    for (i, sub) in question.sub_questions.iter().enumerate() {
        let label = format!("sub_question[{}]", i);
        let sentence = sub.sentence.as_deref().unwrap_or("").trim();
        if sentence.is_empty() {
            reasons.push(format!("{}.quality.common.empty_sentence", label));
        }
        if is_generic_instruction_only(sentence) && !matches!(category_id, 9 | 18 | 19) {
            reasons.push(format!("{}.quality.common.generic_instruction_only", label));
        }
        if sub.select_answer.iter().any(|sa| sa.value.trim() == "★") {
            reasons.push(format!("{}.quality.common.star_as_option", label));
        }
        if sub
            .select_answer
            .iter()
            .any(|sa| looks_like_order_sequence(sa.value.trim()))
        {
            reasons.push(format!("{}.quality.common.order_sequence_as_option", label));
        }
    }
    reasons
}

fn validate_beginner_contract(question: &Question, category_id: u32) -> Vec<String> {
    let mut reasons = Vec::new();
    let text = collect_visible_text(question);
    let kanji_count = text.chars().filter(|c| is_kanji(*c)).count();
    let level = question.level_name.to_uppercase();
    let kanji_limit = beginner_kanji_limit(&level, category_id);

    if !matches!(category_id, 2 | 3) && kanji_count >= kanji_limit {
        reasons.push(format!(
            "quality.beginner.too_many_kanji(total={})",
            kanji_count
        ));
    }

    let business_words = ["会議", "上司", "部下", "書類", "報告", "提出", "確認", "連絡", "資料"];
    if level == "N5" && business_words.iter().any(|word| text.contains(word)) {
        reasons.push("quality.beginner.business_or_abstract_context".to_string());
    }

    reasons
}

fn beginner_kanji_limit(level: &str, category_id: u32) -> usize {
    let has_long_context = matches!(category_id, 11 | 12 | 13 | 15 | 16 | 17 | 18 | 19);
    match (level, has_long_context) {
        ("N5", true) => 90,
        ("N5", false) => 45,
        ("N4", true) => 180,
        ("N4", false) => 100,
        _ => 100,
    }
}

fn validate_grammar2_contract(question: &Question) -> Vec<String> {
    let mut reasons = Vec::new();
    let completed_sentence = question
        .quality_meta
        .as_ref()
        .and_then(|meta| meta.completed_sentence.as_deref());
    let star_term = question
        .quality_meta
        .as_ref()
        .and_then(|meta| meta.star_term.as_deref());

    if completed_sentence.is_none() {
        reasons.push("quality.grammar2.missing_completed_sentence_contract".to_string());
    }
    if star_term.is_none() {
        reasons.push("quality.grammar2.missing_star_term_contract".to_string());
    }

    for (i, sub) in question.sub_questions.iter().enumerate() {
        let label = format!("sub_question[{}]", i);
        let sentence = sub.sentence.as_deref().unwrap_or(&question.sentence);
        if !sentence.contains('★') {
            reasons.push(format!("{}.quality.grammar2.missing_star_marker", label));
        }
        if !has_visible_blank_marker(sentence) {
            reasons.push(format!("{}.quality.grammar2.missing_blank_markers", label));
        }
        if sentence.trim().starts_with("1.") {
            reasons.push(format!("{}.quality.grammar2.word_list_as_sentence", label));
        }
        if sub.select_answer.iter().any(|sa| sa.value.trim() == "★") {
            reasons.push(format!("{}.quality.grammar2.star_in_options", label));
        }
        if sub
            .select_answer
            .iter()
            .any(|sa| looks_like_order_sequence(sa.value.trim()))
        {
            reasons.push(format!("{}.quality.grammar2.order_sequence_as_option", label));
        }

        if let Some(star) = &star_term {
            let answer_value = sub
                .select_answer
                .iter()
                .find(|sa| sa.key == sub.answer)
                .map(|sa| sa.value.trim())
                .unwrap_or("");
            if answer_value != star.trim() {
                reasons.push(format!(
                    "{}.quality.grammar2.answer_does_not_match_star_term(expected='{}', actual='{}')",
                    label,
                    star.trim(),
                    answer_value
                ));
            }
        }
    }

    reasons
}

fn validate_reading_contract(question: &Question, category_id: u32) -> Vec<String> {
    let mut reasons = Vec::new();
    let prereq_len = question
        .prerequisites
        .as_deref()
        .unwrap_or("")
        .trim()
        .chars()
        .count();
    let min_len = match category_id {
        11 => 45,
        12 | 13 => 80,
        _ => 45,
    };
    if prereq_len < min_len {
        reasons.push(format!(
            "quality.reading.missing_or_short_text(category_id={}, chars={}, min={})",
            category_id, prereq_len, min_len
        ));
    }
    reasons
}

fn validate_listening_contract(question: &Question, category_id: u32) -> Vec<String> {
    let mut reasons = Vec::new();
    let text = format!(
        "{}\n{}",
        question.sentence,
        question.prerequisites.as_deref().unwrap_or("")
    );
    let has_speaker = ["男：", "女：", "A：", "B：", "男:", "女:", "A:", "B:"]
        .iter()
        .any(|needle| text.contains(needle));
    let has_situation = ["場面", "状況", "店", "駅", "学校", "先生", "学生", "友だち"]
        .iter()
        .any(|needle| text.contains(needle));
    if question
        .prerequisites
        .as_deref()
        .unwrap_or("")
        .trim()
        .chars()
        .count()
        < 30
        || (!has_speaker && !has_situation)
    {
        reasons.push(format!(
            "quality.listening.missing_script_or_situation(category_id={})",
            category_id
        ));
    }
    reasons
}

fn validate_speaking_contract(question: &Question) -> Vec<String> {
    let mut reasons = Vec::new();
    let text = format!(
        "{}\n{}",
        question.sentence,
        question.prerequisites.as_deref().unwrap_or("")
    );
    if text.trim().chars().count() < 25
        || !["場面", "状況", "とき", "時", "友だち", "先生", "店"]
            .iter()
            .any(|needle| text.contains(needle))
    {
        reasons.push("quality.speaking.missing_situation".to_string());
    }
    reasons
}

fn category_id(question: &Question) -> u32 {
    question
        .category_id
        .as_deref()
        .unwrap_or("0")
        .parse::<u32>()
        .unwrap_or(0)
}

fn is_beginner_level(question: &Question) -> bool {
    matches!(question.level_name.to_uppercase().as_str(), "N5" | "N4")
        || matches!(question.level_id, 4 | 5)
}

fn collect_visible_text(question: &Question) -> String {
    let mut parts = vec![
        question.sentence.clone(),
        question.prerequisites.clone().unwrap_or_default(),
    ];
    for sub in &question.sub_questions {
        parts.push(sub.sentence.clone().unwrap_or_default());
        parts.push(sub.prerequisites.clone().unwrap_or_default());
        for answer in &sub.select_answer {
            parts.push(answer.value.clone());
        }
    }
    parts.join("\n")
}

fn is_generic_instruction_only(s: &str) -> bool {
    matches!(
        s.trim(),
        "（　　）に入れてください。"
            | "（　　）に入るものを選びなさい。"
            | "次の文の（　　）に入るものを選びなさい。"
            | "星に入るものを選びなさい。"
    )
}

fn has_visible_blank_marker(sentence: &str) -> bool {
    sentence.contains('＿')
        || sentence.contains('_')
        || sentence.contains('（')
        || sentence.contains('(')
}

fn looks_like_order_sequence(value: &str) -> bool {
    let normalized = value.replace('→', " ");
    let parts: Vec<&str> = normalized.split_whitespace().collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| matches!(*part, "1" | "2" | "3" | "4"))
}

fn is_kanji(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::{QuestionQualityMeta, SelectAnswer, SubQuestion};

    #[test]
    fn grammar2_accepts_completed_sentence_meta_and_matching_star_term() {
        let question = grammar2_question(Some(QuestionQualityMeta {
            completed_sentence: Some("かばんの 中 に ペン が あります。".to_string()),
            star_term: Some("ペン".to_string()),
        }));

        let reasons = validate_quality_contracts(&question);

        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn grammar2_rejects_missing_quality_meta() {
        let question = grammar2_question(None);

        let reasons = validate_quality_contracts(&question);

        assert!(reasons
            .iter()
            .any(|r| r == "quality.grammar2.missing_completed_sentence_contract"));
        assert!(reasons
            .iter()
            .any(|r| r == "quality.grammar2.missing_star_term_contract"));
    }

    #[test]
    fn grammar2_rejects_star_term_answer_mismatch() {
        let question = grammar2_question(Some(QuestionQualityMeta {
            completed_sentence: Some("かばんの 中 に ペン が あります。".to_string()),
            star_term: Some("中".to_string()),
        }));

        let reasons = validate_quality_contracts(&question);

        assert!(reasons
            .iter()
            .any(|r| r.contains("quality.grammar2.answer_does_not_match_star_term")));
    }

    fn grammar2_question(quality_meta: Option<QuestionQualityMeta>) -> Question {
        Question {
            id: None,
            level_id: 5,
            level_name: "N5".to_string(),
            category_id: Some("9".to_string()),
            category_name: "文の文法2 (文の組み立て)".to_string(),
            sentence: "次の文の★に入るものを選びなさい。".to_string(),
            prerequisites: None,
            sub_questions: vec![SubQuestion {
                id: 0,
                sentence: Some("かばんの　＿＿　＿＿　★　＿＿　あります。".to_string()),
                prerequisites: None,
                select_answer: vec![
                    SelectAnswer {
                        key: "1".to_string(),
                        value: "が".to_string(),
                    },
                    SelectAnswer {
                        key: "2".to_string(),
                        value: "ペン".to_string(),
                    },
                    SelectAnswer {
                        key: "3".to_string(),
                        value: "に".to_string(),
                    },
                    SelectAnswer {
                        key: "4".to_string(),
                        value: "中".to_string(),
                    },
                ],
                answer: "2".to_string(),
            }],
            quality_meta,
            generated_by: None,
            dataset: None,
            quality_status: None,
        }
    }
}
