/**
 * 自動更新サービス（41_AoiTalk方式・標準方式）。
 *
 * Android ではネイティブ（MobileUpdater.kt）が公開リポジトリの
 * latest.json を読み、DownloadManager でダウンロードし、アプリ自身の
 * 完了通知タップで検証済みインストーラーを開く。JS側は結果を
 * update-core の基準で再検証してから Alert を出す。
 * ネイティブが無い環境（Web等）では latest.json を直接読んで
 * ブラウザで開くフォールバックになる。
 * Releases API へのフォールバックは標準方式では使わない。
 */
import Constants from "expo-constants";
import { Alert, Linking, PermissionsAndroid, Platform } from "react-native";
import ApkInstaller, {
  type UpdateDownloadState,
} from "../modules/apk-installer";
import {
  isCanonicalUpdateUrl,
  isValidSemver,
  mobileUpdateFromLatest,
  UPDATE_CHECK_URL,
  updateDescription,
  validateNativeUpdate,
  type MobileUpdateInfo,
} from "./update-core";

export {
  isNewerVersion,
  isTrustedMobileDownloadUrl,
  parseLatestJson,
} from "./update-core";

export type UpdateCheckState = "update" | "ready" | "running" | "failed";

type UpdateFetch = (url: string, init?: RequestInit) => Promise<Response>;

export interface UpdateServiceDependencies {
  fetch?: UpdateFetch;
}

export interface UpdateCheckResult {
  available: boolean;
  currentVersion: string;
  latestVersion?: string;
  downloadUrl?: string;
  releaseNotes?: string;
  errorMessage?: string;
  version?: string;
  url?: string;
  notes?: string;
  bytes?: number | null;
  description?: string;
  state?: UpdateCheckState;
  /** 手動チェックで取得に失敗した場合だけ true。自動チェックは無言。 */
  error?: boolean;
}

const nativeAvailable =
  Platform.OS === "android" && typeof ApkInstaller?.checkUpdate === "function";

export function getCurrentVersion(): string {
  return Constants.expoConfig?.version ?? "0.0.0";
}

let busy = false;
let watching: string | null = null;

function failedDialog(update: { version: string; url: string }, retry?: () => void) {
  const buttons: { text: string; style?: "cancel"; onPress?: () => void }[] = [
    { text: "閉じる", style: "cancel" },
  ];
  if (retry) buttons.push({ text: "再試行", onPress: retry });
  buttons.push({
    text: "ブラウザで開く",
    onPress: () => void Linking.openURL(update.url).catch(() => {}),
  });
  Alert.alert(
    "ダウンロードに失敗",
    "バージョン " + update.version + " を取得できませんでした。",
    buttons,
  );
}

function readyDialog(version: string) {
  Alert.alert(
    "更新のダウンロードが完了しました",
    "バージョン " + version + " をインストールできます。",
    [
      {
        text: "後で",
        style: "cancel",
        onPress: () => void ApkInstaller.dismissUpdate(version).catch(() => {}),
      },
      {
        text: "インストール",
        onPress: () =>
          void ApkInstaller.installDownloadedUpdate()
            .then((opened) => {
              if (!opened) {
                Alert.alert(
                  "更新APKを確認できません",
                  "設定からもう一度更新を確認してください。",
                );
              }
            })
            .catch(() =>
              Alert.alert(
                "インストーラを開けませんでした",
                "設定からもう一度お試しください。",
              ),
            ),
      },
    ],
  );
}

// アプリを開いたままダウンロードが終わった場合も、完了通知が出せない
// 環境ではアプリ内ダイアログでインストールを案内する。
function watchDownload(version: string, url: string) {
  if (watching === version) return;
  watching = version;
  let attempts = 0;
  const timer = setInterval(() => {
    attempts++;
    void ApkInstaller.updateDownloadState()
      .then((state: UpdateDownloadState) => {
        if (state.version !== version || attempts >= 900) {
          clearInterval(timer);
          if (watching === version) watching = null;
          return;
        }
        if (state.state === "ready") {
          clearInterval(timer);
          watching = null;
          if (!state.dismissed) readyDialog(version);
        } else if (state.state === "failed" || state.state === "none") {
          clearInterval(timer);
          watching = null;
          if (state.state === "failed") failedDialog({ version, url });
        }
      })
      .catch(() => {});
  }, 2000);
}

async function beginDownload(update: MobileUpdateInfo) {
  // 完了通知はアプリ自身が出すため、Android 13+ では通知権限が要る。
  // 許可されなくてもダウンロードは進み、アプリ内ダイアログが案内する。
  if (
    Number(Platform.Version) >= 33 &&
    !(await PermissionsAndroid.check(
      PermissionsAndroid.PERMISSIONS.POST_NOTIFICATIONS,
    ))
  ) {
    try {
      await PermissionsAndroid.request(
        PermissionsAndroid.PERMISSIONS.POST_NOTIFICATIONS,
      );
    } catch {
      // 設定画面から確認できるので、そのまま進める。
    }
  }
  try {
    await ApkInstaller.startUpdateDownload(update);
  } catch {
    failedDialog(update, () => void beginDownload(update));
    return;
  }
  watchDownload(update.version, update.url);
}

function toResult(
  currentVersion: string,
  update: MobileUpdateInfo,
  state: UpdateCheckState,
): UpdateCheckResult {
  return {
    available: true,
    currentVersion,
    latestVersion: update.version,
    downloadUrl: update.url,
    releaseNotes: update.notes || undefined,
    version: update.version,
    url: update.url,
    notes: update.notes,
    bytes: update.bytes,
    description: update.description,
    state,
  };
}

