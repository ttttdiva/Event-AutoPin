/**
 * 自動更新（41_AoiTalk方式）の純粋ロジック。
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

/**
 * bytes は旧 latest.json 互換のため任意。不正な値はサイズ表示を
 * 消すだけで、有効な更新自体を隠さない。
 */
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

/** asset URL は当該バージョンの正規 GitHub Release URL でなければならない。 */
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

/** latest.json の mobile が現在より新しい場合だけ更新情報を返す。 */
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

/** ネイティブ checkUpdate の結果も同じ基準で検証する。 */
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
