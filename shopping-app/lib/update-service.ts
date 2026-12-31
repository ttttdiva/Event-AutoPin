/**
 * アプリ内アップデートサービス（通知非依存）。
 *
 * Android ではネイティブ（MobileUpdater.kt）が公開リポジトリの
 * latest.json を読み、DownloadManager で通知なしにダウンロードし、
 * アプリ内モーダル（AppUpdateModal）が進捗・完了・失敗を表示して
 * 検証済みインストーラーを直接起動する。通知権限は要求しない。
 * ネイティブが無い環境（Web等）では latest.json を直接読んで
 * ブラウザで開くフォールバックになる。
 */
import Constants from "expo-constants";
import { Linking, Platform } from "react-native";
import ApkInstaller, {
  type UpdateDownloadState,
} from "../modules/apk-installer";
import {
  formatProgressLabel,
  isCanonicalUpdateUrl,
  isValidSemver,
  mobileUpdateFromLatest,
  normalizeInstallResult,
  UPDATE_CHECK_URL,
  updateDescription,
  validateNativeUpdate,
  type MobileUpdateInfo,
} from "./update-core";

export {
  formatProgressLabel,
  isNewerVersion,
  isTrustedMobileDownloadUrl,
  parseLatestJson,
  statusDetailLabel,
} from "./update-core";

export type UpdateUiKind = "idle" | "available" | "running" | "ready" | "failed";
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
  error?: boolean;
}

export interface UpdateUiState {
  kind: UpdateUiKind;
  update: MobileUpdateInfo | null;
  download: UpdateDownloadState | null;
  failureReason: string | null;
  canRequestInstalls: boolean | null;
  visible: boolean;
  checking: boolean;
  error: boolean;
  errorMessage: string | null;
}

const idleState = (): UpdateUiState => ({
  kind: "idle",
  update: null,
  download: null,
  failureReason: null,
  canRequestInstalls: null,
  visible: false,
  checking: false,
  error: false,
  errorMessage: null,
});

const nativeAvailable =
  Platform.OS === "android" && typeof ApkInstaller?.checkUpdate === "function";

export function getCurrentVersion(): string {
  return Constants.expoConfig?.version ?? "0.0.0";
}

let snapshot: UpdateUiState = idleState();
let hiddenKey: string | null = null;
let starting = false;
let refreshInFlight: Promise<UpdateUiState> | null = null;
let pollTimer: ReturnType<typeof setInterval> | null = null;
const listeners = new Set<() => void>();

function stateKey(kind: UpdateUiKind, version: string | null): string {
  return `${kind}:${version ?? ""}`;
}

function emit(next: UpdateUiState) {
  snapshot = next;
  for (const listener of listeners) listener();
}

function isVisible(kind: UpdateUiKind, version: string | null, dismissed: boolean): boolean {
  if (kind === "idle") return false;
  if (hiddenKey !== null && hiddenKey === stateKey(kind, version)) return false;
  if ((kind === "available" || kind === "ready") && dismissed) return false;
  return true;
}

