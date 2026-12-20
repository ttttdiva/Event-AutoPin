"""投稿単位の同時解析を通常クロール・URL指定再処理に共用する。"""

import asyncio
import copy
import hashlib
import logging
import os
import tempfile
import uuid
from pathlib import Path
from typing import Any, Dict, List, Optional
from urllib.parse import urlsplit

from ..models import ItemImage
from ..utils.reprocess_deadline import ReprocessDeadlineExceeded
from ..utils.reprocess_helpers import catalog_item_identity
from ..utils.reprocess_trace import supports_keyword, trace_stage
from ..utils.x_public_post import catalog_self_replies

logger = logging.getLogger(__name__)
_FIELDS = ("items", "item_images", "catalog_status", "existing_only_status", "_detected_genre", "_product_types")


def enabled(processor: Any) -> bool:
    return (getattr(processor, "catalog_post_analyzer", None) is not None
            and not getattr(processor.config, "skip_catalog_image_analysis", False))


def _check(deadline: Any) -> None:
    if deadline is not None:
        deadline.require_time(stage="catalog.joint")


def _snapshot(circle: Any) -> Dict[str, Any]:
    return {key: copy.deepcopy(getattr(circle, key, None)) for key in _FIELDS}


def _apply(processor: Any, circle: Any, state: Dict[str, Any], post_url: str) -> None:
    if state.get("_partial_review") or circle.catalog_status == "needs_recheck":
        # キャッシュには解析結果のみを入れ、各サークルの手編集値を適用時に守る。
        known = {catalog_item_identity(item) for item in circle.items}
        for item in copy.deepcopy(state.get("items") or []):
            key = catalog_item_identity(item)
            if key not in known:
                item["checked"] = 3
                circle.items.append(item)
                known.add(key)
        existing_paths = {image.path for image in circle.item_images}
        for image in state.get("item_images") or []:
            if image.path not in existing_paths:
                circle.item_images.append(copy.deepcopy(image))
                existing_paths.add(image.path)
        if state.get("catalog_status") == "confirmed":
            for field in ("catalog_status", "existing_only_status", "_detected_genre", "_product_types"):
                setattr(circle, field, copy.deepcopy(state[field]))
        elif state.get("absence_status"):
            circle.absence_status = state["absence_status"]
        else:
            circle.catalog_status = "needs_recheck"
        for note in state.get("review_notes", []):
            if note not in (circle.memo or ""):
                circle.memo = (circle.memo + "\n" if circle.memo else "") + note
        if post_url and post_url not in (circle.memo or ""):
            circle.memo = (circle.memo + "\n" if circle.memo else "") + post_url
        return
    # 最新の購買状態は解析結果や他サークルのキャッシュで上書きしない。
    checked = {processor._catalog_item_key(item): item.get("checked") for item in circle.items}
    for key, value in copy.deepcopy(state).items():
        if key == "items":
            for item in value:
                previous = checked.get(processor._catalog_item_key(item))
                item["checked"] = previous if previous is not None else 3
        setattr(circle, key, value)
    if post_url and post_url not in (circle.memo or ""):
        circle.memo = (circle.memo + "\n" if circle.memo else "") + post_url


