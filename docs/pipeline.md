# jlpt-app-scripts パイプライン仕様

## パイプライン全体像

```
[0] AI問題生成 ──▶ [1] JSONパース ──▶ [1.5] バリデーション ──▶ [2] 重複排除
                                                                      │
[99] DB投入 ◀── [5] カテゴリ抽出 ◀── [4] レベル正規化 ◀── [3] ID採番 ◀┘
```

パイプライン全体は `run_pipeline.sh` で一括実行できる。各スクリプトは独立したバイナリとして順番に実行する。

## 生成方式

### カテゴリベース生成

問題生成はカテゴリベースで行う。各レベルに定義されたカテゴリ（文法、語彙、読解など）ごとにプロンプトを構成し、カテゴリに特化した問題を生成する。これにより、カテゴリ分布の偏りを防ぎ、均質な問題セットを生成する。

### モデルフォールバック

`GEMINI_MODELS` 環境変数にカンマ区切りで2つのモデルを指定する。プライマリモデルが失敗した場合、セカンダリモデルにフォールバックする。各問題の `generated_by` フィールドに実際に使用されたモデル名が記録される。

### チェックポイント/リジューム

問題生成（Script 0）はチェックポイント機能を備える。中断しても既に生成済みのファイルをスキップし、未完了分から再開できる。

## スクリプト詳細

### Script 0: `create_questions` (0_create_questions.rs)

**機能:** Google Gemini APIを使ったJLPT問題のカテゴリベース自動生成

**処理内容:**
1. 環境変数 `GOOGLE_GEMINI_API_KEY`, `GEMINI_MODELS`, `GENERATE_COUNT`, `REQUEST_INTERVAL` を読込
2. プロンプトファイルを読込：
   - `prompts/create-question_to_json.md` - 生成指示
   - `prompts/base-info.md` - JLPT基本情報
   - `prompts/{level}/ja-question.md` - レベル別詳細
3. N1〜N5の各レベル・各カテゴリに対しAPIリクエスト
4. `REQUEST_INTERVAL` 秒間隔でリクエスト、失敗時フォールバックモデルに切替、さらに失敗時120秒待機後リトライ
5. `output/questions/{level}/{timestamp}.json` に保存
6. 各問題に `generated_by` フィールドとしてモデル名を記録

**出力例:** `output/questions/n3/1709744000.json`

---

### Script 0t: `create_targeted` (0_create_targeted.rs)

**機能:** ポジショニングマップ方式によるギャップカテゴリのターゲット生成

**処理内容:**
1. 既存パイプライン出力（4_leveling_data.json）を分析
2. 各カテゴリの子問題数が `TARGET_MIN`（デフォルト: 100）未満のギャップを検出
3. ギャップカテゴリのみ集中的にGemini APIで問題生成
4. `BUFFER_RATIO`（デフォルト: 1.5）でdedup/validation減衰を見込んだバッファ倍率を適用

**環境変数:**

| 変数 | デフォルト | 説明 |
|------|----------|------|
| `TARGET_MIN` | 100 | 各カテゴリの最小子問題数 |
| `REQUEST_INTERVAL` | 10 | APIリクエスト間隔（秒） |
| `BUFFER_RATIO` | 1.5 | 減衰見込みバッファ倍率 |

**使用方法:**

```bash
cargo run --bin create_targeted
```

---

### Script 1: `json_read_to_struct` (1_json_read_to_struct.rs)

**機能:** 生成JSONの構造体パース

