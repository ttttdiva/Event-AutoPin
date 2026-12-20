# Rust データ層の検証と復旧

対象はデータルート直下の `events/<名前>/event.json`、`circle_master.json`、`config.yaml`、`desktop.config.json`、`.env`、`learned_patterns/site_patterns.json`。隠しイベントは対象外。保存形式は変えない。現行の Python、Tauri、Android は引き続き同じファイルを利用できる。GUI と同期機能の切替は別工程で行う。

## Windows ローカル検証

リポジトリ直下の PowerShell 7 で実行する。Rust 1.100.1 を使用。検証用の子プロセスに限り、一時ディレクトリを Git 管理外の専用領域に向ける。

```powershell
$work = Join-Path $PWD ".local/tmp/qa-$([guid]::NewGuid())"
New-Item -ItemType Directory $work | Out-Null
$env:TEMP = $env:TMP = $env:TMPDIR = $work
$env:CARGO_TARGET_DIR = Join-Path $work target
pwsh -NoProfile -File scripts/check.ps1 -RustOnly
$eap = Join-Path $env:CARGO_TARGET_DIR debug/eap.exe
```

通常のテストは合成データのみを使う。実データ照合には上記対象ファイルと `default_cuts/` を元と同じ構造で `$work/source` にコピーする。認証情報を含むファイルは検証用コピーに含めない。コピーにリンクやジャンクションを使わない。

```powershell
$env:EAP_COPY = Join-Path $work source
cargo test --locked -p eap-store --test migration real_copy_round_trip -- --ignored --nocapture
& $eap audit $env:EAP_COPY
```

このテストは別の一時領域に復元してからイベント、マスター、YAML を Rust で保存し直す。4 用途のモデル選択、集計、ファイルごとの内容を比較する。終了後は検証用のコピーとビルド先だけを片付ける。

## 移行前と復旧時の操作

1. デスクトップ、巡回、同期など全書き手を停止する。一括処理全体を通じた排他制御はない。対象ルートと保管先を確認する。バックアップは `.env` が存在すればその内容も含むため、本人専用の非公開領域で保管する。Git や配布物には含めない。
2. `eap backup <データルート> <保管先>` を実行し、表示された時刻別フォルダーを保管する。`eap verify <時刻別フォルダー>` でファイルのサイズと SHA-256 を再検査できる。信頼できる自分のバックアップだけを使う。
3. `default_cuts/` 直下はハッシュだけを記録する。画像、イベント内のアセット、Cookie、accounts.db、外部の設定や独自の出力先は復元対象外。切替前にこれらを別途保全する。実データの変換や初期化は不要。
4. `eap audit <切替前コピー> <切替後コピー>` で同じ範囲を比較する。JSON と YAML は再変換後の値と元の値を照合し、キー順や改行差を無視する。配列順・未知キー・購入状態も比較対象。`.env` と標準カットはバイト単位で比較する。相違や読み込み失敗は終了コード 1。片方のルートだけを渡した場合は再変換検査と集計だけを行う。購入件数の順は未購入、購入済、買えなかった、見送り。pin_fields は座標キーのある件数、pins は数値座標のある件数。
5. 切替を取り消すときは書き手を停止し、旧 Tauri 版 0.1.54 に戻す。データも戻す必要がある場合だけ、現在の状態を別途バックアップし、`eap restore <時刻別フォルダー> <既存データルート>` で予定を確認する。同じコマンドに `--apply` を付けると変更分だけをファイル単位で原子的に復元する。上書き前のファイルは `.runtime/eap/pre-restore/<時刻>/files/` に退避する。追加イベントを削除しない。途中で失敗した場合は復元予定を再確認し、原因を解消後に再実行する。画像の不一致は別途保全した原本で復旧する。照合してから旧版を再開する。

デスクトップは起動時に、異常終了で中断した単一イベント同期を検出します。差し替え前に止まった場合はバックアップからイベントと画像を元の場所へ戻し、差し替え済みなら反映後の内容とバックアップを保持します。内容が競合した場合は、通知に表示する復旧記録とバックアップを保全して編集・巡回を停止します。

## 後続実装向け

