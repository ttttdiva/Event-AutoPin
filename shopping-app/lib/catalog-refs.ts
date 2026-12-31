/** Event catalog references use a distinct, read-only LAN pairing.
 * No image bytes or connection credentials are stored by this module. */
export type CatalogState = "pending" | "unregistered" | "partial" | "ready" | "unlinked" | "unavailable";
/** 100 側の受領状態。未紐付けでも未登録と登録待ちを区別する。 */
export type CatalogReceipt = "pending" | "unregistered" | "partial" | "ready" | "conflict" | "";
export type CatalogPage = { slot: number; media_id: string };
export type CatalogNotice = {
  platform: string; post_id: string; source_url: string; observed_at: string;
  circle_key: string; circle_name: string; space: string; state: CatalogState;
  receipt: CatalogReceipt;
  expected_pages: number; verified_pages: number; pages: CatalogPage[];
  manual: boolean; hint: string;
};
export type CatalogSnapshot = {
  schema_version: 1; event_uid: string; as_of: string; notices: CatalogNotice[];
};
export type CatalogSession = { origin: string; eventUid: string; token: string; expiresAt: number };
const SESSION_MS = 20 * 60 * 1000;
const MAX_JSON_CHARS = 2_000_000;
const MAX_NOTICES = 500;
const MAX_PAGES = 50;
const MEDIA_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const sessions = new Map<string, CatalogSession>();