**処理内容:**
1. 個別JSONファイルを読込
2. `Vec<Question>` にデシリアライズ
3. AIのマークダウン記法（\`\`\`json等）を除去
4. パース失敗ファイルは `err/` ディレクトリにコピー
5. パース済みデータを `1_parsed.json` に保存

---

### Script 1.5: バリデーション / Quality Contracts

**機能:** パース済みデータの構造検証とカテゴリ別品質契約の検証

**処理内容:**
1. `1_parsed.json` を読込
2. 必須フィールドの存在確認、型チェック
3. `bin/quality_contracts.rs` のカテゴリ別 Quality Contract を適用
4. 検証済みデータを `1_5_validated.json` に保存
5. 拒否データと理由を `1_5_rejected.json` に保存

**主な Quality Contract:**

- N5/N4 の漢字過多・ビジネス場面混入を拒否
- 読解カテゴリは `prerequisites` の本文を必須化
- 聴解カテゴリは会話台本または状況説明を必須化
- `文の文法2 (cat=9)` は `quality_meta.completed_sentence` と `quality_meta.star_term` を必須化し、`answer` と `quality_meta.star_term` の一致を検証
- `★` 自体や `2 3 1 4` のような順序列が選択肢に入る問題を拒否

詳細は `docs/quality-contracts.md` を参照。

---

### Script 2: `duplicate` (2_duplicate.rs)

**機能:** 選択肢セット+正解値ベースの重複排除

**dedup キー:**
```
L{level_id}|OPT[{sorted_normalized_values}]|ANS[{normalized_answer_value}]
```

- 選択肢値は Unicode NFKC 正規化 + 前後空白 trim + sort 済み
- 選択肢値がすべて `"1","2","3","4"` の場合は並び替え問題とみなし除外
- 正解キーに対応する値が見つからない場合も除外 (不正データ)

**処理内容:**
1. `1_7_shuffled.json` を読込
2. 各 sub_question について `dedup_key` を計算
3. 同一キーの2件目以降を除去、並び替え問題と不正データは保持
4. `2_deduplicated.json` に保存

**過去の実装との差分:**
旧 dedup_key は `sentence + "||" + correct_value` で選択肢セットを見ていなかった。新 key は選択肢セット込みのため、文のバリエーションを変えただけの類問を検出できる。Levenshtein 類似判定は廃止。

**共通ヘルパー:**
`bin/dedup_common.rs` に `normalize_text`, `dedup_key`, `prefer_keep_order`, `Candidate`, `SubLike`, `KeySkipReason` を配置。`#[path = "dedup_common.rs"] mod dedup_common;` で各バイナリから参照。テストは `tests/dedup_common_tests.rs` (20テスト)。

---

### Script 3: `numbering` (3_numbering.rs)

**機能:** UUID/連番によるID採番

**処理内容:**
1. 類似排除済みデータを読込
2. 各 `Question.id` にUUID v4を割当
3. 各 `SubQuestion.id` に連番を割当
4. `3_numbering_data.json` に保存

---

### Script 4: `leveling` (4_leveling.rs)

**機能:** レベル名→レベルIDの正規化

**処理内容:**
1. 採番済みデータを読込
2. `level_name` ("n1"〜"n5") を `level_id` (1〜5) に変換
3. `4_leveling_data.json` に保存

**変換マップ:**

| level_name | level_id |
|-----------|----------|
| n1 | 1 |
| n2 | 2 |
| n3 | 3 |
| n4 | 4 |
| n5 | 5 |

---

### Script 5: `categories_to_meta` (5_categories_to_meta.rs)

**機能:** カテゴリメタデータの抽出・集約

**処理内容:**
1. レベリング済みデータを読込
2. `level_id` + `category_id` のユニーク組合せを集約
3. `5_categories_meta.json` に保存

---

### Script 99a: `questions_to_database` (99_questions_to_database.rs)

**機能:** 問題データのFirestoreバッチ投入

**処理内容:**
1. レベリング済みデータを読込
2. Firestore `questions` コレクションにバッチ挿入
3. 失敗レコードは `err/save_err_to_db.json` に記録

---

### Script 0n: `create_new_level_questions` (0_create_new_level_questions.rs)

**機能:** 現行問題を削除せずに差し替え候補の NewLevel 問題セットを生成

**追加生成プロファイル:**

