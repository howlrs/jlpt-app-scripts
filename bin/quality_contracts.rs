//! Category-specific quality contracts for generated JLPT questions.
//!
//! These checks run before Firestore insertion. They intentionally reject
//! ambiguous data instead of trying to repair it after publication.

use crate::utils::{Question, SubQuestion};
use unicode_normalization::UnicodeNormalization;

pub fn validate_quality_contracts(question: &Question) -> Vec<String> {
    let mut reasons = Vec::new();
    let category_id = category_id(question);
    let category_kind = CategoryKind::from_question(question);

    reasons.extend(validate_common_contract(question, category_id));
    reasons.extend(validate_format_contract(question));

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

        reasons.extend(validate_grammar2_assembly(&label, sub, completed_sentence));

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

// ---------------------------------------------------------------------------
// Format contracts: what the learner sees must be the task its category names
// ---------------------------------------------------------------------------

/// The task a category asks of the learner. A row whose stem and options do not
/// have this shape is a different kind of question filed under the wrong name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TaskKind {
    KanjiReading,
    Orthography,
    Usage,
    Paraphrase,
    TextGrammar,
    Other,
}

impl TaskKind {
    fn from_question(question: &Question) -> Self {
        match question.category_name.trim() {
            "漢字読み" => Self::KanjiReading,
            "表記" => Self::Orthography,
            "用法" => Self::Usage,
            "言い換え類義" => Self::Paraphrase,
            "文章の文法" => Self::TextGrammar,
            _ => Self::Other,
        }
    }
}

