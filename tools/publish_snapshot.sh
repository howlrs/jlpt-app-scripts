#!/bin/bash
set -euo pipefail

# 配信する問題のスナップショットを作り、backend に置く。
# Usage: tools/publish_snapshot.sh            (jlpt-app-scripts のルートで実行)
#        CURATE_POLICY=trusted_plus_comprehension tools/publish_snapshot.sh
#
# 1. curate_new_level_set で output/new_level/questions から配信してよい行を切り出す
# 2. 聴解・発話の行に、今の文面で作ってある音声の URL を付ける (tools/tts_generate.py、tools/README.md)
# 3. その結果を gzip し、現在のスナップショットと件数を比べて ../jlpt-app-backend/data/questions.json.gz に置く
#    (カテゴリが消える / 総数が2%超減る場合は中断。ALLOW_SHRINK=1 で許可、MAX_SHRINK で閾値)
#
# 置いただけでは本番は変わらない。backend をコミット・デプロイして初めて配信内容が変わる。

DATASET="${NEW_LEVEL_DATASET:-new_level_20260529_balanced10x}"
BACKEND_DIR="${BACKEND_DIR:-../jlpt-app-backend}"
CURATED="output/new_level/curated/${DATASET}.json"
SNAPSHOT="${BACKEND_DIR}/data/questions.json.gz"

if [ ! -d "${BACKEND_DIR}/src" ]; then
    echo "ERROR: backend が見つかりません: ${BACKEND_DIR} (BACKEND_DIR で指定できます)"
    exit 1
fi

NEW_LEVEL_DATASET="${DATASET}" cargo run --quiet --bin curate_new_level_set

mkdir -p "$(dirname "${SNAPSHOT}")"

# 聴解・発話の行に、今の文面から作った音声 (curation/audio_manifest.json) の URL を付ける。
# 文面が変わって音声が古くなった行には付けない。tools/tts_generate.py で作り直してから再実行する。
SERVED="${CURATED%.json}.served.json"
python3 - "${CURATED}" "${SERVED}" <<'PY'
import json, os, sys

sys.path.insert(0, "tools")
import tts_common as tts

curated_path, served_path = sys.argv[1], sys.argv[2]
rows = json.load(open(curated_path))
manifest = tts.load_manifest()
speech = with_audio = 0
for row in rows:
    if not tts.speech_script(row):
        continue
    speech += 1
    url = tts.audio_url(row, manifest)
    if url:
        row["audio"] = url
        with_audio += 1
# curate_new_level_set と同じ書式 (2 スペースのインデント、末尾の改行なし) で書く
with open(served_path, "w") as out:
    out.write(json.dumps(rows, ensure_ascii=False, indent=2))
print(f"audio: {with_audio}/{speech} listening and utterance rows")
if with_audio < speech:
    print(f"WARNING: {speech - with_audio} rows have no audio for their current text; "
          "run tools/tts_generate.py, then this script again")
PY

# 先に一時ファイルへ書き、現在のスナップショットと比べてから置き換える。
# -n: 時刻を埋め込まない。同じ内容なら同じファイルになり、差分が内容の変更だけを表す。
TMP="${SNAPSHOT}.tmp"
trap 'rm -f "${TMP}"' EXIT
gzip -9 -n -c "${SERVED}" > "${TMP}"

# 件数の比較。カテゴリが消える、または総数が MAX_SHRINK (既定 2%) を超えて減るときは中断する。
# 意図した縮小なら ALLOW_SHRINK=1 を付けて再実行する。
python3 - "${CURATED}" "${SNAPSHOT}" "${MAX_SHRINK:-0.02}" "${ALLOW_SHRINK:-0}" <<'PY'
import collections, gzip, json, os, sys

curated_path, current_path, max_shrink, allow = sys.argv[1], sys.argv[2], float(sys.argv[3]), sys.argv[4] == "1"
rows = json.load(open(curated_path))


def counts(rows):
    levels, cats = collections.Counter(), collections.Counter()
    for q in rows:
        levels[q["level_name"]] += 1
        cats[(q["level_name"], str(q["category_id"]), q["category_name"])] += 1
    return levels, cats


new_levels, new_cats = counts(rows)
print(f"snapshot: {len(rows)}問 / {sum(len(q['sub_questions']) for q in rows)}設問")
if not os.path.exists(current_path):
    print("current snapshot: none (first write)")
    sys.exit(0)

old_rows = json.load(gzip.open(current_path, "rt"))
old_levels, old_cats = counts(old_rows)
print(f"current : {len(old_rows)}問 -> new {len(rows)}問 ({len(rows) - len(old_rows):+d})")
for level in sorted(set(old_levels) | set(new_levels)):
    if old_levels[level] != new_levels[level]:
        print(f"  {level}: {old_levels[level]} -> {new_levels[level]} ({new_levels[level] - old_levels[level]:+d})")
for key in sorted(set(old_cats) | set(new_cats)):
    if old_cats[key] != new_cats[key]:
        print(f"    {key[0]} cat{key[1]} {key[2]}: {old_cats[key]} -> {new_cats[key]} ({new_cats[key] - old_cats[key]:+d})")
old_ids, new_ids = {q["id"] for q in old_rows}, {q["id"] for q in rows}
print(f"  rows removed: {len(old_ids - new_ids)}, added: {len(new_ids - old_ids)}")

problems = []
gone = [k for k in old_cats if new_cats[k] == 0]
if gone:
    problems.append(f"{len(gone)} categories disappear: {gone[:5]}")
if old_rows and len(rows) < len(old_rows) * (1 - max_shrink):
    problems.append(f"total drops {len(old_rows)} -> {len(rows)} (more than {max_shrink:.0%})")
if problems and not allow:
    print("ERROR: " + "; ".join(problems), file=sys.stderr)
    print("ERROR: snapshot NOT replaced. If the shrink is intended, run again with ALLOW_SHRINK=1", file=sys.stderr)
    sys.exit(1)
if problems:
    print("WARNING (ALLOW_SHRINK=1): " + "; ".join(problems))
PY

mv "${TMP}" "${SNAPSHOT}"
echo "written: ${SNAPSHOT}"
echo "next: (cd ${BACKEND_DIR} && cargo test) で整合性を確認し、コミットしてデプロイする"