`NEW_LEVEL_TARGET_PROFILE=balanced_10x` は、現行 860 問に対して約 10 倍の
8,600 問を目標にする。低い N レベルほど重複しやすいため、カテゴリあたりの
生成数は N1/N2 に厚く、N4/N5 は控えめに配分する。

| level | target/category | total |
|-------|-----------------|-------|
| n1 | 140 | 2,660 |
| n2 | 120 | 2,160 |
| n3 | 100 | 1,700 |
| n4 | 70 | 1,120 |
| n5 | 60 | 960 |

**使用方法:**

```bash
NEW_LEVEL_TARGET_PROFILE=balanced_10x cargo run --bin plan_new_level_expansion
NEW_LEVEL_TARGET_PROFILE=balanced_10x NEW_LEVEL_BATCH_SIZE=1 cargo run --bin create_new_level_questions
```

`NEW_LEVEL_PER_CATEGORY` を指定した場合はプロファイルより優先される。生成途中で
止めたい場合は `NEW_LEVEL_LEVEL=n2` や `NEW_LEVEL_CATEGORY_ID=8` で対象を絞れる。

---

### Script 98n: `validate_new_level_set` / `validate_new_level_uniqueness`

**機能:** NewLevel 問題セットの品質・件数・重複リスクを投入前に検証

**処理内容:**
1. `validate_new_level_set` で Quality Contract とカテゴリごとの件数を検証
2. `validate_new_level_uniqueness` で完全重複、構造重複、近似重複を検証
3. 完全重複・構造重複はエラー、近似重複はデフォルト警告として扱う
4. `STRICT_NEAR_DUP=1` を付けると近似重複も投入ブロック対象にする
5. `reports/new_level_validation.json` と `reports/new_level_uniqueness.json` に保存

**使用方法:**

```bash
NEW_LEVEL_TARGET_PROFILE=balanced_10x cargo run --bin validate_new_level_set
NEW_LEVEL_TARGET_PROFILE=balanced_10x cargo run --bin validate_new_level_uniqueness
STRICT_NEAR_DUP=1 NEW_LEVEL_TARGET_PROFILE=balanced_10x cargo run --bin validate_new_level_uniqueness
```

投入前は `validate_new_level_set` と `validate_new_level_uniqueness` の両方を通す。
不合格行を除外する場合は `cargo run --bin prune_new_level_set` を実行し、必要分を
再生成してから再検証する。`prune_new_level_set` は元ファイルを書き換えるので、
**投入済みのセットには使わない**（ドキュメントIDはファイル内の位置から決まる）。

---

### Script 98c: `curate_new_level_set` / `tools/publish_snapshot.sh`

**機能:** 投入済みの NewLevel セットから、配信してよい行だけを切り出す（元ファイルは変更しない）

**処理内容:**
1. `curation/new_level_overrides.json` の手修正・除外を適用
2. Quality Contract（形式の検査を含む）に通らない行を除外
3. `CURATE_POLICY` に従い、信頼できる生成元以外の行を除外
4. カテゴリをまたいだ重複・類似を除外
5. `output/new_level/curated/<dataset>.json` と `reports/new_level_curation.json` を出力

**使用方法:**

```bash
cargo run --bin curate_new_level_set          # 切り出しのみ
tools/publish_snapshot.sh                     # 切り出し + backend の data/questions.json.gz を更新
cargo run --bin apply_new_level_curation      # 外した行を Firestore で quarantine に (dry-run)
```

**問題を増やすとき**（詳細は quality-contracts.md の "Review" と "Growing the set"）:

```bash
python3 tools/agy_generate.py plan                      # レベル・カテゴリごとの不足数
python3 tools/agy_generate.py generate n3 8 35          # agy で新規作成 → 機械検査を通過した行だけ残す
python3 tools/agy_generate.py append n3_cat08           # 元ファイルの末尾に追記（ここで ID が決まる）
CURATE_POLICY=all_passing cargo run --bin curate_new_level_set
python3 tools/review.py pending first                   # 未採点の行を採点用の束にする
#   束を prompts/review_judge.md と一緒に採点モデルへ渡し、結果を merge で取り込む
python3 tools/review.py merge claude-sonnet <結果.jsonl>
python3 tools/review.py pending second --exclude-judge claude-sonnet
python3 tools/review.py merge gemini-4 <結果.jsonl>     # 2つの採点モデルが合格とした行だけが承認される
tools/publish_snapshot.sh                               # 承認済みの行を含めてスナップショットを作り直す
```

backend は `data/questions.json.gz` をバイナリに組み込んで配信する。配信内容が変わるのは
backend をデプロイしたときで、Firestore を書き換えたときではない。
詳細は [quality-contracts.md](./quality-contracts.md) の "Curation: What Is Served"。

---

### Script 99n: `import_new_level_dataset` (99_import_new_level_dataset.rs)

**機能:** NewLevel 候補セットを既存問題を削除せず Firestore `questions` に追加投入

**処理内容:**
1. `output/new_level/questions/{level}/cat_*.json` を読込
2. Quality Contract を再検証
3. 各問題に `dataset` と `quality_status = approved` を付与
4. deterministic なドキュメントIDで `questions` に追加投入
5. `reports/new_level_import.json` に投入サマリを保存

**使用方法:**

```bash
NEW_LEVEL_DATASET=new_level_20260529 cargo run --bin import_new_level_dataset
NEW_LEVEL_DATASET=new_level_20260529 cargo run --bin import_new_level_dataset -- --execute
```

デフォルトは dry-run。既存問題は削除しない。backend 側の `QUESTION_DATASET`
を `new_level_20260529` にすると新問題のみ配信し、`legacy` または未設定に戻すと
現行問題へスイッチバックできる。

---

### Script 99b: `categories_to_database` (99_categories_to_database.rs)

**機能:** カテゴリメタデータのFirestore投入

**処理内容:**
1. カテゴリメタデータを読込
2. Firestore `categories_raw` コレクションに挿入
3. 各ドキュメントIDにUUID v4を使用

---

### Script: `check_db`

**機能:** Firestoreの既存データ確認

**処理内容:**
1. Firestoreの `questions` コレクションを読込
2. レベル・カテゴリごとの問題数を集計・表示
3. データの整合性を確認

---

### Script: `review_votes` (review_votes.rs)

**機能:** 投票データの集計・低品質問題のリスト化・削除

**処理内容:**
1. Firestoreの `votes` コレクションを全件取得
2. 問題ごとのgood/bad件数を集計
3. bad率が閾値（デフォルト60%）以上の問題をリスト化し、`output/bad_questions.json` に保存
4. `--delete` オプション指定時、該当問題をFirestoreから削除

**使用方法:**

```bash
cargo run --bin review_votes                          # 集計のみ
cargo run --bin review_votes -- --delete              # 集計 + 削除実行
BAD_THRESHOLD=0.5 cargo run --bin review_votes        # 閾値変更（デフォルト: 0.6）
```

---

### Script: `clear_and_replace`

**機能:** Firestoreデータの全削除・再投入（levels/categories自動投入対応）

**処理内容:**
1. `DRY_RUN` 環境変数で安全確認（デフォルト: true）
2. DRY_RUN=true の場合、削除・投入の対象件数のみ表示
3. DRY_RUN=false の場合、既存データを全削除後、パイプライン出力データを再投入
4. levelsコレクション（N1〜N5）を自動投入
5. categoriesコレクションにreten（問題数）付きで自動投入

## 実行方法

### 一括実行（推奨）

```bash
./run_pipeline.sh
```

### 個別実行

