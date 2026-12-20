"""
Twitter Post Processor
パイプライン実行後にTwitter情報を追加処理する
"""

import asyncio
from contextvars import ContextVar
from copy import deepcopy
import hashlib
import re
import unicodedata
from functools import partial
from typing import Awaitable, List, Dict, Any, Optional
from datetime import datetime
from pathlib import Path
import json
from concurrent.futures import ThreadPoolExecutor
import time

from ..models import Circle, Event, ItemImage
from ..utils.crawl_execution import normalize_crawl_days
from ..utils.twitter_extractor import (
    COMPLETED_FETCH_OUTCOMES, TWITTER_POST_COUNT_FIELDS, TwitterExtractor,
)
from ..utils.twitter_search_window import build_twitter_search_window
from ..utils.logger import setup_logger
from ..utils.progress_logger import ProgressLogger
from ..utils.catalog_image_analyzer import CatalogImageAnalyzer
from ..utils.catalog_post_analyzer import CatalogPostAnalyzer
from ..utils.catalog_post_gate import CatalogPostGate
from . import catalog_post
from ..utils.reprocess_deadline import ReprocessDeadline, ReprocessDeadlineExceeded
from ..utils.reprocess_trace import (
    call_with_optional_trace,
    supports_keyword,
    trace_stage,
)
from ..utils.url_validation import normalize_twitter_profile_url
from ..utils.x_public_post import PublicPostError, fetch_public_post
from ..utils.llm_attempts import (
    api_models_from_attempts,
    build_image_llm_attempts,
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
from ..utils.grok_search_modes import resolve_grok_search_settings


_SAFE_FETCH_OUTCOMES = COMPLETED_FETCH_OUTCOMES | {
    "account_suspended",
    "account_not_found",
    "future_period",
    "rate_limited",
    "ai_filter_failed",
    "analysis_failed",
    "queue_unavailable",
    "timeline_unresolved",
    "user_lookup_unresolved",
    "not_observed",
    "processing_error",
    "outcome_unavailable",
}

_UNRESOLVED_FETCH_COUNTERS = {
    "rate_limited": "rate_limited_count",
    "ai_filter_failed": "ai_filter_failed_count",
    "analysis_failed": "analysis_failed_count",
    "user_lookup_unresolved": "user_lookup_unresolved_count",
    "timeline_unresolved": "timeline_unresolved_count",
}

_DIRECT_CATALOG_MEASUREMENT = ContextVar("direct_catalog_measurement", default=None)
_GROK_SEARCH_COUNT_FIELDS = ("grok_search_call_count", "grok_search_failed_count")


def _safe_fetch_outcome(value: Any) -> str:
    outcome = str(value or "").strip().lower()
    if outcome in _SAFE_FETCH_OUTCOMES:
        return outcome
    if outcome.startswith("user_lookup"):
        return "user_lookup_unresolved"
    if outcome.startswith("timeline"):
        return "timeline_unresolved"
    if outcome:
        return "transport_failure"
    return "outcome_unavailable"


def _twitter_target_identity_sha256(circle: Circle) -> str:
    identity = unicodedata.normalize(
        "NFKC",
        str(getattr(circle, "space", "") or "").strip()
        + "\t"
        + str(getattr(circle, "name", "") or "").strip(),
    ).lower()
    return hashlib.sha256(identity.encode("utf-8")).hexdigest()


def _safe_catalog_status(circle: Circle) -> str:
    status = str(getattr(circle, "catalog_status", "") or "").strip().lower()
    if status in {"confirmed", "preview", "no_extractable_items", "needs_recheck"}:
        return status
    if getattr(circle, "absence_status", None):
        return "absence"
    return "none"

logger = setup_logger(__name__)


def _fallback_enabled(config_dict: Dict[str, Any], key: str) -> bool:
    """既存設定を保ったまま、実行payloadの明示Falseだけを無効にする。"""

    value = config_dict.get(key, True)
    return True if value is None else bool(value)


def _supports_joint_attempt(attempt: Dict[str, Any]) -> bool:
    """本文+全画像を1回で送れるjoint方式の候補か判定する。"""

    return CatalogPostAnalyzer.supports([attempt])


def _call_with_optional_deadline(
    callable_obj: Any,
    *args: Any,
    deadline: Optional[ReprocessDeadline] = None,
    run_id: Any = None,
    trace: Any = None,
    **kwargs: Any,
) -> Any:
    if deadline is not None and supports_keyword(callable_obj, "deadline"):
        kwargs["deadline"] = deadline
    return call_with_optional_trace(
        callable_obj,
        *args,
        run_id=run_id,
        trace=trace,
        **kwargs,
    )


async def _await_with_optional_deadline(
    awaitable: Awaitable[Any],
    deadline: Optional[ReprocessDeadline],
    *,
    stage: str,
) -> Any:
    """Bound an async transport or executor future to the shared budget."""

    if deadline is None:
        return await awaitable
    try:
        timeout = deadline.require_time(stage=stage)
    except BaseException:
        close = getattr(awaitable, "close", None)
        if callable(close):
            close()
        raise
    try:
        return await asyncio.wait_for(awaitable, timeout=timeout)
    except ReprocessDeadlineExceeded:
        raise
    except asyncio.TimeoutError as exc:
        raise ReprocessDeadlineExceeded(
            f"reprocess deadline exceeded at {stage}",
            stage=stage,
        ) from exc


async def _run_in_executor_with_optional_deadline(
    loop: asyncio.AbstractEventLoop,
    callable_obj: Any,
    *args: Any,
    budget: Optional[ReprocessDeadline],
    stage: str,
    **kwargs: Any,
) -> Any:
    """Submit a blocking call only after reserving its current budget."""

    call = partial(callable_obj, *args, **kwargs)
    if budget is None:
        return await loop.run_in_executor(None, call)

    timeout = budget.require_time(stage=stage)
    future = loop.run_in_executor(None, call)
    try:
        return await asyncio.wait_for(future, timeout=timeout)
    except ReprocessDeadlineExceeded:
        raise
    except asyncio.TimeoutError as exc:
        raise ReprocessDeadlineExceeded(
            f"reprocess deadline exceeded at {stage}",
            stage=stage,
        ) from exc


class TwitterConfig:
    """Twitter処理の設定"""
    def __init__(self, config_dict: Dict[str, Any]):
        self.continue_on_error = bool(config_dict.get('continue_on_error', False))
        self.enabled = config_dict.get('enabled', False)
        self.days_before_event = normalize_crawl_days(
            config_dict.get('days_before_event'), name='days_before_event', default=30,
        )
        self.days_after_event = normalize_crawl_days(
            config_dict.get('days_after_event'), name='days_after_event', default=7,
        )
        self.max_workers = 1
        self.rate_limit_seconds = config_dict.get('rate_limit_seconds', 2)
        raw_model = config_dict.get('model') or DEFAULT_TEXT_PRIMARY_MODEL
        self.model = (
            [m.strip() for m in raw_model.split(',') if m.strip()]
            if isinstance(raw_model, str) and ',' in raw_model
            else raw_model
        )  # モデル名を直接指定
        self.output_dir = config_dict.get('output_dir', 'twitter_catalogs')
        # サイト用Cookieの選択値も受け取るが、X認証への利用可否は
        # TwitterExtractor側でdomainとauth_token/ct0の組み合わせを検証する。
        self.cookie_file = config_dict.get('cookie_file') or None
        self.project_root = config_dict.get('project_root') or None
        self.debug_limit = config_dict.get('debug_limit', None)  # デバッグ用の処理数制限
        self.additional_prompt = config_dict.get('catalog_additional_prompt', '')  # 追加プロンプト
        self.event_date = config_dict.get('event_date')  # YYYY-MM-DD形式
        # Grok検索の新契約とlegacy設定を一箇所で解決する。
        # use_grok_searchはGUI全体のon/off、新GUIの明示modeでは選択方式
        # だけが実行される。mode未指定時はAPI/Buildの旧独立挙動を保つ。
        grok_settings = resolve_grok_search_settings(config_dict)
        self.grok_search_settings = grok_settings
        self.use_grok_search = grok_settings.enabled
        self.grok_search_mode = grok_settings.mode
        self.grok_search_mode_explicit = grok_settings.explicit_mode
        self.grok_search_mode_valid = grok_settings.mode_valid
        self.grok_api_enabled = grok_settings.api_enabled
        self.grok_build_enabled = grok_settings.build_enabled
        self.grok_bot_enabled = grok_settings.bot_enabled
        # twscrape後もお品書きが空のサークルを、Grok Build(grok.exe, web検索)で再探索する段。
        # mode未指定の旧設定でのみ、use_grok_rescueの既定trueを維持する。
        self.use_grok_rescue = bool(config_dict.get('use_grok_rescue', True))
        self.grok_rescue_batch_size = int(config_dict.get('grok_rescue_batch_size') or 12)
        self.grok_rescue_timeout = float(config_dict.get('grok_rescue_timeout') or 900)
        self.grok_rescue_model = config_dict.get('grok_rescue_model') or None
        self.grok_bot_chat = config_dict.get('grok_bot_chat')
        self.grok_bot_owner_id = config_dict.get('grok_bot_owner_id')
        self.grok_bot_chat_id = config_dict.get('grok_bot_chat_id')
        self.grok_bot_root = config_dict.get('grok_bot_root')
        self.grok_bot_python = config_dict.get('grok_bot_python')
        self.grok_bot_timeout = float(config_dict.get('grok_bot_timeout') or self.grok_rescue_timeout)
        self.grok_search_run_id = config_dict.get('grok_search_run_id') or config_dict.get('run_id')
        self.image_llm_provider = config_dict.get('image_llm_provider') or DEFAULT_IMAGE_PRIMARY_PROVIDER
        if ':' in self.image_llm_provider:
            self.image_provider_kind, self.image_llm_provider_name = self.image_llm_provider.split(':', 1)
        else:
            self.image_provider_kind = 'api'
            self.image_llm_provider_name = self.image_llm_provider
        self.image_llm_model = config_dict.get('image_llm_model') or DEFAULT_IMAGE_PRIMARY_MODEL
        self.image_llm_effort = config_dict.get('image_llm_effort') or DEFAULT_IMAGE_PRIMARY_EFFORT
        self.image_fallback_llm_provider = (
            config_dict.get('image_fallback_llm_provider') or DEFAULT_IMAGE_FALLBACK_PROVIDER
        )
        if ':' in self.image_fallback_llm_provider:
            _, self.image_fallback_llm_provider_name = (
                self.image_fallback_llm_provider.split(':', 1)
            )
        else:
            self.image_fallback_llm_provider_name = self.image_fallback_llm_provider
        self.image_fallback_llm_model = (
            config_dict.get('image_fallback_llm_model') or DEFAULT_IMAGE_FALLBACK_MODEL
        )
        self.image_fallback_llm_effort = (
            config_dict.get('image_fallback_llm_effort') or DEFAULT_IMAGE_FALLBACK_EFFORT
        )
        self.image_api_reasoning_effort_map = config_dict.get(
            'image_api_reasoning_effort_map',
            {},
        )
        text_provider = config_dict.get('text_llm_provider') or DEFAULT_TEXT_PRIMARY_PROVIDER
        self.text_llm_provider = text_provider
        self.text_llm_cli_models = config_dict.get('text_llm_cli_models', {})
        self.text_llm_cli_efforts = config_dict.get('text_llm_cli_efforts', {})
        self.text_fallback_llm_provider = (
            config_dict.get('text_fallback_llm_provider') or DEFAULT_TEXT_FALLBACK_PROVIDER
        )
        self.text_fallback_llm_model = (
            config_dict.get('text_fallback_llm_model') or DEFAULT_TEXT_FALLBACK_MODEL
        )
        self.text_fallback_llm_effort = (
            config_dict.get('text_fallback_llm_effort') or DEFAULT_TEXT_FALLBACK_EFFORT
        )
        # 未指定は旧挙動（有効）だが、preflightが実行payloadへ書いたFalseは
        # 保存設定や既定値で上書きしない。
        self.text_fallback_llm_enabled = _fallback_enabled(
            config_dict, 'text_fallback_llm_enabled'
        )
        self.image_fallback_llm_enabled = _fallback_enabled(
            config_dict, 'image_fallback_llm_enabled'
        )
        text_cli_providers = (
            [text_provider]
            if text_provider and text_provider != 'api'
            else []
        )
        self.tweet_llm_cli_providers = config_dict.get(
            'tweet_llm_cli_providers',
            text_cli_providers,
        )
        self.tweet_llm_cli_models = config_dict.get(
            'tweet_llm_cli_models',
            config_dict.get('text_llm_cli_models', {}),
        )
        self.tweet_llm_cli_efforts = config_dict.get(
            'tweet_llm_cli_efforts',
            config_dict.get('text_llm_cli_efforts', {}),
        )
        self.tweet_llm_cli_timeout = config_dict.get('tweet_llm_cli_timeout', 900)
        self.skip_catalog_image_analysis = bool(
            config_dict.get('skip_catalog_image_analysis', False)
        )
        self.catalog_verification_mode = config_dict.get('catalog_verification_mode', 'full')
        self.direct_post_text_fallback_only = bool(config_dict.get('direct_post_text_fallback_only', False))
        self.api_reasoning_effort = config_dict.get('api_reasoning_effort') or DEFAULT_TEXT_PRIMARY_EFFORT
        self.api_reasoning_effort_map = config_dict.get(
            'api_reasoning_effort_map',
            {},
        )
        post_role = config_dict.get('oshinagaki_post')
        self.oshinagaki_post_role = post_role if isinstance(post_role, dict) else None


class TwitterPostProcessor:
    """パイプライン実行後のTwitter処理"""

    def __init__(self, config: TwitterConfig):
        """
        初期化

        Args:
            config: Twitter処理設定
        """
        self.config = config
        # event_dateから日付文字列を自動生成し、additional_promptに付加
        from src.utils.date_utils import format_event_date_jp
        date_jp = format_event_date_jp(config.event_date) if config.event_date else None
        if date_jp and config.additional_prompt:
            self.effective_additional_prompt = f"{date_jp}\n{config.additional_prompt}"
        elif date_jp:
            self.effective_additional_prompt = date_jp
        else:
            self.effective_additional_prompt = config.additional_prompt
        text_primary_model = (
            config.model[0] if isinstance(config.model, list) and config.model else config.model
        )
        if config.oshinagaki_post_role:
            role = config.oshinagaki_post_role
            post_provider = role.get('provider') or config.text_llm_provider
            post_model = role.get('model') or text_primary_model
            post_cli_models = role.get('cli_model_map')
            if not isinstance(post_cli_models, dict):
                post_cli_models = config.text_llm_cli_models
            post_cli_efforts = role.get('cli_effort_map')
            if not isinstance(post_cli_efforts, dict):
                post_cli_efforts = config.text_llm_cli_efforts
            post_effort = role.get('effort') or config.api_reasoning_effort

            # 旧role設定はimage fallbackを継承する。fallback_enabledはroleの
            # 明示値を最優先し、旧roleで未設定の場合だけimage flagへ戻す。
            post_fallback_enabled = role.get(
                'fallback_enabled', config.image_fallback_llm_enabled
            )
            if post_fallback_enabled is None:
                post_fallback_enabled = config.image_fallback_llm_enabled
            post_fallback_provider = role.get('fallback_provider') or config.image_fallback_llm_provider
            post_fallback_model = role.get('fallback_model') or config.image_fallback_llm_model
            post_fallback_effort = role.get('fallback_effort') or config.image_fallback_llm_effort
            text_attempts = build_text_llm_attempts(
                post_provider,
                post_model,
                post_cli_models,
                post_cli_efforts,
                post_fallback_provider,
                post_fallback_model,
                post_fallback_effort,
                primary_effort=post_effort,
                fallback_enabled=post_fallback_enabled,
            )
            # CLI候補はprimary/fallbackの保存順をそのまま候補選別へ渡す。
            post_cli_providers = []
            for attempt in text_attempts:
                provider = attempt.get('provider')
                if attempt.get('kind') == 'cli' and provider and provider not in post_cli_providers:
                    post_cli_providers.append(provider)
        else:
            post_cli_models = config.tweet_llm_cli_models
            post_cli_efforts = config.tweet_llm_cli_efforts
            post_cli_providers = config.tweet_llm_cli_providers
            text_attempts = build_text_llm_attempts(
                config.text_llm_provider,
                text_primary_model,
                config.text_llm_cli_models,
                config.text_llm_cli_efforts,
                config.text_fallback_llm_provider,
                config.text_fallback_llm_model,
                config.text_fallback_llm_effort,
                primary_effort=config.api_reasoning_effort,
                fallback_enabled=config.text_fallback_llm_enabled,
            )
        if config.oshinagaki_post_role and (
            not text_attempts or not _supports_joint_attempt(text_attempts[0])
        ):
            primary = text_attempts[0] if text_attempts else {}
            raise ValueError(
                'oshinagaki_postの主モデルは本文+全画像jointに非対応です '
                f'(provider={primary.get("provider") or "未選択"}, '
                f'model={primary.get("model") or "未選択"})'
            )
        self.twitter_extractor = TwitterExtractor(
            model=api_models_from_attempts(text_attempts),
            additional_prompt=config.additional_prompt,
            event_date=config.event_date,
            cli_providers=post_cli_providers,
            cli_model_map=post_cli_models,
            cli_effort_map=post_cli_efforts,
            cli_timeout=config.tweet_llm_cli_timeout,
            reasoning_effort=config.api_reasoning_effort,
            api_reasoning_effort_map=config.api_reasoning_effort_map,
            attempts=text_attempts,
            cookie_file=config.cookie_file,
            project_root=config.project_root,
        )
        self.progress = ProgressLogger()
        image_attempts = build_image_llm_attempts(
            config.image_llm_provider,
            config.image_llm_model,
            config.image_llm_effort,
            config.image_fallback_llm_provider,
            config.image_fallback_llm_model,
            config.image_fallback_llm_effort,
            config.image_fallback_llm_enabled,
        )
        has_image_cli = any(attempt.get("kind") == "cli" for attempt in image_attempts)
        self._catalog_image_analyzer_kwargs = {
            "model": api_models_from_attempts(image_attempts),
            "use_cli": has_image_cli,
            "api_reasoning_effort": config.image_llm_effort,
            "api_reasoning_effort_map": config.image_api_reasoning_effort_map,
            "attempts": image_attempts,
        }
        # modern post roleのjoint経路はvision設定を使わない。vision側の
        # 認証欠落でpost解析開始自体を妨げないよう、必要時まで遅延する。
        self.catalog_analyzer = (
            None
            if config.oshinagaki_post_role
            else CatalogImageAnalyzer(**self._catalog_image_analyzer_kwargs)
        )
        if config.oshinagaki_post_role:
            # post専用roleがある場合、本文とjointは同じpost候補列を使う。
            # 主候補が画像joint非対応CLIなら、保存値を別モデルへ変更せず、
            # 利用者へ明確に設定不備を返す。fallbackだけが非対応なら、その
            # 候補をjointから除外して対応可能な候補を順序どおり維持する。
            joint_attempts = [
                attempt for attempt in text_attempts if _supports_joint_attempt(attempt)
            ]
            self.catalog_post_unsupported_attempts = [
                dict(attempt) for attempt in text_attempts if not _supports_joint_attempt(attempt)
            ]
            if self.catalog_post_unsupported_attempts:
                logger.warning(
                    'oshinagaki_postのjoint非対応fallbackを除外しました: %s',
                    ', '.join(
                        str(attempt.get('provider') or attempt.get('kind'))
                        for attempt in self.catalog_post_unsupported_attempts
                    ),
                )
            self.catalog_post_analyzer = CatalogPostAnalyzer(
                self.catalog_analyzer, attempts=joint_attempts
            ) if joint_attempts else None
            if self.catalog_post_analyzer is not None:
                self.catalog_post_analyzer.unsupported_attempts = list(
                    self.catalog_post_unsupported_attempts
                )
        else:
            self.catalog_post_unsupported_attempts = []
            self.catalog_post_analyzer = (
                CatalogPostAnalyzer(self.catalog_analyzer, attempts=image_attempts)
                if CatalogPostAnalyzer.supports(image_attempts) else None
            )
        self.output_path = Path(config.output_dir)
        self.output_path.mkdir(exist_ok=True)
        self._post_reprocess_cache: Dict[str, Dict[str, Any]] = {}
        # サークル名 -> Xアカウントの状態(凍結/存在なし/未公開など)。event.json metadata.x_account_status へ出力する。
        self.x_account_status: Dict[str, Dict[str, Any]] = {}
        self.last_run_summary: Dict[str, Any] = {
            **dict.fromkeys(TWITTER_POST_COUNT_FIELDS, 0),
            **dict.fromkeys(_GROK_SEARCH_COUNT_FIELDS, 0),
            **dict.fromkeys(_UNRESOLVED_FETCH_COUNTERS.values(), 0),
            "status": "not_started",
            "grok_search_mode": getattr(config, "grok_search_mode", None),
            "grok_search_mode_explicit": bool(
                getattr(config, "grok_search_mode_explicit", False)
            ),
            "target_count": 0,
            "attempted_count": 0,
            "processed_count": 0,
            "failed_count": 0,
            "invalid_url_count": 0,
            "user_lookup_success_count": 0,
            "tweet_fetch_success_count": 0,
            "catalog_found_count": 0,
            "no_catalog_found_count": 0,
            "queue_unavailable_count": 0,
            "queue_failure_details": [],
            "transport_failure_count": 0,
            "unresolved_targets": [],
            "target_outcomes": [],
            "reason": None,
        }

        # Grok検索クライアントの初期化。API/Build/Botの方式を混在させない。
        self.grok_client = None
        self.grok_bot_client = None
        if getattr(config, 'grok_api_enabled', getattr(config, 'use_grok_search', False)):
            try:
                from ..utils.grok_search_client import GrokSearchClient
                self.grok_client = GrokSearchClient()
                logger.info("Grok search client initialized")
            except Exception as e:
                logger.warning(f"Grok検索の初期化に失敗（twscrapeにフォールバック）: {e}")
        if getattr(config, 'grok_bot_enabled', False):
            try:
                from ..utils.grok_bot_search import GrokBotSearchClient

                self.grok_bot_client = GrokBotSearchClient(config)
                logger.info("Grok Bot search client initialized")
            except Exception as e:
                # Botは選択方式以外へ自動切替せず、処理時に安全なエラーを
                # 記録してtwscrapeへ戻す。認証値はログへ出さない。
                logger.warning(
                    "Grok Bot検索の初期化に失敗（twscrapeにフォールバック）: %s",
                    type(e).__name__,
                )

    def _ensure_catalog_analyzer(self) -> Any:
        """Initialize legacy per-image vision analysis only when it is needed."""

        if self.catalog_analyzer is None:
            self.catalog_analyzer = CatalogImageAnalyzer(
                **self._catalog_image_analyzer_kwargs
            )
        return self.catalog_analyzer

    def metadata_for_event_json(self) -> Dict[str, Any]:
        """event.json の metadata へ載せる、Xアカウント状態(空なら何も載せない)。"""
        status = getattr(self, "x_account_status", None)
        return {"x_account_status": dict(status)} if status else {}

    @staticmethod
    def _extract_tweet_id_from_url(post_url: str) -> Optional[str]:
        match = re.search(r"(?:twitter\.com|x\.com)/[^/]+/status(?:es)?/(\d+)", str(post_url))
        return match.group(1) if match else None

    @staticmethod
    def _extract_username_from_url(twitter_url: str) -> Optional[str]:
        normalized = normalize_twitter_profile_url(twitter_url)
        return normalized.rsplit("/", 1)[-1] if normalized else None

    def _apply_catalog_detail(self, circle: Circle, detail: Dict[str, Any]) -> None:
        if detail.get('classification') == 'preview':
            circle.catalog_status = 'preview'
            logger.info(f"Circle {circle.name} classified as preview")
        else:
            circle.catalog_status = 'confirmed'

        if detail.get('is_existing_only', False) and detail.get('existing_only_confidence', 0) >= 0.7:
            circle.existing_only_status = '既刊のみ'
            logger.info(f"Circle {circle.name} marked as existing-only")

        detected_genre = detail.get('genre', '')
        if detected_genre:
            circle._detected_genre = detected_genre

        product_types = detail.get('product_types', []) or []
        circle._product_types = list(product_types) if isinstance(product_types, list) else []

    def _record_unresolved_target(
        self, circle: Circle, outcome: str, reason: Optional[str] = None
    ) -> None:
        """Keep a failed lookup visible without mutating the circle as empty."""

        summary = self.last_run_summary
        diagnostic = {
            "circle": str(getattr(circle, "name", ""))[:200],
            "outcome": str(outcome)[:80],
            "reason": str(reason or outcome)[:500],
        }
        targets = summary.setdefault("unresolved_targets", [])
        if not any(
            isinstance(item, dict)
            and all(item.get(key) == diagnostic[key] for key in diagnostic)
            for item in targets
        ):
            targets.append(diagnostic)

    def _apply_direct_post_cache(
        self,
        circle: Circle,
        cached: Dict[str, Any],
        post_url: str,
    ) -> None:
        if cached.get("catalog_status"):
            circle.catalog_status = cached["catalog_status"]
        if cached.get("existing_only_status"):
            circle.existing_only_status = cached["existing_only_status"]
        if cached.get("detected_genre"):
            circle._detected_genre = cached["detected_genre"]
        product_types = cached.get("product_types", [])
        circle._product_types = list(product_types) if isinstance(product_types, list) else []
        if cached.get("items") and not circle.items:
            circle.items = self._default_items_to_skipped(cached["items"])
        if cached.get("item_images"):
            circle.item_images = [
                ItemImage(path=img["path"], source=img.get("source", "twitter"))
                for img in cached["item_images"]
                if img.get("path")
            ]
        if post_url and post_url not in (circle.memo or ""):
            memo_prefix = circle.memo + "\n" if circle.memo else ""
            circle.memo = memo_prefix + post_url

    def _cache_direct_post_result(self, tweet_id: str, circle: Circle) -> None:
        self._post_reprocess_cache[tweet_id] = {
            "catalog_status": circle.catalog_status,
            "existing_only_status": circle.existing_only_status,
            "detected_genre": getattr(circle, "_detected_genre", None),
            "product_types": list(getattr(circle, "_product_types", []) or []),
            "items": self._default_items_to_skipped(circle.items),
            "item_images": [
                {"path": img.path, "source": img.source}
                for img in circle.item_images
            ],
        }

    def _cache_direct_post_result_with_deadline(
        self,
        tweet_id: str,
        circle: Circle,
        deadline: Optional[ReprocessDeadline] = None,
    ) -> None:
        if deadline is not None:
            deadline.require_time(stage="processor.direct_post")
        self._cache_direct_post_result(tweet_id, circle)
        if deadline is not None:
            try:
                deadline.require_time(stage="processor.direct_post")
            except ReprocessDeadlineExceeded:
                self._post_reprocess_cache.pop(tweet_id, None)
                raise

    @staticmethod
    def _default_items_to_skipped(items: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
        normalized: List[Dict[str, Any]] = []
        for item in items:
            data = dict(item)
            if data.get("checked") is None:
                data["checked"] = 3
            normalized.append(data)
        return normalized

    @staticmethod
    def _catalog_item_key(item: Dict[str, Any]) -> tuple:
        name = re.sub(r"\s+", "", str(item.get("name", ""))).lower()
        item_type = re.sub(r"\s+", "", str(item.get("type", ""))).lower()
        if name:
            return ("name", name, item_type)
        try:
            price = int(item.get("price", 0) or 0)
        except (TypeError, ValueError):
            price = 0
        return ("fallback", item_type, price)

    def _merge_catalog_items(
        self,
        image_items: List[Dict[str, Any]],
        text_items: List[Dict[str, Any]],
    ) -> List[Dict[str, Any]]:
        merged = self._default_items_to_skipped(image_items)
        index_by_key = {
            self._catalog_item_key(item): index
            for index, item in enumerate(merged)
        }

        for text_item in self._default_items_to_skipped(text_items):
            key = self._catalog_item_key(text_item)
            existing_index = index_by_key.get(key)
            if existing_index is None:
                index_by_key[key] = len(merged)
                merged.append(text_item)
                continue

            existing_item = merged[existing_index]
            incoming_values = {
                k: v for k, v in text_item.items() if v not in (None, "")
            }
            try:
                existing_price = int(existing_item.get("price", 0) or 0)
            except (TypeError, ValueError):
                existing_price = 0
            try:
                incoming_price = int(text_item.get("price", 0) or 0)
            except (TypeError, ValueError):
                incoming_price = 0
            if existing_price > 0 and incoming_price <= 0:
                incoming_values.pop("price", None)
            merged[existing_index] = {
                **existing_item,
                **incoming_values,
            }

        return merged

    async def _consolidate_catalog_items(
        self,
        items: List[Dict[str, Any]],
        event_name: str = "",
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
    ) -> List[Dict[str, Any]]:
        if deadline is not None:
            deadline.require_time(stage="text.consolidate")
        if len(items) < 2:
            return items

        llm_client = getattr(getattr(self, "twitter_extractor", None), "llm_client", None)
        consolidate = getattr(llm_client, "consolidate_catalog_items", None)
        if not callable(consolidate):
            return items

        loop = asyncio.get_event_loop()
        try:
            with trace_stage(run_id, "text.consolidate", trace):
                if deadline is not None:
                    deadline.require_time(stage="text.consolidate")
                consolidate_kwargs: Dict[str, Any] = {}
                if deadline is not None and supports_keyword(consolidate, "timeout"):
                    consolidate_kwargs["timeout"] = deadline.require_time(
                        stage="text.consolidate"
                    )
                if deadline is not None and supports_keyword(consolidate, "deadline"):
                    consolidate_kwargs["deadline"] = deadline
                consolidated = await _run_in_executor_with_optional_deadline(
                    loop,
                    consolidate,
                    items,
                    event_name,
                    **consolidate_kwargs,
                    budget=deadline,
                    stage="text.consolidate",
                )
                if deadline is not None:
                    deadline.require_time(stage="text.consolidate")
        except ReprocessDeadlineExceeded:
            raise
        except Exception as e:
            logger.warning(f"Failed to consolidate catalog items for {event_name}: {e}")
            return items

        if not consolidated:
            return items
        return self._default_items_to_skipped(consolidated)

    async def _merge_text_items_into_circle(
        self,
        circle: Circle,
        text_items: List[Dict[str, Any]],
        event_name: str = "",
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
    ) -> bool:
        if deadline is not None:
            deadline.require_time(stage="text.items")
        if not text_items:
            return False
        before = json.dumps(circle.items, ensure_ascii=False, sort_keys=True)
        merged = self._merge_catalog_items(circle.items, text_items)
        circle.items = await _call_with_optional_deadline(
            self._consolidate_catalog_items,
            merged,
            event_name,
            run_id=run_id,
            trace=trace,
            deadline=deadline,
        )
        if deadline is not None:
            deadline.require_time(stage="text.items")
        after = json.dumps(circle.items, ensure_ascii=False, sort_keys=True)
        logger.info(
            f"Merged {len(text_items)} text-derived items for {circle.name}; total={len(circle.items)}"
        )
        changed = before != after
        if self._apply_default_item_image(circle, overwrite=False):
            changed = True
        if deadline is not None:
            deadline.require_time(stage="text.items")
        return changed

    @staticmethod
    def _first_item_image_path(circle: Circle) -> Optional[str]:
        for image in circle.item_images:
            if image.path:
                return image.path
        return None

    def _apply_default_item_image(
        self,
        circle: Circle,
        overwrite: bool = False,
        replace_paths: Optional[set] = None,
    ) -> bool:
        image_path = self._first_item_image_path(circle)
        if not image_path:
            return False

        changed = False
        for item in circle.items:
            if not isinstance(item, dict):
                continue
            current_image = item.get("image")
            if overwrite or (replace_paths and current_image in replace_paths):
                if item.get("image") != image_path:
                    item["image"] = image_path
                    changed = True
        return changed

    @staticmethod
    def _merge_results(circles, circles_with_twitter, results):
        """処理結果を元の並び順へ戻す。同名サークルが別スペースにあっても取り違えないよう、名前ではなく元のオブジェクトで対応づける。"""
        replacements = {}
        for original, result in zip(circles_with_twitter, results):
            if isinstance(result, Exception):
                logger.error(f"Error processing circle {original.name}: {result}")
            elif isinstance(result, Circle):
                replacements[id(original)] = result
        return [replacements.get(id(c), c) for c in circles]

    async def process_circles(
        self,
        circles: List[Circle],
        event: Event,
        debug_limit: int = None,
        on_circle_complete: Any = None,
        on_event_monitor_commit: Any = None,
    ) -> List[Circle]:
        """
        サークルリストにTwitter情報を追加

        Args:
            circles: サークルリスト
            event: イベント情報
            debug_limit: デバッグ用に処理するサークル数を制限

        Returns:
            更新されたサークルリスト
        """
        self.last_run_summary = {
            **dict.fromkeys(TWITTER_POST_COUNT_FIELDS, 0),
            **dict.fromkeys(_GROK_SEARCH_COUNT_FIELDS, 0),
            **dict.fromkeys(_UNRESOLVED_FETCH_COUNTERS.values(), 0),
            "status": "running",
            "grok_search_mode": getattr(self.config, "grok_search_mode", None),
            "grok_search_mode_explicit": bool(
                getattr(self.config, "grok_search_mode_explicit", False)
            ),
            "target_count": 0,
            "attempted_count": 0,
            "processed_count": 0,
            "failed_count": 0,
            "invalid_url_count": 0,
            "user_lookup_success_count": 0,
            "tweet_fetch_success_count": 0,
            "catalog_found_count": 0,
            "no_catalog_found_count": 0,
            "queue_unavailable_count": 0,
            "queue_failure_details": [],
            "transport_failure_count": 0,
            "unresolved_targets": [],
            "reason": None,
        }
        if not self.config.enabled:
            logger.info("Twitter processing is disabled")
            self.last_run_summary["status"] = "disabled"
            return circles

        logger.info(f"Starting Twitter processing for {len(circles)} circles")
        if getattr(self.config, "grok_search_mode_explicit", False):
            selected_mode = getattr(self.config, "grok_search_mode", None)
            if not getattr(self.config, "use_grok_search", False):
                logger.info("Grok検索: OFF（明示modeのためBuild救済も停止）")
            elif selected_mode == "api":
                logger.info("Mode: Grok x_search API (with twscrape fallback)")
            elif selected_mode == "bot":
                logger.info("Mode: AoiTalk Grok Bot Chat (with twscrape fallback)")
            elif selected_mode == "build":
                logger.info("Mode: twscrape + Grok Build rescue")
            else:
                logger.warning("Grok検索modeが不正のため、Grok方式を停止します")
        elif self.grok_client:
            logger.info("Mode: Grok x_search (with twscrape fallback)")
        else:
            logger.info("Mode: twscrape + LLM")

        # Twitter URLを持つサークルのみフィルター
        circles_with_twitter = []
        invalid_url_count = 0
        settled_skipped = 0
        for circle in circles:
            if getattr(circle, "_catalog_settled", False):
                # おしながきが確定済み（前回の取り込み分）。再取得・上書きしない。
                settled_skipped += 1
                continue
            if not circle.twitter_url:
                continue
            normalized = normalize_twitter_profile_url(circle.twitter_url)
            if not normalized:
                logger.warning(
                    f"Invalid Twitter profile URL for {circle.name}: {circle.twitter_url}"
                )
                circle.twitter_url = None
                invalid_url_count += 1
                continue
            circle.twitter_url = normalized
            circles_with_twitter.append(circle)
        logger.info(f"Found {len(circles_with_twitter)} circles with Twitter URLs")
        if settled_skipped:
            logger.info(f"確定済みのおしながきを保持するため {settled_skipped} 件をX処理から除外しました")
        self.last_run_summary["invalid_url_count"] = invalid_url_count

        # デバッグモードの場合は処理数を制限
        if debug_limit or self.config.debug_limit:
            limit = debug_limit or self.config.debug_limit
            logger.info(f"Debug mode: limiting to {limit} circles")
            circles_with_twitter = circles_with_twitter[:limit]

        self.last_run_summary["target_count"] = len(circles_with_twitter)

        monitor_summary = {"candidate_count": 0, "accepted_count": 0,
                           "fallback_count": 0, "legacy_search_count": 0, "skipped_search_count": 0,
                           "rejected_reasons": {}, "elapsed_seconds": 0.0}
        self.last_run_summary["event_monitor"] = monitor_summary
        target_outcomes = []
        source_circle_indices = {id(circle): index for index, circle in enumerate(circles)}
        for ordinal, circle in enumerate(circles_with_twitter, start=1):
            circle_index = getattr(circle, "_circle_index", source_circle_indices[id(circle)])
            target_outcomes.append(
                {
                    **dict.fromkeys(TWITTER_POST_COUNT_FIELDS, 0),
                    **dict.fromkeys(_GROK_SEARCH_COUNT_FIELDS, 0),
                    "target_ordinal": ordinal,
                    "circle_index": (
                        circle_index
                        if isinstance(circle_index, int)
                        and not isinstance(circle_index, bool)
                        else None
                    ),
                    "circle_identity_sha256": _twitter_target_identity_sha256(circle),
                    "fetch_outcome": "not_observed",
                    "processing_status": "not_attempted",
                    "catalog_status": "none",
                    "item_count": 0,
                    "item_image_count": 0,
                    "persistence_status": "not_evaluated",
                    "persisted_update": None,
                    "completion_status": "unknown",
                }
            )
        self.last_run_summary["target_outcomes"] = target_outcomes

        if not circles_with_twitter:
            logger.warning("No circles with Twitter URLs found")
            self.last_run_summary["status"] = "no_targets"
            return circles

        # イベント日時を取得（優先順位: config.event_date → event.date → additional_prompt）
        logger.info(f"Event info: name={event.name}, date={event.date}, venue={event.venue}")
        event_date = None
        if self.config.event_date:
            event_date = self._parse_event_date(self.config.event_date)
            if event_date:
                logger.info(f"config.event_dateからイベント日付を取得: {event_date}")
        if not event_date:
            event_date = self._parse_event_date(event.date)
        if not event_date:
            event_date = self._parse_event_date(self.config.additional_prompt)
            if event_date:
                logger.info(f"additional_promptからイベント日付を取得: {event_date}")
        if not event_date:
            logger.error("イベント日付を特定できません。config.yamlのcatalog_additional_promptに開催日を記載してください。")
            self.last_run_summary.update(
                status="failed",
                failed_count=len(circles_with_twitter),
                reason="イベント日付を特定できません",
            )
            for target_outcome in target_outcomes:
                target_outcome.update(
                    fetch_outcome="not_observed",
                    processing_status="failed",
                    persistence_status="not_saved_after_processing_failure",
                    persisted_update=False,
                )
            return circles
        logger.info(f"Parsed event date: {event_date}")
        window = build_twitter_search_window(
            event_date,
            getattr(self.config, "days_before_event", 30),
            getattr(self.config, "days_after_event", 7),
        )
        self.last_run_summary["search_window"] = window.as_metadata()
        logger.info("X投稿の対象期間 UTC %s 以上、%s 未満", window.start.isoformat(), window.end_exclusive.isoformat())
        for circle in circles:
            circle._twitter_processing_succeeded = False
        if window.is_future():
            reason = "検索対象の日付はすべて未来です"
            self.last_run_summary.update(status="skipped", reason=reason)
            for target_outcome in target_outcomes:
                target_outcome.update(fetch_outcome="future_period", persistence_status="not_attempted")
            logger.warning("X投稿の取得をスキップしました: %s", reason)
            return circles

        self.progress.start_task("X投稿の取得・判定の試行", len(circles_with_twitter))

        # X/Twitter scraping uses account rotation and checked-tweet bookkeeping.
        # Keep this sequential so per-circle state cannot be mixed.
        results = []
        uncertain_grok_delivery = None
        continue_on_error = getattr(self.config, "continue_on_error", False)
        for i, circle in enumerate(circles_with_twitter):
            target_outcome = target_outcomes[i]
            self.last_run_summary["attempted_count"] += 1
            # EventMonitorやGrokが取得を省略しても前のサークルの値を持ち越さない。
            self.twitter_extractor._last_fetch_stats = {}
            self._grok_search_counts = dict.fromkeys(_GROK_SEARCH_COUNT_FIELDS, 0)
            processing_error = None
            try:
                monitor_accepted = False
                if on_event_monitor_commit is not None:
                    monitor_accepted = await self._try_event_monitor(
                        circle, event, event_date, on_event_monitor_commit, monitor_summary)
                if monitor_accepted:
                    results.append(circle)
                    circle._twitter_processing_succeeded = True
                    target_outcome.update(fetch_outcome="catalog_found", processing_status="processed",
                                          catalog_status="confirmed", item_count=len(circle.items),
                                          item_image_count=len(circle.item_images),
                                          catalog_detected_count=1,
                                          persistence_status="saved", persisted_update=True)
                    self.last_run_summary["catalog_detected_count"] += 1
                    continue
                monitor_summary["legacy_search_count"] += 1
                if on_event_monitor_commit is not None:
                    monitor_summary["fallback_count"] += 1
                # 後段の解析が失敗しても途中まで変更したメモ・商品・既読IDを残さない。
                processed_circle = await self._process_single_circle(
                    deepcopy(circle), event_date, event.name, i,
                )
                circle.__dict__.update(processed_circle.__dict__)
                results.append(circle)
            except Exception as e:
                results.append(e)
                processing_error = e

            fetch_stats = self.twitter_extractor._last_fetch_stats
            if not isinstance(fetch_stats, dict):
                fetch_stats = {}
            for key in ("user_lookup_success_count", "tweet_fetch_success_count"):
                self.last_run_summary[key] += int(bool(fetch_stats.get(key)))
            for key in TWITTER_POST_COUNT_FIELDS:
                value = fetch_stats.get(key, 0)
                if type(value) is int and value >= 0:
                    target_outcome[key] = value
                    self.last_run_summary[key] += value
            for key, value in self._grok_search_counts.items():
                target_outcome[key] = value
                self.last_run_summary[key] += value
            outcome = fetch_stats.get("outcome")

            if processing_error is not None:
                from ..utils.grok_build import GrokBuildError
                if isinstance(processing_error, GrokBuildError) and processing_error.code in {
                    "unknown_delivery", "cancelled"
                }:
                    uncertain_grok_delivery = processing_error.code
                failure_outcome = "processing_error"
                if outcome in COMPLETED_FETCH_OUTCOMES:
                    failure_outcome = "analysis_failed"
                elif outcome and outcome != "not_started":
                    failure_outcome = _safe_fetch_outcome(outcome)
                counter = _UNRESOLVED_FETCH_COUNTERS.get(failure_outcome)
                if counter:
                    self.last_run_summary[counter] += 1
                elif failure_outcome == "transport_failure":
                    self.last_run_summary["transport_failure_count"] += 1
                target_outcome.update(
                    fetch_outcome=failure_outcome,
                    processing_status="failed",
                    catalog_status=_safe_catalog_status(circle),
                    item_count=len(getattr(circle, "items", []) or []),
                    item_image_count=len(getattr(circle, "item_images", []) or []),
                )
                reason = f"{type(processing_error).__name__}: {processing_error}"
                self._record_unresolved_target(circle, failure_outcome, reason)
                if continue_on_error and not uncertain_grok_delivery and not getattr(
                    self.twitter_extractor, "_twscrape_unavailable_reason", None
                ):
                    logger.error(
                        f"サークルの再処理に失敗しました: {circle.name}: {reason}。"
                        "既存データを保持し、次のサークルへ進みます"
                    )
                    continue
                self.last_run_summary["reason"] = reason
                logger.error(
                    "X/Twitterクロールを中断しました: "
                    f"処理済み {i}/{len(circles_with_twitter)}件, "
                    f"未処理 {len(circles_with_twitter) - i}件, "
                    f"理由={type(processing_error).__name__}: {processing_error}"
                )
                break

            safe_outcome = _safe_fetch_outcome(outcome)
            is_processed = outcome is None or outcome in COMPLETED_FETCH_OUTCOMES
            target_outcome.update(
                fetch_outcome=safe_outcome,
                processing_status="processed" if is_processed else "unresolved",
                catalog_status=_safe_catalog_status(circle),
                item_count=len(getattr(circle, "items", []) or []),
                item_image_count=len(getattr(circle, "item_images", []) or []),
            )
            if not is_processed:
                self._record_unresolved_target(circle, outcome, fetch_stats.get("reason"))
                if fetch_stats.get("failure_code") == "NO_ACCOUNT_AVAILABLE":
                    self.last_run_summary["queue_unavailable_count"] += 1
                    self.last_run_summary["queue_failure_details"].append(
                        {
                            "target_number": i + 1,
                            "stage": fetch_stats.get("failure_stage"),
                            "queue": fetch_stats.get("failure_queue"),
                            "code": fetch_stats.get("failure_code"),
                            "exception_type": fetch_stats.get("exception_type"),
                            "failed_request_dispatched": fetch_stats.get(
                                "failed_request_dispatched"
                            ),
                            "response_status_code": fetch_stats.get(
                                "response_status_code"
                            ),
                            "partial_tweet_count": int(
                                fetch_stats.get("partial_tweet_count") or 0
                            ),
                        }
                    )
                elif safe_outcome in _UNRESOLVED_FETCH_COUNTERS:
                    self.last_run_summary[_UNRESOLVED_FETCH_COUNTERS[safe_outcome]] += 1
                else:
                    self.last_run_summary["transport_failure_count"] += 1

            unavailable_reason = getattr(
                self.twitter_extractor, "_twscrape_unavailable_reason", None
            )
            if unavailable_reason:
                if is_processed:
                    target_outcome.update(processing_status="unresolved", fetch_outcome="transport_failure")
                self.last_run_summary["reason"] = f"twscrape: {unavailable_reason}"
                logger.error(
                    "X/Twitterクロールを中断しました: "
                    f"処理済み {i}/{len(circles_with_twitter)}件, "
                    f"未処理 {len(circles_with_twitter) - i}件, "
                    f"理由={unavailable_reason}"
                )
                break

            circle._twitter_processing_succeeded = is_processed
            if on_circle_complete is not None and circle._twitter_processing_succeeded:
                callback_result = on_circle_complete(circle)
                if asyncio.iscoroutine(callback_result):
                    await callback_result

        # twscrape後もお品書きが空のサークルをGrok Build(web検索)で再探索する。
        # 画像の解析は設定の画像モデルが行い、Grokの回答は投稿URLと状態の候補としてのみ使う。
        if uncertain_grok_delivery:
            self.last_run_summary["grok_rescue"] = {
                "status": "skipped", "reason": uncertain_grok_delivery,
                "candidate_count": 0, "batches": 0, "processed": [],
            }
            logger.warning("Grok応答が未確定のため同一実行中の再探索を停止: %s", uncertain_grok_delivery)
        else:
            try:
                from .grok_rescue import run_grok_rescue

                self.last_run_summary["grok_rescue"] = await run_grok_rescue(
                    self, circles_with_twitter, results, event, event_date,
                    target_outcomes, on_circle_complete=on_circle_complete,
                )
                rescue_summary = self.last_run_summary["grok_rescue"]
                self.last_run_summary["grok_search_call_count"] += rescue_summary.get("batches", 0)
                self.last_run_summary["grok_search_failed_count"] += len(rescue_summary.get("failed_batches", []))
            except Exception as rescue_error:  # noqa: BLE001 - 救済段は本処理を止めない
                logger.warning("Grok再探索を実行できませんでした(続行): %s", type(rescue_error).__name__)

        # 結果を統合
        updated_circles = self._merge_results(circles, circles_with_twitter, results)

        self.progress.end_task()

        # 処理結果をサマリー
        self._print_summary(updated_circles)

        processed_count = sum(target["processing_status"] == "processed" for target in target_outcomes)
        failed_count = len(target_outcomes) - processed_count
        status = ("partial" if processed_count else "failed") if failed_count else "ok"
        self.last_run_summary.update(
            status=status,
            processed_count=processed_count,
            failed_count=failed_count,
            catalog_found_count=sum(target["fetch_outcome"] == "catalog_found" for target in target_outcomes),
            no_catalog_found_count=sum(target["fetch_outcome"] == "no_catalog_found" for target in target_outcomes),
            reason=(self.last_run_summary["reason"] or "X投稿を取得・判定できなかった対象があります") if failed_count else None,
        )
        logger.info(
            "X投稿の実行結果: %s、処理済み%d件、未解決・未処理%d件、AI判定へ渡した投稿%d件、呼び出し%d回、検出%d件",
            status, processed_count, failed_count, self.last_run_summary["ai_checked_post_count"],
            self.last_run_summary["ai_filter_call_count"], self.last_run_summary["catalog_detected_count"],
        )

        return updated_circles

    async def _try_event_monitor(self, circle, event, event_date, commit, summary):
        """48候補は保存と再読込が確認できた場合だけ通常探索を省略する。"""
        import base64
        from ..utils.event_monitor_client import EventMonitorClient
        from ..utils.grok_build import GrokBuildError
        started = time.monotonic()

        def reject(reason):
            reasons = summary["rejected_reasons"]
            reasons[reason] = reasons.get(reason, 0) + 1

        try:
            client = EventMonitorClient.from_environment()
            if client is None:
                reject("provider_unconfigured")
                return False
            username = self._extract_username_from_url(circle.twitter_url)
            if not username:
                reject("invalid_account")
                return False
            args = dict(event_name=event.name, event_date=event_date.strftime("%Y-%m-%d"),
                circle_id=hashlib.sha256((circle.name + "\0" + str(circle.space or "")).encode()).hexdigest(),
                circle_name=circle.name, accounts=[{"platform": "twitter", "handle": username}], limit=5)
            if circle.space:
                args["space_number"] = circle.space
            if event.venue:
                args["venue"] = event.venue
            response = await client.list_candidates(**args)
            candidates = response.get("candidates", [])[:5]
            summary["candidate_count"] += len(candidates)
            if not candidates:
                reject("no_candidates")
            for candidate in candidates:
                try:
                    post_id = candidate["post_id"]
                    media = candidate["media"]
                    if (not isinstance(post_id, str) or not post_id.isdigit() or not media
                            or str(candidate.get("url", "")).rstrip("/").rsplit("/", 1)[-1] != post_id):
                        reject("candidate_invalid")
                        continue
                    if [item.get("slot") for item in media] != list(range(len(media))):
                        reject("media_order_invalid")
                        continue
                    async def load(slot):
                        item = media[slot]
                        if not item.get("local_available"):
                            return None
                        data = await client.get_media(response["instance_id"], post_id, slot, item["url"])
                        return base64.b64decode(data["content_base64"], validate=True)
                    result = await catalog_post.process_event_monitor_post(
                        self, circle, candidate.get("text", ""), [m["url"] for m in media],
                        event.name, event_date, candidate["url"], circle_name=circle.name,
                        space=circle.space or "", account=username, image_loader=load)
                    if result.get("status") != "accepted":
                        reject(str(result.get("reason") or "rejected"))
                        continue
                    staged = result["circle"]
                    staged._checked_tweet_ids = sorted(set(getattr(staged, "_checked_tweet_ids", []) or []) | {int(post_id)})
                    staged.event_monitor_provenance = {
                        "instance_id": response["instance_id"], "post_id": post_id,
                        "source_url": candidate["url"], "posted_at": candidate.get("posted_at"),
                        "event_name": event.name, "event_date": event_date.strftime("%Y-%m-%d"),
                        "circle_name": circle.name, "space": circle.space or "",
                        "analysis": result["analysis"], "reason": result["reason"]}
                    try:
                        persisted = commit(circle, staged)
                        if asyncio.iscoroutine(persisted):
                            persisted = await persisted
                    except Exception:
                        # 結果不明の画像は参照されている可能性があるため保持する。
                        reject("save_unknown")
                        return False
                    if not persisted:
                        for image in result.get("created_images", []):
                            try:
                                image.unlink(missing_ok=True)
                            except OSError:
                                logger.warning("候補画像を削除できません: %s", image)
                        reject("save_failed")
                        return False
                    circle.__dict__.update(staged.__dict__)
                    summary["accepted_count"] += 1
                    summary["skipped_search_count"] += 1
                    return True
                except GrokBuildError as exc:
                    if exc.code in {"unknown_delivery", "cancelled"}:
                        raise
                    reject("analysis_error")
                except ReprocessDeadlineExceeded:
                    raise
                except Exception as exc:
                    logger.warning("48候補の解析に失敗: %s", type(exc).__name__)
                    reject("analysis_error")
            return False
        except GrokBuildError as exc:
            if exc.code in {"unknown_delivery", "cancelled"}:
                raise
            reject("analysis_error")
            return False
        except ReprocessDeadlineExceeded:
            raise
        except Exception as exc:
            logger.warning("48候補を取得できません: %s", type(exc).__name__)
            reject("provider_error")
            return False
        finally:
            summary["elapsed_seconds"] += time.monotonic() - started

    async def _process_single_circle(
        self,
        circle: Circle,
        event_date: datetime,
        event_name: str,
        index: int
    ) -> Circle:
        """単一のサークルのTwitter情報を処理"""
        try:
            self.progress.update_progress(circle.name)

            # Twitter URLからユーザー名を抽出
            username = self._extract_username_from_url(circle.twitter_url)
            if not username:
                logger.warning(f"Invalid Twitter URL for {circle.name}: {circle.twitter_url}")
                return circle

            # レート制限対策
            await asyncio.sleep(self.config.rate_limit_seconds)

            # Grok方式 or twscrapeモード。新契約は選択方式だけを通す。
            if getattr(self, "grok_bot_client", None):
                try:
                    return await self._process_with_grok_bot(
                        deepcopy(circle), username, event_date, event_name
                    )
                except Exception as e:
                    logger.warning(
                        "Grok Bot検索に失敗（twscrapeにフォールバック）: %s: %s",
                        circle.name,
                        type(e).__name__,
                    )
                    return await self._process_with_twscrape(
                        circle, username, event_date, event_name
                    )
            if self.grok_client:
                try:
                    return await self._process_with_grok(deepcopy(circle), username, event_date, event_name)
                except Exception as e:
                    logger.warning(f"Grok検索に失敗（twscrapeにフォールバック）: {circle.name}: {e}")
                    return await self._process_with_twscrape(circle, username, event_date, event_name)
            else:
                return await self._process_with_twscrape(circle, username, event_date, event_name)

        except Exception as e:
            logger.error(f"Error processing circle {circle.name}: {e}")
            raise

    async def _process_with_grok(
        self,
        circle: Circle,
        username: str,
        event_date: datetime,
        event_name: str,
    ) -> Circle:
        """Grok x_search を使ったサークル処理"""
        result = await self._run_grok_search(
            self.grok_client, "Grok API", username, event_date, event_name,
        )
        return await self._apply_grok_search_result(circle, username, result, event_name)

    async def _process_with_grok_bot(
        self,
        circle: Circle,
        username: str,
        event_date: datetime,
        event_name: str,
    ) -> Circle:
        """AoiTalkのChat専用Grok Bot方式で検索する。"""

        result = await self._run_grok_search(
            self.grok_bot_client, "Grok Bot", username, event_date, event_name,
        )
        return await self._apply_grok_search_result(circle, username, result, event_name)

    async def _run_grok_search(self, client, label, username, event_date, event_name):
        counts = getattr(self, "_grok_search_counts", None)
        if counts is None:
            counts = self._grok_search_counts = dict.fromkeys(_GROK_SEARCH_COUNT_FIELDS, 0)
        counts["grok_search_call_count"] += 1
        try:
            result = await client.search_catalog_tweet(
                username=username, event_name=event_name, event_date=event_date,
                days_before=self.config.days_before_event, days_after=self.config.days_after_event,
                additional_prompt=self.effective_additional_prompt,
            )
            if result.get("error"):
                raise RuntimeError(f"{label} 検索に失敗しました")
        except Exception:
            counts["grok_search_failed_count"] += 1
            raise

        if not result.get("found"):
            outcome = "no_catalog_found"
        elif result.get("is_absence"):
            outcome = "absence_found"
        else:
            outcome = "catalog_found"
        extractor = getattr(self, "twitter_extractor", None)
        if extractor is not None:
            extractor._last_fetch_stats = {
                "outcome": outcome,
                "catalog_detected_count": int(outcome == "catalog_found"),
            }
        return result

    async def _apply_grok_search_result(
        self,
        circle: Circle,
        username: str,
        result: Dict[str, Any],
        event_name: str,
    ) -> Circle:
        """API/Botの検索結果をサークルへ適用する共通処理。"""

        if not result.get("found"):
            logger.info(f"Grok: お品書きツイートなし - {circle.name} (@{username})")
            return circle

        if result.get("is_absence"):
            circle.absence_status = "欠席"
            url = result.get("tweet_url")
            if url and url not in (circle.memo or ""):
                circle.memo = (circle.memo + "\n" if circle.memo else "") + url
            logger.info(f"Grok: 欠席 - {circle.name} (reason: {result.get('reason', '')})")
            return circle

        if result.get("is_existing_only"):
            circle.existing_only_status = "既刊のみ"
            logger.info(f"Grok: 既刊のみ - {circle.name} (reason: {result.get('reason', '')})")

        if result.get("is_preview"):
            circle.catalog_status = "preview"
            logger.info(f"Grok: おしながき予告 - {circle.name} (reason: {result.get('reason', '')})")
        else:
            circle.catalog_status = "confirmed"

        tweet_url = result.get("tweet_url")
        tweet_id = result.get("tweet_id")
        if tweet_id:
            circle._checked_tweet_ids = [int(tweet_id)]

        detected_genre = result.get("genre", "")
        if detected_genre:
            circle._detected_genre = detected_genre
        product_types = result.get("product_types", []) or []
        circle._product_types = list(product_types) if isinstance(product_types, list) else []

        if tweet_url:
            memo_prefix = circle.memo + "\n" if circle.memo else ""
            circle.memo = memo_prefix + tweet_url
            logger.info(f"Grok: お品書き発見 - {circle.name} -> {tweet_url}")

        if circle.catalog_status == "preview":
            return circle

        if tweet_id:
            media_urls = await self._fetch_tweet_media(tweet_id)
            if media_urls:
                await self._download_and_process_images(circle, media_urls)
            else:
                logger.info(f"Grok: 画像なし - {circle.name}")
        return circle

    async def _process_with_twscrape(
        self,
        circle: Circle,
        username: str,
        event_date: datetime,
        event_name: str,
    ) -> Circle:
        """従来のtwscrape + LLMを使ったサークル処理"""
        # 永続checked stateと、同一runだけの再取得防止IDを分離する。
        existing_ids = list(getattr(circle, '_skip_tweet_ids', []) or [])
        existing_ids += list(getattr(circle, '_checked_tweet_ids', []) or [])
        run_skip_ids = list(getattr(circle, '_run_skip_tweet_ids', []) or [])
        skip_tweet_ids = sorted(set(existing_ids + run_skip_ids))

        # お品書きツイートを抽出。共通判断クライアントが使える場合は分類で候補を決め、
        # 本文判定に拾われなかった画像付き投稿は本文+全画像の同時解析（既存の画像解析）へ保持する。
        extract = self.twitter_extractor.extract_catalog_tweets
        gate_kwargs: Dict[str, Any] = {}
        if (
            isinstance(getattr(self.twitter_extractor, "decision_gate", None), CatalogPostGate)
            and supports_keyword(extract, "use_decision_gate")
        ):
            gate_kwargs["use_decision_gate"] = True
            if catalog_post.enabled(self) and supports_keyword(extract, "image_candidates"):
                gate_kwargs["image_candidates"] = True
        catalog_tweets = await extract(
            username=username,
            event_date=event_date,
            days_before=self.config.days_before_event,
            days_after=self.config.days_after_event,
            event_name=event_name,
            skip_tweet_ids=skip_tweet_ids,
            **gate_kwargs,
        )

        # タイムラインが未解決でも、成功したユーザー取得の観測値は保持する。
        stats = getattr(catalog_tweets, "fetch_stats", {})
        if stats:
            self.twitter_extractor._last_fetch_stats = stats
        count = stats.get("follower_count") if isinstance(stats, dict) else None
        if isinstance(count, int) and not isinstance(count, bool) and count >= 0:
            circle.follower_count = stats["follower_count"]
            circle.follower_observed_at = stats.get("follower_observed_at")
            circle.follower_source = stats.get("follower_source")

        # チェック済みツイートIDを記録（checked_tweets.json更新用）
        checked_ids = list(getattr(catalog_tweets, 'checked_tweet_ids', []))
        # direct処理に失敗した一時除外IDは永続保存しない。
        circle._checked_tweet_ids = list(set(existing_ids + checked_ids))

        # おしながきツイートと欠席ツイートを分離
        absence_tweets = [t for t in catalog_tweets if t.get('is_absence', False)]
        catalog_only_tweets = [t for t in catalog_tweets if not t.get('is_absence', False)]
        # 本文判定で確定したおしながきと、画像解析だけに回す保持候補（候補は末尾）を区別する。
        text_confirmed_tweets = [
            t for t in catalog_only_tweets if t.get('candidate_source') != 'image_retained'
        ]

        # おしながきツイートが一切見つからず、欠席ツイートのみの場合
        if not text_confirmed_tweets and absence_tweets:
            # 欠席ツイートがイベント関連か判定（イベント名が含まれるか）
            event_related_absence = False
            for tweet in absence_tweets:
                if event_name and event_name.lower() in tweet['text'].lower():
                    event_related_absence = True
                    break

            if event_related_absence:
                circle.absence_status = '欠席'
                for tweet in absence_tweets:
                    url = tweet.get("url")
                    if event_name.lower() in tweet["text"].lower() and url and url not in (circle.memo or ""):
                        circle.memo = (circle.memo + "\n" if circle.memo else "") + url
                logger.info(f"Circle {circle.name} marked as absent (event-related)")
                return circle

        # おしながきツイートがない場合（欠席でもない）
        if not catalog_only_tweets:
            logger.info(f"No catalog tweets found for {circle.name}")
            return circle

        # ベストツイートを特定（バッチ判定で is_best フラグが付いている場合はそれを使用）
        best_tweets = [t for t in catalog_only_tweets if t.get('is_best')]
        if best_tweets:
            best_tweet = best_tweets[0]
            logger.info(f"Using batch-selected best tweet for {circle.name}")
        else:
            best_tweet = catalog_only_tweets[0]

        # API設定では本文と全画像を一緒に見てから分類・抽出する。
        if catalog_post.enabled(self):
            before = (len(circle.items), circle.catalog_status, circle.absence_status)
            try:
                result = await catalog_post.process_candidates(
                    self, circle, catalog_only_tweets, best_tweet, event_name, event_date,
                )
            except Exception:
                circle._checked_tweet_ids = existing_ids
                raise
            if not text_confirmed_tweets and isinstance(stats, dict):
                # 画像解析だけで採用された場合に限り、本文判定前の outcome を実結果へ更新する。
                if len(result.items) > before[0] or (
                    result.catalog_status != before[1]
                    and result.catalog_status in {"confirmed", "needs_recheck", "preview"}
                ):
                    stats.update(outcome="catalog_found", catalog_detected_count=1)
                elif result.absence_status != before[2] and result.absence_status:
                    stats.update(outcome="absence_found")
            return result

        # 統合LLM判定: 分類（確定/予告）+ 既刊のみ + 頒布物種別を1回で判定
        loop = asyncio.get_event_loop()
        detail = await loop.run_in_executor(
            None,
            self.twitter_extractor.llm_client.analyze_catalog_tweet_detail,
            best_tweet['text'],
            event_name
        )

        self._apply_catalog_detail(circle, detail)

        # お品書きツイートのURLをメモに記載（欠席ツイートを除外）
        catalog_urls = [tweet['url'] for tweet in catalog_only_tweets]
        if catalog_urls:
            memo_prefix = circle.memo + "\n" if circle.memo else ""
            circle.memo = memo_prefix + "\n".join(catalog_urls)
            logger.info(f"Added catalog tweet URLs to memo for {circle.name}")

        # 予告の場合は画像DLをスキップ
        if circle.catalog_status == 'preview':
            return circle

        # お品書き画像をダウンロード（best_tweetを優先、なければ他の候補から）
        image_downloaded = False
        if best_tweet.get('media'):
            image_downloaded = await self._download_and_process_images(
                circle,
                best_tweet['media'],
                failure_context="best tweet",
            )

        if not image_downloaded:
            for tweet in catalog_only_tweets:
                if tweet is best_tweet:
                    continue  # best_tweetは既に試した
                if tweet['media']:
                    if await self._download_and_process_images(
                        circle,
                        tweet['media'],
                        failure_context="catalog tweet",
                    ):
                        break

        text_items = await loop.run_in_executor(
            None,
            lambda: self.twitter_extractor.llm_client.extract_catalog_items_from_text(
                best_tweet['text'],
                event_name,
                known_items=circle.items,
            ),
        )
        if await self._merge_text_items_into_circle(circle, text_items, event_name):
            if not circle.catalog_status or circle.catalog_status == "preview":
                circle.catalog_status = "confirmed"

        if circle.catalog_status == "confirmed" and not circle.items:
            circle.catalog_status = "no_extractable_items"

        return circle

    def _record_direct_catalog_analysis(
        self, post_url: Optional[str] = None, *, detected: bool = False,
    ) -> None:
        measurement = _DIRECT_CATALOG_MEASUREMENT.get()
        if measurement is None:
            return
        metrics, checked, detected_posts, requested_url = measurement
        key = self._extract_tweet_id_from_url(post_url or requested_url) or post_url or requested_url
        if detected:
            detected_posts.add(key)
            metrics["catalog_detected_count"] = len(detected_posts)
        else:
            checked.add(key)
            metrics["ai_checked_post_count"] = len(checked)
            metrics["ai_filter_call_count"] += 1

    async def process_circle_from_post_url(
        self,
        circle: Circle,
        post_url: str,
        event_name: str = "",
        use_text_detail: bool = False,
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
        manual: bool = True,
    ) -> bool:
        """memoなどに残っているX投稿URLを直接再処理する。"""
        metrics = dict.fromkeys(TWITTER_POST_COUNT_FIELDS, 0)
        self._last_direct_catalog_stats = metrics
        self._last_direct_post_outcome = None
        token = _DIRECT_CATALOG_MEASUREMENT.set((metrics, set(), set(), post_url))
        try:
            staged = deepcopy(circle)
            processed = await self._process_direct_catalog_post(
                staged, post_url, event_name, use_text_detail, run_id, trace, deadline, manual,
            )
            if processed:
                circle.__dict__.update(staged.__dict__)
            reported_outcome = {
                "fetch_failed": "transport_failure",
                "not_catalog": "no_catalog_found",
                "analysis_failed": "analysis_failed",
            }.get(self._last_direct_post_outcome)
            if reported_outcome is None:
                reported_outcome = (
                    "catalog_found" if metrics["catalog_detected_count"] and processed else "outcome_unavailable"
                )
            metrics["outcome"] = reported_outcome
            return processed
        except Exception:
            metrics["outcome"] = "analysis_failed" if metrics["ai_filter_call_count"] else "processing_error"
            raise
        finally:
            _DIRECT_CATALOG_MEASUREMENT.reset(token)

    async def _process_direct_catalog_post(
        self,
        circle: Circle,
        post_url: str,
        event_name: str = "",
        use_text_detail: bool = False,
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
        manual: bool = True,
    ) -> bool:
        if deadline is not None:
            deadline.require_time(stage="processor.direct_post")
        tweet_id = self._extract_tweet_id_from_url(post_url)
        if not tweet_id:
            logger.warning(f"Invalid post URL for direct reprocess: {post_url}")
            return False

        if catalog_post.enabled(self):
            return await catalog_post.process_direct_post(
                self, circle, tweet_id, post_url, event_name,
                deadline=deadline, run_id=run_id, trace=trace, manual=manual,
            )

        cached = self._post_reprocess_cache.get(tweet_id)
        if cached:
            self._apply_direct_post_cache(circle, cached, post_url)
            if deadline is not None:
                deadline.require_time(stage="processor.direct_post")
            return True

        tweet_detail = await _call_with_optional_deadline(
            self._fetch_tweet_detail,
            tweet_id,
            run_id=run_id,
            trace=trace,
            deadline=deadline,
            **({"use_public": manual} if supports_keyword(self._fetch_tweet_detail, "use_public") else {}),
        )
        if deadline is not None:
            deadline.require_time(stage="twitter.tweet_details")
        if not (tweet_detail.get("text") or tweet_detail.get("media_urls")):
            self._last_direct_post_outcome = "fetch_failed"
            return False
        updated = False

        if post_url and post_url not in (circle.memo or ""):
            memo_prefix = circle.memo + "\n" if circle.memo else ""
            circle.memo = memo_prefix + post_url

        media_urls = list(tweet_detail.get("media_urls", []))
        previous_item_images = list(circle.item_images)
        previous_item_image_paths = {
            img.path for img in previous_item_images if img.path
        }
        image_processed_any = False
        self._direct_post_text_processed = False
        if media_urls:
            circle.item_images = []

        for img_url in media_urls:
            image_kwargs: Dict[str, Any] = {}
            if (
                getattr(getattr(self, "config", None), "direct_post_text_fallback_only", False)
                and supports_keyword(self._download_and_process_image, "post_text")
            ):
                image_kwargs["post_text"] = tweet_detail.get("text", "")
            image_processed = await _call_with_optional_deadline(
                self._download_and_process_image,
                circle,
                img_url,
                run_id=run_id,
                trace=trace,
                deadline=deadline,
                **image_kwargs,
            )
            if deadline is not None:
                deadline.require_time(stage="image.analysis")
            if image_processed:
                image_processed_any = True
                updated = True
            if image_processed and circle.items:
                if not circle.catalog_status:
                    circle.catalog_status = "confirmed"
            if image_processed and not circle.items:
                logger.warning(f"No items detected from image for {circle.name}: {img_url}")
            elif not image_processed:
                logger.warning(f"Failed to download image for {circle.name}: {img_url}")
        if media_urls and not image_processed_any:
            circle.item_images = previous_item_images
        elif image_processed_any:
            if self._apply_default_item_image(
                circle,
                overwrite=False,
                replace_paths=previous_item_image_paths,
            ):
                updated = True

        tweet_text = tweet_detail.get("text", "")
        # URL指定では利用者が投稿を選択済み。画像から商品を取得できた場合は
        # 投稿の再分類・同じ商品の本文抽出を重ねず、本文だけの投稿に限り補完する。
        if (
            getattr(getattr(self, "config", None), "direct_post_text_fallback_only", False)
            and self._direct_post_text_processed
        ):
            use_text_detail = False
        detail_error = False
        if use_text_detail and tweet_text:
            loop = asyncio.get_event_loop()
            with trace_stage(run_id, "text.detail", trace):
                if deadline is not None:
                    deadline.require_time(stage="text.detail")
                detail_method = (
                    self.twitter_extractor.llm_client.analyze_catalog_tweet_detail
                )
                detail_kwargs: Dict[str, Any] = {}
                if deadline is not None and supports_keyword(detail_method, "timeout"):
                    detail_kwargs["timeout"] = deadline.require_time(stage="text.detail")
                if deadline is not None and supports_keyword(detail_method, "deadline"):
                    detail_kwargs["deadline"] = deadline
                self._record_direct_catalog_analysis()
                detail = await _run_in_executor_with_optional_deadline(
                    loop,
                    detail_method,
                    tweet_text,
                    event_name,
                    budget=deadline,
                    stage="text.detail",
                    **detail_kwargs,
                )
                if deadline is not None:
                    deadline.require_time(stage="text.detail")
            detail_error = bool(detail.get("error"))
            if not detail_error:
                if detail.get("classification") in {"confirmed", "preview"}:
                    self._record_direct_catalog_analysis(detected=True)
                previous_status = circle.catalog_status
                previous_existing_only = circle.existing_only_status
                previous_product_types = list(getattr(circle, "_product_types", []) or [])
                self._apply_catalog_detail(circle, detail)
                if (
                    circle.catalog_status != previous_status
                    or circle.existing_only_status != previous_existing_only
                    or list(getattr(circle, "_product_types", []) or []) != previous_product_types
                ):
                    updated = True

                if circle.catalog_status == "preview":
                    if not circle.items:
                        if deadline is not None:
                            deadline.require_time(stage="processor.direct_post")
                        self._cache_direct_post_result_with_deadline(
                            tweet_id,
                            circle,
                            deadline=deadline,
                        )
                        return True

            with trace_stage(run_id, "text.items", trace):
                if deadline is not None:
                    deadline.require_time(stage="text.items")
                items_method = (
                    self.twitter_extractor.llm_client.extract_catalog_items_from_text
                )
                items_kwargs: Dict[str, Any] = {"known_items": circle.items}
                if deadline is not None and supports_keyword(items_method, "timeout"):
                    items_kwargs["timeout"] = deadline.require_time(stage="text.items")
                if deadline is not None and supports_keyword(items_method, "deadline"):
                    items_kwargs["deadline"] = deadline
                self._record_direct_catalog_analysis()
                text_items = await _run_in_executor_with_optional_deadline(
                    loop,
                    items_method,
                    tweet_text,
                    event_name,
                    budget=deadline,
                    stage="text.items",
                    **items_kwargs,
                )
                if deadline is not None:
                    deadline.require_time(stage="text.items")
            if text_items:
                self._record_direct_catalog_analysis(detected=True)
            if await _call_with_optional_deadline(
                self._merge_text_items_into_circle,
                circle,
                text_items,
                event_name,
                run_id=run_id,
                trace=trace,
                deadline=deadline,
            ):
                if not circle.catalog_status or circle.catalog_status == "preview":
                    circle.catalog_status = "confirmed"
                updated = True
            if image_processed_any and self._apply_default_item_image(
                circle,
                overwrite=False,
                replace_paths=previous_item_image_paths,
            ):
                updated = True

        if detail_error and not image_processed_any:
            if deadline is not None:
                deadline.require_time(stage="text.detail")
            self._last_direct_post_outcome = "analysis_failed"
            return False

        if circle.items and (circle.item_images or updated):
            if circle.catalog_status == "preview":
                circle.catalog_status = "confirmed"
            if deadline is not None:
                deadline.require_time(stage="processor.direct_post")
            self._cache_direct_post_result_with_deadline(
                tweet_id,
                circle,
                deadline=deadline,
            )
            return True
        if use_text_detail and tweet_text and circle.catalog_status == "confirmed" and not detail_error:
            circle.catalog_status = "no_extractable_items"
            if deadline is not None:
                deadline.require_time(stage="processor.direct_post")
            self._cache_direct_post_result_with_deadline(
                tweet_id,
                circle,
                deadline=deadline,
            )
            return True
        if deadline is not None:
            deadline.require_time(stage="processor.direct_post")
        return updated or bool(circle.items)

    async def _fetch_tweet_detail(
        self,
        tweet_id: str,
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
        *,
        use_public: bool = True,
        include_replies: bool = False,
    ) -> Dict[str, Any]:
        """個別投稿は公開取得を優先し、不足時に既存の認証取得を試す。"""
        failure = None
        if use_public:
            try:
                with trace_stage(run_id, "twitter.public_post", trace):
                    detail = await _await_with_optional_deadline(
                        fetch_public_post(tweet_id, include_replies=include_replies),
                        deadline, stage="twitter.public_post",
                    )
                logger.info("X投稿 %s を公開取得しました (%s、自己返信%d件、引用%s)",
                            tweet_id, detail["source"], len(detail["self_replies"]),
                            "あり" if detail["quoted_post"] else "なし")
                if detail.get("related_lookup_error"):
                    logger.info("X投稿 %s の関連投稿取得は部分結果です (%s)",
                                tweet_id, detail["related_lookup_error"])
                return detail
            except PublicPostError as exc:
                failure = exc
                logger.info("X投稿 %s の公開取得に失敗したためtwscrapeへ切り替えます (%s)", tweet_id, exc)
        detail = await self._fetch_tweet_detail_with_twscrape(tweet_id, run_id, trace, deadline)
        if use_public:
            if failure and failure.incomplete:
                logger.info("X投稿 %s の全文はtwscrapeの応答から確認できませんでした", tweet_id)
                return {}
            logger.info("X投稿 %s のtwscrapeフォールバック結果は%sです", tweet_id, "取得成功" if detail else "取得不能")
        return detail

    async def _fetch_tweet_detail_with_twscrape(
        self,
        tweet_id: str,
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
    ) -> Dict[str, Any]:
        """twscrapeでツイート1件を取得し、本文とメディアURLを返す"""
        try:
            with trace_stage(run_id, "twitter.initialize", trace):
                if deadline is not None:
                    deadline.require_time(stage="twitter.initialize")
                await _await_with_optional_deadline(
                    self.twitter_extractor.initialize(),
                    deadline,
                    stage="twitter.initialize",
                )
                if deadline is not None:
                    deadline.require_time(stage="twitter.initialize")
            with trace_stage(run_id, "twitter.tweet_details", trace):
                if deadline is not None:
                    deadline.require_time(stage="twitter.tweet_details")
                api = self.twitter_extractor._get_next_api_instance()
                tweet = await _await_with_optional_deadline(
                    api.tweet_details(int(tweet_id)),
                    deadline,
                    stage="twitter.tweet_details",
                )
                if deadline is not None:
                    deadline.require_time(stage="twitter.tweet_details")
            if not tweet or str(tweet.id) != tweet_id:
                return {}

            media_urls: List[str] = []
            media = getattr(tweet, "media", None)
            photos = getattr(media, "photos", None) if media else None
            if photos:
                media_urls = [
                    photo.url
                    for photo in photos
                    if getattr(photo, "url", None)
                ]

            return {
                "text": (
                    getattr(tweet, "rawContent", None)
                    or getattr(tweet, "text", None)
                    or getattr(tweet, "content", None)
                    or ""
                ),
                "url": getattr(tweet, "url", None) or "",
                "media_urls": media_urls,
            }
        except ReprocessDeadlineExceeded:
            raise
        except Exception as e:
            logger.warning(f"ツイート {tweet_id} の取得に失敗: {e}")
        return {}

    async def _fetch_tweet_media(self, tweet_id: str) -> List[str]:
        """twscrape でツイート1件を取得し、メディアURLリストを返す"""
        tweet_detail = await self._fetch_tweet_detail_with_twscrape(tweet_id)
        if tweet_detail:
            return list(tweet_detail.get("media_urls", []))
        return []

    async def _download_and_process_images(
        self,
        circle: Circle,
        img_urls: List[str],
        failure_context: str = "tweet",
        deadline: Optional[ReprocessDeadline] = None,
    ) -> bool:
        if deadline is not None:
            deadline.require_time(stage="media.download")
        image_downloaded = False
        for img_url in img_urls:
            if await _call_with_optional_deadline(
                self._download_and_process_image,
                circle,
                img_url,
                deadline=deadline,
            ):
                image_downloaded = True
            else:
                logger.warning(
                    f"Failed to download image from {failure_context} for {circle.name}: {img_url}"
                )
            if deadline is not None:
                deadline.require_time(stage="image.analysis")
        return image_downloaded

    async def _download_and_process_image(
        self,
        circle: Circle,
        img_url: str,
        run_id: Optional[str] = None,
        trace: Any = None,
        deadline: Optional[ReprocessDeadline] = None,
        post_text: str = "",
    ) -> bool:
        """お品書き画像をダウンロード・分析・リサイズしてサークル情報を更新"""
        original_filename = img_url.split('/')[-1]
        filename = f"catalog_{original_filename}"

        with trace_stage(run_id, "media.download", trace):
            if deadline is not None:
                deadline.require_time(stage="media.download")
            image_path = await _await_with_optional_deadline(
                self.twitter_extractor.download_catalog_image(
                    img_url, self.output_path, filename
                ),
                deadline,
                stage="media.download",
            )
            if deadline is not None:
                deadline.require_time(stage="media.download")

        if not image_path or not Path(image_path).exists():
            if deadline is not None:
                deadline.require_time(stage="media.download")
            return False

        image_name = Path(image_path).name
        loop = asyncio.get_event_loop()

        # お品書き画像からアイテム情報を抽出（リサイズ前）
        detected_items = []
        if self.config.skip_catalog_image_analysis:
            if deadline is not None:
                deadline.require_time(stage="image.analysis")
            logger.info(
                f"Skipped catalog image analysis for {circle.name}: {Path(image_path).name}"
            )
        else:
            with trace_stage(run_id, "image.analysis", trace):
                if deadline is not None:
                    deadline.require_time(stage="image.analysis")
                catalog_analyzer = self._ensure_catalog_analyzer()
                analysis_kwargs: Dict[str, Any] = {}
                if post_text and supports_keyword(catalog_analyzer.analyze_catalog_result, "post_text"):
                    analysis_kwargs["post_text"] = post_text
                if supports_keyword(catalog_analyzer.analyze_catalog_result, "verification_mode"):
                    analysis_kwargs["verification_mode"] = getattr(
                        self.config, "catalog_verification_mode", "full",
                    )
                self._record_direct_catalog_analysis()
                analysis = await _run_in_executor_with_optional_deadline(
                    loop,
                    lambda: _call_with_optional_deadline(
                        catalog_analyzer.analyze_catalog_result,
                        Path(image_path),
                        run_id=run_id,
                        trace=trace,
                        deadline=deadline,
                        **analysis_kwargs,
                    ),
                    budget=deadline,
                    stage="image.analysis",
                )
                if deadline is not None:
                    deadline.require_time(stage="image.analysis")
            classification = analysis.get("is_catalog_image")
            if classification is False:
                Path(image_path).unlink(missing_ok=True)
                logger.info(
                    f"Rejected explicit non-catalog Twitter image for {circle.name}: {image_name}"
                )
                return False
            if classification is not True:
                raise RuntimeError("catalog image classification unresolved")
            self._record_direct_catalog_analysis(detected=True)
            detected_items = list(analysis.get("items") or [])
            if detected_items and getattr(self.config, "direct_post_text_fallback_only", False):
                self._direct_post_text_processed = True
                circle.catalog_status = "confirmed"
                if isinstance(analysis.get("is_existing_only"), bool):
                    circle.existing_only_status = "既刊のみ" if analysis["is_existing_only"] else None

        if deadline is not None:
            deadline.require_time(stage="image.analysis")

        # itemsリストに設定（name, type, price を含む）
        if detected_items:
            for item in detected_items:
                if isinstance(item, dict) and not item.get("image"):
                    item["image"] = image_name
            circle.items = self._merge_catalog_items(circle.items, detected_items)
            names = [i.get('name') or i.get('type', '?') for i in detected_items]
            logger.info(f"Detected {len(detected_items)} items for {circle.name}: {', '.join(names)}")

            # 画像解析結果からジャンルを推定（テキスト分析より信頼度が高い）
            image_genre = self._infer_genre_from_items(detected_items)
            if image_genre:
                circle._detected_genre = image_genre
                logger.info(f"画像解析からジャンル推定: {circle.name} -> {image_genre}")

        # アイテム画像として設定
        image_key = (image_name, 'twitter')
        existing_images = {
            (img.path, img.source)
            for img in circle.item_images
        }
        if image_key not in existing_images:
            circle.item_images.append(ItemImage(path=image_name, source='twitter'))
        if deadline is not None:
            deadline.require_time(stage="image.analysis")
        logger.info(f"Downloaded and processed catalog image for {circle.name}: {Path(image_path).name}")
        return True

    @staticmethod
    def _infer_genre_from_items(items: List[Dict[str, Any]]) -> Optional[str]:
        """
        画像解析で得たアイテム情報からサークルのジャンルを推定する。
        優先順: 漫画 > イラスト > 小説 > 雑誌(合同誌含む) > 音楽 > グッズ > その他
        「新刊(漫画)+グッズ」のような複合の場合、本業を優先。
        """
        types = {item.get('type', '') for item in items if item.get('type')}
        if not types:
            return None

        if '新刊(漫画)' in types:
            return '漫画'

        if '新刊(イラスト)' in types:
            return 'イラスト'

        if '小説' in types:
            return '小説'

        # 合同誌・雑誌はどちらも「雑誌」として扱う
        if '合同誌' in types or '雑誌' in types:
            return '雑誌'

        if '音楽' in types:
            return '音楽'

        if 'グッズ' in types:
            return 'グッズ'

        if 'その他' in types:
            return 'その他'

        return None

    def _parse_event_date(self, date_input) -> Optional[datetime]:
        """
        イベント日付文字列またはdatetimeオブジェクトを処理

        Args:
            date_input: 日付文字列またはdatetimeオブジェクト

        Returns:
            datetime オブジェクト
        """
        # date_inputがNoneの場合
        if not date_input:
            logger.warning("Event date is None or empty, using current date")
            return datetime.now()

        # すでにdatetimeオブジェクトの場合はそのまま返す
        if isinstance(date_input, datetime):
            return date_input

        # 文字列に変換
        date_str = str(date_input)

        # 複数の日付フォーマットを試す
        formats = [
            "%Y-%m-%d",
            "%Y/%m/%d",
            "%Y年%m月%d日",
            "%Y.%m.%d"
        ]

        for fmt in formats:
            try:
                return datetime.strptime(date_str, fmt)
            except (ValueError, TypeError):
                continue

        # 日付部分のみ抽出を試みる
        date_match = re.search(r'(\d{4})[-/年.](\d{1,2})[-/月.](\d{1,2})', date_str)
        if date_match:
            year, month, day = map(int, date_match.groups())
            return datetime(year, month, day)

        return None

    def _sanitize_filename(self, name: str) -> str:
        """ファイル名に使用できない文字を置換"""
        # Windowsで使用できない文字を置換
        name = re.sub(r'[<>:"|?*\\]', '_', name)
        # スラッシュをアンダースコアに置換
        name = name.replace('/', '_')
        # 連続するスペースを一つに
        name = re.sub(r'\s+', ' ', name)
        # 先頭と末尾のスペースを削除
        return name.strip()

    def _print_summary(self, circles: List[Circle]):
        """処理結果のサマリーを表示"""
        total = len(circles)
        with_items = len([c for c in circles if c.items])
        with_images = len([c for c in circles if c.item_images])
        absent = len([c for c in circles if c.memo and '欠席' in c.memo])

        logger.info("\n=== Twitter Processing Summary ===")
        logger.info(f"Total circles: {total}")
        logger.info(f"Circles with items: {with_items}")
        logger.info(f"Circles with catalog images: {with_images}")
        logger.info(f"Absent/Consignment: {absent}")
        logger.info(f"Output directory: {self.config.output_dir}")
        logger.info("=================================\n")
