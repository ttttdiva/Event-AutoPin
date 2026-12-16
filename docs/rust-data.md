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
