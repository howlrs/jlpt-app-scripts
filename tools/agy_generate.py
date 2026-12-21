#!/usr/bin/env python3
"""Generate new questions for one level-category through agy (the Google subscription),
then keep the rows that pass the quality contracts.

    tools/agy_generate.py plan [--target 30]
    tools/agy_generate.py generate <level> <category_id> <count> [tag]
    tools/agy_generate.py append <level>_cat<NN>[-tag] [...]

`generate` writes output/new_level/generated/<level>_cat<NN>[-tag].json (rows that pass the
contracts) and .rejected.json. A tag keeps a second run for the same category apart. Nothing is served from there. `append` adds those rows to
the end of the matching file under output/new_level/questions, which gives them document
ids; they are still served only after a review approves them by id
(curation/new_level_reviewed.json).

Run from the jlpt-app-scripts root. Needs `agy-run` on PATH and
`cargo build --bin check_question_file`.
"""

import collections
import glob
import json
import os
import random
import re
import subprocess
import sys

import curation_common

DATASET = os.environ.get("NEW_LEVEL_DATASET", "new_level_20260529_balanced10x")
SOURCE = "output/new_level/questions"
GENERATED = "output/new_level/generated"
CURATED = f"output/new_level/curated/{DATASET}.json"
CHECKER = "target/debug/check_question_file"
GENERATED_BY = "gemini-4-neon"

LEVEL_GUIDE = {
    "n5": "N5: 基本語彙約800語、漢字約100字。です・ます体の短い文。文は分かち書き（語の間に空白）で、漢字はN5の漢字だけを使い、ほかはひらがなで書く。",
    "n4": "N4: 基本語彙約1,500語、漢字約300字。日常の基本的な文法。N4までの漢字を使い、難しい語はひらがなで書く。",
    "n3": "N3: 語彙約3,700語、漢字約650字。日常的な話題を自然な文で。",
    "n2": "N2: 語彙約6,000語、漢字約1,000字。新聞・解説文に出る語彙と文法。",
    "n1": "N1: 語彙約10,000語、漢字約2,000字。抽象的・論理的な文章に出る高度な語彙と文法。",
}

# What each category asks of the learner, as the contracts in bin/quality_contracts.rs check it.
FORMAT = {
    "漢字読み": (
        "stem: 文の中の出題語（漢字を含む語）を【】で囲む。\n"
        "options: 出題語の読みをひらがなで4つ。正解1つと、実際に間違えやすい誤読3つ"
        "（清音と濁音、長音・促音の有無、別の音読み・訓読み）。語尾に字を足しただけの読みや、"
        "ほかの語の読みをそのまま並べることはしない。\n"
        "target: 出題語。"
    ),
    "表記": (
        "stem: 文の中の出題語をひらがなで書き、【】で囲む。\n"
        "options: その語の漢字表記を4つ。正解1つと、形や音が似た漢字を使った誤った表記3つ。\n"
        "target: 出題語の正しい漢字表記。"
    ),
    "語形成": (
        "stem: 複合語・派生語の一部を（　　）にした文。例:「先入（　　）を排して事実に向き合う。」\n"
        "options: （　　）に入る語構成要素（接頭辞・接尾辞・語の一部、1〜2字）を4つ。"
        "正解以外を入れると実在しない語になるようにする。\n"
        "target: 完成する語。"
    ),
    "文脈規定": (
        "stem: （　　）を1つ含む文。\n"
        "options: （　　）に入る語を4つ。同じ品詞で意味の近い語にし、文脈に合うのは1つだけにする。\n"
        "target: 正解の語。"
    ),
    "言い換え類義": (
        "stem: 文の中の出題語（句）を【】で囲む。\n"
        "options: 言い換えの候補を4つ。意味が最も近いものは1つだけ。出題語そのものは選択肢に入れない。\n"
        "target: 出題語。"
    ),
    "用法": (
        "stem: 【出題語】だけを書く（文にしない）。\n"
        "options: 出題語を使った文を4つ。正しい使い方は1つだけ。ほかの3つは、その語では意味が通らない"
        "（別の語なら自然になる）文にする。どの文にも出題語をそのまま、または活用した形で入れる。\n"
        "target: 出題語。"
    ),
    "文の文法1 (文法形式の判断)": (
        "stem: （　　）を1つ含む文。\n"
        "options: （　　）に入る文法形式を4つ。前後との接続の形まで含めて、正しいものは1つだけにする。\n"
        "target: 正解の文法形式。"
    ),
    "文の文法2 (文の組み立て)": (
        "stem: 「＿＿＿　＿＿＿　★　＿＿＿」のように、空所3つと★1つ（合わせて4か所）を含む文。"
        "★の位置は問題ごとに変えてよい。空所の外側の語句は文中にそのまま書く。\n"
        "options: 4か所に1つずつ入る語句を4つ。4つすべてを使うと文が完成する。"
        "助詞・活用・文型によって並べ方が一通りに決まるようにする。"
        "位置を入れ替えても自然な要素（副詞、「〜と」「〜で」「〜まで」などの補語どうし）を2つ以上含めない。"
        "空所の外に書いた語句を選択肢に入れない。\n"
        "completed: 完成した文（選択肢を正しい順に入れたもの）。\n"
        "answer: ★に入る語句の番号。\n"
        "target: 中心になる文法形式。"
    ),
}