function text(value: unknown, max: number, empty = false): string {
  if (typeof value !== "string" || value.length > max || (!empty && !value) || /[\u0000-\u001f\u007f]/.test(value))
    throw new Error("お品書き参照の文字列が不正です");
  return value;
}
function integer(value: unknown, max: number): number {
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0 || value > max)
    throw new Error("お品書き参照の枚数が不正です");
  return value;
}
function record(value: unknown): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new Error("お品書き参照が不正です");
  return value as Record<string, unknown>;
}
function privateHost(host: string): boolean {
  if (host === "localhost") return true;
  const parts = host.split(".");
  if (parts.length !== 4 || parts.some(p => !/^\d{1,3}$/.test(p) || Number(p) > 255)) return false;
  const [a,b] = parts.map(Number);
  return a === 10 || a === 127 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168);
}
export function parseCatalogQr(raw: string, eventUid: string, now = Date.now()): CatalogSession {
  text(eventUid, 512);
  const url = new URL(raw);
  if (url.protocol !== "http:" || url.port !== "18723" || !privateHost(url.hostname)
      || url.username || url.password || url.hash || url.pathname !== "/catalog_refs")
    throw new Error("お品書き専用のPC接続QRではありません");
  const keys = ["mode", "target_uid", "token"];
  if ([...url.searchParams.keys()].some(key => !keys.includes(key))
      || keys.some(key => url.searchParams.getAll(key).length !== 1)
      || url.searchParams.get("mode") !== "catalog-refs"
      || url.searchParams.get("target_uid") !== eventUid)
    throw new Error("別イベントまたは不正な接続QRです");
  const token = text(url.searchParams.get("token"), 2048);
  return { origin: url.origin, eventUid, token, expiresAt: now + SESSION_MS };
}
function assertSession(session: CatalogSession, eventUid: string, now = Date.now()): void {
  if (session.eventUid !== eventUid || session.expiresAt <= now) throw new Error("PC接続の有効期限が切れました");
}
export function getCatalogSession(uid: string, now = Date.now()): CatalogSession | null {
  const session = sessions.get(uid);
  if (session && session.expiresAt > now) return session;
  sessions.delete(uid);
  return null;
}
export function rememberCatalogSession(session: CatalogSession): void {
  // A single current pairing keeps credentials in RAM, scoped to one event.
  sessions.clear();
  sessions.set(session.eventUid, session);
}
export function forgetCatalogSession(uid: string): void { sessions.delete(uid); }
function sessionUrl(session: CatalogSession, path: string): string {
  const url = new URL(path, session.origin);
  url.searchParams.set("mode", "catalog-refs");
  url.searchParams.set("target_uid", session.eventUid);
  url.searchParams.set("token", session.token);
  return url.toString();
}
function sourceUrl(value: unknown, postId: string): string {
  const result = text(value, 1024);
  const url = new URL(result);
  if (url.protocol !== "https:" || url.username || url.password || url.port
      || !["x.com", "www.x.com", "twitter.com", "www.twitter.com"].includes(url.hostname)
      || !new RegExp("^/[^/]+/status/" + postId + "/?$").test(url.pathname))
    throw new Error("元投稿URLが不正です");
  return result;
}
export function parseCatalogSnapshot(value: unknown, eventUid: string): CatalogSnapshot {
  const root = record(value);
  if (root.schema_version !== 1 || root.event_uid !== eventUid || !Array.isArray(root.notices)
      || root.notices.length > MAX_NOTICES) throw new Error("別イベントまたは未対応のお品書きデータです");
  const as_of = text(root.as_of, 64);
  if (!Number.isFinite(Date.parse(as_of))) throw new Error("同期日時が不正です");
  const seen = new Set<string>();
  const notices = root.notices.map(raw => {
    const row = record(raw);
    const platform = text(row.platform, 32);
    const post_id = text(row.post_id, 32);
    if (!["twitter", "x"].includes(platform) || !/^\d{1,32}$/.test(post_id)) throw new Error("投稿IDが不正です");
    const key = "twitter:" + post_id;
    if (seen.has(key)) throw new Error("重複した投稿参照です");
    seen.add(key);
    const expected_pages = integer(row.expected_pages, MAX_PAGES);
    const verified_pages = integer(row.verified_pages, expected_pages);
    const state = row.state;
    if (state !== "pending" && state !== "unregistered" && state !== "partial"
        && state !== "ready" && state !== "unlinked" && state !== "unavailable")
      throw new Error("受領状態が不正です");
    if (!Array.isArray(row.pages) || row.pages.length !== verified_pages) throw new Error("受領枚数が一致しません");
    const slots = new Set<number>();
    const pages = row.pages.map(rawPage => {
      const page = record(rawPage);
      const slot = integer(page.slot, MAX_PAGES);
      const media_id = text(page.media_id, 36);
      if (!MEDIA_ID.test(media_id) || slot >= expected_pages || slots.has(slot)) throw new Error("受領ページが不正です");
      slots.add(slot);
      return { slot, media_id };
    }).sort((a,b) => a.slot-b.slot);
    if ((state === "pending" && verified_pages !== 0)
        || (state === "unregistered" && verified_pages !== 0)
        || (state === "unlinked" && verified_pages !== 0)
        || (state === "partial" && !(verified_pages > 0 && verified_pages < expected_pages))
        || (state === "ready" && !(expected_pages > 0 && verified_pages === expected_pages)))
      throw new Error("受領状態と枚数が一致しません");
    const observed_at = text(row.observed_at, 64, true);
    // 手動の関連付けと未紐付けの理由。古い保存済みスナップショットには無い。
    const manual = row.manual === true;
    const hint = row.hint === undefined ? "" : text(row.hint, 1024, true);
    // 100 側の受領状態。古い保存済みスナップショットには無い。
    const rawReceipt = row.receipt === undefined ? "" : row.receipt;
    if (rawReceipt !== "" && rawReceipt !== "pending" && rawReceipt !== "unregistered"
        && rawReceipt !== "partial" && rawReceipt !== "ready" && rawReceipt !== "conflict")
      throw new Error("100側の受領状態が不正です");
    const receipt = rawReceipt as CatalogReceipt;
    return { platform, post_id, source_url: sourceUrl(row.source_url, post_id),
      observed_at, circle_key: text(row.circle_key, 512, true),
      circle_name: text(row.circle_name, 512, true), space: text(row.space, 256, true),
      state, receipt, expected_pages, verified_pages, pages, manual, hint } as CatalogNotice;
  });
  return { schema_version: 1, event_uid: eventUid, as_of, notices };
}
export function decodeCatalogSnapshot(raw: string, eventUid: string): CatalogSnapshot {
  if (raw.length > MAX_JSON_CHARS) throw new Error("お品書き参照データが大きすぎます");
  return parseCatalogSnapshot(JSON.parse(raw), eventUid);
}
export function catalogMediaUrl(session: CatalogSession, snapshot: CatalogSnapshot,
  notice: CatalogNotice, page: CatalogPage, variant: "thumbnail" | "content", now = Date.now()): string {
  assertSession(session, snapshot.event_uid, now);
  const stored = snapshot.notices.find(n => n.platform === notice.platform && n.post_id === notice.post_id);
  if (!stored || (stored.state !== "ready" && stored.state !== "partial")
      || !stored.pages.some(p => p.slot === page.slot && p.media_id === page.media_id)
      || !MEDIA_ID.test(page.media_id) || !["thumbnail", "content"].includes(variant))
    throw new Error("このイベントで閲覧可能な画像ではありません");
  return sessionUrl(session, "/catalog_media/" + page.media_id + "/" + variant);
}
export async function fetchCatalogSnapshot(session: CatalogSession,
    fetcher: typeof fetch = fetch): Promise<CatalogSnapshot> {
  assertSession(session, session.eventUid);
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 10000);
  try {
    const url = sessionUrl(session, "/catalog_refs");
    const response = await fetcher(url, { method: "GET", redirect: "error", signal: controller.signal,
      headers: { Accept: "application/json" } });
    if (!response.ok || response.redirected || (response.url && response.url !== url))
      throw new Error("PCからお品書きを取得できません");
    const size = Number(response.headers.get("content-length"));
    if (size > 2_000_000) throw new Error("お品書き参照データが大きすぎます");
    return decodeCatalogSnapshot(await response.text(), session.eventUid);
  } finally { clearTimeout(timer); }
}
export const CATALOG_STATE_LABEL: Record<CatalogState, string> = {
  pending: "100の登録待ち", unregistered: "100に未登録", partial: "一部準備済み",
  ready: "閲覧準備完了", unlinked: "未紐付け", unavailable: "要照合・取得不可",
};
/** 100 側の受領状態の表示名。未紐付けの行でも未登録と登録待ちを区別して見せる。 */
export const CATALOG_RECEIPT_LABEL: Record<Exclude<CatalogReceipt, "">, string> = {
  pending: "100の登録待ち", unregistered: "100に未登録", partial: "100の受領が一部",
  ready: "100受領済み", conflict: "100の受領証が不一致",
};
/** 一覧の先頭に出す件数内訳。100の登録待ちと100に未登録を混同しない。 */
export function catalogStateSummary(notices: CatalogNotice[]): string {
  const count = (state: CatalogState) => notices.filter(n => n.state === state).length;
  // 100 側は受領状態で数える。未紐付けの行も 100 の未登録/登録待ちとして数える。
  // 受領状態を持たない古いスナップショットは従来どおり 40 側の状態で数える。
  const receiptOf = (n: CatalogNotice): string => n.receipt === "" ? n.state : n.receipt;
  const count100 = (value: string) => notices.filter(n => receiptOf(n) === value).length;
  return ["閲覧可 " + (count("ready") + count("partial")),
    "100の登録待ち " + count100("pending"), "100に未登録 " + count100("unregistered"),
    "未紐付け " + count("unlinked"), "要照合 " + count("unavailable")].join(" / ");
}