async def process_post(processor: Any, circle: Any, post_text: str, media_urls: List[str],
                       event_name: str, event_date: str = "", post_url: str = "",
                       deadline: Any = None, run_id: Optional[str] = None,
                       trace: Any = None, manual: bool = False,
                       preserve_existing: bool = False,
                       monitor_context: Optional[Dict[str, str]] = None,
                       image_loader: Any = None) -> Any:
    """全画像の取得・検証が成功するまでCircleを書き換えない。

    戻り値はconfirmed/needs_recheck/preview/absence。明示的な対象外はNone、取得・解析失敗は例外。
    途中の1枚だけで成功にしない。解析executorはCircleや永続ファイルに触れない。
    """
    from .twitter_post_processor import (
        _await_with_optional_deadline, _run_in_executor_with_optional_deadline,
    )

    _check(deadline)
    urls = list(dict.fromkeys(media_urls))
    if any(not isinstance(url, str) or not url for url in urls):
        raise ValueError("投稿のメディアURLが不正です")
    with tempfile.TemporaryDirectory(prefix=".catalog_joint_", dir=processor.output_path) as directory:
        paths = []
        names = []
        for slot, url in enumerate(urls):
            _check(deadline)
            suffix = Path(urlsplit(url).path).suffix.lower()
            if suffix not in {".jpg", ".jpeg", ".png", ".webp", ".gif"}:
                suffix = ".jpg"
            name = "catalog_" + hashlib.sha256(url.encode("utf-8")).hexdigest()[:24] + suffix
            if monitor_context is not None:
                parsed = urlsplit(url)
                if parsed.scheme != "https" or parsed.hostname != "pbs.twimg.com" or parsed.username or parsed.password or parsed.port not in (None, 443):
                    raise ValueError("画像URLが不正です")
            loaded = await image_loader(slot) if image_loader is not None else None
            if loaded is not None:
                if not isinstance(loaded, bytes) or not loaded:
                    raise ValueError("画像データが不正です")
                downloaded = Path(directory) / name
                downloaded.write_bytes(loaded)
            else:
                with trace_stage(run_id, "media.download", trace):
                    downloaded = await _await_with_optional_deadline(
                        processor.twitter_extractor.download_catalog_image(url, Path(directory), name),
                        deadline, stage="media.download",
                    )
            _check(deadline)
            if not downloaded or not Path(downloaded).is_file():
                raise RuntimeError("投稿の全画像を取得できないため、同時解析を中止します")
            # downloaderの戻り値を信用して既存画像を移動・削除しない。
            path = Path(downloaded).resolve()
            if path.parent != Path(directory).resolve():
                raise RuntimeError("画像の取得先が一時ディレクトリ外です")
            paths.append(path)
            # 同じURLの画像が後日更新されても、既存画像を上書きしない。
            names.append("catalog_" + hashlib.sha256(path.read_bytes()).hexdigest()[:24] + suffix)

        with trace_stage(run_id, "catalog.joint", trace):
            processor._record_direct_catalog_analysis(post_url)
            analysis = await _run_in_executor_with_optional_deadline(
                asyncio.get_running_loop(), processor.catalog_post_analyzer.analyze,
                paths, post_text, event_name=event_name,
                event_date=str(event_date or getattr(processor.config, "event_date", "") or ""),
                additional_prompt=getattr(processor, "effective_additional_prompt", ""),
                deadline=deadline, budget=deadline, stage="catalog.joint",
                **({"manual": True} if manual else {}),
                **({"circle_context": monitor_context} if monitor_context is not None else {}),
                **({"run_id": run_id} if supports_keyword(processor.catalog_post_analyzer.analyze, "run_id") else {}),
            )
        _check(deadline)
        status = analysis["classification"]
        if status in {"confirmed", "preview"}:
            processor._record_direct_catalog_analysis(post_url, detected=True)
        if monitor_context is not None:
            if status != "confirmed":
                return {"status": "rejected", "reason": status}
            if analysis.get("event_match") != "match":
                return {"status": "rejected", "reason": "event_" + str(analysis.get("event_match", "unknown"))}
            if analysis.get("circle_match") != "match":
                return {"status": "rejected", "reason": "circle_" + str(analysis.get("circle_match", "unknown"))}
            if not analysis.get("items") or not analysis.get("catalog_image_indices"):
                return {"status": "rejected", "reason": "missing_evidence"}
            prefix = hashlib.sha256((post_url + "\0" + repr(sorted(monitor_context.items()))).encode("utf-8")).hexdigest()[:20]
            names = ["monitor_" + prefix + "_" + uuid.uuid4().hex + "_" + name for name in names]
        if status == "not_catalog":
            return None
        if status == "absence":
            circle.absence_status = "欠席"
            return status
        if status == "preview":
            # 予告は既存の確定商品を消さない。通常クロールでは他候補の確定版を先に探す。
            circle.catalog_status = "preview"
            if post_url and post_url not in (circle.memo or ""):
                circle.memo = (circle.memo + "\n" if circle.memo else "") + post_url
            return status

        items = copy.deepcopy(analysis["items"])
        for item in items:
            evidence = item["catalog_evidence"]
            refs = evidence["image_indices"]
            evidence.update(source_url=post_url, model=analysis["model"],
                            image_paths=[names[i - 1] for i in refs])
            if refs:
                item["image"] = names[refs[0] - 1]
        indices = analysis["catalog_image_indices"]
        state = {"items": items,
                 "item_images": [ItemImage(path=name, source="twitter") for name in dict.fromkeys(names[i - 1] for i in indices)],
                 "catalog_status": "confirmed" if items else "no_extractable_items",
                 "existing_only_status": "既刊のみ" if analysis["is_existing_only"] else None,
                 "_detected_genre": processor._infer_genre_from_items(items),
                 "_product_types": list(dict.fromkeys(item["type"] for item in items if item["type"]))}
        if preserve_existing or analysis.get("review_notes"):
            state = {"_partial_review": True, "items": items, "item_images": state["item_images"],
                     "review_notes": analysis.get("review_notes") or []}
        # 全応答を検証した後で画像を公開する。非採用画像と一時ファイルは自動破棄される。
        created_images = []
        try:
            for i in indices:
                _check(deadline)
                target = processor.output_path / names[i - 1]
                if monitor_context is None:
                    os.replace(paths[i - 1], target)
                else:
                    try:
                        with target.open("xb") as output:
                            created_images.append(target)
                            output.write(paths[i - 1].read_bytes())
                    except FileExistsError:
                        if target.read_bytes() != paths[i - 1].read_bytes():
                            raise RuntimeError("公開画像の内容が一致しません")
            _check(deadline)
            _apply(processor, circle, state, post_url)
        except BaseException:
            for target in created_images:
                target.unlink(missing_ok=True)
            raise
        if state.get("_partial_review"):
            circle._joint_partial_state = state
        logger.info("本文と%d枚の画像から%d件の商品を同時解析しました (%s)", len(paths), len(items), analysis["model"])
        if monitor_context is not None:
            return {"status": "accepted", "reason": "confirmed_match", "circle": circle,
                    "analysis": analysis, "created_images": created_images}
        return "needs_recheck" if state.get("_partial_review") else status


