"""Desktop bridge entrypoint for Tauri <-> Python integration."""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from copy import deepcopy
import glob
import hashlib
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time
import unicodedata
import uuid
import zipfile
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Dict, Iterable, List, Mapping, Optional
from urllib.parse import urlsplit

import yaml

from src.utils.atomic_json import atomic_write_json
from src.utils.reprocess_deadline import (
    POST_REPROCESS_WORK_BUDGET_MS,
    ReprocessDeadline,
    ReprocessDeadlineExceeded,
)
from src.utils.llm_attempts import (
    DEFAULT_IMAGE_FALLBACK_EFFORT,
    DEFAULT_IMAGE_FALLBACK_MODEL,
    DEFAULT_IMAGE_FALLBACK_PROVIDER,
    DEFAULT_IMAGE_PRIMARY_EFFORT,
    DEFAULT_IMAGE_PRIMARY_MODEL,
    DEFAULT_IMAGE_PRIMARY_PROVIDER,
    DEFAULT_TEXT_FALLBACK_EFFORT,
    DEFAULT_TEXT_FALLBACK_MODEL,
    DEFAULT_TEXT_FALLBACK_PROVIDER,
    DEFAULT_TEXT_PRIMARY_EFFORT,
    DEFAULT_TEXT_PRIMARY_MODEL,
    DEFAULT_TEXT_PRIMARY_PROVIDER,
)
from src.utils.reprocess_trace import (
    call_with_optional_trace,
    supports_keyword,
    trace_stage,
)
from src.utils.crawl_execution import (
    CrawlValidationError,
    crawl_output_lock,
    create_backup,
    normalize_crawl_payload,
    save_crawl_project_config,
    validate_crawl_payload,
)


def _utc_now_iso() -> str:
    return datetime.now(timezone.utc).isoformat()


def _event_file_fingerprint(path: Path, contents: Optional[bytes] = None) -> Dict[str, Any]:
    """Return a stable base fingerprint without exposing event contents."""

    if contents is None:
        contents = path.read_bytes()
    stat_result = path.stat()
    content_hash = 0xCBF29CE484222325
    for byte in contents:
        content_hash ^= byte
        content_hash = (content_hash * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return {
        "modified_ms": stat_result.st_mtime_ns // 1_000_000,
        "modified_ns": stat_result.st_mtime_ns,
        "file_size": stat_result.st_size,
        "content_hash": f"{content_hash:016x}",
    }


def _load_event_json_snapshot(path: Path) -> tuple[Dict[str, Any], Dict[str, Any]]:
    contents = path.read_bytes()
    data = json.loads(contents.decode("utf-8"))
    if not isinstance(data, dict):
        raise ValueError("event.json root must be an object")
    return data, _event_file_fingerprint(path, contents)


def _write_json_atomic(path: Path, data: Any) -> None:
    atomic_write_json(path, data)


@contextmanager
def _atomic_zipfile(path: Path):
    """Yield a writable ZIP at a sibling temp path, then publish atomically.

    ZIP creation can fail after writing several members (for example when an
    event asset changes during a TOCTOU check).  Keeping the destination path
    untouched until the archive is closed and fsynced prevents consumers from
    observing a partial bundle and preserves a previously published bundle.
    """

    path.parent.mkdir(parents=True, exist_ok=True)
    fd, temp_name = tempfile.mkstemp(
        prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent)
    )
    os.close(fd)
    temp_path = Path(temp_name)
    try:
        with zipfile.ZipFile(str(temp_path), "w", zipfile.ZIP_DEFLATED) as archive:
            # _zip_event_directory uses this to avoid re-ingesting the
            # temporary output when the requested final path is inside an
            # event directory.
            archive._eventtrail_temp_path = str(temp_path)
            yield archive
        # ZipFile.close() has flushed its central directory.  fsync the
        # closed archive before replacing the destination.
        with temp_path.open("r+b") as handle:
            handle.flush()
            os.fsync(handle.fileno())
        os.replace(temp_path, path)
    except BaseException:
        try:
            temp_path.unlink()
        except FileNotFoundError:
            pass
        except OSError:
            pass
        raise


def _resolve_output_image_path(output_dir: str, image_ref: str) -> Optional[Path]:
    image_ref = str(image_ref or "").strip()
    if not image_ref:
        return None
    path = Path(image_ref)
    if not path.is_absolute():
        path = Path(output_dir) / image_ref
    return path if path.exists() else None


def _apply_missing_circle_cut_from_catalog(
    project_root: Path,
    output_dir: str,
    latest_circle: Dict[str, Any],
    circle_patch: Dict[str, Any],
) -> None:
    from ..utils.circle_cut_policy import KIND_SUBSTITUTE, is_substitute, make_origin

    # 本来のカットが無い（または以前の代用だけの）ときだけ、おしながきで代用する。
    existing_cut = latest_circle.get("circle_cut_filename") or circle_patch.get(
        "circle_cut_filename"
    )
    if existing_cut and not is_substitute(latest_circle):
        return

    image_ref = ""
    image_path: Optional[Path] = None
    for image in circle_patch.get("item_images") or latest_circle.get("item_images") or []:
        if isinstance(image, dict):
            image_ref = str(image.get("path") or "").strip()
        else:
            image_ref = str(image or "").strip()
        image_path = _resolve_output_image_path(output_dir, image_ref)
        if image_path:
            break

    if not image_ref or not image_path:
        return

    circle_patch["circle_cut_filename"] = image_ref
    circle_patch["circle_cut_origin"] = make_origin(
        KIND_SUBSTITUTE, reason="no_site_cut_found", item_image=image_ref
    )
    try:
        from ..utils.circle_master import CircleMasterManager

        manager = CircleMasterManager(
            config_path=str(project_root / "circle_master.json"),
            cuts_dir=str(project_root / "default_cuts"),
        )
        manager.register_default_cut(
            str(latest_circle.get("name") or ""),
            str(latest_circle.get("penname") or ""),
            image_path,
            kind=KIND_SUBSTITUTE,
        )
    except Exception:
        # event.jsonへのサークルカット反映は継続し、マスター登録失敗は再処理全体を落とさない。
        pass


def _default_mobile_full_sync_zip_path(project_root: Path) -> Path:
    root_key = hashlib.sha1(str(project_root).encode("utf-8")).hexdigest()[:12]
    return Path(tempfile.gettempdir()) / "eventtrail-studio" / root_key / "mobile_full_sync.zip"


def _matches_circle_identity(candidate: Dict[str, Any], identity: Dict[str, Any]) -> bool:
    checks = [
        ("name", "name"),
        ("penname", "penname"),
        ("space", "space"),
        ("hall", "hall"),
    ]
    matched_any = False
    for identity_key, circle_key in checks:
        expected = str(identity.get(identity_key) or "").strip()
        if not expected:
            continue
        matched_any = True
        actual = str(candidate.get(circle_key) or "").strip()
        if actual != expected:
            return False
    return matched_any


def _resolve_latest_circle_index(
    latest_circles: List[Dict[str, Any]],
    preferred_idx: int,
    identity: Dict[str, Any],
) -> int:
    if 0 <= preferred_idx < len(latest_circles):
        if not identity or _matches_circle_identity(latest_circles[preferred_idx], identity):
            return preferred_idx
    if identity:
        matches = [
            i
            for i, candidate in enumerate(latest_circles)
            if isinstance(candidate, dict) and _matches_circle_identity(candidate, identity)
        ]
        if len(matches) == 1:
            return matches[0]
        if len(matches) > 1:
            raise ValueError(
                "circle_identity matched multiple circles; cannot apply reprocess result safely"
            )
    raise ValueError(
        f"target circle was changed or removed while reprocessing: index={preferred_idx}"
    )


def _normalized_item_key(item: Dict[str, Any]) -> tuple[str, str]:
    name = str(item.get("name") or "").strip().lower()
    item_type = str(item.get("type") or item.get("genre") or "").strip().lower()
    return name, item_type


def _merge_catalog_items(
    existing_items: List[Any],
    detected_items: List[Dict[str, Any]],
) -> List[Dict[str, Any]]:
    merged: List[Dict[str, Any]] = [
        dict(item) for item in existing_items if isinstance(item, dict)
    ]
    key_to_index = {
        _normalized_item_key(item): index
        for index, item in enumerate(merged)
        if any(_normalized_item_key(item))
    }

    for detected in detected_items:
        if not isinstance(detected, dict):
            continue
        item = dict(detected)
        key = _normalized_item_key(item)
        if any(key) and key in key_to_index:
            current = merged[key_to_index[key]]
            for field, value in item.items():
                if value not in (None, ""):
                    current[field] = value
        else:
            merged.append(item)
            if any(key):
                key_to_index[key] = len(merged) - 1
    return merged


def _load_payload(args: argparse.Namespace) -> Dict[str, Any]:
    if args.payload and args.payload_json:
        raise ValueError("--payload and --payload-json cannot be used together")

    if args.payload_json:
        return json.loads(args.payload_json)

    if args.payload:
        payload_path = Path(args.payload)
        if not payload_path.exists():
            raise FileNotFoundError(f"Payload file not found: {payload_path}")
        return json.loads(payload_path.read_text(encoding="utf-8"))

    return {}


def _payload_url_list(payload: Dict[str, Any]) -> List[str]:
    raw_urls = payload.get("urls", payload.get("event_urls"))
    urls = _value_url_list(raw_urls)

    # 新契約では event_sources がURLの正本になる。旧形式の url/urls を
    # 先に採用し、同じURLを重複させずに後から補完する。
    raw_sources = payload.get("event_sources")
    if isinstance(raw_sources, list):
        for source in raw_sources:
            if not isinstance(source, dict):
                continue
            source_url = source.get("url")
            for url in _value_url_list(source_url):
                if url not in urls:
                    urls.append(url)

    raw_url = payload.get("url")
    if isinstance(raw_url, str):
        for url in _value_url_list(raw_url):
            if url not in urls:
                urls.append(url)
    return urls


def _value_url_list(value: Any) -> List[str]:
    candidates: List[str] = []

    if isinstance(value, list):
        candidates.extend(str(url).strip() for url in value)
    elif isinstance(value, str):
        candidates.extend(re.findall(r"https?://[^\s,]+", value))

    urls: List[str] = []
    seen: set[str] = set()
    for url in candidates:
        cleaned = url.strip().rstrip(",])};")
        if not cleaned or cleaned in seen:
            continue
        seen.add(cleaned)
        urls.append(cleaned)
    return urls


def _payload_event_source_settings(payload: Dict[str, Any]) -> Dict[str, Dict[str, Any]]:
    settings: Dict[str, Dict[str, Any]] = {}
    raw_sources = payload.get("event_sources")
    if not isinstance(raw_sources, list):
        return settings

    for raw_source in raw_sources:
        if not isinstance(raw_source, dict):
            continue
        url = raw_source.get("url")
        if not isinstance(url, str) or not url.strip():
            continue
        source_url = url.strip()
        source_settings: Dict[str, Any] = {}
        map_urls = _value_url_list(raw_source.get("map_urls"))
        map_urls_explicit = "map_urls" in raw_source or "map_url" in raw_source
        for map_url in _value_url_list(raw_source.get("map_url")):
            if map_url not in map_urls:
                map_urls.append(map_url)
        if map_urls or map_urls_explicit:
            source_settings["map_urls"] = map_urls

        prompt = raw_source.get("catalog_additional_prompt")
        if prompt is None:
            prompt = raw_source.get("additional_prompt")
        if isinstance(prompt, str):
            source_settings["catalog_additional_prompt"] = prompt

        if source_settings:
            settings[source_url] = source_settings
    return settings


def _event_source_settings_for_url(
    settings: Mapping[str, Dict[str, Any]], url: str
) -> Optional[Dict[str, Any]]:
    """URL末尾スラッシュ差を許容してsource設定を一つ選ぶ。"""

    if url in settings:
        return settings[url]
    normalized = str(url or "").rstrip("/")
    for source_url, source_settings in settings.items():
        if str(source_url or "").rstrip("/") == normalized:
            return source_settings
    return None


def _build_extract_command(payload: Dict[str, Any]) -> list[str]:
    required = ["event_file", "event_date"]
    for key in required:
        if key not in payload or not payload[key]:
            raise ValueError(f"Missing required payload field: {key}")

    cmd = [
        sys.executable,
        "-m",
        "src.commands.extract_twitter_catalogs",
        str(payload["event_file"]),
        "--event-date",
        str(payload["event_date"]),
    ]

    if payload.get("output_dir"):
        cmd += ["--output-dir", str(payload["output_dir"])]
    for key, option in (("days_before", "--days-before"), ("days_after", "--days-after")):
        value = payload.get(key)
        if value is not None and str(value).strip():
            cmd += [option, str(value)]
    if payload.get("backup"):
        cmd.append("--backup")

    return cmd


def _build_main_config(payload: Dict[str, Any]) -> Dict[str, Any]:
    urls = _payload_url_list(payload)
    if not urls and not payload.get("reprocess"):
        raise ValueError("Missing required payload field: url")

    # model欄はカンマ区切りの文字列 → modelsリストに変換
    raw_model = payload.get("model") or DEFAULT_TEXT_PRIMARY_MODEL
    models = (
        [m.strip() for m in raw_model.split(",") if m.strip()]
        if isinstance(raw_model, str)
        else [raw_model]
    )

    # output_dirはtempディレクトリからの相対パスだと消えるため、project_rootからの絶対パスに変換
    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    output_dir = payload.get("output_dir")
    if not output_dir:
        raise ValueError("output_dir is required")
    if not Path(output_dir).is_absolute():
        output_dir = str(project_root / output_dir)

    config: Dict[str, Any] = {
        "url": urls[0] if urls else "",
        "output_dir": output_dir,
        "project_root": str(project_root),
        "models": models,
        "collect_catalogs": payload.get("collect_catalogs", True),
        "enable_twitter_catalog": payload.get("enable_twitter_catalog", True),
        "use_grok_search": payload.get("use_grok_search", False),
        "grok_search_mode": payload.get("grok_search_mode", "api"),
        "skip_circle_images": payload.get("skip_circle_images", False),
        "text_llm_provider": payload.get("text_llm_provider")
        or DEFAULT_TEXT_PRIMARY_PROVIDER,
        "api_reasoning_effort": payload.get("api_reasoning_effort")
        or DEFAULT_TEXT_PRIMARY_EFFORT,
        "text_fallback_llm_provider": payload.get("text_fallback_llm_provider")
        or DEFAULT_TEXT_FALLBACK_PROVIDER,
        "text_fallback_llm_model": payload.get("text_fallback_llm_model")
        or DEFAULT_TEXT_FALLBACK_MODEL,
        "text_fallback_llm_effort": payload.get("text_fallback_llm_effort")
        or DEFAULT_TEXT_FALLBACK_EFFORT,
        # 省略時は従来どおりfallbackを有効にする。明示Falseはそのまま
        # 実行workerへ渡し、TwitterConfig側で既定値に戻さない。
        "text_fallback_llm_enabled": payload.get(
            "text_fallback_llm_enabled", True
        ),
        "image_llm_provider": payload.get("image_llm_provider")
        or DEFAULT_IMAGE_PRIMARY_PROVIDER,
        "image_llm_model": payload.get("image_llm_model")
        or DEFAULT_IMAGE_PRIMARY_MODEL,
        "image_llm_effort": payload.get("image_llm_effort")
        or DEFAULT_IMAGE_PRIMARY_EFFORT,
        "image_fallback_llm_provider": payload.get(
            "image_fallback_llm_provider"
        ) or DEFAULT_IMAGE_FALLBACK_PROVIDER,
        "image_fallback_llm_model": payload.get("image_fallback_llm_model")
        or DEFAULT_IMAGE_FALLBACK_MODEL,
        "image_fallback_llm_effort": payload.get("image_fallback_llm_effort")
        or DEFAULT_IMAGE_FALLBACK_EFFORT,
        "image_fallback_llm_enabled": payload.get(
            "image_fallback_llm_enabled", True
        ),
    }
    if len(urls) > 1 and not payload.get("reprocess"):
        config["source_urls"] = urls

    map_urls = _value_url_list(payload.get("map_urls"))
    for map_url in _value_url_list(payload.get("map_url")):
        if map_url not in map_urls:
            map_urls.append(map_url)
    if map_urls:
        config["map_url"] = map_urls[0]
        config["map_urls"] = map_urls

    optional_keys = [
        "event_date",
        "event_name",
        "catalog_additional_prompt",
        "debug_limit",
        "grok_search_mode",
        "grok_search_run_id",
        "run_id",
        "collect_catalogs",
        "backup",
        "reprocess",
        "regenerate_coordinates",
        "verbose",
        "event_sources",
        "event_urls",
        "crawl_data_source_urls",
        "crawl_settings",
        "map_config",
        "grok_bot_chat",
        "grok_bot_root",
        "grok_bot_python",
        "grok_bot_owner_id",
        "grok_bot_chat_id",
        "grok_bot_timeout",
        "text_llm_provider",
        "text_llm_cli_models",
        "text_llm_cli_efforts",
        "text_llm_cli_timeout",
        "api_reasoning_effort",
        "api_reasoning_effort_map",
        "text_fallback_llm_provider",
        "text_fallback_llm_model",
        "text_fallback_llm_effort",
        "text_fallback_llm_enabled",
        "image_llm_provider",
        "image_llm_model",
        "image_llm_effort",
        "image_fallback_llm_provider",
        "image_fallback_llm_model",
        "image_fallback_llm_effort",
        "image_fallback_llm_enabled",
        "image_api_reasoning_effort_map",
        "tweet_llm_cli_providers",
        "tweet_llm_cli_models",
        "tweet_llm_cli_efforts",
        "tweet_llm_cli_timeout",
        "skip_circle_images",
        "force_relearn_pattern",
        "site_parsing",
        "oshinagaki_post",
        "cookie_file",
        "pagination",
        "days_before",
        "days_after",
        # GUI の Unlimited OCR 設定は一つの辞書として main.py まで渡す。
        "ocr_config",
    ]
    for key in optional_keys:
        if key in payload and payload[key] not in (None, ""):
            if key == "cookie_file":
                from src.utils.cookie_loader import validate_cookie_file_path

                # main.py は一時作業ディレクトリから起動されるため、相対
                # pathを先にプロジェクトルート基準の絶対pathへ固定する。
                # 検証失敗時は明示pathの自動検出fallbackを許可しない。
                config[key] = str(
                    validate_cookie_file_path(str(payload[key]), project_root)
                )
            elif key in {"grok_bot_root", "grok_bot_python"}:
                bot_path = Path(str(payload[key]))
                config[key] = str(
                    bot_path if bot_path.is_absolute() else (project_root / bot_path).resolve()
                )
            else:
                config[key] = payload[key]

    # 旧版GUI/外部呼び出しがフラットなキーを送る場合も同じ契約へ寄せる。
    # ocr_config が明示されていれば優先し、空の値で既定を壊さない。
    if not isinstance(config.get("ocr_config"), dict):
        flat_ocr_keys = {
            "unlimited_ocr_model": "model",
            "unlimited_ocr_model_path": "model_path",
            "unlimited_ocr_venv": "venv_path",
            "unlimited_ocr_hf_home": "hf_home",
            "unlimited_ocr_revision": "revision",
            "unlimited_ocr_device": "device",
            "unlimited_ocr_mode": "mode",
            "unlimited_ocr_strategy": "strategy",
            "unlimited_ocr_prompt": "prompt",
            "unlimited_ocr_timeout_sec": "timeout_sec",
            "unlimited_ocr_max_length": "max_length",
            "unlimited_ocr_no_repeat_ngram_size": "no_repeat_ngram_size",
            "unlimited_ocr_ngram_window": "ngram_window",
            "unlimited_ocr_temperature": "temperature",
        }
        flat_config = {
            target: payload[source]
            for source, target in flat_ocr_keys.items()
            if source in payload and payload[source] not in (None, "")
        }
        if flat_config:
            config["ocr_config"] = flat_config

    # multi-sourceだけでなくsingle-sourceでも、sourceごとのmap/promptを
    # 実行設定へ接続する。source promptはfrontendでcommon+specificへ展開
    # 済みなので、top-level commonを再度連結しない。optional_keysの
    # top-level反映後に適用して上書きを防ぐ。
    source_settings = _payload_event_source_settings(payload)
    if len(urls) == 1 and source_settings:
        single_source_settings = _event_source_settings_for_url(
            source_settings, urls[0]
        )
        if single_source_settings is not None:
            source_map_urls = single_source_settings.get("map_urls")
            if isinstance(source_map_urls, list):
                config.pop("map_url", None)
                config.pop("map_urls", None)
                if source_map_urls:
                    config["map_url"] = source_map_urls[0]
                    config["map_urls"] = list(source_map_urls)
            if "catalog_additional_prompt" in single_source_settings:
                config["catalog_additional_prompt"] = single_source_settings[
                    "catalog_additional_prompt"
                ]

    return config


def _safe_config_for_result(config: Dict[str, Any]) -> Dict[str, Any]:
    """bridge結果向けに機密pathを含まない設定要約を返す。"""

    path_keys = {
        "path",
        "*_path",
        "output_dir",
        "project_root",
        "cookie_file",
        "hf_home",
        "cache_dir",
        "image",
        "image_path",
        "event_json_path",
        "output_json",
    }
    secret_keys = {
        "api_key",
        "token",
        "password",
        "passwd",
        "secret",
        "authorization",
        "cookie",
    }

    def sanitize(value: Any, key: str = "") -> Any:
        lowered = key.lower()
        if lowered in secret_keys or any(
            lowered.endswith(suffix[1:]) for suffix in path_keys if suffix.startswith("*")
        ):
            if lowered == "cookie_file":
                return "<選択済みCookieファイル>"
            return "<redacted>" if lowered in secret_keys else "<path>"
        if lowered in path_keys:
            return "<選択済みCookieファイル>" if lowered == "cookie_file" else "<path>"
        if isinstance(value, Mapping):
            return {str(child_key): sanitize(child_value, str(child_key)) for child_key, child_value in value.items()}
        if isinstance(value, list):
            return [sanitize(item, key) for item in value]
        if isinstance(value, tuple):
            return [sanitize(item, key) for item in value]
        if isinstance(value, str):
            return _safe_diagnostic_text(value)
        return value

    return sanitize(config)


def _invalidate_coordinate_artifacts(
    output_dir: str | Path,
    *,
    map_number: Optional[int] = None,
    remove_maps: bool = True,
) -> None:
    """現在の座標生成実行に属さない成果物を事前に無効化する。

    ``main.py``/旧生成器は失敗時に ``None`` を返すことがあり、前回の
    ``coordinates_map_N.json`` を今回の結果として誤読してしまう。生成開始前
    に summary と対象 map artifact を削除し、削除できない場合は fail-closed
    にすることで stale/race を GUI 契約へ持ち込まない。
    """

    root = Path(output_dir)
    root.mkdir(parents=True, exist_ok=True)
    paths: set[Path] = {root / "coordinate_generation_summary.json"}
    if remove_maps:
        if map_number is None:
            paths.update(root.glob("coordinates_map_*.json"))
        else:
            paths.add(root / f"coordinates_map_{int(map_number)}.json")
    for path in paths:
        try:
            path.unlink(missing_ok=True)
        except OSError as exc:
            raise RuntimeError(
                f"座標生成成果物を事前無効化できません: {path.name}"
            ) from exc


def _coordinate_artifact_is_current(path: Path, minimum_mtime_ns: Optional[int]) -> bool:
    if minimum_mtime_ns is None:
        return True
    try:
        return path.stat().st_mtime_ns >= minimum_mtime_ns
    except OSError:
        return False


def _collect_coordinate_diagnostics(
    output_dir: str | Path,
    *,
    minimum_mtime_ns: Optional[int] = None,
) -> Dict[str, Any] | None:
    """main.py/auto generator が保存した座標結果をGUI応答へ要約する。

    ``minimum_mtime_ns`` を指定した場合、現在の実行開始前に存在した
    artifactは無視する。summary は新契約をそのまま保持しつつ、旧 JSON は
    stage-aware failure payload へ正規化する。
    """

    root = Path(output_dir)
    summary_path = root / "coordinate_generation_summary.json"
    if summary_path.exists() and _coordinate_artifact_is_current(summary_path, minimum_mtime_ns):
        try:
            summary = json.loads(summary_path.read_text(encoding="utf-8-sig"))
            if isinstance(summary, dict):
                return _normalize_coordinate_summary(summary)
        except (OSError, ValueError, TypeError):
            pass

    files = (
        sorted(root.glob("coordinates_map_*.json"))
        if root.exists()
        else []
    )
    files = [path for path in files if _coordinate_artifact_is_current(path, minimum_mtime_ns)]
    if not files:
        return None
    maps: list[Dict[str, Any]] = []
    for path in files:
        try:
            data = json.loads(path.read_text(encoding="utf-8-sig"))
        except (OSError, ValueError, TypeError) as exc:
            maps.append(
                {
                    "file": _safe_diagnostic_text(path),
                    "status": "failed",
                    "stage": "output",
                    "error": {
                        "code": "coordinate_artifact_invalid",
                        "message": _safe_diagnostic_text(exc),
                    },
                    "ocr": _empty_coordinate_ocr_summary(),
                }
            )
            continue
        if not isinstance(data, dict):
            maps.append(
                {
                    "file": _safe_diagnostic_text(path),
                    "status": "failed",
                    "stage": "output",
                    "error": {
                        "code": "coordinate_artifact_invalid",
                        "message": "結果JSONがobjectではありません",
                    },
                    "ocr": _empty_coordinate_ocr_summary(),
                }
            )
            continue
        grid = data.get("complete_grid")
        failed = (
            str(data.get("status") or "").lower() == "failed"
            or bool(data.get("error"))
            or not isinstance(grid, list)
            or not grid
        )
        if failed:
            maps.append(_normalize_coordinate_failure(data, fallback_map_number=data.get("map_number")))
            continue
        maps.append(
            {
                "file": _safe_diagnostic_text(path),
                "map_number": data.get("map_number"),
                "status": "success",
                "generated_count": len(grid) if isinstance(grid, list) else 0,
                "error": data.get("error"),
                "ocr_diagnostics": _summarize_ocr_diagnostics(data.get("ocr_diagnostics")),
                "ocr": _normalize_coordinate_ocr(data.get("ocr"), data.get("ocr_diagnostics")),
            }
        )
    succeeded = sum(1 for item in maps if item.get("status") == "success")
    return {
        "status": "success" if succeeded == len(maps) else ("partial" if succeeded else "failed"),
        "attempted": len(maps),
        "succeeded": succeeded,
        "failed": len(maps) - succeeded,
        "maps": maps,
    }


