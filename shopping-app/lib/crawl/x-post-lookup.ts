/** X公開投稿の埋め込み応答と、必要な投稿のHTML内の構造化データを読む。 */

interface XPostIdentity {
  id: string;
  author: string;
  authorId: string;
  parentId: string;
}

export interface XPostDetail extends XPostIdentity {
  text: string;
  imageUrls: string[];
  quotedPost: (XPostIdentity & { quoteOf: string; text: string; imageUrls: string[] }) | null;
  selfReplies: XPostDetail[];
  repliesPartial: boolean;
  source: string;
}

const CDN = "https://cdn.syndication.twimg.com";
const FX = "https://api.fxtwitter.com";
const X = "https://x.com";
const USER_AGENT = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
const ID = /^[0-9]{1,20}$/;
const HANDLE = /^[A-Za-z0-9_]{1,15}$/;
const CONTINUATION = /ツリー|スレッド|リプライ|自己返信|[（(]続[）)]/;
const OTHER_CIRCLE = /委託|寄稿|他(?:の|サークル)|別(?:の|サークル)|合同|コラボ|@[A-Za-z0-9_]+/;
const MAX_REPLIES = 6;
const backoff = new Map<string, number>();

type Payload = Record<string, any>;

function object(value: unknown): Payload {
  return value != null && typeof value === "object" && !Array.isArray(value) ? value : {};
}

function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function postId(value: unknown): string {
  return typeof value === "string" && ID.test(value) ? value : "";
}

function string(value: unknown): string {
  return typeof value === "string" && value.trim() ? value : "";
}

function normalize(value: string): string {
  return value.normalize("NFKC").toLowerCase().replace(/\s+/g, "");
}

export function catalogSelfReplies(post: XPostDetail, twitterUrl: string, eventName: string, eventDate: string): XPostDetail[] {
  const handle = /^https?:\/\/(?:www\.)?(?:x|twitter)\.com\/@?([A-Za-z0-9_]{1,15})\/?$/i.exec(twitterUrl)?.[1];
  const event = normalize(eventName);
  const date = /^(\d{4})-(\d{2})-(\d{2})(?=\b|T)/.exec(eventDate);
  if (!handle || !date || handle.toLowerCase() !== post.author.toLowerCase() || event.length < 4 || !normalize(post.text).includes(event)) return [];
  const [, year, month, day] = date.map(Number);
  const eventDay = new RegExp(`(?:^|[^0-9])${year}[-/.年]0?${month}[-/.月]0?${day}(?![0-9])`);
  return post.selfReplies.filter(reply => normalize(reply.text).includes(event)
    && eventDay.test(normalize(reply.text)) && !OTHER_CIRCLE.test(reply.text) && /お品書き|おしながき|頒布/.test(reply.text));
}

function links(text: string, entries: unknown): string {
  const replacements = new Map<string, string>();
  for (const raw of list(entries)) {
    const entry = object(raw);
    const short = string(entry.url);
    const expanded = string(entry.expanded_url);
    if (/^https:\/\/t\.co\/[A-Za-z0-9]+$/.test(short) && expanded.length <= 2048 && /^https?:\/\/[^\s<>]+$/.test(expanded)) {
      replacements.set(short, expanded);
    }
  }
  return text.replace(/https:\/\/t\.co\/[A-Za-z0-9]+/g, link => replacements.get(link) ?? link);
}

function photos(data: Payload): string[] {
  const lists = [data.mediaDetails, data.photos].filter(value => value != null);
  const photoLists = lists.map(value => {
    if (!Array.isArray(value)) throw new Error("X投稿の画像一覧が不正です");
    const urls = value.map(object).filter(entry => !entry.type || entry.type === "photo").map(entry => {
      const url = string(entry.media_url_https ?? entry.url).split("?")[0];
      if (!/^https:\/\/pbs\.twimg\.com\/[A-Za-z0-9_./-]+$/i.test(url)) throw new Error("X投稿の画像URLを確認できませんでした");
      return url;
    });
    return [...new Set(urls)];
  });
  if (photoLists.length === 2 && (photoLists[0].length !== photoLists[1].length || photoLists[0].some(url => !photoLists[1].includes(url)))) {
    throw new Error("X投稿の写真をすべて確認できませんでした");
  }
  return photoLists[0] ?? [];
}