SCENES = "学校、仕事、買い物、旅行、健康、天気、趣味、家族、交通、料理、住まい、季節の行事、友人との約束、ニュース"


def level_id(level):
    return int(level[1])


def source_files(level, category_id):
    return sorted(glob.glob(f"{SOURCE}/{level}/cat_{int(category_id):02d}_*.json"))


def load_curated():
    if not os.path.exists(CURATED):
        sys.exit(f"{CURATED} not found; run curate_new_level_set first")
    return json.load(open(CURATED))


def marked_target(stem):
    for pattern in (r"【([^】]+)】", r"<u>(.+?)</u>", r"[（(]([^（）()\s　_＿]+)[）)]"):
        match = re.search(pattern, stem or "")
        if match and match.group(1).strip():
            return match.group(1).strip()
    return None


def tested_item(row):
    sub = row["sub_questions"][0]
    target = marked_target(sub.get("sentence"))
    if target:
        return target
    return next((a["value"] for a in sub["select_answer"] if a["key"] == sub["answer"]), "")


def served_rows(level, category_id):
    """Rows of this level-category that curation currently keeps (the file holds them)."""
    return [
        row
        for row in load_curated()
        if row["level_id"] == level_id(level) and str(row["category_id"]) == str(category_id)
    ]


def used_items(level, category_id):
    """Every target already taken in this level-category: all source rows (served or not,
    reviewed or not) and the rows of earlier `generate` runs that are not appended yet."""
    paths = source_files(level, category_id) + [
        path
        for path in sorted(glob.glob(f"{GENERATED}/{level}_cat{int(category_id):02d}*.json"))
        if not path.endswith((".rejected.json", ".candidate.json"))
    ]
    items = set()
    for path in paths:
        for row in json.load(open(path)):
            if row.get("sub_questions"):
                item = tested_item(row)
                if item:
                    items.add(item)
    return items