def _missing_coordinate_diagnostic() -> Dict[str, Any]:
    """生成器が成果物を残さず終了したときの明示的な fallback。"""

    return {
        "schema_version": 2,
        "status": "failed",
        "stage": "output",
        "error": {
            "code": "coordinate_diagnostic_missing",
            "message": "座標生成の結果artifactが保存されませんでした",
        },
        "ocr": _empty_coordinate_ocr_summary(),
    }


_DIAGNOSTIC_SECRET_RE = re.compile(
    r"(?i)\b(?:api[_-]?key|auth[_-]?token|token|password|passwd|secret|authorization|cookie)\b"
    r"\s*[:=]\s*[^\s,;]+"
)
_DIAGNOSTIC_BEARER_RE = re.compile(r"(?i)\bBearer\s+[^\s,;]+")
_DIAGNOSTIC_TOKEN_RE = re.compile(
    r"(?i)\b(?:sk-[A-Za-z0-9_-]{12,}|gh[pousr]_[A-Za-z0-9_-]{12,}|github_pat_[A-Za-z0-9_-]{12,})"
)
_DIAGNOSTIC_WINDOWS_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_])(?:[A-Za-z]:[\\/]|\\\\)[^\s\"'`;,)\]]+"
)
_DIAGNOSTIC_POSIX_PATH_RE = re.compile(
    r"(?<![A-Za-z0-9_:/])/(?:[^\s\"'`;,)\]]+)"
)
_DIAGNOSTIC_URL_QUERY_KEY_RE = re.compile(
    r"(?i)([?&](?:key|api_key|access_token)=)[^&\s\"']+"
)
_DIAGNOSTIC_COOKIE_FILE_RE = re.compile(
    r"(?i)(Cookieファイルからアカウントを追加:|Cookieファイルの読み込みに失敗:|auth_tokenまたはct0が見つかりません:)\s*[^\s]+"
)


def _redact_diagnostic_text(value: Any) -> str:
    """Boundを適用する前の診断テキストからsecretと絶対パスを除去する。"""
    text = str(value or "")

    def redact_secret(match: re.Match[str]) -> str:
        raw = match.group(0)
        separator = max(raw.find("="), raw.find(":"))
        return f"{raw[: separator + 1] if separator >= 0 else 'secret:'}<redacted>"

    text = _DIAGNOSTIC_SECRET_RE.sub(redact_secret, text)
    text = _DIAGNOSTIC_URL_QUERY_KEY_RE.sub(r"\1<redacted>", text)
    text = _DIAGNOSTIC_COOKIE_FILE_RE.sub(r"\1<account-file>", text)
    text = _DIAGNOSTIC_BEARER_RE.sub("Bearer <redacted>", text)
    text = _DIAGNOSTIC_TOKEN_RE.sub("<redacted-token>", text)
    text = _DIAGNOSTIC_WINDOWS_PATH_RE.sub("<path>", text)
    text = _DIAGNOSTIC_POSIX_PATH_RE.sub("<path>", text)
    return text


def _safe_diagnostic_text(value: Any, *, max_chars: int = 2000) -> str:
    """stderr/stdoutをGUIへ返す前にsecretと絶対パスを除去する。"""
    text = _redact_diagnostic_text(value).strip()
    if len(text) > max_chars:
        return "…" + text[-(max_chars - 1) :]
    return text


def _safe_diagnostic_stream(value: Any) -> str:
    """Redact each line of a subprocess stream before GUI/log propagation."""

    text = str(value or "")
    return "\n".join(_safe_diagnostic_text(line) for line in text.splitlines())


_MAX_PIPELINE_DIAGNOSTIC_CHARS = 24000
_TWITTER_PROCESSING_MARKER = "TWITTER_PROCESSING_RESULT="


class _BoundedDiagnosticLines:
    def __init__(self, max_chars: int = _MAX_PIPELINE_DIAGNOSTIC_CHARS) -> None:
        self._max_chars = max_chars
        self._head: List[str] = []
        self._tail: List[str] = []
        self._head_chars = 0
        self._tail_chars = 0
        self._head_limit = max_chars // 3
        self._tail_limit = max_chars - self._head_limit
        self.total_chars = 0
        self.truncated = False
        self.twitter_processing: Optional[Dict[str, Any]] = None

    def append(self, line: str) -> Optional[str]:
        # 対象別の機械可読summaryは画面ログの行長・全体長制限に含めない。
        if line.startswith(_TWITTER_PROCESSING_MARKER):
            summary = _extract_twitter_processing_result([line])
            if summary is not None:
                self.twitter_processing = _safe_config_for_result(summary)
                return None
        line = _safe_diagnostic_text(line)
        line_chars = len(line) + 1
        self.total_chars += line_chars
        self.truncated = self.total_chars > self._max_chars
        if self._head_chars < self._head_limit:
            self._head.append(line)
            self._head_chars += line_chars
            return line
        self._tail.append(line)
        self._tail_chars += line_chars
        while self._tail and self._tail_chars > self._tail_limit:
            removed = self._tail.pop(0)
            self._tail_chars -= len(removed) + 1
        return line

    def forward(self, line: str) -> None:
        safe_line = self.append(line.rstrip("\r\n"))
        if safe_line is not None:
            sys.stderr.write(safe_line + "\n")
            sys.stderr.flush()

    def lines(self) -> List[str]:
        if not self._head and not self._tail:
            return []
        if self._head_chars + self._tail_chars <= self._max_chars:
            return [*self._head, *self._tail]
        return [
            *self._head,
            f"…<middle truncated total_chars={self.total_chars}>…",
            *self._tail,
        ]


def _bounded_diagnostic_stream(value: Any, *, max_chars: int = _MAX_PIPELINE_DIAGNOSTIC_CHARS) -> str:
    """Keep useful startup and exception-tail context within a fixed budget."""
    text = _redact_diagnostic_text(value).strip()
    if len(text) <= max_chars:
        return text
    marker = f"\n…<truncated total_chars={len(text)}>…\n"
    remaining = max(0, max_chars - len(marker))
    head_size = min(6000, remaining // 3)
    tail_size = remaining - head_size
    return text[:head_size] + marker + text[-tail_size:]


def _pipeline_event_identity(config: Mapping[str, Any]) -> Dict[str, Any]:
    url = str(config.get("url") or "")
    event_name = str(config.get("event_name") or "")
    event_date = str(config.get("event_date") or "")
    material = "\n".join((url, event_date, event_name)).encode("utf-8", errors="replace")
    host = urlsplit(url).hostname or ""
    return {
        "event_key": hashlib.sha256(material).hexdigest()[:16],
        "event_date": event_date or None,
        "source_host": host or None,
    }


def _pipeline_failure_stage(
    stderr_lines: Iterable[str],
    returncode: Any,
    twitter_processing: Optional[Mapping[str, Any]] = None,
) -> Optional[str]:
    lines = list(stderr_lines)
    twitter_result = twitter_processing or _extract_twitter_processing_result(lines)
    if twitter_result and twitter_result.get("status") in {"failed", "partial"}:
        return "twitter_post_processing"
    if returncode in (None, 0):
        return None
    text = "\n".join(lines)
    if "=== Twitter処理を開始します ===" in text or "Starting Twitter processing" in text:
        return "twitter_post_processing"
    if "サークル情報" in text or "circles" in text.lower():
        return "circle_extraction_or_save"
    return "unknown"


def _twitter_account_diagnostic(stderr_lines: Iterable[str]) -> Dict[str, Any]:
    text = "\n".join(stderr_lines)
    loaded = len(re.findall(r"Cookieファイルからアカウントを追加:", text))
    started = "=== Twitter処理を開始します ===" in text or "Starting Twitter processing" in text
    auth_failure = bool(
        re.search(r"(?i)invalid auth|unauthori[sz]ed|account.*(?:locked|disabled)|auth_token.*(?:invalid|expired)|HTTP\s+(?:401|403)", text)
    )
    if auth_failure:
        state = "authentication_failure_observed"
    elif loaded:
        state = "configured_accounts_detected_auth_unconfirmed"
    elif started:
        state = "no_usable_account_detected"
    else:
        state = "not_observed"
    return {"state": state, "configured_account_count": loaded}


def _pipeline_diagnostic_fields(
    config: Mapping[str, Any],
    payload: Mapping[str, Any],
    returncode: Any,
    stdout: Any,
    stderr_lines: Iterable[str],
    *,
    stderr_total_chars: Optional[int] = None,
    stderr_was_truncated: Optional[bool] = None,
    twitter_processing: Optional[Mapping[str, Any]] = None,
) -> Dict[str, Any]:
    safe_stdout = _redact_diagnostic_text(stdout).strip()
    safe_stderr = _redact_diagnostic_text("\n".join(stderr_lines)).strip()
    diagnostic: Dict[str, Any] = {
        "run_id": _safe_diagnostic_text(payload.get("run_id"), max_chars=128) or None,
        "event": _pipeline_event_identity(config),
        "returncode": returncode,
        "failure_stage": _pipeline_failure_stage(stderr_lines, returncode, twitter_processing),
        "stdout_total_chars": len(safe_stdout),
        "stderr_total_chars": stderr_total_chars if stderr_total_chars is not None else len(safe_stderr),
        "stdout_truncated": len(safe_stdout) > _MAX_PIPELINE_DIAGNOSTIC_CHARS,
        "stderr_truncated": (
            stderr_was_truncated
            if stderr_was_truncated is not None
            else len(safe_stderr) > _MAX_PIPELINE_DIAGNOSTIC_CHARS
        ),
        "twitter_auth": _twitter_account_diagnostic(stderr_lines),
    }
    return {
        "stdout": _bounded_diagnostic_stream(safe_stdout),
        "stderr": _bounded_diagnostic_stream(safe_stderr),
        "diagnostic": diagnostic,
    }


def _configured_flag(value: Any) -> bool:
    return bool(str(value or "").strip())


def _as_nonnegative_int(value: Any, default: int = 0) -> int:
    try:
        return max(0, int(value))
    except (TypeError, ValueError, OverflowError):
        return default


def _empty_coordinate_ocr_summary() -> Dict[str, Any]:
    return {
        "attempted": False,
        "runner_started": False,
        "candidate_count": 0,
        "validated_count": 0,
    }


def _venv_public_summary(
    diagnostics: Mapping[str, Any],
    config: Mapping[str, Any],
    last_run: Mapping[str, Any],
    coordinate_ocr: Mapping[str, Any] | None = None,
) -> tuple[Dict[str, Any], Dict[str, Any]]:
    """venv状態を known/unknown のままGUIへ公開する。

    旧 ``configured: bool`` フィールドは互換性のため残す。診断 payload が
    欠落している時は ``configured:false`` を生成せず ``state:unknown`` とする。
    ``runtime_python_available`` が確認済みなら、GUI入力の空欄でも実際に
    使用した default/runtime を configured として扱う。
    """

    coord = coordinate_ocr if isinstance(coordinate_ocr, Mapping) else {}
    source = (
        coord.get("venv_source")
        or last_run.get("venv_source")
        or diagnostics.get("venv_source")
        or config.get("venv_source")
    )
    checked_value = (
        coord.get("runtime_python_checked")
        if "runtime_python_checked" in coord
        else last_run.get("runtime_python_checked")
        if "runtime_python_checked" in last_run
        else diagnostics.get("runtime_python_checked")
    )
    available_value = (
        coord.get("runtime_python_available")
        if "runtime_python_available" in coord
        else last_run.get("runtime_python_available")
        if "runtime_python_available" in last_run
        else diagnostics.get("runtime_python_available")
    )
    checked = bool(checked_value) if checked_value is not None else None
    available = bool(available_value) if available_value is not None else None

    path_present = "venv_path" in config
    raw_path = config.get("venv_path")
    # OCREngine's public config uses ``null`` for an unset path even though it
    # may resolve the repository's default runtime venv.  Treat null as
    # unknown; only an explicit empty string is a deliberate not_configured
    # signal.
    if not path_present or raw_path is None:
        path_configured = None
    elif isinstance(raw_path, str):
        path_configured = bool(raw_path.strip())
    else:
        path_configured = _configured_flag(raw_path)
    explicit_state = coord.get("venv_state") or diagnostics.get("venv_state")
    if explicit_state not in {"configured", "not_configured", "unknown"}:
        explicit_state = None

    if explicit_state:
        state = str(explicit_state)
    elif available is True:
        state = "configured"
    elif path_present and path_configured is False:
        # A present, empty venv_path is a deliberate GUI/config choice. It is
        # different from an artifact that omitted all config diagnostics.
        state = "not_configured"
    elif checked is True and available is False:
        state = "configured"
    elif path_present and path_configured is True:
        state = "configured"
    else:
        state = "unknown"

    # Keep the old exact shape for known configured paths so existing clients do
    # not break; additive details live in the separate ``venv_state`` object.
    if state == "configured" and path_configured is True and not source and checked is None and available is None:
        public = {"configured": True}
    elif state == "configured":
        public = {"configured": True, "state": state}
    elif state == "not_configured":
        public = {"configured": False, "state": state}
    else:
        public = {"configured": None, "state": "unknown"}

    state_details = {
        "state": state,
        "source": _safe_diagnostic_text(source) if source else None,
        "runtime_python_checked": checked,
        "runtime_python_available": available,
    }
    return public, state_details


def _normalize_coordinate_ocr(
    coordinate_ocr: Any,
    legacy_diagnostics: Any = None,
) -> Dict[str, Any]:
    """座標生成のOCR到達情報だけを正規化する（path/secretなし）。"""

    raw = coordinate_ocr if isinstance(coordinate_ocr, Mapping) else {}
    legacy = legacy_diagnostics if isinstance(legacy_diagnostics, Mapping) else {}
    if not raw and legacy:
        raw = legacy.get("ocr") if isinstance(legacy.get("ocr"), Mapping) else {}
    attempted = raw.get("attempted")
    runner_started = raw.get("runner_started")
    if attempted is None:
        attempted = bool(legacy.get("attempted") or legacy.get("last_run"))
    if runner_started is None:
        runner_started = bool(legacy.get("runner_started"))
    return {
        "attempted": bool(attempted),
        "runner_started": bool(runner_started),
        "candidate_count": _as_nonnegative_int(
            raw.get("candidate_count", raw.get("candidates", legacy.get("candidate_count", 0)))
        ),
        "validated_count": _as_nonnegative_int(
            raw.get("validated_count", raw.get("approved_count", legacy.get("validated_count", 0)))
        ),
    }


def _normalize_coordinate_failure(
    raw: Mapping[str, Any],
    *,
    fallback_map_number: Any = None,
) -> Dict[str, Any]:
    """新/旧 failure artifact を一つの安全な機械可読契約へ寄せる。"""

    data = dict(raw)
    raw_error = data.get("error")
    legacy_ocr = data.get("ocr_diagnostics")
    legacy_error = legacy_ocr.get("error") if isinstance(legacy_ocr, Mapping) else None
    if isinstance(raw_error, Mapping):
        code = str(raw_error.get("code") or "unexpected_coordinate_failure")
        message = _safe_diagnostic_text(raw_error.get("message"))
        error: Dict[str, Any] = {
            "code": code,
            "message": message,
        }
        # The v2 contract intentionally keeps the error object minimal.  Raw
        # legacy payloads sometimes attach ``debug``/``traceback``/config
        # fields containing absolute paths or secrets; copying unknown keys
        # here would bypass the OCR redaction boundary below.
    else:
        code = str(
            data.get("error_code")
            or (legacy_error.get("code") if isinstance(legacy_error, Mapping) else "")
            or (raw_error if isinstance(raw_error, str) and raw_error else "")
            or "unexpected_coordinate_failure"
        )
        message = _safe_diagnostic_text(
            data.get("error_message")
            or (legacy_error.get("message") if isinstance(legacy_error, Mapping) else "")
            or (raw_error if isinstance(raw_error, str) else "座標生成に失敗しました")
        )
        error = {"code": code, "message": message}

    stage = str(data.get("stage") or _stage_for_coordinate_error(code))
    map_number = data.get("map_number", fallback_map_number)
    ocr = _normalize_coordinate_ocr(data.get("ocr"), legacy_ocr)
    config = legacy_ocr.get("config") if isinstance(legacy_ocr, Mapping) and isinstance(legacy_ocr.get("config"), Mapping) else {}
    last_run = legacy_ocr.get("last_run") if isinstance(legacy_ocr, Mapping) and isinstance(legacy_ocr.get("last_run"), Mapping) else {}
    diagnostics_for_summary: Mapping[str, Any] = legacy_ocr if isinstance(legacy_ocr, Mapping) else {}
    if ocr.get("attempted") and not diagnostics_for_summary.get("error"):
        diagnostics_for_summary = {
            **diagnostics_for_summary,
            "error": {"code": code, "message": message},
        }
    safe_ocr_diagnostics = _summarize_ocr_diagnostics(
        diagnostics_for_summary, coordinate_ocr=ocr
    )
    venv_public, venv_state = _venv_public_summary(legacy_ocr if isinstance(legacy_ocr, Mapping) else {}, config, last_run, ocr)
    if ocr.get("attempted") and not ocr.get("runner_started"):
        safe_ocr_diagnostics["venv"] = {"configured": None, "state": "unknown"}
        safe_ocr_diagnostics["venv_state"] = {
            "state": "unknown",
            "source": None,
            "runtime_python_checked": None,
            "runtime_python_available": None,
        }
    else:
        safe_ocr_diagnostics["venv"] = venv_public
        safe_ocr_diagnostics["venv_state"] = venv_state
    # New artifacts may intentionally omit verbose OCR diagnostics for input
    # failures.  Preserve the machine-readable failure code in the legacy OCR
    # summary only when OCR was actually attempted; catalog/input failures that
    # stopped before OCR remain ``OCR: 未実行`` in the GUI.
    if ocr.get("attempted"):
        legacy_code = (
            legacy_error.get("code")
            if isinstance(legacy_error, Mapping)
            else None
        )
        legacy_code = legacy_code or {
            "ocr_venv_missing": "venv_missing",
            "ocr_runner_failed": "runner_failed",
            "ocr_runner_timeout": "timeout",
            "ocr_result_invalid": "invalid_result",
            "ocr_inference_failed": "image_inference_failed",
            "ocr_no_numbers": "no_numbers",
        }.get(code, code)
        safe_ocr_diagnostics["error_code"] = str(legacy_code)
        safe_ocr_diagnostics["error_message"] = str(
            legacy_error.get("message")
            if isinstance(legacy_error, Mapping) and legacy_error.get("message")
            else message
        )
    data.update(
        {
            "schema_version": max(2, _as_nonnegative_int(data.get("schema_version"), 0)),
            "status": "failed",
            "stage": stage,
            "error": error,
            "map_number": map_number,
            "ocr": ocr,
            "ocr_diagnostics": safe_ocr_diagnostics,
        }
    )
    if "event_catalog" in data and isinstance(data["event_catalog"], Mapping):
        data["event_catalog"] = dict(data["event_catalog"])
    data.pop("image_path", None)
    data.pop("event_json_path", None)
    data.pop("output_json", None)
    return data


def _normalize_coordinate_summary(summary: Mapping[str, Any]) -> Dict[str, Any]:
    data = dict(summary)
    maps = data.get("maps")
    if isinstance(maps, list):
        normalized_maps: list[Any] = []
        for item in maps:
            if not isinstance(item, Mapping):
                continue
            if str(item.get("status") or "").lower() == "failed" or item.get("error"):
                normalized_maps.append(_normalize_coordinate_failure(item, fallback_map_number=item.get("map_number")))
            else:
                safe = dict(item)
                safe.pop("image_path", None)
                safe.pop("event_json_path", None)
                safe.pop("output_json", None)
                if "ocr_diagnostics" in safe:
                    safe["ocr_diagnostics"] = _summarize_ocr_diagnostics(safe.get("ocr_diagnostics"))
                safe["ocr"] = _normalize_coordinate_ocr(safe.get("ocr"), safe.get("ocr_diagnostics"))
                normalized_maps.append(safe)
        data["maps"] = normalized_maps
    if str(data.get("status") or "").lower() == "failed":
        return _normalize_coordinate_failure(data, fallback_map_number=data.get("map_number"))
    return data


def _stage_for_coordinate_error(code: str) -> str:
    code_map = {
        "event_catalog_empty": "event_catalog",
        "image_read_failed": "input",
        "ocr_runner_failed": "ocr",
        "runner_failed": "ocr",
        "runner_exception": "ocr",
        "venv_missing": "ocr",
        "no_numbers": "ocr",
        "ocr_no_numbers": "ocr",
        "number_validation_failed": "number_validation",
        "number_validation_empty": "number_validation",
        "catalog_geometry_quality_gate_failed": "geometry",
        "calibration_safety_gate_failed": "calibration",
        "coordinate_update_zero": "update",
        "no_matching_circles": "update",
    }
    return code_map.get(str(code), "unknown")


def _summarize_ocr_diagnostics(
    raw: Any,
    *,
    coordinate_ocr: Mapping[str, Any] | None = None,
) -> Dict[str, Any]:
    """OCR診断を機械可読の安全なGUI向け要約へ正規化する。

    runnerのstderrにはモデルロード時のパスや環境変数が混ざる可能性があるため、
    絶対パス/secretは除去し、復旧に必要なcode・returncode・モデル・device・
    専用venv等の設定状態だけを残す。
    """
    diagnostics = raw if isinstance(raw, dict) else {}
    error = diagnostics.get("error") if isinstance(diagnostics.get("error"), dict) else {}
    last_run = diagnostics.get("last_run") if isinstance(diagnostics.get("last_run"), dict) else {}
    config = diagnostics.get("config") if isinstance(diagnostics.get("config"), dict) else {}

    # ``attempted`` means the OCR code path was entered, not that the external
    # OCR runner actually started.  Image/input failures (and venv resolution
    # failures) can therefore carry model/device/config values in the raw
    # diagnostics even though those settings were never exercised.  Keep the
    # reachability facts, but suppress those settings from the GUI-safe summary
    # until ``runner_started`` is true.
    ocr_reach = _normalize_coordinate_ocr(coordinate_ocr, diagnostics)
    runner_not_started = bool(ocr_reach.get("attempted")) and not bool(
        ocr_reach.get("runner_started")
    )

    code = str(error.get("code") or "ocr_diagnostics_unavailable")
    message = _safe_diagnostic_text(error.get("message"))
    returncode = error.get("returncode")
    if not isinstance(returncode, int):
        returncode = None
    model = "" if runner_not_started else _safe_diagnostic_text(last_run.get("model") or config.get("model"))
    revision = "" if runner_not_started else _safe_diagnostic_text(last_run.get("revision") or config.get("revision"))
    device = "" if runner_not_started else _safe_diagnostic_text(last_run.get("device") or config.get("device"))
    mode = "" if runner_not_started else _safe_diagnostic_text(last_run.get("mode") or config.get("mode"))
    strategy = "" if runner_not_started else _safe_diagnostic_text(last_run.get("strategy") or config.get("strategy"))
    if runner_not_started:
        returncode = None
    hints = {
        "cpu_unsupported": "CUDA対応PCでdevice=cuda/autoを使うか、CPU対応モデルへ切り替えてください。",
        "venv_missing": "専用OCR環境をセットアップし、設定画面のPython/venvを確認してください。",
        "runner_failed": "専用OCR環境のPython、モデルファイル、device設定を確認して再実行してください。",
        "runner_exception": "専用OCR環境のPython、モデルファイル、device設定を確認して再実行してください。",
        "image_read_failed": "マップ画像が読み込めません。画像ファイルの存在・形式・権限を確認してください。",
        "timeout": "OCRの入力サイズやtile設定を見直し、専用OCR環境を確認して再実行してください。",
    }
    venv_public, venv_state = _venv_public_summary(diagnostics, config, last_run, coordinate_ocr)
    result = {
        "schema_version": 1,
        "error_code": code,
        "error_message": message,
        "returncode": returncode,
        "stderr": "" if runner_not_started else _safe_diagnostic_text(error.get("stderr")),
        "stdout": "" if runner_not_started else _safe_diagnostic_text(error.get("stdout"), max_chars=1000),
        "model": model,
        "revision": revision,
        "device": device,
        "mode": mode,
        "strategy": strategy,
        "venv": (
            {"configured": None, "state": "unknown"}
            if runner_not_started
            else venv_public
        ),
        "venv_state": (
            {
                "state": "unknown",
                "source": None,
                "runtime_python_checked": None,
                "runtime_python_available": None,
            }
            if runner_not_started
            else venv_state
        ),
        "model_path": (
            {"configured": None}
            if runner_not_started
            else {"configured": _configured_flag(config.get("model_path"))}
        ),
        "hf_home": (
            {"configured": None}
            if runner_not_started
            else {"configured": _configured_flag(config.get("hf_home"))}
        ),
        "recovery_hint": hints.get(code, "OCR設定と入力マップを確認して再実行してください。"),
        "paths_redacted": True,
    }
    result.update(ocr_reach)
    return result


def _job_ping(payload: Dict[str, Any]) -> Dict[str, Any]:
    return {
        "status": "ok",
        "job": "ping",
        "timestamp": _utc_now_iso(),
        "echo": payload,
        "python": sys.executable,
    }


def _job_validate_crawl(payload: Dict[str, Any]) -> Dict[str, Any]:
    """クロール実行前の純粋な入力検証。

    UIはこのjobで表示用の errors/warnings と、実行時にそのまま渡せる
    normalized/plan を取得できます。外部サイト・LLM・Botへは接続しません。
    """

    result = validate_crawl_payload(
        payload,
        require_output_dir=False,
        require_event_date=True,
    )
    normalized = result.get("normalized")
    if result.get("valid") and isinstance(normalized, dict):
        cookie_file = normalized.get("cookie_file")
        if cookie_file not in (None, ""):
            from src.utils.cookie_loader import validate_cookie_file_path

            project_root = Path(
                normalized.get("project_root") or payload.get("project_root") or Path.cwd()
            ).resolve()
            try:
                normalized["cookie_file"] = str(
                    validate_cookie_file_path(str(cookie_file), project_root)
                )
            except (OSError, ValueError) as exc:
                result["valid"] = False
                result["errors"] = [f"Cookieファイルが不正です: {exc}"]
    return {
        "status": "ok" if result.get("valid") else "error",
        "job": "validate_crawl",
        "timestamp": _utc_now_iso(),
        **result,
    }


def _job_list_model_catalog(payload: Dict[str, Any]) -> Dict[str, Any]:
    """プロバイダー API のモデル一覧を取得する（一覧の GET のみ。モデルは呼び出さない）。

    API キーはプロジェクトの `.env`（と既存の環境変数）から読み、戻り値には含めない。
    """
    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    env = dict(os.environ)
    try:
        from dotenv import dotenv_values

        for key, value in dotenv_values(project_root / ".env").items():
            if value:
                env[key] = value
    except (ImportError, OSError):
        pass

    from src.utils.model_catalog import list_model_catalog

    providers = payload.get("providers")
    result = list_model_catalog(
        env=env,
        providers=providers if isinstance(providers, list) else None,
        **({"native_catalog": True} if payload.get("catalog_format") == "candidates_v1" else {}),
    )
    return {
        "status": "ok",
        "job": "list_model_catalog",
        "timestamp": _utc_now_iso(),
        **result,
    }


def _job_probe_grok_search(payload: Dict[str, Any]) -> Dict[str, Any]:
    """Grok API/Build/Botの送信前probeを返す。"""

    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    try:
        from dotenv import load_dotenv

        # probeと実runで同じプロジェクトrootの.envを参照する。値自体は
        # 戻り値へ含めず、既存の環境変数を明示的に上書きしない。
        load_dotenv(project_root / ".env", override=False)
    except (ImportError, OSError):
        pass

    from src.utils.grok_search_modes import check_grok_search_availability

    def merge(base: Mapping[str, Any], overlay: Mapping[str, Any]) -> Dict[str, Any]:
        merged = deepcopy(dict(base))
        for key, value in overlay.items():
            if isinstance(value, Mapping) and isinstance(merged.get(key), Mapping):
                merged[key] = merge(merged[key], value)
            else:
                merged[key] = deepcopy(value)
        return merged

    project_config: Dict[str, Any] = {}
    config_path = project_root / "config.yaml"
    if config_path.is_file():
        try:
            loaded = yaml.safe_load(config_path.read_text(encoding="utf-8"))
            if isinstance(loaded, Mapping):
                project_config = dict(loaded)
        except (OSError, UnicodeError, yaml.YAMLError):
            # Probe is non-fatal; malformed project config will be reported by
            # the actual run/validation job instead of hiding mode availability.
            project_config = {}
    nested = payload.get("crawl_settings")
    probe_config = merge(project_config, nested if isinstance(nested, Mapping) else {})
    probe_config = merge(probe_config, payload)
    probe_config["project_root"] = str(project_root)
    for path_key in ("grok_bot_root", "grok_bot_python"):
        raw_path = probe_config.get(path_key)
        if raw_path:
            bot_path = Path(str(raw_path))
            probe_config[path_key] = str(
                bot_path if bot_path.is_absolute() else (project_root / bot_path).resolve()
            )

    # UIへは常に3方式の可否を返す。選択方式はsettings.modeで示し、
    # 利用可否表示のために未選択方式まで送信せずprobeする。
    probe = check_grok_search_availability(mode=None, config=probe_config)
    return {
        "status": "ok",
        "job": "probe_grok_search",
        "timestamp": _utc_now_iso(),
        **probe,
    }


# 呼び出し側の旧試作名を壊さないためのbridge alias。
_job_check_grok_search = _job_probe_grok_search


def _job_save_crawl_project_config(payload: Dict[str, Any]) -> Dict[str, Any]:
    """既存config.yamlを未知キー保持で更新する。機密値は返さない。"""

    project_root = payload.get("project_root")
    yaml_content = payload.get("yaml_content")
    if not project_root:
        raise ValueError("必須payload項目が不足しています: project_root")
    if not isinstance(yaml_content, str):
        raise ValueError("必須payload項目が不足しています: yaml_content")
    # save_crawl_project_configは意図的にstatusだけを返す。config内容や
    # credentialをbridge応答へエコーしない。
    return save_crawl_project_config(project_root, yaml_content)


def _hidden_process_options() -> Dict[str, int]:
    if os.name != "nt":
        return {}
    return {"creationflags": getattr(subprocess, "CREATE_NO_WINDOW", 0)}


def _job_extract_twitter_catalogs(payload: Dict[str, Any]) -> Dict[str, Any]:
    cmd = _build_extract_command(payload)
    run_cwd = payload.get("project_root")
    sub_env = os.environ.copy()
    sub_env["PYTHONIOENCODING"] = "utf-8"
    completed = subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        cwd=run_cwd,
        env=sub_env,
        **_hidden_process_options(),
    )

    return {
        "status": "ok" if completed.returncode == 0 else "error",
        "job": "extract_twitter_catalogs",
        "timestamp": _utc_now_iso(),
        "returncode": completed.returncode,
        "command": cmd,
        "cwd": run_cwd,
        "stdout": completed.stdout,
        "stderr": completed.stderr,
    }