function identity(data: Payload): XPostIdentity {
  const user = object(data.user);
  const author = string(user.screen_name);
  return {
    id: postId(data.id_str ?? data.id), author: HANDLE.test(author) ? author : "",
    authorId: postId(user.id_str), parentId: postId(data.in_reply_to_status_id_str),
  };
}

function shape(data: Payload, id: string): { post: XPostDetail; needsFullText: boolean } {
  const who = identity(data);
  if (!Object.keys(data).length) {
    throw new Error("Xの埋め込み応答に投稿がありません。非公開・削除済み、または埋め込み非対応の可能性があります");
  }
  if (who.id !== id || typeof data.text !== "string") throw new Error("X公開投稿のIDまたは本文を確認できませんでした");
  const note = object(data.note_tweet);
  const complete = object(object(note.note_tweet_results).result);
  const full = [note.text, complete.text, data.full_text, object(data.extended_tweet).full_text]
    .map(string).find(value => value && value.trim() !== data.text.trim());
  const quote = object(data.quoted_tweet);
  const quotedIdentity = identity(quote);
  const quotedPost = quotedIdentity.id && quotedIdentity.id !== id ? {
    ...quotedIdentity, quoteOf: id, text: links(string(quote.text), object(quote.entities).urls), imageUrls: [] as string[],
  } : null;
  if (quotedPost) {
    try {
      quotedPost.imageUrls = photos(quote);
    } catch {
      console.info("X引用投稿の画像一覧を確認できませんでした", quotedPost.id);
    }
  }
  return {
    post: {
      ...who, text: links(full ?? data.text, object(data.entities).urls), imageUrls: photos(data),
      quotedPost, selfReplies: [], repliesPartial: false, source: "syndication",
    },
    needsFullText: Object.keys(object(data.article)).length > 0
      || (!full && (data.truncated === true || data.note_tweet != null)),
  };
}

function htmlText(tweet: Payload, embedded: Payload): string {
  const article = object(embedded.article);
  if (Object.keys(article).length) {
    const result = object(object(object(tweet.article).article_results).result);
    if (!postId(article.rest_id) || !(article.rest_id === result.rest_id || (string(article.id) && article.id === result.id))) return "";
    const body = string(result.plain_text)
      || list(object(result.content_state).blocks).map(block => string(object(block).text)).filter(Boolean).join("\n\n");
    return body ? [string(result.title), body].filter(Boolean).join("\n\n") : "";
  }
  const note = object(object(tweet.note_tweet).note_tweet_results);
  const result = object(note.result);
  const noteId = string(object(embedded.note_tweet).id);
  if (noteId && noteId !== note.id) return "";
  const full = string(result.text);
  return full && full.trim() !== embedded.text.trim() ? links(full, object(result.entity_set).urls) : "";
}

function conversationIds(data: Payload): string[] {
  const ids = new Set<string>();
  for (const instruction of list(object(data.threaded_conversation_with_injections_v2).instructions)) {
    for (const entry of list(object(instruction).entries)) {
      const module = object(object(entry).content);
      if (module.display_type !== "VerticalConversation") continue;
      for (const raw of list(module.items)) {
        const item = object(object(raw).item);
        const result = object(object(object(item.content).tweet_results).result);
        const id = postId(result.rest_id);
        if (id) ids.add(id);
      }
    }
  }
  return [...ids];
}

