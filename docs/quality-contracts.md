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

The backend excludes `quarantine` and `needs_human_review`. Delivery also respects
`QUESTION_DATASET`: unset or `legacy` serves legacy rows; `new_level_20260529`
serves only rows from that dataset. Switchback is therefore an environment change,
not a destructive Firestore operation.

## Pipeline Gates

### Stage 1.5: Quality Contracts

Implemented in:

- `bin/1_5_validate_questions.rs`
- `bin/quality_contracts.rs`

This stage rejects generated questions with:

- missing sub questions
- generic instruction-only prompts
- `★` as an option
- order sequences as options, such as `2 3 1 4` or `2→3→1→4`
- excessive beginner-level kanji load
- N5/N4 business or abstract contexts
- missing reading text
- missing listening script or situation
- missing speaking situation
- category-specific structure failures

### Stage 2: Dedup

Exact dedup currently uses:

```text
L{level_id}|OPT[{sorted_normalized_values}]|ANS[{normalized_answer_value}]
```

This removes surface variants that keep the same option set and answer. Near-duplicate detection should be added as a pre-insert warning or rejection gate when the corpus grows again.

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