def _terminate_process_tree(proc: subprocess.Popen[str]) -> None:
    if proc.poll() is not None:
        return

    if os.name == "nt":
        subprocess.run(
            ["taskkill", "/PID", str(proc.pid), "/T", "/F"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            check=False,
            **_hidden_process_options(),
        )
    else:
        proc.terminate()

    try:
        proc.wait(timeout=5)
    except subprocess.TimeoutExpired:
        proc.kill()
        proc.wait(timeout=5)


def _run_main_process(
    project_root: Path,
    main_py: Path,
    config: Dict[str, Any],
    payload: Dict[str, Any],
    run_dir: Path,
) -> Dict[str, Any]:
    run_dir.mkdir(parents=True, exist_ok=True)
    coordinate_started_ns: Optional[int] = None
    if payload.get("regenerate_coordinates"):
        coordinate_started_ns = time.time_ns()
        try:
            _invalidate_coordinate_artifacts(config.get("output_dir"))
        except (OSError, RuntimeError, TypeError, ValueError) as exc:
            failure = _coordinate_failure_response(
                job="run_main_pipeline",
                map_number=1,
                code="coordinate_artifact_invalidation_failed",
                message=_safe_diagnostic_text(exc),
                stage="output",
            )
            failure.update(
                {
                    "returncode": 1,
                    "project_root": str(project_root),
                    "config_used": _safe_config_for_result(config),
                    "stdout": "",
                    "stderr": _safe_diagnostic_text(exc),
                }
            )
            return failure
    config_path = run_dir / "config.yaml"
    config_path.write_text(
        yaml.safe_dump(config, allow_unicode=True), encoding="utf-8"
    )

    cmd = [sys.executable, str(main_py)]
    if payload.get("verbose"):
        cmd.append("--verbose")
    if payload.get("reprocess"):
        cmd.append("--reprocess")
    if payload.get("regenerate_coordinates"):
        cmd.append("--regenerate-coordinates")

    env = os.environ.copy()
    existing_pythonpath = env.get("PYTHONPATH", "")
    env["PYTHONPATH"] = (
        str(project_root)
        if not existing_pythonpath
        else f"{project_root}{os.pathsep}{existing_pythonpath}"
    )

    env["PYTHONIOENCODING"] = "utf-8"
    env["PYTHONUNBUFFERED"] = "1"
    proc = subprocess.Popen(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        cwd=str(run_dir),
        env=env,
        **_hidden_process_options(),
    )

    stderr_lines = _BoundedDiagnosticLines()
    stdout_output = ""
    try:
        if proc.stderr is not None:
            for line in proc.stderr:
                stderr_lines.forward(line)

        stdout_output = (
            proc.stdout.read()
            if proc.stdout is not None
            else ""
        )
        proc.wait()
    finally:
        _terminate_process_tree(proc)

    result = {
        "status": "ok" if proc.returncode == 0 else "error",
        "job": "run_main_pipeline",
        "timestamp": _utc_now_iso(),
        "returncode": proc.returncode,
        "command": [_safe_diagnostic_text(value, max_chars=300) for value in cmd],
        "cwd": "<path>",
        "project_root": "<path>",
        "config_used": _safe_config_for_result(config),
        **_pipeline_diagnostic_fields(
            config,
            payload,
            proc.returncode,
            stdout_output,
            stderr_lines.lines(),
            stderr_total_chars=stderr_lines.total_chars,
            stderr_was_truncated=stderr_lines.truncated,
            twitter_processing=stderr_lines.twitter_processing,
        ),
    }
    _attach_pipeline_processing_results(
        result, stderr_lines.twitter_processing, config["output_dir"], coordinate_started_ns
    )
    return result


def _extract_twitter_processing_result(
    stderr_lines: List[str],
) -> Optional[Dict[str, Any]]:
    for line in reversed(stderr_lines):
        if not line.startswith(_TWITTER_PROCESSING_MARKER):
            continue
        try:
            result = json.loads(line[len(_TWITTER_PROCESSING_MARKER):])
        except (TypeError, json.JSONDecodeError):
            continue
        if isinstance(result, dict):
            return result
    return None


def _attach_pipeline_processing_results(
    result: Dict[str, Any],
    twitter_processing: Optional[Dict[str, Any]],
    output_dir: str | Path,
    coordinate_started_ns: Optional[int],
) -> None:
    if twitter_processing is not None:
        result["twitter_processing"] = twitter_processing
        if result["returncode"] == 0:
            if twitter_processing.get("status") == "failed":
                result["status"] = "error"
            elif twitter_processing.get("status") == "partial":
                result["status"] = "partial"

    if coordinate_started_ns is None:
        result["coordinate_generation"] = {"status": "not_requested", "attempted": 0}
        return

    coordinate_generation = _collect_coordinate_diagnostics(
        output_dir, minimum_mtime_ns=coordinate_started_ns
    )
    result["coordinate_generation"] = coordinate_generation or _missing_coordinate_diagnostic()
    status = result["coordinate_generation"].get("status")
    if status == "failed" and result["returncode"] == 0:
        result["status"] = "error"
        result["returncode"] = 1
        result["stderr"] += "\n座標生成に失敗しました。"
    elif status == "partial" and result["status"] == "ok":
        result["status"] = "partial"
    diagnostic = result["diagnostic"]
    twitter_status = twitter_processing.get("status") if twitter_processing else None
    if status in {"failed", "partial"} and (
        diagnostic.get("failure_stage") is None
        or (coordinate_generation is not None and twitter_status not in {"failed", "partial"})
    ):
        diagnostic["failure_stage"] = "coordinate_generation"


_TWITTER_COUNT_FIELDS = (
    "target_count", "attempted_count", "processed_count", "failed_count", "invalid_url_count",
    "user_lookup_success_count", "tweet_fetch_success_count", "catalog_found_count",
    "no_catalog_found_count", "queue_unavailable_count", "user_lookup_unresolved_count",
    "timeline_unresolved_count", "transport_failure_count", "saved_successful_count", "needs_recheck_count",
    "raw_timeline_post_count", "in_period_post_count", "original_post_count",
    "keyword_candidate_count", "ai_checked_post_count", "ai_filter_call_count",
    "grok_search_call_count", "grok_search_failed_count",
    "catalog_detected_count", "saved_catalog_count", "saved_item_count", "saved_item_image_count",
    "rate_limited_count", "ai_filter_failed_count", "analysis_failed_count",
)


def _aggregate_twitter_processing_results(
    run_results: List[Dict[str, Any]],
) -> Optional[Dict[str, Any]]:
    summaries = [
        result.get("twitter_processing")
        for result in run_results
        if isinstance(result.get("twitter_processing"), dict)
    ]
    if not summaries:
        return None
    statuses = {summary.get("status") for summary in summaries}
    if "partial" in statuses or {"ok", "failed"}.issubset(statuses):
        status = "partial"
    elif "failed" in statuses:
        status = "failed"
    elif "ok" in statuses:
        status = "ok"
    elif "skipped" in statuses:
        status = "skipped"
    else:
        status = "no_targets" if "no_targets" in statuses else "disabled"
    reasons = [str(s["reason"]) for s in summaries if s.get("reason")]
    aggregate = {
        "status": status,
        "reason": "; ".join(dict.fromkeys(reasons)) or None,
    }
    for key in _TWITTER_COUNT_FIELDS:
        if any(key in summary for summary in summaries):
            aggregate[key] = sum(_as_nonnegative_int(summary.get(key)) for summary in summaries)
    windows = []
    for summary in summaries:
        window = summary.get("search_window")
        if isinstance(window, dict) and window not in windows:
            windows.append(window)
    if len(windows) == 1:
        aggregate["search_window"] = windows[0]
    elif windows:
        aggregate["search_windows"] = windows

    for key in ("target_outcomes", "unresolved_targets", "queue_failure_details"):
        if any(isinstance(summary.get(key), list) for summary in summaries):
            aggregate[key] = [
                {**item, "source_result_index": index}
                for index, result in enumerate(run_results)
                if isinstance(result.get("twitter_processing"), dict)
                and isinstance(result["twitter_processing"].get(key), list)
                for item in result["twitter_processing"][key]
                if isinstance(item, dict)
            ]
    return aggregate


def _aggregate_coordinate_generation_results(run_results: List[Dict[str, Any]]) -> Dict[str, Any]:
    summaries = [
        result["coordinate_generation"] for result in run_results
        if isinstance(result.get("coordinate_generation"), dict)
        and result["coordinate_generation"].get("status") != "not_requested"
    ]
    if not summaries:
        return {"status": "not_requested", "attempted": 0}
    statuses = {summary.get("status") for summary in summaries}
    if "partial" in statuses or {"success", "failed"}.issubset(statuses):
        status = "partial"
    elif "failed" in statuses:
        status = "failed"
    else:
        status = "success"
    return {
        "status": status,
        **{
            key: sum(_as_nonnegative_int(summary.get(key)) for summary in summaries)
            for key in ("attempted", "succeeded", "partial", "failed", "total_updated", "total_unresolved")
        },
    }


def _multi_source_result_can_merge(result: Mapping[str, Any], output_dir: Path) -> bool:
    if result["status"] == "ok":
        return True
    if not (output_dir / "event.json").is_file():
        return False
    if result["status"] == "partial":
        return True
    stage = result.get("diagnostic", {}).get("failure_stage")
    coordinates = result.get("coordinate_generation", {})
    coordinate_error = (coordinates.get("error") or {}).get("code")
    if stage == "coordinate_generation" and coordinate_error != "coordinate_diagnostic_missing":
        return True
    # X 処理の全失敗でも、すでに保存した名簿は他ソースの成功分と共に使える。
    return (
        result.get("twitter_processing", {}).get("status") == "failed"
        and stage == "twitter_post_processing"
        and coordinate_error != "coordinate_diagnostic_missing"
    )


def _clear_output_dir(output_dir: Path) -> None:
    from src.utils.output_cleanup import protected_output_entry_names

    output_dir.mkdir(parents=True, exist_ok=True)
    protected_names = protected_output_entry_names(output_dir)
    for item in output_dir.iterdir():
        if item.name in protected_names:
            continue
        if item.is_dir():
            shutil.rmtree(item)
        else:
            item.unlink()


def _copy_referenced_output_file(
    source_dir: Path, dest_dir: Path, value: Any, prefix: str
) -> Any:
    if not isinstance(value, str) or not value.strip():
        return value
    if re.match(r"^[a-z][a-z0-9+.-]*://", value, flags=re.IGNORECASE):
        return value

    raw_path = Path(value)
    src_path = raw_path if raw_path.is_absolute() else source_dir / raw_path
    if not src_path.exists() or not src_path.is_file():
        return value

    safe_name = f"{prefix}{src_path.name}"
    dest_path = dest_dir / safe_name
    counter = 1
    while dest_path.exists():
        safe_name = f"{prefix}{counter}_{src_path.name}"
        dest_path = dest_dir / safe_name
        counter += 1

    shutil.copy2(src_path, dest_path)
    return safe_name


def _first_non_empty(values: List[Any]) -> Any:
    for value in values:
        if value not in (None, ""):
            return value
    return None


def _same_or_first(values: List[Any]) -> Any:
    filtered = [v for v in values if v not in (None, "")]
    if not filtered:
        return None
    unique = []
    for value in filtered:
        if value not in unique:
            unique.append(value)
    return unique[0]


def _merge_multi_event_outputs(
    sources: List[Dict[str, Any]],
    final_output_dir: Path,
    final_event_name: Optional[str] = None,
    execution_metadata: Optional[Mapping[str, Any]] = None,
    processing_metadata: Optional[Mapping[str, Any]] = None,
) -> Dict[str, Any]:
    # 合流前に全sourceを検証し、未完了のJSONで既存の出力を置き換えない。
    source_data = []
    for source in sources:
        event_json = Path(source["output_dir"]) / "event.json"
        data = json.loads(event_json.read_text(encoding="utf-8"))
        if not isinstance(data, dict):
            raise ValueError(f"event.json root must be an object: {event_json.name}")
        if not isinstance(data.get("event") or {}, dict) or not isinstance(data.get("circles") or [], list):
            raise ValueError(f"event.json has an invalid event or circles field: {event_json.name}")
        source_data.append((source, data))
    _clear_output_dir(final_output_dir)

    source_events: List[Dict[str, Any]] = []
    source_urls: List[str] = []
    event_dicts: List[Dict[str, Any]] = []
    merged_maps: List[Dict[str, Any]] = []
    merged_circles: List[Dict[str, Any]] = []
    merged_event_image: Any = None

    for source_index, (source, data) in enumerate(source_data, start=1):
        source_dir = Path(source["output_dir"])
        event = data.get("event") or {}
        circles = data.get("circles") or []
        source_url = str(source["url"])
        source_name = (
            str(event.get("name") or "").strip()
            or str(source.get("name") or "").strip()
            or source_url
        )
        prefix = f"ev{source_index:02d}_"

        raw_source_urls = event.get("source_urls")
        if isinstance(raw_source_urls, list) and raw_source_urls:
            for raw_url in raw_source_urls:
                if isinstance(raw_url, str) and raw_url and raw_url not in source_urls:
                    source_urls.append(raw_url)
        elif source_url not in source_urls:
            source_urls.append(source_url)
        event_dicts.append(event)
        raw_source_events = event.get("source_events")
        if isinstance(raw_source_events, list) and raw_source_events:
            for raw_event in raw_source_events:
                if not isinstance(raw_event, dict):
                    continue
                raw_event_url = str(raw_event.get("url") or "").strip()
                if raw_event_url and any(e.get("url") == raw_event_url for e in source_events):
                    continue
                source_events.append(dict(raw_event))
        else:
            source_events.append(
                {"name": source_name, "url": source_url, "circle_count": len(circles)}
            )

        # event_imageも他の参照画像と同じく最終ディレクトリへコピーする。
        if event.get("event_image"):
            event_image = _copy_referenced_output_file(
                source_dir, final_output_dir, event.get("event_image"), prefix
            )
            if merged_event_image in (None, ""):
                merged_event_image = event_image

        map_number_map: Dict[int, int] = {}
        for event_map in event.get("maps") or []:
            if not isinstance(event_map, dict):
                continue
            original_map_number = int(event_map.get("map_number") or 1)
            map_url = str(event_map.get("url") or "").strip()
            existing_map_number = None
            if map_url:
                for merged_map in merged_maps:
                    if str(merged_map.get("url") or "").strip() == map_url:
                        existing_map_number = int(merged_map.get("map_number") or 1)
                        break
            if existing_map_number is not None:
                map_number_map[original_map_number] = existing_map_number
                continue

            new_map = dict(event_map)
            new_map_number = len(merged_maps) + 1
            new_map["map_number"] = new_map_number
            new_map["filename"] = _copy_referenced_output_file(
                source_dir, final_output_dir, new_map.get("filename"), prefix
            )
            map_number_map[original_map_number] = new_map_number
            merged_maps.append(new_map)

        for circle in circles:
            if not isinstance(circle, dict):
                continue
            merged_circle = dict(circle)
            merged_circle["circle_cut_filename"] = _copy_referenced_output_file(
                source_dir,
                final_output_dir,
                merged_circle.get("circle_cut_filename"),
                prefix,
            )
            item_images = []
            for image in merged_circle.get("item_images") or []:
                if isinstance(image, dict):
                    new_image = dict(image)
                    new_image["path"] = _copy_referenced_output_file(
                        source_dir, final_output_dir, new_image.get("path"), prefix
                    )
                    item_images.append(new_image)
                else:
                    # 旧event.jsonでは item_images が文字列配列のことが
                    # あるため、無効扱いで落とさず参照を維持する。
                    item_images.append(
                        _copy_referenced_output_file(source_dir, final_output_dir, image, prefix)
                    )
            merged_circle["item_images"] = item_images

            if map_number_map and merged_circle.get("map_number") is not None:
                try:
                    original = int(merged_circle["map_number"])
                    merged_circle["map_number"] = map_number_map.get(original, original)
                except (TypeError, ValueError):
                    pass

            circle_source_name = (
                str(merged_circle.get("source_event_name") or "").strip()
                or source_name
            )
            circle_source_url = (
                str(merged_circle.get("source_event_url") or "").strip()
                or source_url
            )
            source_tag = f"併催:{circle_source_name}"
            tags = merged_circle.get("tags")
            if not isinstance(tags, list):
                tags = []
            if source_tag not in tags:
                tags = [*tags, source_tag]
            merged_circle["tags"] = tags
            merged_circle["source_event_name"] = circle_source_name
            merged_circle["source_event_url"] = circle_source_url
            merged_circles.append(merged_circle)

    event_name = final_event_name or " / ".join(e["name"] for e in source_events)
    merged_event = {
        "name": event_name,
        "url": source_urls[0] if source_urls else "",
        "event_url": source_urls[0] if source_urls else "",
        "source_urls": source_urls,
        "source_events": source_events,
        "date": _same_or_first([e.get("date") for e in event_dicts]),
        "venue": _same_or_first([e.get("venue") for e in event_dicts]),
        "organizer": _same_or_first([e.get("organizer") for e in event_dicts]),
        "maps": merged_maps,
        "event_image": merged_event_image,
        "memo": _first_non_empty([e.get("memo") for e in event_dicts])
        or "併催イベント:\n"
        + "\n".join(f"- {e['name']}: {e['url']}" for e in source_events),
        "created_at": _utc_now_iso(),
    }
    if merged_event.get("event_image") in (None, ""):
        merged_event.pop("event_image", None)
    if isinstance(execution_metadata, Mapping):
        for key in (
            "event_sources",
            "event_urls",
            "crawl_data_source_urls",
            "crawl_settings",
            "map_config",
        ):
            value = execution_metadata.get(key)
            if value not in (None, "", [], {}):
                merged_event[key] = deepcopy(value)
    if "event_urls" not in merged_event:
        merged_event["event_urls"] = list(source_urls)

    merged_data = {
        "event": merged_event,
        "circles": merged_circles,
        "metadata": {
            "generated_at": _utc_now_iso(),
            "format_version": "3.0",
            "total_circles": len(merged_circles),
            "source": "multi_event_pipeline",
            "source_urls": source_urls,
            "source_events": source_events,
            **(processing_metadata or {}),
        },
    }
    output_path = final_output_dir / "event.json"
    atomic_write_json(output_path, merged_data)
    return merged_data


def _validated_source_runs(
    payload: Dict[str, Any], urls: List[str]
) -> Optional[List[Dict[str, Any]]]:
    """Rustの実行計画は検証済み入力と同じサイト・設定に限り利用する。"""
    runs = payload.pop("_native_source_runs", None)
    if not isinstance(runs, list) or len(runs) != len(urls) or payload.get("reprocess"):
        return None
    sources = {item["url"]: item for item in payload.get("event_sources") or []}
    if set(sources) != set(urls):
        return None
    for url, run in zip(urls, runs):
        if not isinstance(run, dict) or run.get("url") != url:
            return None
        if run.keys() - {"url", "map_url", "map_urls", "catalog_additional_prompt"}:
            return None
        source = sources[url]
        maps = source.get("map_urls")
        if run.get("map_urls") != maps or run.get("map_url") != (maps[0] if maps else None):
            return None
        if run.get("catalog_additional_prompt") != source.get("catalog_additional_prompt"):
            return None
    return runs


def _job_run_multi_main_pipeline(
    payload: Dict[str, Any], project_root: Path, main_py: Path, urls: List[str]
) -> Dict[str, Any]:
    base_config = _build_main_config(payload)
    final_output_dir = Path(base_config["output_dir"])
    run_results: List[Dict[str, Any]] = []
    source_outputs: List[Dict[str, Any]] = []
    source_runs = _validated_source_runs(payload, urls)
    source_settings = {} if source_runs else _payload_event_source_settings(payload)
    has_event_sources = isinstance(payload.get("event_sources"), list)

    def failure_result() -> Dict[str, Any]:
        result = {
            "status": "error",
            "job": "run_main_pipeline",
            "timestamp": _utc_now_iso(),
            "mode": "multi_event",
            "returncode": run_results[-1]["returncode"] or 1,
            "project_root": str(project_root),
            "config_used": _safe_config_for_result(base_config),
            "source_results": run_results,
            "stdout": "\n".join(str(item.get("stdout", "")) for item in run_results),
            "stderr": "\n".join(str(item.get("stderr", "")) for item in run_results),
            "coordinate_generation": _aggregate_coordinate_generation_results(run_results),
        }
        twitter_processing = _aggregate_twitter_processing_results(run_results)
        if twitter_processing is not None:
            result["twitter_processing"] = twitter_processing
        return result

    with tempfile.TemporaryDirectory(prefix="eventtrail-studio-multi-") as temp_dir:
        temp_dir_path = Path(temp_dir)
        urls_to_crawl = urls

        if payload.get("reprocess") and (final_output_dir / "event.json").exists():
            existing_url = urls[0]
            try:
                existing_data = json.loads(
                    (final_output_dir / "event.json").read_text(encoding="utf-8")
                )
                existing_event = existing_data.get("event") or {}
                existing_source_urls = existing_event.get("source_urls")
                if isinstance(existing_source_urls, list) and existing_source_urls:
                    existing_urls = [
                        str(u).strip() for u in existing_source_urls if str(u).strip()
                    ]
                else:
                    existing_urls = [
                        str(existing_event.get("url") or existing_url).strip()
                    ]
                existing_url = existing_urls[0] if existing_urls else existing_url
            except Exception:
                existing_urls = [existing_url]

            reprocess_payload = dict(payload)
            reprocess_payload["url"] = existing_url
            reprocess_payload.pop("urls", None)
            reprocess_payload.pop("event_urls", None)
            reprocess_payload.pop("event_sources", None)
            reprocess_payload.pop("event_name", None)
            reprocess_payload["output_dir"] = str(final_output_dir)
            reprocess_config = _build_main_config(reprocess_payload)
            reprocess_run_dir = temp_dir_path / "existing_reprocess" / "run"
            reprocess_result = _run_main_process(
                project_root,
                main_py,
                reprocess_config,
                reprocess_payload,
                reprocess_run_dir,
            )
            run_results.append(reprocess_result)
            if not _multi_source_result_can_merge(reprocess_result, final_output_dir):
                return failure_result()

            existing_output = temp_dir_path / "existing_reprocessed" / "output"
            shutil.copytree(final_output_dir, existing_output)
            source_outputs.append({"url": existing_url, "output_dir": str(existing_output)})
            urls_to_crawl = [url for url in urls if url not in existing_urls]

        common = dict(payload)
        for key in ("urls", "event_urls", "event_sources", "event_name", "map_url", "map_urls"):
            common.pop(key, None)
        if has_event_sources:
            common.pop("catalog_additional_prompt", None)
        common["reprocess"] = False
        for index, url in enumerate(urls_to_crawl, start=1):
            source_output = temp_dir_path / f"source_{index:02d}" / "output"
            source_payload = dict(common, url=url)
            if source_runs:
                source_payload.update(source_runs[index - 1])
            elif settings := source_settings.get(url):
                map_urls = settings.get("map_urls")
                if isinstance(map_urls, list) and map_urls:
                    source_payload["map_urls"] = map_urls
                    source_payload["map_url"] = map_urls[0]
                if "catalog_additional_prompt" in settings:
                    source_payload["catalog_additional_prompt"] = settings[
                        "catalog_additional_prompt"
                    ]
            source_payload["output_dir"] = str(source_output)
            source_config = _build_main_config(source_payload)
            run_dir = temp_dir_path / f"source_{index:02d}" / "run"
            result = _run_main_process(
                project_root, main_py, source_config, source_payload, run_dir
            )
            run_results.append(result)
            source_outputs.append({"url": url, "output_dir": str(source_output)})
            if not _multi_source_result_can_merge(result, source_output):
                return failure_result()

        twitter_processing = _aggregate_twitter_processing_results(run_results)
        coordinate_generation = _aggregate_coordinate_generation_results(run_results)
        if twitter_processing and twitter_processing.get("status") == "failed":
            return failure_result()

        merged = _merge_multi_event_outputs(
            source_outputs,
            final_output_dir,
            final_event_name=str(payload.get("event_name") or "").strip() or None,
            execution_metadata={
                key: payload.get(key)
                for key in (
                    "event_sources",
                    "event_urls",
                    "crawl_data_source_urls",
                    "crawl_settings",
                    "map_config",
                )
                if payload.get(key) not in (None, "", [], {})
            },
            processing_metadata={
                "coordinate_generation": coordinate_generation,
                **({"twitter_processing": twitter_processing} if twitter_processing else {}),
            },
        )

    result = {
        "status": (
            "partial"
            if (twitter_processing and twitter_processing.get("status") == "partial")
            or coordinate_generation.get("status") == "partial"
            else "error"
            if coordinate_generation.get("status") == "failed"
            else "ok"
        ),
        "job": "run_main_pipeline",
        "timestamp": _utc_now_iso(),
        "mode": "multi_event",
        "returncode": 0,
        "project_root": str(project_root),
        "config_used": _safe_config_for_result(base_config),
        "source_results": run_results,
        "coordinate_generation": coordinate_generation,
        "merged_circle_count": len(merged.get("circles") or []),
        "merged_source_count": len(merged.get("event", {}).get("source_events") or []),
    }
    # 非0終了時は Rust で finish を通らないので、従来通り診断を返す。
    if source_runs and result["status"] == "ok":
        result["_native_join_logs"] = True
    else:
        for key in ("stdout", "stderr"):
            result[key] = "\n".join(str(r.get(key, "")) for r in run_results)
    if twitter_processing:
        result["twitter_processing"] = twitter_processing
    return result


def _job_run_main_pipeline(payload: Dict[str, Any]) -> Dict[str, Any]:
    """Validate, lock, backup, and run the crawl subprocess."""

    execution_input = dict(payload)
    native_normalized = execution_input.pop("_native_normalized", None) is True
    if execution_input.get("reprocess") and not execution_input.get("event_sources"):
        output_dir_value = execution_input.get("output_dir")
        if output_dir_value:
            saved_event_path = Path(str(output_dir_value)) / "event.json"
            try:
                saved_data = json.loads(saved_event_path.read_text(encoding="utf-8"))
                saved_sources = (saved_data.get("event") or {}).get("event_sources")
                if isinstance(saved_sources, list) and saved_sources:
                    execution_input["event_sources"] = deepcopy(saved_sources)
            except (OSError, UnicodeError, ValueError, TypeError):
                # JSONReprocessor/main will return the authoritative error if
                # the saved event cannot be read.
                pass

    try:
        if (
            native_normalized
            and os.environ.get("EAP_NATIVE_CRAWL") == "1"
            and execution_input.get("reprocess") is False
            and isinstance(execution_input.get("output_dir"), str)
            and execution_input["output_dir"].strip()
            and isinstance(execution_input.get("event_date"), str)
            and execution_input["event_date"].strip()
            and isinstance(execution_input.get("execution_plan"), dict)
            and isinstance(execution_input.get("crawl_settings"), dict)
            and isinstance(execution_input.get("validation_warnings"), list)
            and isinstance(execution_input.get("event_sources"), list)
            and execution_input["event_sources"]
            and execution_input["event_sources"] == execution_input["execution_plan"].get("event_sources")
        ):
            execution_payload = execution_input
        else:
            execution_payload = normalize_crawl_payload(
                execution_input,
                require_output_dir=True,
                # 旧CLIはサイトから開催日を取得できるため、未指定を許可。
                # 明示されたevent_dateの形式はnormalize側で必ず検証する。
                require_event_date=False,
            )
    except CrawlValidationError as exc:
        return {
            "status": "error",
            "job": "run_main_pipeline",
            "timestamp": _utc_now_iso(),
            "returncode": 2,
            "error_code": "invalid_crawl_payload",
            "error": "; ".join(exc.errors),
            "errors": list(exc.errors),
            "warnings": list(exc.warnings),
            "stdout": "",
            "stderr": "; ".join(exc.errors),
        }

    project_root = Path(execution_payload.get("project_root") or Path.cwd()).resolve()
    main_py = project_root / "main.py"
    if not main_py.exists():
        raise FileNotFoundError(f"main.py not found under project_root: {project_root}")

    try:
        from dotenv import load_dotenv

        load_dotenv(project_root / ".env", override=False)
    except (ImportError, OSError):
        pass

    urls = _payload_url_list(execution_payload)
    output_dir = execution_payload.get("output_dir")
    if not output_dir:
        raise ValueError("output_dir is required")

    # 出力ディレクトリ単位で二重実行を防ぐ。バックアップはロックを
    # 取得した後、既存event.json/アセットを一度だけ複製する。
    with crawl_output_lock(str(output_dir)):
        backup_path = (
            create_backup(
                output_dir,
                label="crawl",
                backup_root=project_root / ".local" / "crawl-backups",
            )
            if execution_payload.get("backup")
            else None
        )
        result = _job_run_main_pipeline_impl(
            execution_payload,
            project_root,
            main_py,
            urls,
            backup_path=backup_path,
        )
        return result


def _job_run_main_pipeline_impl(
    execution_payload: Dict[str, Any],
    project_root: Path,
    main_py: Path,
    urls: List[str],
    *,
    backup_path: Optional[Path] = None,
) -> Dict[str, Any]:
    if len(urls) > 1 and not execution_payload.get("reprocess"):
        result = _job_run_multi_main_pipeline(
            execution_payload, project_root, main_py, urls
        )
        if backup_path is not None:
            result["backup"] = {
                "status": "created",
                "path": str(backup_path),
            }
        result["execution_plan"] = execution_payload.get("execution_plan")
        result["validation_warnings"] = execution_payload.get("validation_warnings") or []
        return result

    config = _build_main_config(execution_payload)

    coordinate_started_ns: Optional[int] = None
    if execution_payload.get("regenerate_coordinates"):
        coordinate_started_ns = time.time_ns()
        try:
            _invalidate_coordinate_artifacts(config.get("output_dir"))
        except (OSError, RuntimeError, TypeError, ValueError) as exc:
            failure = _coordinate_failure_response(
                job="run_main_pipeline",
                map_number=1,
                code="coordinate_artifact_invalidation_failed",
                message=_safe_diagnostic_text(exc),
                stage="output",
            )
            failure.update(
                {
                    "returncode": 1,
                    "project_root": str(project_root),
                "config_used": _safe_config_for_result(config),
                    "stdout": "",
                    "stderr": _safe_diagnostic_text(exc),
                }
            )
            return failure

    with tempfile.TemporaryDirectory(prefix="eventtrail-studio-") as temp_dir:
        temp_dir_path = Path(temp_dir)
        config_path = temp_dir_path / "config.yaml"
        config_path.write_text(
            yaml.safe_dump(config, allow_unicode=True), encoding="utf-8"
        )

        cmd = [sys.executable, str(main_py)]
        if execution_payload.get("verbose"):
            cmd.append("--verbose")
        if execution_payload.get("reprocess"):
            cmd.append("--reprocess")
        if execution_payload.get("regenerate_coordinates"):
            cmd.append("--regenerate-coordinates")

        env = os.environ.copy()
        existing_pythonpath = env.get("PYTHONPATH", "")
        env["PYTHONPATH"] = (
            str(project_root)
            if not existing_pythonpath
            else f"{project_root}{os.pathsep}{existing_pythonpath}"
        )

        env["PYTHONIOENCODING"] = "utf-8"
        env["PYTHONUNBUFFERED"] = "1"
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            errors="replace",
            cwd=str(temp_dir_path),
            env=env,
            **_hidden_process_options(),
        )

        # stderrを1行ずつ読んで自身のstderrにリアルタイム転送
        stderr_lines = _BoundedDiagnosticLines()
        stdout_output = ""
        try:
            for line in proc.stderr:
                stderr_lines.forward(line)

            stdout_output = proc.stdout.read()
            proc.wait()
        finally:
            _terminate_process_tree(proc)

        result = {
            "status": "ok" if proc.returncode == 0 else "error",
            "job": "run_main_pipeline",
            "timestamp": _utc_now_iso(),
            "returncode": proc.returncode,
            "command": [_safe_diagnostic_text(value, max_chars=300) for value in cmd],
            "cwd": "<path>",
            "project_root": "<path>",
            "config_used": _safe_config_for_result(config),
            **_pipeline_diagnostic_fields(
                config,
                execution_payload,
                proc.returncode,
                stdout_output,
                stderr_lines.lines(),
                stderr_total_chars=stderr_lines.total_chars,
                stderr_was_truncated=stderr_lines.truncated,
                twitter_processing=stderr_lines.twitter_processing,
            ),
        }
        _attach_pipeline_processing_results(
            result, stderr_lines.twitter_processing, config["output_dir"], coordinate_started_ns
        )
        result["execution_plan"] = execution_payload.get("execution_plan")
        result["validation_warnings"] = execution_payload.get("validation_warnings") or []
        if backup_path is not None:
            result["backup"] = {
                "status": "created",
                "path": str(backup_path),
            }
        return result


