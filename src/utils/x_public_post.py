"""公開X投稿の埋め込み応答と、投稿ページの構造化データを読む。"""

import asyncio
from email.utils import parsedate_to_datetime
import json
import re
import time
import unicodedata
from typing import Any
from urllib.parse import urlsplit

import httpx

from .url_validation import normalize_twitter_profile_url

_CDN = "https://cdn.syndication.twimg.com"
_FX = "https://api.fxtwitter.com"
_X = "https://x.com"
_USER_AGENT = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
)
_ID = re.compile(r"[0-9]{1,20}\Z")
_HANDLE = re.compile(r"[A-Za-z0-9_]{1,15}\Z")
_PHOTO = re.compile(r"https://pbs\.twimg\.com/media/[A-Za-z0-9_.-]+\Z")
_LINK = re.compile(r"https://t\.co/[A-Za-z0-9]+")
_CONTINUATION = re.compile(r"ツリー|スレッド|リプライ|自己返信|[（(]続[）)]")
_OTHER_CIRCLE = re.compile(r"委託|寄稿|他(?:の|サークル)|別(?:の|サークル)|合同|コラボ|@[A-Za-z0-9_]+")
_RELAY = re.compile(
    r'value:\s*(?="\{\s*\\"data\\"\s*:\s*\{\s*\\"'
    r'(?:tweet_result_by_rest_id|threaded_conversation_with_injections_v2)\\")'
)
_BACKOFF: dict[str, float] = {}
_MAX_REPLIES = 6


class PublicPostError(Exception):
    """アプリのログに記録できる固定の失敗理由。"""

    def __init__(self, reason: str, *, incomplete: bool = False):
        super().__init__(reason)
        self.incomplete = incomplete


def _obj(value: Any) -> dict:
    return value if isinstance(value, dict) else {}


def _list(value: Any) -> list:
    return value if isinstance(value, list) else []


def _id(value: Any) -> str:
    return value if isinstance(value, str) and _ID.fullmatch(value) else ""


def _name(value: Any) -> str:
    return value if isinstance(value, str) and _HANDLE.fullmatch(value) else ""


def _text(value: Any) -> str:
    return value if isinstance(value, str) and value.strip() else ""


def _norm(value: str) -> str:
    return re.sub(r"\s+", "", unicodedata.normalize("NFKC", value)).casefold()


def catalog_self_replies(post: dict, twitter_url: str, event_name: str, event_date: str) -> list[dict]:
    """明示された対象イベント、登録済みアカウント、親子関係を照合する。"""
    profile = normalize_twitter_profile_url(twitter_url)
    handle = urlsplit(profile).path.strip("/") if profile else ""
    event = _norm(event_name)
    date = re.match(r"(\d{4})-(\d{2})-(\d{2})(?=\b|T)", event_date)
    if (not handle or handle.casefold() != post.get("author", "").casefold()
            or not date or len(event) < 4 or event not in _norm(post["text"])):
        return []
    year, month, day = (int(part) for part in date.groups())
    event_day = re.compile(rf"(?<!\d){year}[-/.年]0?{month}[-/.月]0?{day}(?!\d)")
    return [
        reply for reply in post.get("self_replies", ())
        if event in _norm(reply["text"]) and event_day.search(_norm(reply["text"]))
        and not _OTHER_CIRCLE.search(reply["text"])
        and re.search(r"お品書き|おしながき|頒布", reply["text"])
    ]


def _links(text: str, entries: list) -> str:
    replacements = {}
    for raw in entries:
        entry = _obj(raw)
        short = _text(entry.get("url"))
        full = _text(entry.get("expanded_url"))
        if (_LINK.fullmatch(short) and len(full) <= 2048
                and re.fullmatch(r"https?://[^\s<>]+", full)):
            replacements[short] = full
    return _LINK.sub(lambda m: replacements.get(m[0], m[0]), text)


def _photos(data: dict) -> list[str]:
    lists = []
    for field in ("mediaDetails", "photos"):
        if field not in data or data[field] is None:
            continue
        if not isinstance(data[field], list):
            raise PublicPostError("画像一覧が不正")
        urls = []
        for value in data[field]:
            photo = _obj(value)
            if photo.get("type") not in (None, "photo"):
                continue
            url = _text(photo.get("media_url_https") or photo.get("url")).split("?", 1)[0]
            if not _PHOTO.fullmatch(url):
                raise PublicPostError("画像URLが不正")
            urls.append(url)
        lists.append(list(dict.fromkeys(urls)))
    if len(lists) == 2 and set(lists[0]) != set(lists[1]):
        raise PublicPostError("画像一覧が不一致")
    return lists[0] if lists else []