export function subscribeUpdateUi(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

export function getUpdateUiState(): UpdateUiState {
  return snapshot;
}

function stopWatching() {
  if (pollTimer !== null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

function startWatching() {
  if (pollTimer !== null || !nativeAvailable) return;
  pollTimer = setInterval(() => {
    void refreshUpdateState(false).catch(() => {});
  }, 1500);
}

function toUpdateInfo(download: UpdateDownloadState): MobileUpdateInfo | null {
  if (!download.version) return null;
  return {
    version: download.version,
    url: download.url ?? "",
    notes: "",
    bytes: download.bytes ?? null,
    description: updateDescription(download.version, download.bytes ?? null, ""),
  };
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

async function fetchWithTimeout(fetchImpl: UpdateFetch): Promise<Response> {
  const controller = new AbortController();
  const timeoutId = setTimeout(() => controller.abort(), 10000);
  try {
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

async function refreshNative(manual: boolean): Promise<UpdateUiState> {
  const download = await ApkInstaller.updateDownloadState();
  if (!download.enabled) {
    stopWatching();
    return { ...idleState(), download };
  }
  if (download.state === "running") {
    const update = toUpdateInfo(download);
    startWatching();
    return {
      kind: "running",
      update,
      download,
      failureReason: null,
      canRequestInstalls: download.canRequestPackageInstalls ?? null,
      visible: update !== null && isVisible("running", update.version, false),
      checking: false,
      error: false,
      errorMessage: null,
    };
  }
  if (download.state === "ready") {
    stopWatching();
    const update = toUpdateInfo(download);
    return {
      kind: "ready",
      update,
      download,
      failureReason: null,
      canRequestInstalls: download.canRequestPackageInstalls ?? null,
      visible: update !== null && isVisible("ready", update.version, download.dismissed),
      checking: false,
      error: false,
      errorMessage: null,
    };
  }
  if (download.state === "failed") {
    stopWatching();
    const update = toUpdateInfo(download);
    return {
      kind: "failed",
      update,
      download,
      failureReason: download.failureReason ?? "ダウンロードに失敗しました。もう一度お試しください。",
      canRequestInstalls: download.canRequestPackageInstalls ?? null,
      visible: update !== null && isVisible("failed", update.version, false),
      checking: false,
      error: false,
      errorMessage: null,
    };
  }
  stopWatching();
  const current = getCurrentVersion();
  const update = validateNativeUpdate(await ApkInstaller.checkUpdate(manual), current);
  if (!update) return { ...idleState(), download };
  return {
    kind: "available",
    update,
    download,
    failureReason: null,
    canRequestInstalls: download.canRequestPackageInstalls ?? null,
    visible: isVisible("available", update.version, false),
    checking: false,
    error: false,
    errorMessage: null,
  };
}

async function refreshWeb(manual: boolean): Promise<UpdateUiState> {
  const result = await checkForUpdateWithDependencies(getCurrentVersion());
  if (result.errorMessage) {
    throw new Error(result.errorMessage);
  }
  if (!result.available || !result.version || !result.url) {
    return idleState();
  }
  const update: MobileUpdateInfo = {
    version: result.version,
    url: result.url,
    notes: result.notes ?? "",
    bytes: result.bytes ?? null,
    description: result.description ?? updateDescription(result.version, result.bytes ?? null, ""),
  };
  void manual;
  return {
    kind: "available",
    update,
    download: null,
    failureReason: null,
    canRequestInstalls: null,
    visible: isVisible("available", update.version, false),
    checking: false,
    error: false,
    errorMessage: null,
  };
}

export function refreshUpdateState(manual = false): Promise<UpdateUiState> {
  if (refreshInFlight) return refreshInFlight;
  if (manual) hiddenKey = null;
  emit({ ...snapshot, checking: true, error: false, errorMessage: null });
  refreshInFlight = (async () => {
    try {
      const next = nativeAvailable
        ? await refreshNative(manual)
        : await refreshWeb(manual);
      if (manual && (next.kind === "ready" || next.kind === "available") && next.update) {
        next.visible = isVisible(next.kind, next.update.version, false);
      }
      emit(next);
      return next;
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      const next: UpdateUiState = {
        ...snapshot,
        checking: false,
        error: manual,
        errorMessage: manual ? msg : null,
      };
      emit(next);
      return next;
    } finally {
      refreshInFlight = null;
    }
  })();
  return refreshInFlight;
}

export async function startUpdateDownload(update: MobileUpdateInfo): Promise<void> {
  if (starting) return;
  if (!isCanonicalUpdateUrl(update.url, update.version)) return;
  const verified: MobileUpdateInfo = {
    version: update.version,
    url: update.url,
    notes: update.notes,
    bytes: update.bytes,
    description: update.description,
  };
  if (!nativeAvailable) {
    await Linking.openURL(verified.url).catch(() => {});
    return;
  }
  starting = true;
  hiddenKey = null;
  try {
    await ApkInstaller.startUpdateDownload(verified);
  } catch {
    stopWatching();
    emit({
      kind: "failed",
      update: verified,
      download: snapshot.download,
      failureReason: "ダウンロードを開始できませんでした。もう一度お試しください。",
      canRequestInstalls: snapshot.canRequestInstalls,
      visible: true,
      checking: false,
      error: false,
      errorMessage: null,
    });
    return;
  } finally {
    starting = false;
  }
  await refreshUpdateState(false);
}

export async function cancelCurrentUpdate(): Promise<void> {
  stopWatching();
  const version = snapshot.update?.version ?? null;
  if (version) hiddenKey = stateKey("available", version);
  if (nativeAvailable) {
    await ApkInstaller.cancelUpdateDownload().catch(() => {});
  }
  emit({ ...idleState(), download: snapshot.download });
}

export async function installCurrentUpdate(): Promise<
  "started" | "permission_required" | "invalid"
> {
  if (!nativeAvailable) return "invalid";
  try {
    const result = normalizeInstallResult(await ApkInstaller.installDownloadedUpdate());
    if (result !== "started") {
      await refreshUpdateState(false);
    }
    return result;
  } catch {
    await refreshUpdateState(false).catch(() => {});
    return "invalid";
  }
}

export async function openInstallPermissionSettings(): Promise<boolean> {
  if (!nativeAvailable || typeof ApkInstaller.openInstallPermissionSettings !== "function") {
    return false;
  }
  const opened = await ApkInstaller.openInstallPermissionSettings().catch(() => false);
  return opened === true;
}

export async function dismissCurrentUpdate(): Promise<void> {
  const { kind, update } = snapshot;
  if (!update) return;
  if (kind === "available" || kind === "ready") {
    if (nativeAvailable) {
      await ApkInstaller.dismissUpdate(update.version).catch(() => {});
    }
    hiddenKey = stateKey(kind, update.version);
    emit({ ...snapshot, visible: false });
    return;
  }
  closeUpdateModal();
}

export function closeUpdateModal(): void {
  const { kind, update } = snapshot;
  if (update) hiddenKey = stateKey(kind, update.version);
  emit({ ...snapshot, visible: false });
}

export function remindUpdateModal(): void {
  hiddenKey = null;
  if (snapshot.kind !== "idle" && snapshot.update) {
    emit({ ...snapshot, visible: true });
  }
}

export async function openUpdateInBrowser(): Promise<void> {
  const url = snapshot.update?.url ?? snapshot.download?.url ?? "";
  if (url) await Linking.openURL(url).catch(() => {});
}

export function currentProgressLabel(): string {
  const download = snapshot.download;
  if (!download) return "ダウンロード中…";
  return formatProgressLabel(
    download.downloadedBytes ?? null,
    download.totalBytes ?? null,
    download.statusDetail ?? null,
  );
}
