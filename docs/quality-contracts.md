# JLPT Question Quality Contracts

## Purpose

Problem generation must favor stable quality over raw volume. Generated questions are accepted only when they satisfy a category-specific contract that can be checked before Firestore insertion.

The pipeline rejects ambiguous data early:

```text
generate -> parse -> quality contracts -> shuffle -> dedup -> id/level/category -> Firestore
```

Firestore cleanup remains useful for legacy data, but new data should fail before publication.

## Decision

1. Deterministic validation is the first gate.
2. Category-specific contracts are required for formats with special structure.
3. LLM judging is used for naturalness, level fit, and educational quality, not for basic schema correctness.
4. Ambiguous questions are quarantined or rejected. They are not silently fixed.
5. Similarity and duplicate checks must run before Firestore insertion and again on Firestore as a backstop.

## Status Values

Firestore records use these quality fields:

| Field | Meaning |
| --- | --- |
| `dataset = new_level_YYYYMMDD` | Additive replacement candidate set |
| missing `dataset` or `dataset = legacy` | Current legacy set; kept for switchback |
| `quality_status = approved` | Passed deterministic gates and eligible for delivery |
| `quality_status = quarantine` | Known bad or disabled from delivery |
| `quality_status = needs_human_review` | Unclear quality; disabled from delivery |
| missing `quality_status` | Legacy active candidate unless quarantined elsewhere |

Until 2026-12 the backend read Firestore on every request, left out `quarantine` and
`needs_human_review`, and chose the dataset from `QUESTION_DATASET`. It now serves the
snapshot described under "Curation: What Is Served"; switching back is a Cloud Run
revision rollback. These fields still describe each row for admin tools and audits.

## Pipeline Gates

### Stage 1.5: Quality Contracts

Implemented in:

- `bin/1_5_validate_questions.rs`
- `bin/quality_contracts.rs`

This stage rejects generated questions with:

