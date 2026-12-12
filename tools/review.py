#!/usr/bin/env python3
"""Row-by-row review of generated questions: build batches for a judge, merge its verdicts.

    tools/review.py pending first|second [--out DIR] [--max-bytes N] [--exclude-judge NAME]
    tools/review.py merge <judge-name> <result.jsonl> [...]
    tools/review.py status

A row is approved, and so served, when at least two different judges have read it and every
one of them gave verdict "ok" and level_fit "ok" on every sub question. Give each judge a
name that says which model it is (claude-sonnet, claude-opus, gemini-4, ...); two runs of
the same model count as one judge. At least one judge should be a different model family
from the row's generator.

`pending first` lists rows nobody has read; `pending second` lists rows one judge passed.
Both write JSON Lines batches, one level per file, in the shape prompts/review_judge.md
describes. Send a batch to a judge with that prompt in front, for example

    cat prompts/review_judge.md <batch.jsonl> | agy-run --text-only > <batch>.out

and feed the answers back with `merge`. Verdicts are kept in curation/reviews/*.jsonl;
`merge` rewrites curation/new_level_reviewed.json from all of them.

Candidates are the rows `CURATE_POLICY=all_passing curate_new_level_set` keeps, so run that
first (and run it with the serving policy again before publishing a snapshot).
"""

import collections
import datetime
import glob
import hashlib
import json
import os
import sys

DATASET = os.environ.get("NEW_LEVEL_DATASET", "new_level_20260529_balanced10x")
CURATED = f"output/new_level/curated/{DATASET}.json"
REVIEWS = "curation/reviews"
REVIEWED = "curation/new_level_reviewed.json"
OVERRIDES = "curation/new_level_overrides.json"
TRUSTED_GENERATORS = set(
    os.environ.get("CURATE_TRUSTED_GENERATORS", "gemini-3.5-flash").split(",")
)
NOTE = (
    "1問ずつの採点で、2つの異なる採点モデルがどちらも「問題なし」かつ「レベルに合う」と判定した行。"
    "採点記録は curation/reviews/ にある。"
)


def group_of(category):
    if any(name in category for name in ("内容理解", "統合理解", "主張理解", "情報検索")):
        return "reading"
    if any(name in category for name in ("課題理解", "ポイント理解", "概要理解")):
        return "listening"
    if category == "文章の文法":
        return "bunsho"
    if "文法" in category:
        return "grammar"
    if any(name in category for name in ("発話", "即時応答")):
        return "utterance"
    return "vocab"


def rewrites():
    """id -> short hash of the text an override gave the row, for rows rewritten by hand."""
    if not os.path.exists(OVERRIDES):
        return {}
    return {
        entry["id"]: hashlib.sha256(
            json.dumps(entry["rewrite"], ensure_ascii=False, sort_keys=True).encode()
        ).hexdigest()[:12]
        for entry in json.load(open(OVERRIDES))
        if "rewrite" in entry
    }


def load_records():
    """id -> judge -> q_index -> record, over every review file.

    A verdict counts for the text it was given on: once a row is rewritten, the verdicts on
    its earlier text are left out.
    """
    current = rewrites()
    records = collections.defaultdict(lambda: collections.defaultdict(dict))
    for path in sorted(glob.glob(f"{REVIEWS}/*.jsonl")):
        for line in open(path):
            line = line.strip()
            if line:
                record = json.loads(line)
                if record.get("rewrite") != current.get(record["id"]):
                    continue
                records[record["id"]][record["judge"]][int(record["q_index"])] = record
    return records


def judgments(row_records, sub_count):
    """judge -> True/False for the judges that covered every sub question."""
    result = {}
    for judge, by_index in row_records.items():
        if set(by_index) == set(range(sub_count)):
            result[judge] = all(
                r.get("verdict") == "ok" and r.get("level_fit") == "ok" for r in by_index.values()
            )
    return result


def candidates():
    if not os.path.exists(CURATED):
        sys.exit(f"{CURATED} not found; run CURATE_POLICY=all_passing curate_new_level_set first")
    return [row for row in json.load(open(CURATED)) if row.get("generated_by") not in TRUSTED_GENERATORS]


def judge_input(row):
    return {
        "id": row["id"],
        "group": group_of(row["category_name"]),
        "level": f"N{row['level_id']}",
        "category": row["category_name"],
        "instruction": row["sentence"],
        "passage": row.get("prerequisites") or "",
        "questions": [
            {
                "question": sub.get("sentence"),
                "options": {a["key"]: a["value"] for a in sub["select_answer"]},
                "marked_answer": sub["answer"],
            }
            for sub in row["sub_questions"]
        ],
    }