async def process_event_monitor_post(processor: Any, circle: Any, post_text: str, media_urls: List[str],
                                     event_name: str, event_date: str, post_url: str, *,
                                     circle_name: str, space: str, account: str, image_loader: Any = None,
                                     deadline: Any = None, run_id: Optional[str] = None, trace: Any = None) -> Dict[str, Any]:
    parsed = urlsplit(post_url)
    import re
    if (parsed.scheme != "https" or parsed.hostname not in {"x.com", "twitter.com", "www.x.com", "www.twitter.com"}
            or parsed.username or parsed.password or parsed.port not in (None, 443)
            or not re.fullmatch(r"/[^/]+/status/\d+/?", parsed.path)):
        raise ValueError("投稿URLが不正です")
    if not media_urls or len(set(media_urls)) != len(media_urls):
        return {"status": "rejected", "reason": "missing_media"}
    staged = copy.deepcopy(circle)
    return await process_post(processor, staged, post_text, media_urls, event_name, event_date, post_url,
                              deadline=deadline, run_id=run_id, trace=trace,
                              monitor_context={"circle_name": circle_name, "space": space, "account": account},
                              image_loader=image_loader)


def _hold_for_recheck(circle: Any, tweet_ids: set[int]) -> None:
    if tweet_ids:
        circle._catalog_recheck_tweet_ids = set(getattr(circle, "_catalog_recheck_tweet_ids", ())) | tweet_ids
        circle._checked_tweet_ids = [
            tweet_id for tweet_id in getattr(circle, "_checked_tweet_ids", ()) if tweet_id not in tweet_ids
        ]


