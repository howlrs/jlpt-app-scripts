#!/bin/bash
set -euo pipefail

# 配信する問題のスナップショットを作り、backend に置く。
# Usage: tools/publish_snapshot.sh            (jlpt-app-scripts のルートで実行)
#        CURATE_POLICY=trusted_plus_comprehension tools/publish_snapshot.sh
#
# 1. curate_new_level_set で output/new_level/questions から配信してよい行を切り出す
# 2. その結果を gzip して ../jlpt-app-backend/data/questions.json.gz に置く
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
# -n: 時刻を埋め込まない。同じ内容なら同じファイルになり、差分が内容の変更だけを表す。
gzip -9 -n -c "${CURATED}" > "${SNAPSHOT}"

python3 - "$CURATED" <<'PY'
import json, sys
rows = json.load(open(sys.argv[1]))
print(f"snapshot: {len(rows)}問 / {sum(len(q['sub_questions']) for q in rows)}設問")
PY
echo "written: ${SNAPSHOT}"
echo "next: (cd ${BACKEND_DIR} && cargo test) で整合性を確認し、コミットしてデプロイする"
