# JLPT問題 品質管理ガイド

## 概要

JLPT問題の品質を継続的に維持・向上するための仕組み。重複・類似問題の排除、構造異常の検出、問題数の維持を自動化する。

## アーキテクチャ

```
┌──────────────────┐     週次自動実行      ┌──────────────────────┐
│  Cloud Scheduler │ ──────────────────▶  │  jlpt-app-backend    │
│  (毎週月曜AM3:00) │                      │  /api/admin/         │
└──────────────────┘                      │  monitor-quality     │
                                          └──────────┬───────────┘
                                                     │
                         ┌───────────────────────────┼───────────────┐
                         ▼                           ▼               ▼
                  ┌─────────────┐          ┌──────────────┐  ┌──────────────┐
                  │  Firestore  │          │  Discord     │  │  Cloud       │
                  │  (問題DB)    │          │  Webhook通知  │  │  Logging     │
                  └─────────────┘          └──────────────┘  └──────────────┘

         問題補充が必要な場合:
                         │
                         ▼
                  ┌──────────────────┐
                  │ jlpt-app-scripts │
                  │ パイプライン実行    │
                  │ (手動 or 自動)    │
                  └──────────────────┘
```

## 品質チェック項目

### 生成パイプライン側の事前ゲート

新規生成データは Firestore 投入前に `validate_questions` の Quality Contract を通す。
詳細仕様は `docs/quality-contracts.md`。

| カテゴリ | チェック項目 | 検出方法 | 扱い |
|---------|------------|---------|------|
| 共通 | 汎用指示だけの設問 | `quality.common.generic_instruction_only` | reject |
| 共通 | `★` が選択肢に混入 | `quality.common.star_as_option` | reject |
| 共通 | `2 3 1 4` 等の順序列が選択肢 | `quality.common.order_sequence_as_option` | reject |
| N5/N4 | 漢字過多 | `quality.beginner.too_many_kanji` | reject |
| N5/N4 | ビジネス・抽象場面 | `quality.beginner.business_or_abstract_context` | reject |
| 文の文法2 | `quality_meta` の完成文・星語句メタ情報不足 | `quality.grammar2.*_contract` | reject |
| 文の文法2 | answer と 星の語句の不一致 | `quality.grammar2.answer_does_not_match_star_term` | reject |
| 読解 | 本文不足 | `quality.reading.missing_or_short_text` | reject |
| 聴解 | 台本・状況説明不足 | `quality.listening.missing_script_or_situation` | reject |
| 発話表現 | 場面不足 | `quality.speaking.missing_situation` | reject |

### 自動検出（monitor_quality エンドポイント）

| カテゴリ | チェック項目 | 検出方法 | 削除対象 |
|---------|------------|---------|---------|
| **重複(exact)** | 選択肢セット+正解の完全一致 | `common::dedup::dedup_key` (`L{lvl}\|OPT[sorted_NFKC値]\|ANS[正解値]`)、レベル単位・全カテゴリ横断 | ✅ 削除 |
| **類似(similar)** | 文字列の高い類似 | Levenshtein距離 ≥ 85%（カテゴリ内、文字列長フィルタ付き、完全一致は exact 側で扱う） | ❌ 警告のみ |
| **dedup スキップ** | 並び替え問題プレースホルダ | 選択肢値が NFKC 正規化後すべて `"1","2","3","4"` (`KeySkipReason::NumericPlaceholder`) | — |
| **dedup スキップ** | 正解キー不在 | `answer` キーに対応する value が選択肢に存在しない (`KeySkipReason::AnswerNotInOptions`) | — (malformed 側で検出) |
| **構造異常** | 空括弧 | `（　　）` `（）` 等のパターンマッチ (漢字読み/表記カテゴリのみ) | ✅ 削除 |
| **構造異常** | 選択肢数 | select_answer の要素数 ≠ 4 | ✅ 削除 |
| **構造異常** | 正解キー不在 | answer の値が select_answer の key に不在 | ✅ 削除 |
| **構造異常** | 空選択肢 | select_answer.value が空文字 | ✅ 削除 |
| **構造異常** | 空問題文 | sub_question.sentence が空 | ✅ 削除 |
| **分布** | 正解分布 | 各選択肢番号(1-4)の出現率（目標: 各25%前後） | — |