def _standalone_reprocess_target(payload: Dict[str, Any], json_path: Path) -> Dict[str, Any]:
    """単体 CLI の従来入力を読み込んで照合する。"""
    if not json_path.exists():
        raise FileNotFoundError(f"event.json not found: {json_path}")
    data, fingerprint = _load_event_json_snapshot(json_path)
    circles = data.get("circles", [])
    idx = int(payload["circle_index"])
    if idx < 0 or idx >= len(circles):
        raise ValueError(f"circle_index out of range: {idx} (circles={len(circles)})")
    identity = payload.get("circle_identity") or {}
    if not any(
        str(identity.get(key) or "").strip()
        for key in ("name", "penname", "space", "hall")
    ):
        identity = {}
    if identity and not _matches_circle_identity(circles[idx], identity):
        raise ValueError(
            f"circle_identity does not match requested circle_index: index={idx}"
        )
    return {
        "circle": circles[idx],
        "identity": identity,
        "fingerprint": fingerprint,
        "event_name": (data.get("event") or {}).get("name", ""),
    }


def _deadline_error_response(
    payload: Dict[str, Any],
    exc: ReprocessDeadlineExceeded,
    run_id: Any = None,
) -> Dict[str, Any]:
    response: Dict[str, Any] = {
        "status": "error",
        "job": "reprocess_circle_from_post",
        "timestamp": _utc_now_iso(),
        "error_code": "deadline_exceeded",
        "error": "reprocess deadline exceeded",
        "stage": exc.stage or "python.job",
        "timeout": True,
    }
    if payload.get("event_json"):
        response["event_json"] = str(payload["event_json"])
    if payload.get("circle_index") is not None:
        response["circle_index"] = payload["circle_index"]
    if run_id is not None:
        response["run_id"] = run_id
    return response


def _job_reprocess_circle_from_post(payload: Dict[str, Any]) -> Dict[str, Any]:
    run_id = payload.get("run_id")
    trace = payload.get("trace")
    if not callable(trace) and not isinstance(trace, list):
        trace = None
    deadline = ReprocessDeadline.from_timeout_ms(
        payload.get("reprocess_deadline_ms"),
        default_ms=POST_REPROCESS_WORK_BUDGET_MS,
        maximum_ms=POST_REPROCESS_WORK_BUDGET_MS,
    )
    try:
        with trace_stage(run_id, "python.job", trace):
            return _job_reprocess_circle_from_post_impl(
                payload,
                run_id=run_id,
                trace=trace,
                deadline=deadline,
            )
    except ReprocessDeadlineExceeded as exc:
        return _deadline_error_response(payload, exc, run_id=run_id)


def _job_reprocess_circle_from_post_impl(
    payload: Dict[str, Any],
    *,
    run_id: Any = None,
    trace: Any = None,
    deadline: Optional[ReprocessDeadline] = None,
) -> Dict[str, Any]:
    """特定サークルをXポストURLから再処理する。

    Required payload:
        event_json: event.jsonのパス
        circle_index: 対象サークルのindex (circles配列内)
        post_url: X/TwitterのポストURL (例: https://x.com/user/status/1234567890)
        output_dir: 画像保存先ディレクトリ (通常はイベントディレクトリ)

    Optional payload:
        project_root, model, image_llm_provider,
        catalog_additional_prompt, event_date, reprocess_deadline_ms
    """
    if deadline is not None:
        deadline.require_time(stage="python.job")
    import re

    event_json = payload.get("event_json")
    circle_index = payload.get("circle_index")
    post_url = payload.get("post_url")
    output_dir = payload.get("output_dir")

    for key, val in [
        ("event_json", event_json),
        ("post_url", post_url),
        ("output_dir", output_dir),
    ]:
        if not val:
            raise ValueError(f"Missing required payload field: {key}")
    if circle_index is None:
        raise ValueError("Missing required payload field: circle_index")

    native = os.environ.get("EAP_NATIVE_REPROCESS") == "1"
    if not native:
        match = re.search(r"(?:twitter\.com|x\.com)/[^/]+/status(?:es)?/(\d+)", str(post_url))
        if not match:
            raise ValueError(f"Invalid post URL (tweet_id not found): {post_url}")
        tweet_id = match.group(1)

    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    proj_str = str(project_root)
    if proj_str not in sys.path:
        sys.path.insert(0, proj_str)

    # .envをロード（APIキー用）
    try:
        from dotenv import load_dotenv
        load_dotenv(project_root / ".env")
    except ImportError:
        pass

    json_path = Path(event_json)
    target = payload["_native_reprocess"] if native else _standalone_reprocess_target(
        payload, json_path
    )
    idx = int(circle_index)
    circle_dict = target["circle"]
    if not native:
        base_circle = deepcopy(circle_dict)

    # Circleオブジェクト構築（更新対象フィールドのみ）
    from src.models import Circle, ItemImage
    from src.processors.twitter_post_processor import TwitterPostProcessor, TwitterConfig
    import asyncio

    circle_obj = Circle(
        name=circle_dict.get("name", ""),
        penname=circle_dict.get("penname"),
        space=circle_dict.get("space"),
        hall=circle_dict.get("hall"),
        twitter_url=circle_dict.get("twitter_url"),
        items=list(circle_dict.get("items", [])),
        memo=circle_dict.get("memo", "") or "",
        existing_only_status=circle_dict.get("existing_only_status"),
        absence_status=circle_dict.get("absence_status"),
        catalog_status=circle_dict.get("catalog_status"),
    )
    # item_imagesはdict→ItemImageに変換
    for img_dict in circle_dict.get("item_images", []) or []:
        if isinstance(img_dict, dict) and img_dict.get("path"):
            circle_obj.item_images.append(
                ItemImage(path=img_dict["path"], source=img_dict.get("source", "unknown"))
            )

    twitter_config = TwitterConfig({
        "enabled": True,
        "catalog_verification_mode": "compact",
        "direct_post_text_fallback_only": True,
        "model": payload.get("model") or DEFAULT_TEXT_PRIMARY_MODEL,
        "text_llm_provider": payload.get("text_llm_provider")
        or DEFAULT_TEXT_PRIMARY_PROVIDER,
        "text_llm_cli_models": payload.get("text_llm_cli_models", {}),
        "text_llm_cli_efforts": payload.get("text_llm_cli_efforts", {}),
        "text_fallback_llm_provider": payload.get("text_fallback_llm_provider")
        or DEFAULT_TEXT_FALLBACK_PROVIDER,
        "text_fallback_llm_model": payload.get("text_fallback_llm_model")
        or DEFAULT_TEXT_FALLBACK_MODEL,
        "text_fallback_llm_effort": payload.get("text_fallback_llm_effort")
        or DEFAULT_TEXT_FALLBACK_EFFORT,
        "text_fallback_llm_enabled": payload.get(
            "text_fallback_llm_enabled", True
        ),
        "output_dir": output_dir,
        "image_llm_provider": payload.get("image_llm_provider")
        or DEFAULT_IMAGE_PRIMARY_PROVIDER,
        "image_llm_model": payload.get("image_llm_model")
        or DEFAULT_IMAGE_PRIMARY_MODEL,
        "image_llm_effort": payload.get("image_llm_effort")
        or DEFAULT_IMAGE_PRIMARY_EFFORT,
        "image_fallback_llm_provider": payload.get(
            "image_fallback_llm_provider"
        ) or DEFAULT_IMAGE_FALLBACK_PROVIDER,
        "image_fallback_llm_model": payload.get("image_fallback_llm_model")
        or DEFAULT_IMAGE_FALLBACK_MODEL,
        "image_fallback_llm_effort": payload.get("image_fallback_llm_effort")
        or DEFAULT_IMAGE_FALLBACK_EFFORT,
        "image_fallback_llm_enabled": payload.get(
            "image_fallback_llm_enabled", True
        ),
        "image_api_reasoning_effort_map": payload.get(
            "image_api_reasoning_effort_map", {}
        ),
        "oshinagaki_post": payload.get("oshinagaki_post"),
        "tweet_llm_cli_providers": payload.get("tweet_llm_cli_providers", []),
        "tweet_llm_cli_models": payload.get(
            "tweet_llm_cli_models",
            {"codex": "gpt-5.3-codex"},
        ),
        "tweet_llm_cli_efforts": payload.get("tweet_llm_cli_efforts", {}),
        "tweet_llm_cli_timeout": payload.get("tweet_llm_cli_timeout", 900),
        "api_reasoning_effort": payload.get(
            "api_reasoning_effort", DEFAULT_TEXT_PRIMARY_EFFORT
        ),
        "api_reasoning_effort_map": payload.get("api_reasoning_effort_map", {}),
        "catalog_additional_prompt": payload.get("catalog_additional_prompt", ""),
        "event_date": payload.get("event_date"),
    })
    processor = TwitterPostProcessor(twitter_config)

    event_name = target["event_name"]

    async def _run() -> Dict[str, bool]:
        before_images = [
            (img.path, img.source)
            for img in circle_obj.item_images
        ]
        with trace_stage(run_id, "processor.direct_post", trace):
            if deadline is not None:
                deadline.require_time(stage="processor.direct_post")
            processor_kwargs: Dict[str, Any] = {
                "use_text_detail": True,
            }
            if deadline is not None and supports_keyword(
                processor.process_circle_from_post_url,
                "deadline",
            ):
                processor_kwargs["deadline"] = deadline
            updated = await call_with_optional_trace(
                processor.process_circle_from_post_url,
                circle_obj,
                post_url,
                event_name,
                **processor_kwargs,
                run_id=run_id,
                trace=trace,
            )
            if deadline is not None:
                deadline.require_time(stage="processor.direct_post")
        after_images = [
            (img.path, img.source)
            for img in circle_obj.item_images
        ]
        return {
            "updated": bool(updated),
            "image_updated": before_images != after_images,
        }

    run_result = asyncio.run(_run())
    if deadline is not None:
        deadline.require_time(stage="processor.direct_post")
    success = bool(run_result.get("updated"))

    # A processor that completed without producing a usable update is a
    # bridge failure, not a successful run with a memo-only patch.  Keep the
    # whole result process-local and let the frontend leave live event.json
    # untouched on this path.
    if not success:
        response: Dict[str, Any] = {
            "status": "error",
            "job": "reprocess_circle_from_post",
            "timestamp": _utc_now_iso(),
            "error_code": "processor_no_update",
            "error": "ポストから反映可能なサークル情報を取得できませんでした",
            "stage": "processor.direct_post",
            "event_json": str(json_path),
            "circle_index": idx,
            "requested_circle_index": idx,
        }
        if run_id is not None:
            response["run_id"] = run_id
        return response

    if native:
        with trace_stage(run_id, "python.return", trace):
            if deadline is not None:
                deadline.require_time(stage="python.return")
            return {
                "status": "ok",
                "job": "reprocess_circle_from_post",
                "timestamp": _utc_now_iso(),
                "_native_result": {
                    "items": list(circle_obj.items),
                    "item_images": [
                        {"path": img.path, "source": img.source}
                        for img in circle_obj.item_images
                    ],
                    "catalog_status": circle_obj.catalog_status,
                    "existing_only_status": circle_obj.existing_only_status,
                    "absence_status": circle_obj.absence_status,
                    "memo": circle_obj.memo,
                    "image_updated": run_result["image_updated"],
                },
            }

    # 更新結果だけを返す。desktop sessionが最新event.jsonへidentity patchを
    # native atomic saveするため、このworkerはlive event.jsonを書き換えない。
    circle_patch: Dict[str, Any] = {}
    if success or circle_obj.items or circle_obj.catalog_status or circle_obj.existing_only_status:
        circle_patch["items"] = list(circle_obj.items)
        if circle_obj.catalog_status:
            circle_patch["catalog_status"] = circle_obj.catalog_status
        if circle_obj.existing_only_status or circle_obj.existing_only_status != circle_dict.get("existing_only_status"):
            circle_patch["existing_only_status"] = circle_obj.existing_only_status
        # item_imagesはdictに直す（新規追加分のみ置換ではなく、既存と合体しても良いが
        # 「そのポストで差し替え」の意図を踏まえ item_imagesは新規結果で置換）
        if circle_obj.item_images:
            circle_patch["item_images"] = [
                {"path": img.path, "source": img.source} for img in circle_obj.item_images
            ]

    if circle_obj.absence_status != circle_dict.get("absence_status"):
        circle_patch["absence_status"] = circle_obj.absence_status

    # memoにポストURLを追記（成功したrunだけ。失敗runはpatchを返さない）
    existing_memo = circle_dict.get("memo", "") or ""
    result_memo = circle_obj.memo or existing_memo
    if post_url not in result_memo:
        result_memo = (result_memo + "\n" + post_url) if result_memo else post_url
    if result_memo != existing_memo:
        circle_patch["memo"] = result_memo

    if deadline is not None:
        deadline.require_time(stage="python.return")
    _apply_missing_circle_cut_from_catalog(
        project_root,
        output_dir,
        circle_dict,
        circle_patch,
    )
    if deadline is not None:
        deadline.require_time(stage="python.return")
    updated_circle = dict(circle_dict)
    updated_circle.update(circle_patch)

    with trace_stage(run_id, "python.return", trace):
        if deadline is not None:
            deadline.require_time(stage="python.return")
        response = {
            "status": "ok",
            "job": "reprocess_circle_from_post",
            "timestamp": _utc_now_iso(),
            "event_json": str(json_path),
            "circle_index": idx,
            "requested_circle_index": idx,
            "circle_identity": target["identity"],
            "base_circle": base_circle,
            "base_fingerprint": target["fingerprint"],
            "circle_patch": circle_patch,
            "circle_name": updated_circle.get("name", ""),
            "tweet_id": tweet_id,
            "post_url": post_url,
            "image_updated": bool(run_result.get("image_updated")),
            "items_count": len(updated_circle.get("items", [])),
            "updated_circle": updated_circle,
        }
        if run_id is not None:
            response["run_id"] = run_id
        return response


