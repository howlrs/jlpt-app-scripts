//! Curate output/new_level/questions into the set that is safe to serve.
//!
//! The source files are never edited: a row's document id comes from its position
//! in its file (see `new_level_common::question_doc_id`), so pruning in place would
//! shift every later id away from what Firestore and the answer history hold.
//!
//! Steps: overrides -> quality contracts -> keep policy -> duplicate removal.
//!
//! A row is vetted when its generator is trusted or a review approved it by id
//! (`curation/new_level_reviewed.json`). The keep policy decides what else is served.
//!
//! Outputs:
//!   output/new_level/curated/<dataset>.json   rows to serve (source of the backend snapshot)
//!   reports/new_level_curation.json           what was dropped and why
//!
//! Env:
//!   NEW_LEVEL_DATASET          dataset the rows were imported as; ids derive from it
//!   CURATE_POLICY              trusted_only (default) | trusted_plus_comprehension | all_passing
//!   CURATE_TRUSTED_GENERATORS  comma separated `generated_by` values kept under every policy
//!                              (default: curation/trusted_generators.txt, one name per line)
//!   CURATE_OVERRIDES           hand corrections applied before the contracts run
//!   CURATE_REVIEWED            ids approved one by one by a review

use log::{error, info};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    env, fs,
    path::{Path, PathBuf},
};

mod content_similarity;
mod new_level_common;
mod quality_contracts;
mod utils;

use content_similarity::ContentIndex;

const DEFAULT_DATASET: &str = "new_level_20260529_balanced10x";
/// Used only when `curation/trusted_generators.txt` is missing. That file is the one
/// definition: tools/review.py and tools/agy_generate.py read it as well.
const DEFAULT_TRUSTED_GENERATORS: &str = "gemini-3.5-flash";
const TRUSTED_GENERATORS_FILE: &str = "curation/trusted_generators.txt";
const DEFAULT_OVERRIDES: &str = "curation/new_level_overrides.json";
const DEFAULT_REVIEWED: &str = "curation/new_level_reviewed.json";

/// Which rows that are not vetted may be served. Vetted rows (trusted generator,
/// or approved by review) are kept under every policy; all rows must pass the
/// quality contracts and must not repeat content already kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Policy {
    TrustedOnly,
    TrustedPlusComprehension,
    AllPassing,
}

impl Policy {
    const ALL: [Policy; 3] = [
        Policy::TrustedOnly,
        Policy::TrustedPlusComprehension,
        Policy::AllPassing,
    ];

    fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|policy| policy.name() == value)
    }

    fn name(self) -> &'static str {
        match self {
            Self::TrustedOnly => "trusted_only",
            Self::TrustedPlusComprehension => "trusted_plus_comprehension",
            Self::AllPassing => "all_passing",
        }
    }

    /// The reason a row that is not vetted is excluded, if it is.
    fn exclusion(self, question: &utils::Question) -> Option<&'static str> {
        match self {
            Self::TrustedOnly => Some("policy.not_vetted"),
            Self::TrustedPlusComprehension if !is_comprehension(question) => {
                Some("policy.not_vetted_outside_comprehension")
            }
            _ => None,
        }
    }
}

/// Passage-based reading and listening comprehension.
fn is_comprehension(question: &utils::Question) -> bool {
    [
        "内容理解",
        "統合理解",
        "主張理解",
        "情報検索",
        "課題理解",
        "ポイント理解",
        "概要理解",
    ]
    .iter()
    .any(|name| question.category_name.contains(name))
}

struct Row {
    id: String,
    level: String,
    /// Its generator is on the trusted list.
    trusted: bool,
    /// A review approved this row by id.
    approved: bool,
    /// Why a hand review took this row out, if it did.
    excluded: Option<String>,
    question: utils::Question,
}

impl Row {
    fn origin(&self) -> &'static str {
        if self.trusted {
            "trusted_generator"
        } else if self.approved {
            "reviewed"
        } else {
            "not_vetted"
        }
    }
}

