/**
 * 自動更新（通知非依存・アプリ内進捗方式）の純粋ロジック。
 * ネイティブ側（MobileUpdater.kt）と同じ判定をJS側でも行い、
 * latest.json やネイティブ結果をそのまま信じない。
 * React Native に依存しないので単体テストできる。
 *
 * latest.json は desktop チャンネルと同居するため、両セクションの
 * 完全な trusted schema を必須にする（従来の厳密検証を維持）。
 * 未知フィールド（bytes 等の追加）は許容する。
 */

export const TRUSTED_REPOSITORY = "ttttdiva/Event-AutoPin";
export const UPDATE_CHECK_URL =
  `https://raw.githubusercontent.com/${TRUSTED_REPOSITORY}/main/latest.json`;
export const UPDATE_ASSET_NAME = "EventAutoPin.apk";
const DESKTOP_ASSET_NAME = "EventAutoPin.exe";
const SEMVER_PATTERN = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;
const ISO_DATE_PATTERN = /^\d{4}-\d{2}-\d{2}$/;

export interface MobileUpdateInfo {
  version: string;
  url: string;
  notes: string;
  bytes: number | null;
  description: string;
}

export interface UpdateSection {
  version: string;
  url: string;
  notes: string;
  date: string;
  bytes: number | null;
}

export interface LatestJson {
  desktop: UpdateSection;
  mobile: UpdateSection;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function isValidSemver(version: string): boolean {
  return SEMVER_PATTERN.test(version);
}

function isValidIsoDate(date: string): boolean {
  if (!ISO_DATE_PATTERN.test(date)) return false;
  const parsed = new Date(`${date}T00:00:00.000Z`);
  return !Number.isNaN(parsed.valueOf()) && parsed.toISOString().slice(0, 10) === date;
}

export function expectedDownloadUrl(
  channel: "desktop" | "mobile",
  version: string,
): string {
  const asset = channel === "mobile" ? UPDATE_ASSET_NAME : DESKTOP_ASSET_NAME;
  return `https://github.com/${TRUSTED_REPOSITORY}/releases/download/${channel}-v${version}/${asset}`;
}

export function sanitizeBytes(value: unknown): number | null {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value <= 0) {
    return null;
  }
  return value;
}

export function updateSizeLabel(bytes: number | null | undefined): string | null {
  const valid = sanitizeBytes(bytes);
  if (valid === null) return null;
  return "約 " + Math.ceil(valid / 1_000_000) + " MB";
}

export function updateDescription(
  version: string,
  bytes: number | null,
  notes: string,
): string {
  return [
    "バージョン " + version,
    updateSizeLabel(bytes),
    notes.trim() ? notes : null,
  ]
    .filter((line): line is string => line !== null)
    .join("\n");
}

function parseUpdateSection(
  value: unknown,
  channel: "desktop" | "mobile",
): UpdateSection {
  if (!isRecord(value)) {
    throw new Error(`latest.json ${channel} invalid`);
  }
  const { version, url, notes, date } = value;
  if (
    typeof version !== "string" ||
    !isValidSemver(version) ||
    typeof url !== "string" ||
    url !== expectedDownloadUrl(channel, version) ||
    typeof notes !== "string" ||
    typeof date !== "string" ||
    !isValidIsoDate(date)
  ) {
    throw new Error(`latest.json ${channel} invalid`);
  }
  return { version, url, notes, date, bytes: sanitizeBytes(value.bytes) };
}

export function parseLatestJson(value: unknown): LatestJson {
  if (!isRecord(value)) {
    throw new Error("latest.json invalid");
  }
  return {
    desktop: parseUpdateSection(value.desktop, "desktop"),
    mobile: parseUpdateSection(value.mobile, "mobile"),
  };
}

export function isCanonicalUpdateUrl(url: unknown, version: string): boolean {
  return (
    typeof url === "string" &&
    isValidSemver(version) &&
    url === expectedDownloadUrl("mobile", version)
  );
}

export function isTrustedMobileDownloadUrl(
  url: string,
  version: string,
): boolean {
  return isCanonicalUpdateUrl(url, version);
}

