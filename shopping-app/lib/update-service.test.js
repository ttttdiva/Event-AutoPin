const assert = require("node:assert/strict");
const childProcess = require("node:child_process");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const ts = require("typescript");

function transpile(filename) {
  return ts.transpileModule(fs.readFileSync(filename, "utf8"), {
    compilerOptions: {
      esModuleInterop: true,
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
    },
    fileName: filename,
  }).outputText;
}

function loadModule(filename, mockRequire) {
  const moduleRecord = { exports: {} };
  const execute = new Function(
    "exports",
    "require",
    "module",
    "__filename",
    "__dirname",
    transpile(filename),
  );
  execute(moduleRecord.exports, mockRequire, moduleRecord, filename, path.dirname(filename));
  return moduleRecord.exports;
}

function loadUpdateService(expoVersion = "1.0.0", nativeOverrides = {}) {
  const downloads = [];
  const dismissed = [];
  const cancelled = [];
  const openedUrls = [];
  const core = loadModule(path.join(__dirname, "update-core.ts"), (request) => {
    throw new Error(`予期しない import: ${request}`);
  });
  const nativeMock = {
    checkUpdate: async () => null,
    startUpdateDownload: async (update) => downloads.push(update),
    cancelUpdateDownload: async () => {
      cancelled.push(true);
      return true;
    },
    updateDownloadState: async () => ({
      enabled: true,
      state: "none",
      version: null,
      url: null,
      bytes: null,
      downloadedBytes: 0,
      totalBytes: null,
      progressPercent: null,
      statusDetail: "none",
      failureReason: null,
      canRequestPackageInstalls: true,
      dismissed: false,
      installedVersion: expoVersion,
      installedCode: 1,
    }),
    installDownloadedUpdate: async () => "started",
    canRequestPackageInstalls: async () => true,
    openInstallPermissionSettings: async () => true,
    dismissUpdate: async (version) => dismissed.push(version),
    ...nativeOverrides,
  };
  const service = loadModule(path.join(__dirname, "update-service.ts"), (request) => {
    if (request === "expo-constants") {
      return { expoConfig: { version: expoVersion } };
    }
    if (request === "react-native") {
      return {
        Linking: {
          openURL: async (url) => {
            openedUrls.push(url);
          },
        },
        Platform: { OS: "android", Version: 35 },
      };
    }
    if (request === "../modules/apk-installer") {
      return {
        __esModule: true,
        default: nativeMock,
      };
    }
    if (request === "./update-core") return core;
    throw new Error(`予期しない import: ${request}`);
  });
  return { service, core, downloads, dismissed, cancelled, openedUrls };
}