- `eap_core` は I/O を持たない。`EventDocument`、`Circle`、`ItemRef`、`purchase::PurchaseStatus`、`pin::Pin`、`circle_master::CircleMaster` を使用する。同期には `identity` の識別子とハッシュ、`validate::validate_mobile_json` を使用する。
- `eap_store::DataRoot` に対象ルートを明示する。`events::EventStore` で一覧・読込・過去検索を行う。編集保存は `events::save_event` に読込時の SHA-256 を `SaveOptions.expected.sha256` として渡し、世代保存には `GenerationPolicy` を指定する。競合時は再読込する。
- `circle_master_store::CircleMasterStore` で標準カットを登録する。並行更新を避け、マスターの変更は単一の書き手に集約する。設定は `config_store::ConfigStore` と `eap_core::config::ConfigView` で参照し、`env_file::EnvFile` の値をログに出さない。YAML の再保存ではコメントや引用形式が変わり得る。
- `assets::event_asset_entries`、`crawl_lock::CrawlLock`、`audit::audit`、`data_backup` を公開。ZIP 作成、永続キュー、解析呼び出し、Axum、GPUI は後続工程で接続する。

## 設定画面・履歴・配色が使う型

GPUI の設定画面と、サークル・頒布物の画面が使う処理は、`eap_core` / `eap_store` の次の型に置く。画面は入力と表示だけを持つ。

- `eap_core::llm_settings`: LLM の role（テキスト・サイト構造・画像・おしながき投稿）の下書き `RoleDraft`。プロバイダー・モデル・推論強度・予備候補を編集し、`apply` が `config.yaml` の現行と同じキーへ書く。選べない推論強度はモデルとプロバイダーを変えずに対応する値へ寄せる。未設定の role に既定値を注入しない。`ConfigStore::update` で未知のキーとキー順を残して保存する。読み取りは `config::ConfigView::role`（CLI の主候補は `text_llm_cli_models` / `text_llm_cli_efforts` を優先する）。
- `eap_store::cookie`: `cookies/` の Netscape 形式 `.txt` の簡易確認。集計（正常数／検出数、形式不良、期限切れ、X の必須項目不足）だけを返し、ファイル名・Cookie の値は出さない。ログインの成功は保証しない。
- `eap_store::event_monitor` と `env_file::set_env_value`: `.env` の `EVENT_AUTOPIN_EVENT_MONITOR_PATH`（EventMonitor のチェックアウトの絶対パス）の確認と保存。他のキー・コメントは残る。
- `eap_core::reprocess_history` と `eap_store::reprocess_log`: X URL 再処理の履歴（`logs/eventtrail_studio.log` の `REPROCESS_HISTORY` 行。旧版と同じ形式）。受付を保存できない時は再処理をキューへ入れない。
- `eap_core::row_theme`: サークル行の優先度グラデーションと購入状態の配色。`event.json` の `priority_color` は 5（低）・11（中）・10（高）・15（最優先）の 4 値だけ。モバイルの `shopping-app/lib/priority-row-theme.ts` と同じトークンで、テストが一致を確認する。
- `eap_core::purchase_history`: 他のイベントで買えた頒布物の索引（「購入済み」の目印）。
- `Circle::set_item_field` / `Circle::move_item`: 頒布物の編集と並び替え。購入状態・画像・未知のキーは動かした項目に付いていく。
- `eap_pipeline::grok_probe`: Grok 検索（api / build / bot）の送信前の利用可否確認。画面の明示操作 1 回につき `probe_grok_search` を 1 度だけ呼ぶ（15 秒で打ち切り、再試行しない）。
- 再処理ジョブ（`reprocess_circle_from_post` / `reprocess_circle_from_image`）のブリッジは、モデル設定を `config.yaml` からではなく送信内容から読む。`eap_pipeline::crawl::reprocess_payload` が、保存済みの設定・`circle_identity`・`event_date` を送信内容へ入れる。


## 巡回と再処理の実行境界

デスクトップの予約は `apps/desktop/src/state.rs` と `features.rs` から、パイプライン CLI の `Drain` は `crates/pipeline/src/main.rs` から、同じ `queue::run_job` に入る。ここでの分類はコード上到達する経路を示す。利用頻度や高速化率は未計測。