async def process_candidates(processor: Any, circle: Any, candidates: List[Dict[str, Any]],
                             best: Dict[str, Any], event_name: str, event_date: Any) -> Any:
    """候補順に調べ、検証できた確定版や部分結果を優先する。"""
    fallback = None
    last_error = None
    failed_ids = set()
    retained_failed_ids = set()
    ordered = [best] + [tweet for tweet in candidates if tweet is not best]
    # 本文由来の候補があるときだけ、画像保持候補の失敗を切り離して本文の結果を守る。
    has_text_candidate = any(tweet.get("candidate_source") != "image_retained" for tweet in ordered)

    def candidate_id(tweet):
        value = str(tweet.get("id") or processor._extract_tweet_id_from_url(tweet.get("url", "")) or "")
        return int(value) if value.isdecimal() else None

    for index, tweet in enumerate(ordered):
        staged = copy.deepcopy(circle)
        if staged.catalog_status == "needs_recheck":
            staged.catalog_status = None
        url = tweet.get("url", "")
        try:
            status = await process_post(processor, staged, tweet.get("text", ""), tweet.get("media", []) or [],
                                        event_name, str(event_date or ""), url)
        except ReprocessDeadlineExceeded:
            raise
        except Exception as exc:
            # Grok Buildはprompt送信後に結果不明/キャンセルとなった場合、
            # 別候補への再送や次のポストへの切替をしてはいけない。
            from ..utils.grok_build import GrokBuildError
            if isinstance(exc, GrokBuildError) and exc.code in {
                "unknown_delivery",
                "cancelled",
            }:
                raise
            tweet_id = candidate_id(tweet)
            if has_text_candidate and tweet.get("candidate_source") == "image_retained":
                # 画像保持候補の失敗は本文候補の確定・予告を壊さない。この候補だけ再確認に回す。
                if tweet_id is not None:
                    retained_failed_ids.add(tweet_id)
                logger.warning(
                    "保持した画像候補の同時解析に失敗しました。本文の判定を維持します: %s",
                    type(exc).__name__,
                )
                continue
            last_error = exc
            if tweet_id is not None:
                failed_ids.add(tweet_id)
            logger.warning("候補投稿の同時解析に失敗しました。別候補を確認します: %s", type(exc).__name__)
            continue
        if status == "needs_recheck":
            _apply(processor, circle, staged._joint_partial_state, url)
            # タイムラインの検索段が既読にした候補のうち、同時解析が残るものを再試行できるようにする。
            pending_ids = {tweet_id for candidate in ordered[index:] if (tweet_id := candidate_id(candidate)) is not None}
            _hold_for_recheck(circle, failed_ids | pending_ids | retained_failed_ids)
            return circle
        if status == "confirmed" and staged.items:
            _apply(processor, circle, _snapshot(staged), url)
            _hold_for_recheck(circle, failed_ids | retained_failed_ids)
            return circle
        if status and (fallback is None or status == "confirmed"):
            fallback = (status, _snapshot(staged), url)
    # 取得・解析エラーを「商品なし」や「予告」の成功で隠さない。
    if last_error is not None:
        raise last_error
    if fallback:
        status, state, url = fallback
        if status == "preview":
            state = {"catalog_status": "preview"}
        elif status == "absence":
            state = {"absence_status": "欠席"}
        _apply(processor, circle, state, url)
    _hold_for_recheck(circle, retained_failed_ids)
    return circle