fn validate_format_contract(question: &Question) -> Vec<String> {
    let mut reasons = Vec::new();
    let instruction = question.sentence.as_str();
    let passage = question.prerequisites.as_deref().unwrap_or("");
    let task = TaskKind::from_question(question);

    for (i, sub) in question.sub_questions.iter().enumerate() {
        let label = format!("sub_question[{}]", i);
        let sentence = sub.sentence.as_deref().unwrap_or("");
        let sub_passage = sub.prerequisites.as_deref().unwrap_or("");
        let options: Vec<&str> = sub
            .select_answer
            .iter()
            .map(|sa| sa.value.as_str())
            .collect();

        // --- options and answer ---
        if options.len() != 4 {
            reasons.push(format!(
                "{}.quality.common.option_count(actual={})",
                label,
                options.len()
            ));
        }
        if !sub.select_answer.iter().any(|sa| sa.key == sub.answer) {
            reasons.push(format!("{}.quality.common.answer_key_not_in_options", label));
        }
        let mut keys: Vec<&str> = sub.select_answer.iter().map(|sa| sa.key.as_str()).collect();
        keys.sort_unstable();
        if options.len() == 4 && keys != ["1", "2", "3", "4"] {
            reasons.push(format!("{}.quality.common.option_keys", label));
        }
        let compact_options: Vec<String> = options.iter().map(|o| compact_text(o)).collect();
        let has_duplicate_option = compact_options
            .iter()
            .enumerate()
            .any(|(idx, value)| compact_options[..idx].contains(value));
        if has_duplicate_option {
            reasons.push(format!("{}.quality.common.duplicate_options", label));
        }
        if options.iter().any(|o| loose_text(o).is_empty()) {
            reasons.push(format!("{}.quality.common.punctuation_only_option", label));
        }

        // --- instruction and stem ---
        if !sentence.trim().is_empty() && compact_text(instruction) == compact_text(sentence) {
            reasons.push(format!(
                "{}.quality.common.instruction_duplicates_question",
                label
            ));
        }
        let compact_sentence = compact_text(sentence);
        if compact_sentence.chars().count() >= 8 && compact_options.contains(&compact_sentence) {
            reasons.push(format!("{}.quality.common.question_repeats_option", label));
        }
        if has_generation_note(instruction) {
            reasons.push(format!(
                "{}.quality.common.generation_note_in_instruction",
                label
            ));
        }
        let mut visible = vec![instruction, passage, sentence, sub_passage];
        visible.extend(options.iter().copied());
        if let Some(tag) = visible.iter().find_map(|text| first_unsupported_tag(text)) {
            reasons.push(format!(
                "{}.quality.common.unsupported_markup({})",
                label, tag
            ));
        }
        if visible.iter().any(|text| has_stray_latin_word(text)) {
            reasons.push(format!("{}.quality.common.stray_latin_word", label));
        }
        if visible.iter().any(|text| has_placeholder_text(text)) {
            reasons.push(format!("{}.quality.common.placeholder_text", label));
        }
        if visible.iter().any(|text| has_markdown_syntax(text)) {
            reasons.push(format!("{}.quality.common.markdown_syntax", label));
        }

        // The instruction points at a marker; the learner must be able to find it.
        let body = format!("{}\n{}\n{}", sentence, passage, sub_passage);
        if mentions_blank(instruction) && !has_paren_or_blank(&body) {
            reasons.push(format!(
                "{}.quality.common.instruction_marker_missing(blank)",
                label
            ));
        }
        if instruction.contains("下線") && !body.contains("<u>") {
            reasons.push(format!(
                "{}.quality.common.instruction_marker_missing(underline)",
                label
            ));
        }
        if instruction.contains('【') && !body.contains('【') {
            reasons.push(format!(
                "{}.quality.common.instruction_marker_missing(bracket)",
                label
            ));
        }
        if instruction.contains('★') && !body.contains('★') {
            reasons.push(format!(
                "{}.quality.common.instruction_marker_missing(star)",
                label
            ));
        }

        // --- the task itself ---
        let target = marked_target(sentence);
        match task {
            TaskKind::KanjiReading => {
                match &target {
                    None => reasons.push(format!("{}.quality.kanji_reading.target_missing", label)),
                    Some(word) if !contains_kanji(word) => reasons.push(format!(
                        "{}.quality.kanji_reading.target_has_no_kanji",
                        label
                    )),
                    Some(_) => {}
                }
                if !options.iter().all(|o| is_kana_reading(o)) {
                    reasons.push(format!("{}.quality.kanji_reading.options_not_kana", label));
                }
            }
            TaskKind::Orthography => {
                match &target {
                    None => reasons.push(format!("{}.quality.orthography.target_missing", label)),
                    Some(word) if contains_kanji(word) => reasons.push(format!(
                        "{}.quality.orthography.target_contains_kanji",
                        label
                    )),
                    Some(_) => {}
                }
                if !options
                    .iter()
                    .all(|o| contains_kanji(o) || contains_katakana(o))
                {
                    reasons.push(format!(
                        "{}.quality.orthography.options_without_kanji",
                        label
                    ));
                }
            }
            TaskKind::Usage => {
                let option_chars: usize = compact_options.iter().map(|o| o.chars().count()).sum();
                if has_blank(sentence) {
                    reasons.push(format!("{}.quality.usage.fill_in_blank_form", label));
                } else if option_chars < 8 * options.len().max(1) {
                    reasons.push(format!("{}.quality.usage.options_not_sentences", label));
                }
            }
            TaskKind::Paraphrase => {
                if text_between(sentence, "【", "】").is_none()
                    && text_between(sentence, "<u>", "</u>").is_none()
                {
                    reasons.push(format!("{}.quality.paraphrase.target_missing", label));
                }
                if instruction.contains("ひらがなでどう") || instruction.contains("読み方") {
                    reasons.push(format!("{}.quality.paraphrase.reading_instruction", label));
                }
            }
            TaskKind::TextGrammar => {
                if compact_text(passage).chars().count() < 40 {
                    reasons.push(format!("{}.quality.text_grammar.missing_passage", label));
                }
            }
            TaskKind::Other => {}
        }
    }

    reasons
}