/// Rows a review read one by one and found fit to serve.
#[derive(Debug, Default, Deserialize)]
struct Reviewed {
    #[serde(default)]
    approved: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct Dropped {
    id: String,
    generated_by: String,
    reasons: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duplicate_of: Option<String>,
}

struct Outcome {
    /// Indices into the row list, in source order.
    kept: Vec<usize>,
    dropped: Vec<Dropped>,
}

/// One hand correction to a source row, addressed by document id.
#[derive(Debug, Deserialize)]
struct Override {
    id: String,
    note: String,
    #[serde(default)]
    sub_index: usize,
    #[serde(default)]
    set_instruction: Option<String>,
    /// Replace the stem of sub question `sub_index`, for a stem that repeats the passage.
    #[serde(default)]
    set_question: Option<String>,
    #[serde(default)]
    set_option: Option<OptionPatch>,
    #[serde(default)]
    set_completed_sentence: Option<String>,
    #[serde(default)]
    replace_text: Option<TextPatch>,
    /// Replace the whole question: its form is broken, its point is worth keeping.
    #[serde(default)]
    rewrite: Option<Rewrite>,
    /// Drop the row: a review found a defect the contracts cannot see and no
    /// small correction fixes it.
    #[serde(default)]
    exclude: bool,
}

#[derive(Debug, Deserialize)]
struct Rewrite {
    /// Who wrote the new text. It becomes the row's `generated_by`, so the rewritten
    /// row is served only after a review, like any other row of that author.
    author: String,
    #[serde(default)]
    instruction: Option<String>,
    #[serde(default)]
    passage: Option<String>,
    sentence: String,
    options: [String; 4],
    /// Key of the correct option, "1" to "4".
    answer: String,
    /// 文の組み立て only: the sentence with every slot filled.
    #[serde(default)]
    completed_sentence: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OptionPatch {
    key: String,
    value: String,
}

#[derive(Debug, Deserialize)]
struct TextPatch {
    from: String,
    to: String,
}

#[derive(Debug, Serialize)]
struct CategoryCount {
    level: String,
    category_id: String,
    category_name: String,
    kept: usize,
}

#[derive(Debug, Serialize)]
struct CurationReport {
    generated_at: String,
    dataset: String,
    policy: String,
    trusted_generators: Vec<String>,
    source_total: usize,
    kept_total: usize,
    dropped_total: usize,
    /// How many rows each policy would keep, for comparison.
    kept_by_policy: BTreeMap<String, usize>,
    kept_by_level: BTreeMap<String, usize>,
    kept_by_origin: BTreeMap<String, usize>,
    kept_by_category: Vec<CategoryCount>,
    dropped_by_reason: BTreeMap<String, usize>,
    overrides_applied: Vec<String>,
    output: String,
    dropped: Vec<Dropped>,
}

fn main() {
    utils::init_logger();

    let dataset = env_or("NEW_LEVEL_DATASET", DEFAULT_DATASET);
    let policy_name = env_or("CURATE_POLICY", Policy::TrustedOnly.name());
    let Some(policy) = Policy::parse(&policy_name) else {
        error!(
            "unknown CURATE_POLICY '{}'; use one of: {}",
            policy_name,
            Policy::ALL.map(Policy::name).join(", ")
        );
        std::process::exit(2);
    };
    let trusted_default = fs::read_to_string(TRUSTED_GENERATORS_FILE)
        .map(|text| text.lines().collect::<Vec<_>>().join(","))
        .unwrap_or_else(|_| DEFAULT_TRUSTED_GENERATORS.to_string());
    let trusted: Vec<String> = env_or("CURATE_TRUSTED_GENERATORS", &trusted_default)
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    let overrides_path = env_or("CURATE_OVERRIDES", DEFAULT_OVERRIDES);
    let reviewed_path = env_or("CURATE_REVIEWED", DEFAULT_REVIEWED);

    let mut rows = match load_rows(Path::new("output/new_level/questions"), &dataset, &trusted) {
        Ok(rows) => rows,
        Err(e) => {
            error!("{}", e);
            std::process::exit(1);
        }
    };
    let overrides_applied = match load_overrides(Path::new(&overrides_path))
        .and_then(|overrides| apply_overrides(&mut rows, &overrides, &trusted))
    {
        Ok(applied) => applied,
        Err(e) => {
            error!("{}", e);
            std::process::exit(1);
        }
    };

    if let Err(e) = load_reviewed(Path::new(&reviewed_path))
        .and_then(|reviewed| apply_reviewed(&mut rows, &reviewed))
    {
        error!("{}", e);
        std::process::exit(1);
    }

    let kept_by_policy = Policy::ALL
        .into_iter()
        .map(|candidate| (candidate.name().to_string(), curate(&rows, candidate).kept.len()))
        .collect::<BTreeMap<_, _>>();
    let outcome = curate(&rows, policy);

    let curated: Vec<utils::Question> = outcome
        .kept
        .iter()
        .map(|idx| served_question(&rows[*idx], &dataset))
        .collect();
    let output_path = PathBuf::from("output/new_level/curated").join(format!("{}.json", dataset));
    let report = build_report(
        &rows,
        &outcome,
        &dataset,
        policy,
        trusted,
        kept_by_policy,
        overrides_applied,
        &output_path,
    );

    if let Err(e) = write_json(&output_path, &curated)
        .and_then(|_| write_json(Path::new("reports/new_level_curation.json"), &report))
    {
        error!("{}", e);
        std::process::exit(1);
    }

    info!("dataset: {}", report.dataset);
    info!("policy: {}", report.policy);
    info!("source_total: {}", report.source_total);
    info!("kept_total: {}", report.kept_total);
    info!("dropped_total: {}", report.dropped_total);
    for (name, kept) in &report.kept_by_policy {
        info!("  would keep under {}: {}", name, kept);
    }
    for (origin, kept) in &report.kept_by_origin {
        info!("  kept from {}: {}", origin, kept);
    }
    for (reason, count) in &report.dropped_by_reason {
        info!("  dropped {:5} {}", count, reason);
    }
    info!("output: {}", output_path.display());
    info!("report: reports/new_level_curation.json");
}

fn env_or(name: &str, default: &str) -> String {
    env::var(name)
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_string())
}

/// Read every source row in import order and give it the id the import gave it.
fn load_rows(root: &Path, dataset: &str, trusted: &[String]) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    for level in utils::LEVELS {
        let level_dir = root.join(level);
        let level_id = new_level_common::level_id(level)
            .ok_or_else(|| format!("invalid level '{}'", level))?;
        let mut files = fs::read_dir(&level_dir)
            .map_err(|e| format!("read {} failed: {}", level_dir.display(), e))?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("json"))
            .collect::<Vec<_>>();
        files.sort();

