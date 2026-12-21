//! Content identity for duplicate detection.
//!
//! Two rows are the same question when the learner reads the same thing,
//! whatever category or instruction they were filed under. A row with a
//! passage is identified by that passage; a row without one by its stem.
//! The category and the instruction are deliberately left out: the earlier
//! signatures included them, so the same stem reused across categories passed.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use crate::quality_contracts::loose_text;
use crate::utils::Question;

/// Jaccard similarity of character bigrams at or above which two texts are
/// treated as the same content.
pub const NEAR_THRESHOLD: f64 = 0.6;

/// Texts shorter than this carry too few bigrams to compare; they match exactly or not at all.
const MIN_NEAR_CHARS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateKind {
    SameQuestion,
    NearPassage,
    NearQuestion,
    SameShortStem,
}

impl DuplicateKind {
    pub fn reason(self) -> &'static str {
        match self {
            Self::SameQuestion => "duplicate.same_question",
            Self::NearPassage => "duplicate.near_passage",
            Self::NearQuestion => "duplicate.near_question",
            Self::SameShortStem => "duplicate.same_short_stem",
        }
    }

    /// Exact matches are certain; near matches depend on the threshold.
    pub fn is_exact(self) -> bool {
        matches!(self, Self::SameQuestion | Self::SameShortStem)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Duplicate {
    pub kind: DuplicateKind,
    /// The caller's handle for the row that already holds this content.
    pub owner: usize,
    pub similarity: f64,
}

type Bigrams = HashSet<(char, char)>;

struct Content {
    exact: Vec<String>,
    passage: Option<Bigrams>,
    stems: Vec<Bigrams>,
    short_stems: Vec<String>,
}

impl Content {
    fn of(question: &Question) -> Self {
        let passage = loose_text(question.prerequisites.as_deref().unwrap_or(""));
        let has_passage = passage.chars().count() >= MIN_NEAR_CHARS;
        let category = question.category_id.as_deref().unwrap_or("");
        let mut content = Content {
            exact: Vec::new(),
            passage: has_passage.then(|| bigrams(&passage)),
            stems: Vec::new(),
            short_stems: Vec::new(),
        };

        for sub in &question.sub_questions {
            let stem = loose_text(sub.sentence.as_deref().unwrap_or(""));
            if passage.is_empty() && stem.is_empty() {
                continue;
            }
            // A passage of any length identifies the row exactly. Only a long one is
            // compared by bigrams; merging a short one into the stem would let a generic
            // stem decide the match.
            if !passage.is_empty() {
                content.exact.push(format!("{}\u{1f}{}", passage, stem));
                continue;
            }
            let text = format!("{}{}", passage, stem);
            if text.chars().count() >= MIN_NEAR_CHARS {
                content.exact.push(format!("{}\u{1f}{}", passage, stem));
                content.stems.push(bigrams(&text));
            } else {
                // A bare word (for example a 用法 target) repeats only within its own category.
                content.short_stems.push(format!("{}\u{1f}{}", category, text));
            }
        }
        content
    }
}

/// The content already accepted for one level. Compare rows of the same level only:
/// the same sentence may legitimately be asked at two levels.
#[derive(Default)]
pub struct ContentIndex {
    exact: HashMap<String, usize>,
    passages: Vec<(Bigrams, usize)>,
    stems: Vec<(Bigrams, usize)>,
    short_stems: HashMap<String, usize>,
}

impl ContentIndex {
    pub fn find_duplicate(&self, question: &Question) -> Option<Duplicate> {
        let content = Content::of(question);

        if let Some(owner) = content.exact.iter().find_map(|key| self.exact.get(key)) {
            return Some(Duplicate {
                kind: DuplicateKind::SameQuestion,
                owner: *owner,
                similarity: 1.0,
            });
        }
        if let Some(passage) = &content.passage {
            if let Some((owner, similarity)) = nearest(passage, &self.passages) {
                return Some(Duplicate {
                    kind: DuplicateKind::NearPassage,
                    owner,
                    similarity,
                });
            }
        }
        for stem in &content.stems {
            if let Some((owner, similarity)) = nearest(stem, &self.stems) {
                return Some(Duplicate {
                    kind: DuplicateKind::NearQuestion,
                    owner,
                    similarity,
                });
            }
        }
        content
            .short_stems
            .iter()
            .find_map(|key| self.short_stems.get(key))
            .map(|owner| Duplicate {
                kind: DuplicateKind::SameShortStem,
                owner: *owner,
                similarity: 1.0,
            })
    }

    pub fn insert(&mut self, question: &Question, owner: usize) {
        let content = Content::of(question);
        for key in content.exact {
            self.exact.entry(key).or_insert(owner);
        }
        if let Some(passage) = content.passage {
            self.passages.push((passage, owner));
        }
        for stem in content.stems {
            self.stems.push((stem, owner));
        }
        for key in content.short_stems {
            self.short_stems.entry(key).or_insert(owner);
        }
    }
}

fn nearest(target: &Bigrams, pool: &[(Bigrams, usize)]) -> Option<(usize, f64)> {
    pool.iter()
        .map(|(candidate, owner)| (*owner, jaccard(target, candidate)))
        .filter(|(_, similarity)| *similarity >= NEAR_THRESHOLD)
        .max_by(|a, b| a.1.total_cmp(&b.1))
}

fn bigrams(text: &str) -> Bigrams {
    let chars: Vec<char> = text.chars().collect();
    chars.windows(2).map(|pair| (pair[0], pair[1])).collect()
}

fn jaccard(left: &Bigrams, right: &Bigrams) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let (small, large) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    // The intersection cannot exceed the smaller set, so this bounds the result.
    if (small.len() as f64) / (large.len() as f64) < NEAR_THRESHOLD {
        return 0.0;
    }
    let shared = small.iter().filter(|gram| large.contains(*gram)).count();
    shared as f64 / (left.len() + right.len() - shared) as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::utils::{SelectAnswer, SubQuestion};

    fn question(category_id: &str, instruction: &str, passage: &str, stem: &str) -> Question {
        Question {
            id: None,
            level_id: 3,
            level_name: "n3".to_string(),
            category_id: Some(category_id.to_string()),
            category_name: String::new(),
            sentence: instruction.to_string(),
            prerequisites: Some(passage.to_string()),
            sub_questions: vec![SubQuestion {
                id: 0,
                sentence: Some(stem.to_string()),
                prerequisites: None,
                select_answer: vec![SelectAnswer::default(); 4],
                answer: "1".to_string(),
            }],
            quality_meta: None,
            generated_by: None,
            dataset: None,
            quality_status: None,
        }
    }

    fn duplicate_kind(first: &Question, second: &Question) -> Option<DuplicateKind> {
        let mut index = ContentIndex::default();
        index.insert(first, 0);
        index.find_duplicate(second).map(|duplicate| duplicate.kind)
    }

    #[test]
    fn same_stem_in_another_category_is_the_same_question() {
        let first = question(
            "2",
            "（　）の言葉の読み方を選びなさい。",
            "",
            "この件については、後ほど（　）いたします。",
        );
        let second = question(
            "9",
            "次の文の（　　）に入る最も適当なものを選びなさい。",
            "",
            "この件については、後ほど（　　）いたします。",
        );

        assert_eq!(
            duplicate_kind(&first, &second),
            Some(DuplicateKind::SameQuestion)
        );
    }

    #[test]
    fn reworded_stem_is_a_near_question() {
        let first = question("5", "", "", "長年の研究の（　）、ついに彼は新薬の開発に成功した。");
        let second = question("5", "", "", "長年の研究の（　）、彼はついに新薬の開発に成功した。");

        assert_eq!(
            duplicate_kind(&first, &second),
            Some(DuplicateKind::NearQuestion)
        );
    }

    #[test]
    fn different_stems_are_not_duplicates() {
        let first = question("5", "", "", "きょうは てんきが いいですね。");
        let second = question("5", "", "", "あした、ともだちに あいます。");

        assert_eq!(duplicate_kind(&first, &second), None);
    }

    #[test]
    fn short_dialogues_with_the_same_generic_question_are_not_duplicates() {
        let stem = "Aの発話に対する最もよい返事を選んでください。";
        let first = question("19", "", "店員：ふくろは　いりますか。", stem);
        let second = question("19", "", "A（先生）：あしたは　テストですから、遅れないでくださいね。", stem);

        assert_eq!(duplicate_kind(&first, &second), None);
    }

    #[test]
    fn reused_passage_is_a_near_passage_even_with_another_question() {
        let passage = "男：すみません、このセーターはいくらですか。店員：はい、それは3000円です。男：そうですか。じゃあ、これをください。";
        let first = question("15", "", passage, "男の人はこれから何をしますか。");
        let second = question(
            "16",
            "",
            &passage.replace("3000円", "3500円"),
            "セーターはいくらですか。",
        );

        assert_eq!(
            duplicate_kind(&first, &second),
            Some(DuplicateKind::NearPassage)
        );
    }

    #[test]
    fn bare_word_repeats_only_within_its_category() {
        let first = question("6", "", "", "【あやまる】");
        let same_category = question("6", "", "", "あやまる");
        let other_category = question("2", "", "", "あやまる");

        assert_eq!(
            duplicate_kind(&first, &same_category),
            Some(DuplicateKind::SameShortStem)
        );
        assert_eq!(duplicate_kind(&first, &other_category), None);
    }

    #[test]
    fn short_passages_with_the_same_generic_stem_are_not_duplicates() {
        let stem = "Aの発話に対する最もよい返事を選んでください。";
        let first = question("19", "", "はい、そうです。", stem);
        let second = question("19", "", "えっ、ほんとう", stem);

        assert_eq!(duplicate_kind(&first, &second), None);
        // The same short passage and stem is still the same question.
        assert_eq!(
            duplicate_kind(&first, &first.clone()),
            Some(DuplicateKind::SameQuestion)
        );
    }

    #[test]
    fn nearest_returns_the_most_similar_not_the_first_over_threshold() {
        let target = bigrams("あいうえおかきくけこ");
        let near = bigrams("あいうえおかきくけ"); // 8/9 shared
        let exact = bigrams("あいうえおかきくけこ");
        let loose = bigrams("あいうえおかきくさし"); // lower but over 0.6
        let pool = vec![(loose, 1usize), (near, 2usize), (exact, 3usize)];

        let (owner, similarity) = nearest(&target, &pool).unwrap();

        assert_eq!(owner, 3);
        assert_eq!(similarity, 1.0);
    }

    #[test]
    fn similarity_threshold_boundary() {
        // 3 shared of 5 distinct bigrams: exactly 0.6.
        let left = bigrams("あいうえお"); // あい いう うえ えお
        let right = bigrams("あいうえか"); // あい いう うえ えか
        assert_eq!(jaccard(&left, &right), NEAR_THRESHOLD);
        assert!(nearest(&left, &[(right, 0)]).is_some());
        let far = bigrams("あいくけこ");
        assert!(nearest(&left, &[(far, 0)]).is_none());
    }
}