/// Sentence assembly: four slots, one of them ★, and the four options placed
/// in some order must give exactly the completed sentence, with the answer on ★.
fn validate_grammar2_assembly(
    label: &str,
    sub: &SubQuestion,
    completed_sentence: Option<&str>,
) -> Vec<String> {
    let mut reasons = Vec::new();
    let sentence = sub.sentence.as_deref().unwrap_or("");
    let (fixed, star_slot, slot_count) = split_slots(sentence);
    let Some(star_slot) = star_slot.filter(|_| slot_count == 4) else {
        reasons.push(format!(
            "{}.quality.grammar2.slot_count(actual={})",
            label, slot_count
        ));
        return reasons;
    };
    let Some(completed) = completed_sentence else {
        return reasons;
    };
    if sub.select_answer.len() != 4 {
        return reasons;
    }

    let target = loose_text(completed);
    let mut rebuilds = false;
    let mut answer_on_star = false;
    for order in permutations_of_four() {
        let mut candidate = String::new();
        for (slot, option_index) in order.iter().enumerate() {
            candidate.push_str(&fixed[slot]);
            candidate.push_str(&sub.select_answer[*option_index].value);
        }
        candidate.push_str(&fixed[4]);
        if loose_text(&candidate) == target {
            rebuilds = true;
            if sub.select_answer[order[star_slot]].key == sub.answer {
                answer_on_star = true;
            }
        }
    }
    if !rebuilds {
        reasons.push(format!(
            "{}.quality.grammar2.options_do_not_rebuild_completed_sentence",
            label
        ));
    } else if !answer_on_star {
        reasons.push(format!("{}.quality.grammar2.answer_is_not_star_chunk", label));
    }
    reasons
}

fn permutations_of_four() -> Vec<[usize; 4]> {
    let mut out = Vec::with_capacity(24);
    for a in 0..4 {
        for b in 0..4 {
            for c in 0..4 {
                for d in 0..4 {
                    if a != b && a != c && a != d && b != c && b != d && c != d {
                        out.push([a, b, c, d]);
                    }
                }
            }
        }
    }
    out
}

/// Split a sentence-assembly stem into the fixed text around its slots.
/// A slot is a run of underscores, `★`, or an empty pair of parentheses.
/// Returns (fixed parts, index of the ★ slot, number of slots).
fn split_slots(sentence: &str) -> (Vec<String>, Option<usize>, usize) {
    let chars: Vec<char> = sentence.chars().collect();
    let mut fixed = Vec::new();
    let mut current = String::new();
    let mut star_slot = None;
    let mut slots = 0usize;
    let mut i = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if is_underscore(c) {
            while i < chars.len() && is_underscore(chars[i]) {
                i += 1;
            }
        } else if c == '★' {
            star_slot = Some(slots);
            i += 1;
        } else if let Some(end) = empty_paren_end(&chars, i) {
            i = end;
        } else {
            current.push(c);
            i += 1;
            continue;
        }
        fixed.push(std::mem::take(&mut current));
        slots += 1;
    }
    fixed.push(current);
    (fixed, star_slot, slots)
}

/// If `chars[start]` opens a parenthesis that holds only whitespace, return the
/// index just past its closing parenthesis.
fn empty_paren_end(chars: &[char], start: usize) -> Option<usize> {
    if !is_open_paren(chars[start]) {
        return None;
    }
    let mut i = start + 1;
    while i < chars.len() && chars[i].is_whitespace() {
        i += 1;
    }
    (i < chars.len() && is_close_paren(chars[i])).then_some(i + 1)
}

/// The word the stem marks for the learner: 【語】, <u>語</u> or （語）.
fn marked_target(sentence: &str) -> Option<String> {
    text_between(sentence, "【", "】")
        .or_else(|| text_between(sentence, "<u>", "</u>"))
        .or_else(|| parenthesized_word(sentence))
}