async function fetchWithTimeout(
  fetchImpl: UpdateFetch,
): Promise<Response> {
  const controller = new AbortController();
  const timeoutId = setTimeout(() => controller.abort(), 10000);
  try {
    // React Native 0.81 uses whatwg-fetch, which supports cache: "no-store"
    // for GET by adding a cache-busting query parameter before native dispatch.
    return await fetchImpl(UPDATE_CHECK_URL, {
      cache: "no-store",
      headers: {
        "Cache-Control": "no-cache, no-store, max-age=0",
        Pragma: "no-cache",
      },
      signal: controller.signal,
    });
  } finally {
    clearTimeout(timeoutId);
  }
}

/** ネイティブ無し環境・テスト用の latest.json 直接取得経路。 */
export async function checkForUpdateWithDependencies(
  currentVersion: string,
  dependencies: UpdateServiceDependencies = {},
): Promise<UpdateCheckResult> {
  if (!isValidSemver(currentVersion)) {
    return {
      available: false,
      currentVersion,
      errorMessage: "current version invalid",
    };
  }
  try {
    const resp = await fetchWithTimeout(dependencies.fetch ?? fetch);
    if (!resp.ok) {
      throw new Error(`latest.json HTTP ${resp.status}`);
    }
    const update = mobileUpdateFromLatest(await resp.json(), currentVersion);
    if (!update) return { available: false, currentVersion };
    return toResult(currentVersion, update, "update");
  } catch (e) {
    const errorMessage = e instanceof Error ? e.message : String(e);
    return { available: false, currentVersion, errorMessage };
  }
}

/**
 * 更新チェック。manual=true は設定画面からの手動確認で、
 * 「後で」した版やダウンロード済み・失敗状態も提示対象になる。
 * 自動チェック（起動時）の失敗は無言で available:false。
 */
export async function checkForUpdate(
  manual = false,
): Promise<UpdateCheckResult> {
  const current = getCurrentVersion();
  if (busy) return { available: false, currentVersion: current };
  busy = true;
  try {
    if (nativeAvailable) {
      const state = await ApkInstaller.updateDownloadState();
      if (!state.enabled) return { available: false, currentVersion: current };
      if (state.state === "ready" && state.version && (manual || !state.dismissed)) {
        return toResult(
          current,
          {
            version: state.version,
            url: state.url ?? "",
            notes: "",
            bytes: state.bytes,
            description: updateDescription(state.version, state.bytes, ""),
          },
          "ready",
        );
      }
      if (state.state === "running" && state.version) {
        if (manual) {
          return toResult(
            current,
            {
              version: state.version,
              url: state.url ?? "",
              notes: "",
              bytes: state.bytes,
              description: updateDescription(state.version, state.bytes, ""),
            },
            "running",
          );
        }
        watchDownload(state.version, state.url ?? "");
        return { available: false, currentVersion: current };
      }
      if (state.state === "failed" && state.version && state.url && manual) {
        return toResult(
          current,
          {
            version: state.version,
            url: state.url,
            notes: "",
            bytes: state.bytes,
            description: updateDescription(state.version, state.bytes, ""),
          },
          "failed",
        );
      }
      const update = validateNativeUpdate(
        await ApkInstaller.checkUpdate(manual),
        current,
      );
      if (!update) return { available: false, currentVersion: current };
      return toResult(current, update, "update");
    }

    const result = await checkForUpdateWithDependencies(current);
    if (result.errorMessage && !manual) {
      return { available: false, currentVersion: current };
    }
    return { ...result, error: manual && !!result.errorMessage };
  } catch (e) {
    const errorMessage = e instanceof Error ? e.message : String(e);
    return {
      available: false,
      currentVersion: current,
      error: manual,
      errorMessage: manual ? errorMessage : undefined,
    };
  } finally {
    busy = false;
  }
}

export function showUpdateAlert(result: UpdateCheckResult): void {
  if (!result.available) return;
  const version = result.version ?? result.latestVersion;
  const url = result.url ?? result.downloadUrl ?? "";
  if (!version) return;

  if (result.state === "ready") {
    readyDialog(version);
    return;
  }
  if (result.state === "running") {
    Alert.alert(
      "ダウンロード中です",
      "完了後、通知をタップしてインストールしてください。",
    );
    return;
  }
  // 外部から渡された結果でも、正規URLでなければ Alert に到達させない。
  // 検証済みの値をコピーして使うので、後から結果objectが
  // 変更されても installer には検証済みURLだけが渡る。
  if (!isCanonicalUpdateUrl(url, version)) return;
  const update: MobileUpdateInfo = {
    version,
    url,
    notes: result.notes ?? result.releaseNotes ?? "",
    bytes: result.bytes ?? null,
    description:
      result.description ??
      updateDescription(version, result.bytes ?? null, result.notes ?? result.releaseNotes ?? ""),
  };
  if (result.state === "failed") {
    failedDialog(update, () => void beginDownload(update));
    return;
  }

  Alert.alert("アプリの更新があります", update.description, [
    {
      text: "後で",
      style: "cancel",
      onPress: () => {
        if (nativeAvailable) {
          void ApkInstaller.dismissUpdate(version).catch(() => {});
        }
      },
    },
    {
      text: "更新する",
      onPress: () => {
        if (nativeAvailable) {
          void beginDownload(update);
        } else {
          void Linking.openURL(url).catch(() => {});
        }
      },
    },
  ]);
}
