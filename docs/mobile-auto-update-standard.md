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
- 完了通知はアプリ自身が出し、タップで検証済みインストーラーを開く
  （FileProvider、`com.eventtrail.go.updates`）。DownloadManager 自身の
  完了通知には頼らない。通知権限（`POST_NOTIFICATIONS`）が無い場合は
  アプリ内ダイアログで案内し、離席中に完了した分は次回起動時に再提示する。
  「後で」した版は自動チェックでは再提示しない（手動チェックでは出す）。
- インストール前検証: 受領記録・実バイト数・`bytes`・packageName・
  versionName・versionCode増加・署名。証明書は固定せず
  （`certificateSha256` は空）、APKの署名者集合がインストール済み
  アプリの署名者集合と一致すること。
- 起動時に一度チェックし（失敗は無言）、設定画面から手動でも確認できる。
  失敗時は「ブラウザで開く」フォールバックを出す。文言は日本語で統一する。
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
  （latest.json取得・判定・DownloadManager・受領記録・完了通知・検証）。
  receiver と FileProvider はモジュール同梱の `AndroidManifest.xml` で宣言し、
  `res/xml/update_paths.xml` でアプリ専用 `Download/` だけを公開する。
  config plugin は使わない。
- JS: `shopping-app/lib/update-service.ts`（Alert・通知権限・進捗監視）と
  `shopping-app/lib/update-core.ts`（semver・正規URL・bytes・サイズ表示の
  純粋判定。desktop/mobile 両セクションの厳密検証を含み、ネイティブ結果も
  同じ基準で再検証する）。
- テスト: `shopping-app/lib/update-service.test.js`（JS判定・release.json同期・
  公開validator）、
  `shopping-app/modules/apk-installer/android/src/test/.../UpdateTest.kt`
  （ネイティブ判定）、`scripts/build_apk.test.cjs`（公開手順）。

ユーザー表示文言の標準:

- タイトル: `アプリの更新があります`
- キャンセル: `後で`、実行: `更新する`
- サイズ: `約 NN MB`
- ダウンロード中: `ダウンロード中です` / `完了後、通知をタップしてインストールしてください。`
- 完了: `更新のダウンロードが完了しました` / `インストール`
- 失敗: `ダウンロードに失敗` / `再試行` / `ブラウザで開く`
- 通知 title: `<アプリ名> 更新`、description: `APKをダウンロードしています...`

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