| 入口 | Rust が実行する処理 | Python に残す処理と理由 |
| --- | --- | --- |
| 巡回設定の検証 | `validate_crawl.rs` が通常のフォーム値を検証し、URL、日付、検索期間、警告と実行計画を組み立てる。通常は Python を起動しない。 | 明示 Cookie は実利用と同じ MozillaCookieJar と requests で検査する。旧型・入れ子設定や Python の urlsplit 固有の検査が必要な URL は従来の検証に渡す。 |
| 巡回実行 | `main_pipeline.rs` が通常の新規巡回を正規化し、複数サイトの地図・個別指示を実行順に分解する。成功時はサイト別の診断を結合する。 | 保存済みソースを使う再処理、旧入力の検証、出力ロック下のバックアップ・各 main.py の起動・結果統合をブリッジで行う。書き手と同じプロセスでロックを保持し、単体 CLI と同じ PyYAML 設定、部分失敗判定、診断の秘匿処理を使う。 |
| X カタログ抽出 | `extract_catalogs.rs` が CLI 引数と作業先を決め、期限付きで直接起動する。二重の Python 起動を省く。旧型の backup などは実行前に旧経路を選ぶ。 | `src.commands.extract_twitter_catalogs` が twscrape のセッションと非同期取得、CatalogUpdater の未解決判定・イベント更新を担当する。同じ抽出を再送しない。 |
| サイト下見・指示付き再解析 | `preview_bridge.rs` が設定の抽出、前回の先頭5件と指示を含む要求、応答の検査・件数算出を行う。 | Downloader の requests セッションと Cookie を AdapterFactory に引き渡し、BeautifulSoup の同じツリーを解析する。専用モデルと通常モデルの切り替えは同じ期限・プロセスの中で行う。 |
| 投稿・画像再処理 | `reprocess.rs` が event.json を読み、対象を照合する。投稿メモと商品・画像の統合、代用カット選択を行う。`queue::run_job` が競合検査と保存に成功した場合に限り代用カットをマスターに登録する。 | TwitterPostProcessor と CatalogImageAnalyzer が既存のプロバイダー設定、判断クライアント、画像解析と追跡を共有する。投稿処理には対象行の必要な列だけを渡し、画像解析には行本体を渡さない。 |
| OCR 診断・マップ配置 | `ocr_doctor.rs` が GUI 設定でのパス・構成・CUDA 要否を検査する。ピンは `apply_pin_patches` が変更済みの行を除外して保存する。 | torch の import と CUDA 可用性は対象の専用 venv でだけ確かめる。旧設定の解決、OpenCV 前処理、Transformers とモデル固有コードによる OCR は既存実装を使う。 |
| 設定画面のモデル一覧・Grok 事前確認 | `model_catalog.rs` が候補の選別、提供終了日判定、並べ替え、エラー分類を行う。`grok_probe.rs` が明示操作ごとの呼出回数、期限、表示項目を管理する。 | 一覧取得は dotenv とリダイレクト禁止の urllib に鍵を閉じ込める。Grok は一覧と環境変数の優先順位が異なる。実行時と同じ Build 検査・Bot の認証状態判定を使い、秘密値を渡さない。 |

`Ping` は Python の疎通確認そのもの。サムネイル・モバイル ZIP・全同期 ZIP は従来から Rust で完結する。旧ブリッジのイベント JSON、マスター管理、ZIP 関数はデスクトップの通常経路で呼ばない。`apps/cli` に直接の Python 起動はない。買い物アプリの本体は Expo で、`shopping-app/lib/database-benchmark.py` は開発計測用。

`main.py` のチェック済み投稿 ID の更新や座標集計は、巡回プロセス内の途中結果・再確認対象を直接参照する。`src/core/pipeline.py` の画像処理は Pillow で EXIF、透過、JPEG を扱う。これらは単体 CLI でも動作する。デスクトップから別の書き手を追加しない。旧形式の応答を受け取った場合は完成済みの結果を保持し、外部処理の失敗を理由に別経路でやり直さない。

### 合成データでの互換確認

`LOCAL_CHECK_PYTHON` にプロジェクトの検証用 Python を指定し、TEMP・TMP・TMPDIR を専用一時領域へ向けて `cargo test --locked -p eap-pipeline --lib native_` を実行する。実ブリッジと比較し、ネットワーク取得、モデル出力、投稿処理、巡回先は合成の代役に置き換える。OCR の比較は専用 venv が存在しない場合の診断を使う。実ログイン、モデル性能、GPU 動作の確認は含まない。