        for path in files {
            let file_stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();
            let text = fs::read_to_string(&path)
                .map_err(|e| format!("read {} failed: {}", path.display(), e))?;
            let questions = serde_json::from_str::<Vec<utils::Question>>(&text)
                .map_err(|e| format!("parse {} failed: {}", path.display(), e))?;

            for (idx, mut question) in questions.into_iter().enumerate() {
                let id = question.id.clone().unwrap_or_else(|| {
                    new_level_common::question_doc_id(dataset, level, &file_stem, idx)
                });
                question.level_id = level_id;
                question.level_name = level.to_string();
                let trusted_row = is_trusted_generator(&question, trusted);
                rows.push(Row {
                    id,
                    level: level.to_string(),
                    trusted: trusted_row,
                    approved: false,
                    excluded: None,
                    question,
                });
            }
        }
    }
    Ok(rows)
}

/// A row is trusted when its current `generated_by` is on the trusted list.
fn is_trusted_generator(question: &utils::Question, trusted: &[String]) -> bool {
    question
        .generated_by
        .as_deref()
        .is_some_and(|generator| trusted.iter().any(|name| name == generator))
}

fn load_overrides(path: &Path) -> Result<Vec<Override>, String> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("read {} failed: {}", path.display(), e))?;
    serde_json::from_str(&text).map_err(|e| format!("parse {} failed: {}", path.display(), e))
}

fn load_reviewed(path: &Path) -> Result<Reviewed, String> {
    if !path.exists() {
        return Ok(Reviewed::default());
    }
    let text =
        fs::read_to_string(path).map_err(|e| format!("read {} failed: {}", path.display(), e))?;
    serde_json::from_str(&text).map_err(|e| format!("parse {} failed: {}", path.display(), e))
}

/// Mark the rows a review approved. An approval for an id that does not exist
/// means the source changed under the review, so it is an error.
fn apply_reviewed(rows: &mut [Row], reviewed: &Reviewed) -> Result<(), String> {
    let index_by_id: HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .map(|(idx, row)| (row.id.clone(), idx))
        .collect();
    for id in &reviewed.approved {
        let idx = *index_by_id
            .get(id)
            .ok_or_else(|| format!("review approves unknown id '{}'", id))?;
        rows[idx].approved = true;
    }
    Ok(())
}

/// Apply hand corrections. An override that no longer matches its row is an error:
/// it means the source changed and the correction must be looked at again.
fn apply_overrides(
    rows: &mut [Row],
    overrides: &[Override],
    trusted: &[String],
) -> Result<Vec<String>, String> {
    let index_by_id: HashMap<String, usize> = rows
        .iter()
        .enumerate()
        .map(|(idx, row)| (row.id.clone(), idx))
        .collect();
    let mut applied = Vec::new();

    for patch in overrides {
        let idx = *index_by_id
            .get(&patch.id)
            .ok_or_else(|| format!("override targets unknown id '{}'", patch.id))?;
        let mut changed = false;
        if patch.exclude {
            rows[idx].excluded = Some(patch.note.clone());
            changed = true;
        }
        let question = &mut rows[idx].question;

        if let Some(instruction) = &patch.set_instruction {
            question.sentence = instruction.clone();
            changed = true;
        }
        if let Some(stem) = &patch.set_question {
            let sub = question.sub_questions.get_mut(patch.sub_index).ok_or_else(|| {
                format!("override '{}': no sub_question {}", patch.id, patch.sub_index)
            })?;
            if sub.sentence.as_deref() == Some(stem.as_str()) {
                return Err(format!("override '{}': the stem is already '{}'", patch.id, stem));
            }
            sub.sentence = Some(stem.clone());
            changed = true;
        }
        if let Some(option) = &patch.set_option {
            let sub = question.sub_questions.get_mut(patch.sub_index).ok_or_else(|| {
                format!("override '{}': no sub_question {}", patch.id, patch.sub_index)
            })?;
            let target = sub
                .select_answer
                .iter_mut()
                .find(|answer| answer.key == option.key)
                .ok_or_else(|| format!("override '{}': no option '{}'", patch.id, option.key))?;
            target.value = option.value.clone();
            changed = true;
        }
        if let Some(completed) = &patch.set_completed_sentence {
            question
                .quality_meta
                .get_or_insert_with(Default::default)
                .completed_sentence = Some(completed.clone());
            changed = true;
        }
        if let Some(text) = &patch.replace_text {
            let replaced = replace_everywhere(question, &text.from, &text.to);
            if replaced == 0 {
                return Err(format!(
                    "override '{}': text '{}' not found",
                    patch.id, text.from
                ));
            }
            changed = true;
        }

        if let Some(rewrite) = &patch.rewrite {
            apply_rewrite(question, rewrite)
                .map_err(|reason| format!("override '{}': {reason}", patch.id))?;
            changed = true;
            // The new text has a new author: trust follows `generated_by`, so a rewritten
            // row of a trusted generator needs a review like any other row.
            rows[idx].trusted = is_trusted_generator(&rows[idx].question, trusted);
        }

        if !changed {
            return Err(format!("override '{}' changes nothing", patch.id));
        }
        applied.push(format!("{}: {}", patch.id, patch.note));
    }
    Ok(applied)
}