export function isNewerVersion(current: string, latest: string): boolean {
  if (!isValidSemver(current) || !isValidSemver(latest)) return false;
  const cur = current.split(".").map(Number);
  const lat = latest.split(".").map(Number);
  for (let i = 0; i < 3; i++) {
    const currentPart = cur[i] ?? 0;
    const latestPart = lat[i] ?? 0;
    if (latestPart > currentPart) return true;
    if (latestPart < currentPart) return false;
  }
  return false;
}

export function resolveTotalBytes(columnTotal: unknown, expectedBytes: unknown): number | null {
  const column = sanitizeBytes(columnTotal);
  if (column !== null) return column;
  return sanitizeBytes(expectedBytes);
}

export function progressPercentFor(downloadedBytes: unknown, totalBytes: unknown): number | null {
  const total = sanitizeBytes(totalBytes);
  if (
    total === null ||
    typeof downloadedBytes !== "number" ||
    !Number.isFinite(downloadedBytes) ||
    downloadedBytes < 0
  ) {
    return null;
  }
  return Math.max(0, Math.min(100, Math.floor((downloadedBytes * 100) / total)));
}

function mbLabel(bytes: number): string {
  return (bytes / 1_000_000).toFixed(1) + " MB";
}

export function statusDetailLabel(statusDetail: string | null | undefined): string | null {
  switch (statusDetail) {
    case "pending":
      return "待機中…";
    case "paused":
      return "一時停止中…";
    case "running":
      return "ダウンロード中…";
    case "verifying":
      return "検証中…";
    case "completed":
      return "ダウンロード完了";
    case "failed":
      return "ダウンロード失敗";
    default:
      return null;
  }
}

export function formatProgressLabel(
  downloadedBytes: unknown,
  totalBytes: unknown,
  statusDetail?: string | null,
): string {
  const total = sanitizeBytes(totalBytes);
  const downloaded =
    typeof downloadedBytes === "number" && Number.isFinite(downloadedBytes) && downloadedBytes >= 0
      ? downloadedBytes
      : null;
  if (total !== null && downloaded !== null) {
    const percent = progressPercentFor(downloaded, total) ?? 0;
    return `${mbLabel(downloaded)} / ${mbLabel(total)} (${percent}%)`;
  }
  const detail = statusDetailLabel(statusDetail);
  if (downloaded !== null && downloaded > 0) {
    return `${mbLabel(downloaded)} 受信済み${detail ? `（${detail}）` : ""}`;
  }
  return detail ?? "ダウンロード中…";
}

export function normalizeInstallResult(
  value: unknown,
): "started" | "permission_required" | "invalid" {
  if (value === true || value === "started") return "started";
  if (value === "permission_required") return "permission_required";
  return "invalid";
}

function toUpdateInfo(
  version: unknown,
  url: unknown,
  notes: unknown,
  bytes: unknown,
  currentVersion: string,
): MobileUpdateInfo | null {
  if (typeof version !== "string" || !isValidSemver(version)) {
    throw new Error("version");
  }
  if (!isNewerVersion(currentVersion, version)) return null;
  if (!isCanonicalUpdateUrl(url, version)) throw new Error("url");
  const validBytes = sanitizeBytes(bytes);
  const notesText = typeof notes === "string" ? notes : "";
  return {
    version,
    url: url as string,
    notes: notesText,
    bytes: validBytes,
    description: updateDescription(version, validBytes, notesText),
  };
}

export function mobileUpdateFromLatest(
  data: unknown,
  currentVersion: string,
): MobileUpdateInfo | null {
  const mobile = parseLatestJson(data).mobile;
  return toUpdateInfo(
    mobile.version,
    mobile.url,
    mobile.notes,
    mobile.bytes,
    currentVersion,
  );
}

export function validateNativeUpdate(
  update: unknown,
  currentVersion: string,
): MobileUpdateInfo | null {
  if (update === null || update === undefined) return null;
  if (!isRecord(update)) throw new Error("update");
  return toUpdateInfo(
    update.version,
    update.url,
    update.notes,
    update.bytes,
    currentVersion,
  );
}