def _job_reprocess_circle_from_image(payload: Dict[str, Any]) -> Dict[str, Any]:
    """特定サークルをローカルおしながき画像から再処理する。"""

    event_json = payload.get("event_json")
    circle_index = payload.get("circle_index")
    image_path = payload.get("image_path")
    image_filename = payload.get("image_filename")
    native = os.environ.get("EAP_NATIVE_REPROCESS") == "1"

    for key, val in [
        ("event_json", event_json),
        ("image_path", image_path),
    ]:
        if not val:
            raise ValueError(f"Missing required payload field: {key}")
    if circle_index is None:
        raise ValueError("Missing required payload field: circle_index")

    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    proj_str = str(project_root)
    if proj_str not in sys.path:
        sys.path.insert(0, proj_str)

    try:
        from dotenv import load_dotenv
        load_dotenv(project_root / ".env")
    except ImportError:
        pass

    json_path = Path(event_json)
    local_image_path = Path(str(image_path))
    if not native:
        if not local_image_path.exists():
            raise FileNotFoundError(f"image file not found: {local_image_path}")
        if not image_filename:
            image_filename = local_image_path.name
        target = _standalone_reprocess_target(payload, json_path)

    from src.utils.catalog_image_analyzer import CatalogImageAnalyzer
    from src.utils.llm_attempts import api_models_from_attempts, build_image_llm_attempts

    image_attempts = build_image_llm_attempts(
        payload.get("image_llm_provider") or DEFAULT_IMAGE_PRIMARY_PROVIDER,
        payload.get("image_llm_model") or DEFAULT_IMAGE_PRIMARY_MODEL,
        payload.get("image_llm_effort") or DEFAULT_IMAGE_PRIMARY_EFFORT,
        payload.get("image_fallback_llm_provider") or DEFAULT_IMAGE_FALLBACK_PROVIDER,
        payload.get("image_fallback_llm_model") or DEFAULT_IMAGE_FALLBACK_MODEL,
        payload.get("image_fallback_llm_effort") or DEFAULT_IMAGE_FALLBACK_EFFORT,
        payload.get("image_fallback_llm_enabled", True),
    )
    has_image_cli = any(attempt.get("kind") == "cli" for attempt in image_attempts)
    analyzer = CatalogImageAnalyzer(
        model=api_models_from_attempts(image_attempts),
        use_cli=has_image_cli,
        api_reasoning_effort=payload.get("image_llm_effort")
        or DEFAULT_IMAGE_PRIMARY_EFFORT,
        api_reasoning_effort_map=payload.get("image_api_reasoning_effort_map", {}),
        attempts=image_attempts,
    )

    detected_items = analyzer.analyze_catalog_items(local_image_path) or []
    if native:
        return {
            "status": "ok",
            "job": "reprocess_circle_from_image",
            "timestamp": _utc_now_iso(),
            "_native_result": {"detected_items": detected_items},
        }

    idx = int(circle_index)
    circle_dict = target["circle"]
    base_circle = deepcopy(circle_dict)
    existing_items = list(circle_dict.get("items", []) or [])
    previous_images = list(circle_dict.get("item_images", []) or [])
    for item in detected_items:
        if isinstance(item, dict) and not item.get("image"):
            item["image"] = image_filename

    merged_items = _merge_catalog_items(existing_items, detected_items)
    circle_patch: Dict[str, Any] = {
        "items": merged_items,
        "item_images": [{"path": image_filename, "source": "local"}],
        "catalog_status": "confirmed" if detected_items else "no_extractable_items",
    }

    _apply_missing_circle_cut_from_catalog(
        project_root,
        str(local_image_path.parent),
        circle_dict,
        circle_patch,
    )
    updated_circle = dict(circle_dict)
    updated_circle.update(circle_patch)

    image_updated = previous_images != circle_patch["item_images"]
    return {
        "status": "ok",
        "job": "reprocess_circle_from_image",
        "timestamp": _utc_now_iso(),
        "event_json": str(json_path),
        "circle_index": idx,
        "requested_circle_index": idx,
        "circle_identity": target["identity"],
        "base_circle": base_circle,
        "base_fingerprint": target["fingerprint"],
        "circle_patch": circle_patch,
        "circle_name": updated_circle.get("name", ""),
        "image_filename": image_filename,
        "image_path": str(local_image_path),
        "image_updated": image_updated,
        "detected_items_count": len(detected_items),
        "items_count": len(updated_circle.get("items", [])),
        "updated_circle": updated_circle,
    }


def _job_load_event_json(payload: Dict[str, Any]) -> Dict[str, Any]:
    event_json = payload.get("event_json")
    if not event_json:
        raise ValueError("Missing required payload field: event_json")

    path = Path(event_json)
    if not path.exists():
        raise FileNotFoundError(f"event.json not found: {path}")

    data = json.loads(path.read_text(encoding="utf-8"))

    return {
        "status": "ok",
        "job": "load_event_json",
        "timestamp": _utc_now_iso(),
        "event_json": str(path),
        "data": data,
    }


def _job_save_event_json(payload: Dict[str, Any]) -> Dict[str, Any]:
    event_json = payload.get("event_json")
    data = payload.get("data")
    if not event_json:
        raise ValueError("Missing required payload field: event_json")
    if data is None:
        raise ValueError("Missing required payload field: data")

    path = Path(event_json)
    expected_fingerprint = payload.get("expected_fingerprint")
    expected_sha256 = payload.get("expected_sha256")
    backup_path_value = payload.get("backup_path")
    original_bytes: Optional[bytes] = None
    original_sha256: Optional[str] = None

    if expected_fingerprint is not None or expected_sha256 is not None:
        if not path.is_file():
            raise FileNotFoundError(f"event.json not found: {path}")
        original_bytes = path.read_bytes()
        actual_fingerprint = _event_file_fingerprint(path, original_bytes)
        actual_sha256 = hashlib.sha256(original_bytes).hexdigest()
        if expected_fingerprint is not None:
            if not isinstance(expected_fingerprint, Mapping):
                raise ValueError("expected_fingerprint must be an object")
            fingerprint_keys = (
                "modified_ms",
                "modified_ns",
                "file_size",
                "content_hash",
            )
            provided_keys = [
                key for key in fingerprint_keys if key in expected_fingerprint
            ]
            if not provided_keys or any(
                expected_fingerprint[key] != actual_fingerprint[key]
                for key in provided_keys
            ):
                raise ValueError("event.json fingerprint conflict")
        if expected_sha256 is not None:
            expected_digest = str(expected_sha256).strip().lower()
            if not re.fullmatch(r"[0-9a-f]{64}", expected_digest):
                raise ValueError("expected_sha256 must be a SHA-256 digest")
            if actual_sha256 != expected_digest:
                raise ValueError("event.json SHA-256 conflict")
        original_sha256 = actual_sha256

    if backup_path_value is not None:
        if original_bytes is None or original_sha256 is None:
            raise ValueError("backup_path requires expected_fingerprint or expected_sha256")
        project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
        local_root = (project_root / ".local").resolve()
        backup_path = Path(backup_path_value).resolve()
        if backup_path == path.resolve() or local_root not in backup_path.parents:
            raise ValueError("backup_path must be a separate file under project .local")
        backup_path.parent.mkdir(parents=True, exist_ok=True)
        try:
            with backup_path.open("xb") as backup_file:
                backup_file.write(original_bytes)
                backup_file.flush()
                os.fsync(backup_file.fileno())
        except FileExistsError as exc:
            raise FileExistsError("event.json backup already exists") from exc
        if hashlib.sha256(backup_path.read_bytes()).hexdigest() != original_sha256:
            raise OSError("event.json backup verification failed")

    if original_bytes is not None:
        if not path.is_file() or path.read_bytes() != original_bytes:
            raise ValueError("event.json changed during guarded save")
    _write_json_atomic(path, data)
    saved_bytes = path.read_bytes()
    saved_data = json.loads(saved_bytes.decode("utf-8"))
    if saved_data != data:
        raise OSError("event.json readback did not match saved data")

    circle_count = len(data.get("circles", []))
    return {
        "status": "ok",
        "job": "save_event_json",
        "timestamp": _utc_now_iso(),
        "event_json": str(path),
        "saved_circles": circle_count,
        "modified_fingerprint": _event_file_fingerprint(path, saved_bytes),
        "sha256": hashlib.sha256(saved_bytes).hexdigest(),
        "backup_sha256": original_sha256 if backup_path_value is not None else None,
    }


def _circle_cut_cohort_fingerprint(circles: List[Mapping[str, Any]]) -> str:
    """Match the accepted browser/event order digest without exposing identities."""
    normalized = [
        unicodedata.normalize(
            "NFKC",
            str(circle.get("space") or "").strip()
            + "\t"
            + str(circle.get("name") or "").strip(),
        ).lower()
        for circle in circles
    ]
    payload = "\n".join(normalized).encode("utf-16le")
    fnv = 2166136261
    djb2a = 5381
    for byte in payload:
        fnv = ((fnv ^ byte) * 16777619) & 0xFFFFFFFF
        djb2a = ((djb2a * 33) ^ byte) & 0xFFFFFFFF
    return f"{fnv:08x}{djb2a:08x}"


def _circle_cut_candidate_mapping_fingerprint(
    circles: List[Mapping[str, Any]], candidate_assignments: List[Mapping[str, Any]]
) -> str:
    """Bind candidate order, source position, circle identity, and image hash."""
    rows = []
    for assignment in candidate_assignments:
        index = assignment.get("circle_index")
        if not isinstance(index, int) or index < 0 or index >= len(circles):
            raise ValueError("circle-cut candidate mapping index is invalid")
        circle = circles[index]
        identity = unicodedata.normalize(
            "NFKC",
            str(circle.get("space") or "").strip()
            + "\t"
            + str(circle.get("name") or "").strip(),
        ).lower()
        rows.append(
            "\t".join(
                str(value)
                for value in (
                    assignment.get("candidate_order"),
                    assignment.get("source_page_index"),
                    assignment.get("source_index"),
                    index,
                    hashlib.sha256(identity.encode("utf-16le")).hexdigest(),
                    str(assignment.get("image_sha256") or "").lower(),
                )
            )
        )
    return hashlib.sha256("\n".join(rows).encode("utf-8")).hexdigest()


def _circle_identity_sha256(circle: Mapping[str, Any]) -> str:
    identity = unicodedata.normalize(
        "NFKC",
        str(circle.get("space") or "").strip()
        + "\t"
        + str(circle.get("name") or "").strip(),
    ).lower()
    return hashlib.sha256(identity.encode("utf-16le")).hexdigest()


def _same_resolved_path(left: Path, right: Path) -> bool:
    try:
        return left.resolve() == right.resolve()
    except OSError:
        return False


def _has_explicit_circle_cut_choice(
    circle: Mapping[str, Any],
    *,
    existing_path: Path,
    event_dir: Path,
) -> Optional[str]:
    """Return a grounded retained-choice reason for an existing event image."""
    declared_source = str(
        circle.get("circle_cut_source") or circle.get("circle_cut_provenance") or ""
    ).strip().casefold()
    if declared_source in {"manual", "user", "local"}:
        return "preserved_by_explicit_manual_choice"

    confirmed_catalog = circle.get("catalog_status") == "confirmed"
    for item in circle.get("item_images") or []:
        if isinstance(item, Mapping):
            item_ref = str(item.get("path") or "").strip()
            source = str(item.get("source") or "").strip().casefold()
        else:
            item_ref = str(item or "").strip()
            source = ""
        if not item_ref:
            continue
        item_path = Path(item_ref)
        if not item_path.is_absolute():
            item_path = event_dir / item_path
        if not _same_resolved_path(item_path, existing_path):
            continue
        if source in {"manual", "user", "local"}:
            return "preserved_by_explicit_manual_choice"
        if confirmed_catalog and source in {"twitter", "catalog"}:
            return "preserved_by_confirmed_catalog"
    return None


def _canonical_default_cut_sha256(
    circle: Mapping[str, Any],
    *,
    circle_master_data: Optional[Mapping[str, Any]],
    default_cuts_dir: Optional[Path],
) -> Optional[str]:
    if not isinstance(circle_master_data, Mapping) or default_cuts_dir is None:
        return None
    master_circles = circle_master_data.get("circles")
    if not isinstance(master_circles, Mapping):
        return None
    entry = master_circles.get(str(circle.get("name") or ""))
    if not isinstance(entry, Mapping):
        return None
    default_cut = str(entry.get("default_cut") or "").strip()
    if not default_cut:
        return None
    relative_path = Path(default_cut)
    if relative_path.is_absolute() or ".." in relative_path.parts:
        return None
    cuts_root = default_cuts_dir.resolve()
    source_path = (cuts_root / relative_path).resolve()
    if cuts_root not in source_path.parents or not source_path.is_file():
        return None
    return hashlib.sha256(source_path.read_bytes()).hexdigest()


def _apply_verified_circle_cut_cohort_updates(
    event_data: Dict[str, Any],
    *,
    event_dir: Path,
    event_key: str,
    expected_event_key: str,
    expected_cohort_fingerprint: str,
    expected_candidate_mapping_fingerprint: str,
    ordered_candidate_sha256: str,
    source_host: str,
    expected_source_host: str,
    source_url_sha256: str,
    expected_source_url_sha256: str,
    image_manifest_sha256: str,
    expected_image_manifest_sha256: str,
    samples: List[Dict[str, Any]],
    candidate_assignments: List[Dict[str, Any]],
    candidate_count: int,
    model_call_count: int,
    defaulted_count: int,
    assignment_projection_count: int,
    circle_master_data: Optional[Mapping[str, Any]] = None,
    default_cuts_dir: Optional[Path] = None,
) -> Dict[str, Any]:
    """Persist the sample gate and full hash-bound candidate-to-circle cohort."""
    circles = event_data.get("circles")
    if (
        not isinstance(circles, list)
        or candidate_count < 3
        or len(circles) != candidate_count
    ):
        raise ValueError("circle-cut cohort count conflict")
    for circle in circles:
        if not isinstance(circle, dict):
            raise ValueError("circle-cut cohort contains a non-object")
    cohort_fingerprint = _circle_cut_cohort_fingerprint(circles)
    if cohort_fingerprint != expected_cohort_fingerprint:
        raise ValueError("circle-cut cohort fingerprint conflict")
    if model_call_count != len(samples) or len(samples) != 3 or defaulted_count != 0:
        raise ValueError("circle-cut sample acceptance counts are invalid")
    if assignment_projection_count != candidate_count:
        raise ValueError("circle-cut cohort assignment projection is incomplete")
    if not re.fullmatch(r"[0-9a-f]{64}", ordered_candidate_sha256.lower()):
        raise ValueError("ordered candidate digest is invalid")
    if not re.fullmatch(r"[0-9a-f]{64}", source_url_sha256.lower()):
        raise ValueError("source URL digest is invalid")
    if not re.fullmatch(r"[0-9a-f]{64}", image_manifest_sha256.lower()):
        raise ValueError("image manifest digest is invalid")
    if not re.fullmatch(
        r"[0-9a-f]{64}", expected_candidate_mapping_fingerprint.lower()
    ):
        raise ValueError("candidate mapping digest is invalid")
    if (
        not isinstance(event_key, str)
        or not event_key.strip()
        or len(event_key) > 128
        or not re.fullmatch(r"[a-z0-9.-]+", source_host.strip().lower())
        or event_key != expected_event_key
        or source_host.strip().lower() != expected_source_host.strip().lower()
        or source_url_sha256.lower() != expected_source_url_sha256.lower()
        or image_manifest_sha256.lower() != expected_image_manifest_sha256.lower()
    ):
        raise ValueError("circle-cut source/event provenance conflict")

    metadata = event_data.setdefault("metadata", {})
    if not isinstance(metadata, dict):
        raise ValueError("event metadata must be an object")
    existing = metadata.get("circle_cut_visual_verification")
    sample_hashes = [str(sample.get("image_sha256") or "").lower() for sample in samples]
    if existing is not None:
        if not (
            isinstance(existing, dict)
            and existing.get("event_key") == event_key
            and existing.get("source_host") == source_host
            and existing.get("source_url_sha256") == source_url_sha256.lower()
            and existing.get("image_manifest_sha256") == image_manifest_sha256.lower()
            and existing.get("candidate_cohort_fingerprint") == cohort_fingerprint
            and existing.get("ordered_candidate_sha256") == ordered_candidate_sha256
            and existing.get("candidate_mapping_fingerprint", expected_candidate_mapping_fingerprint.lower())
            == expected_candidate_mapping_fingerprint.lower()
            and existing.get("sample_image_hashes") == sample_hashes
        ):
            raise ValueError("circle-cut visual verification metadata conflict")

    expected_sample_orders = {"first": 1, "second": 2, "last": candidate_count}
    samples_by_order: Dict[int, Dict[str, Any]] = {}
    for sample in samples:
        role = str(sample.get("role") or "")
        order = sample.get("candidate_order")
        if role not in expected_sample_orders or order != expected_sample_orders[role]:
            raise ValueError("circle-cut sample order/role conflict")
        if order in samples_by_order:
            raise ValueError("circle-cut sample order is duplicated")
        samples_by_order[order] = sample
        if (
            not isinstance(sample.get("circle_index"), int)
            or sample["circle_index"] < 0
            or sample["circle_index"] >= candidate_count
            or not isinstance(sample.get("source_index"), int)
            or sample["source_index"] < 0
            or sample.get("decision") != "circle_cut"
        ):
            raise ValueError("circle-cut sample mapping/decision conflict")
        image_sha256 = str(sample.get("image_sha256") or "").lower()
        if not re.fullmatch(r"[0-9a-f]{64}", image_sha256):
            raise ValueError("circle-cut sample image digest is invalid")

    if set(samples_by_order) != set(expected_sample_orders.values()):
        raise ValueError("circle-cut first/second/last samples are incomplete")
    if len(set(sample_hashes)) != len(sample_hashes):
        raise ValueError("circle-cut first/second/last samples are not distinct")

    def validate_asset(asset: Mapping[str, Any]) -> tuple[Path, str]:
        image_sha256 = str(asset.get("image_sha256") or "").lower()
        if not re.fullmatch(r"[0-9a-f]{64}", image_sha256):
            raise ValueError("circle-cut candidate image digest is invalid")
        relative_path = Path(str(asset.get("asset_path") or ""))
        if relative_path.is_absolute() or ".." in relative_path.parts:
            raise ValueError("circle-cut candidate asset path is invalid")
        asset_path = (event_dir / relative_path).resolve()
        if event_dir.resolve() not in asset_path.parents or not asset_path.is_file():
            raise ValueError("circle-cut candidate asset is missing or outside the event")
        if hashlib.sha256(asset_path.read_bytes()).hexdigest() != image_sha256:
            raise ValueError("circle-cut candidate asset digest conflict")
        return relative_path, image_sha256

    if len(candidate_assignments) != candidate_count:
        raise ValueError("circle-cut candidate assignment count conflict")
    assignments_by_order: Dict[int, Dict[str, Any]] = {}
    mapped_circle_indices: set[int] = set()
    source_positions: set[tuple[int, int]] = set()
    for assignment in candidate_assignments:
        order = assignment.get("candidate_order")
        circle_index = assignment.get("circle_index")
        page_index = assignment.get("source_page_index")
        source_index = assignment.get("source_index")
        if (
            not isinstance(order, int)
            or order < 1
            or order > candidate_count
            or order in assignments_by_order
            or not isinstance(circle_index, int)
            or circle_index < 0
            or circle_index >= candidate_count
            or circle_index in mapped_circle_indices
            or not isinstance(page_index, int)
            or page_index < 0
            or not isinstance(source_index, int)
            or source_index < 0
            or (page_index, source_index) in source_positions
        ):
            raise ValueError("circle-cut candidate-to-circle mapping is invalid")
        validate_asset(assignment)
        mapped_circle_indices.add(circle_index)
        source_positions.add((page_index, source_index))
        assignments_by_order[order] = assignment

    if (
        set(assignments_by_order) != set(range(1, candidate_count + 1))
        or mapped_circle_indices != set(range(candidate_count))
    ):
        raise ValueError("circle-cut candidate mapping does not cover every circle")
    if [item.get("candidate_order") for item in candidate_assignments] != list(
        range(1, candidate_count + 1)
    ):
        raise ValueError("circle-cut candidate assignment order is invalid")
    candidate_mapping_fingerprint = _circle_cut_candidate_mapping_fingerprint(
        circles, candidate_assignments
    )
    if candidate_mapping_fingerprint != expected_candidate_mapping_fingerprint.lower():
        raise ValueError("circle-cut candidate-to-circle identity fingerprint conflict")
    for order, sample in samples_by_order.items():
        assignment = assignments_by_order[order]
        if any(
            assignment.get(key) != sample.get(key)
            for key in ("circle_index", "source_index", "image_sha256")
        ):
            raise ValueError("circle-cut sample identity conflicts with cohort mapping")
        if (
            sample.get("source_page_index") is not None
            and assignment.get("source_page_index") != sample.get("source_page_index")
        ):
            raise ValueError("circle-cut sample source page conflicts with cohort mapping")

    previous_assignments_by_order: Dict[int, Dict[str, Any]] = {}
    if isinstance(existing, dict) and existing.get("cohort_assignment_count") == candidate_count:
        previous_assignments = existing.get("cohort_assignments")
        if not isinstance(previous_assignments, list) or len(previous_assignments) != candidate_count:
            raise ValueError("stored circle-cut cohort assignment receipt is incomplete")
        for previous, order in zip(previous_assignments, range(1, candidate_count + 1)):
            current = assignments_by_order[order]
            if any(
                previous.get(key) != current.get(key)
                for key in (
                    "candidate_order",
                    "circle_index",
                    "source_page_index",
                    "source_index",
                    "image_sha256",
                )
            ):
                raise ValueError("stored circle-cut cohort assignment conflicts")
            previous_assignments_by_order[order] = previous

    reason_counts = {
        "newly_assigned": 0,
        "already_correct": 0,
        "replaced_verified_legacy_default": 0,
        "preserved_by_confirmed_catalog": 0,
        "preserved_by_explicit_manual_choice": 0,
        "blocked_mapping": 0,
    }
    planned_assignments: List[Dict[str, Any]] = []
    for order in range(1, candidate_count + 1):
        assignment = assignments_by_order[order]
        relative_path, image_sha256 = validate_asset(assignment)
        circle_index = assignment["circle_index"]
        circle = circles[circle_index]
        circle_identity_sha256 = _circle_identity_sha256(circle)
        canonical_default_sha256 = _canonical_default_cut_sha256(
            circle,
            circle_master_data=circle_master_data,
            default_cuts_dir=default_cuts_dir,
        )
        previous_assignment = previous_assignments_by_order.get(order)
        existing_cut = str(circle.get("circle_cut_filename") or "").strip()
        existing_cut_sha256 = None
        mapping_reason = None
        legacy_default_is_verified = False
        if not existing_cut:
            reason = "newly_assigned"
        else:
            existing_path = Path(existing_cut)
            if not existing_path.is_absolute():
                existing_path = event_dir / existing_path
            resolved_existing = existing_path.resolve()
            if event_dir.resolve() not in resolved_existing.parents:
                reason = "blocked_mapping"
                mapping_reason = "existing_cut_path_outside_event"
            elif not resolved_existing.is_file():
                reason = "blocked_mapping"
                mapping_reason = "existing_cut_file_missing"
            else:
                existing_cut_sha256 = hashlib.sha256(
                    resolved_existing.read_bytes()
                ).hexdigest()
                if existing_cut_sha256 == image_sha256:
                    # Keep the original assignment provenance stable across an
                    # idempotent save, while requiring the recorded identity,
                    # candidate hash, and source mapping to still match.
                    previous_reason = (
                        previous_assignment.get("assignment_reason")
                        if previous_assignment
                        else None
                    )
                    if (
                        previous_reason == "replaced_verified_legacy_default"
                        and previous_assignment.get("asset_path")
                        == relative_path.as_posix()
                    ):
                        existing_cut_sha256 = previous_assignment.get(
                            "existing_cut_sha256"
                        )
                        reason = "replaced_verified_legacy_default"
                    elif (
                        previous_reason == "newly_assigned"
                        and previous_assignment.get("asset_path")
                        == relative_path.as_posix()
                    ):
                        existing_cut_sha256 = previous_assignment.get(
                            "existing_cut_sha256"
                        )
                        reason = "newly_assigned"
                    else:
                        reason = "already_correct"
                else:
                    expected_default_name_prefix = f"{circle_index:04d}_default_"
                    legacy_default_is_verified = (
                        Path(existing_cut).name.startswith(expected_default_name_prefix)
                        and canonical_default_sha256 is not None
                        and existing_cut_sha256 == canonical_default_sha256
                    )
                    if legacy_default_is_verified:
                        reason = "replaced_verified_legacy_default"
                    else:
                        explicit_choice_reason = _has_explicit_circle_cut_choice(
                            circle,
                            existing_path=resolved_existing,
                            event_dir=event_dir,
                        )
                        if explicit_choice_reason:
                            reason = explicit_choice_reason
                        else:
                            reason = "blocked_mapping"
                            mapping_reason = "existing_cut_provenance_unknown"
        reason_counts[reason] += 1
        planned_assignments.append(
            {
                "candidate_order": order,
                "circle_index": circle_index,
                "source_page_index": assignment["source_page_index"],
                "source_index": assignment["source_index"],
                "image_sha256": image_sha256,
                "asset_path": relative_path.as_posix(),
                "association_basis": (
                    "actual_positive_sample"
                    if order in samples_by_order
                    else "accepted_sampled_cohort_projection"
                ),
                "circle_identity_sha256": circle_identity_sha256,
                "assignment_reason": reason,
                "existing_cut_sha256": existing_cut_sha256,
                "mapping_reason": mapping_reason
                if reason == "blocked_mapping"
                else None,
            }
        )

    # A verified event-specific candidate supersedes only a proven legacy
    # default. Explicit catalog/manual choices remain intact; unknown existing
    # references are blocked and left unchanged.
    circle_refs_changed = False
    for assignment in planned_assignments:
        if assignment["assignment_reason"] in {
            "newly_assigned",
            "replaced_verified_legacy_default",
        }:
            circle = circles[assignment["circle_index"]]
            if circle.get("circle_cut_filename") != assignment["asset_path"]:
                circle["circle_cut_filename"] = assignment["asset_path"]
                circle_refs_changed = True

    sample_records: List[Dict[str, Any]] = []
    for role in ("first", "second", "last"):
        sample = samples_by_order[expected_sample_orders[role]]
        assignment = planned_assignments[expected_sample_orders[role] - 1]
        sample_records.append(
            {
                "role": role,
                "candidate_order": sample["candidate_order"],
                "circle_index": sample["circle_index"],
                "source_page_index": sample.get("source_page_index"),
                "source_index": sample["source_index"],
                "decision": "circle_cut",
                "image_sha256": str(sample["image_sha256"]).lower(),
                "asset_path": str(sample["asset_path"]).replace("\\", "/"),
                "assigned_as_circle_cut": assignment["assignment_reason"]
                in {
                    "newly_assigned",
                    "replaced_verified_legacy_default",
                    "already_correct",
                },
                "preserved_existing_cut": assignment["assignment_reason"]
                in {
                    "preserved_by_confirmed_catalog",
                    "preserved_by_explicit_manual_choice",
                },
                "assignment_reason": assignment["assignment_reason"],
            }
        )

    metadata_record = dict(existing) if isinstance(existing, dict) else {}
    metadata_record.update({
        "schema_version": 1,
        "status": (
            "PASS_NORMAL_SELECTOR_CONTRACT_ON_EXACT_SAVED_COHORT"
            if reason_counts["blocked_mapping"] == 0
            else "PARTIAL_BLOCKED_MAPPING"
        ),
        "event_key": event_key,
        "source_host": source_host,
        "source_url_sha256": source_url_sha256.lower(),
        "image_manifest_sha256": image_manifest_sha256.lower(),
        "candidate_count": candidate_count,
        "candidate_cohort_fingerprint": cohort_fingerprint,
        "candidate_mapping_fingerprint": candidate_mapping_fingerprint,
        "ordered_candidate_sha256": ordered_candidate_sha256.lower(),
        "selection_contract": "first_positive_next_distinct_positive_actual_last",
        "sample_count": len(sample_records),
        "model_call_count": model_call_count,
        "assignment_projection_count": assignment_projection_count,
        "unverified_images_defaulted": defaulted_count,
        "sample_image_hashes": sample_hashes,
        "samples": sample_records,
        "cohort_assignment_count": len(planned_assignments),
        "cohort_assignment_reason_counts": reason_counts,
        "cohort_assignments": planned_assignments,
    })
    metadata["circle_cut_visual_verification"] = metadata_record
    metadata_changed = existing != metadata_record
    return {
        "status": "applied" if circle_refs_changed or metadata_changed else "already_applied",
        "sample_count": len(sample_records),
        "cohort_assignment_count": len(planned_assignments),
        "assignment_reason_counts": reason_counts,
    }