def pending(stage, out_dir, max_bytes, exclude_judge):
    records = load_records()
    by_level = collections.defaultdict(list)
    for row in candidates():
        state = judgments(records.get(row["id"], {}), len(row["sub_questions"]))
        if stage == "first" and not state:
            by_level[row["level_id"]].append(row)
        elif stage == "second" and len(state) == 1 and all(state.values()):
            if exclude_judge not in state:
                by_level[row["level_id"]].append(row)

    os.makedirs(out_dir, exist_ok=True)
    total = 0
    for level in sorted(by_level):
        chunk, size, part = [], 0, 0
        for row in by_level[level] + [None]:
            line = json.dumps(judge_input(row), ensure_ascii=False) if row else None
            line_bytes = len(line.encode()) if line else 0
            if chunk and (row is None or size + line_bytes > max_bytes):
                part += 1
                path = f"{out_dir}/{stage}_n{level}_{part:02d}.jsonl"
                open(path, "w").write("\n".join(chunk) + "\n")
                print(f"{path}: {len(chunk)} rows")
                total += len(chunk)
                chunk, size = [], 0
            if line:
                chunk.append(line)
                size += line_bytes
    print(f"{stage}: {total} rows pending")


def rebuild_reviewed(records):
    sub_counts = {row["id"]: len(row["sub_questions"]) for row in candidates()}
    approved = []
    for row_id, row_records in records.items():
        # A row that curation no longer keeps cannot be checked for completeness here;
        # keep its earlier approval only if every recorded judge covered the same subs.
        count = sub_counts.get(row_id) or max(len(by_index) for by_index in row_records.values())
        state = judgments(row_records, count)
        if len(state) >= 2 and all(state.values()):
            approved.append(row_id)
    with open(REVIEWED, "w") as out:
        json.dump({"note": NOTE, "approved": sorted(approved)}, out, ensure_ascii=False, indent=1)
        out.write("\n")
    return approved


def merge(judge, paths):
    known = {row["id"]: len(row["sub_questions"]) for row in candidates()}
    current = rewrites()
    os.makedirs(REVIEWS, exist_ok=True)
    target = f"{REVIEWS}/{datetime.date.today().isoformat()}.jsonl"
    added = skipped = 0
    with open(target, "a") as out:
        for path in paths:
            for line in open(path):
                line = line.strip()
                if not line.startswith("{"):
                    continue
                try:
                    answer = json.loads(line)
                except json.JSONDecodeError:
                    skipped += 1
                    continue
                if answer.get("id") not in known or answer.get("verdict") is None:
                    skipped += 1
                    continue
                record = {
                    "id": answer["id"],
                    "q_index": int(answer.get("q_index", 0)),
                    "judge": judge,
                    "verdict": answer.get("verdict"),
                    "level_fit": answer.get("level_fit"),
                    "judge_answer": answer.get("your_answer"),
                    "marked_answer": answer.get("marked_answer"),
                    "note": answer.get("note") or "",
                }
                if answer["id"] in current:
                    record["rewrite"] = current[answer["id"]]
                out.write(json.dumps(record, ensure_ascii=False) + "\n")
                added += 1
    approved = rebuild_reviewed(load_records())
    print(f"{judge}: {added} verdicts added to {target}, {skipped} lines skipped; {len(approved)} rows approved")


def status():
    records = load_records()
    counts = collections.Counter()
    pairs = collections.Counter()
    for row in candidates():
        state = judgments(records.get(row["id"], {}), len(row["sub_questions"]))
        level = f"N{row['level_id']}"
        if not state:
            counts[(level, "not read")] += 1
        elif not all(state.values()):
            counts[(level, "rejected")] += 1
        elif len(state) == 1:
            counts[(level, "one judge ok")] += 1
        else:
            counts[(level, "approved")] += 1
            pairs["+".join(sorted(state))] += 1
    for level in sorted({key[0] for key in counts}):
        print(level, {state: counts[(level, state)] for state in ("approved", "one judge ok", "rejected", "not read")})
    print("approved by judge pair:", dict(pairs))


def main():
    args = sys.argv[1:]

    def option(name, default):
        return args[args.index(name) + 1] if name in args else default

    if args[:1] == ["pending"] and len(args) >= 2 and args[1] in ("first", "second"):
        pending(
            args[1],
            option("--out", "output/new_level/review"),
            int(option("--max-bytes", "90000")),
            option("--exclude-judge", None),
        )
    elif args[:1] == ["merge"] and len(args) >= 3:
        merge(args[1], args[2:])
    elif args[:1] == ["status"]:
        status()
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