def build_prompt(level, category_id, count):
    rows = served_rows(level, category_id)
    # The same rule as curation: a trusted generator, or approved by a review.
    trusted_names = curation_common.trusted_generators()
    approved = curation_common.approved_ids()
    trusted = [row for row in rows if curation_common.is_vetted(row, trusted_names, approved)]
    if not trusted:
        sys.exit(f"no trusted rows for {level} category {category_id}; nothing to model the format on")
    category = trusted[0]["category_name"]
    if category not in FORMAT:
        sys.exit(f"no format rules for category '{category}'")
    instruction = collections.Counter(row["sentence"] for row in trusted).most_common(1)[0][0]

    examples = []
    for row in trusted[:3]:
        sub = row["sub_questions"][0]
        options = [a["value"] for a in sub["select_answer"]]
        example = {
            "stem": sub["sentence"],
            "options": options,
            "answer": int(sub["answer"]),
            "target": tested_item(row),
        }
        examples.append(json.dumps(example, ensure_ascii=False))
    used = sorted(used_items(level, category_id) | {tested_item(row) for row in rows if tested_item(row)})

    prompt = f"""あなたは日本語能力試験（JLPT）の作問の専門家です。{level.upper()}の「{category}」の四択問題を{count}問、新しく作ってください。

# 学習者に表示される設問文（全問共通。出力には含めない）
{instruction}

# 形式（厳守）
{FORMAT[category]}

# レベル
{LEVEL_GUIDE[level]}
このレベルの学習者にとって易しすぎず難しすぎない語・文法を選ぶこと。

# 品質の条件
- 正解は必ず1つだけ。注意深い母語話者が「これも正しい」と言える選択肢を残さない。
- 文は自然な日本語にする。場面・話題は問題ごとに変える（{SCENES}など）。同じ書き出しや同じ文型を繰り返さない。
- {count}問の出題語（target）はすべて異なるものにする。
- 次の出題語はすでに使われているので使わない: {"、".join(used) if used else "（なし）"}
- 伏せ字（〇〇、△△）、英単語、Markdown、HTMLタグ、説明文は書かない。
- 正解の位置は気にしなくてよい（あとで並べ替える）。

# 例（同じレベル・カテゴリの既存の問題）
{chr(10).join(examples)}

# 出力
JSON Lines のみを出力する。前置き・後書き・コードフェンスは書かない。1行に1問:
{{"stem": "...", "options": ["...", "...", "...", "..."], "answer": 正解の番号(1〜4), "target": "..."{', "completed": "完成した文"' if "文の文法2" in category else ""}}}
"""
    return prompt, instruction, category


def match_marker(stem, instruction):
    """Mark the target the way the instruction names it: 【語】 becomes （語） when the
    instruction points at （　） and not at 【】."""
    if "【" not in instruction and re.search(r"[（(][\s　]*[）)]", instruction):
        return re.sub(r"【([^】]+)】", r"（\1）", stem)
    return stem


def to_row(item, level, category_id, category, instruction, rng):
    options = [str(option).strip() for option in item["options"]]
    answer_index = int(item["answer"]) - 1
    if len(options) != 4 or not 0 <= answer_index < 4:
        raise ValueError("needs four options and an answer from 1 to 4")
    order = list(range(4))
    rng.shuffle(order)
    select_answer = [
        {"key": str(position + 1), "value": options[original]}
        for position, original in enumerate(order)
    ]
    row = {
        "id": None,
        "level_id": 0,
        "level_name": level,
        "category_id": str(category_id),
        "category_name": category,
        "sentence": instruction,
        "prerequisites": "",
        "sub_questions": [
            {
                "id": 0,
                "sentence": match_marker(str(item["stem"]).strip(), instruction),
                "prerequisites": "",
                "select_answer": select_answer,
                "answer": str(order.index(answer_index) + 1),
            }
        ],
        "generated_by": GENERATED_BY,
    }
    if "文の文法2" in category:
        row["quality_meta"] = {
            "completed_sentence": str(item.get("completed", "")).strip(),
            "star_term": options[answer_index],
        }
    return row