function responseJson(value, status = 200) {
  return new Response(JSON.stringify(value), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function validLatest(mobileVersion = "1.2.0", mobileExtra = {}) {
  return {
    desktop: {
      version: "0.1.11",
      url: "https://github.com/ttttdiva/Event-AutoPin/releases/download/desktop-v0.1.11/EventAutoPin.exe",
      notes: "desktop",
      date: "2026-08-13",
    },
    mobile: {
      version: mobileVersion,
      url: `https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v${mobileVersion}/EventAutoPin.apk`,
      notes: "mobile",
      date: "2026-08-14",
      ...mobileExtra,
    },
  };
}

test("latest.json は desktop と mobile の完全な trusted schema を必須にする", () => {
  const { service } = loadUpdateService();
  assert.equal(service.parseLatestJson(validLatest()).mobile.version, "1.2.0");
  assert.throws(
    () => service.parseLatestJson({ mobile: validLatest().mobile }),
    /desktop invalid/,
  );
  assert.throws(
    () =>
      service.parseLatestJson({
        ...validLatest(),
        mobile: {
          ...validLatest().mobile,
          url: "https://github.com/attacker/repo/releases/download/mobile-v1.2.0/EventAutoPin.apk",
        },
      }),
    /mobile invalid/,
  );
  assert.throws(
    () =>
      service.parseLatestJson({
        ...validLatest(),
        mobile: { ...validLatest().mobile, version: "1.2.0-rc.1" },
      }),
    /mobile invalid/,
  );
});

test("bytes は追加フィールドとして許容し、サイズ表示に使う", async () => {
  const { service, core } = loadUpdateService();
  assert.equal(service.parseLatestJson(validLatest("1.2.0", { bytes: 42424242 })).mobile.bytes, 42424242);
  const result = await service.checkForUpdateWithDependencies("1.0.0", {
    fetch: async () => responseJson(validLatest("1.2.0", { bytes: 42424242 })),
  });
  assert.equal(result.available, true);
  assert.equal(result.bytes, 42424242);
  assert.match(result.description, /約 43 MB/);
  for (const bad of [undefined, 0, -1, 0.5, "1000"]) {
    const r = await service.checkForUpdateWithDependencies("1.0.0", {
      fetch: async () => responseJson(validLatest("1.2.0", { bytes: bad })),
    });
    assert.equal(r.available, true);
    assert.equal(r.bytes, null);
    assert.doesNotMatch(r.description, /MB/);
  }
  assert.equal(core.updateSizeLabel(1000000), "約 1 MB");
  assert.equal(core.sanitizeBytes(9007199254740992), null);
});

test("進捗ラベルとインストール結果の正規化が仕様どおりに動く", () => {
  const { core } = loadUpdateService();
  assert.equal(
    core.formatProgressLabel(5_000_000, 10_000_000, "running"),
    "5.0 MB / 10.0 MB (50%)",
  );
  assert.equal(core.formatProgressLabel(2_500_000, null, "running"), "2.5 MB 受信済み（ダウンロード中…）");
  assert.equal(core.formatProgressLabel(0, null, "running"), "ダウンロード中…");
  assert.equal(core.statusDetailLabel("pending"), "待機中…");
  assert.equal(core.statusDetailLabel("paused"), "一時停止中…");
  assert.equal(core.statusDetailLabel("running"), "ダウンロード中…");
  assert.equal(core.normalizeInstallResult("started"), "started");
  assert.equal(core.normalizeInstallResult("permission_required"), "permission_required");
  assert.equal(core.normalizeInstallResult(true), "started");
  assert.equal(core.normalizeInstallResult(false), "invalid");
});

test("更新取得は React Native 対応の no-store 指定を付ける", async () => {
  const { service } = loadUpdateService();
  const calls = [];
  const result = await service.checkForUpdateWithDependencies("1.0.0", {
    fetch: async (url, init) => {
      calls.push({ url, init });
      return responseJson(validLatest("1.2.0"));
    },
  });

  assert.equal(result.available, true);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "https://raw.githubusercontent.com/ttttdiva/Event-AutoPin/main/latest.json");
  assert.equal(calls[0].init.cache, "no-store");
  assert.match(calls[0].init.headers["Cache-Control"], /no-store/);
  assert.equal(calls[0].init.headers.Pragma, "no-cache");
});

test("同梱 React Native fetch polyfill が no-store を cache busting に変換する", () => {
  const reactNativePackage = require.resolve("react-native/package.json");
  const polyfillPath = require.resolve("whatwg-fetch/fetch.js", {
    paths: [path.dirname(reactNativePackage)],
  });
  const source = fs.readFileSync(polyfillPath, "utf8");
  assert.match(source, /options\.cache === ['"]no-store['"]/);
  assert.match(source, /this\.url \+= .*new Date\(\)\.getTime\(\)/);
});

function normalizeScriptLineEndings(source) {
  return source.replace(/\r\n?/g, "\n");
}

function extractEmbeddedReleaseValidators(shellSource, batchSource) {
  const normalizedShellSource = normalizeScriptLineEndings(shellSource);
  const shellMatch = normalizedShellSource.match(
    /cat > "\$VALIDATOR_JS" <<'NODE'\n([\s\S]*?)\nNODE\n/,
  );
  assert.ok(shellMatch, "build_apk.sh validator が見つかる");

  const normalizedBatchSource = normalizeScriptLineEndings(batchSource);
  const beginMarker = "REM __RELEASE_" + "VALIDATOR_JS_BEGIN__";
  const endMarker = "REM __RELEASE_" + "VALIDATOR_JS_END__";
  const begin = normalizedBatchSource.indexOf(beginMarker);
  const bodyStart = normalizedBatchSource.indexOf("\n", begin) + 1;
  const end = normalizedBatchSource.indexOf(endMarker, bodyStart);
  assert.ok(begin >= 0 && bodyStart > begin && end > bodyStart);
  const batchValidator = normalizedBatchSource.slice(bodyStart, end).trimEnd();
  assert.equal(batchValidator, shellMatch[1], "bash/bat validator の契約が一致する");
  return [shellMatch[1], batchValidator];
}

function loadEmbeddedReleaseValidators() {
  const repositoryRoot = path.resolve(__dirname, "../..");
  const shellSource = fs.readFileSync(
    path.join(repositoryRoot, "scripts/build_apk.sh"),
    "utf8",
  );
  const batchSource = fs.readFileSync(
    path.join(repositoryRoot, "scripts/build_apk.bat"),
    "utf8",
  );
  return extractEmbeddedReleaseValidators(shellSource, batchSource);
}

test("release validator loader は CRLF の build script からも抽出できる", () => {
  const repositoryRoot = path.resolve(__dirname, "../..");
  const shellSource = fs.readFileSync(
    path.join(repositoryRoot, "scripts/build_apk.sh"),
    "utf8",
  );
  const batchSource = fs.readFileSync(
    path.join(repositoryRoot, "scripts/build_apk.bat"),
    "utf8",
  );
  const expected = extractEmbeddedReleaseValidators(shellSource, batchSource);
  const crlf = (source) => normalizeScriptLineEndings(source).replace(/\n/g, "\r\n");
  assert.deepEqual(
    extractEmbeddedReleaseValidators(crlf(shellSource), crlf(batchSource)),
    expected,
  );
});

test("release validator は malformed metadata、digest不一致、post-write改変を拒否する", () => {
  for (const [index, source] of loadEmbeddedReleaseValidators().entries()) {
    const work = fs.mkdtempSync(
      path.join(os.tmpdir(), `event-autopin-release-validator-${index}-`),
    );
    try {
      const validator = path.join(work, "validator.js");
      const responsePath = path.join(work, "latest-response.json");
      const nextPath = path.join(work, "latest-next.json");
      const contextPath = path.join(work, "latest-context.json");
      fs.writeFileSync(validator, source);
      const latest = validLatest("1.2.0");
      fs.writeFileSync(
        responsePath,
        JSON.stringify({
          sha: "a".repeat(40),
          encoding: "base64",
          content: Buffer.from(JSON.stringify(latest)).toString("base64"),
        }),
      );
      childProcess.execFileSync(process.execPath, [
        validator,
        "prepare-latest",
        responsePath,
        nextPath,
        contextPath,
        "1.3.0",
        "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v1.3.0/EventAutoPin.apk",
        "notes",
        "2026-08-14",
        "424242",
      ]);
      const next = JSON.parse(fs.readFileSync(nextPath, "utf8"));
      assert.deepEqual(next.desktop, latest.desktop);
      assert.equal(next.mobile.bytes, 424242);
      assert.equal(next.mobile.version, "1.3.0");

      const malformedPath = path.join(work, "malformed.json");
      fs.writeFileSync(
        malformedPath,
        JSON.stringify({
          sha: "a".repeat(40),
          encoding: "base64",
          content: Buffer.from("{bad").toString("base64"),
        }),
      );
      const malformed = childProcess.spawnSync(process.execPath, [
        validator,
        "prepare-latest",
        malformedPath,
        path.join(work, "should-not-exist.json"),
        path.join(work, "should-not-exist-context.json"),
        "1.3.0",
        "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v1.3.0/EventAutoPin.apk",
        "notes",
        "2026-08-14",
        "424242",
      ]);
      assert.notEqual(malformed.status, 0);

      const releasePath = path.join(work, "release.json");
      fs.writeFileSync(
        releasePath,
        JSON.stringify({
          tag_name: "mobile-v1.3.0",
          draft: false,
          prerelease: false,
          assets: [{
            name: "EventAutoPin.apk",
            browser_download_url:
              "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v1.3.0/EventAutoPin.apk",
            state: "uploaded",
            size: 42,
            digest: `sha256:${"b".repeat(64)}`,
          }],
        }),
      );
      childProcess.execFileSync(process.execPath, [
        validator,
        "validate-release",
        releasePath,
        "mobile",
        "1.3.0",
        "EventAutoPin.apk",
        "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v1.3.0/EventAutoPin.apk",
        "b".repeat(64),
      ]);
      const wrongDigest = childProcess.spawnSync(process.execPath, [
        validator,
        "validate-release",
        releasePath,
        "mobile",
        "1.3.0",
        "EventAutoPin.apk",
        "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v1.3.0/EventAutoPin.apk",
        "c".repeat(64),
      ]);
      assert.notEqual(wrongDigest.status, 0);

      const nextBytes = fs.readFileSync(nextPath);
      const postPath = path.join(work, "post.json");
      fs.writeFileSync(
        postPath,
        JSON.stringify({
          sha: "d".repeat(40),
          encoding: "base64",
          content: nextBytes.toString("base64"),
        }),
      );
      childProcess.execFileSync(process.execPath, [
        validator,
        "verify-post",
        postPath,
        nextPath,
        contextPath,
        "d".repeat(40),
      ]);
      fs.writeFileSync(
        postPath,
        JSON.stringify({
          sha: "d".repeat(40),
          encoding: "base64",
          content: Buffer.concat([nextBytes, Buffer.from(" ")]).toString("base64"),
        }),
      );
      const changedPost = childProcess.spawnSync(process.execPath, [
        validator,
        "verify-post",
        postPath,
        nextPath,
        contextPath,
        "d".repeat(40),
      ]);
      assert.notEqual(changedPost.status, 0);
    } finally {
      assert.ok(path.resolve(work).startsWith(path.resolve(os.tmpdir())));
      fs.rmSync(work, { recursive: true, force: true });
    }
  }
});

test("不正な latest.json では Releases API へフォールバックせず fail closed にする", async () => {
  const { service } = loadUpdateService();
  const calls = [];
  const result = await service.checkForUpdateWithDependencies("1.0.0", {
    fetch: async (url, init) => {
      calls.push({ url, init });
      return responseJson({ mobile: validLatest("1.3.0").mobile });
    },
  });

  assert.equal(result.available, false);
  assert.match(result.errorMessage, /desktop invalid/);
  assert.equal(calls.length, 1);
  assert.ok(!calls[0].url.includes("api.github.com"));
});

test("release.json が版の正本で app.json と同期し、更新通知権限を持たない", () => {
  const release = JSON.parse(
    fs.readFileSync(path.join(__dirname, "..", "release.json"), "utf8"),
  );
  const app = JSON.parse(
    fs.readFileSync(path.join(__dirname, "..", "app.json"), "utf8"),
  ).expo;
  assert.equal(release.applicationId, "com.eventtrail.go");
  assert.equal(release.updateAssetName, "EventAutoPin.apk");
  assert.equal(
    release.updateMetadataUrl,
    "https://raw.githubusercontent.com/ttttdiva/Event-AutoPin/main/latest.json",
  );
  assert.equal(release.certificateSha256, "");
  assert.equal(app.version, release.versionName);
  assert.equal(app.android.versionCode, release.versionCode);
  assert.equal(app.android.package, release.applicationId);
  assert.ok(!app.android.permissions.includes("android.permission.POST_NOTIFICATIONS"));
  assert.ok(app.android.permissions.includes("android.permission.DOWNLOAD_WITHOUT_NOTIFICATION"));
  assert.ok(app.android.permissions.includes("android.permission.REQUEST_INSTALL_PACKAGES"));
});

test("外部から渡された untrusted URL は startUpdateDownload で拒否される", async () => {
  const { service, downloads } = loadUpdateService();
  await service.startUpdateDownload({
    version: "2.0.0",
    url: "https://example.com/malware.apk",
    notes: "",
    bytes: null,
    description: "",
  });
  assert.equal(downloads.length, 0);
});

test("正規 URL の更新開始はネイティブへ検証済み値だけを渡し、キャンセルで状態を戻す", async () => {
  const trustedUrl =
    "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v2.0.0/EventAutoPin.apk";
  const { service, downloads, cancelled } = loadUpdateService("1.0.0");
  await service.startUpdateDownload({
    version: "2.0.0",
    url: trustedUrl,
    notes: "notes",
    bytes: 1234567,
    description: "v2.0.0",
  });
  assert.equal(downloads.length, 1);
  assert.equal(downloads[0].url, trustedUrl);
  assert.equal(downloads[0].version, "2.0.0");

  await service.cancelCurrentUpdate();
  assert.equal(cancelled.length, 1);
  assert.equal(service.getUpdateUiState().kind, "idle");
});

test("dismissCurrentUpdate は available / ready 状態の版をネイティブに抑制保存する", async () => {
  const trustedUrl =
    "https://github.com/ttttdiva/Event-AutoPin/releases/download/mobile-v2.0.0/EventAutoPin.apk";
  const { service, dismissed } = loadUpdateService("1.0.0", {
    checkUpdate: async () => ({
      version: "2.0.0",
      url: trustedUrl,
      notes: "",
      bytes: 1024,
      description: "v2.0.0",
    }),
  });
  const state = await service.refreshUpdateState(true);
  assert.equal(state.kind, "available");
  assert.equal(state.visible, true);

  await service.dismissCurrentUpdate();
  assert.deepEqual(dismissed, ["2.0.0"]);
  assert.equal(service.getUpdateUiState().visible, false);
});