- missing sub questions
- generic instruction-only prompts
- `★` as an option
- order sequences as options, such as `2 3 1 4`, `２ ３ １ ４`, `2、3、1、4` or `2→3→1→4`
- excessive beginner-level kanji load
- N5/N4 business or abstract contexts
- missing reading text
- missing listening script or situation (speaker label such as `男：`, `アナウンサー：`, or a situation word, in the passage itself, not in the instruction)
- missing speaking situation (at least 20 characters of situation outside the instruction: the passage or the sub question's own stem)
- a `category_id` that is not a category of the row's level (`category.unknown_id`, in curation)
- category-specific structure failures

### Stage 2: Dedup

Exact dedup currently uses:

```text
L{level_id}|OPT[{sorted_normalized_values}]|ANS[{normalized_answer_value}]
```

This removes surface variants that keep the same option set and answer. Near-duplicate detection should be added as a pre-insert warning or rejection gate when the corpus grows again.

### Format Contracts (all categories)

Implemented in `bin/quality_contracts.rs` (`validate_format_contract`). These reject a row
whose stem and options are not the task its category names. They were added on 2026-12-02
after the `balanced10x` expansion passed every earlier gate while a quarter of it was
malformed (see "2026-12-02 Review" below).

| Reason | Rejects |
| --- | --- |
| `quality.common.option_count` | anything but four options |
| `quality.common.answer_key_not_in_options` | an answer key that names no option |
| `quality.common.duplicate_options` | two options with the same text, ignoring width, spacing and punctuation (`ください` / `ください。`) |
| `quality.common.punctuation_only_option` | an option that is only punctuation (`。`) |
| `quality.common.instruction_duplicates_question` | the question copied into the instruction field |
| `quality.common.instruction_marker_missing(blank / underline / bracket / star)` | an instruction that points at `（　）`, 下線, `【】` or `★` when the stem has none |
| `quality.common.unsupported_markup(tag)` | any tag other than `<u>`; the quiz renders `<u>` as an underline and nothing else |
| `quality.common.stray_latin_word` | a lowercase Latin word between Japanese text (`特有 of 慣用表現`, `おtoこ`) |
| `quality.common.option_keys` | option keys other than exactly `1`, `2`, `3`, `4` |
| `quality.common.question_repeats_option` | a "question" that is one of its own options word for word |
| `quality.common.generation_note_in_instruction` | a length target from the generation prompt left in the instruction (`文章は200〜250字程度です`) |
| `quality.common.placeholder_text` | an unfilled name, date or number (`〇〇市`, `〇月〇日`, `03-XXXX`) |
| `quality.common.markdown_syntax` | Markdown bold, headings or table rules, which the quiz would show as written |
| `quality.kanji_reading.*` | 漢字読み without a marked kanji word, or with options that are not kana readings |
| `quality.orthography.*` | 表記 without a marked kana word, or with options that carry no kanji |
| `quality.usage.*` | 用法 written as a fill-in-the-blank, or with options that are not sentences |
| `quality.paraphrase.*` | 言い換え類義 without a marked word, or with an instruction that asks for a reading |
| `quality.text_grammar.missing_passage` | 文章の文法 without a passage |
| `quality.grammar2.slot_count` | 文の組み立て whose stem does not have exactly four slots, one of them `★` |
| `quality.grammar2.star_count` | 文の組み立て whose stem has more than one `★` |
| `quality.grammar2.options_do_not_rebuild_completed_sentence` | 文の組み立て whose four options, in any order, do not give `quality_meta.completed_sentence` |
| `quality.grammar2.answer_is_not_star_chunk` | 文の組み立て whose answer is not the option that lands on `★` |

The target word of a stem is marked `【語】`, `<u>語</u>` or `（語）`.

What these gates cannot see: a wrong answer, two defensible answers, an unnatural
sentence. That takes a reader; see "Review".

### Content Identity (duplicates)

Implemented in `bin/content_similarity.rs`, used by `validate_new_level_uniqueness`
(`duplicate.*` issues) and by `curate_new_level_set`.

Two rows are the same question when the learner reads the same thing, whatever category
or instruction they were filed under. A row with a passage is identified by the passage;
a row without one by its stem. Rows are compared within a level.

| Reason | Meaning |
| --- | --- |
| `duplicate.same_question` | identical stem (and passage) after removing spacing, markers and punctuation |
| `duplicate.near_question` | stems share at least 60% of their character bigrams (Jaccard) |
| `duplicate.near_passage` | passages share at least 60% of their character bigrams, even when the question differs |
| `duplicate.same_short_stem` | the same bare word (a 用法 target) twice in one category |

The earlier exact / structural / near checks stay. They compare rows of one category and
include the instruction text, which is why the same sentence reused across categories
passed them.

## Category Contracts

### Cat 9: 文の文法2 (文の組み立て)

This category is not a normal four-choice fill-in question. It has its own contract.

Required:

- `sub_questions[].sentence` contains four visible blanks and `★`
- `select_answer.value` contains the four word/phrase chunks
- `select_answer.value` does not contain `★`
- `select_answer.value` is not an order sequence
- `answer` is the key of the chunk placed at `★`
- parent `quality_meta.completed_sentence` contains the completed sentence
- parent `quality_meta.star_term` contains the chunk placed at `★`
- `quality_meta.star_term` exactly matches the value referenced by `answer`

Rejected examples:

```text
select_answer.value = "2 3 1 4"
select_answer.value = "★"
sentence = "1. きょう 2. がっこうで ..."
answer points to a word different from 星の語句
```

The existing N5 cat 9 Firestore data was disabled because its active rows showed answer drift, malformed options, and unnatural reconstructed sentences.

### Cat 10-13: Reading

Required:

- parent `prerequisites` contains the reading text
- the question answer is directly derivable from that text
- N5/N4 text must be concrete and short

The deterministic gate checks text presence and length. LLM judging should check answer derivability and naturalness.

### Cat 14-17: Listening

Required:

- parent `prerequisites` contains a script or explicit situation
- scripts should use speaker markers such as `男：`, `女：`, `A：`, `B：`
- generic prompts like `次の問題を聞いて` are invalid when no script or situation is present

### Cat 18: 発話表現

Required:

- a concrete situation is present
- options are plausible utterances for that situation

## Curation: What Is Served

`curate_new_level_set` (`bin/98_curate_new_level_set.rs`) turns `output/new_level/questions`
into the set that is served. It never edits the source files: a row's document id comes
from its position in its file, so pruning in place would shift every later id away from
what Firestore and the answer history hold. (`prune_new_level_set` does edit in place; use
it only on a set that has not been imported.)

```text
overrides -> quality contracts -> keep policy -> duplicate removal
          -> output/new_level/curated/<dataset>.json   (rows to serve)
          -> reports/new_level_curation.json           (what was dropped and why)
```

- **Overrides** (`curation/new_level_overrides.json`): hand corrections by document id.
  `replace_text`, `set_option`, `set_instruction`, `set_question` (the stem of sub question
  `sub_index`, for a stem that repeats the passage), `set_completed_sentence` fix a row;
  `exclude` drops a row whose defect has no small fix. `rewrite` replaces the whole
  question when its form is broken but its point is worth keeping; the row keeps its
  document id, its `generated_by` becomes the `author` of the new text, and it needs a
  review like any row of that author. Every entry carries a `note` with the reason. An
  override that no longer matches its row is an error.
- **Vetted rows**: a row is vetted when its generator is in `CURATE_TRUSTED_GENERATORS`
  (default: `curation/trusted_generators.txt`, which `tools/review.py` and `tools/agy_generate.py` read too) or a review approved it by id in
  `curation/new_level_reviewed.json` (see "Review").
- **Keep policy** (`CURATE_POLICY`): vetted rows are kept under every policy.
  `trusted_only` (default, the serving policy) keeps nothing else;
  `trusted_plus_comprehension` also keeps unvetted reading and listening comprehension
  rows; `all_passing` keeps every row that passes and is what a review starts from.
- **Duplicate removal**: rows are considered in order of vetting (trusted generator, then
  reviewed, then the rest), so the better vetted row wins when two share content.
- **Option order**: the options of each served row are put in an order fixed by the row id
  and renumbered. Generators put the correct answer on option 4 in about one row in ten;
  after the shuffle the four positions are within a few points of each other. Options that
  all start with a digit keep their order.

`tools/publish_snapshot.sh` runs the curation and writes
`../jlpt-app-backend/data/questions.json.gz`. The backend builds that file into its binary
and serves from memory, so the served set changes when the backend is deployed, not when
Firestore changes.

`apply_new_level_curation` marks the dropped rows `quality_status = quarantine` in
Firestore (dry-run by default, `--restore` undoes it). Firestore is no longer what the
API serves, but admin statistics and the weekly monitor still read it.

## Review

Deterministic gates do not judge answers. A row from a generator that is not trusted is
served only after two different judges have read it. Each judge picks its own answer
before seeing the marked one and returns, per sub question:

- `verdict`: ok / wrong_answer / ambiguous / unanswerable / format
- `level_fit`: ok / too_hard / too_easy, against what a learner at the row's level handles

A row is approved when at least two different judges cover every sub question and all of
them say `ok` and `ok`. At least one judge must be a different model family from the
generator (the name before the first `-`; `tools/review.py` enforces it and refuses judge
names of an unknown family). An `ok` whose own answer is not the key counts as
`inconsistent`. A judge's rejection counts even when it skipped other sub questions. The prompt is `prompts/review_judge.md`; `tools/review.py` builds the batches
(`pending first|second`), takes the verdicts back (`merge <judge> <files>`) and rewrites
`curation/new_level_reviewed.json`. Every verdict is kept in `curation/reviews/*.jsonl`.

Rows from a trusted generator are read once the same way; the ones that are not ok are
looked at by hand and corrected or excluded through the overrides file.

A verdict belongs to the text it was given on. For a rewritten row, `merge` stores a hash
of the new text with the verdict, and verdicts on any other text of that row are ignored:
editing the rewrite again sends the row back to both judges.

One judge is not enough: of the rows one judge passed, a second judge of another family
rejected about a quarter.

### Growing the set

Two sources, both ending in the review above:

1. **Rows already generated.** `CURATE_POLICY=all_passing curate_new_level_set` lists what
   passes the contracts; `tools/review.py pending first` turns the unread ones into batches.
2. **New rows.** `tools/agy_generate.py generate <level> <category_id> <count>` asks a
   strong model for rows in the exact format of that level-category (it shows the model
   the instruction, the format rules and three trusted rows, and lists the words already
   used), drops the ones that fail the contracts (`check_question_file`), and `append`
   adds the rest to the end of the source file so they get document ids. `plan` shows how
   many each level-category still needs. It covers the vocabulary and sentence-grammar
   categories; passage-based categories have no generation format yet.

Generation and review went through `agy-run` (the Google subscription) where its quota
allowed, and through Claude agents otherwise. Do not fall back to a metered API key
without a decision to spend.

### 2026-12-02 Review of `new_level_20260529_balanced10x`

The served set was 8,600 rows: 860 from `gemini-3.5-flash` and 7,740 added by the
`balanced_10x` expansion with `gemini-2.5-flash-lite`.

- The format contracts reject findings in 63 of 86 files; all but a handful are in the
  expansion (identical options, 漢字読み with a blank where the kanji should be,
  用法 / 言い換え類義 / 表記 written as fill-in-the-blank, 文の組み立て whose options do
  not form the sentence, unfilled `〇〇` names, generation notes left in instructions).
- **Trusted rows (860)**: one judge read all 879 sub questions of the rows that pass the
  contracts: 822 ok (93.5%), 37 ambiguous, 17 typo or malformed text, 2 wrong answers,
  1 unanswerable. Of the 57 flagged rows, 20 were corrected, 33 excluded and 4 kept;
  10 more were corrected for defects the contracts found. 822 rows are served.
- **Expansion rows**: 4,529 pass the contracts and duplicate removal outside 文の文法1・2
  (those were not reviewed: a sample was 8% ok). 3,688 were read by a first judge and
  1,909 passed it; of the 1,263 that then got a second judge, 886 passed both. After the
  later contract additions and duplicate removal 857 are served.
  Still open: 646 rows (N1 471, N2 175) passed one judge and wait for a second; 841 rows
  are unread; `tools/review.py status` shows the current numbers.
- **New rows**: 807 generated through `agy` with `gemini-4-neon` for 30 level-categories
  passed the contracts (804 after duplicate removal). Claude Sonnet passed 801 and Claude
  Opus passed 793 of those; 793 are served. Five generation jobs did not run because the
  quota ended: N3 用法 (remainder), N3 文の文法1, N4 文脈規定, N4 言い換え類義,
  N4 文の文法2.

Result under `trusted_only`: 2,472 rows (2,499 sub questions) in 86 level-categories.

| Level | 文字・語彙 | 文法 | 読解 | 聴解 | Total |
| --- | --- | --- | --- | --- | --- |
| N1 | 228 | 99 | 136 | 116 | 579 |
| N2 | 221 | 106 | 169 | 109 | 605 |
| N3 | 148 | 63 | 118 | 113 | 442 |
| N4 | 143 | 55 | 66 | 111 | 375 |
| N5 | 200 | 92 | 73 | 106 | 471 |

Thin level-categories (under 15 rows) are mostly 文章の文法, 即時応答 / 発話表現 and the
five jobs above. Regenerate or review more rows to fill them; do not lower the gates.

### 2026-12-12 Repair of the questions learners marked bad

Learners had marked 68 questions "いまいち" (78 votes). 60 of them belong to this dataset:

- 59 were already out of the served set: the contracts had rejected 43, and 16 had not been
  approved (11 failed a judge, 4 had not been read, 1 had passed only one judge).
- 1 was served (`n1__cat_08_1__q03`). Its content is correct; it stays as it is.

All 59 were rewritten through `rewrite` overrides by `claude-opus-5-5`, keeping the category
and, where the level and the words already in use allowed, the word or pattern. `gemini-4`
and `claude-sonnet` then judged them: 52 passed both at once, 7 were rewritten again (one of
them three more times) until both passed. The served set grew from 2,472 to 2,531 rows
(2,558 sub questions): N1 +41, N2 +2, N3 +1, N4 +10, N5 +5.

The other 8 voted questions are not in this dataset: 7 belong to the legacy set, and 1 no
longer exists. Votes are not reset by a rewrite, so the admin page still shows the old ones.

### 2026-12-21 Second reading of the served set by many cheap readers

The 2,531 served rows were read again by 400 Claude Haiku agents, and every flag was checked
by Claude Opus against the row before anything changed:

- 70 agents read about 36 rows each with the criteria of `prompts/review_judge.md`.
- 100 agents each read one level-category with a checklist for it: other accepted readings
  (漢字読み), other correct writings (表記), the other orders of the chunks (文の組み立て),
  every option in the blank (文脈規定, 文の文法1), the arithmetic (情報検索), the speaker the
  question asks about (聴解).
- 180 agents solved the rows without the answer key, two per row. They matched the key on
  98.5% and 98.9% of the 2,558 sub questions; the 16 where both disagreed went to the judge.

The judge confirmed 124 of 233 flags. None was a wrong key. They were two defensible
options (64), format defects (51: typos, an instruction that mentions a picture or a blank
printed page that the app does not show, a listening instruction that says to read, a stem
that repeats the passage, leftover headings), duplicates (8) and one level fit. Data lint
over the whole set added the same target word asked twice in one level-category.

Result through `curation/new_level_overrides.json`: 75 rows corrected (mostly a distractor
that was also correct, rewritten into a clear misuse), 25 rows excluded (21 duplicates of a
word or scene, two 文の組み立て and one ポイント理解 that need a rewrite, and n4 cat_06 q03
whose kana headword also reads 誤る), and n4 cat_06 q08 came in once the two rows it
duplicated were excluded. The served set is
2,507 rows (2,534 sub questions). `set_question` was added for the stems that repeated the
passage. N5 発話表現 is down to 11 rows.

## Legacy Firestore Cleanup

Existing data is handled with soft quarantine:

- `bin/98_audit_n5_quality.rs`
- `bin/98_llm_audit_n5_quality.rs`
- `bin/98_export_firestore_corpus.rs`

For legacy data, prefer:

1. deterministic audit
2. LLM quality audit for naturalness and level fit
3. quarantine or human review
4. regenerate rather than patching ambiguous rows

## Regeneration Policy

When a whole category is unstable, disable the category in delivery and regenerate from the contract. Do not preserve a category just to keep counts high.

Minimum regeneration acceptance:

- stage 1.5 passes
- dedup removes no large cluster from the batch
- sample manual/LLM review passes
- Firestore export confirms no `quality_status` anomalies