def _embedded_full_text(data: dict) -> str:
    note = _obj(data.get("note_tweet"))
    result = _obj(_obj(note.get("note_tweet_results")).get("result"))
    extended = _obj(data.get("extended_tweet"))
    for value in (note.get("text"), result.get("text"), data.get("full_text"), extended.get("full_text")):
        if _text(value) and value.strip() != _text(data.get("text")).strip():
            return value
    return ""


def _shape(data: dict, post_id: str) -> dict:
    if not data:
        raise PublicPostError("埋め込み応答に投稿なし")
    if data.get("id_str") != post_id or not isinstance(data.get("text"), str):
        raise PublicPostError("投稿IDまたは本文が不正")
    user = _obj(data.get("user"))
    author = _name(user.get("screen_name"))
    quote = _obj(data.get("quoted_tweet"))
    quote_id = _id(quote.get("id_str"))
    related_quote = None
    if quote_id and quote_id != post_id:
        quote_user = _obj(quote.get("user"))
        try:
            quote_photos = _photos(quote)
        except PublicPostError:
            quote_photos = []
        related_quote = {
            "id": quote_id,
            "author": _name(quote_user.get("screen_name")),
            "author_id": _id(quote_user.get("id_str")),
            "parent_id": _id(quote.get("in_reply_to_status_id_str")),
            "quote_of": post_id,
            "text": _links(_text(quote.get("text")), _list(_obj(quote.get("entities")).get("urls"))),
            "media_urls": quote_photos,
        }
    full = _embedded_full_text(data)
    return {
        "id": post_id, "author": author, "author_id": _id(user.get("id_str")),
        "parent_id": _id(data.get("in_reply_to_status_id_str")),
        "quoted_post": related_quote,
        "text": _links(full or data["text"], _list(_obj(data.get("entities")).get("urls"))),
        "media_urls": _photos(data),
        "url": f"{_X}/{author or 'i/web'}/status/{post_id}",
        "source": "syndication",
        "needs_full_text": bool(_obj(data.get("article"))) or (
            not full and (data.get("truncated") is True or data.get("note_tweet") is not None)
        ),
    }


def _fx_id(value: Any) -> str:
    return _id(str(value)) if isinstance(value, int) else _id(value)


def _fx_embedded(tweet: dict, depth: int = 0) -> dict:
    """FxTwitter応答を埋め込み応答の形へ寄せ、既存の検証・整形を再利用する。"""
    author = _obj(tweet.get("author"))
    media = []
    for entry in _list(_obj(tweet.get("media")).get("all")):
        item = _obj(entry)
        if item.get("type") == "photo":
            media.append({"type": "photo", "media_url_https": _text(item.get("url"))})
    quote = _obj(tweet.get("quote"))
    article = _obj(tweet.get("article"))
    embedded = {
        "id_str": _fx_id(tweet.get("id")),
        "text": tweet.get("text") if isinstance(tweet.get("text"), str) else "",
        "user": {"screen_name": _name(author.get("screen_name")), "id_str": _fx_id(author.get("id"))},
        "in_reply_to_status_id_str": _fx_id(tweet.get("replying_to_status")),
        "quoted_tweet": _fx_embedded(quote, depth + 1) if quote and depth < 2 else {},
        "mediaDetails": media,
        "conversation_count": tweet.get("replies") if isinstance(tweet.get("replies"), int) else None,
    }
    if article:
        # Article本文は公開HTML補完に回す。IDが取れない場合は不完全として扱われる。
        embedded["article"] = {"rest_id": _fx_id(article.get("id")), "id": _text(article.get("id"))}
    return embedded


def _page_payloads(page: str):
    # X配信の引用符付きJSONを2回デコードする。スクリプトそのものは実行しない。
    decoder = json.JSONDecoder()
    for index, marker in enumerate(_RELAY.finditer(page)):
        if index == 12:
            break
        try:
            encoded, _ = decoder.raw_decode(page, marker.end())
            yield _obj(_obj(json.loads(encoded)).get("data"))
        except (ValueError, RecursionError):
            continue