function readPage(page: string, post: XPostDetail, embedded: Payload, needsFullText: boolean) {
  let fullText = "";
  let ids: string[] = [];
  // HTML内のJSON文字列リテラルをデコードする。ページのスクリプトは実行しない。
  const marker = /value:\s*(?="\{\s*\\"data\\"\s*:\s*\{\s*\\"(?:tweet_result_by_rest_id|threaded_conversation_with_injections_v2)\\")/g;
  const jsonString = /"(?:[^"\\]|\\[\s\S])*"/y;
  let count = 0;
  for (const match of page.matchAll(marker)) {
    if (count++ === 12) break;
    jsonString.lastIndex = match.index + match[0].length;
    const literal = jsonString.exec(page)?.[0];
    if (!literal) continue;
    let data: Payload;
    try {
      data = object(object(JSON.parse(JSON.parse(literal))).data);
    } catch {
      continue;
    }
    const root = object(data.tweet_result_by_rest_id);
    const tweet = object(root.result);
    const author = object(object(object(tweet.core).user_results).result);
    if (root.rest_id !== post.id || (tweet.rest_id != null && tweet.rest_id !== post.id) || author.rest_id !== post.authorId) continue;
    if (needsFullText && !fullText) fullText = htmlText(tweet, embedded);
    if (post.repliesPartial && tweet.rest_id === post.id && !ids.length) ids = conversationIds(data);
  }
  return { fullText, ids };
}

class RequestError extends Error {
  constructor(message: string, readonly rateLimited = false) { super(message); }
}

async function request(origin: string, path: string, signal: AbortSignal, limit: number): Promise<Response> {
  if ((backoff.get(origin) ?? 0) > Date.now()) throw new RequestError("X公開取得はHTTP 429のため待機中です", true);
  const response = await fetch(origin + path, { signal, credentials: "omit", headers: { "User-Agent": USER_AGENT } });
  if (response.status === 429) {
    const retry = response.headers?.get("retry-after") ?? "";
    const delay = /^[0-9]{1,7}$/.test(retry) ? Number(retry) * 1000 : Date.parse(retry) - Date.now();
    backoff.set(origin, Date.now() + (Number.isFinite(delay) ? Math.max(5000, delay) : 60000));
  }
  if (!response.ok) throw new RequestError(`X公開投稿を取得できませんでした (HTTP ${response.status})`, response.status === 429);
  if (response.url && !response.url.startsWith(origin + "/")) throw new RequestError("X公開投稿の応答先が不正です");
  if (Number(response.headers?.get("content-length")) > limit) throw new RequestError("X公開応答のサイズが上限を超えました");
  return response;
}

async function syndication(id: string, signal: AbortSignal): Promise<Payload> {
  const token = ((Number(id) / 1e15) * Math.PI).toString(36).replace(/(0+|\.)/g, "");
  const response = await request(CDN, `/tweet-result?id=${id}&lang=ja&token=${token}`, signal, 256_000);
  try {
    return object(await response.json());
  } catch {
    throw new RequestError("X投稿の応答を解析できませんでした");
  }
}

function fxId(value: unknown): string {
  return postId(typeof value === "number" ? String(value) : value);
}

/** FxTwitter応答を埋め込み応答の形へ寄せ、既存の検証・整形を再利用する。 */
function fxEmbedded(tweet: Payload, depth = 0): Payload {
  const author = object(tweet.author);
  const quote = object(tweet.quote);
  const article = object(tweet.article);
  const embedded: Payload = {
    id_str: fxId(tweet.id),
    text: typeof tweet.text === "string" ? tweet.text : "",
    user: { screen_name: string(author.screen_name), id_str: fxId(author.id) },
    in_reply_to_status_id_str: fxId(tweet.replying_to_status),
    quoted_tweet: Object.keys(quote).length && depth < 2 ? fxEmbedded(quote, depth + 1) : {},
    mediaDetails: list(object(tweet.media).all).map(object)
      .filter(entry => entry.type === "photo")
      .map(entry => ({ type: "photo", media_url_https: string(entry.url) })),
    conversation_count: typeof tweet.replies === "number" ? tweet.replies : null,
  };
  if (Object.keys(article).length) {
    // Article本文は公開HTML補完に回す。IDが取れない場合は不完全として扱われる。
    embedded.article = { rest_id: fxId(article.id), id: string(article.id) };
  }
  return embedded;
}