**判定ロジック統一について (2026-04-20):**
従来 `monitor_quality` は独自の `sentence + 正解value` 複合キー(trim のみ)で重複を判定していたが、
2026-04-19 に整備された `jlpt-app-backend/src/common/dedup.rs` (= scripts `bin/dedup_common.rs` と同ロジック)
に統一。NFKC 正規化と選択肢セット+正解の完全一致判定により、`/api/admin/duplicates` および
パイプライン (`2_duplicate.rs` / `99_apply_dedup.rs`) と同一基準で重複を検出する。
類似(Levenshtein)は警告のみとし、自動削除対象から外した(誤削除リスク低減)。

### 手動確認が必要な項目

| チェック項目 | 説明 |
|------------|------|
| カテゴリ別出題形式 | 漢字読みカテゴリで選択肢がひらがなか等 |
| 難易度の適切性 | N3問題にN1語彙が混入していないか |
| 日本語の自然さ | AI生成特有の不自然な表現 |
| 誤答選択肢の妥当性 | 明らかに不自然な選択肢がないか |

## 運用フロー

### 定期監視（自動）

1. Cloud Scheduler が毎週月曜 AM3:00 (JST) に `monitor_quality` を実行
2. 重複・構造異常を検出し、`execute=true` で自動削除
3. 結果を Discord Webhook に通知
4. Discord レポートを確認し、問題数が大幅に減少した場合は手動で補充

### 問題補充（手動）

1. 不足カテゴリを特定（`monitor_quality` レポートまたは `check_db` で確認）
2. `jlpt-app-scripts` のパイプラインを実行:
   ```bash
   # 問題生成（不足カテゴリに対して）
   cargo run --bin create_questions
   # パース → バリデーション → 重複排除 → 採番 → レベリング
   ./run_pipeline.sh
   # DB投入
   cargo run --bin questions_to_database
   ```
3. 投入後に `monitor_quality` でDB上の品質を最終確認

## 実績・インシデント履歴

### 2026-03-14: 空括弧問題の大量発見・削除

**問題:** N1〜N5全レベルで、sub_question.sentence に `（　　）` が含まれる不良問題を発見。漢字読みカテゴリで括弧内に漢字が入っておらず穴埋め問題化していた。文脈規定・言い換え類義・文法カテゴリにも同様の問題が広範に存在。

**影響:**
- 不良 sub_questions: 7,028件
- 不良親問題: 2,207件
- 全レベル・51カテゴリにわたって影響

**対応:**
1. 全不良問題のIDを収集
2. `bulk-delete` エンドポイントで2,207件を一括削除（10,481 → 8,108問）
3. `monitor_quality` に構造異常検出（空括弧・選択肢異常等）を追加
4. 今後の定期監視で同種の問題を自動検出・削除する仕組みを確立

**根本原因:** AI（Gemini）が問題生成時に、本来括弧内に対象語句を含めるべきところを空括弧のまま出力するケースがあった。パイプラインの `1_5_validate_questions.rs` では選択肢数・正解キー等の構造チェックのみ行っており、空括弧パターンは検出対象外だった。

## 関連リソース

| リソース | 場所 |
|---------|------|
| 品質監視エンドポイント | `jlpt-app-backend/src/api/monitor.rs` |
| 類似度計算 | `jlpt-app-backend/src/common/similarity.rs` |
| パイプライン重複排除 | `jlpt-app-scripts/bin/2_duplicate.rs` |
| パイプラインバリデーション | `jlpt-app-scripts/bin/1_5_validate_questions.rs` |
| Cloud Scheduler | `monitor-quality-weekly` (asia-northeast1) |
| Discord通知 | 環境変数 `DISCORD_WEBHOOK_URL` |
| GitHub Issues | jlpt-app-scripts#11, jlpt-app-backend#9, #15 |