def _html_text(tweet: dict, embedded: dict) -> str:
    article = _obj(embedded.get("article"))
    if article:
        result = _obj(_obj(_obj(tweet.get("article")).get("article_results")).get("result"))
        article_id = _id(article.get("rest_id"))
        if not article_id or not (result.get("rest_id") == article_id
                                  or (_text(article.get("id")) and result.get("id") == article["id"])):
            return ""
        blocks = _list(_obj(result.get("content_state")).get("blocks"))
        body = _text(result.get("plain_text")) or "\n\n".join(
            filter(None, (_text(_obj(block).get("text")) for block in blocks))
        )
        if body:
            return "\n\n".join(filter(None, (_text(result.get("title")), body)))
        return ""
    note = _obj(_obj(tweet.get("note_tweet")).get("note_tweet_results"))
    result = _obj(note.get("result"))
    note_id = _text(_obj(embedded.get("note_tweet")).get("id"))
    if note_id and note_id != note.get("id"):
        return ""
    text = _text(result.get("text"))
    if text and text.strip() != embedded.get("text", "").strip():
        return _links(text, _list(_obj(result.get("entity_set")).get("urls")))
    return ""


def _conversation_ids(data: dict) -> list[str]:
    timeline = _obj(data.get("threaded_conversation_with_injections_v2"))
    ids = []
    for instruction in _list(timeline.get("instructions")):
        for entry in _list(_obj(instruction).get("entries")):
            module = _obj(_obj(entry).get("content"))
            if module.get("display_type") != "VerticalConversation":
                continue
            for raw in _list(module.get("items")):
                item = _obj(_obj(raw).get("item"))
                result = _obj(_obj(_obj(item.get("content")).get("tweet_results")).get("result"))
                if post_id := _id(result.get("rest_id")):
                    ids.append(post_id)
    return list(dict.fromkeys(ids))


def _read_page(page: str, post: dict, embedded: dict, thread: bool) -> tuple[str, list[str]]:
    full_text = ""
    candidate_ids = []
    for data in _page_payloads(page):
        root = _obj(data.get("tweet_result_by_rest_id"))
        result = _obj(root.get("result"))
        user = _obj(_obj(_obj(result.get("core")).get("user_results")).get("result"))
        if (root.get("rest_id") != post["id"] or result.get("rest_id") not in (None, post["id"])
                or not post["author_id"] or user.get("rest_id") != post["author_id"]):
            continue
        if post["needs_full_text"] and not full_text:
            full_text = _html_text(result, embedded)
        if thread and result.get("rest_id") == post["id"] and not candidate_ids:
            candidate_ids = _conversation_ids(data)
    return full_text, candidate_ids


async def _get(client: httpx.AsyncClient, origin: str, path: str, limit: int, **kwargs: Any) -> str:
    if time.monotonic() < _BACKOFF.get(origin, 0):
        raise PublicPostError("HTTP 429 バックオフ中")
    async with client.stream("GET", origin + path, **kwargs) as response:
        if response.status_code == 429:
            retry_after = response.headers.get("retry-after", "")
            try:
                seconds = int(retry_after) if re.fullmatch(r"[0-9]{1,7}", retry_after) else (
                    parsedate_to_datetime(retry_after).timestamp() - time.time()
                )
            except (TypeError, ValueError, OverflowError):
                seconds = 60
            _BACKOFF[origin] = time.monotonic() + max(5, seconds)
        if response.status_code != 200:
            raise PublicPostError(f"HTTP {response.status_code}")
        body = bytearray()
        async for data in response.aiter_bytes():
            if len(body) + len(data) > limit:
                raise PublicPostError("公開応答のサイズが上限を超過")
            body.extend(data)
        return body.decode("utf-8", errors="replace")


async def _syndication(client: httpx.AsyncClient, post_id: str) -> dict:
    # muse-tanで使われている公開埋め込みのパラメータ。データは投稿IDで照合する。
    raw = await _get(client, _CDN, "/tweet-result", 256_000,
                     params={"id": post_id, "lang": "ja", "token": "0"})
    return _obj(json.loads(raw))


