# tools/

運用監視・診断用のスクリプトと、出題データを作るためのスクリプト。

| スクリプト | 用途 |
|-----------|------|
| `health_check.sh` | 運用監視（下記） |
| `publish_snapshot.sh` | 配信してよい行を切り出し、backend の `data/questions.json.gz` を更新する |
| `agy_generate.py` | agy（Google のサブスクリプション）で問題を新規作成し、機械検査を通過した行だけを元ファイルに追記する |
| `review.py` | 1問ずつの採点（2モデル）の束づくり・結果の取り込み・進み具合の表示 |
| `tts_generate.py` | 聴解・発話の問題の音声を Cloud Text-to-Speech で一度だけ作り、Cloud Storage に置く（下記） |

出題データの流れと採点の基準は [docs/quality-contracts.md](../docs/quality-contracts.md)。

## 聴解・発話の音声 (tts_generate.py)

課題理解・ポイント理解・概要理解・発話表現・即時応答の問題に、会話と質問を読み上げた MP3 を付ける。
音声は再生のたびに作らず、文面ごとに一度だけ作って置いておく。

- 読み上げる内容と声は `tts_common.py` が決める。場面説明と質問はナレーター、「男：」「女：」の行は
  男声・女声、A/B・店員などは会話の中で声が重ならないように割り当てる。指示文と選択肢は読まない。
  空欄（（　　））は間をあけて飛ばす。声は Chirp 3 HD（日本語 30 種のうち 7 種）。
- ファイル名と `curation/audio_manifest.json` の hash は、読み上げる文と声から決まる。override で
  文面が変わると hash が変わり、その行は作り直すまで音声なしで配信される（`publish_snapshot.sh` が警告する）。
- 置き場所は `gs://jlpt-howlrs-audio/audio/v<版>/<id>-<hash>.mp3`（全員が読めるバケット、
  1年キャッシュ）。古いファイルは消さないので、前のスナップショットに戻しても音声は鳴る。

出題を変えたときの手順:

```bash
tools/publish_snapshot.sh                                   # 新しい行は音声なし (警告が出る)
TTS_GCLOUD_ACCOUNT=<Text-to-Speech を使えるアカウント> tools/tts_generate.py   # 足りない行だけ作る
tools/publish_snapshot.sh                                   # 音声の URL を載せる
```

`--dry-run` で作る行数と文字数だけを表示する。料金は Chirp 3 HD で月 100 万文字まで無料、
全 556 問で約 13 万文字（2026-12-21 時点）。プロジェクトは `TTS_PROJECT`、バケットは `TTS_BUCKET` で変えられる。

## health_check.sh

JLPT 運用監視スクリプト。24-48h 毎の手動実行 or cron で実行する想定。

### 監視項目

1. **ユーザ報告 (reports) 流入** — `GET /api/admin/reports` 経由
   - ユーザが「⚑ 問題を報告」ボタンから上げた報告の集計
   - report_count 降順で top 5 を表示、0件以外なら WARNING

2. **重複データ健全性** — `GET /api/admin/duplicates` 経由
   - 既存掃除後の重複再発状況
   - `removable_subs > 0` なら WARNING (新規生成バッチでの重複発生疑い)

3. **Cloud Run エラーログ** — `gcloud logging read` 経由
   - 過去 N 時間 (デフォルト 24h) の backend/frontend の ERROR 以上を確認

### 使い方

```bash
# 1. gcloud 認証状態を jlpt 構成に
gcloud config configurations activate jlpt
gcloud config set account sharebook.amazon@gmail.com

# 2. Admin JWT を取得 (例: ブラウザで /admin/login してから Cookie の access_token 値をコピー)
export ADMIN_JWT="eyJ0eXAi..."

# 3. 実行
bash tools/health_check.sh

# カスタム time window (例: 48h)
TIME_WINDOW_HOURS=48 bash tools/health_check.sh
```

### 終了コード

| code | 意味 |
|------|------|
| 0 | HEALTHY (問題なし) |
| 1 | WARNING (確認事項あり — reports > 0 or removable_subs > 0 or Cloud Run errors) |
| 2 | ERROR (API応答失敗等) |

### cron 推奨設定 (例: 1日1回)

```cron
# 毎日 AM 3:00 (JST) に実行
0 3 * * * cd /home/o9oem/workspace/mine/jlpt_base/jlpt-app-scripts && ADMIN_JWT="..." bash tools/health_check.sh >> /var/log/jlpt-health.log 2>&1
```

(ADMIN_JWT は expires するため定期更新が必要。将来的には service-account ベースに切り替え推奨)

### 関連 Issue

- backend#20: 管理画面 重複監視 UI (本スクリプトは CLI 代替、UI 実装後は UI 優先)
- 本セッション (2026-04-19) の Phase 6 で作成
