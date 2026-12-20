# Release Checklist

Event AutoPin の APK、EXE、installer、GitHub Release asset など公開用 artifact を作る merge/release では、この checklist と既存の README、docs、scripts を先に確認する。

## Common Gate

- 作業前と完了前に `git status --short --branch` を確認する。
- 公開リポジトリを使う場合は `ttttdiva/Event-AutoPin` を対象にし、tag・asset・`latest.json` の参照先を一致させる。
- ユーザーが明示的に `releaseなし` / `APK不要` / `upload不要` と言わない限り、公開対象の build、upload、metadata 更新を省略しない。
- version、tag、asset 名、公開先リポジトリ、`latest.json` などの前提が不足している場合は、merge だけ先に進めない。
- 既存の release / publish / build script がある場合は、その script と引数を優先する。

## APK

- `scripts/check_mobile_release_gate.ps1` がある場合は先に実行し、`RELEASE_REQUIRED=True` なら release 対応を完了条件に含める。
- `app.json`、`mobile/app.json`、`android/`、`modules/*/android/` など mobile 関連差分を確認する。
- `shopping-app/release.json`（版の正本）の versionName / versionCode を更新し、`shopping-app/app.json` と同期する。生成済み `shopping-app/android/` の版が再同期されない場合があるため、生成物の versionName / versionCode も確認する。
- APK / AAB をビルドし、成果物のパスと version を確認する。
- GitHub Release に asset を upload する運用の場合は、公開先と tag を確認して upload する。
- 自動更新は41_AoiTalk方式（[mobile-auto-update-standard.md](mobile-auto-update-standard.md)）。公開用 `latest.json` の mobile を同じ version、正規APK URL、notes、date、bytes に更新する。APKアップロード・照合後にだけ更新し、desktop section は変更しない。

## EXE / Desktop

デスクトップ機能の変更は通常の実装・修正でも以下の一括リリースを実行する。APKのgateが `RELEASE_REQUIRED=False` でもEXEの判定は別である。

### 一括実行（Windows開発checkout専用）

実装・manifestの変更を先にcommit・pushし、作業ツリーをcleanにする。開発側の未ステージの個人データ（`circle_master.json`、`default_cuts/`、追跡済みのルート `config.yaml`）は保持したまま実行できる。Git、認証済みGitHub CLI、Node.js、PowerShell 7（`pwsh.exe`）、Rust（`rust-toolchain.toml` のtoolchain）によるGPUIビルド環境が必要。起動中のEventAutoPinは終了しておく。

```powershell
# 公開予定の版を確認（バージョン変更・build・uploadはしない）
node scripts/release_desktop.cjs --plan
# patch番号を自動で繰り上げ、EXE公開と更新情報の反映まで実行
node scripts/release_desktop.cjs --notes "欠席切替を右クリックへ統合し、欠席中の優先度を低に固定"
# 途中失敗した場合、同じバージョン・同じ成果物で続きを実行
node scripts/release_desktop.cjs --resume
```

開発側のsource branchは既定で`main`です。隔離worktreeなどの別branchから実行する場合だけ、現在branch名を明示します。指定branchはdetachedではなく、`origin/<branch>`をupstreamに設定してfetch後のHEADと完全一致させてください。`main`以外のsource branchは、fetch済みの最新`origin/main`を履歴に包含している必要があります。初回version commit直後にpushだけ失敗した未完了stateの`--resume`に限り、保存済みsource HEADへ安全にfast-forwardできる祖先関係を許可します。公開checkoutは常に`main`で、private branchを`main`へpush・mergeする処理はありません。

```powershell
node scripts/release_desktop.cjs --source-branch codex/example --plan
node scripts/release_desktop.cjs --source-branch codex/example --notes "変更内容"
node scripts/release_desktop.cjs --source-branch codex/example --resume
```

`--resume`では初回stateに保存したsource branchと同じ指定を要求し、旧state（source branchなし）は`main`として再開します。`--plan`はバージョン更新、commit、push、build、upload、metadata更新を行わず、確認だけを実施します。

既定のPublic checkoutは `('D:' + '\Publish\Event-AutoPin')`。別の既存checkoutを使う場合は `--public-root` を指定し、再開時も同じ値を渡す。この開発側専用スクリプトは公開manifestには含めない。

処理順は、公開済み版も確認したpatch繰り上げ → Cargo.toml（`[workspace.package]`）/Cargo.lockのversion更新と対象限定commit・push → 既存buildスクリプト（`scripts/build_desktop.ps1`）でGPUIのrelease build・ルートEXE配置 → manifest検査を伴うPublic同期 → draft ReleaseへのEXE upload・SHA256一致確認・公開 → mobile等を保持したlatest.json.desktop更新・commit・push → strict gate → リモートのcommit・Release・metadataの確認。GitHub Actions / Public source build CIの完了は待たず、成否や利用可否を完了条件にしない。既存assetを上書きしない。新しい公開ソースはmanifestへ明示登録してから実行する。

進行状況は開発checkoutの `.git/desktop-release-state.json` に保存する。build/upload/metadataやstrict gateの失敗は公開完了扱いにしない。リリーススクリプトはクラウドCIの状態確認・起動・待機を行わず、ローカル検証と公開実体の整合性を完了条件とする。スクリプト全体の終了コードだけで判定せず、下記の個別条件とリモート実体を確認する。CI以外の未完了・失敗は解消が必要。`--resume` は元の開発HEADとEXEのSHA256を照合し、別ソースや別成果物へのすり替わりを防ぐ。再開前にコード変更が必要になった場合は旧リリースの公開状況を確認し、新版としてやり直す。バージョンcommit前やPublic同期commit直後に失敗して未コミット・未pushが残った場合は、示された差分を確認して整理してから再開する。

### 個別の完了条件

- `scripts/check_desktop_release_gate.ps1` をPublic checkoutとともに実行する。`-FailOnMismatch` はPrivate/Publicのdesktop source、`Cargo.toml` の `[workspace.package]` と `Cargo.lock` の `eap-desktop` のversion、`desktop-v<version>`、`EventAutoPin.exe`、`latest.json.desktop` のversion/URLをstrictに検証する。
- desktop sourceに差分がある場合、既存Releaseのversionを使い回さず、`Cargo.toml` と `Cargo.lock` のworkspaceクレートのversionを同じ新versionへ更新する。
- desktop build script（`scripts/build_desktop.ps1`）とGPUIアプリ（`apps/desktop`）のrelease build設定を確認する。
- EXE / installer をビルドし、成果物のパス、version、起動可否を確認する。
- GitHub Release や配布先へ upload する運用の場合は、tag、asset 名、公開先を確認して upload する。
- `ttttdiva/Event-AutoPin` の `desktop-v<version>` に `EventAutoPin.exe` が存在し、`latest.json.desktop.version` とURLが同じtag/assetを指すことを確認する。
- Public sync後、strict gateの成功とリモートのcommit・Release asset・metadataの整合性を確認する。ローカルtest / typecheck / lint・必要なUI QAは維持し、Public source build CIの完了・成功は待たない。
- 生成物を開発リポジトリに残す必要がない場合は、追跡対象に含めない。

## Report

完了報告では、少なくとも次を明記する。

- mobile changed
- release required
- build
- upload
- metadata
- debug
