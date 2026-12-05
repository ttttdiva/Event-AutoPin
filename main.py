#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""
Event AutoPin - メインエントリポイント
様々なイベントサイトからサークル情報を抽出し、指定フォーマットで出力する
"""

import sys
import os
from pathlib import Path
import yaml
import argparse
import asyncio
from copy import deepcopy
import json
import re
from typing import Dict, Any, Union, List, Optional
from dotenv import load_dotenv

from src.models import SiteConfig, OutputConfig, OutputFormat, ExtractorConfig
from src.models.config import SiteParsingConfig, PaginationConfig
from src.adapters import AdapterFactory
from src.formatters import FormatterFactory
from src.core import ExtractionPipeline
from src.utils import setup_logger, LLMClient, ProgressLogger
from src.utils.api_cost_tracker import get_cost_tracker
from src.utils.crawl_execution import CrawlValidationError, normalize_crawl_days
from src.utils.grok_build import GrokBuildError
from src.utils.llm_attempts import (
    api_models_from_attempts,
    build_text_llm_attempts,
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
from src.processors import TwitterPostProcessor, TwitterConfig
from src.processors.twitter_post_processor import _twitter_target_identity_sha256
from src.utils.pattern_manager import PatternManager
from src.utils.json_reprocessor import JSONReprocessor
from src.utils.output_cleanup import protected_output_entry_names
from src.utils.settled_catalog import SettledCatalog, load_settled_catalog


_TWITTER_ACTIVITY_COUNTS = (
    "raw_timeline_post_count", "in_period_post_count", "original_post_count",
    "keyword_candidate_count", "ai_checked_post_count", "ai_filter_call_count",
    "catalog_detected_count", "rate_limited_count", "ai_filter_failed_count",
    "analysis_failed_count", "grok_search_call_count", "grok_search_failed_count",
)
_TWITTER_SAVED_COUNTS = ("saved_catalog_count", "saved_item_count", "saved_item_image_count")


def _saved_catalog_updates(
    before: List[Dict[str, Any]],
    after: List[Dict[str, Any]],
    updated_indices: set[int],
) -> Dict[int, Dict[str, int]]:
    """数えるのは保存対象に反映したおしながきの差分だけ。"""
    saved = {}
    for index in sorted(updated_indices):
        if not 0 <= index < len(after):
            continue
        old = before[index] if index < len(before) else {}
        new = after[index]
        items = new.get("items") or []
        old_items = old.get("items") or []
        saved_items = sum(item not in old_items for item in items)
        def image_paths(circle: Dict[str, Any]) -> set[str]:
            return {
                path for image in (circle.get("item_images") or [])
                if isinstance(image, dict) and isinstance(path := image.get("path"), str) and path
            }

        saved_images = len(image_paths(new) - image_paths(old))
        catalog_status = new.get("catalog_status")
        saved_catalog = bool(
            saved_items or saved_images
            or catalog_status in {"confirmed", "preview", "no_extractable_items", "needs_recheck"}
            and (catalog_status != old.get("catalog_status") or new.get("memo") != old.get("memo"))
        )
        saved[index] = dict(zip(_TWITTER_SAVED_COUNTS, (int(saved_catalog), saved_items, saved_images)))
    return saved


def _record_saved_catalog_counts(
    summary: Dict[str, Any], saved: Dict[int, Dict[str, int]], circles: List[Dict[str, Any]],
) -> None:
    summary.update({key: sum(counts[key] for counts in saved.values()) for key in _TWITTER_SAVED_COUNTS})
    summary["needs_recheck_count"] = sum(circle.get("catalog_status") == "needs_recheck" for circle in circles)
    if summary["needs_recheck_count"] and summary.get("status") == "ok":
        summary["status"] = "partial"
    for target in summary.get("target_outcomes") or []:
        index = target.get("circle_index")
        target.update({key: saved.get(index, {}).get(key, 0) for key in _TWITTER_SAVED_COUNTS})


def _merge_x_account_metadata(event_data: Dict[str, Any], twitter_processor: Any) -> Dict[str, Any]:
    """再処理で得たXアカウント状態を既存metadataへ統合する(取得済みサークルの古い状態は消す)。"""
    from src.utils.x_account_status import merge_x_account_status

    merged = merge_x_account_status(
        (event_data.get("metadata") or {}).get("x_account_status"),
        getattr(twitter_processor, "x_account_status", None),
        event_data.get("circles") or [],
    )
    return {"x_account_status": merged} if merged else {}


def _reprocess_completion_summary(
    initial_targets: List[Dict[str, Any]],
    remaining_targets: List[Dict[str, Any]],
    persisted_update_count: int,
) -> Dict[str, int]:
    """Separate processing attempts and saved updates from target completion."""

    def circle_indexes(targets: List[Dict[str, Any]]) -> set[int]:
        return {
            index
            for target in targets
            if isinstance(target, dict)
            and isinstance((index := target.get("circle_index")), int)
        }

    initially_pending = circle_indexes(initial_targets)
    still_pending = circle_indexes(remaining_targets)
    return {
        # Compatibility field: count event updates produced, not circles whose
        # processing function returned without an exception.
        "saved_successful_count": max(0, int(persisted_update_count)),
        "accepted_completion_count": len(initially_pending - still_pending),
        "remaining_target_count": len(remaining_targets),
    }


def _merge_reprocess_target_outcomes(
    previous_summary: Any,
    current_summary: Dict[str, Any],
    persisted_update_indices: set[int],
    remaining_target_indices: set[int],
) -> List[Dict[str, Any]]:
    """Keep safe per-circle outcomes across bounded reprocess continuations."""
    allowed_fetch_outcomes = {
        "catalog_found",
        "no_catalog_found",
        "queue_unavailable",
        "timeline_unresolved",
        "user_lookup_unresolved",
        "transport_failure",
        "not_observed",
        "processing_error",
        "outcome_unavailable",
        "empty_period",
        "no_original_posts",
        "already_checked",
        "no_keyword_candidates",
        "future_period",
        "rate_limited",
        "ai_filter_failed",
        "analysis_failed",
        "absence_found",
        "account_suspended",
        "account_not_found",
    }
    allowed_processing_statuses = {
        "processed",
        "unresolved",
        "failed",
        "not_attempted",
    }
    allowed_catalog_statuses = {
        "none",
        "confirmed",
        "preview",
        "no_extractable_items",
        "needs_recheck",
        "absence",
    }
    allowed_persistence_statuses = {
        "not_evaluated",
        "saved_update",
        "not_attempted",
        "not_saved_after_processing_failure",
        "normal_no_match",
        "candidate_found_no_persistable_update",
        "no_persistable_update",
        "prior_update_retained",
    }
    allowed_completion_statuses = {"pending", "completed", "unknown"}

    def sanitize(record: Any) -> Optional[Dict[str, Any]]:
        if not isinstance(record, dict):
            return None
        index = record.get("circle_index")
        identity_hash = str(record.get("circle_identity_sha256") or "").lower()
        if (
            not isinstance(index, int)
            or isinstance(index, bool)
            or index < 0
            or not re.fullmatch(r"[0-9a-f]{64}", identity_hash)
        ):
            return None

        def bounded_count(value: Any) -> int:
            if isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= 1_000_000:
                return value
            return 0

        fetch_outcome = str(record.get("fetch_outcome") or "outcome_unavailable")
        processing_status = str(record.get("processing_status") or "not_attempted")
        catalog_status = str(record.get("catalog_status") or "none")
        persistence_status = record.get("persistence_status")
        completion_status = record.get("completion_status")
        return {
            "target_ordinal": bounded_count(record.get("target_ordinal")),
            "circle_index": index,
            "circle_identity_sha256": identity_hash,
            "fetch_outcome": fetch_outcome if fetch_outcome in allowed_fetch_outcomes else "outcome_unavailable",
            "processing_status": processing_status if processing_status in allowed_processing_statuses else "failed",
            "catalog_status": catalog_status if catalog_status in allowed_catalog_statuses else "none",
            "item_count": bounded_count(record.get("item_count")),
            "item_image_count": bounded_count(record.get("item_image_count")),
            **{key: bounded_count(record.get(key)) for key in (*_TWITTER_ACTIVITY_COUNTS, *_TWITTER_SAVED_COUNTS)},
            "persistence_status": (
                persistence_status
                if isinstance(persistence_status, str)
                and persistence_status in allowed_persistence_statuses
                else "not_evaluated"
            ),
            "persisted_update": record.get("persisted_update") if isinstance(record.get("persisted_update"), bool) else None,
            "completion_status": (
                completion_status
                if isinstance(completion_status, str)
                and completion_status in allowed_completion_statuses
                else "unknown"
            ),
        }

    merged: Dict[tuple[int, str], Dict[str, Any]] = {}
    previous_records = (
        previous_summary.get("target_outcomes", [])
        if isinstance(previous_summary, dict)
        else []
    )
    current_records = current_summary.get("target_outcomes", [])
    for record in previous_records if isinstance(previous_records, list) else []:
        safe = sanitize(record)
        if safe:
            merged[(safe["circle_index"], safe["circle_identity_sha256"])] = safe

    for record in current_records if isinstance(current_records, list) else []:
        safe = sanitize(record)
        if not safe:
            continue
        key = (safe["circle_index"], safe["circle_identity_sha256"])
        if safe["processing_status"] == "not_attempted" and key in merged:
            previous = merged[key]
            previous["completion_status"] = (
                "pending"
                if safe["circle_index"] in remaining_target_indices
                else "completed"
            )
            continue
        index = safe["circle_index"]
        previous = merged.get(key)
        if index in persisted_update_indices:
            safe["persistence_status"] = "saved_update"
            safe["persisted_update"] = True
        elif previous and previous.get("persisted_update") is True:
            safe["persistence_status"] = "prior_update_retained"
            safe["persisted_update"] = True
        elif safe["processing_status"] == "not_attempted":
            safe["persistence_status"] = "not_attempted"
            safe["persisted_update"] = None
        elif safe["processing_status"] in {"failed", "unresolved"}:
            safe["persistence_status"] = "not_saved_after_processing_failure"
            safe["persisted_update"] = False
        elif safe["fetch_outcome"] == "no_catalog_found":
            safe["persistence_status"] = "normal_no_match"
            safe["persisted_update"] = False
        elif safe["fetch_outcome"] == "catalog_found":
            safe["persistence_status"] = "candidate_found_no_persistable_update"
            safe["persisted_update"] = False
        else:
            safe["persistence_status"] = "no_persistable_update"
            safe["persisted_update"] = False
        safe["completion_status"] = (
            "pending" if index in remaining_target_indices else "completed"
        )
        merged[key] = safe

    return sorted(
        merged.values(),
        key=lambda record: (record["circle_index"], record["target_ordinal"]),
    )


def _coordinate_failure_payload(
    code: str,
    message: str,
    *,
    stage: str,
    map_number: Optional[int] = None,
    ocr: Optional[Dict[str, Any]] = None,
    **details: Any,
) -> Dict[str, Any]:
    """座標生成の失敗を v2 schema へ揃える（旧文字列errorも許容）。"""

    payload: Dict[str, Any] = {
        "schema_version": 2,
        "status": "failed",
        "stage": stage,
        "error": {"code": str(code), "message": str(message)},
        # Legacy callers historically consumed these flat fields.  Keep them
        # additive so the v2 nested error object remains the canonical shape.
        "error_code": str(code),
        "error_message": str(message),
        "ocr": dict(
            ocr
            if isinstance(ocr, dict)
            else {
                "attempted": False,
                "runner_started": False,
                "candidate_count": 0,
                "validated_count": 0,
            }
        ),
    }
    if map_number is not None:
        payload["map_number"] = map_number
    payload.update(details)
    return payload


def _normalize_saved_coordinate_failure(
    saved: Dict[str, Any], *, map_number: int, fallback_message: str
) -> Dict[str, Any]:
    """新 failure artifact と旧 ``error: str`` を main の summary に統合する。"""

    raw_error = saved.get("error")
    if isinstance(raw_error, dict):
        code = str(raw_error.get("code") or saved.get("error_code") or "unexpected_coordinate_failure")
        message = str(raw_error.get("message") or fallback_message)
    else:
        code = str(saved.get("error_code") or raw_error or "unexpected_coordinate_failure")
        message = str(raw_error or fallback_message)
    stage = str(saved.get("stage") or {
        "event_catalog_empty": "event_catalog",
        "image_read_failed": "input",
        "ocr_runner_failed": "ocr",
        "runner_failed": "ocr",
        "no_numbers": "ocr",
        "ocr_no_numbers": "ocr",
        "number_validation_failed": "number_validation",
        "number_validation_empty": "number_validation",
        "catalog_geometry_quality_gate_failed": "geometry",
        "calibration_safety_gate_failed": "calibration",
        "coordinate_update_zero": "update",
    }.get(code, "unknown"))
    normalized = _coordinate_failure_payload(
        code,
        message,
        stage=stage,
        map_number=int(saved.get("map_number") or map_number),
        ocr=saved.get("ocr") if isinstance(saved.get("ocr"), dict) else None,
    )
    for key in (
        "event_catalog",
        "catalog",
        "geometry_quality",
        "calibration",
        "ocr_diagnostics",
        "raw_count",
        "validated_count",
        "candidate_count",
    ):
        if key in saved:
            normalized[key] = saved[key]
    return normalized


class CircleListGenerator:
    """Event AutoPinのメインクラス（旧API名は互換性のため維持）。"""

    def __init__(self, config_path: str = "config.yaml"):
        """初期化"""
        # 環境変数を読み込み
        load_dotenv(override=True)

        # 設定ファイルを読み込み
        self.config = self._load_config(config_path)

        # ロガーをセットアップ（ファイルログ有効）
        output_dir = self.config["output_dir"]
        log_dir = str(Path(output_dir) / "logs")
        self.logger = setup_logger(
            log_level=os.environ.get("LOG_LEVEL", "INFO"), log_dir=log_dir
        )

        self.logger.info("Event AutoPin初期化完了")
        # GUI/CLIへ返す座標生成の機械可読な診断。既存の event.json 契約には
        # 影響させず、bridge が必要に応じて結果を返せるようにする。
        self.coordinate_generation_summary: Dict[str, Any] = {
            "status": "not_requested",
            "attempted": 0,
            "succeeded": 0,
            "failed": 0,
            "total_updated": 0,
            "maps": [],
        }

    def _get_model_config(self) -> Union[str, List[str]]:
        """モデル設定を取得（単一または複数モデル対応）"""
        # 新形式: models リスト
        if "models" in self.config and isinstance(self.config["models"], list):
            models = self.config["models"][:3]  # 最大3つまで
            if models:
                self.logger.info(f"複数モデル設定を使用: {models}")
                return models

        # 従来形式: model 文字列
        model = self.config.get("model") or DEFAULT_TEXT_PRIMARY_MODEL
        self.logger.info(f"単一モデル設定を使用: {model}")
        return model

    def _load_config(self, config_path: str) -> Dict[str, Any]:
        """設定ファイルを読み込み"""
        config_file = Path(config_path)
        if not config_file.exists():
            raise FileNotFoundError(f"設定ファイルが見つかりません: {config_path}")

        with open(config_file, "r", encoding="utf-8") as f:
            config = yaml.safe_load(f)
        if not isinstance(config, dict):
            raise ValueError("設定ファイルのルートには設定項目を指定してください")
        for key, default in (("days_before", 30), ("days_after", 7)):
            try:
                config[key] = normalize_crawl_days(config.get(key), name=key, default=default)
            except CrawlValidationError:
                config[key] = default
        return config

    def _create_site_config(self) -> SiteConfig:
        """サイト設定を作成"""
        # URLからサイトタイプを自動検出
        url = self.config.get("url", "")
        site_type = AdapterFactory.detect_site_type(url)
        self.logger.info(f"サイトタイプを自動検出: {site_type.value}")

        map_urls = self._configured_map_urls()

        # エクストラクタ設定（デフォルト）
        extractor_config = ExtractorConfig()

        # モデル設定を取得（単一または複数）
        models = self._get_model_config()

        # サイトパース専用モデル設定
        site_parsing_config = None
        sp_raw = self.config.get("site_parsing")
        if sp_raw and isinstance(sp_raw, dict):
            # provider+modelを持つ新形式の構造解析roleは、fallbackキーを
            # 省略した場合に通常text roleを自動注入しない。旧形式
            # (api_model/codex_model)だけ従来の継承fallbackを維持する。
            explicit_structure_role = bool(
                sp_raw.get("provider") and sp_raw.get("model")
            )
            site_reasoning_effort = (
                sp_raw.get("reasoning_effort")
                or sp_raw.get("api_reasoning_effort")
                or DEFAULT_TEXT_PRIMARY_EFFORT
            )
            site_parsing_config = SiteParsingConfig(
                codex_model=sp_raw.get("codex_model") or DEFAULT_TEXT_FALLBACK_MODEL,
                api_model=sp_raw.get("api_model") or DEFAULT_TEXT_PRIMARY_MODEL,
                reasoning_effort=site_reasoning_effort,
                api_reasoning_effort=site_reasoning_effort,
                prefer_cli=sp_raw.get("prefer_cli", True),
                provider=sp_raw.get("provider"),
                model=sp_raw.get("model"),
                effort=sp_raw.get("effort"),
                cli_model_map=sp_raw.get("cli_model_map", {}),
                cli_effort_map=sp_raw.get("cli_effort_map", {}),
                fallback_provider=(
                    sp_raw.get("fallback_provider")
                    if explicit_structure_role
                    else sp_raw.get("fallback_provider") or self.config.get("text_llm_provider")
                ),
                fallback_model=(
                    sp_raw.get("fallback_model")
                    if explicit_structure_role
                    else sp_raw.get("fallback_model")
                    or (models[0] if isinstance(models, list) and models else models)
                ),
                fallback_effort=(
                    sp_raw.get("fallback_effort")
                    if explicit_structure_role
                    else sp_raw.get("fallback_effort") or self.config.get("api_reasoning_effort")
                ),
                fallback_enabled=sp_raw.get(
                    "fallback_enabled",
                    self.config.get("text_fallback_llm_enabled", True),
                ),
            )
            self.logger.info(
                "サイト構造解析モデル: "
                + (
                    f"{site_parsing_config.provider}/{site_parsing_config.model}"
                    if site_parsing_config.provider and site_parsing_config.model
                    else f"CLI={site_parsing_config.codex_model}, API={site_parsing_config.api_model}"
                )
            )

        # ページネーション設定
        pagination_config = None
        pg_raw = self.config.get("pagination")
        if pg_raw and isinstance(pg_raw, dict):
            pagination_config = PaginationConfig(
                url_template=pg_raw.get("url_template"),
                start_page=pg_raw.get("start_page", 1),
                max_pages=pg_raw.get("max_pages", 50),
                page_param=pg_raw.get("page_param", "page"),
            )

        llm_model = models if isinstance(models, str) else models[0]
        text_provider = self.config.get("text_llm_provider") or DEFAULT_TEXT_PRIMARY_PROVIDER
        text_effort = self.config.get("api_reasoning_effort") or DEFAULT_TEXT_PRIMARY_EFFORT
        image_provider = self.config.get("image_llm_provider") or DEFAULT_IMAGE_PRIMARY_PROVIDER
        image_model = self.config.get("image_llm_model") or DEFAULT_IMAGE_PRIMARY_MODEL
        image_effort = self.config.get("image_llm_effort") or DEFAULT_IMAGE_PRIMARY_EFFORT

        return SiteConfig(
            site_type=site_type,
            base_url=url,
            map_urls=map_urls,
            extractor_config=extractor_config,
            timeout=30,
            retry_count=3,
            use_llm=True,
            llm_model=llm_model,
            text_llm_provider=text_provider,
            text_llm_cli_models=self.config.get("text_llm_cli_models", {}),
            text_llm_cli_efforts=self.config.get("text_llm_cli_efforts", {}),
            text_llm_cli_timeout=self.config.get("text_llm_cli_timeout", 900),
            api_reasoning_effort=text_effort,
            api_reasoning_effort_map=self.config.get("api_reasoning_effort_map", {}),
            text_fallback_llm_provider=self.config.get(
                "text_fallback_llm_provider"
            ) or DEFAULT_TEXT_FALLBACK_PROVIDER,
            text_fallback_llm_model=self.config.get("text_fallback_llm_model")
            or DEFAULT_TEXT_FALLBACK_MODEL,
            text_fallback_llm_effort=self.config.get("text_fallback_llm_effort")
            or DEFAULT_TEXT_FALLBACK_EFFORT,
            text_fallback_llm_enabled=self.config.get(
                "text_fallback_llm_enabled", True
            ),
            image_llm_provider=image_provider,
            image_llm_model=image_model,
            image_llm_effort=image_effort,
            image_fallback_llm_provider=self.config.get("image_fallback_llm_provider")
            or DEFAULT_IMAGE_FALLBACK_PROVIDER,
            image_fallback_llm_model=self.config.get("image_fallback_llm_model")
            or DEFAULT_IMAGE_FALLBACK_MODEL,
            image_fallback_llm_effort=self.config.get("image_fallback_llm_effort")
            or DEFAULT_IMAGE_FALLBACK_EFFORT,
            image_fallback_llm_enabled=self.config.get(
                "image_fallback_llm_enabled", True
            ),
            image_api_reasoning_effort_map=self.config.get(
                "image_api_reasoning_effort_map", {}
            ),
            catalog_additional_prompt=self.config.get("catalog_additional_prompt", ""),
            event_date=self.config.get("event_date"),
            event_name=self.config.get("event_name") or None,
            project_root=str(
                self.config.get("project_root") or Path(__file__).resolve().parent
            ),
            collect_catalogs=bool(self.config.get("collect_catalogs", True)),
            enable_twitter_catalog=bool(
                self.config.get("enable_twitter_catalog", True)
            ),
            use_grok_search=bool(self.config.get("use_grok_search", False)),
            grok_search_mode=str(self.config.get("grok_search_mode") or "api"),
            site_parsing_config=site_parsing_config,
            cookie_file=self.config.get("cookie_file"),
            pagination=pagination_config,
        )

    def _probe_list_frames(self, site_config: SiteConfig) -> List[str]:
        """一覧ページがiframeで別ページを埋め込んでいるかを調べる（アダプター選択用）"""
        if site_config.pagination and site_config.pagination.url_template:
            return []
        try:
            from src.utils import Downloader
            from src.utils.cookie_loader import load_cookies_for_url
            from src.utils.frame_inliner import find_list_frames

            downloader = Downloader(
                headers=site_config.headers,
                timeout=site_config.timeout,
                retry_count=site_config.retry_count,
                cookies=load_cookies_for_url(
                    site_config.base_url,
                    cookie_file=site_config.cookie_file,
                    project_root=Path(
                        site_config.project_root
                        or Path(__file__).resolve().parent
                    ),
                ),
            )
            page_url = site_config.get_full_url(site_config.list_page_path or "")
            html = downloader.fetch_content(page_url)
            frames = find_list_frames(html or "", page_url)
            if frames:
                self.logger.info(f"一覧ページがiframeで別ページを埋め込んでいます: {frames}")
            return frames
        except Exception as exc:
            self.logger.warning(f"iframe埋め込みの確認に失敗: {exc}")
            return []

    def _create_output_config(self) -> OutputConfig:
        """出力設定を作成"""
        output_format = OutputFormat.JSON

        config = OutputConfig(
            format=output_format,
            output_dir=self.config["output_dir"],
            skip_circle_images=self.config.get("skip_circle_images", False),
            collect_catalogs=bool(self.config.get("collect_catalogs", True)),
            event_metadata={
                key: self.config.get(key)
                for key in (
                    "event_sources",
                    "event_urls",
                    "crawl_data_source_urls",
                    "crawl_settings",
                    "map_config",
                    "source_urls",
                    "source_events",
                )
                if self.config.get(key) is not None
            },
            create_zip=False,
        )

        return config

    def run(
        self, reprocess_mode: bool = False, regenerate_coordinates: bool = False
    ) -> bool:
        """メイン処理を実行

        Args:
            reprocess_mode: 再処理モード（既存event.jsonからおしながき未記載を再処理）
            regenerate_coordinates: 座標再生成フラグ
        """
        try:
            # 再処理モードの場合
            if reprocess_mode:
                return self._run_reprocess_mode(
                    regenerate_coordinates=regenerate_coordinates
                )

            coordinate_requested = regenerate_coordinates

            # output_dirの既存ファイルをクリア（フルパイプラインは最初からやり直す）。
            # ただし、おしながきが確定済みのサークルは取り込み済みとして保持し、やり直さない。
            output_dir = Path(self.config["output_dir"])
            settled_catalog = (
                load_settled_catalog(output_dir)
                if self.config.get("incremental_rerun", True)
                else SettledCatalog()
            )
            if len(settled_catalog):
                self.logger.info(
                    f"保存済みのおしながき {len(settled_catalog)} 件を保持し、"
                    "未取得・予告のみ・要再確認のサークルだけ再処理します"
                )
            if output_dir.exists():
                import shutil

                protected_names = protected_output_entry_names(
                    output_dir, keep_maps=not self._configured_map_urls()
                )
                protected_names |= settled_catalog.protected_names()
                for item in output_dir.iterdir():
                    if item.name in protected_names:
                        # logsはロガー使用中、event.jsonとイベント画像はユーザー設定を保持
                        continue
                    try:
                        if item.is_dir():
                            shutil.rmtree(item)
                        else:
                            item.unlink()
                    except PermissionError:
                        self.logger.warning(
                            f"ファイル使用中のためスキップ: {item.name}"
                        )
                self.logger.info(f"output_dirをクリアしました: {output_dir}")
            output_dir.mkdir(parents=True, exist_ok=True)

            # 全体進捗の初期化
            # collect_catalogs はX検索スイッチとは独立した上位ガード。
            # false のときは本文・画像解析/取得を起動しない。
            collect_catalogs = self.config.get("collect_catalogs", True)
            twitter_enabled = bool(
                self.config.get("enable_twitter_catalog", True) and collect_catalogs
            )
            total_steps = 3  # 基本: 初期化 + パイプライン + 後処理
            if twitter_enabled:
                total_steps += 1  # Twitter処理
            if coordinate_requested:
                total_steps += 1  # 座標生成
            pipeline_progress = ProgressLogger(
                self.logger, total_steps, "パイプライン "
            )

            # 設定を作成
            site_config = self._create_site_config()
            site_config.frame_urls = self._probe_list_frames(site_config)
            output_config = self._create_output_config()

            # LLMクライアントを準備
            llm_client = None
            if site_config.use_llm:
                models = self._get_model_config()
                try:
                    # 複数モデル対応のLLMクライアントを作成
                    text_attempts = build_text_llm_attempts(
                        getattr(site_config, "text_llm_provider", "api"),
                        site_config.llm_model,
                        site_config.text_llm_cli_models,
                        site_config.text_llm_cli_efforts,
                        site_config.text_fallback_llm_provider,
                        site_config.text_fallback_llm_model,
                        site_config.text_fallback_llm_effort,
                        primary_effort=site_config.api_reasoning_effort,
                        fallback_enabled=site_config.text_fallback_llm_enabled,
                    )
                    self.logger.info(f"Text LLM attempts: {text_attempts}")
                    llm_client = LLMClient(
                        model=api_models_from_attempts(text_attempts),
                        attempts=text_attempts,
                        cli_model_map=site_config.text_llm_cli_models,
                        cli_effort_map=site_config.text_llm_cli_efforts,
                        cli_timeout=site_config.text_llm_cli_timeout,
                        cli_cwd=str(Path(__file__).resolve().parent),
                        reasoning_effort=site_config.api_reasoning_effort,
                        api_reasoning_effort_map=site_config.api_reasoning_effort_map,
                    )
                    self.logger.info(f"LLMクライアントを初期化しました: {models}")
                except Exception as e:
                    self.logger.warning(f"LLMクライアントの初期化に失敗: {e}")

            # パターンマネージャーを初期化
            pattern_manager = PatternManager()

            # パターン再学習フラグ: 既存パターンを削除してLLMに再解析させる
            if self.config.get("force_relearn_pattern"):
                site_key = pattern_manager.get_site_key(self.config["url"])
                if site_key in pattern_manager.patterns:
                    del pattern_manager.patterns[site_key]
                    pattern_manager._save_patterns()
                    self.logger.info(f"既存パターンを削除しました: {site_key}")

            # アダプターとフォーマッターを作成
            adapter = AdapterFactory.create_adapter(
                site_config, llm_client, pattern_manager
            )
            formatter = FormatterFactory.create_formatter(output_config)

            # パイプラインを作成して実行
            pipeline = ExtractionPipeline(
                site_config=site_config,
                output_config=output_config,
                adapter=adapter,
                formatter=formatter,
                logger=self.logger,
            )
            pipeline_progress.update(1, "初期化完了")

            result = pipeline.run()

            pipeline_progress.update(1, "パイプライン完了")

            if not result["success"]:
                self.logger.error(f"❌ エラーが発生しました: {result.get('error')}")
                return False

            preserved_count = (
                settled_catalog.apply(result.get("circles", []))
                if len(settled_catalog)
                else 0
            )
            if preserved_count:
                self.logger.info(
                    f"保存済みのおしながき {preserved_count} 件を引き継ぎました"
                )
                if result.get("event_obj"):
                    extras = dict(getattr(formatter, "metadata_extras", None) or {})
                    extras["incremental_rerun"] = {
                        "preserved_circles": preserved_count,
                        "reprocessed_circles": sum(
                            not getattr(circle, "_catalog_settled", False)
                            for circle in result["circles"]
                        ),
                    }
                    formatter.metadata_extras = extras
                    kept = formatter.format_data(result["circles"], result["event_obj"])
                    formatter.save(kept, "event.json")

            # GenericAdapterを使用した場合はパターンを保存
            from src.adapters.generic_adapter import GenericAdapter

            if isinstance(adapter, GenericAdapter):
                try:
                    adapter.save_extraction_pattern()
                    self.logger.info("✅ 抽出パターンを学習・保存しました")
                except Exception as e:
                    self.logger.warning(f"パターンの保存に失敗: {e}")

            # event.jsonは直接出力されるのでコピー不要

            # 過去イベントからURL補完
            circles_for_enrich = result.get("circles", [])
            if circles_for_enrich:
                try:
                    from src.utils.past_event_enricher import PastEventEnricher

                    enricher = PastEventEnricher(
                        events_dir=str(Path(self.config["output_dir"]).parent)
                    )
                    circle_dicts = [
                        c.__dict__ if hasattr(c, "__dict__") else c
                        for c in circles_for_enrich
                    ]
                    enriched = enricher.enrich_circles(circle_dicts)
                    if enriched > 0:
                        self.logger.info(
                            f"過去イベントから{enriched}サークルのURLを補完しました"
                        )
                        # Circleオブジェクトに書き戻し
                        for c_obj, c_dict in zip(circles_for_enrich, circle_dicts):
                            if hasattr(c_obj, "twitter_url"):
                                for key in ["twitter_url", "website_url", "pixiv_url"]:
                                    if c_dict.get(key):
                                        setattr(c_obj, key, c_dict[key])
                except Exception as e:
                    self.logger.warning(f"過去イベントURL補完でエラー: {e}")

            # Twitter処理（オプション）
            if twitter_enabled:
                self.logger.info("\n=== Twitter処理を開始します ===")

                # event.jsonからサークル情報を読み込み
                import asyncio

                # デフォルトのTwitter設定を作成
                twitter_config = TwitterConfig(
                    {
                        "enabled": True,
                        "days_before_event": self.config.get("days_before", 30),
                        "days_after_event": self.config.get("days_after", 7),
                        "max_workers": 1,
                        "continue_on_error": True,
                        "rate_limit_seconds": 2,
                        "model": self._get_model_config(),  # 同じモデル設定を使用
                        "text_llm_provider": self.config.get(
                            "text_llm_provider"
                        ) or DEFAULT_TEXT_PRIMARY_PROVIDER,
                        "text_llm_cli_models": self.config.get(
                            "text_llm_cli_models", {}
                        ),
                        "text_llm_cli_efforts": self.config.get(
                            "text_llm_cli_efforts", {}
                        ),
                        "text_fallback_llm_provider": self.config.get(
                            "text_fallback_llm_provider"
                        ) or DEFAULT_TEXT_FALLBACK_PROVIDER,
                        "text_fallback_llm_model": self.config.get(
                            "text_fallback_llm_model"
                        ) or DEFAULT_TEXT_FALLBACK_MODEL,
                        "text_fallback_llm_effort": self.config.get(
                            "text_fallback_llm_effort"
                        ) or DEFAULT_TEXT_FALLBACK_EFFORT,
                        "text_fallback_llm_enabled": self.config.get(
                            "text_fallback_llm_enabled", True
                        ),
                        "output_dir": self.config["output_dir"],
                         "project_root": self.config.get(
                             "project_root", str(Path(__file__).resolve().parent)
                         ),
                         "cookie_file": self.config.get("cookie_file"),
                        "debug_limit": self.config.get(
                            "debug_limit", None
                        ),  # デバッグ用の処理数制限
                        "catalog_additional_prompt": self.config.get(
                            "catalog_additional_prompt", ""
                        ),  # 追加プロンプト
                        "event_date": self.config.get("event_date"),
                        "use_grok_search": self.config.get("use_grok_search", False),
                         "grok_search_mode": self.config.get("grok_search_mode", "api"),
                         "grok_search_run_id": self.config.get(
                             "grok_search_run_id", self.config.get("run_id")
                         ),
                         "grok_bot_chat": self.config.get("grok_bot_chat"),
                         "grok_bot_root": self.config.get("grok_bot_root"),
                         "grok_bot_python": self.config.get("grok_bot_python"),
                         "grok_bot_owner_id": self.config.get("grok_bot_owner_id"),
                         "grok_bot_chat_id": self.config.get("grok_bot_chat_id"),
                         "grok_bot_timeout": self.config.get("grok_bot_timeout"),
                         "collect_catalogs": collect_catalogs,
                        "use_grok_rescue": self.config.get("use_grok_rescue", True),
                        "grok_rescue_batch_size": self.config.get("grok_rescue_batch_size", 12),
                        "grok_rescue_timeout": self.config.get("grok_rescue_timeout", 900),
                        "grok_rescue_model": self.config.get("grok_rescue_model"),
                        "tweet_llm_cli_providers": self.config.get(
                            "tweet_llm_cli_providers",
                            (
                                [self.config.get("text_llm_provider")]
                                if self.config.get("text_llm_provider", "api") != "api"
                                else []
                            ),
                        ),
                        "tweet_llm_cli_models": self.config.get(
                            "tweet_llm_cli_models",
                            self.config.get("text_llm_cli_models", {}),
                        ),
                        "tweet_llm_cli_efforts": self.config.get(
                            "tweet_llm_cli_efforts",
                            self.config.get("text_llm_cli_efforts", {}),
                        ),
                        "tweet_llm_cli_timeout": self.config.get(
                            "tweet_llm_cli_timeout", 900
                        ),
                        "skip_catalog_image_analysis": self.config.get(
                            "skip_catalog_image_analysis", False
                        ),
                        "api_reasoning_effort": self.config.get(
                            "api_reasoning_effort"
                        ) or DEFAULT_TEXT_PRIMARY_EFFORT,
                        "api_reasoning_effort_map": self.config.get(
                            "api_reasoning_effort_map", {}
                        ),
                        "image_llm_provider": self.config.get("image_llm_provider")
                        or DEFAULT_IMAGE_PRIMARY_PROVIDER,
                        "image_llm_model": self.config.get("image_llm_model")
                        or DEFAULT_IMAGE_PRIMARY_MODEL,
                        "image_llm_effort": self.config.get("image_llm_effort")
                        or DEFAULT_IMAGE_PRIMARY_EFFORT,
                        "image_fallback_llm_provider": self.config.get(
                            "image_fallback_llm_provider"
                        ) or DEFAULT_IMAGE_FALLBACK_PROVIDER,
                        "image_fallback_llm_model": self.config.get(
                            "image_fallback_llm_model"
                        ) or DEFAULT_IMAGE_FALLBACK_MODEL,
                        "image_fallback_llm_effort": self.config.get(
                            "image_fallback_llm_effort"
                        ) or DEFAULT_IMAGE_FALLBACK_EFFORT,
                        "image_fallback_llm_enabled": self.config.get(
                            "image_fallback_llm_enabled", True
                        ),
                        "image_api_reasoning_effort_map": self.config.get(
                            "image_api_reasoning_effort_map", {}
                        ),
                        "oshinagaki_post": self.config.get("oshinagaki_post"),
                    }
                )
                twitter_processor = TwitterPostProcessor(twitter_config)

                # パイプラインからサークルとイベント情報を取得
                # (正確な方法は後で調整が必要)
                circles = result.get("circles", [])
                event = result.get("event_obj")

                # デバッグログ: Circleオブジェクトのtwitter_url属性を確認
                self.logger.debug(f"取得したサークル数: {len(circles)}")
                if circles:
                    circles_with_twitter = [c for c in circles if c.twitter_url]
                    self.logger.debug(
                        f"Twitter URLを持つサークル数: {len(circles_with_twitter)}"
                    )
                    if circles_with_twitter:
                        for i, c in enumerate(
                            circles_with_twitter[:3]
                        ):  # 最初の3件だけ表示
                            self.logger.debug(
                                f"  サークル[{i}]: {c.name} -> {c.twitter_url}"
                            )

                if circles and event:
                    before_twitter = [deepcopy(circle.to_dict()) for circle in circles]
                    monitor_commit = None
                    if os.environ.get("EVENT_AUTOPIN_EVENT_MONITOR_PATH"):
                        formatter.carry_latest_manual_state = True
                        monitor_commit = lambda original, staged: self._commit_event_monitor_circle(
                            output_dir, event, original, staged)
                    # Twitter情報を追加
                    twitter_kwargs = {"debug_limit": self.config.get("debug_limit")}
                    if monitor_commit is not None:
                        twitter_kwargs["on_event_monitor_commit"] = monitor_commit
                    updated_circles = asyncio.run(
                        twitter_processor.process_circles(circles, event, **twitter_kwargs)
                    )
                    twitter_summary = dict(twitter_processor.last_run_summary)
                    result["twitter_processing"] = twitter_summary

                    if twitter_summary.get("status") == "failed":
                        self.logger.error(
                            "❌ X/Twitter処理に失敗しました: "
                            f"対象={twitter_summary.get('target_count', 0)}件, "
                            f"処理済み={twitter_summary.get('processed_count', 0)}件, "
                            f"未処理/失敗={twitter_summary.get('failed_count', 0)}件, "
                            f"理由={twitter_summary.get('reason') or '不明'}"
                        )
                    else:
                        self.logger.info(
                            "X/Twitter処理結果: "
                            f"状態={twitter_summary.get('status')}, "
                            f"対象={twitter_summary.get('target_count', 0)}件, "
                            f"処理済み={twitter_summary.get('processed_count', 0)}件"
                        )

                    print(
                        "TWITTER_PROCESSING_RESULT="
                        + json.dumps(twitter_summary, ensure_ascii=False),
                        file=sys.stderr,
                        flush=True,
                    )

                    unresolved_targets = twitter_summary.get("unresolved_targets", [])
                    has_failures = bool(unresolved_targets) or twitter_summary.get(
                        "status"
                    ) in {
                        "failed",
                        "partial",
                    }
                    successful_circles = [
                        circle
                        for circle in updated_circles
                        if getattr(circle, "_twitter_processing_succeeded", False)
                    ]
                    if has_failures:
                        if not successful_circles:
                            self.logger.error(
                                "❌ Twitter未解決対象があり、成功したサークルがないためevent.json保存を中止します: "
                                f"{len(unresolved_targets)}件"
                            )
                            if coordinate_requested:
                                self._run_requested_coordinate_generation(True)
                            return False
                        twitter_summary["status"] = "partial"
                        self.logger.warning(
                            "⚠️ 一部のサークルが未解決です。"
                            f"成功した{len(successful_circles)}件を保存し、"
                            "失敗したサークルの既存データを保持します"
                        )
                        twitter_summary["saved_successful_count"] = len(
                            successful_circles
                        )
                        print(
                            "TWITTER_PROCESSING_RESULT="
                            + json.dumps(twitter_summary, ensure_ascii=False),
                            file=sys.stderr,
                            flush=True,
                        )

                    # checked_tweets.json を保存（成功サークルのみ）
                    self._save_checked_tweets(
                        successful_circles if has_failures else updated_circles,
                        output_dir,
                    )

                    # ジャンル判定結果をcircle_masterに書き込み（未設定の場合のみ）
                    self._save_detected_genres(
                        successful_circles if has_failures else updated_circles
                    )

                    # 更新されたデータでevent.jsonを再生成
                    self.logger.info("Twitter情報を反映したevent.jsonを再生成中...")
                    # Grok再探索の結果(凍結・未公開などのXアカウント状態)も通常出力に載せる。
                    formatter.metadata_extras = {
                        **(getattr(formatter, "metadata_extras", None) or {}),
                        **(getattr(twitter_processor, "metadata_for_event_json", None) or dict)(),
                    }
                    data = formatter.format_data(updated_circles, event)
                    successful_indices = {
                        index for index, circle in enumerate(updated_circles)
                        if getattr(circle, "_twitter_processing_succeeded", False)
                    }
                    failed_indices = {
                        target.get("circle_index") for target in twitter_summary.get("target_outcomes", [])
                        if target.get("processing_status") in {"failed", "unresolved"}
                    }
                    for index in failed_indices:
                        if isinstance(index, int) and 0 <= index < len(before_twitter) and index < len(data["circles"]):
                            data["circles"][index] = before_twitter[index]
                    _record_saved_catalog_counts(
                        twitter_summary, _saved_catalog_updates(before_twitter, data["circles"], successful_indices),
                        data["circles"],
                    )
                    data.setdefault("metadata", {})["twitter_processing"] = twitter_summary
                    output_path = formatter.save(data, "event.json")
                    result["output_files"]["data"] = output_path
                    print("TWITTER_PROCESSING_RESULT=" + json.dumps(twitter_summary, ensure_ascii=False),
                          file=sys.stderr, flush=True)

                    if twitter_summary.get("status") == "failed":
                        self.logger.warning("⚠️ Twitter処理は失敗を含んで終了しました")
                    elif has_failures:
                        self.logger.warning(
                            "⚠️ Twitter処理は一部失敗しましたが、成功分を保存しました"
                        )
                    elif twitter_summary.get("needs_recheck_count"):
                        self.logger.info(f"おしながき要再確認: {twitter_summary['needs_recheck_count']}件")
                    elif twitter_summary.get("status") == "ok":
                        self.logger.info("✅ Twitter処理が完了しました！")
                else:
                    self.logger.warning("Twitter処理に必要なデータが不足しています")
                pipeline_progress.update(1, "Twitter処理終了")

            # 座標自動生成（オプショナル）
            coordinate_ok = self._run_requested_coordinate_generation(coordinate_requested)
            if coordinate_requested:
                pipeline_progress.update(1, "座標処理終了")

            # 古いファイルのクリーンアップは不要（event.jsonは上書き）

            twitter_status = result.get("twitter_processing", {}).get("status")
            coordinate_status = self.coordinate_generation_summary.get("status")
            incomplete = (
                twitter_status in {"failed", "partial"}
                or coordinate_status in {"failed", "partial"}
            )
            pipeline_progress.update(1, "後処理終了（一部未完了）" if incomplete else "後処理完了")
            if incomplete:
                self.logger.warning(
                    "⚠️ サークルリストを保存しました。一部の処理が未完了です"
                )
            else:
                self.logger.info("✅ サークルリスト生成が正常に完了しました！")
            result["coordinate_generation"] = self.coordinate_generation_summary
            self._print_summary(result)

            # API料金サマリー
            get_cost_tracker().log_summary()

            return coordinate_ok

        except Exception as e:
            self.logger.error(f"❌ 予期しないエラー: {e}", exc_info=True)
            return False

    def _run_reprocess_mode(self, regenerate_coordinates: bool = False) -> bool:
        """再処理モード: 既存event.jsonからおしながき未記載・予告のみのサークルを再処理"""
        try:
            self.logger.info("\n=== 再処理モードで実行 ===")

            total_steps = 3
            if regenerate_coordinates:
                total_steps += 1
            reprocess_progress = ProgressLogger(self.logger, total_steps, "再処理 ")

            output_dir = self.config["output_dir"]
            event_json_path = Path(output_dir) / "event.json"
            reprocessor = JSONReprocessor(event_json_path, self.logger, output_dir)

            event_data = reprocessor.load_existing_json()
            if event_data is None:
                self.logger.error("既存のevent.jsonが見つかりません")
                if regenerate_coordinates:
                    self._run_requested_coordinate_generation(True)
                return False

            reprocess_progress.update(1, "event.json読み込み完了")
            collect_catalogs = bool(self.config.get("collect_catalogs", True))
            if not collect_catalogs:
                self.logger.info(
                    "collect_catalogs=falseのため、保存済みevent.jsonのおしながき再処理をスキップします"
                )
                return self._run_requested_coordinate_generation(regenerate_coordinates)

            circles_without_catalog = reprocessor.extract_circles_without_catalog(event_data)
            if not circles_without_catalog:
                self.logger.info("おしながきの再処理対象がありません")
                return self._run_requested_coordinate_generation(regenerate_coordinates)

            from datetime import datetime

            config_event_date = self.config.get("event_date")
            if config_event_date:
                try:
                    event_date_obj = datetime.strptime(config_event_date, "%Y-%m-%d")
                except ValueError as exc:
                    raise ValueError(
                        f"event_dateが不正です（YYYY-MM-DD形式の実在日が必要）: {config_event_date}"
                    ) from exc
            else:
                # 再処理で日付を省略した場合は保存済みevent.dateを正本に
                # する。今日の日付で検索範囲をずらさない。
                saved_date = (event_data.get("event") or {}).get("date")
                event_date_obj = None
                if isinstance(saved_date, str) and saved_date.strip():
                    candidate = saved_date.strip()
                    try:
                        event_date_obj = datetime.strptime(candidate[:10], "%Y-%m-%d")
                    except ValueError as exc:
                        raise ValueError(
                            f"保存済みevent.dateが不正です（YYYY-MM-DD形式の実在日が必要）: {saved_date}"
                        ) from exc
                if event_date_obj is None:
                    event_date_obj = datetime.now()

            twitter_enabled = bool(self.config.get("enable_twitter_catalog", True))

            self.logger.info(
                f"\n{len(circles_without_catalog)}件のサークルを再処理します"
            )

            event_info = event_data.get("event", {})
            event_name = event_info.get("name", "")
            source_prompts: Dict[str, str] = {}
            raw_event_sources = self.config.get("event_sources")
            if isinstance(raw_event_sources, list):
                for raw_source in raw_event_sources:
                    if not isinstance(raw_source, dict):
                        continue
                    source_url = str(raw_source.get("url") or "").strip()
                    if not source_url:
                        continue
                    prompt = raw_source.get("catalog_additional_prompt")
                    if isinstance(prompt, str):
                        source_prompts[source_url.rstrip("/")] = prompt

            checked_tweets = self._load_checked_tweets(output_dir)

            self.logger.info("再処理モード: 保存済み投稿URLと設定されたX検索・解析モデルを使用します")
            twitter_config = TwitterConfig(
                {
                    "enabled": twitter_enabled,
                    "days_before_event": self.config.get("days_before", 30),
                    "days_after_event": self.config.get("days_after", 7),
                    "max_workers": 1,
                    "continue_on_error": True,
                    "rate_limit_seconds": 2,
                    "model": self._get_model_config(),
                    "text_llm_provider": self.config.get(
                        "text_llm_provider"
                    ) or DEFAULT_TEXT_PRIMARY_PROVIDER,
                    "text_llm_cli_models": self.config.get(
                        "text_llm_cli_models", {}
                    ),
                    "text_llm_cli_efforts": self.config.get(
                        "text_llm_cli_efforts", {}
                    ),
                    "text_fallback_llm_provider": self.config.get(
                        "text_fallback_llm_provider"
                    ) or DEFAULT_TEXT_FALLBACK_PROVIDER,
                    "text_fallback_llm_model": self.config.get(
                        "text_fallback_llm_model"
                    ) or DEFAULT_TEXT_FALLBACK_MODEL,
                    "text_fallback_llm_effort": self.config.get(
                        "text_fallback_llm_effort"
                    ) or DEFAULT_TEXT_FALLBACK_EFFORT,
                    "text_fallback_llm_enabled": self.config.get(
                        "text_fallback_llm_enabled", True
                    ),
                    "output_dir": output_dir,
                    "project_root": self.config.get(
                        "project_root", str(Path(__file__).resolve().parent)
                    ),
                    "cookie_file": self.config.get("cookie_file"),
                    "debug_limit": self.config.get("debug_limit", None),
                    "catalog_additional_prompt": self.config.get(
                        "catalog_additional_prompt", ""
                    ),
                    "event_date": event_date_obj.strftime("%Y-%m-%d"),
                    "use_grok_search": self.config.get("use_grok_search", False),
                    "grok_search_mode": self.config.get("grok_search_mode", "api"),
                    "grok_search_run_id": self.config.get(
                        "grok_search_run_id", self.config.get("run_id")
                    ),
                    "grok_bot_chat": self.config.get("grok_bot_chat"),
                    "grok_bot_root": self.config.get("grok_bot_root"),
                    "grok_bot_python": self.config.get("grok_bot_python"),
                    "grok_bot_owner_id": self.config.get("grok_bot_owner_id"),
                    "grok_bot_chat_id": self.config.get("grok_bot_chat_id"),
                    "grok_bot_timeout": self.config.get("grok_bot_timeout"),
                    "collect_catalogs": collect_catalogs,
                    "use_grok_rescue": self.config.get("use_grok_rescue", True),
                    "grok_rescue_batch_size": self.config.get("grok_rescue_batch_size", 12),
                    "grok_rescue_timeout": self.config.get("grok_rescue_timeout", 900),
                    "grok_rescue_model": self.config.get("grok_rescue_model"),
                    "tweet_llm_cli_providers": self.config.get(
                        "tweet_llm_cli_providers",
                        (
                            [self.config.get("text_llm_provider")]
                            if self.config.get("text_llm_provider", "api") != "api"
                            else []
                        ),
                    ),
                    "tweet_llm_cli_models": self.config.get(
                        "tweet_llm_cli_models",
                        self.config.get("text_llm_cli_models", {}),
                    ),
                    "tweet_llm_cli_efforts": self.config.get(
                        "tweet_llm_cli_efforts",
                        self.config.get("text_llm_cli_efforts", {}),
                    ),
                    "tweet_llm_cli_timeout": self.config.get(
                        "tweet_llm_cli_timeout", 900
                    ),
                    "skip_catalog_image_analysis": self.config.get(
                        "skip_catalog_image_analysis", False
                    ),
                    "api_reasoning_effort": self.config.get(
                        "api_reasoning_effort"
                    ) or DEFAULT_TEXT_PRIMARY_EFFORT,
                    "api_reasoning_effort_map": self.config.get(
                        "api_reasoning_effort_map", {}
                    ),
                    "image_llm_provider": self.config.get("image_llm_provider")
                    or DEFAULT_IMAGE_PRIMARY_PROVIDER,
                    "image_llm_model": self.config.get("image_llm_model")
                    or DEFAULT_IMAGE_PRIMARY_MODEL,
                    "image_llm_effort": self.config.get("image_llm_effort")
                    or DEFAULT_IMAGE_PRIMARY_EFFORT,
                    "image_fallback_llm_provider": self.config.get(
                        "image_fallback_llm_provider"
                    ) or DEFAULT_IMAGE_FALLBACK_PROVIDER,
                    "image_fallback_llm_model": self.config.get(
                        "image_fallback_llm_model"
                    ) or DEFAULT_IMAGE_FALLBACK_MODEL,
                    "image_fallback_llm_effort": self.config.get(
                        "image_fallback_llm_effort"
                    ) or DEFAULT_IMAGE_FALLBACK_EFFORT,
                    "image_fallback_llm_enabled": self.config.get(
                        "image_fallback_llm_enabled", True
                    ),
                    "image_api_reasoning_effort_map": self.config.get(
                        "image_api_reasoning_effort_map", {}
                    ),
                    "oshinagaki_post": self.config.get("oshinagaki_post"),
                }
            )
            twitter_processor = TwitterPostProcessor(twitter_config)

            from src.models import Event, Circle

            event = Event(
                name=event_name,
                date=event_date_obj,
                url=event_info.get("url", ""),
                venue=event_info.get("venue", ""),
            )

            circles_to_process = []
            for c in circles_without_catalog:
                circle = Circle(
                    name=c["name"],
                    space=c.get("space", ""),
                    twitter_url=c.get("twitter_url", ""),
                )
                circle._circle_index = c["circle_index"]
                source_circle = (
                    (event_data.get("circles") or [])[c["circle_index"]]
                    if isinstance(c.get("circle_index"), int)
                    and 0 <= c["circle_index"] < len(event_data.get("circles") or [])
                    else {}
                )
                circle._source_event_url = str(
                    c.get("source_event_url") or source_circle.get("source_event_url") or ""
                ).strip()
                memo_catalog_urls = c.get("catalog_urls", [])
                if memo_catalog_urls:
                    circle._memo_catalog_urls = memo_catalog_urls
                circle_checked = checked_tweets.get(c["name"], {})
                skip_ids = self._normalize_checked_tweet_ids(
                    circle_checked.get("checked_tweet_ids"), c["name"]
                )
                if source_circle.get("catalog_status") == "needs_recheck" and memo_catalog_urls:
                    circle._retry_saved_catalog = True
                    retry_ids = {
                        int(tweet_id) for url in memo_catalog_urls
                        if (tweet_id := twitter_processor._extract_tweet_id_from_url(url))
                    }
                    skip_ids = [tweet_id for tweet_id in skip_ids if tweet_id not in retry_ids]
                if skip_ids:
                    circle._skip_tweet_ids = skip_ids
                circles_to_process.append(circle)

            import asyncio

            checkpointed_indices: set[int] = set()
            before_twitter = deepcopy(event_data.get("circles") or [])

            def checkpoint_reprocess_circle(circle):
                """成功済みサークルを全件終了待ちにせず即時保存する。"""
                if not getattr(circle, "_twitter_processing_succeeded", False):
                    return

                update = self._build_reprocess_update(circle)
                if update:
                    reprocessor.update_catalog_links(event_data, [update])
                    reprocessor.save_updated_json(event_data)
                    checkpointed_indices.add(update["circle_index"])
                    self.logger.info(
                        f"再処理チェックポイント保存: {circle.name} "
                        f"({len(checkpointed_indices)}件)"
                    )

                # event.json と同じく checked state もサークル単位で耐障害化する。
                self._save_checked_tweets([circle], output_dir)

            def checkpoint_monitor(original, staged):
                saved = self._commit_event_monitor_circle(output_dir, event, original, staged)
                if saved:
                    refreshed = reprocessor.load_existing_json()
                    if refreshed is None:
                        raise RuntimeError("event monitor checkpoint reload failed")
                    event_data.clear()
                    event_data.update(refreshed)
                return saved

            updated_circles = asyncio.run(
                self._run_reprocess_targets(
                    circles_to_process,
                    twitter_processor,
                    event,
                    on_circle_complete=checkpoint_reprocess_circle,
                    allow_search=twitter_enabled,
                    source_prompts=source_prompts,
                    on_event_monitor_commit=(checkpoint_monitor if twitter_enabled and os.environ.get("EVENT_AUTOPIN_EVENT_MONITOR_PATH") else None),
                )
            )
            twitter_summary = dict(twitter_processor.last_run_summary)
            if twitter_summary.get("status") == "failed":
                self.logger.error(
                    "❌ X/Twitter再処理に失敗しました: "
                    f"対象={twitter_summary.get('target_count', 0)}件, "
                    f"処理済み={twitter_summary.get('processed_count', 0)}件, "
                    f"未処理/失敗={twitter_summary.get('failed_count', 0)}件, "
                    f"理由={twitter_summary.get('reason') or '不明'}"
                )
            print(
                "TWITTER_PROCESSING_RESULT="
                + json.dumps(twitter_summary, ensure_ascii=False),
                file=sys.stderr,
                flush=True,
            )

            unresolved_targets = twitter_summary.get("unresolved_targets", [])
            has_failures = bool(unresolved_targets) or twitter_summary.get("status") in {
                "failed",
                "partial",
            }
            if has_failures:
                # 投稿取得が未解決でも、成功した lookup の観測値だけは保存する。
                metric_updates = [
                    {"circle_index": c._circle_index, "twitter_url": c.twitter_url, "follower_count": c.follower_count,
                     "follower_observed_at": c.follower_observed_at, "follower_source": c.follower_source}
                    for c in updated_circles
                    if getattr(c, "follower_count", None) is not None
                    and hasattr(c, "_circle_index")
                    and not getattr(c, "_twitter_processing_succeeded", False)
                ]
                reprocessor.update_catalog_links(event_data, metric_updates)
                # 途中で失敗したサークルの品目・checked stateは保存せず、
                # 正常終了したサークルだけ既存event.jsonへ反映する。
                updated_circles = [
                    circle for circle in updated_circles
                    if getattr(circle, "_twitter_processing_succeeded", False)
                ]
                self.logger.warning(
                    "⚠️ 一部のサークルが未解決です。"
                    f"処理完了判定{len(updated_circles)}件を更新候補として扱い、"
                    "未解決対象の既存データを保持します"
                )
                # 保存の有無をGUIにも機械可読な結果として通知する。
                print(
                    "TWITTER_PROCESSING_RESULT="
                    + json.dumps(twitter_summary, ensure_ascii=False),
                    file=sys.stderr,
                    flush=True,
                )

            reprocess_progress.update(1, "Twitter処理終了")

            self._save_checked_tweets(updated_circles, output_dir)

            # ジャンル判定結果をcircle_masterに書き込み（未設定の場合のみ）
            self._save_detected_genres(updated_circles)

            update_data = []
            for circle in updated_circles:
                update = self._build_reprocess_update(circle)
                if update:
                    update_data.append(update)

            previous_twitter_summary = dict(
                (event_data.get("metadata") or {}).get("twitter_processing") or {}
            )
            event_data = reprocessor.update_catalog_links(event_data, update_data)
            event_data = reprocessor.apply_default_cuts_for_missing(event_data)
            remaining_targets = reprocessor.extract_circles_without_catalog(event_data)
            persisted_update_indices = checkpointed_indices | {
                update.get("circle_index")
                for update in update_data
                if isinstance(update.get("circle_index"), int)
                and not isinstance(update.get("circle_index"), bool)
            }
            twitter_summary.update(_reprocess_completion_summary(
                circles_without_catalog, remaining_targets, len(persisted_update_indices),
            ))
            saved_catalog_updates = _saved_catalog_updates(
                before_twitter, event_data.get("circles") or [], persisted_update_indices
            )
            _record_saved_catalog_counts(twitter_summary, saved_catalog_updates, event_data.get("circles") or [])
            if has_failures and (updated_circles or checkpointed_indices):
                twitter_summary["status"] = "partial"
            remaining_target_indices = {
                target.get("circle_index")
                for target in remaining_targets
                if isinstance(target, dict)
                and isinstance(target.get("circle_index"), int)
                and not isinstance(target.get("circle_index"), bool)
            }
            twitter_summary["target_outcomes"] = _merge_reprocess_target_outcomes(
                previous_twitter_summary,
                twitter_summary,
                persisted_update_indices,
                remaining_target_indices,
            )
            event_data.setdefault("metadata", {})["twitter_processing"] = twitter_summary
            event_data["metadata"].update(
                _merge_x_account_metadata(event_data, twitter_processor)
            )
            reprocessor.save_updated_json(event_data)
            print(
                "TWITTER_PROCESSING_RESULT="
                + json.dumps(twitter_summary, ensure_ascii=False),
                file=sys.stderr,
                flush=True,
            )

            reprocess_progress.update(1, "event.json保存完了")
            self.logger.info(
                f"おしながき保存結果: {twitter_summary['saved_catalog_count']}件 / "
                f"品目 {twitter_summary['saved_item_count']}件 / 画像 {twitter_summary['saved_item_image_count']}件"
            )

            coordinate_ok = self._run_requested_coordinate_generation(
                regenerate_coordinates
            )

            get_cost_tracker().log_summary()
            return (not has_failures or bool(updated_circles) or bool(checkpointed_indices)) and coordinate_ok

        except Exception as e:
            self.logger.error(f"再処理中にエラー: {e}", exc_info=True)
            return False

    async def _run_reprocess_targets(
        self,
        circles_to_process: List[Any],
        twitter_processor: Any,
        event: Any,
        on_circle_complete: Any = None,
        allow_search: bool = True,
        source_prompts: Optional[Dict[str, str]] = None,
        on_event_monitor_commit: Any = None,
    ) -> List[Any]:
        """再処理対象を保存URL優先・timeline fallback付きで処理する。

        ``allow_search=False`` は enable_twitter_catalog=false の契約で、
        event.jsonに残る明示ポストURLだけを直接処理する。
        """
        import asyncio

        search_targets_by_prompt: Dict[str, List[Any]] = {}
        direct_outcomes: Dict[int, Dict[str, Any]] = {}
        source_prompts = source_prompts or {}
        base_prompt = str(
            getattr(getattr(twitter_processor, "config", None), "additional_prompt", "")
            or ""
        )

        def prompt_for_circle(circle: Any) -> Optional[str]:
            source_url = str(getattr(circle, "_source_event_url", "") or "").strip()
            if not source_url:
                return None
            normalized = source_url.rstrip("/")
            if normalized in source_prompts:
                return source_prompts[normalized]
            for candidate, prompt in source_prompts.items():
                if candidate.rstrip("/") == normalized:
                    return prompt
            return None

        def apply_prompt(prompt: Optional[str]) -> None:
            config = getattr(twitter_processor, "config", None)
            if config is None:
                return
            if prompt is None:
                prompt = base_prompt
            config.additional_prompt = prompt
            extractor = getattr(twitter_processor, "twitter_extractor", None)
            setter = getattr(extractor, "set_additional_prompt", None)
            if callable(setter):
                effective_prompt = setter(
                    prompt,
                    event_date=getattr(config, "event_date", None),
                )
                twitter_processor.effective_additional_prompt = effective_prompt
                return
            event_date = getattr(config, "event_date", None)
            try:
                from src.utils.date_utils import format_event_date_jp

                date_jp = format_event_date_jp(event_date) if event_date else None
            except Exception:
                date_jp = None
            twitter_processor.effective_additional_prompt = (
                f"{date_jp}\n{prompt}" if date_jp and prompt else date_jp or prompt
            )
            if extractor is not None:
                extractor.additional_prompt = prompt

        for circle in circles_to_process:
            apply_prompt(prompt_for_circle(circle))
            direct_urls = getattr(circle, "_memo_catalog_urls", []) or []
            run_skip_ids = set(getattr(circle, "_skip_tweet_ids", []) or [])
            saved_partial = False

            for post_url in direct_urls:
                raw_tweet_id = twitter_processor._extract_tweet_id_from_url(post_url)
                try:
                    tweet_id = int(raw_tweet_id) if raw_tweet_id else None
                except (TypeError, ValueError):
                    tweet_id = None

                if tweet_id is not None and tweet_id in run_skip_ids:
                    self.logger.info(
                        f"チェック済みX投稿を再処理対象から除外: "
                        f"{circle.name} status/{tweet_id}"
                    )
                    continue

                direct_error = None
                try:
                    processed = await twitter_processor.process_circle_from_post_url(
                        circle, post_url, event.name, use_text_detail=True,
                    )
                except Exception as error:
                    if isinstance(error, GrokBuildError) and error.code in {"unknown_delivery", "cancelled"}:
                        raise
                    processed = False
                    direct_error = type(error).__name__
                    self.logger.warning(f"保存済みX投稿の再処理に失敗しました: {direct_error}")

                stats = getattr(twitter_processor, "_last_direct_catalog_stats", None)
                index = getattr(circle, "_circle_index", None)
                if direct_error and not isinstance(stats, dict):
                    stats = {"outcome": "processing_error"}
                if isinstance(stats, dict) and isinstance(index, int):
                    record = direct_outcomes.setdefault(index, {
                        "circle_index": index,
                        "circle_identity_sha256": _twitter_target_identity_sha256(circle),
                        "target_ordinal": len(direct_outcomes) + 1,
                    })
                    for key in _TWITTER_ACTIVITY_COUNTS:
                        record[key] = record.get(key, 0) + stats.get(key, 0)
                    outcome = stats.get("outcome") or ("processing_error" if direct_error else "outcome_unavailable")
                    failed = outcome in {"analysis_failed", "transport_failure", "processing_error", "rate_limited"}
                    record.update(fetch_outcome=outcome, processing_status="failed" if failed else "processed",
                                  catalog_status=getattr(circle, "catalog_status", None) or "none")

                # 同じrunのtimeline fallbackで同一投稿を再取得させない。
                if tweet_id is not None:
                    run_skip_ids.add(tweet_id)
                    circle._run_skip_tweet_ids = sorted(run_skip_ids)

                saved_partial = processed is True and circle.catalog_status == "needs_recheck"
                # 未解決の投稿は次回も再処理する。
                if processed is True and tweet_id is not None and not saved_partial:
                    checked_ids = set(
                        getattr(circle, "_checked_tweet_ids", []) or []
                    )
                    checked_ids.add(tweet_id)
                    circle._checked_tweet_ids = sorted(checked_ids)

                if processed is True and (circle.items or circle.item_images or circle.catalog_status or circle.existing_only_status or circle.absence_status):
                    circle._twitter_processing_succeeded = True
                    if on_circle_complete is not None:
                        callback_result = on_circle_complete(circle)
                        if asyncio.iscoroutine(callback_result):
                            await callback_result
                if circle.items or saved_partial:
                    break

            # 保存URLがない場合だけでなく、保存URLで品目を得られなかった
            # 場合もtimeline検索へ進め、新しい投稿を拾えるようにする。
            if allow_search and not circle.items and not saved_partial:
                prompt = prompt_for_circle(circle)
                search_targets_by_prompt.setdefault(prompt or "", []).append(circle)

        search_summaries: List[Dict[str, Any]] = []
        for prompt_key, search_targets in search_targets_by_prompt.items():
            apply_prompt(prompt_key if prompt_key else None)
            kwargs = {"debug_limit": len(search_targets)}
            if on_circle_complete is not None:
                kwargs["on_circle_complete"] = on_circle_complete
            if on_event_monitor_commit is not None:
                kwargs["on_event_monitor_commit"] = on_event_monitor_commit
            await twitter_processor.process_circles(search_targets, event, **kwargs)
            if isinstance(getattr(twitter_processor, "last_run_summary", None), dict):
                search_summaries.append(dict(twitter_processor.last_run_summary))
        if len(search_summaries) > 1:
            merged_summary = dict(search_summaries[0])
            for summary in search_summaries[1:]:
                for key in (
                    "target_count",
                    "attempted_count",
                    "processed_count",
                    "failed_count",
                    "invalid_url_count",
                    "user_lookup_success_count",
                    "tweet_fetch_success_count",
                    "catalog_found_count",
                    "no_catalog_found_count",
                    "user_lookup_unresolved_count",
                    "timeline_unresolved_count",
                    "transport_failure_count",
                    "queue_unavailable_count",
                    *_TWITTER_ACTIVITY_COUNTS,
                ):
                    merged_summary[key] = int(merged_summary.get(key) or 0) + int(
                        summary.get(key) or 0
                    )
                unresolved = merged_summary.setdefault("unresolved_targets", [])
                unresolved.extend(summary.get("unresolved_targets") or [])
                for key in ("target_outcomes", "queue_failure_details"):
                    merged_list = merged_summary.setdefault(key, [])
                    if isinstance(merged_list, list):
                        merged_list.extend(summary.get(key) or [])
                reasons = [
                    str(value)
                    for value in (merged_summary.get("reason"), summary.get("reason"))
                    if value
                ]
                if reasons:
                    merged_summary["reason"] = "; ".join(dict.fromkeys(reasons))
                statuses = {merged_summary.get("status"), summary.get("status")}
                merged_summary["status"] = (
                    "partial" if "partial" in statuses or statuses == {"failed", "ok"} else
                    "failed" if "failed" in statuses else
                    "ok" if "ok" in statuses else
                    str(summary.get("status") or merged_summary.get("status") or "no_targets")
                )
            twitter_processor.last_run_summary = merged_summary
        if direct_outcomes:
            summary = twitter_processor.last_run_summary
            outcomes = summary.setdefault("target_outcomes", [])
            timeline_records = {target.get("circle_index"): target for target in outcomes}
            for index, direct in direct_outcomes.items():
                for key in _TWITTER_ACTIVITY_COUNTS:
                    summary[key] = summary.get(key, 0) + direct.get(key, 0)
                timeline = timeline_records.get(index)
                if timeline is not None:
                    for key in _TWITTER_ACTIVITY_COUNTS:
                        timeline[key] = timeline.get(key, 0) + direct.get(key, 0)
                    if timeline.get("processing_status") != "not_attempted":
                        continue
                    for key in ("fetch_outcome", "processing_status", "catalog_status"):
                        timeline[key] = direct[key]
                else:
                    outcomes.append(direct)
                    summary["target_count"] = summary.get("target_count", 0) + 1
                summary["attempted_count"] = summary.get("attempted_count", 0) + 1
                if direct["processing_status"] == "failed":
                    summary["failed_count"] = summary.get("failed_count", 0) + 1
                    summary.setdefault("unresolved_targets", []).append({
                        "circle_index": index, "outcome": direct["fetch_outcome"],
                    })
                else:
                    summary["processed_count"] = summary.get("processed_count", 0) + 1
                    count_key = {"catalog_found": "catalog_found_count", "no_catalog_found": "no_catalog_found_count"}.get(direct["fetch_outcome"])
                    if count_key:
                        summary[count_key] = summary.get(count_key, 0) + 1
            if summary.get("failed_count"):
                summary["status"] = "partial" if summary.get("processed_count") else "failed"
            elif not search_summaries:
                summary["status"] = "ok"
        return circles_to_process

    def _commit_event_monitor_circle(self, output_dir, event, original, staged):
        """最新 event.json の対象だけを既存 reprocessor で条件付き保存する。"""
        import hashlib
        from copy import deepcopy
        path = Path(output_dir) / "event.json"
        try:
            raw = path.read_bytes()
            data = json.loads(raw.decode("utf-8"))
            saved_event = data.get("event") or {}
            event_date = event.date.date().isoformat() if hasattr(event.date, "date") else str(event.date or "")[:10]
            if saved_event.get("name") != event.name or str(saved_event.get("date") or "")[:10] != event_date:
                return False
            matches = [i for i, item in enumerate(data.get("circles") or [])
                       if item.get("name") == original.name and (item.get("space") or "") == (original.space or "")]
            if len(matches) != 1:
                return False
            idx = matches[0]
            from src.utils.url_validation import normalize_twitter_profile_url
            account = normalize_twitter_profile_url(original.twitter_url)
            existing_account = data["circles"][idx].get("twitter_url")
            normalized_existing = normalize_twitter_profile_url(existing_account) if existing_account else None
            if not account or (existing_account and (not normalized_existing or normalized_existing.lower() != account.lower())):
                return False
            old = deepcopy(data["circles"][idx])
            data["circles"][idx]["twitter_url"] = account
            staged._circle_index = idx
            provenance = staged.event_monitor_provenance
            provenance["event_id"] = hashlib.sha256((event.name + "\0" + event_date + "\0" + str(event.url or "")).encode()).hexdigest()
            provenance["circle_id"] = hashlib.sha256((original.name + "\0" + str(original.space or "")).encode()).hexdigest()
            update = self._build_reprocess_update(staged)
            if not update:
                return False
            update["event_monitor_provenance"] = provenance
            reprocessor = JSONReprocessor(str(path), self.logger, str(output_dir))
            reprocessor.update_catalog_links(data, [update])
            target = data["circles"][idx]
            target["item_images"] = [{"path": image.path, "source": image.source} for image in staged.item_images]
            from src.formatters.json_formatter import JSONFormatter
            JSONFormatter._carry_circle_manual_state([old], [target])
            expected = hashlib.sha256(raw).hexdigest()
            try:
                reprocessor.save_updated_json(data, expected_sha256=expected)
            except FileExistsError:
                return False
            except Exception:
                # replace後のエラーでは read-back で確定する。結果不明なら呼出元に伝える。
                try:
                    check = json.loads(path.read_text(encoding="utf-8"))
                    if check != data:
                        raise RuntimeError("event monitor save result unknown")
                except Exception as read_error:
                    raise RuntimeError("event monitor save result unknown") from read_error
            try:
                check = json.loads(path.read_text(encoding="utf-8"))
                saved = check["circles"][idx]
            except (OSError, ValueError, KeyError, TypeError, IndexError) as read_error:
                raise RuntimeError("event monitor read-back unavailable") from read_error
            if (saved.get("event_monitor_provenance") != provenance or saved.get("items") != target.get("items")
                    or saved.get("item_images") != target.get("item_images")):
                raise RuntimeError("event monitor read-back mismatch")
            if not all((Path(output_dir) / image.path).is_file() for image in staged.item_images):
                raise RuntimeError("event monitor image missing after save")
            return True
        except (FileNotFoundError, ValueError, KeyError, TypeError, IndexError):
            return False

    def _build_reprocess_update(self, circle: Any) -> Optional[Dict[str, Any]]:
        """Circle の再処理結果を event.json 更新形式へ変換する。"""
        if not hasattr(circle, "_circle_index"):
            return None

        catalog_url = None
        if circle.memo:
            status_urls = re.findall(
                r"https?://(?:twitter\.com|x\.com)/[^\s]+/status(?:es)?/\d+",
                circle.memo,
            )
            catalog_urls = re.findall(r"https?://[^\s]+", circle.memo)
            if status_urls:
                catalog_url = status_urls[0]
            elif catalog_urls:
                catalog_url = catalog_urls[0]

        catalog_image = None
        if circle.item_images:
            catalog_image = circle.item_images[0].path

        catalog_type = None
        catalog_status = getattr(circle, "catalog_status", None)
        if catalog_status == "preview":
            catalog_type = "おしながき予告"
        elif circle.items:
            item_types = list(
                dict.fromkeys(
                    item.get("type", "")
                    for item in circle.items
                    if item.get("type")
                )
            )
            if item_types:
                catalog_type = "、".join(item_types)
        if not catalog_type and (catalog_url or catalog_image) and not circle.absence_status:
            catalog_type = "おしながき"

        if not (
            catalog_url
            or catalog_image
            or circle.items
            or catalog_status
            or circle.existing_only_status
            or circle.absence_status
            or getattr(circle, "follower_count", None) is not None
        ):
            return None

        return {
            "circle_index": circle._circle_index,
            "twitter_url": circle.twitter_url,
            "follower_count": getattr(circle, "follower_count", None),
            "follower_observed_at": getattr(circle, "follower_observed_at", None),
            "follower_source": getattr(circle, "follower_source", None),
            "catalog_url": catalog_url,
            "catalog_image": catalog_image,
            "catalog_memo_lines": circle.memo.splitlines() if catalog_status == "needs_recheck" or circle.absence_status else [],
            "catalog_images": [
                {"path": image.path, "source": getattr(image, "source", "twitter")}
                for image in circle.item_images
            ],
            "catalog_type": catalog_type,
            "items": list(circle.items),
            "catalog_status": catalog_status,
            "existing_only_status": circle.existing_only_status,
            "absence_status": circle.absence_status,
        }

    def _normalize_checked_tweet_ids(self, raw_ids, circle_name: str) -> List[int]:
        """保存済みIDの文字列・整数を揃え、不正値と重複を除く。"""
        normalized = set()
        for raw_id in raw_ids or []:
            try:
                normalized.add(int(raw_id))
            except (TypeError, ValueError):
                self.logger.warning(
                    f"不正なchecked_tweet_idを無視します: {circle_name}"
                )
        return sorted(normalized)

    def _load_checked_tweets(self, output_dir: str) -> dict:
        """checked_tweets.json を読み込む

        Returns:
            {サークル名: {twitter_url, checked_tweet_ids, last_checked}} の辞書
        """
        import json

        checked_path = Path(output_dir) / "checked_tweets.json"
        if checked_path.exists():
            try:
                with open(checked_path, "r", encoding="utf-8") as f:
                    data = json.load(f)
                self.logger.info(
                    f"checked_tweets.json を読み込みました（{len(data)}サークル分）"
                )
                return data
            except Exception as e:
                self.logger.warning(f"checked_tweets.json の読み込みに失敗: {e}")
        return {}

    def _save_checked_tweets(self, circles, output_dir: str):
        """処理済みサークルのチェック済みツイートIDを checked_tweets.json に保存"""
        import json
        from datetime import datetime

        checked_path = Path(output_dir) / "checked_tweets.json"

        # 既存データを読み込み
        existing = {}
        if checked_path.exists():
            try:
                with open(checked_path, "r", encoding="utf-8") as f:
                    existing = json.load(f)
            except Exception:
                pass

        # 更新
        updated_count = 0
        for circle in circles:
            checked_ids = getattr(circle, "_checked_tweet_ids", [])
            retry_ids = set(getattr(circle, "_catalog_recheck_tweet_ids", ()))
            if not checked_ids and not retry_ids:
                continue

            # 既存のIDとマージ
            circle_data = existing.get(circle.name, {})
            new_ids = self._normalize_checked_tweet_ids(
                list(circle_data.get("checked_tweet_ids") or []) + list(checked_ids),
                circle.name,
            )

            existing[circle.name] = {
                "twitter_url": circle.twitter_url or circle_data.get("twitter_url", ""),
                "checked_tweet_ids": [tweet_id for tweet_id in new_ids if tweet_id not in retry_ids],
                "last_checked": datetime.now().isoformat(),
            }
            updated_count += 1

        # 保存
        try:
            with open(checked_path, "w", encoding="utf-8") as f:
                json.dump(existing, f, ensure_ascii=False, indent=2)
            if updated_count > 0:
                self.logger.info(
                    f"checked_tweets.json を更新しました（{updated_count}サークル分）"
                )
        except Exception as e:
            self.logger.warning(f"checked_tweets.json の保存に失敗: {e}")

    def _save_detected_genres(self, circles):
        """Twitter処理で検出されたジャンルをcircle_masterに保存（未設定の場合のみ）"""
        from src.utils.circle_master import CircleMasterManager

        circle_master = CircleMasterManager()
        saved_count = 0
        for circle in circles:
            detected_genre = getattr(circle, "_detected_genre", None)
            if not detected_genre:
                continue
            existing_genre = circle_master.get_genre(circle.name)
            if not existing_genre:
                circle_master.set_genre(circle.name, detected_genre)
                saved_count += 1
                self.logger.debug(
                    f"ジャンル自動設定: {circle.name} -> {detected_genre}"
                )
        if saved_count > 0:
            circle_master.save()
            self.logger.info(
                f"✅ {saved_count}サークルのジャンルをcircle_masterに保存しました"
            )

    def _run_requested_coordinate_generation(self, requested: bool) -> bool:
        if not requested:
            self.logger.info("座標再生成: オフ")
            return True

        self.logger.info("座標再生成を開始します")
        updated = self._generate_coordinates()
        summary = self.coordinate_generation_summary
        if summary["status"] == "partial":
            self.logger.warning(
                "座標を一部更新しました: 更新%d件、未解決%d件、失敗マップ%d枚",
                summary["total_updated"],
                summary["total_unresolved"],
                summary["failed"],
            )
        elif updated:
            self.logger.info("座標再生成完了: 更新%d件", summary["total_updated"])
        else:
            self.logger.error("座標再生成に失敗しました: %s", summary.get("error"))
        return updated

    def _configured_map_urls(self) -> list[str]:
        raw_map_urls = self.config.get("map_urls")
        map_urls = []
        if isinstance(raw_map_urls, list):
            map_urls.extend(str(url).strip() for url in raw_map_urls if str(url).strip())
        map_url = str(self.config.get("map_url") or "").strip()
        if map_url and map_url not in map_urls:
            map_urls.append(map_url)
        return map_urls

    def _coordinate_map_files(
        self, output_dir: Path, event_data: Dict[str, Any]
    ) -> list[tuple[int, Optional[Path]]]:
        from src.space_locator.auto_coordinate_generator import parse_map_number

        output_dir = output_dir.resolve(strict=True)
        saved_maps: Dict[int, str] = {}
        event = event_data.get("event")
        maps = event.get("maps") if isinstance(event, dict) else None
        if isinstance(maps, list):
            for index, entry in enumerate(maps, start=1):
                if not isinstance(entry, dict):
                    continue
                raw_number = entry.get("map_number")
                number = index if raw_number is None else parse_map_number(raw_number)
                if number is not None:
                    filename = str(entry.get("filename") or "").strip()
                    if not saved_maps.get(number):
                        saved_maps[number] = filename

        if not saved_maps:
            configured_count = len(self._configured_map_urls())
            saved_maps.update(dict.fromkeys(range(1, configured_count + 1), ""))
            for folder in (output_dir / "maps", output_dir):
                try:
                    if not folder.resolve(strict=True).is_relative_to(output_dir):
                        continue
                except (OSError, RuntimeError):
                    continue
                for candidate in folder.glob("map_*"):
                    match = re.fullmatch(
                        r"map_([0-9]+)\.(jpg|jpeg|png|webp)", candidate.name, re.IGNORECASE
                    )
                    number = parse_map_number(match[1]) if match else None
                    reference = candidate.relative_to(output_dir)
                    if number is not None and not saved_maps.get(number):
                        if self._safe_coordinate_map_path(output_dir, reference) is not None:
                            saved_maps[number] = str(reference)

        result = []
        for number, filename in sorted(saved_maps.items()):
            candidate = self._safe_coordinate_map_path(output_dir, Path(filename))
            if candidate is None:
                for folder in (Path("maps"), Path()):
                    for suffix in (".jpg", ".jpeg", ".png", ".webp"):
                        reference = folder / f"map_{number:02d}{suffix}"
                        candidate = self._safe_coordinate_map_path(output_dir, reference)
                        if candidate is not None:
                            break
                    if candidate is not None:
                        break
            result.append((number, candidate))
        return result

    @staticmethod
    def _safe_coordinate_map_path(output_dir: Path, reference: Path) -> Optional[Path]:
        suffixes = {".jpg", ".jpeg", ".png", ".webp"}
        if reference.anchor or ".." in reference.parts or reference.suffix.lower() not in suffixes:
            return None
        try:
            candidate = (output_dir / reference).resolve(strict=True)
            if candidate.is_relative_to(output_dir) and candidate.suffix.lower() in suffixes and candidate.is_file():
                return candidate
        except (OSError, RuntimeError, ValueError):
            pass
        return None

    def _save_coordinate_generation_summary(self) -> None:
        """座標生成診断をoutput_dirへ保存（GUI bridgeが回収する）。"""
        try:
            path = Path(self.config["output_dir"]) / "coordinate_generation_summary.json"
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(
                json.dumps(self.coordinate_generation_summary, ensure_ascii=False, indent=2),
                encoding="utf-8",
            )
        except (KeyError, OSError, TypeError, ValueError):
            self.logger.debug("座標生成サマリーの保存に失敗しました", exc_info=True)

    def _fail_coordinate_generation(self, code: str, message: str, stage: str) -> bool:
        self.coordinate_generation_summary = _coordinate_failure_payload(
            code,
            message,
            stage=stage,
            attempted=0,
            succeeded=0,
            partial=0,
            failed=0,
            total_updated=0,
            total_unresolved=0,
            maps=[],
        )
        self._save_coordinate_generation_summary()
        return False

    def _generate_coordinates(self) -> bool:
        """座標を自動生成してevent.jsonを更新"""
        from src.space_locator import generate_coordinates_from_map
        from src.space_locator.auto_coordinate_generator import parse_map_number
        from src.space_locator.json_updater import JSONUpdater

        output_dir = Path(self.config["output_dir"])
        event_json_path = output_dir / "event.json"

        # 地図画像とevent.jsonの入力検証より先に、今回の座標生成に属さない
        # artifactを無効化する。入力段階でreturnしても前回summaryをGUIが
        # 今回の結果として読み込まないようにする。
        try:
            output_dir.mkdir(parents=True, exist_ok=True)
            (output_dir / "coordinate_generation_summary.json").unlink(
                missing_ok=True
            )
            for stale_path in output_dir.glob("coordinates_map_*.json"):
                stale_path.unlink(missing_ok=True)
        except OSError as exc:
            return self._fail_coordinate_generation(
                "coordinate_artifact_invalidation_failed", str(exc), "output"
            )

        try:
            event_data = json.loads(event_json_path.read_text(encoding="utf-8-sig"))
            if not isinstance(event_data, dict):
                raise ValueError("event.jsonのルートがオブジェクトではありません")
        except FileNotFoundError:
            return self._fail_coordinate_generation(
                "event_json_missing", "event.jsonが見つかりません", "input"
            )
        except (OSError, ValueError):
            return self._fail_coordinate_generation(
                "event_json_invalid", "event.jsonを読み込めません", "input"
            )

        map_files = self._coordinate_map_files(output_dir, event_data)
        if not map_files:
            return self._fail_coordinate_generation(
                "map_image_missing", "座標再生成に使用できるマップ画像がありません", "input"
            )
        map_numbers = {number for number, _ in map_files}
        event = event_data.get("event")
        saved_maps = event.get("maps") if isinstance(event, dict) else None
        require_map_assignment = len(map_numbers) > 1 or (
            isinstance(saved_maps, list) and len(saved_maps) > 1
        )
        circles = event_data.get("circles")
        unassigned_circles = [
            circle for circle in circles
            if isinstance(circle, dict) and parse_map_number(circle.get("map_number")) not in map_numbers
        ] if require_map_assignment and isinstance(circles, list) else []

        models = self._get_model_config()
        model = self.config.get("image_llm_model") or (
            models[0] if isinstance(models, list) else models
        )

        try:
            total_updated = 0
            total_unresolved = len(unassigned_circles)
            attempted = 0
            succeeded = 0
            partial = 0
            failed = 0
            map_diagnostics: list[Dict[str, Any]] = []
            ocr_config = self.config.get("ocr_config")
            if not isinstance(ocr_config, dict):
                # config.yaml を直接実行する旧利用者も環境変数設定を利用可能。
                ocr_config = None

            for map_number, local_map_path in map_files:
                self.logger.info("マップ番号%dの座標を生成します", map_number)
                attempted += 1
                if local_map_path is None:
                    self.logger.error(
                        f"マップファイルが見つかりません: map_{map_number:02d}.jpg/png/webp"
                    )
                    failed += 1
                    map_diagnostics.append(
                        {
                            "map_number": map_number,
                            "status": "failed",
                            "stage": "input",
                            "error": {
                                "code": "map_image_missing",
                                "message": "マップファイルが見つかりません",
                            },
                            "error_code": "map_image_missing",
                            "error_message": "マップファイルが見つかりません",
                            "ocr": {
                                "attempted": False,
                                "runner_started": False,
                                "candidate_count": 0,
                                "validated_count": 0,
                            },
                        }
                    )
                    continue

                output_json = output_dir / f"coordinates_map_{map_number}.json"
                generation_kwargs = {
                    "image_path": str(local_map_path),
                    "event_json_path": str(event_json_path),
                    "output_json_path": str(output_json),
                    "model": model,
                    "map_number": map_number,
                }
                if ocr_config:
                    generation_kwargs["ocr_config"] = ocr_config
                if require_map_assignment:
                    generation_kwargs["require_map_assignment"] = True
                try:
                    coord_map = generate_coordinates_from_map(**generation_kwargs)
                except Exception:
                    self.logger.exception("マップ番号%dの座標生成中にエラーが発生しました", map_number)
                    failed += 1
                    map_diagnostics.append(
                        _coordinate_failure_payload(
                            "coordinate_generation_internal",
                            "座標生成中にエラーが発生しました",
                            stage="unknown",
                            map_number=map_number,
                        )
                    )
                    continue

                if coord_map is None or (
                    isinstance(coord_map, dict)
                    and str(coord_map.get("status") or "").lower() == "failed"
                ):
                    self.logger.error(f"座標生成失敗: {local_map_path}")
                    failed += 1
                    diagnostic: Dict[str, Any] = _coordinate_failure_payload(
                        "coordinate_generation_failed",
                        "座標生成関数が結果を返しませんでした",
                        stage="unknown",
                        map_number=map_number,
                    )
                    try:
                        if output_json.exists():
                            saved = json.loads(output_json.read_text(encoding="utf-8-sig"))
                            if isinstance(saved, dict):
                                diagnostic = _normalize_saved_coordinate_failure(
                                    saved,
                                    map_number=map_number,
                                    fallback_message="座標生成関数が結果を返しませんでした",
                                )
                    except (OSError, ValueError, TypeError):
                        pass
                    diagnostic["image_path"] = str(local_map_path)
                    diagnostic["output_json"] = str(output_json)
                    map_diagnostics.append(diagnostic)
                    continue

                # event.jsonを更新
                updater = JSONUpdater()
                try:
                    update_result = updater.update_event_json(
                        event_json_path=str(event_json_path),
                        coordinate_map=(
                            coord_map
                            if isinstance(coord_map, list)
                            else coord_map.get("complete_grid", [])
                        ),
                        map_number=map_number,
                        **({"require_map_assignment": True} if require_map_assignment else {}),
                    )
                except Exception:
                    self.logger.exception("マップ番号%dの座標を書き込めませんでした", map_number)
                    update_result = None

                if update_result:
                    updated = update_result["updated_count"]
                    skipped = update_result["skipped_count"]
                    unresolved = update_result.get("unresolved_count", 0)
                    unresolved_spaces = update_result.get("unresolved_spaces", [])
                    total_unresolved += unresolved
                    self.logger.info("更新: %d件 / 未解決: %d件", updated, unresolved)
                    if updated > 0:
                        total_updated += updated
                        succeeded += 1
                        if unresolved:
                            partial += 1
                        map_diagnostics.append(
                            {
                                "map_number": map_number,
                                "status": "partial" if unresolved else "success",
                                "image_path": str(local_map_path),
                                "output_json": str(output_json),
                                "updated_count": updated,
                                "skipped_count": skipped,
                                "unresolved_count": unresolved,
                                "unresolved_spaces": unresolved_spaces,
                            }
                        )
                    else:
                        # A generated coordinate map that updates no event
                        # circles is not a successful map: reporting success
                        # would make the caller display a false-positive run.
                        failed += 1
                        map_diagnostics.append(
                            {
                                "map_number": map_number,
                                "status": "failed",
                                "stage": "update",
                                "image_path": str(local_map_path),
                                "output_json": str(output_json),
                                "updated_count": 0,
                                "skipped_count": skipped,
                                "unresolved_count": unresolved,
                                "unresolved_spaces": unresolved_spaces,
                                "error": {
                                    "code": "coordinate_update_zero",
                                    "message": "event.jsonの座標更新対象がありませんでした",
                                },
                                # Keep the historical flat fields for CLI/test
                                # consumers while retaining the v2 error object.
                                "error_code": "coordinate_update_zero",
                                "error_message": "event.jsonの座標更新対象がありませんでした",
                                "ocr": coord_map.get("ocr", {
                                    "attempted": False,
                                    "runner_started": False,
                                    "candidate_count": 0,
                                    "validated_count": 0,
                                }) if isinstance(coord_map, dict) else {
                                    "attempted": False,
                                    "runner_started": False,
                                    "candidate_count": 0,
                                    "validated_count": 0,
                                },
                            }
                        )
                else:
                    failed += 1
                    map_diagnostics.append(
                        {
                            "map_number": map_number,
                            "status": "failed",
                            "stage": "update",
                            "image_path": str(local_map_path),
                            "output_json": str(output_json),
                            "error": {
                                "code": "coordinate_update_failed",
                                "message": "event.jsonの座標更新に失敗しました",
                            },
                            "error_code": "coordinate_update_failed",
                            "error_message": "event.jsonの座標更新に失敗しました",
                            "ocr": coord_map.get("ocr", {
                                "attempted": False,
                                "runner_started": False,
                                "candidate_count": 0,
                                "validated_count": 0,
                            }) if isinstance(coord_map, dict) else {
                                "attempted": False,
                                "runner_started": False,
                                "candidate_count": 0,
                                "validated_count": 0,
                            },
                        }
                    )

            self.logger.info(f"\n合計 {total_updated} 件の座標を更新しました")
            status = "success" if succeeded == attempted and attempted and not total_unresolved else (
                "partial" if succeeded else "failed"
            )
            self.coordinate_generation_summary = {
                "schema_version": 2,
                "status": status,
                "attempted": attempted,
                "succeeded": succeeded,
                "partial": partial,
                "failed": failed,
                "total_updated": total_updated,
                "total_unresolved": total_unresolved,
                "unassigned_count": len(unassigned_circles),
                "maps": map_diagnostics,
            }
            if status == "failed":
                first_failure = next(
                    (
                        item
                        for item in map_diagnostics
                        if isinstance(item, dict) and item.get("status") == "failed"
                    ),
                    None,
                )
                if isinstance(first_failure, dict):
                    raw_error = first_failure.get("error")
                    if isinstance(raw_error, dict):
                        self.coordinate_generation_summary["error"] = dict(raw_error)
                    else:
                        self.coordinate_generation_summary["error"] = {
                            "code": str(first_failure.get("error_code") or "coordinate_generation_failed"),
                            "message": str(raw_error or "座標生成に失敗しました"),
                        }
                    self.coordinate_generation_summary["stage"] = str(
                        first_failure.get("stage") or "unknown"
                    )
                else:
                    self.coordinate_generation_summary["stage"] = "unknown"
                    self.coordinate_generation_summary["error"] = {
                        "code": "coordinate_generation_failed",
                        "message": "座標生成に失敗しました",
                    }
            self._save_coordinate_generation_summary()
            # 一部成功は既存仕様どおり継続可能だが、全マップ失敗はGUI/CLIの
            # 成功表示を許可しない。
            return succeeded > 0

        except Exception as e:
            self.logger.error(f"座標生成中にエラー: {e}", exc_info=True)
            self.coordinate_generation_summary = {
                "schema_version": 2,
                "status": "failed",
                "attempted": locals().get("attempted", 0),
                "succeeded": locals().get("succeeded", 0),
                "partial": locals().get("partial", 0),
                "failed": locals().get("failed", 0) + 1,
                "total_updated": locals().get("total_updated", 0),
                "total_unresolved": locals().get("total_unresolved", 0),
                "maps": locals().get("map_diagnostics", []),
                "stage": "unknown",
                "error": {
                    "code": "coordinate_generation_internal",
                    "message": str(e),
                },
                "ocr": {
                    "attempted": False,
                    "runner_started": False,
                    "candidate_count": 0,
                    "validated_count": 0,
                },
            }
            self._save_coordinate_generation_summary()
            return False

    def _print_summary(self, result: Dict[str, Any]):
        """実行結果のサマリーを表示"""
        print("\n" + "=" * 50)
        print("実行結果サマリー")
        print("=" * 50)
        print(f"イベント名: {result['event']['name']}")
        print(f"抽出サークル数: {result['circle_count']}")
        print(f"処理時間: {result['duration']:.1f}秒")

        twitter_summary = result.get("twitter_processing")
        if twitter_summary:
            print("\nX/Twitter処理:")
            print(f"  状態: {twitter_summary.get('status')}")
            print(f"  対象: {twitter_summary.get('target_count', 0)}件")
            print(f"  処理済み: {twitter_summary.get('processed_count', 0)}件")
            print(f"  未処理/失敗: {twitter_summary.get('failed_count', 0)}件")
            print(f"  不正URL除外: {twitter_summary.get('invalid_url_count', 0)}件")
            if twitter_summary.get("reason"):
                print(f"  理由: {twitter_summary['reason']}")

        coordinate_summary = result.get("coordinate_generation")
        if coordinate_summary and coordinate_summary.get("status") != "not_requested":
            status = coordinate_summary.get("status")
            status_label = {"success": "完了", "partial": "一部未解決", "failed": "失敗"}.get(status, "不明")
            partial = coordinate_summary.get("partial", 0)
            complete = coordinate_summary.get("succeeded", 0) - partial
            print("\n座標生成:")
            print(f"  状態: {status_label}")
            print(
                "  マップ: "
                f"完了{complete}枚、一部未解決{partial}枚、失敗{coordinate_summary.get('failed', 0)}枚"
            )
            print(f"  更新: {coordinate_summary.get('total_updated', 0)}件")
            print(f"  未解決: {coordinate_summary.get('total_unresolved', 0)}件")
            if coordinate_summary.get("error"):
                error = coordinate_summary["error"]
                if isinstance(error, dict):
                    print(
                        "  診断: "
                        f"{error.get('code', 'unknown')}: "
                        f"{error.get('message', '')}"
                    )
                else:
                    print(f"  診断: {error}")

        print("\n出力ファイル:")
        for file_type, file_path in result["output_files"].items():
            print(f"  {file_type}: {file_path}")

        print("=" * 50)


def main():
    """メインエントリポイント"""
    parser = argparse.ArgumentParser(
        description="Event AutoPin - 様々なイベントサイトからサークル情報を抽出"
    )
    parser.add_argument("-v", "--verbose", action="store_true", help="詳細なログを出力")
    parser.add_argument(
        "-r",
        "--reprocess",
        action="store_true",
        help="再処理モード: 既存のevent.jsonからおしながき未記載のサークルを再処理",
    )
    parser.add_argument(
        "--regenerate-coordinates",
        action="store_true",
        help="座標を再生成: 既存のマップファイルから座標を再生成",
    )

    args = parser.parse_args()

    # Verboseモードの設定
    if args.verbose:
        os.environ["LOG_LEVEL"] = "DEBUG"

    try:
        generator = CircleListGenerator("config.yaml")
        success = generator.run(
            reprocess_mode=args.reprocess,
            regenerate_coordinates=args.regenerate_coordinates,
        )

        sys.exit(0 if success else 1)

    except KeyboardInterrupt:
        print("\n\n処理が中断されました。")
        sys.exit(1)
    except Exception as e:
        print(f"\n❌ エラーが発生しました: {e}")
        sys.exit(1)


if __name__ == "__main__":
    main()