async def process_direct_post(processor: Any, circle: Any, tweet_id: str, post_url: str,
                              event_name: str, deadline: Any = None,
                              run_id: Optional[str] = None, trace: Any = None, manual: bool = True) -> bool:
    from .twitter_post_processor import _call_with_optional_deadline

    _check(deadline)
    processor._last_direct_post_outcome = None
    # 自動再処理は保存済みURLでも、要確認品目を確定データへ入れない。
    retry_saved_catalog = getattr(circle, "_retry_saved_catalog", False)
    manual = manual and not retry_saved_catalog
    key = (tweet_id, event_name, str(getattr(processor.config, "event_date", "")),
           getattr(processor, "effective_additional_prompt", ""), manual)
    cache = getattr(processor, "_joint_post_cache", None)
    if cache is None:
        cache = processor._joint_post_cache = {}
    if key in cache:
        _check(deadline)
        state = cache[key]
        _apply(processor, circle, state, post_url)
        if state.get("_partial_review"):
            _hold_for_recheck(circle, {int(tweet_id)})
        return True
    fetch = processor._fetch_tweet_detail
    use_public = manual or retry_saved_catalog
    tweet = await _call_with_optional_deadline(
        fetch, tweet_id, deadline=deadline, run_id=run_id, trace=trace,
        **({"use_public": use_public, "include_replies": manual}
           if supports_keyword(fetch, "include_replies") else {}),
    )
    _check(deadline)
    if not tweet or not (tweet.get("text") or tweet.get("media_urls")):
        processor._last_direct_post_outcome = "fetch_failed"
        return False
    staged = copy.copy(circle)
    staged.items = copy.deepcopy(circle.items)
    staged.item_images = copy.deepcopy(circle.item_images)
    if staged.catalog_status == "needs_recheck":
        staged.catalog_status = None
    partial_thread = tweet.get("replies_partial", False)
    status = await process_post(processor, staged, tweet.get("text", ""), tweet.get("media_urls", []) or [],
                                event_name, post_url=post_url, deadline=deadline, run_id=run_id,
                                trace=trace, manual=manual, preserve_existing=partial_thread)
    _check(deadline)
    if status in {"confirmed", "needs_recheck", "preview"} and partial_thread:
        partial_state = getattr(staged, "_joint_partial_state", None) or {
            "_partial_review": True, "items": [], "item_images": [], "review_notes": [],
        }
        event_date = str(getattr(processor.config, "event_date", "") or "")
        for reply in catalog_self_replies(tweet, circle.twitter_url, event_name, event_date):
            candidate = copy.copy(circle)
            candidate.items, candidate.item_images = [], []
            try:
                reply_status = await process_post(
                    processor, candidate, reply["text"], reply["media_urls"], event_name,
                    post_url=reply["url"], deadline=deadline, run_id=run_id, trace=trace,
                    preserve_existing=True,
                )
            except ReprocessDeadlineExceeded:
                raise
            except Exception as exc:
                logger.info("自己返信 %s の解析に失敗しました (%s)", reply["id"], type(exc).__name__)
                continue
            if reply_status == "needs_recheck":
                evidence = candidate._joint_partial_state
                for field in ("items", "item_images", "review_notes"):
                    partial_state[field].extend(evidence[field])
        staged._joint_partial_state = partial_state
        status = "needs_recheck"
    if status is None or (retry_saved_catalog and status == "preview"):
        processor._last_direct_post_outcome = "not_catalog"
        return False
    processor._last_direct_post_outcome = "adopted"
    state = (staged._joint_partial_state if status == "needs_recheck" else
             _snapshot(staged) if status == "confirmed" else
             {"absence_status": "欠席"} if status == "absence" else {"catalog_status": "preview"})
    _check(deadline)
    if not partial_thread and (manual or status != "needs_recheck"):
        cache[key] = copy.deepcopy(state)
    _apply(processor, circle, state, post_url)
    if status == "needs_recheck":
        _hold_for_recheck(circle, {int(tweet_id)})
    elif status == "confirmed" and hasattr(circle, "_catalog_recheck_tweet_ids"):
        circle._catalog_recheck_tweet_ids.discard(int(tweet_id))
    return True