def _job_validate_mobile_json(payload: Dict[str, Any]) -> Dict[str, Any]:
    json_file = payload.get("json_file")
    if not json_file:
        raise ValueError("Missing required payload field: json_file")

    path = Path(json_file)
    if not path.exists():
        raise FileNotFoundError(f"JSON file not found: {path}")

    data = json.loads(path.read_text(encoding="utf-8"))
    errors = []
    warnings = []
    image_counts = {
        "map_image_data": 0,
        "circle_cut_data": 0,
        "item_image_data": 0,
    }

    if not isinstance(data, dict):
        errors.append("ルートがオブジェクトではありません")
    else:
        for k in ["event", "circles", "metadata"]:
            if k not in data:
                errors.append(f"必須キー不足: {k}")

        event_maps = (
            data.get("event", {}).get("maps", [])
            if isinstance(data.get("event"), dict)
            else []
        )
        if isinstance(event_maps, list):
            for m in event_maps:
                if isinstance(m, dict) and m.get("image_data"):
                    image_counts["map_image_data"] += 1

        circles = data.get("circles", [])
        if not isinstance(circles, list):
            errors.append("circles が配列ではありません")
        else:
            for i, c in enumerate(circles):
                if not isinstance(c, dict):
                    errors.append(f"circles[{i}] がオブジェクトではありません")
                    continue
                if "name" not in c:
                    errors.append(f"circles[{i}] name が不足")
                for compat_key in [
                    "pin_x",
                    "pin_y",
                    "map_number",
                    "absence_status",
                    "existing_only_status",
                ]:
                    if compat_key not in c:
                        warnings.append(f"circles[{i}] {compat_key} が不足")

                if c.get("circle_cut_data"):
                    image_counts["circle_cut_data"] += 1
                for img in (
                    c.get("item_images", [])
                    if isinstance(c.get("item_images"), list)
                    else []
                ):
                    if isinstance(img, dict) and img.get("image_data"):
                        image_counts["item_image_data"] += 1

    total_embedded = sum(image_counts.values())
    if total_embedded == 0:
        warnings.append(
            "画像埋め込み（image_data）が検出されませんでした。モバイル連携で画像が欠ける可能性があります"
        )

    return {
        "status": "ok" if not errors else "error",
        "job": "validate_mobile_json",
        "timestamp": _utc_now_iso(),
        "json_file": str(path),
        "errors": errors,
        "warnings": warnings,
        "image_counts": image_counts,
    }


def _find_event_map_image(
    event_dir: Path,
    event_data: Dict[str, Any],
    map_number: int,
) -> Optional[Path]:
    event = event_data.get("event", {})
    if isinstance(event, dict):
        for event_map in event.get("maps", []) or []:
            if not isinstance(event_map, dict):
                continue
            try:
                entry_map_number = int(event_map.get("map_number") or 1)
            except (TypeError, ValueError):
                entry_map_number = 1
            if entry_map_number != map_number:
                continue
            filename = str(event_map.get("filename") or "").strip()
            if not filename:
                continue
            candidate = Path(filename)
            if not candidate.is_absolute():
                candidate = event_dir / filename
            if candidate.exists():
                return candidate

    for folder in [event_dir / "maps", event_dir]:
        for suffix in ["jpg", "jpeg", "png", "webp"]:
            candidate = folder / f"map_{map_number:02d}.{suffix}"
            if candidate.exists():
                return candidate
    return None


def _coordinate_failure_response(
    *,
    job: str,
    map_number: int,
    artifact: Mapping[str, Any] | None = None,
    code: str = "coordinate_generation_failed",
    message: str = "座標生成に失敗しました",
    stage: str | None = None,
    run_id: str | None = None,
    ocr_config: Mapping[str, Any] | None = None,
) -> Dict[str, Any]:
    """座標失敗を旧GUI互換と新failure schemaの両方で返す。"""

    raw: Dict[str, Any] = dict(artifact) if isinstance(artifact, Mapping) else {
        "status": "failed",
        "stage": stage or _stage_for_coordinate_error(code),
        "error": {"code": code, "message": message},
        "map_number": map_number,
        "ocr": _empty_coordinate_ocr_summary(),
    }
    raw.setdefault("map_number", map_number)
    raw.setdefault("stage", stage or _stage_for_coordinate_error(code))
    raw.setdefault("error", {"code": code, "message": message})
    if ocr_config and not isinstance(raw.get("ocr_diagnostics"), Mapping):
        raw["ocr_diagnostics"] = {"config": dict(ocr_config)}
    elif ocr_config and isinstance(raw.get("ocr_diagnostics"), Mapping):
        existing_diagnostics = dict(raw.get("ocr_diagnostics") or {})
        existing_config = existing_diagnostics.get("config")
        merged_config = dict(ocr_config)
        if isinstance(existing_config, Mapping):
            merged_config.update(existing_config)
        raw["ocr_diagnostics"] = {
            **existing_diagnostics,
            "config": merged_config,
        }
    normalized = _normalize_coordinate_failure(raw, fallback_map_number=map_number)
    error_obj = normalized.get("error")
    error_code = str(
        error_obj.get("code")
        if isinstance(error_obj, Mapping)
        else normalized.get("error_code") or code
    )
    error_message = str(
        error_obj.get("message")
        if isinstance(error_obj, Mapping)
        else normalized.get("error_message") or message
    )
    response: Dict[str, Any] = {
        "status": "error",
        "job": job,
        "timestamp": _utc_now_iso(),
        "error": f"map pin coordinate generation failed ({error_code}): {error_message}",
        "error_code": error_code,
        "error_detail": {"code": error_code, "message": error_message},
        "stage": normalized.get("stage") or stage or _stage_for_coordinate_error(error_code),
        "map_number": map_number,
        "coordinate_generation": normalized,
        "ocr": normalized.get("ocr", _empty_coordinate_ocr_summary()),
        "ocr_diagnostics": normalized.get("ocr_diagnostics", _summarize_ocr_diagnostics(None)),
    }
    if run_id:
        response["run_id"] = run_id
    return response


def _job_auto_place_map_pins(payload: Dict[str, Any]) -> Dict[str, Any]:
    event_json_value = payload.get("event_json")
    event_dir_value = payload.get("event_dir")
    try:
        map_number = int(payload.get("map_number") or 1)
        invalid_map_number = False
    except (TypeError, ValueError):
        # Resolve the event directory first so malformed map_number input does
        # not leave a previous run's artifacts behind when a scope is known.
        map_number = 1
        invalid_map_number = True

    if event_json_value:
        event_json_path = Path(str(event_json_value))
        event_dir = event_json_path.parent
    elif event_dir_value:
        event_dir = Path(str(event_dir_value))
        event_json_path = event_dir / "event.json"
    else:
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            code="input_missing_event_json",
            message="event_json または event_dir が指定されていません",
            stage="input",
        )

    # Invalidate the canonical scope before *any* event/map input validation.
    # Direct auto-place responses are run-scoped below, while this canonical
    # cleanup/publish keeps legacy readers from mistaking a prior run for the
    # current input failure.
    try:
        _invalidate_coordinate_artifacts(
            event_dir,
            map_number=None if invalid_map_number else map_number,
            remove_maps=not invalid_map_number,
        )
    except (OSError, RuntimeError, TypeError, ValueError) as exc:
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            code="coordinate_artifact_invalidation_failed",
            message=str(exc),
            stage="output",
        )

    if invalid_map_number:
        failure_code = "invalid_map_number"
        failure_message = "map_numberが整数ではありません"
    else:
        failure_code = ""
        failure_message = ""

    run_id = uuid.uuid4().hex
    canonical_output_path = event_dir / f"coordinates_map_{map_number}.json"

    def publish_canonical_artifact(artifact: Mapping[str, Any]) -> None:
        try:
            _write_json_atomic(canonical_output_path, dict(artifact))
        except (OSError, TypeError, ValueError):
            # The bridge response is still returned even when a read-only
            # output directory prevents compatibility artifact publication.
            pass

    def input_failure(code: str, message: str) -> Dict[str, Any]:
        artifact = {
            "schema_version": 2,
            "status": "failed",
            "stage": "input",
            "error": {"code": code, "message": message},
            "error_code": code,
            "error_message": message,
            "map_number": map_number,
            "ocr": _empty_coordinate_ocr_summary(),
        }
        try:
            publish_canonical_artifact(artifact)
        except (OSError, TypeError, ValueError):
            pass
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            artifact=artifact,
            run_id=run_id,
        )

    if failure_code:
        return input_failure(failure_code, failure_message)

    if not event_json_path.exists():
        return input_failure("event_json_missing", "event.json が見つかりません")
    try:
        event_data, base_fingerprint = _load_event_json_snapshot(event_json_path)
    except (OSError, UnicodeError, ValueError, TypeError) as exc:
        return input_failure(
            "event_json_invalid",
            f"event.jsonを読み込めません: {_safe_diagnostic_text(exc)}",
        )

    map_image_value = payload.get("map_image")
    map_image_path = Path(str(map_image_value)) if map_image_value else None
    if map_image_path is None:
        map_image_path = _find_event_map_image(event_dir, event_data, map_number)
    elif not map_image_path.is_absolute():
        map_image_path = event_dir / map_image_path
    if map_image_path is None or not map_image_path.exists():
        return input_failure(
            "map_image_missing", f"マップ画像が見つかりません（Map {map_number}）"
        )

    model = str(
        payload.get("model")
        or payload.get("image_llm_model")
        or payload.get("fallback_model")
        or "gpt-5-mini"
    )
    output_json_path = canonical_output_path
    coordinate_started_ns = time.time_ns()
    # Never consume a previous canonical map artifact when direct auto-place
    # is retried.  Each generator invocation writes a run-unique sibling file;
    # only that file is read below, so concurrent jobs cannot cross-consume
    # each other's diagnostics.
    run_output_path = event_dir / f".coordinates_map_{map_number}.{run_id}.json"

    def cleanup_run_artifact() -> None:
        try:
            run_output_path.unlink(missing_ok=True)
        except OSError:
            pass

    # OCR設定は desktop.config.json 由来の ocr_config オブジェクト、または
    # 旧UI/CLI互換のフラットな unlimited_ocr_* キーのどちらでも受け付ける。
    ocr_config = payload.get("ocr_config")
    if not isinstance(ocr_config, dict):
        ocr_config = {}
    for payload_key, config_key in (
        ("unlimited_ocr_model", "model"),
        ("unlimited_ocr_model_path", "model_path"),
        ("unlimited_ocr_venv", "venv_path"),
        ("unlimited_ocr_hf_home", "hf_home"),
        ("unlimited_ocr_revision", "revision"),
        ("unlimited_ocr_device", "device"),
        ("unlimited_ocr_mode", "mode"),
        ("unlimited_ocr_strategy", "strategy"),
        ("unlimited_ocr_prompt", "prompt"),
    ):
        if payload_key in payload and payload[payload_key] not in (None, ""):
            ocr_config.setdefault(config_key, payload[payload_key])

    from src.space_locator import generate_coordinates_from_map
    from src.space_locator.json_updater import JSONUpdater
    from src.utils.llm_attempts import build_image_llm_attempts

    image_attempts = build_image_llm_attempts(
        payload.get("image_llm_provider"),
        payload.get("image_llm_model") or model,
        payload.get("image_llm_effort", payload.get("api_reasoning_effort", "medium")),
        payload.get("image_fallback_llm_provider"),
        payload.get("image_fallback_llm_model"),
        payload.get("image_fallback_llm_effort"),
        payload.get("image_fallback_llm_enabled", True),
    )

    generation_kwargs = {
        "image_path": str(map_image_path),
        "event_json_path": str(event_json_path),
        "output_json_path": str(run_output_path),
        "model": model,
        "map_number": map_number,
        "use_calibration": bool(payload.get("use_calibration", True)),
        "image_llm_attempts": image_attempts,
        "image_api_reasoning_effort_map": payload.get("image_api_reasoning_effort_map")
        or {},
    }
    if ocr_config:
        generation_kwargs["ocr_config"] = ocr_config
    try:
        coord_map = generate_coordinates_from_map(**generation_kwargs)
    except Exception as exc:
        failure_payload = {
            "schema_version": 2,
            "status": "failed",
            "stage": "internal",
            "error": {
                "code": "coordinate_generation_internal",
                "message": _safe_diagnostic_text(exc),
            },
            "error_code": "coordinate_generation_internal",
            "error_message": _safe_diagnostic_text(exc),
            "map_number": map_number,
            "ocr": _empty_coordinate_ocr_summary(),
        }
        publish_canonical_artifact(failure_payload)
        cleanup_run_artifact()
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            artifact=failure_payload,
            run_id=run_id,
        )
    if coord_map is None or (
        isinstance(coord_map, Mapping)
        and str(coord_map.get("status") or "").lower() == "failed"
    ):
        failure_payload: Dict[str, Any] = {}
        try:
            # The artifact must be created after this run started.  If a legacy
            # generator returned None without writing it, do not read a stale
            # file from an earlier invocation.
            if run_output_path.exists() and _coordinate_artifact_is_current(
                run_output_path, coordinate_started_ns
            ):
                loaded = json.loads(run_output_path.read_text(encoding="utf-8-sig"))
                if isinstance(loaded, dict):
                    failure_payload = loaded
        except (OSError, ValueError, TypeError):
            failure_payload = {}
        if not failure_payload:
            failure_payload = {
                "status": "failed",
                "stage": "output",
                "error": {
                    "code": "coordinate_diagnostic_missing",
                    "message": "座標生成器が失敗artifactを保存しませんでした",
                },
                "map_number": map_number,
                "ocr": _empty_coordinate_ocr_summary(),
            }
        publish_canonical_artifact(failure_payload)
        cleanup_run_artifact()
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            artifact=failure_payload,
            run_id=run_id,
            ocr_config=ocr_config,
        )

    try:
        if not isinstance(coord_map, Mapping):
            raise TypeError("座標生成結果がobjectではありません")
        updater = JSONUpdater()
        update_result = updater.build_coordinate_patches(
            event_data=event_data,
            coordinate_map=coord_map.get("complete_grid", []),
            map_number=map_number,
        )
    except Exception as exc:
        failure_message = _safe_diagnostic_text(exc)
        failure_payload = {
            "schema_version": 2,
            "status": "failed",
            "stage": "update",
            "error": {
                "code": "coordinate_update_failed",
                "message": failure_message,
            },
            "error_code": "coordinate_update_failed",
            "error_message": failure_message,
            "map_number": map_number,
            "ocr": _normalize_coordinate_ocr(
                coord_map.get("ocr") if isinstance(coord_map, Mapping) else None,
                coord_map.get("ocr_diagnostics") if isinstance(coord_map, Mapping) else None,
            ),
        }
        publish_canonical_artifact(failure_payload)
        cleanup_run_artifact()
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            artifact=failure_payload,
            run_id=run_id,
            ocr_config=ocr_config,
        )
    if int(update_result.get("updated_count", 0) or 0) <= 0:
        result = _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            artifact={
                "status": "failed",
                "stage": "update",
                "error": {
                    "code": "no_matching_circles",
                    "message": (
                        f"map pin coordinates were generated but no circles matched "
                        f"map_number={map_number}"
                    ),
                },
                "map_number": map_number,
                "ocr": coord_map.get("ocr", coord_map.get("ocr_diagnostics", {})),
                "ocr_diagnostics": coord_map.get("ocr_diagnostics", {}),
            },
            run_id=run_id,
            ocr_config=ocr_config,
        )
        result.update(
            {
                "event_json": str(event_json_path),
                "map_image": str(map_image_path),
                "coordinate_json": str(output_json_path),
                "generated_count": len(coord_map.get("complete_grid", [])),
                "updated_count": 0,
                "skipped_count": update_result.get("skipped_count", 0),
                "unresolved_count": update_result.get("unresolved_count", 0),
                "unresolved_spaces": update_result.get("unresolved_spaces", []),
                "circle_patches": [],
                "calibration": coord_map.get("calibration", {}),
            }
        )
        publish_canonical_artifact(result["coordinate_generation"])
        cleanup_run_artifact()
        return result

    # Publish this run's generated map atomically only after the patch
    # calculation succeeded.  The response itself never re-reads canonical
    # output, so another concurrent run cannot alter its result.
    try:
        if run_output_path.exists():
            os.replace(run_output_path, output_json_path)
        else:
            _write_json_atomic(output_json_path, dict(coord_map))
    except (OSError, TypeError, ValueError) as exc:
        failure_message = _safe_diagnostic_text(exc)
        failure_payload = {
            "schema_version": 2,
            "status": "failed",
            "stage": "output",
            "error": {
                "code": "coordinate_artifact_publish_failed",
                "message": failure_message,
            },
            "error_code": "coordinate_artifact_publish_failed",
            "error_message": failure_message,
            "map_number": map_number,
            "ocr": _normalize_coordinate_ocr(
                coord_map.get("ocr"), coord_map.get("ocr_diagnostics")
            ),
        }
        publish_canonical_artifact(failure_payload)
        cleanup_run_artifact()
        return _coordinate_failure_response(
            job="auto_place_map_pins",
            map_number=map_number,
            artifact=failure_payload,
            run_id=run_id,
            ocr_config=ocr_config,
        )

    unresolved_count = _as_nonnegative_int(update_result.get("unresolved_count"))
    unresolved_spaces = update_result.get("unresolved_spaces", [])
    return {
        "status": "ok",
        "job": "auto_place_map_pins",
        "timestamp": _utc_now_iso(),
        "event_json": str(event_json_path),
        "map_image": str(map_image_path),
        "map_number": map_number,
        "coordinate_json": str(output_json_path),
        "generated_count": len(coord_map.get("complete_grid", [])),
        "updated_count": update_result.get("updated_count", 0),
        "skipped_count": update_result.get("skipped_count", 0),
        "unresolved_count": unresolved_count,
        "unresolved_spaces": unresolved_spaces,
        "coordinate_generation": {
            "status": "partial" if unresolved_count else "success",
            "map_number": map_number,
            "updated_count": update_result.get("updated_count", 0),
            "unresolved_count": unresolved_count,
            "unresolved_spaces": unresolved_spaces,
        },
        "base_fingerprint": base_fingerprint,
        "circle_patches": update_result.get("circle_patches", []),
        "calibration": coord_map.get("calibration", {}),
        "number_validation": coord_map.get("number_validation"),
        "warnings": coord_map.get("warnings") or [],
        "ocr_diagnostics": _summarize_ocr_diagnostics(
            coord_map.get("ocr_diagnostics", {}),
            coordinate_ocr=coord_map.get("ocr")
            if isinstance(coord_map.get("ocr"), Mapping)
            else None,
        ),
        "ocr": _normalize_coordinate_ocr(
            coord_map.get("ocr"), coord_map.get("ocr_diagnostics")
        ),
        "run_id": run_id,
    }