```bash
cargo run --bin create_questions         # 0. AI生成（カテゴリベース）
cargo run --bin json_read_to_struct      # 1. パース → 1_parsed.json
                                         # 1.5. バリデーション → 1_5_validated.json
cargo run --bin duplicate                # 2. 重複排除 → 2_deduplicated.json
cargo run --bin numbering                # 3. ID採番
cargo run --bin leveling                 # 4. レベル正規化
cargo run --bin categories_to_meta       # 5. カテゴリ抽出
cargo run --bin questions_to_database    # 99a. 問題DB投入
cargo run --bin plan_new_level_expansion # 0n. NewLevel追加計画
cargo run --bin validate_new_level_set   # 98n. NewLevel品質・件数検証
cargo run --bin validate_new_level_uniqueness # 98n. NewLevel重複検証
cargo run --bin import_new_level_dataset # 99n. NewLevel dataset追加投入(dry-run)
cargo run --bin categories_to_database   # 99b. カテゴリDB投入
```

### DB操作

```bash
cargo run --bin check_db                 # DB内容確認
DRY_RUN=true cargo run --bin clear_and_replace   # 置換プレビュー
DRY_RUN=false cargo run --bin clear_and_replace  # 実際に置換実行
```

### 重複データ掃除 (one-shot、2026-04-19 実行済み)

本番DB上の重複 sub_question を掃除する one-shot 群。すべて `--execute` フラグで本番書き込み、デフォルトは dry-run。

```bash
cargo run --bin normalize_levels                 # level_name を大文字統一 (dry-run)
cargo run --bin normalize_levels -- --execute    # 実際に更新

cargo run --bin report_duplicates                # reports/duplicates.json 生成 (読み取り専用)

cargo run --bin apply_dedup                      # report 適用 (dry-run)
cargo run --bin apply_dedup -- --execute         # 実際に削除
```

共通ヘルパーは `bin/dedup_common.rs` (Task 2-6)。詳細: `docs/superpowers/plans/2026-04-19-duplicate-cleanup.md`

## 品質監視 (monitor_quality)

バックエンド側（jlpt-app-backend）に実装された品質監視エンドポイント。

**エンドポイント:** `POST /api/admin/monitor-quality`

**認証:** Admin JWT または `X-Scheduler-Secret` ヘッダ

**パラメータ:**

| パラメータ | デフォルト | 説明 |
|-----------|----------|------|
| `execute` | false | trueで問題を実削除 |
| `level` | 全レベル | 特定レベルのみ対象（例: n3） |
| `threshold` | 0.85 | Levenshtein類似度の閾値 |

**検出項目:**

| 検出種別 | 内容 |
|---------|------|
| 完全一致重複 | sentence+正解値の複合キーが一致 |
| 類似重複 | Levenshtein類似度 ≥ 85% |
| 空括弧 | （　　）（）等が問題文に含まれる |
| 選択肢数異常 | select_answerが4つでない |
| 正解キー不在 | answerの値がselect_answerのkeyに存在しない |
| 空選択肢 | 選択肢のvalueが空 |
| 空問題文 | sentenceが空 |

**定期実行:** Cloud Scheduler `monitor-quality-weekly` — 毎週月曜 AM3:00 (JST)

**通知:** Discord Webhook（Embed形式）

---

## 出力ファイル一覧

各レベルディレクトリ（`output/questions/{level}/`）配下：

| ファイル名 | 生成スクリプト | 内容 |
|-----------|--------------|------|
| `{timestamp}.json` | Script 0 | API生レスポンス |
| `1_parsed.json` | Script 1 | パース済みJSON |
| `1_5_validated.json` | Script 1.5 | バリデーション済み |
| `2_deduplicated.json` | Script 2 | 重複排除済み |
| `3_numbering_data.json` | Script 3 | ID採番済み |
| `4_leveling_data.json` | Script 4 | レベル正規化済み |
| `5_categories_meta.json` | Script 5 | カテゴリメタ |
| `err/` | Script 1, 99 | エラーファイル |