fn apply_rewrite(question: &mut utils::Question, rewrite: &Rewrite) -> Result<(), String> {
    let [sub] = question.sub_questions.as_mut_slice() else {
        return Err("only a row with one question can be rewritten".to_string());
    };
    let answer_index = ["1", "2", "3", "4"]
        .iter()
        .position(|key| *key == rewrite.answer)
        .ok_or_else(|| format!("answer '{}' is not an option key", rewrite.answer))?;

    sub.sentence = Some(rewrite.sentence.clone());
    sub.select_answer = rewrite
        .options
        .iter()
        .enumerate()
        .map(|(idx, value)| utils::SelectAnswer {
            key: (idx + 1).to_string(),
            value: value.clone(),
        })
        .collect();
    sub.answer = rewrite.answer.clone();
    if let Some(instruction) = &rewrite.instruction {
        question.sentence = instruction.clone();
    }
    if let Some(passage) = &rewrite.passage {
        question.prerequisites = Some(passage.clone());
    }
    question.quality_meta = rewrite.completed_sentence.as_ref().map(|completed| {
        utils::QuestionQualityMeta {
            completed_sentence: Some(completed.clone()),
            star_term: Some(rewrite.options[answer_index].clone()),
        }
    });
    question.generated_by = Some(rewrite.author.clone());
    Ok(())
}

fn replace_everywhere(question: &mut utils::Question, from: &str, to: &str) -> usize {
    let mut count = 0usize;
    let mut replace = |text: &mut String| {
        let hits = text.matches(from).count();
        if hits > 0 {
            *text = text.replace(from, to);
            count += hits;
        }
    };
    replace(&mut question.sentence);
    // 文の組み立て keeps its answer in quality_meta; a text fix must not leave it behind.
    if let Some(meta) = question.quality_meta.as_mut() {
        if let Some(completed) = meta.completed_sentence.as_mut() {
            replace(completed);
        }
        if let Some(star) = meta.star_term.as_mut() {
            replace(star);
        }
    }
    if let Some(passage) = question.prerequisites.as_mut() {
        replace(passage);
    }
    for sub in question.sub_questions.iter_mut() {
        if let Some(sentence) = sub.sentence.as_mut() {
            replace(sentence);
        }
        if let Some(passage) = sub.prerequisites.as_mut() {
            replace(passage);
        }
        for answer in sub.select_answer.iter_mut() {
            replace(&mut answer.value);
        }
    }
    count
}

/// Decide which rows to serve. Rows are considered in order of how well they are
/// vetted (trusted generator, then reviewed, then the rest), so that when two rows
/// share content the better vetted one is kept.
fn curate(rows: &[Row], policy: Policy) -> Outcome {
    let mut order: Vec<usize> = (0..rows.len()).collect();
    order.sort_by_key(|idx| (!rows[*idx].trusted, !rows[*idx].approved, *idx));

    let mut kept = Vec::new();
    let mut dropped = Vec::new();
    let mut index_by_level: HashMap<&str, ContentIndex> = HashMap::new();

    for idx in order {
        let row = &rows[idx];
        let drop = |reasons: Vec<String>, duplicate_of: Option<String>| Dropped {
            id: row.id.clone(),
            generated_by: row.question.generated_by.clone().unwrap_or_default(),
            reasons,
            duplicate_of,
        };

        if let Some(note) = &row.excluded {
            dropped.push((idx, drop(vec![format!("review.excluded: {}", note)], None)));
            continue;
        }
        let mut contract_failures = quality_contracts::validate_quality_contracts(&row.question);
        if canonical_category_name(&row.level, &row.question).is_none() {
            // An unknown (level, category) would be served under its own name and show up
            // as a new category in the backend.
            contract_failures.push("category.unknown_id".to_string());
        }
        if !contract_failures.is_empty() {
            dropped.push((idx, drop(contract_failures, None)));
            continue;
        }
        if !row.trusted && !row.approved {
            if let Some(reason) = policy.exclusion(&row.question) {
                dropped.push((idx, drop(vec![reason.to_string()], None)));
                continue;
            }
        }
        let index = index_by_level.entry(row.level.as_str()).or_default();
        if let Some(duplicate) = index.find_duplicate(&row.question) {
            dropped.push((
                idx,
                drop(
                    vec![duplicate.kind.reason().to_string()],
                    Some(rows[duplicate.owner].id.clone()),
                ),
            ));
            continue;
        }
        index.insert(&row.question, idx);
        kept.push(idx);
    }

    kept.sort_unstable();
    dropped.sort_by_key(|(idx, _)| *idx);
    Outcome {
        kept,
        dropped: dropped.into_iter().map(|(_, row)| row).collect(),
    }
}

/// The row as the backend serves it.
fn served_question(row: &Row, dataset: &str) -> utils::Question {
    let mut question = row.question.clone();
    question.id = Some(row.id.clone());
    question.dataset = Some(dataset.to_string());
    question.quality_status = Some("approved".to_string());
    question.quality_meta = None;
    if let Some(name) = canonical_category_name(&row.level, &question) {
        question.category_name = name.to_string();
    }
    for (position, sub) in question.sub_questions.iter_mut().enumerate() {
        shuffle_options(sub, &format!("{}#{}", row.id, position));
    }
    // Answers are recorded per (question, sub_question id), so ids must differ
    // within a question. Generated rows carry 0 for every sub question.
    let mut ids: Vec<u32> = question.sub_questions.iter().map(|sub| sub.id).collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.len() != question.sub_questions.len() {
        for (position, sub) in question.sub_questions.iter_mut().enumerate() {
            sub.id = position as u32 + 1;
        }
    }
    question
}