def _job_unlimited_ocr_doctor(payload: Dict[str, Any]) -> Dict[str, Any]:
    """配布先PCのOCR専用venv・モデル設定をGUIから診断する。"""
    from src.space_locator.ocr_config import (
        DEFAULT_MODEL_CPU_UNSUPPORTED_REASON,
        UnlimitedOCRConfig,
        model_requires_cuda,
    )

    raw_config = payload.get("ocr_config")
    # GUIのフォームは空欄を「親環境の値を解除」として送るため、空欄を
    # stale env で補完しない。
    config = UnlimitedOCRConfig.from_mapping(
        raw_config if isinstance(raw_config, dict) else None,
        empty_overrides=isinstance(raw_config, dict),
    )
    repo_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    # A submitted GUI mapping owns these paths. If a field is absent or blank,
    # use the project-local defaults instead of a stale parent-process env value.
    gui_config = raw_config if isinstance(raw_config, dict) else None
    raw_venv_path = gui_config.get("venv_path") if gui_config is not None else config.venv_path
    raw_model_path = gui_config.get("model_path") if gui_config is not None else config.model_path
    raw_hf_home = gui_config.get("hf_home") if gui_config is not None else config.hf_home
    venv_dir = Path(
        raw_venv_path
        or (
            repo_root / "temp" / "unlimited_ocr_venv"
            if gui_config is not None
            else os.environ.get("UNLIMITED_OCR_VENV", repo_root / "temp" / "unlimited_ocr_venv")
        )
    )
    python_path = venv_dir / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    model_source = Path(raw_model_path).expanduser() if raw_model_path else None
    configured_hub_cache = "" if gui_config is not None else os.environ.get("HF_HUB_CACHE", "").strip()
    hf_home = Path(raw_hf_home).expanduser() if raw_hf_home else Path(
        repo_root / "temp" / "hf_cache"
        if gui_config is not None
        else os.environ.get("HF_HOME", repo_root / "temp" / "hf_cache")
    )
    hub_cache = Path(configured_hub_cache).expanduser() if configured_hub_cache else hf_home / "hub"
    model_cache = hub_cache / f"models--{config.model.replace('/', '--')}"
    cache_path = model_cache
    issues: list[str] = []

    def local_model_artifacts(path: Path) -> tuple[bool, list[str]]:
        if not path.is_dir():
            return False, ["directory"]
        missing: list[str] = []
        config_path = path / "config.json"
        if not config_path.is_file() or config_path.stat().st_size == 0:
            missing.append("config.json")
        else:
            try:
                if not isinstance(json.loads(config_path.read_text(encoding="utf-8")), dict):
                    missing.append("config.json(object)")
            except (OSError, ValueError, UnicodeError):
                missing.append("config.json(valid JSON)")
        if not any(
            candidate.is_file() and candidate.stat().st_size > 0
            for pattern in ("*.safetensors", "*.bin", "*.pt", "*.pth")
            for candidate in path.glob(pattern)
        ):
            missing.append("weights")
        if not any(
            (path / name).is_file() and (path / name).stat().st_size > 0
            for name in (
                "tokenizer.json", "tokenizer_config.json", "tokenizer.model", "spiece.model",
                "preprocessor_config.json", "processor_config.json",
            )
        ):
            missing.append("tokenizer/processor")
        return not missing, missing

    if not python_path.exists():
        issues.append(f"専用venvのPythonがありません: {python_path}")
    if model_source and not model_source.exists():
        issues.append(f"指定モデルパスがありません: {model_source}")
    elif model_source:
        model_ready, missing = local_model_artifacts(model_source)
        if not model_ready:
            issues.append(
                f"指定モデルパスに実ロード用ファイルが不足しています: {model_source} "
                f"({', '.join(missing)})"
            )
    if not model_source and not cache_path.exists():
        issues.append(f"モデルキャッシュがありません: {cache_path}")
    elif not model_source:
        snapshot = cache_path / "snapshots" / config.revision
        if not snapshot.is_dir():
            issues.append(f"指定revisionのモデルsnapshotがありません: {snapshot}")
        else:
            snapshot_ready, missing = local_model_artifacts(snapshot)
            if not snapshot_ready:
                issues.append(
                    f"モデルsnapshotに実ロード用ファイルが不足しています: {snapshot} "
                    f"({', '.join(missing)})"
                )

    torch_info: Dict[str, Any] = {}
    if python_path.exists():
        try:
            probe = subprocess.run(
                [str(python_path), "-c", "import torch; print(torch.__version__); print(torch.cuda.is_available())"],
                cwd=repo_root, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=20,
                **_hidden_process_options(),
            )
            lines = [line.strip() for line in probe.stdout.splitlines() if line.strip()]
            torch_info = {
                "returncode": probe.returncode,
                "version": lines[0] if lines else None,
                "cuda_available": any(line.lower() == "true" for line in lines),
                "stderr": probe.stderr[-1000:] if probe.returncode else "",
            }
            if probe.returncode != 0:
                issues.append("専用venvでtorchをimportできません")
            elif config.device == "cuda" and not torch_info.get("cuda_available"):
                issues.append("device=cuda ですが専用venvでCUDAが利用できません（fail-closed）")
        except (OSError, subprocess.TimeoutExpired) as exc:
            issues.append(f"専用venvの診断に失敗しました: {exc}")

    requires_cuda = model_requires_cuda(
        model=config.model,
        revision=config.revision,
        model_path=config.model_path,
    )
    if requires_cuda and config.device == "cpu":
        issues.append("device=cpu: " + DEFAULT_MODEL_CPU_UNSUPPORTED_REASON + "（fail-closed）")
    elif requires_cuda and config.device == "auto" and not torch_info.get("cuda_available"):
        issues.append("device=auto でCUDAを検出できません: " + DEFAULT_MODEL_CPU_UNSUPPORTED_REASON + "（fail-closed）")

    return {
        "status": "ok" if not issues else "error",
        "job": "unlimited_ocr_doctor",
        "ready": not issues,
        "issues": issues,
        "config": config.to_public_dict(),
        "python": str(python_path),
        "model_source": str(model_source or config.model),
        "hf_home": str(hf_home),
        "model_cache": str(cache_path),
        "model_cache_exists": cache_path.exists(),
        "model_requires_cuda": requires_cuda,
        "torch": torch_info,
        "timestamp": _utc_now_iso(),
    }


def _job_load_circle_master(payload: Dict[str, Any]) -> Dict[str, Any]:
    """circle_master.json を読み込んで返す"""
    from ..utils.circle_master import CircleMasterManager

    manager = CircleMasterManager()
    return {
        "status": "ok",
        "job": "load_circle_master",
        "timestamp": _utc_now_iso(),
        "data": manager.to_dict(),
    }


def _job_save_circle_master(payload: Dict[str, Any]) -> Dict[str, Any]:
    """circle_master.json を上書き保存する"""
    data = payload.get("data")
    if data is None:
        raise ValueError("Missing required payload field: data")
    from ..utils.circle_master import CircleMasterManager

    manager = CircleMasterManager()
    manager.data = data
    manager.save()
    return {
        "status": "ok",
        "job": "save_circle_master",
        "timestamp": _utc_now_iso(),
        "count": len(data.get("circles", {})),
    }


def _job_merge_circle_master(payload: Dict[str, Any]) -> Dict[str, Any]:
    """受け取ったデータを既存のcircle_masterとマージして保存する"""
    other_data = payload.get("data")
    if other_data is None:
        raise ValueError("Missing required payload field: data")
    from ..utils.circle_master import CircleMasterManager

    manager = CircleMasterManager()
    changed = manager.merge(other_data)
    manager.save()
    return {
        "status": "ok",
        "job": "merge_circle_master",
        "timestamp": _utc_now_iso(),
        "changed": changed,
        "total": len(manager.data.get("circles", {})),
    }


def _job_create_mobile_zip(payload: Dict[str, Any]) -> Dict[str, Any]:
    # The comparison flow opts out of shared desktop settings.  Default to
    # the legacy behavior for existing callers/importers.
    include_shared_settings = payload.get("include_shared_settings", True) is not False
    single_event_sync = not include_shared_settings
    event_json_file = payload.get("event_json")
    output_dir = payload.get("output_dir")
    zip_output_path = payload.get("zip_output_path")

    for key, val in [
        ("event_json", event_json_file),
        ("output_dir", output_dir),
        ("zip_output_path", zip_output_path),
    ]:
        if not val:
            raise ValueError(f"Missing required payload field: {key}")

    json_path = Path(event_json_file)
    out_dir = Path(output_dir)
    zip_path = Path(zip_output_path)

    if not json_path.exists():
        raise FileNotFoundError(f"event.json not found: {json_path}")
    if not out_dir.exists():
        raise FileNotFoundError(f"Output directory not found: {out_dir}")

    # event.jsonを読み込み
    with open(json_path, "r", encoding="utf-8") as f:
        data = json.load(f)

    circles = data.get("circles", [])

    # 画像ファイル名を抽出
    event_image_files: List[str] = []
    circle_image_files: List[str] = []
    item_image_files: List[str] = []

    event_info = data.get("event", {})
    if isinstance(event_info, dict):
        for key in ("event_image_filename", "event_image"):
            filename = event_info.get(key)
            if isinstance(filename, str) and filename.strip():
                event_image_files.append(filename.strip())

    for circle in circles:
        cut = circle.get("circle_cut_filename", "")
        if cut:
            circle_image_files.append(cut)
        for img in circle.get("item_images", []):
            path = img.get("path", "")
            if path:
                item_image_files.append(path)

    # マップ画像を収集
    map_image_files: List[str] = []
    for event_map in data.get("event", {}).get("maps", []) or []:
        if not isinstance(event_map, dict):
            continue
        filename = event_map.get("filename")
        if isinstance(filename, str) and filename.strip():
            map_image_files.append(filename.strip())
    for pattern in ["map_*.jpg", "map_*.png", "map_*.jpeg", "map_*.webp"]:
        for match in glob.glob(str(out_dir / pattern)):
            map_image_files.append(Path(match).name)

    # Resolve every referenced asset before opening the ZIP.  Absolute paths,
    # traversal segments, and symlinks escaping the owning root are rejected
    # instead of being silently skipped or copied from outside the event.
    cm = None
    if not single_event_sync:
        from ..utils.circle_master import CircleMasterManager

        cm = CircleMasterManager()

    def prepare_asset(root: Path, ref: Any, archive_name: str, label: str) -> tuple[Path, str, Path]:
        if not isinstance(ref, str) or not ref.strip():
            raise ValueError(f"{label} asset reference must be a non-empty relative path")
        source_path, logical_ref = _resolve_contained_asset(root, ref, label=label)
        logical_archive = _safe_archive_path(archive_name)
        return source_path, logical_archive, root

    prepared_event_assets: List[tuple[Path, str, Path]] = []
    for fname in event_image_files:
        _source, logical_ref = _resolve_contained_asset(out_dir, fname, label="event image")
        archive_name = _safe_archive_path(
            f"event_image/{logical_ref.rsplit('/', 1)[-1]}"
        )
        prepared_event_assets.append((_source, archive_name, out_dir))

    prepared_circle_assets: List[tuple[Path, str, Path]] = []
    for fname in circle_image_files:
        _source, logical_ref, _root = prepare_asset(out_dir, fname, fname, "circle")
        prepared_circle_assets.append((_source, logical_ref, out_dir))

    prepared_item_assets: List[tuple[Path, str, Path]] = []
    for fname in item_image_files:
        _source, logical_ref, _root = prepare_asset(out_dir, fname, fname, "item")
        prepared_item_assets.append((_source, logical_ref, out_dir))

    prepared_map_assets: List[tuple[Path, str, Path]] = []
    for fname in map_image_files:
        _source, logical_ref, _root = prepare_asset(out_dir, fname, fname, "map")
        prepared_map_assets.append((_source, logical_ref, out_dir))

    prepared_default_assets: List[tuple[Path, str, Path]] = []
    if not single_event_sync and cm is not None and cm.cuts_dir.exists():
        cuts_root = cm.cuts_dir.resolve()
        for cut_path in cm.cuts_dir.iterdir():
            if not cut_path.is_file():
                continue
            relative_name = cut_path.relative_to(cm.cuts_dir).as_posix()
            _source, logical_ref, _root = prepare_asset(
                # Keep the legacy logical member based on the filename (the
                # mobile importer enumerates only the default_cuts root),
                # while still resolving the actual source relative to its
                # canonical root so nested files/symlinks cannot escape.
                cuts_root, relative_name, f"default_cuts/{cut_path.name}", "default cut"
            )
            prepared_default_assets.append((_source, logical_ref, cuts_root))

    zip_path.parent.mkdir(parents=True, exist_ok=True)

    circle_count = 0
    item_count = 0
    map_count = 0
    event_image_count = 0
    default_cut_count = 0

    asset_manifest: Dict[str, Any] = {
        "format": "eventtrail_asset_manifest",
        "format_version": 1,
        "assets": {},
        "aliases": {},
    }
    added_assets: set[str] = set()

    def add_asset(
        zf: zipfile.ZipFile,
        source_path: Path,
        archive_name: str,
        source_root: Path,
    ) -> bool:
        # Re-resolve at copy time as well as preflight time to close a symlink
        # swap TOCTOU window between validation and ZIP insertion.
        try:
            relative_ref = source_path.resolve().relative_to(source_root.resolve()).as_posix()
        except ValueError as exc:
            raise ValueError(f"asset escapes owning root: {source_path}") from exc
        source_path, _ = _resolve_contained_asset(
            source_root, relative_ref, label="asset"
        )
        logical_name = _safe_archive_path(archive_name)
        if single_event_sync and logical_name.casefold().startswith("default_cuts/"):
            # A circle may still point at a shared default cut.  It is not an
            # event-owned asset and must not create a sync manifest alias.
            return False
        if not source_path.exists() or not source_path.is_file():
            return False
        digest = hashlib.sha256()
        with open(source_path, "rb") as f:
            for chunk in iter(lambda: f.read(1024 * 1024), b""):
                digest.update(chunk)
        content_hash = digest.hexdigest()
        ext = source_path.suffix.lower() or Path(logical_name).suffix.lower() or ".bin"
        asset_name = f"assets/sha256/{content_hash[:2]}/{content_hash}{ext}"
        if asset_name not in added_assets:
            zf.write(str(source_path), asset_name)
            added_assets.add(asset_name)
        asset = asset_manifest["assets"].setdefault(
            content_hash,
            {
                "algorithm": "sha256",
                "hash": content_hash,
                "path": asset_name,
                "size": source_path.stat().st_size,
                "original_names": [],
            },
        )
        if logical_name not in asset["original_names"]:
            asset["original_names"].append(logical_name)
        asset_manifest["aliases"][logical_name] = asset_name
        return True

    with _atomic_zipfile(zip_path) as zf:
        # event.json
        zf.writestr("event.json", json.dumps(data, ensure_ascii=False, indent=2))

        if not single_event_sync and cm is not None:
            # circle_master.json（サークルマスターデータ）
            zf.writestr(
                "circle_master.json", json.dumps(cm.to_dict(), ensure_ascii=False, indent=2)
            )

        for source_path, archive_name, source_root in prepared_default_assets:
            if add_asset(zf, source_path, archive_name, source_root):
                default_cut_count += 1

        for source_path, archive_name, source_root in prepared_event_assets:
            if add_asset(zf, source_path, archive_name, source_root):
                event_image_count += 1

        for source_path, archive_name, source_root in prepared_circle_assets:
            if add_asset(zf, source_path, archive_name, source_root):
                circle_count += 1

        for source_path, archive_name, source_root in prepared_item_assets:
            if add_asset(zf, source_path, archive_name, source_root):
                item_count += 1

        for source_path, archive_name, source_root in prepared_map_assets:
            if add_asset(zf, source_path, archive_name, source_root):
                map_count += 1

        zf.writestr(
            "asset_manifest.json",
            json.dumps(asset_manifest, ensure_ascii=False, indent=2),
        )

    total_size = zip_path.stat().st_size

    return {
        "status": "ok",
        "job": "create_mobile_zip",
        "timestamp": _utc_now_iso(),
        "zip_path": str(zip_path),
        "event_images": event_image_count,
        "circle_images": circle_count,
        "item_images": item_count,
        "map_images": map_count,
        "default_cuts": default_cut_count,
        "total_size": total_size,
    }


_FULL_SYNC_FORMAT = "eventtrail_full_sync"
# `format_version` is intentionally kept at 1 in the full-sync manifest.  The
# current mobile importer (and older released importers) treat this field as a
# capability gate, so changing it would make an otherwise complete payload
# unreadable.  New importers can opt into the additive v2 fields via
# `manifest_version`/`capabilities` below.
_FULL_SYNC_LEGACY_FORMAT_VERSION = 1
_FULL_SYNC_MANIFEST_VERSION = 2
_EVENT_UID_NAMESPACE = uuid.UUID("3f0f71f7-5f07-4e5c-9ad9-8f2f9a5f1c4a")


def _canonical_json_bytes(value: Any) -> bytes:
    """Return deterministic JSON bytes for hashes and manifest metadata.

    Event JSON is deliberately *not* rewritten with this representation.  It
    is used only for derived values, keeping unknown fields and the original
    on-disk bytes untouched in the sync archive.
    """

    return json.dumps(
        value,
        ensure_ascii=False,
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    ).encode("utf-8")


def _first_event_identifier(value: Any) -> Optional[str]:
    """Find an explicit stable identifier without interpreting arbitrary data.

    Existing event files have appeared with both root-level and ``event`` /
    ``metadata`` identifiers.  Keep this lookup narrow so an item/circle's
    generic ``id`` cannot accidentally become the event identity.
    """

    if not isinstance(value, dict):
        return None
    for key in (
        "event_uid",
        "event_id",
        "event_uuid",
        "stable_event_uid",
        "stable_uid",
        "uuid",
    ):
        candidate = value.get(key)
        if candidate not in (None, "") and not isinstance(candidate, (dict, list)):
            return str(candidate).strip() or None

    # ``id`` is accepted only in the nested event object, where legacy
    # generators used it for the upstream event identifier.
    event = value.get("event")
    if isinstance(event, dict):
        for key in ("event_uid", "event_id", "event_uuid", "stable_uid", "uuid", "id"):
            candidate = event.get(key)
            if candidate not in (None, "") and not isinstance(candidate, (dict, list)):
                return str(candidate).strip() or None

    metadata = value.get("metadata")
    if isinstance(metadata, dict):
        for key in ("event_uid", "event_id", "event_uuid", "stable_uid", "uuid"):
            candidate = metadata.get(key)
            if candidate not in (None, "") and not isinstance(candidate, (dict, list)):
                return str(candidate).strip() or None
    return None


def _stable_event_uid(event_data: Any, event_dir: Optional[Path] = None) -> str:
    """Return a slug-independent deterministic UID for an event.

    Prefer an explicit ID authored by the source data.  For older event files,
    derive a UUID5 from durable event identity fields (URL/date/name/venue and
    creation timestamp).  The directory slug is deliberately never included;
    a user can rename ``events/<slug>`` without changing the mobile event key.
    As a final fallback the complete parsed JSON is used, which still avoids a
    slug dependency and preserves deterministic behaviour for legacy/minimal
    files.  The desktop owner-aware preflight persists this initial value before
    invoking the read-only full-sync generator, so later metadata edits retain
    the same identifier.
    """

    explicit = _first_event_identifier(event_data)
    if explicit:
        seed = {"kind": "explicit", "value": explicit}
    else:
        root = event_data if isinstance(event_data, dict) else {}
        event = root.get("event") if isinstance(root.get("event"), dict) else {}
        # Include all common URL spellings as a sorted list.  URL is the
        # strongest identity signal for generated events, while the remaining
        # fields keep offline/manual events distinct.
        urls: list[str] = []
        for key in ("url", "event_url", "source_url"):
            value = event.get(key)
            if isinstance(value, str) and value.strip():
                urls.append(value.strip())
        for key in ("urls", "event_urls", "source_urls"):
            value = event.get(key)
            if isinstance(value, str) and value.strip():
                urls.append(value.strip())
            elif isinstance(value, list):
                urls.extend(str(item).strip() for item in value if str(item).strip())
        urls = sorted(set(urls))
        identity = {
            "url": urls,
            "date": event.get("date"),
            "name": event.get("name"),
            "venue": event.get("venue"),
            "organizer": event.get("organizer"),
            "created_at": event.get("created_at"),
        }
        if any(value not in (None, "", [], {}) for value in identity.values()):
            seed = {"kind": "identity", "value": identity}
        else:
            # No usable metadata (e.g. a hand-written minimal fixture).  The
            # content is still independent of the on-disk slug.
            seed = {"kind": "content", "value": root}

    return uuid.uuid5(_EVENT_UID_NAMESPACE, _canonical_json_bytes(seed).decode("utf-8")).hex


def _sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def _safe_archive_path(path: str) -> str:
    """Normalize a relative ZIP member and reject traversal/absolute paths."""

    normalized = str(path).replace("\\", "/")
    if "\x00" in normalized:
        raise ValueError("archive path contains NUL byte")
    # Drive-qualified/drive-relative and UNC paths are not safe archive
    # members even when running on POSIX (``C:foo`` is drive-relative on
    # Windows and must not be treated as a normal logical name).
    if normalized.startswith("/") or re.match(r"^[A-Za-z]:", normalized) or normalized.startswith("//"):
        raise ValueError(f"archive path must be relative: {path}")
    parts = [part for part in normalized.split("/") if part not in ("", ".")]
    if any(part == ".." for part in parts):
        raise ValueError(f"archive path traversal is not allowed: {path}")
    if not parts:
        raise ValueError("archive path is empty")
    return "/".join(parts)


def _resolve_contained_asset(
    root: Path, reference: str, *, label: str
) -> tuple[Path, str]:
    """Resolve an asset reference while enforcing root containment.

    ``Path(root) / absolute`` resets the root on Windows, and ``..``/symlink
    paths can escape it on every platform.  Normalize and validate the
    logical reference before joining, then resolve the candidate to catch
    symlinks that point outside the owning output/default-cuts directory.
    """

    if not isinstance(reference, str) or not reference.strip():
        raise ValueError(f"{label} asset reference must be a non-empty relative path")
    logical = _safe_archive_path(reference.strip())
    root_resolved = root.resolve()
    candidate = root_resolved.joinpath(*logical.split("/"))
    candidate_resolved = candidate.resolve(strict=False)
    try:
        candidate_resolved.relative_to(root_resolved)
    except ValueError as exc:
        raise ValueError(
            f"{label} asset escapes owning directory: {reference}"
        ) from exc
    return candidate_resolved, logical


def _event_asset_entries(event_dir: Path, skip_path: Path) -> List[Dict[str, Any]]:
    """Collect deterministic content metadata for every event-directory file."""

    entries: List[Dict[str, Any]] = []
    event_root = event_dir.resolve()
    skip_resolved = skip_path.resolve()
    event_json_resolved = (event_dir / "event.json").resolve()
    for file_path in sorted(event_dir.rglob("*"), key=lambda item: item.as_posix()):
        if not file_path.is_file():
            continue
        resolved = file_path.resolve()
        if (
            resolved in (skip_resolved, event_json_resolved)
            or file_path.suffix.lower() == ".zip"
        ):
            continue
        # Do not follow a symlink outside the event root.  Such a file would
        # otherwise make the manifest/hash depend on arbitrary host content.
        try:
            resolved.relative_to(event_root)
        except ValueError as exc:
            raise ValueError(f"event asset escapes event directory: {file_path}") from exc
        rel = _safe_archive_path(file_path.relative_to(event_dir).as_posix())
        entries.append(
            {
                "path": rel,
                "algorithm": "sha256",
                "hash": _sha256_file(file_path),
                "size": file_path.stat().st_size,
            }
        )
    return entries


def _asset_set_hash(asset_entries: Iterable[Dict[str, Any]]) -> str:
    """Hash the sorted logical-path/content set for one event."""

    sorted_entries = sorted(
        (
            {
                "path": str(entry.get("path") or ""),
                "algorithm": str(entry.get("algorithm") or "sha256"),
                "hash": str(entry.get("hash") or ""),
                "size": int(entry.get("size") or 0),
            }
            for entry in asset_entries
        ),
        key=lambda entry: entry["path"],
    )
    return hashlib.sha256(_canonical_json_bytes(sorted_entries)).hexdigest()


def _event_content_hash(
    event_data: Any, asset_entries: Optional[Iterable[Dict[str, Any]]] = None
) -> str:
    """Hash event JSON (including unknown fields) and, when supplied, assets.

    Passing the sorted asset descriptors makes the manifest's content hash
    change when an image/file changes while retaining a stable value across
    JSON formatting/key-order differences.
    """

    payload: Any = event_data
    if asset_entries is not None:
        payload = {
            "event": event_data,
            "assets": sorted(
                (
                    {
                        "path": str(entry.get("path") or ""),
                        "algorithm": str(entry.get("algorithm") or "sha256"),
                        "hash": str(entry.get("hash") or ""),
                        "size": int(entry.get("size") or 0),
                    }
                    for entry in asset_entries
                ),
                key=lambda entry: entry["path"],
            ),
        }
    return hashlib.sha256(_canonical_json_bytes(payload)).hexdigest()