def generate(level, category_id, count, tag=""):
    prompt, instruction, category = build_prompt(level, category_id, count)
    job = f"{level}_cat{int(category_id):02d}" + (f"-{tag}" if tag else "")
    os.makedirs(GENERATED, exist_ok=True)
    try:
        # Exclusive create: a job that another run has already started is left to that run.
        with open(f"{GENERATED}/{job}.prompt.txt", "x") as prompt_file:
            prompt_file.write(prompt)
    except FileExistsError:
        print(f"{job}: already started (remove {GENERATED}/{job}.* to run it again)")
        return

    result = subprocess.run(
        ["agy-run", "--text-only", "--effort", "high", "--timeout", "1700", "--no-stdin", prompt],
        capture_output=True,
        text=True,
    )
    open(f"{GENERATED}/{job}.raw.txt", "w").write(result.stdout)
    if result.returncode != 0:
        sys.exit(f"{job}: agy-run exit {result.returncode}: {result.stderr.strip()[-300:]}")

    rng = random.Random(job)
    rows, malformed = [], 0
    for line in result.stdout.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            rows.append(to_row(json.loads(line), level, category_id, category, instruction, rng))
        except (ValueError, KeyError, TypeError):
            malformed += 1

    candidate_path = f"{GENERATED}/{job}.candidate.json"
    json.dump(rows, open(candidate_path, "w"), ensure_ascii=False, indent=1)
    check = subprocess.run([CHECKER, candidate_path], capture_output=True, text=True)
    if check.returncode != 0:
        sys.exit(f"{job}: {CHECKER} failed: {check.stderr.strip()[-300:]}")
    failures = {failure["index"]: failure["reasons"] for failure in json.loads(check.stdout)}

    passed = [row for index, row in enumerate(rows) if index not in failures]
    rejected = [
        {"reasons": failures[index], "row": row} for index, row in enumerate(rows) if index in failures
    ]
    json.dump(passed, open(f"{GENERATED}/{job}.json", "w"), ensure_ascii=False, indent=1)
    json.dump(rejected, open(f"{GENERATED}/{job}.rejected.json", "w"), ensure_ascii=False, indent=1)
    os.remove(candidate_path)
    print(f"{job} [{category}] asked={count} parsed={len(rows)} malformed={malformed} passed={len(passed)} rejected={len(rejected)}")


def append(jobs):
    for job in jobs:
        level, category = job.split("_cat")
        files = source_files(level, int(category.split("-")[0]))
        if len(files) != 1:
            sys.exit(f"{job}: expected one source file, found {files}")
        new_rows = json.load(open(f"{GENERATED}/{job}.json"))
        existing = json.load(open(files[0]))
        known = {json.dumps(row["sub_questions"], ensure_ascii=False, sort_keys=True) for row in existing}
        fresh = [
            row
            for row in new_rows
            if json.dumps(row["sub_questions"], ensure_ascii=False, sort_keys=True) not in known
        ]
        # Rows go at the end only: a document id is a row's position in its file.
        json.dump(existing + fresh, open(files[0], "w"), ensure_ascii=False, indent=2)
        print(f"{job}: appended {len(fresh)} rows to {files[0]} (now {len(existing) + len(fresh)})")


def plan(target):
    trusted_names = curation_common.trusted_generators()
    approved = curation_common.approved_ids()
    counts = collections.Counter()
    names = {}
    for row in load_curated():
        key = (f"n{row['level_id']}", int(row["category_id"]))
        names[key] = row["category_name"]
        if curation_common.is_vetted(row, trusted_names, approved):
            counts[key] += 1
    for key in sorted(names):
        need = max(0, target - counts[key])
        marker = "" if names[key] in FORMAT else "  (no generation format)"
        print(f"{key[0]} cat{key[1]:02d} {names[key]:<24} served={counts[key]:3d} need={need:3d}{marker}")


def main():
    args = sys.argv[1:]
    if args[:1] == ["plan"]:
        plan(int(args[args.index("--target") + 1]) if "--target" in args else 30)
    elif args[:1] == ["generate"] and len(args) in (4, 5):
        generate(args[1], args[2], int(args[3]), *args[4:])
    elif args[:1] == ["append"] and len(args) > 1:
        append(args[1:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
