# Mobile Auto Update Standard

このアプリの自動更新は、41_AoiTalk方式（今後のモバイルアプリ標準方式）を使う。
旧標準（57_Hydrus_App基準）の記述はこの文書から置き換えた。

## 基準

- 配布メタデータは公開用 Public リポジトリ `ttttdiva/Event-AutoPin` の
  `latest.json`（raw URL、キャッシュ回避）だけを読む。Releases API や
  PC経由を更新経路にしない。資格情報やアプリデータは送らない。
- `latest.json` は desktop チャンネルと同居する。mobile の更新判定では
  desktop / mobile 両セクションの完全な trusted schema を必須にし、
  mobile 公開で desktop section を変更しない（CAS更新＋post-write検証で担保）。
- 版の正本は `shopping-app/release.json`
  （applicationId / versionName / versionCode / certificateSha256 /
  updateMetadataUrl / updateAssetName）。
  `shopping-app/app.json` は `release.json` と同期し、公開スクリプトが
  `release.json == app.json == ビルド済みAPK実体` を assert する。
  Expo prebuild は既存生成 `android/` の版を再同期しない場合があるため、
  生成物の versionName / versionCode も確認する。
- 新版判定は versionName の semver 数値比較。asset URL が
  `https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v<version>/EventAutoPin.apk`
  の正規形でなければ拒否する。
- ダウンロードは Android `DownloadManager` を使い、保存先はアプリ専用
  外部領域の `Download/EventAutoPin-update.apk`（公開Downloads直下に置かない）。
  受領記録（id / version / url / bytes）を保持する。
- 更新は通知に依存しない。DownloadManager は `VISIBILITY_HIDDEN` +
  `DOWNLOAD_WITHOUT_NOTIFICATION` で通知を一切出さず、完了レシーバー・
  自前通知・更新用 `POST_NOTIFICATIONS` 要求はない。進捗・完了・失敗は
  ルート常駐のアプリ内モーダル（`AppUpdateModal`）と設定画面の常時
  ステータスで表示し、検証済みAPKのインストーラー（FileProvider、
  `com.eventtrail.go.updates`）もアプリ内から直接起動する。
  閉じる・再入場・フォアグラウンド復帰でも状態を復元し、
  「後で」した版は自動チェックでは再提示しない（手動チェックでは出す）。
- 状態取得は定量進捗を含む: 受信済みバイト・総量（実総量優先、次に期待
  サイズ、不明ならnull）・`progressPercent`（総量不明時はnullで不定表示）・
  詳細状態（pending/running/paused/verifying）・日本語の失敗理由・
  `canRequestPackageInstalls`。同一URLの進行中ダウンロードは二重開始せず、
  取消（キャンセル）はDownloadManager行・APK・受領記録を消す。
- インストール前検証: 受領記録・実バイト数・`bytes`・packageName・
  versionName・versionCode増加・署名。証明書は固定せず
  （`certificateSha256` は空）、APKの署名者集合がインストール済み
  アプリの署名者集合と一致すること。許可が無い場合はインストーラーを
  起動せず `permission_required` を返し、アプリ内から許可画面へ遷移できる。
- 起動時に一度チェックし（失敗は無言）、設定画面から手動でも確認できる。
  失敗時は日本語の理由と「再試行」「キャンセル」「ブラウザで開く」を出す。
  文言は日本語で統一する。
- debuggable ビルドでは更新チェックを無効にする。

## latest.json

```json
{
  "desktop": {
    "version": "0.1.55",
    "url": "https://github.com/ttttdiva/Event-AutoPin/releases/download/desktop-v0.1.55/EventAutoPin.exe",
    "notes": "更新内容",
    "date": "YYYY-MM-DD"
  },
  "mobile": {
    "version": "1.4.96",
    "url": "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v1.4.96/EventAutoPin.apk",
    "notes": "v1.4.96 release",
    "date": "YYYY-MM-DD",
    "bytes": 12345678
  }
}
```

`bytes` はサイズ表示（約 NN MB）とインストール前検証に使う。
旧クライアントは追加フィールドを無視するので、移行時の過渡措置は不要。
新クライアント側は `bytes` 欠落・不正を許容し、サイズ表示だけを消す
（有効な更新を隠さない）。

## 実装の置き場所

- ネイティブ: `shopping-app/modules/apk-installer/android/src/main/java/expo/modules/apkinstaller/MobileUpdater.kt`
  （latest.json取得・判定・DownloadManager・受領記録・検証）。
  FileProvider はモジュール同梱の `AndroidManifest.xml` で宣言し、
  `res/xml/update_paths.xml` でアプリ専用 `Download/` だけを公開する。
  config plugin は使わない。
- JS: `shopping-app/lib/update-service.ts`（状態配信・進捗監視・開始/取消/
  インストール）と `shopping-app/lib/update-core.ts`（semver・正規URL・
  bytes・サイズ表示・進捗文言の純粋判定。desktop/mobile 両セクションの
  厳密検証を含み、ネイティブ結果も同じ基準で再検証する）、
  `shopping-app/components/AppUpdateModal.tsx`（ルート常駐モーダル）。
- テスト: `shopping-app/lib/update-service.test.js`（JS判定・release.json同期・
  公開validator）、
  `shopping-app/modules/apk-installer/android/src/test/.../UpdateTest.kt`
  （ネイティブ判定）、`scripts/build_apk.test.cjs`（公開手順）。

ユーザー表示文言の標準:

- タイトル: `アプリの更新があります`
- キャンセル: `後で`、実行: `更新する`
- サイズ: `約 NN MB`
- ダウンロード中: `更新をダウンロード中`。総量判明時は進捗バー＋
  `XX.X MB / YY.Y MB (NN%)`、総量不明時は不定スピナー＋`ダウンロード中…`
  （受信済み量や待機/一時停止を表示）。ボタンは`キャンセル`と`閉じる`。
- 完了: `更新のダウンロードが完了しました`。許可済みなら
  `アプリ内からそのままインストールを開始できます。`＋`後で`/`インストール`、
  未許可なら許可案内文＋`後で`/`許可を設定`。
- 失敗: `ダウンロードに失敗しました`＋失敗理由。ボタンは
  `閉じる`/`キャンセル`/`再試行`/`ブラウザで開く`。

## 公開手順

`scripts/build_apk.bat` / `scripts/build_apk.sh` が正規入口
（埋め込み validator は両者で同一契約）。

1. `shopping-app/release.json` の版を進め、`shopping-app/app.json` と
   生成済み `shopping-app/android/app/build.gradle` へ同じ値を同期する。
2. APKをビルドし、validator が `release.json == app.json == APK実体`
   （package / versionName / versionCode）を assert してから配置する。
3. 既存 `latest.json` と desktop release を検証し、desktop section を
   保持したまま mobile の次版（bytes含む）を用意する。
4. 公開用リポジトリの GitHub Release（`mobile-v<version>`）へ APKを
   アップロードし、公開状態・サイズ・digestを照合する。
5. 照合後にだけ `latest.json` を CAS 更新し、読み戻して
   mobile の一致と desktop section 不変を確認する。
6. draft / prerelease は残さない。既存タグ・資産の上書きは
   `ALLOW_RELEASE_OVERWRITE=1` の明示時のみ。

## 署名の前提

release ビルドは Expo 既定の `debug.keystore` で署名している。
署名検証は「インストール済み署名者集合と一致」方式なので証明書固定は
しないが、`expo prebuild --clean` 等で鍵が変わると既存インストールへの
更新が切れる。鍵を変える場合は移行手順を別途用意すること。