/// Put the options in an order that depends only on `seed`, and renumber them.
/// Generators favour the first positions for the correct answer (option 4 was
/// correct in about one row in ten), which lets a learner guess by position.
/// Options that all start with a digit keep their order: they are usually sorted.
fn shuffle_options(sub: &mut utils::SubQuestion, seed: &str) {
    let numeric = sub
        .select_answer
        .iter()
        .all(|option| option.value.trim_start().chars().next().is_some_and(char::is_numeric));
    if numeric || sub.select_answer.len() < 2 {
        return;
    }
    let answer_value = sub
        .select_answer
        .iter()
        .position(|option| option.key == sub.answer);
    let Some(mut answer_at) = answer_value else {
        return;
    };

    // FNV-1a seed and xorshift steps: fixed arithmetic, so a snapshot rebuilt from
    // the same rows is identical whatever the toolchain.
    let mut state = seed
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
        | 1;
    for last in (1..sub.select_answer.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let pick = (state % (last as u64 + 1)) as usize;
        sub.select_answer.swap(last, pick);
        if answer_at == last {
            answer_at = pick;
        } else if answer_at == pick {
            answer_at = last;
        }
    }
    for (position, option) in sub.select_answer.iter_mut().enumerate() {
        option.key = (position + 1).to_string();
    }
    sub.answer = (answer_at + 1).to_string();
}

fn canonical_category_name(level: &str, question: &utils::Question) -> Option<&'static str> {
    let category_id = question.category_id.as_deref()?.parse::<u32>().ok()?;
    new_level_common::category_name(level, category_id)
}

#[allow(clippy::too_many_arguments)]
fn build_report(
    rows: &[Row],
    outcome: &Outcome,
    dataset: &str,
    policy: Policy,
    trusted_generators: Vec<String>,
    kept_by_policy: BTreeMap<String, usize>,
    overrides_applied: Vec<String>,
    output_path: &Path,
) -> CurationReport {
    let mut kept_by_level = BTreeMap::new();
    let mut kept_by_origin = BTreeMap::new();
    let mut by_category: BTreeMap<(String, u32), CategoryCount> = BTreeMap::new();
    for idx in &outcome.kept {
        let row = &rows[*idx];
        *kept_by_level.entry(row.level.clone()).or_insert(0) += 1;
        *kept_by_origin.entry(row.origin().to_string()).or_insert(0) += 1;
        let category_id = row.question.category_id.clone().unwrap_or_default();
        let sort_key = category_id.parse::<u32>().unwrap_or(u32::MAX);
        by_category
            .entry((row.level.clone(), sort_key))
            .or_insert_with(|| CategoryCount {
                level: row.level.clone(),
                category_name: canonical_category_name(&row.level, &row.question)
                    .unwrap_or(&row.question.category_name)
                    .to_string(),
                category_id,
                kept: 0,
            })
            .kept += 1;
    }

    let mut dropped_by_reason = BTreeMap::new();
    for row in &outcome.dropped {
        let mut codes: Vec<String> = row.reasons.iter().map(|r| reason_code(r)).collect();
        codes.sort();
        codes.dedup();
        for code in codes {
            *dropped_by_reason.entry(code).or_insert(0) += 1;
        }
    }

    CurationReport {
        generated_at: chrono::Utc::now().to_rfc3339(),
        dataset: dataset.to_string(),
        policy: policy.name().to_string(),
        trusted_generators,
        source_total: rows.len(),
        kept_total: outcome.kept.len(),
        dropped_total: outcome.dropped.len(),
        kept_by_policy,
        kept_by_level,
        kept_by_origin,
        kept_by_category: by_category.into_values().collect(),
        dropped_by_reason,
        overrides_applied,
        output: output_path.display().to_string(),
        dropped: outcome.dropped.clone(),
    }
}