async def _fxtwitter(client: httpx.AsyncClient, post_id: str) -> dict:
    raw = await _get(client, _FX, f"/i/status/{post_id}", 512_000)
    payload = _obj(json.loads(raw))
    tweet = _obj(payload.get("tweet"))
    if payload.get("code") != 200 or not tweet:
        raise PublicPostError("FxTwitter応答に投稿なし")
    return _fx_embedded(tweet)


async def _embedded(client: httpx.AsyncClient, post_id: str, timeout: float) -> tuple[dict, dict]:
    """syndicationを主とし、失敗時はFxTwitterへフォールバックする。"""
    deadline = time.monotonic() + timeout
    try:
        embedded = await asyncio.wait_for(
            _syndication(client, post_id), timeout=max(0.1, min(2.5, deadline - time.monotonic())),
        )
        return embedded, _shape(embedded, post_id)
    except (PublicPostError, ValueError, httpx.HTTPError, asyncio.TimeoutError) as original:
        try:
            embedded = await asyncio.wait_for(
                _fxtwitter(client, post_id), timeout=max(0.1, deadline - time.monotonic()),
            )
            post = _shape(embedded, post_id)
        except (PublicPostError, ValueError, httpx.HTTPError, asyncio.TimeoutError):
            raise original
        post["source"] = "fxtwitter"
        return embedded, post


async def _omit_cookies(request: httpx.Request) -> None:
    request.headers.pop("cookie", None)


async def _fetch(post_id: str, include_replies: bool) -> dict:
    start = time.monotonic()
    async with httpx.AsyncClient(headers={"User-Agent": _USER_AGENT}, timeout=2.5,
                                 event_hooks={"request": [_omit_cookies]}) as client:
        embedded, post = await _embedded(client, post_id, 4.5)
        thread = bool(include_replies and (
            _CONTINUATION.search(post["text"])
            or (isinstance(embedded.get("conversation_count"), int)
                and embedded["conversation_count"] > 0
                and re.search(r"お品書き|おしながき|頒布", post["text"]))
        ))
        post.update(self_replies=[], replies_partial=thread)
        if (post["needs_full_text"] or thread) and post["author"] and post["author_id"]:
            try:
                page = await asyncio.wait_for(
                    _get(client, _X, f"/{post['author']}/status/{post_id}", 2_000_000), timeout=3.0,
                )
                full, ids = _read_page(page, post, embedded, thread)
                if full:
                    post.update(text=full, needs_full_text=False, source=f"{post['source']}+html")
                known = {post_id}
                for candidate_id in sorted(set(ids) - known, key=lambda value: (len(value), value))[:_MAX_REPLIES]:
                    remaining = 7.5 - (time.monotonic() - start)
                    if remaining <= 0:
                        post["related_lookup_error"] = "返信取得のタイムアウト"
                        break
                    try:
                        _, detail = await _embedded(client, candidate_id, min(1.5, remaining))
                    except (PublicPostError, ValueError, httpx.HTTPError, asyncio.TimeoutError) as exc:
                        if str(exc).startswith("HTTP 429"):
                            raise
                        post["related_lookup_error"] = "返信の一部を取得できなかった"
                        continue
                    if detail["author_id"] == post["author_id"] and detail["parent_id"] in known:
                        known.add(candidate_id)
                        if not detail["needs_full_text"]:
                            post["self_replies"].append(detail)
            except (PublicPostError, httpx.HTTPError, ValueError, RecursionError, asyncio.TimeoutError) as exc:
                post["related_lookup_error"] = str(exc) if isinstance(exc, PublicPostError) else type(exc).__name__
        if post.pop("needs_full_text"):
            raise PublicPostError("全文の取得に失敗", incomplete=True)
        if not (post["text"].strip() or post["media_urls"]):
            raise PublicPostError("利用できる本文と画像がない")
        return post


async def fetch_public_post(post_id: str, *, include_replies: bool = False) -> dict:
    if not _id(post_id):
        raise PublicPostError("投稿IDが不正")
    try:
        return await asyncio.wait_for(_fetch(post_id, include_replies), timeout=8.0)
    except (httpx.HTTPError, ValueError, asyncio.TimeoutError, RecursionError) as exc:
        raise PublicPostError(type(exc).__name__) from exc