def _zip_event_directory(
    zf: zipfile.ZipFile,
    event_dir: Path,
    archive_prefix: str,
    skip_path: Path,
) -> Dict[str, Any]:
    file_count = 0
    image_count = 0
    total_bytes = 0
    image_suffixes = {".jpg", ".jpeg", ".png", ".webp", ".gif"}
    asset_entries: List[Dict[str, Any]] = []
    archived_event_data: Optional[Dict[str, Any]] = None

    event_root = event_dir.resolve()
    skip_resolved = {skip_path.resolve()}
    temp_output = getattr(zf, "_eventtrail_temp_path", None)
    if temp_output:
        skip_resolved.add(Path(temp_output).resolve())
    for file_path in event_dir.rglob("*"):
        if not file_path.is_file():
            continue
        if file_path.resolve() in skip_resolved:
            continue
        if file_path.suffix.lower() == ".zip":
            continue
        is_event_json = file_path.resolve() == (event_dir / "event.json").resolve()

        try:
            discovered_lstat = file_path.lstat()
            # Resolve twice: the first result describes the path seen during
            # directory enumeration, while the second is the copy-time
            # identity check.  If a symlink is swapped between those points,
            # fail closed instead of following the new target.
            discovered_path = file_path.resolve(strict=True)
            discovered_path.relative_to(event_root)
            copy_path = file_path.resolve(strict=True)
            copy_path.relative_to(event_root)
            copy_lstat = file_path.lstat()
        except (FileNotFoundError, RuntimeError, OSError, ValueError) as exc:
            raise ValueError(f"event asset escapes event directory: {file_path}") from exc
        if copy_path != discovered_path:
            raise ValueError(f"event asset changed during sync: {file_path}")
        if not os.path.samestat(discovered_lstat, copy_lstat):
            raise ValueError(f"event asset changed during sync: {file_path}")
        try:
            expected_stat = copy_path.stat()
        except OSError as exc:
            raise ValueError(f"event asset is not readable: {file_path}") from exc
        if not stat.S_ISREG(expected_stat.st_mode):
            raise ValueError(f"event asset is not a regular file: {file_path}")
        rel_path = _safe_archive_path(file_path.relative_to(event_dir).as_posix())
        member_name = _safe_archive_path(f"{archive_prefix}/{rel_path}")
        # Stream each file once through the ZIP writer while calculating its
        # digest.  The previous zf.write()+second traversal doubled disk I/O
        # for large full-sync bundles (hundreds of MB of images).
        digest = hashlib.sha256()
        size = 0
        captured_event_json = bytearray() if is_event_json else None
        # Open the resolved target rather than the original (possibly
        # symlinked) spelling.  Compare the descriptor identity after opening
        # so a regular file -> symlink swap between resolve() and os.open()
        # cannot leak bytes outside event_root.  On POSIX O_NOFOLLOW adds a
        # kernel-level final-component check; descriptor validation remains
        # useful on platforms without that flag (notably Windows).
        open_flags = os.O_RDONLY | getattr(os, "O_BINARY", 0)
        open_flags |= getattr(os, "O_NOFOLLOW", 0)
        try:
            source_fd = os.open(str(copy_path), open_flags)
        except OSError as exc:
            raise ValueError(f"event asset could not be opened safely: {file_path}") from exc
        try:
            actual_stat = os.fstat(source_fd)
            if not os.path.samestat(expected_stat, actual_stat):
                raise ValueError(f"event asset changed during sync: {file_path}")
            with os.fdopen(source_fd, "rb") as source, zf.open(
                member_name, "w", force_zip64=True
            ) as target:
                source_fd = -1
                for chunk in iter(lambda: source.read(1024 * 1024), b""):
                    digest.update(chunk)
                    target.write(chunk)
                    size += len(chunk)
                    if captured_event_json is not None:
                        captured_event_json.extend(chunk)
        finally:
            if source_fd >= 0:
                os.close(source_fd)
        # event.json remains a complete logical payload for legacy importers,
        # but it is not an image/asset-set member (the event content hash
        # already covers its parsed JSON).
        if not is_event_json:
            asset_entries.append(
                {
                    "path": rel_path,
                    "algorithm": "sha256",
                    "hash": digest.hexdigest(),
                    "size": size,
                }
            )
        elif captured_event_json is not None:
            try:
                parsed_event = json.loads(bytes(captured_event_json).decode("utf-8-sig"))
            except (UnicodeDecodeError, json.JSONDecodeError) as exc:
                raise ValueError(f"archived event.json is invalid: {file_path}") from exc
            if not isinstance(parsed_event, dict):
                raise ValueError(f"archived event.json root must be an object: {file_path}")
            archived_event_data = parsed_event
        file_count += 1
        total_bytes += size
        if file_path.suffix.lower() in image_suffixes:
            image_count += 1

    return {
        "files": file_count,
        "images": image_count,
        "bytes": total_bytes,
        "assets": asset_entries,
        "event_data": archived_event_data,
    }


def _job_create_mobile_full_sync_zip(payload: Dict[str, Any]) -> Dict[str, Any]:
    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    zip_output_path = payload.get("zip_output_path")
    zip_path = (
        Path(zip_output_path)
        if zip_output_path
        else _default_mobile_full_sync_zip_path(project_root)
    )
    events_dir = project_root / "events"
    if not events_dir.exists():
        raise FileNotFoundError(f"events directory not found: {events_dir}")

    event_dirs = [
        p
        for p in sorted(events_dir.iterdir(), key=lambda item: item.name)
        if p.is_dir() and (p / "event.json").exists()
    ]

    zip_path.parent.mkdir(parents=True, exist_ok=True)
    zip_resolved = zip_path.resolve()
    bundle_events: List[Dict[str, Any]] = []
    event_count = 0
    file_count = 0
    image_count = 0
    default_cut_count = 0
    # Keep a top-level manifest in addition to the per-event hash fields.  It
    # is additive: logical event paths are still copied below, so old mobile
    # importers never need to understand content-addressed metadata.
    asset_manifest: Dict[str, Any] = {
        "format": "eventtrail_asset_manifest",
        "format_version": 1,
        "manifest_version": _FULL_SYNC_MANIFEST_VERSION,
        "algorithm": "sha256",
        "assets": {},
        "aliases": {},
        "events": {},
    }

    # UID persistence belongs to the desktop event owner lifecycle.  This
    # Python generator is deliberately read-only: it validates that preflight
    # completed before opening the atomic output archive and never rewrites an
    # event.json behind an open desktop session.
    prepared_events: List[tuple[Path, str]] = []
    for event_dir in event_dirs:
        event_json = event_dir / "event.json"
        try:
            event_data = json.loads(event_json.read_text(encoding="utf-8-sig"))
        except (OSError, UnicodeDecodeError, json.JSONDecodeError) as exc:
            raise ValueError(f"event.json is not readable valid JSON: {event_json}") from exc
        if not isinstance(event_data, dict):
            raise ValueError(f"event.json root must be an object: {event_json}")
        event_uid = _first_event_identifier(event_data)
        if not event_uid:
            raise ValueError(
                f"event UID is missing; run desktop full-sync preflight first: {event_json}"
            )
        prepared_events.append((event_dir, event_uid))

    with _atomic_zipfile(zip_path) as zf:
        for event_dir, event_uid in prepared_events:
            event_json = event_dir / "event.json"

            slug = event_dir.name
            archive_prefix = _safe_archive_path(f"events/{slug}")
            counts = _zip_event_directory(zf, event_dir, archive_prefix, zip_resolved)
            event_data = counts.get("event_data")
            if not isinstance(event_data, dict):
                raise ValueError(f"event.json was not archived: {event_json}")
            archived_uid = _first_event_identifier(event_data)
            if archived_uid != event_uid:
                raise ValueError(f"event UID changed during full sync: {event_json}")
            event_count += 1
            file_count += counts["files"]
            image_count += counts["images"]

            meta = event_data.get("event", {}) if isinstance(event_data, dict) else {}
            # _zip_event_directory computes content metadata while streaming
            # each file, avoiding a second full event-directory traversal.
            assets = counts.get("assets", [])
            content_hash = _event_content_hash(event_data, assets)
            asset_hash = _asset_set_hash(assets)
            event_asset_manifest: List[Dict[str, Any]] = []
            for asset in assets:
                logical_path = f"{archive_prefix}/{asset['path']}"
                manifest_asset = dict(asset)
                manifest_asset["path"] = logical_path
                event_asset_manifest.append(manifest_asset)
                digest = str(asset["hash"])
                shared_asset = asset_manifest["assets"].setdefault(
                    digest,
                    {
                        "algorithm": asset["algorithm"],
                        "hash": digest,
                        "size": asset["size"],
                        "paths": [],
                    },
                )
                if logical_path not in shared_asset["paths"]:
                    shared_asset["paths"].append(logical_path)
                # The direct logical file remains in the ZIP for old clients;
                # aliases let new clients locate an asset without re-reading
                # event JSON or copying duplicate bytes.
                asset_manifest["aliases"][logical_path] = logical_path
            asset_manifest["events"][event_uid] = {
                "event_uid": event_uid,
                "asset_set_hash": asset_hash,
                "assets": event_asset_manifest,
            }
            bundle_events.append(
                {
                    "slug": slug,
                    # Keep the v1 logical payload fields unchanged.
                    "path": f"{archive_prefix}/event.json",
                    "name": meta.get("name") or slug,
                    "date": meta.get("date"),
                    "file_count": counts["files"],
                    "image_count": counts["images"],
                    # Additive v2 fields.  They are optional for importers and
                    # do not turn this full payload into a delta manifest.
                    "event_uid": event_uid,
                    "content_hash": content_hash,
                    "asset_set_hash": asset_hash,
                    "asset_manifest_path": "asset_manifest.json",
                }
            )

        cm_path = project_root / "circle_master.json"
        if cm_path.exists():
            zf.write(str(cm_path), "circle_master.json")
            file_count += 1

        cuts_dir = project_root / "default_cuts"
        if cuts_dir.exists():
            for file_path in cuts_dir.rglob("*"):
                if not file_path.is_file():
                    continue
                try:
                    file_path.resolve().relative_to(cuts_dir.resolve())
                except ValueError as exc:
                    raise ValueError(
                        f"default cut asset escapes default_cuts directory: {file_path}"
                    ) from exc
                rel_path = file_path.relative_to(cuts_dir).as_posix()
                zf.write(str(file_path), _safe_archive_path(f"default_cuts/{rel_path}"))
                file_count += 1
                default_cut_count += 1

        manifest = {
            "format": _FULL_SYNC_FORMAT,
            # Keep v1 for old clients.  New importers can opt into the fields
            # below by checking manifest_version/capabilities.
            "format_version": _FULL_SYNC_LEGACY_FORMAT_VERSION,
            "manifest_version": _FULL_SYNC_MANIFEST_VERSION,
            "sync_mode": "full",
            "capabilities": [
                "stable_event_uid",
                "event_content_hash",
                "asset_set_hash",
                "asset_manifest",
            ],
            "generated_at": _utc_now_iso(),
            "event_count": event_count,
            "events": bundle_events,
            "includes": {
                "circle_master": cm_path.exists(),
                "default_cuts": default_cut_count,
            },
            "asset_manifest_path": "asset_manifest.json",
        }
        zf.writestr("sync_bundle.json", json.dumps(manifest, ensure_ascii=False, indent=2))
        zf.writestr(
            "asset_manifest.json",
            json.dumps(asset_manifest, ensure_ascii=False, indent=2),
        )

    return {
        "status": "ok",
        "job": "create_mobile_full_sync_zip",
        "timestamp": _utc_now_iso(),
        "zip_path": str(zip_path),
        "event_count": event_count,
        "file_count": file_count,
        "image_count": image_count,
        "default_cut_count": default_cut_count,
        "total_size": zip_path.stat().st_size,
    }


def _preview_site_parsing(payload: Dict[str, Any]):
    from src.models.config import SiteParsingConfig

    if "_preview_v1" in payload:
        settings = payload["_preview_v1"]["site"]
        return SiteParsingConfig(**settings) if settings else None

    # サイトパース専用モデル
    sp_raw = payload.get("site_parsing")
    site_parsing_config = None
    if sp_raw and isinstance(sp_raw, dict):
        site_reasoning_effort = sp_raw.get(
            "reasoning_effort",
            sp_raw.get("api_reasoning_effort", "medium"),
        )
        site_parsing_config = SiteParsingConfig(
            codex_model=sp_raw.get("codex_model", "gpt-5.4"),
            api_model=sp_raw.get("api_model", "gpt-5.6-sol"),
            reasoning_effort=site_reasoning_effort,
            api_reasoning_effort=site_reasoning_effort,
            prefer_cli=sp_raw.get("prefer_cli", True),
            cli_timeout=sp_raw.get(
                "cli_timeout",
                payload.get("text_llm_cli_timeout", 900),
            ),
            provider=sp_raw.get("provider"),
            model=sp_raw.get("model"),
            effort=sp_raw.get("effort"),
            cli_model_map=sp_raw.get("cli_model_map", {}),
            cli_effort_map=sp_raw.get("cli_effort_map", {}),
            fallback_provider=sp_raw.get("fallback_provider"),
            fallback_model=sp_raw.get("fallback_model"),
            fallback_effort=sp_raw.get("fallback_effort"),
            fallback_enabled=sp_raw.get(
                "fallback_enabled",
                payload.get("text_fallback_llm_enabled", True),
            ),
        )
    return site_parsing_config


def _preview_model(payload: Dict[str, Any], default: str):
    if "_preview_v1" in payload:
        return payload["_preview_v1"]["model"]
    # モデル設定
    raw_model = payload.get("model", default)
    models = (
        [m.strip() for m in raw_model.split(",") if m.strip()]
        if isinstance(raw_model, str)
        else [raw_model]
    )
    return models[0] if models else None


def _preview_client(payload: Dict[str, Any], model: str, project_root: Path):
    from src.utils.llm_client import LLMClient
    from src.utils.llm_attempts import api_models_from_attempts, build_text_llm_attempts

    text_attempts = build_text_llm_attempts(
        payload.get("text_llm_provider", "api"),
        model,
        payload.get("text_llm_cli_models", {}),
        payload.get("text_llm_cli_efforts", {}),
        payload.get("text_fallback_llm_provider", "cli:codex"),
        payload.get("text_fallback_llm_model", "gpt-5.5"),
        payload.get("text_fallback_llm_effort", "medium"),
        fallback_enabled=payload.get("text_fallback_llm_enabled", True),
    )
    return LLMClient(
        model=api_models_from_attempts(text_attempts),
        attempts=text_attempts,
        cli_model_map=payload.get("text_llm_cli_models", {}),
        cli_effort_map=payload.get("text_llm_cli_efforts", {}),
        cli_timeout=payload.get("text_llm_cli_timeout", 900),
        cli_cwd=str(project_root),
        reasoning_effort=payload.get("api_reasoning_effort", "medium"),
        api_reasoning_effort_map=payload.get("api_reasoning_effort_map", {}),
    )


def _standalone_reparse_prompt(payload: Dict[str, Any]) -> str:
    """Rust 経由でない Python 単体呼び出し用。"""
    html_context = payload["html_context"]
    feedback = payload["feedback"]
    # 前回の結果をプロンプトに含める
    previous_result = payload.get("previous_result", [])
    prev_sample = ""
    if previous_result:
        import json as _json

        prev_sample = f"\n\n前回の抽出結果（最初の5件）:\n```json\n{_json.dumps(previous_result[:5], ensure_ascii=False, indent=2)}\n```\n"

    return f"""以下のHTMLからサークルリストの情報を抽出してください。

前回の抽出結果にユーザーから以下の修正指示がありました:
{feedback}
{prev_sample}
このフィードバックを反映して、正しく抽出し直してください。

HTML:
{html_context}

以下のJSON形式で返してください:
{{
    "circles": [
        {{
            "name": "サークル名",
            "penname": "ペンネーム（作者名）",
            "space": "スペース番号",
            "hall": "ホール名",
            "twitter_url": "Twitter/X URL",
            "website_url": "WebサイトURL"
        }}
    ]
}}

可能な限り多くのサークル情報を抽出してください。
JSONのみを返してください。
"""


def _job_parse_site_preview(payload: Dict[str, Any]) -> Dict[str, Any]:
    """HTML取得+サークル抽出のみ実行（画像DLなし）。プレビュー用。"""
    url = payload.get("url")
    if not url:
        raise ValueError("Missing required field: url")

    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()

    # プロジェクトルートをPYTHONPATHに追加
    proj_str = str(project_root)
    if proj_str not in sys.path:
        sys.path.insert(0, proj_str)

    # .envをロード（APIキー用）
    try:
        from dotenv import load_dotenv

        load_dotenv(project_root / ".env")
    except ImportError:
        pass

    from src.models import SiteConfig, ExtractorConfig
    from src.adapters import AdapterFactory
    from src.utils.pattern_manager import PatternManager
    from src.utils.downloader import Downloader
    from src.utils.cookie_loader import load_cookies_for_url
    from bs4 import BeautifulSoup

    site_type = AdapterFactory.detect_site_type(url)

    model = _preview_model(payload, "gpt-5-mini")
    site_parsing_config = _preview_site_parsing(payload)

    site_config = SiteConfig(
        site_type=site_type,
        base_url=url,
        event_name=str(payload.get("event_name") or ""),
        extractor_config=ExtractorConfig(),
        use_llm=True,
        llm_model=model or "gpt-5.6-sol",
        text_llm_provider=payload.get("text_llm_provider", "api"),
        text_llm_cli_models=payload.get("text_llm_cli_models", {}),
        text_llm_cli_efforts=payload.get("text_llm_cli_efforts", {}),
        text_llm_cli_timeout=payload.get("text_llm_cli_timeout", 900),
        api_reasoning_effort=payload.get("api_reasoning_effort", "medium"),
        api_reasoning_effort_map=payload.get("api_reasoning_effort_map", {}),
        text_fallback_llm_provider=payload.get(
            "text_fallback_llm_provider", "cli:codex"
        ),
        text_fallback_llm_model=payload.get(
            "text_fallback_llm_model", "gpt-5.5"
        ),
        text_fallback_llm_effort=payload.get(
            "text_fallback_llm_effort", "medium"
        ),
        text_fallback_llm_enabled=payload.get(
            "text_fallback_llm_enabled", True
        ),
        image_llm_provider=payload.get("image_llm_provider")
        or DEFAULT_IMAGE_PRIMARY_PROVIDER,
        image_llm_model=payload.get("image_llm_model")
        or model or DEFAULT_IMAGE_PRIMARY_MODEL,
        image_llm_effort=payload.get("image_llm_effort")
        or DEFAULT_IMAGE_PRIMARY_EFFORT,
        image_fallback_llm_provider=payload.get(
            "image_fallback_llm_provider"
        ) or DEFAULT_IMAGE_FALLBACK_PROVIDER,
        image_fallback_llm_model=payload.get(
            "image_fallback_llm_model"
        ) or DEFAULT_IMAGE_FALLBACK_MODEL,
        image_fallback_llm_effort=payload.get(
            "image_fallback_llm_effort"
        ) or DEFAULT_IMAGE_FALLBACK_EFFORT,
        image_fallback_llm_enabled=payload.get(
            "image_fallback_llm_enabled", True
        ),
        image_api_reasoning_effort_map=payload.get(
            "image_api_reasoning_effort_map", {}
        ),
        catalog_additional_prompt=payload.get("catalog_additional_prompt", ""),
        site_parsing_config=site_parsing_config,
        cookie_file=payload.get("cookie_file"),
    )

    # Cookie読み込み
    cookies = load_cookies_for_url(
        url,
        cookie_file=site_config.cookie_file,
        project_root=project_root,
    )

    # HTML取得
    downloader = Downloader(
        headers=site_config.headers, timeout=30, retry_count=3, cookies=cookies
    )
    html_content = downloader.fetch_content(url)
    soup = BeautifulSoup(html_content or "", "html.parser")

    # アダプター作成・サークル抽出
    llm_client = _preview_client(payload, site_config.llm_model, project_root)
    pattern_manager = PatternManager()
    adapter = AdapterFactory.create_adapter(
        site_config, llm_client, pattern_manager, session=downloader.session
    )
    event = adapter.extract_event_info(soup)
    circles = adapter.extract_circles(soup)

    # LLMに渡したHTMLコンテキストを取得（再パース用）
    html_context = ""
    if hasattr(adapter, "_get_circle_context"):
        html_context = adapter._get_circle_context(soup)

    result = {
        "status": "ok",
        "event": event.to_dict() if hasattr(event, "to_dict") else {},
        "circles": [
            {
                "name": c.name,
                "penname": c.penname,
                "space": c.space,
                "hall": c.hall,
                "twitter_url": c.twitter_url,
                "website_url": c.website_url,
            }
            for c in circles
        ],
        "html_context": html_context,
        "adapter_type": type(adapter).__name__,
    }
    if "_preview_v1" in payload:
        result["_preview_v1"] = True
    else:
        result.update(job="parse_site_preview", timestamp=_utc_now_iso(), circle_count=len(circles))
    return result


def _job_reparse_with_feedback(payload: Dict[str, Any]) -> Dict[str, Any]:
    """ユーザーの修正指示をもとにHTMLを再パースする。"""
    html_context = payload.get("html_context")
    feedback = payload.get("feedback")
    if not html_context:
        raise ValueError("Missing required field: html_context")
    if not feedback:
        raise ValueError("Missing required field: feedback")

    project_root = Path(payload.get("project_root") or Path.cwd()).resolve()
    proj_str = str(project_root)
    if proj_str not in sys.path:
        sys.path.insert(0, proj_str)

    # .envをロード（APIキー用）
    try:
        from dotenv import load_dotenv

        load_dotenv(project_root / ".env")
    except ImportError:
        pass

    from src.utils.site_parsing_llm import parse_with_high_end_model

    native = payload.get("_preview_v1")
    prompt = native["prompt"] if native else _standalone_reparse_prompt(payload)
    spc = _preview_site_parsing(payload)
    circles = []

    # 同一プロセス・同一期限内で通常モデルへ切り替えるため、一次応答だけここで判定。
    if spc:
        try:
            result = parse_with_high_end_model(prompt, spc)
            data = json.loads(result)
            circles = data.get("circles", [])
        except Exception as e:
            sys.stderr.write(f"高性能モデルでの再パース失敗: {e}\n")

    # 高性能モデルが使えない/失敗した場合は通常LLMにフォールバック
    if not circles:
        try:
            model = _preview_model(payload, "gpt-5.6-sol") or "gpt-5.6-sol"
            client = _preview_client(payload, model, project_root)
            result = client.extract_data(prompt)
            if native:
                return {"status": "ok", "_preview_v1": True, "response": result, "html_context": html_context}
            data = json.loads(result)
            circles = data.get("circles", [])
        except Exception as e:
            sys.stderr.write(f"通常LLMでの再パース失敗: {e}\n")

    if native:
        return {"status": "ok", "_preview_v1": True, "circles": circles, "html_context": html_context}

    return {
        "status": "ok" if circles else "error",
        "job": "reparse_with_feedback",
        "timestamp": _utc_now_iso(),
        "circles": circles,
        "circle_count": len(circles),
        "html_context": html_context,
    }


def run_job(job: str, payload: Dict[str, Any]) -> Dict[str, Any]:
    if job == "ping":
        return _job_ping(payload)
    if job == "validate_crawl":
        return _job_validate_crawl(payload)
    if job == "probe_grok_search":
        return _job_probe_grok_search(payload)
    if job == "list_model_catalog":
        return _job_list_model_catalog(payload)
    if job == "save_crawl_project_config":
        return _job_save_crawl_project_config(payload)
    if job == "extract_twitter_catalogs":
        return _job_extract_twitter_catalogs(payload)
    if job == "run_main_pipeline":
        return _job_run_main_pipeline(payload)
    if job == "load_event_json":
        return _job_load_event_json(payload)
    if job == "save_event_json":
        return _job_save_event_json(payload)
    if job == "validate_mobile_json":
        return _job_validate_mobile_json(payload)
    if job == "auto_place_map_pins":
        return _job_auto_place_map_pins(payload)
    if job == "unlimited_ocr_doctor":
        return _job_unlimited_ocr_doctor(payload)
    if job == "create_mobile_zip":
        return _job_create_mobile_zip(payload)
    if job == "create_mobile_full_sync_zip":
        return _job_create_mobile_full_sync_zip(payload)
    if job == "load_circle_master":
        return _job_load_circle_master(payload)
    if job == "save_circle_master":
        return _job_save_circle_master(payload)
    if job == "merge_circle_master":
        return _job_merge_circle_master(payload)
    if job == "parse_site_preview":
        return _job_parse_site_preview(payload)
    if job == "reparse_with_feedback":
        return _job_reparse_with_feedback(payload)
    if job == "reprocess_circle_from_post":
        return _job_reprocess_circle_from_post(payload)
    if job == "reprocess_circle_from_image":
        return _job_reprocess_circle_from_image(payload)
    if job == "list_jobs":
        return {
            "status": "ok",
            "job": "list_jobs",
            "jobs": [
                "ping",
                "list_jobs",
                "validate_crawl",
                "probe_grok_search",
                "list_model_catalog",
                "save_crawl_project_config",
                "extract_twitter_catalogs",
                "run_main_pipeline",
                "parse_site_preview",
                "reparse_with_feedback",
                "reprocess_circle_from_post",
                "reprocess_circle_from_image",
                "load_event_json",
                "save_event_json",
                "validate_mobile_json",
                "auto_place_map_pins",
                "unlimited_ocr_doctor",
                "create_mobile_zip",
                "create_mobile_full_sync_zip",
                "load_circle_master",
                "save_circle_master",
                "merge_circle_master",
            ],
            "timestamp": _utc_now_iso(),
        }

    raise ValueError(f"Unknown job: {job}")


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description="Desktop bridge for Tauri integration")
    parser.add_argument("--job", default="ping", help="Job name (default: ping)")
    parser.add_argument("--payload", help="Path to JSON payload file")
    parser.add_argument("--payload-json", help="Inline JSON payload")
    return parser


def main() -> int:
    # Windows cp932環境でもUTF-8で出力する
    if sys.stdout.encoding != "utf-8":
        sys.stdout.reconfigure(encoding="utf-8")  # type: ignore[attr-defined]
    if sys.stderr.encoding != "utf-8":
        sys.stderr.reconfigure(encoding="utf-8")  # type: ignore[attr-defined]

    parser = _parser()
    args = parser.parse_args()

    payload: Dict[str, Any] = {}
    try:
        payload = _load_payload(args)
        result = run_job(args.job, payload)
    except Exception as exc:
        result = {
            "status": "error",
            "job": args.job,
            "timestamp": _utc_now_iso(),
            "error_code": type(exc).__name__,
            "error": str(exc),
        }
        if payload.get("run_id"):
            result["run_id"] = payload["run_id"]
        if getattr(exc, "stage", None):
            result["stage"] = exc.stage
        if isinstance(exc, ReprocessDeadlineExceeded):
            result["error_code"] = "deadline_exceeded"
            result["timeout"] = True
            result["stage"] = exc.stage or "python.job"

    sys.stdout.write(json.dumps(result, ensure_ascii=False))
    sys.stdout.write("\n")
    return 0 if result.get("status") == "ok" else 1


if __name__ == "__main__":
    sys.exit(main())