fn text_between(text: &str, open: &str, close: &str) -> Option<String> {
    let start = text.find(open)? + open.len();
    let end = start + text[start..].find(close)?;
    let inner = text[start..end].trim();
    (!inner.is_empty()).then(|| inner.to_string())
}

fn parenthesized_word(sentence: &str) -> Option<String> {
    let chars: Vec<char> = sentence.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if is_open_paren(chars[i]) {
            let mut j = i + 1;
            while j < chars.len() && !is_close_paren(chars[j]) && !is_open_paren(chars[j]) {
                j += 1;
            }
            if j < chars.len() && is_close_paren(chars[j]) {
                let inner: String = chars[i + 1..j].iter().collect();
                if !inner.is_empty()
                    && !inner
                        .chars()
                        .any(|c| c.is_whitespace() || is_underscore(c))
                {
                    return Some(inner);
                }
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

/// A blank the learner fills: empty parentheses or a run of underscores.
fn has_blank(sentence: &str) -> bool {
    let chars: Vec<char> = sentence.chars().collect();
    (0..chars.len()).any(|i| {
        if is_open_paren(chars[i]) {
            let mut j = i + 1;
            while j < chars.len() && (chars[j].is_whitespace() || is_underscore(chars[j])) {
                j += 1;
            }
            j < chars.len() && is_close_paren(chars[j])
        } else {
            is_underscore(chars[i]) && i + 1 < chars.len() && is_underscore(chars[i + 1])
        }
    })
}

fn mentions_blank(instruction: &str) -> bool {
    let chars: Vec<char> = instruction.chars().collect();
    (0..chars.len()).any(|i| empty_paren_end(&chars, i).is_some())
}

fn has_paren_or_blank(body: &str) -> bool {
    body.chars().any(is_open_paren) || has_blank(body)
}

/// The quiz renders `<u>` as an underline and nothing else, so any other tag
/// reaches the learner as raw text.
fn first_unsupported_tag(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<' {
            let mut j = i + 1;
            if j < chars.len() && chars[j] == '/' {
                j += 1;
            }
            let name_start = j;
            while j < chars.len() && chars[j].is_ascii_alphanumeric() {
                j += 1;
            }
            let name: String = chars[name_start..j].iter().collect();
            let closes = chars[j..].iter().take(40).any(|c| *c == '>');
            if !name.is_empty()
                && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
                && closes
                && !name.eq_ignore_ascii_case("u")
            {
                return Some(name.to_lowercase());
            }
        }
        i += 1;
    }
    None
}

/// A lowercase Latin word with Japanese on both sides ("特有 of 慣用表現",
/// "おtoこ") is a generation slip, not Japanese.
fn has_stray_latin_word(text: &str) -> bool {
    let chars: Vec<char> = strip_tags(text).chars().collect();
    (0..chars.len()).any(|i| {
        if !is_japanese(chars[i]) {
            return false;
        }
        let mut j = i + 1;
        while j < chars.len() && is_inline_space(chars[j]) {
            j += 1;
        }
        let word_start = j;
        while j < chars.len() && chars[j].is_ascii_lowercase() {
            j += 1;
        }
        let word_len = j - word_start;
        while j < chars.len() && is_inline_space(chars[j]) {
            j += 1;
        }
        word_len >= 2 && j < chars.len() && is_japanese(chars[j])
    })
}

/// "〇〇市", "△△駅", "〇月〇日", "03-XXXX": a name or number the generator left unfilled.
fn has_placeholder_text(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let doubled = chars.windows(2).any(|pair| {
        pair[0] == pair[1] && matches!(pair[0], '〇' | '○' | '◯' | '●' | '△' | '×' | '□' | 'Ｘ')
    });
    // 〇月〇日, but not the zero of 二〇二五年.
    let blank_date = (0..chars.len()).any(|i| {
        matches!(chars[i], '〇' | '○' | '◯' | '●')
            && chars.get(i + 1).is_some_and(|next| matches!(next, '月' | '日'))
            && !i
                .checked_sub(1)
                .and_then(|prev| chars.get(prev))
                .is_some_and(|prev| prev.is_numeric() || "一二三四五六七八九十〇".contains(*prev))
    });
    let masked_digits = chars
        .windows(4)
        .any(|run| run.iter().all(|c| matches!(c, 'X' | 'x')));
    doubled || blank_date || masked_digits
}

/// "文章は200〜250字程度です": a length target from the generation prompt.
fn has_generation_note(instruction: &str) -> bool {
    ["字程度", "字以内", "文字）"]
        .iter()
        .any(|needle| instruction.contains(needle))
}

/// The quiz shows text as written, so Markdown (bold, headings, tables) would
/// reach the learner as asterisks, hashes and pipes.
fn has_markdown_syntax(text: &str) -> bool {
    text.contains("**")
        || text.lines().any(|line| {
            let line = line.trim_start();
            let heading = line.trim_start_matches('#');
            let is_heading = heading.len() < line.len() && heading.starts_with(' ');
            let is_table_rule = line.starts_with('|') && line.contains("--");
            is_heading || is_table_rule
        })
}

fn is_japanese(c: char) -> bool {
    is_hiragana(c) || is_kanji(c) || ('\u{30A1}'..='\u{30FA}').contains(&c)
}

fn is_inline_space(c: char) -> bool {
    matches!(c, ' ' | '　')
}

/// NFKC with all whitespace removed: equality that ignores width and spacing.
pub fn compact_text(value: &str) -> String {
    value.nfkc().filter(|c| !c.is_whitespace()).collect()
}

/// `compact_text` without markup, markers, blanks or punctuation: the words alone.
pub fn loose_text(value: &str) -> String {
    strip_tags(value)
        .nfkc()
        .filter(|c| {
            !c.is_whitespace()
                && !matches!(
                    *c,
                    '、' | '。'
                        | ','
                        | '.'
                        | '・'
                        | '「'
                        | '」'
                        | '『'
                        | '』'
                        | '【'
                        | '】'
                        | '('
                        | ')'
                        | '_'
                        | '★'
                        | ':'
                        | '|'
                )
        })
        .collect()
}

fn strip_tags(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::with_capacity(value.len());
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '<' {
            let mut j = i + 1;
            if j < chars.len() && chars[j] == '/' {
                j += 1;
            }
            if j < chars.len() && chars[j].is_ascii_alphabetic() {
                if let Some(offset) = chars[j..].iter().position(|c| *c == '>') {
                    i = j + offset + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn is_kana_reading(option: &str) -> bool {
    let normalized: String = option.nfkc().collect();
    let trimmed = normalized.trim();
    !trimmed.is_empty()
        && trimmed
            .chars()
            .all(|c| is_hiragana(c) || matches!(c, 'ー' | '・' | ' '))
}

fn contains_kanji(text: &str) -> bool {
    text.chars().any(|c| is_kanji(c) || matches!(c, '々' | '〆'))
}

fn contains_katakana(text: &str) -> bool {
    text.chars().any(|c| ('\u{30A1}'..='\u{30FA}').contains(&c))
}

fn is_hiragana(c: char) -> bool {
    ('\u{3041}'..='\u{309F}').contains(&c)
}

fn is_underscore(c: char) -> bool {
    matches!(c, '_' | '＿')
}

fn is_open_paren(c: char) -> bool {
    matches!(c, '（' | '(')
}

fn is_close_paren(c: char) -> bool {
    matches!(c, '）' | ')')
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

    // --- format contracts ---

    fn vocab_question(
        category_id: &str,
        category_name: &str,
        instruction: &str,
        sentence: &str,
        options: [&str; 4],
    ) -> Question {
        Question {
            id: None,
            level_id: 2,
            level_name: "N2".to_string(),
            category_id: Some(category_id.to_string()),
            category_name: category_name.to_string(),
            sentence: instruction.to_string(),
            prerequisites: None,
            sub_questions: vec![SubQuestion {
                id: 0,
                sentence: Some(sentence.to_string()),
                prerequisites: None,
                select_answer: options
                    .iter()
                    .enumerate()
                    .map(|(i, value)| SelectAnswer {
                        key: (i + 1).to_string(),
                        value: value.to_string(),
                    })
                    .collect(),
                answer: "1".to_string(),
            }],
            quality_meta: None,
            generated_by: None,
            dataset: None,
            quality_status: None,
        }
    }

    fn has_reason(question: &Question, code: &str) -> bool {
        validate_quality_contracts(question)
            .iter()
            .any(|reason| reason.contains(code))
    }

    #[test]
    fn kanji_reading_accepts_marked_kanji_with_kana_options() {
        let question = vocab_question(
            "2",
            "漢字読み",
            "（　）の言葉の読み方として最もよいものを、1・2・3・4から一つ選びなさい。",
            "事故の影響で電車が（遅れて）います。",
            ["おくれて", "こわれて", "はなれて", "わかれて"],
        );

        let reasons = validate_quality_contracts(&question);

        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn kanji_reading_rejects_blank_where_the_kanji_should_be() {
        let question = vocab_question(
            "2",
            "漢字読み",
            "次の文の（　　）の言葉は、ひらがなでどう書きますか。",
            "この問題の（　　）は、まだ明らかになっていない。",
            ["げんいん", "けんいん", "げいいん", "げんにん"],
        );

        assert!(has_reason(&question, "quality.kanji_reading.target_missing"));
    }

    #[test]
    fn kanji_reading_rejects_options_that_are_not_readings() {
        let question = vocab_question(
            "2",
            "漢字読み",
            "次の文の（　）の言葉は、どのような言葉ですか。",
            "彼は（<u>危惧</u>）していた通り、会議で反対意見が出た。",
            ["心配すること", "楽観的に考えること", "後悔すること", "分析すること"],
        );

        assert!(has_reason(&question, "quality.kanji_reading.options_not_kana"));
    }

    #[test]
    fn identical_options_are_rejected() {
        let question = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "長年の研究の（　）、ついに彼は画期的な発見を成し遂げた。",
            ["末に", "うちに", "うちに", "とたん"],
        );

        assert!(has_reason(&question, "quality.common.duplicate_options"));
    }

    #[test]
    fn orthography_accepts_kana_target_with_kanji_options() {
        let question = vocab_question(
            "3",
            "表記",
            "【　】の言葉を漢字で書くとき、最もよいものを1・2・3・4から一つ選びなさい。",
            "健康を維持するためには、バランスの取れた【えいよう】が必要だ。",
            ["栄養", "栄要", "栄葉", "英養"],
        );

        let reasons = validate_quality_contracts(&question);

        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn orthography_rejects_fill_in_the_blank() {
        let question = vocab_question(
            "3",
            "表記",
            "次の文の（　　）に入れるのに最もよいものを、1・2・3・4から一つ選びなさい。",
            "この状況では、早急な（　）が求められる。",
            ["判断", "決断", "診断", "英断"],
        );

        assert!(has_reason(&question, "quality.orthography.target_missing"));
    }

    #[test]
    fn usage_accepts_a_word_with_four_sentences() {
        let question = vocab_question(
            "7",
            "用法",
            "次の言葉の使い方として最もよいものを、1・2・3・4から一つ選びなさい。",
            "【慎重】",
            [
                "個人情報を扱う業務なので、慎重に確認を行いながら進めてください。",
                "彼はとても慎重な性格なので、困っている人を見るとすぐに助ける。",
                "このスープは味がかなり薄いので、もっと慎重に塩を入れた方がいい。",
                "強い台風が近づいているため、外では慎重な風が吹き荒れている。",
            ],
        );

        let reasons = validate_quality_contracts(&question);

        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn usage_rejects_fill_in_the_blank() {
        let question = vocab_question(
            "7",
            "用法",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "この件について、部長は（　　）私に説明を求めた。",
            ["ことごとく", "ひそかに", "きっぱりと", "おのおの"],
        );

        assert!(has_reason(&question, "quality.usage.fill_in_blank_form"));
    }

    #[test]
    fn paraphrase_rejects_fill_in_the_blank_and_reading_instruction() {
        let fill_in = vocab_question(
            "5",
            "言い換え類義",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "この部屋はとても（　　）ので、気分がいいです。",
            ["きれいで", "暗くて", "暑くて", "うるさくて"],
        );
        let reading = vocab_question(
            "5",
            "言い換え類義",
            "次の文の下線をつけた言葉は、ひらがなでどう書きますか。",
            "彼は<u>慎重</u>に仕事を進める。",
            ["しんちょう", "しんじゅう", "じんちょう", "しんちょ"],
        );

        assert!(has_reason(&fill_in, "quality.paraphrase.target_missing"));
        assert!(has_reason(&reading, "quality.paraphrase.reading_instruction"));
    }

    #[test]
    fn instruction_repeated_as_the_question_is_rejected() {
        let question = vocab_question(
            "5",
            "文脈規定",
            "その作家は、人間の心理の（　）を巧みに描き出した。",
            "その作家は、人間の心理の（　）を巧みに描き出した。",
            ["機微", "粗雑", "簡潔", "表面"],
        );

        assert!(has_reason(
            &question,
            "quality.common.instruction_duplicates_question"
        ));
    }

    #[test]
    fn instruction_marker_must_exist_in_the_stem() {
        let underline = vocab_question(
            "6",
            "言い換え類義",
            "次の文の下線をつけた言葉の意味に最も近いものを選びなさい。",
            "この地域は<strong>独特</strong>の文化を持っている。",
            ["他にない", "一般的", "伝統的", "発展的"],
        );

        assert!(has_reason(
            &underline,
            "quality.common.instruction_marker_missing(underline)"
        ));
        assert!(has_reason(
            &underline,
            "quality.common.unsupported_markup(strong)"
        ));
    }

    #[test]
    fn stray_latin_words_are_rejected() {
        let wedged = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "おtoこの ひとは （　　）と いいました。",
            ["あちらですよ", "そうですよ", "よかったですね", "トイレですよ"],
        );
        let spaced = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "ある文化特有 of 慣用表現を（　　）すれば、誤解を招く。",
            ["直訳", "意訳", "通訳", "翻訳"],
        );

        assert!(has_reason(&wedged, "quality.common.stray_latin_word"));
        assert!(has_reason(&spaced, "quality.common.stray_latin_word"));
    }

    #[test]
    fn placeholders_and_markdown_are_rejected() {
        let placeholder = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "〇〇市の図書館は、来月から（　　）時間が変わります。",
            ["開館", "開店", "開会", "開業"],
        );
        let mut markdown = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "図書館は、来月から（　　）時間が変わります。",
            ["開館", "開店", "開会", "開業"],
        );
        markdown.prerequisites = Some("**みどり図書館 利用案内**\n| 曜日 | 時間 |\n|---|---|".to_string());

        assert!(has_reason(&placeholder, "quality.common.placeholder_text"));
        assert!(has_reason(&markdown, "quality.common.markdown_syntax"));
    }

    #[test]
    fn blank_dates_masked_numbers_and_generation_notes_are_rejected() {
        let mut blank_date = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "図書館は、来月から（　　）時間が変わります。",
            ["開館", "開店", "開会", "開業"],
        );
        blank_date.prerequisites = Some("日時：〇月〇日（〇）　電話：03-XXXX-XXXX".to_string());
        let mut year = blank_date.clone();
        year.prerequisites = Some("二〇二五年一〇月一〇日に開館しました。".to_string());
        let note = vocab_question(
            "5",
            "文脈規定",
            "次の文章を読んで、（　　）に入るものを選びなさい。文章は200～250字程度です。",
            "図書館は、来月から（　　）時間が変わります。",
            ["開館", "開店", "開会", "開業"],
        );

        assert!(has_reason(&blank_date, "quality.common.placeholder_text"));
        assert!(!has_reason(&year, "quality.common.placeholder_text"));
        assert!(has_reason(
            &note,
            "quality.common.generation_note_in_instruction"
        ));
    }

    #[test]
    fn question_that_repeats_an_option_and_odd_option_keys_are_rejected() {
        let repeats = vocab_question(
            "5",
            "文脈規定",
            "次の文章を読んで、筆者の主張に最も近いものを選びなさい。",
            "情報との健全な関係を築く努力が必要である。",
            [
                "情報との健全な関係を築く努力が必要である。",
                "情報機器の使用を禁止すべきである。",
                "法的な規制を強化する必要がある。",
                "技術革新を急ぐべきである。",
            ],
        );
        let mut odd_key = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "図書館は、来月から（　　）時間が変わります。",
            ["開館", "開店", "開会", "開業"],
        );
        odd_key.sub_questions[0].select_answer[1].key = "2 ".to_string();

        assert!(has_reason(&repeats, "quality.common.question_repeats_option"));
        assert!(has_reason(&odd_key, "quality.common.option_keys"));
    }

    #[test]
    fn list_marks_and_blanks_are_not_markdown_or_placeholders() {
        let mut question = vocab_question(
            "5",
            "文脈規定",
            "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
            "図書館は、来月から（　　）時間が変わります。",
            ["開館", "開店", "開会", "開業"],
        );
        question.prerequisites =
            Some("【利用案内】\n・平日：9:00〜17:00\n・土日：○ 開館　× 休館\n#1 会議室".to_string());

        let reasons = validate_quality_contracts(&question);

        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn units_names_and_underline_markup_are_not_stray_words() {
        let question = vocab_question(
            "6",
            "言い換え類義",
            "次の文の下線の言葉と最も意味の近いものを、1・2・3・4から一つ選びなさい。",
            "Aさんは5kgの荷物を<u>綿密な</u>計画どおりにiPhoneで管理した。",
            ["緻密な", "大まかな", "大胆な", "楽観的な"],
        );

        let reasons = validate_quality_contracts(&question);

        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn grammar2_rejects_options_that_cannot_rebuild_the_sentence() {
        let mut question = grammar2_question(Some(QuestionQualityMeta {
            completed_sentence: Some("かばんの 中 に ペン が あります。".to_string()),
            star_term: Some("ペン".to_string()),
        }));
        question.sub_questions[0].select_answer[0].value = "あります".to_string();

        assert!(has_reason(
            &question,
            "quality.grammar2.options_do_not_rebuild_completed_sentence"
        ));
    }

    #[test]
    fn grammar2_rejects_answer_that_is_not_on_the_star() {
        let mut question = grammar2_question(Some(QuestionQualityMeta {
            completed_sentence: Some("かばんの 中 に ペン が あります。".to_string()),
            star_term: Some("中".to_string()),
        }));
        question.sub_questions[0].answer = "4".to_string();

        assert!(has_reason(&question, "quality.grammar2.answer_is_not_star_chunk"));
    }

    #[test]
    fn grammar2_rejects_wrong_number_of_slots() {
        let mut question = grammar2_question(Some(QuestionQualityMeta {
            completed_sentence: Some("かばんの 中 に ペン が あります。".to_string()),
            star_term: Some("ペン".to_string()),
        }));
        question.sub_questions[0].sentence = Some("かばんの　＿＿　★　あります。".to_string());

        assert!(has_reason(&question, "quality.grammar2.slot_count(actual=2)"));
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