async function fxtwitter(id: string, signal: AbortSignal): Promise<Payload> {
  const response = await request(FX, `/i/status/${id}`, signal, 512_000);
  let payload: Payload;
  try {
    payload = object(await response.json());
  } catch {
    throw new RequestError("X投稿の応答を解析できませんでした");
  }
  const tweet = object(payload.tweet);
  if (payload.code !== 200 || !Object.keys(tweet).length) {
    throw new RequestError("FxTwitter応答に投稿がありません");
  }
  return fxEmbedded(tweet);
}

/** syndicationを主とし、失敗時はFxTwitterへフォールバックする。 */
async function embeddedPost(id: string, signal: AbortSignal): Promise<{ embedded: Payload; post: XPostDetail; needsFullText: boolean }> {
  try {
    const embedded = await syndication(id, signal);
    return { embedded, ...shape(embedded, id) };
  } catch (error) {
    if (signal.aborted) throw error;
    try {
      const embedded = await fxtwitter(id, signal);
      const shaped = shape(embedded, id);
      shaped.post.source = "fxtwitter";
      return { embedded, ...shaped };
    } catch {
      if (signal.aborted) throw error;
      throw error;
    }
  }
}

export async function fetchXPostDetail(id: string, includeReplies = false): Promise<XPostDetail> {
  if (!postId(id)) throw new Error("投稿IDが不正です");
  const controller = new AbortController();
  const { signal } = controller;
  const timer = setTimeout(() => controller.abort(), 15000);
  try {
    let embedded: Payload;
    let post: XPostDetail;
    let needsFullText: boolean;
    try {
      ({ embedded, post, needsFullText } = await embeddedPost(id, signal));
    } catch (error) {
      if (signal.aborted) throw new Error("X投稿の取得がタイムアウトしました");
      if (error instanceof RequestError) throw error;
      if (error instanceof Error && /埋め込み応答|IDまたは本文|画像|写真/.test(error.message)) throw error;
      throw new Error("X投稿への接続に失敗しました");
    }
    post.repliesPartial = includeReplies && (CONTINUATION.test(post.text)
      || (typeof embedded.conversation_count === "number" && embedded.conversation_count > 0 && /お品書き|おしながき|頒布/.test(post.text)));
    let fullText = "";
    if ((needsFullText || post.repliesPartial) && post.author && post.authorId) {
      try {
        const response = await request(X, `/${post.author}/status/${id}`, signal, 2_000_000);
        const page = await response.text();
        if (page.length > 2_000_000) throw new RequestError("X公開HTMLのサイズが上限を超えました");
        const found = readPage(page, post, embedded, needsFullText);
        fullText = found.fullText;
        const known = new Set([id]);
        const candidates = found.ids.filter(value => value !== id)
          .sort((a, b) => a.length - b.length || a.localeCompare(b)).slice(0, MAX_REPLIES);
        for (const candidate of candidates) {
          try {
            const { post: reply, needsFullText: incomplete } = await embeddedPost(candidate, signal);
            if (reply.authorId !== post.authorId || !known.has(reply.parentId)) continue;
            known.add(candidate);
            if (!incomplete) post.selfReplies.push(reply);
          } catch (error) {
            if (signal.aborted || (error instanceof RequestError && error.rateLimited)) throw error;
            console.info("X自己返信を取得できませんでした", candidate);
          }
        }
      } catch (error) {
        console.info("X公開HTMLまたは関連投稿の取得が不完全でした", id,
          signal.aborted ? "タイムアウト" : error instanceof RequestError ? error.message : "通信・解析エラー");
      }
    }
    if (needsFullText && !fullText) {
      throw new Error(signal.aborted ? "X投稿の全文取得がタイムアウトしました" : "X投稿の全文を取得できませんでした");
    }
    if (fullText) {
      post.text = fullText;
      post.source = `${post.source}+html`;
    }
    if (!post.text.trim() && !post.imageUrls.length) throw new Error("X投稿に利用できる本文と画像がありません");
    console.info("X公開投稿を取得しました", id, post.source,
      `自己返信${post.selfReplies.length}件、引用${post.quotedPost ? "あり" : "なし"}`);
    return post;
  } finally {
    clearTimeout(timer);
  }
}