/// `sub_question[0].quality.common.option_count(actual=3)` -> `quality.common.option_count`.
/// The marker name of `instruction_marker_missing(...)` is kept: it says which marker.
fn reason_code(reason: &str) -> String {
    let code = match reason.strip_prefix("sub_question[") {
        Some(rest) => rest.split_once("].").map(|(_, tail)| tail).unwrap_or(reason),
        None => reason,
    };
    if code.starts_with("quality.common.instruction_marker_missing") {
        return code.to_string();
    }
    if code.starts_with("review.excluded") {
        return "review.excluded".to_string();
    }
    code.split('(').next().unwrap_or(code).to_string()
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create {} failed: {}", parent.display(), e))?;
    }
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    fs::write(path, json).map_err(|e| format!("write {} failed: {}", path.display(), e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use utils::{SelectAnswer, SubQuestion};

    fn row(id: &str, generator: &str, category: (&str, &str), stem: &str) -> Row {
        let reading = category.1.contains("内容理解");
        let (instruction, passage) = if reading {
            (
                "次の文章を読んで、後の問いに答えなさい。",
                "田中さんは毎朝六時に起きて、駅まで歩きます。駅の近くのパン屋でパンを買ってから電車に乗ります。",
            )
        } else {
            (
                "次の文の（　　）に入る最も適当なものを、1・2・3・4から一つ選びなさい。",
                "",
            )
        };
        Row {
            id: id.to_string(),
            level: "n3".to_string(),
            trusted: generator == "trusted",
            approved: false,
            excluded: None,
            question: utils::Question {
                id: None,
                level_id: 3,
                level_name: "n3".to_string(),
                category_id: Some(category.0.to_string()),
                category_name: category.1.to_string(),
                sentence: instruction.to_string(),
                prerequisites: Some(passage.to_string()),
                sub_questions: vec![SubQuestion {
                    id: 0,
                    sentence: Some(stem.to_string()),
                    prerequisites: None,
                    select_answer: ["結論", "説明", "解答", "原因"]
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
                generated_by: Some(generator.to_string()),
                dataset: None,
                quality_status: None,
            },
        }
    }

    const CONTEXT: (&str, &str) = ("4", "文脈規定");
    const READING: (&str, &str) = ("11", "内容理解 (短文)");

    fn kept_ids(rows: &[Row], policy: Policy) -> Vec<String> {
        curate(rows, policy)
            .kept
            .iter()
            .map(|idx| rows[*idx].id.clone())
            .collect()
    }

    #[test]
    fn trusted_only_keeps_trusted_rows_that_pass() {
        let rows = vec![
            row("a", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。"),
            row("b", "other", CONTEXT, "明日の会議の（　　）を先に決めておきましょう。"),
        ];

        assert_eq!(kept_ids(&rows, Policy::TrustedOnly), vec!["a"]);
        assert_eq!(kept_ids(&rows, Policy::AllPassing), vec!["a", "b"]);
    }

    #[test]
    fn comprehension_policy_keeps_untrusted_reading_but_not_vocabulary() {
        let rows = vec![
            row("vocab", "other", CONTEXT, "明日の会議の（　　）を先に決めておきましょう。"),
            row("reading", "other", READING, "田中さんはどこでパンを買いますか。"),
        ];

        assert_eq!(
            kept_ids(&rows, Policy::TrustedPlusComprehension),
            vec!["reading"]
        );
    }

    #[test]
    fn contract_failure_is_dropped_under_every_policy() {
        let mut broken = row("broken", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。");
        broken.question.sub_questions[0].select_answer[1].value = "結論".to_string();
        let rows = vec![broken];

        let outcome = curate(&rows, Policy::AllPassing);

        assert!(outcome.kept.is_empty());
        assert!(outcome.dropped[0]
            .reasons
            .iter()
            .any(|r| r.contains("quality.common.duplicate_options")));
    }

    #[test]
    fn trusted_row_wins_over_an_earlier_untrusted_duplicate() {
        let stem = "この問題は複雑で、すぐに（　　）が出そうにない。";
        let rows = vec![
            row("untrusted-first", "other", CONTEXT, stem),
            row("trusted-later", "trusted", CONTEXT, stem),
        ];

        let outcome = curate(&rows, Policy::AllPassing);

        assert_eq!(outcome.kept, vec![1]);
        assert_eq!(outcome.dropped[0].id, "untrusted-first");
        assert_eq!(outcome.dropped[0].duplicate_of.as_deref(), Some("trusted-later"));
    }

    #[test]
    fn served_question_numbers_sub_questions_that_share_an_id() {
        let mut two = row("two", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。");
        let second = two.question.sub_questions[0].clone();
        two.question.sub_questions.push(second);
        let one = row("one", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。");

        let served_two = served_question(&two, "set");
        let served_one = served_question(&one, "set");

        let ids: Vec<u32> = served_two.sub_questions.iter().map(|sub| sub.id).collect();
        assert_eq!(ids, vec![1, 2]);
        assert_eq!(served_one.sub_questions[0].id, 0);
        assert_eq!(served_two.quality_status.as_deref(), Some("approved"));
    }

    #[test]
    fn shuffled_options_keep_the_same_answer_and_are_reproducible() {
        let original = row("a", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。");
        let answer_text = "結論";
        let mut positions = std::collections::BTreeSet::new();

        for n in 0..40 {
            let mut sub = original.question.sub_questions[0].clone();
            shuffle_options(&mut sub, &format!("row-{n}"));
            let mut again = original.question.sub_questions[0].clone();
            shuffle_options(&mut again, &format!("row-{n}"));

            let keys: Vec<&str> = sub.select_answer.iter().map(|o| o.key.as_str()).collect();
            let mut values: Vec<&str> = sub.select_answer.iter().map(|o| o.value.as_str()).collect();
            let answer = sub.select_answer.iter().find(|o| o.key == sub.answer).unwrap();
            assert_eq!(keys, vec!["1", "2", "3", "4"]);
            assert_eq!(answer.value, answer_text);
            values.sort_unstable();
            assert_eq!(values, vec!["原因", "結論", "解答", "説明"]);
            assert_eq!(
                serde_json::to_string(&sub).unwrap(),
                serde_json::to_string(&again).unwrap()
            );
            positions.insert(sub.answer.clone());
        }
        assert_eq!(positions.len(), 4, "the answer should land on every position");
    }

    #[test]
    fn numeric_options_keep_their_order() {
        let mut numeric = row("a", "trusted", CONTEXT, "ケーキと紅茶で（　　）です。");
        for (option, value) in numeric.question.sub_questions[0]
            .select_answer
            .iter_mut()
            .zip(["650円", "700円", "800円", "850円"])
        {
            option.value = value.to_string();
        }
        let before = serde_json::to_string(&numeric.question.sub_questions[0]).unwrap();

        shuffle_options(&mut numeric.question.sub_questions[0], "seed");

        assert_eq!(
            serde_json::to_string(&numeric.question.sub_questions[0]).unwrap(),
            before
        );
    }

    #[test]
    fn set_question_replaces_only_the_stem() {
        let passage = "しかし、その（　　）、情報を選別する能力が重要になっている。";
        let mut rows = vec![row("a", "trusted", CONTEXT, passage)];
        rows[0].question.prerequisites = Some(passage.to_string());
        let overrides: Vec<Override> = serde_json::from_str(
            r#"[{"id": "a", "note": "設問文が本文と同じ", "set_question": "文章の（　　）に入る最も適当なものはどれか。"}]"#,
        )
        .unwrap();

        apply_overrides(&mut rows, &overrides, &[]).unwrap();

        let question = &rows[0].question;
        assert_eq!(
            question.sub_questions[0].sentence.as_deref(),
            Some("文章の（　　）に入る最も適当なものはどれか。")
        );
        assert_eq!(question.prerequisites.as_deref(), Some(passage));
    }

    #[test]
    fn set_question_that_changes_nothing_is_an_error() {
        let stem = "この問題は複雑で、すぐに（　　）が出そうにない。";
        let mut rows = vec![row("a", "trusted", CONTEXT, stem)];
        let overrides: Vec<Override> = serde_json::from_str(&format!(
            r#"[{{"id": "a", "note": "no-op", "set_question": "{stem}"}}]"#
        ))
        .unwrap();

        assert!(apply_overrides(&mut rows, &overrides, &[]).is_err());
    }

    #[test]
    fn override_that_matches_nothing_is_an_error() {
        let mut rows = vec![row("a", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。")];
        let overrides: Vec<Override> = serde_json::from_str(
            r#"[{"id": "a", "note": "typo", "replace_text": {"from": "おtoこ", "to": "おとこ"}}]"#,
        )
        .unwrap();

        assert!(apply_overrides(&mut rows, &overrides, &[]).is_err());
    }

    #[test]
    fn reviewed_approval_keeps_an_untrusted_row_under_trusted_only() {
        let mut rows = vec![
            row("approved", "other", CONTEXT, "明日の会議の（　　）を先に決めておきましょう。"),
            row("unreviewed", "other", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。"),
        ];
        let reviewed: Reviewed = serde_json::from_str(r#"{"approved": ["approved"]}"#).unwrap();

        apply_reviewed(&mut rows, &reviewed).unwrap();

        assert_eq!(kept_ids(&rows, Policy::TrustedOnly), vec!["approved"]);
        assert_eq!(rows[0].origin(), "reviewed");
    }

    #[test]
    fn reviewed_row_wins_over_an_unreviewed_duplicate_but_not_over_a_trusted_one() {
        let stem = "この問題は複雑で、すぐに（　　）が出そうにない。";
        let mut rows = vec![
            row("unreviewed", "other", CONTEXT, stem),
            row("approved", "other", CONTEXT, stem),
            row("trusted", "trusted", CONTEXT, stem),
        ];
        rows[1].approved = true;

        assert_eq!(kept_ids(&rows, Policy::AllPassing), vec!["trusted"]);
        assert_eq!(kept_ids(&rows[..2], Policy::AllPassing), vec!["approved"]);
    }

    #[test]
    fn approval_of_an_unknown_id_is_an_error() {
        let mut rows = vec![row("a", "other", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。")];
        let reviewed: Reviewed = serde_json::from_str(r#"{"approved": ["missing"]}"#).unwrap();

        assert!(apply_reviewed(&mut rows, &reviewed).is_err());
    }

    #[test]
    fn reviewed_exclusion_drops_a_row_that_passes_the_contracts() {
        let mut rows = vec![row("a", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。")];
        let overrides: Vec<Override> = serde_json::from_str(
            r#"[{"id": "a", "note": "選択肢1と2がどちらも成立する", "exclude": true}]"#,
        )
        .unwrap();

        apply_overrides(&mut rows, &overrides, &[]).unwrap();
        let outcome = curate(&rows, Policy::AllPassing);

        assert!(outcome.kept.is_empty());
        assert_eq!(reason_code(&outcome.dropped[0].reasons[0]), "review.excluded");
    }

    #[test]
    fn reason_code_drops_position_and_arguments() {
        assert_eq!(
            reason_code("sub_question[0].quality.common.option_count(actual=3)"),
            "quality.common.option_count"
        );
        assert_eq!(
            reason_code("sub_question[1].quality.common.instruction_marker_missing(blank)"),
            "quality.common.instruction_marker_missing(blank)"
        );
        assert_eq!(reason_code("policy.not_vetted"), "policy.not_vetted");
    }

    #[test]
    fn a_rewrite_replaces_the_question_and_its_author() {
        let mut rows = vec![row(
            "a",
            "lite",
            ("9", "文の文法2 (文の組み立て)"),
            "これ　＿＿＿　＿＿＿　★。",
        )];
        let patch = |answer: &str| {
            serde_json::from_value::<Override>(serde_json::json!({
                "id": "a",
                "note": "空所が三つしかなかった",
                "rewrite": {
                    "author": "editor",
                    "sentence": "これ　＿＿＿　＿＿＿　★　＿＿＿　です。",
                    "options": ["の", "は", "わたし", "ほん"],
                    "answer": answer,
                    "completed_sentence": "これはわたしのほんです。",
                },
            }))
            .unwrap()
        };

        assert!(apply_overrides(&mut rows, &[patch("5")], &[]).is_err());
        apply_overrides(&mut rows, &[patch("1")], &[]).unwrap();

        let question = &rows[0].question;
        let sub = &question.sub_questions[0];
        assert_eq!(question.generated_by.as_deref(), Some("editor"));
        assert_eq!(sub.sentence.as_deref(), Some("これ　＿＿＿　＿＿＿　★　＿＿＿　です。"));
        assert_eq!(sub.answer, "1");
        assert_eq!(sub.select_answer[3].value, "ほん");
        let meta = question.quality_meta.as_ref().unwrap();
        assert_eq!(meta.star_term.as_deref(), Some("の"));
    }

    fn rewrite_patch(id: &str, author: &str) -> Override {
        serde_json::from_value::<Override>(serde_json::json!({
            "id": id,
            "note": "rewritten",
            "rewrite": {
                "author": author,
                "sentence": "この問題は複雑で、すぐに（　　）が出そうにない。",
                "options": ["結論", "説明", "解答", "原因"],
                "answer": "1",
            },
        }))
        .unwrap()
    }

    #[test]
    fn a_rewritten_trusted_row_needs_a_review_like_any_other_row() {
        let trusted = vec!["trusted".to_string()];
        let mut rows = vec![row("a", "trusted", CONTEXT, "明日の会議の（　　）を先に決めておきましょう。")];
        assert_eq!(kept_ids(&rows, Policy::TrustedOnly), vec!["a"]);

        apply_overrides(&mut rows, &[rewrite_patch("a", "editor")], &trusted).unwrap();

        assert!(!rows[0].trusted);
        assert!(kept_ids(&rows, Policy::TrustedOnly).is_empty());

        // An approval by id brings it back, as for every other row of that author.
        rows[0].approved = true;
        assert_eq!(kept_ids(&rows, Policy::TrustedOnly), vec!["a"]);
        assert_eq!(rows[0].origin(), "reviewed");
    }

    #[test]
    fn a_rewrite_by_a_trusted_author_stays_trusted() {
        let trusted = vec!["trusted".to_string()];
        let mut rows = vec![row("a", "other", CONTEXT, "明日の会議の（　　）を先に決めておきましょう。")];

        apply_overrides(&mut rows, &[rewrite_patch("a", "trusted")], &trusted).unwrap();

        assert!(rows[0].trusted);
    }

    #[test]
    fn replace_text_keeps_the_sentence_assembly_meta_consistent() {
        let mut rows = vec![row(
            "a",
            "trusted",
            ("9", "文の文法2 (文の組み立て)"),
            "かばんの　＿＿　＿＿　★　＿＿　あります。",
        )];
        rows[0].question.sentence = "次の文の★に入るものを選びなさい。".to_string();
        let sub = &mut rows[0].question.sub_questions[0];
        sub.select_answer = ["が", "ペソ", "に", "中"]
            .iter()
            .enumerate()
            .map(|(i, value)| SelectAnswer { key: (i + 1).to_string(), value: value.to_string() })
            .collect();
        sub.answer = "2".to_string();
        rows[0].question.quality_meta = Some(utils::QuestionQualityMeta {
            completed_sentence: Some("かばんの中にペソがあります。".to_string()),
            star_term: Some("ペソ".to_string()),
        });

        let overrides: Vec<Override> = serde_json::from_str(
            r#"[{"id": "a", "note": "typo", "replace_text": {"from": "ペソ", "to": "ペン"}}]"#,
        )
        .unwrap();
        apply_overrides(&mut rows, &overrides, &[]).unwrap();

        let meta = rows[0].question.quality_meta.as_ref().unwrap();
        assert_eq!(meta.completed_sentence.as_deref(), Some("かばんの中にペンがあります。"));
        assert_eq!(meta.star_term.as_deref(), Some("ペン"));
        let reasons = quality_contracts::validate_quality_contracts(&rows[0].question);
        assert!(reasons.is_empty(), "{:?}", reasons);
    }

    #[test]
    fn a_row_with_an_unknown_category_id_is_dropped() {
        let rows = vec![
            row("known", "trusted", CONTEXT, "この問題は複雑で、すぐに（　　）が出そうにない。"),
            row("unknown", "trusted", ("99", "文脈規定"), "明日の会議の（　　）を先に決めておきましょう。"),
        ];

        let outcome = curate(&rows, Policy::AllPassing);

        assert_eq!(outcome.kept, vec![0]);
        assert_eq!(outcome.dropped[0].reasons, vec!["category.unknown_id"]);
    }
}
