"""
Twitter お品書き抽出モジュール
twscrapeを使用してサークルのTwitterからお品書き情報を抽出する
"""

# SQLite問題を解決するためのモンキーパッチ
# WSL環境でSQLiteの古いバージョンが原因でtwscrapeが動作しない問題を回避
import sys
try:
    import pysqlite3
    sys.modules['sqlite3'] = pysqlite3
except ImportError:
    pass

import asyncio
import hashlib
import re
from datetime import datetime, timezone
from typing import List, Dict, Optional, Any, Union, Tuple
from pathlib import Path
import os
import json
from dotenv import load_dotenv

from twscrape import API, gather
try:
    from twscrape.accounts_pool import NoAccountError
except ImportError:
    NoAccountError = None
from twscrape.models import Tweet
import httpx
from twscrape.utils import to_old_rep, get_typed_object
from collections import defaultdict
from typing import Generator
import twscrape.models
import twscrape.api

# --- Monkey Patch for twscrape to handle missing user info ---
def robust_parse_tweets(rep: httpx.Response, limit: int = -1) -> Generator[Tweet, None, None]:
    """
    修正版parse_tweets関数 - ユーザー情報欠落エラーを修正
    
    Twitter APIレスポンスの形式変更により、to_old_rep()がユーザー情報を
    正しく抽出できないケースがある。このパッチではツイートJSONから直接
    ユーザー情報を抽出し、obj["users"]に補完してからパースを行う。
    """
    res = rep if isinstance(rep, dict) else rep.json()
    obj = to_old_rep(res)
    
    def _extract_and_add_user(tweet_raw: dict, users_dict: dict) -> None:
        """ツイートのJSONからユーザー情報を抽出してusers_dictに追加"""
        # ユーザー情報の抽出パス（複数の形式に対応）
        user_paths = [
            ("core", "user_results", "result"),
            ("tweet", "core", "user_results", "result"),
        ]
        
        for path in user_paths:
            user_data = tweet_raw
            try:
                for key in path:
                    user_data = user_data[key]
                
                # ユーザーデータが存在し、rest_idがある場合
                if isinstance(user_data, dict) and "rest_id" in user_data:
                    user_id_str = str(user_data["rest_id"])
                    
                    # 既にusers_dictに存在する場合はスキップ
                    if user_id_str in users_dict:
                        continue
                    
                    # legacyデータがある場合は古い形式に変換して追加
                    if "legacy" in user_data:
                        users_dict[user_id_str] = {
                            **user_data,
                            **user_data["legacy"],
                            "id_str": user_id_str,
                            "id": int(user_id_str),
                            "legacy": None,
                        }
            except (KeyError, TypeError):
                continue
    
    ids = set()
    for x in obj["tweets"].values():
        try:
            # パース前にユーザー情報を補完（KeyError対策）
            user_id_str = x.get("user_id_str")
            if user_id_str and user_id_str not in obj["users"]:
                # 元のレスポンスからユーザー情報を探索して追加
                # Tweetオブジェクトからユーザー情報を抽出
                typed_objects = get_typed_object(res, defaultdict(list))
                
                for tweet_raw in typed_objects.get("Tweet", []):
                    _extract_and_add_user(tweet_raw, obj["users"])
                
                # TweetWithVisibilityResultsからも抽出
                for tweet_wrapper in typed_objects.get("TweetWithVisibilityResults", []):
                    if "tweet" in tweet_wrapper:
                        _extract_and_add_user(tweet_wrapper["tweet"], obj["users"])
            
            tmp = Tweet.parse(x, obj)
            if tmp.id not in ids:
                ids.add(tmp.id)
                yield tmp
                if limit != -1 and len(ids) >= limit:
                    break
        except Exception:
            # パース失敗したツイートはスキップ（ログは呼び出し元で抑制済み）
            continue

# Apply monkey patch
twscrape.models.parse_tweets = robust_parse_tweets
twscrape.api.parse_tweets = robust_parse_tweets

# twscrape 0.19.1以降が現行X向けのXClientTxId生成を実装しているため、
# 旧シグネチャ前提のローカルパッチは適用しない。
from ..utils.logger import setup_logger
from ..utils.llm_client import LLMClient
from ..utils.downloader import Downloader
from ..utils.llm_attempts import DEFAULT_TEXT_PRIMARY_MODEL
from .twitter_search_window import build_twitter_search_window
from .cookie_loader import (
    COOKIE_MAX_BYTES,
    CookieFileValidationError,
    _parse_netscape_cookie_content,
    validate_cookie_file_path,
)


# .envファイルを読み込み
load_dotenv()

logger = setup_logger(__name__)


_X_COOKIE_DOMAINS = ("x.com", "twitter.com")


def _is_x_cookie_domain(domain: Any) -> bool:
    """CookieのdomainがX/Twitter向けかを判定する。"""

    normalized = str(domain or "").strip().lower().lstrip(".").rstrip(".")
    return any(
        normalized == base or normalized.endswith(f".{base}")
        for base in _X_COOKIE_DOMAINS
    )


def _extract_x_cookie_pair(
    cookie_jar: Any,
) -> Tuple[Optional[str], Optional[str], bool, bool]:
    """Cookie jarからX用tokenだけを抽出する。

    戻り値は ``(auth_token, ct0, x_domain_seen, x_token_name_seen)``。
    サイト固有Cookieに同名の属性があっても、X/Twitter domainでなければ
    X認証情報として扱わない。
    """

    auth_token: Optional[str] = None
    ct0: Optional[str] = None
    x_domain_seen = False
    x_token_name_seen = False

    for cookie in cookie_jar or ():
        if not _is_x_cookie_domain(getattr(cookie, "domain", "")):
            continue
        x_domain_seen = True
        name = str(getattr(cookie, "name", "") or "")
        value = getattr(cookie, "value", None)
        value = str(value).strip() if value is not None else ""
        if name == "auth_token":
            x_token_name_seen = True
            if value and not auth_token:
                auth_token = value
        elif name == "ct0":
            x_token_name_seen = True
            if value and not ct0:
                ct0 = value

    return auth_token, ct0, x_domain_seen, x_token_name_seen


def _read_cookie_jar_without_logging(path: Path) -> Any:
    """検証済みCookieを読み込む（秘匿値・pathをログへ出さない）。"""

    try:
        with path.open("rb") as handle:
            raw_content = handle.read(COOKIE_MAX_BYTES + 1)
        return _parse_netscape_cookie_content(raw_content)
    except CookieFileValidationError:
        raise
    except (OSError, ValueError, RuntimeError) as exc:
        raise CookieFileValidationError("unreadable") from exc


TWITTER_POST_COUNT_FIELDS = (
    "raw_timeline_post_count",
    "in_period_post_count",
    "original_post_count",
    "keyword_candidate_count",
    "ai_checked_post_count",
    "ai_filter_call_count",
    "catalog_detected_count",
)

COMPLETED_FETCH_OUTCOMES = frozenset({
    "catalog_found", "absence_found", "no_catalog_found", "empty_period",
    "no_original_posts", "already_checked", "no_keyword_candidates",
})


def _is_rate_limit_error(exception: Exception) -> bool:
    return (
        getattr(exception, "status_code", None) == 429
        or getattr(getattr(exception, "response", None), "status_code", None) == 429
        or type(exception).__name__ == "RateLimitError"
    )


class CatalogTweetResult(list):
    """Catalog tweet list with per-call checked tweet IDs."""

    def __init__(
        self,
        *args,
        checked_tweet_ids: Optional[List[int]] = None,
        fetch_stats: Optional[Dict[str, Any]] = None,
    ):
        super().__init__(*args)
        self.checked_tweet_ids = checked_tweet_ids or []
        self.fetch_stats = fetch_stats if fetch_stats is not None else {}
        self.stats = self.fetch_stats


class TwitterExtractor:
    """Twitter からお品書き情報を抽出するクラス"""
    
    def __init__(
        self,
        model=DEFAULT_TEXT_PRIMARY_MODEL,
        additional_prompt: str = "",
        event_date: str = None,
        cli_providers: Optional[List[str]] = None,
        cli_model_map: Optional[Dict[str, str]] = None,
        cli_effort_map: Optional[Dict[str, str]] = None,
        cli_timeout: int = 900,
        reasoning_effort: Optional[str] = None,
        api_reasoning_effort_map: Optional[Dict[str, str]] = None,
        attempts: Optional[List[Dict[str, Any]]] = None,
        cookie_file: Optional[Union[str, Path]] = None,
        project_root: Optional[Union[str, Path]] = None,
    ):
        """初期化

        Args:
            model: 使用するLLMモデル（文字列またはリスト）
            additional_prompt: おしながき判定用の追加プロンプト
            event_date: イベント開催日（YYYY-MM-DD形式）
        """
        self.model = model
        self.additional_prompt = additional_prompt
        self.event_date = event_date
        self.cookie_file = (
            str(cookie_file).strip()
            if cookie_file is not None and str(cookie_file).strip()
            else None
        )
        self.project_root = self._resolve_project_root(project_root)
        self._cookie_routing_reason: Optional[str] = None
        # event_dateから日付文字列を自動生成し、LLM用プロンプトに付加
        from .date_utils import format_event_date_jp
        date_jp = format_event_date_jp(event_date) if event_date else None
        if date_jp and additional_prompt:
            self.effective_additional_prompt = f"{date_jp}\n{additional_prompt}"
        elif date_jp:
            self.effective_additional_prompt = date_jp
        else:
            self.effective_additional_prompt = additional_prompt

        # 複数モデル対応のLLMクライアントを初期化
        try:
            self.llm_client = LLMClient(
                model=model,
                cli_providers=cli_providers,
                cli_model_map=cli_model_map,
                cli_effort_map=cli_effort_map,
                cli_timeout=cli_timeout,
                cli_cwd=str(Path(__file__).resolve().parents[2]),
                reasoning_effort=reasoning_effort,
                api_reasoning_effort_map=api_reasoning_effort_map,
                attempts=attempts,
            )
            self.use_gemini = False  # 互換性のためのフラグ（非推奨）
        except Exception as e:
            logger.error(f"LLMクライアントの初期化に失敗: {e}")
            raise

        self.downloader = Downloader()
        # 共通判断クライアントによる候補ゲート。未設定・無効・導入不可の場合は None（従来のキーワード判定）。
        try:
            from .catalog_decision_client import create_catalog_post_gate
            self.decision_gate = create_catalog_post_gate(self.project_root)
        except Exception as exc:  # 補助機能の初期化失敗でクロール自体を止めない。
            logger.warning("投稿の判定ゲートを初期化できません: %s", type(exc).__name__)
            self.decision_gate = None
        self._initialized = False
        self.all_accounts = []  # 全アカウント情報を保持
        self.current_account_index = 0  # 現在使用しているアカウントのインデックス
        self.api_instances = []  # 各アカウント用のAPIインスタンス
        self._twscrape_unavailable_reason: Optional[str] = None
        self._last_fetch_stats: Dict[str, Any] = {}

        # お品書き関連キーワード（固定）
        self.catalog_keywords = [
            'お品書き', 'おしながき', '品書き',
            '頒布', '新刊', '既刊', 'スペース',
            'サークル', 'イベント', '参加',
            'ブース', '委託', '通販'
        ]

        # 不参加・委託キーワード
        self.absence_keywords = [
            '不参加', '欠席', '委託',
            '別スペース', '友人スペース',
            '合同', '合体'
        ]

        # 動的キーワード（イベント固有）
        self.dynamic_keywords = []
        self._dynamic_keyword_cache: Dict[str, List[str]] = {}

        # additional_promptからイベント固有キーワードを抽出
        if additional_prompt:
            logger.info("イベント固有のキーワードを抽出中...")
            try:
                self.dynamic_keywords = self.llm_client.extract_event_keywords(additional_prompt)
                if self.dynamic_keywords:
                    logger.info(f"動的キーワードを追加: {self.dynamic_keywords}")
                else:
                    logger.info("動的キーワードは抽出されませんでした")
                self._dynamic_keyword_cache[additional_prompt] = list(
                    self.dynamic_keywords or []
                )
            except Exception as e:
                logger.warning(f"動的キーワードの抽出に失敗: {e}")
                self._dynamic_keyword_cache[additional_prompt] = []

    def set_additional_prompt(
        self, additional_prompt: str = "", event_date: Optional[str] = None
    ) -> str:
        """source切替時に実効promptと動的キーワードを同期する。

        timelineのLLM呼出しは ``effective_additional_prompt`` を使う一方、
        候補tweetの事前絞り込みは ``dynamic_keywords`` を使うため、
        processor側だけを更新するとsource別設定が片方にしか反映されない。
        同一promptの再切替はキャッシュし、外部APIを追加で呼ばない。
        """

        prompt = str(additional_prompt or "")
        if event_date is not None:
            self.event_date = event_date
        current_event_date = getattr(self, "event_date", None)
        self.additional_prompt = prompt

        from .date_utils import format_event_date_jp

        date_jp = format_event_date_jp(current_event_date) if current_event_date else None
        if date_jp and prompt:
            self.effective_additional_prompt = f"{date_jp}\n{prompt}"
        elif date_jp:
            self.effective_additional_prompt = date_jp
        else:
            self.effective_additional_prompt = prompt

        cache = getattr(self, "_dynamic_keyword_cache", None)
        if not isinstance(cache, dict):
            cache = {}
            self._dynamic_keyword_cache = cache
        if prompt in cache:
            self.dynamic_keywords = list(cache[prompt])
            return self.effective_additional_prompt

        keywords: List[str] = []
        if prompt:
            try:
                extracted = self.llm_client.extract_event_keywords(prompt)
                if isinstance(extracted, list):
                    keywords = [str(item).strip() for item in extracted if str(item).strip()]
            except Exception as exc:  # noqa: BLE001 - keyword hint is best effort
                logger.warning(f"動的キーワードの抽出に失敗: {exc}")
        self.dynamic_keywords = list(dict.fromkeys(keywords))
        cache[prompt] = list(self.dynamic_keywords)
        return self.effective_additional_prompt

    @staticmethod
    def _resolve_project_root(project_root: Optional[Union[str, Path]]) -> Path:
        """Cookie自動検出に使うプロジェクトrootを確定する。"""

        if project_root is None or not str(project_root).strip():
            return Path(__file__).resolve().parents[2]
        try:
            return Path(project_root).expanduser().resolve()
        except (OSError, RuntimeError, TypeError, ValueError):
            # 呼び出し側のpath検証はcookie_fileに対して別途行う。
            # rootの変換だけで認証を無言無効化しないよう、既定rootへ戻す。
            return Path(__file__).resolve().parents[2]
    
    async def initialize(self):
        """Twitter API の初期化（Cookie認証）"""
        if self._initialized:
            return
        
        # すべてのCookie情報を取得
        self.all_accounts = self._get_all_cookies_from_files()
        
        if not self.all_accounts:
            logger.error("利用可能なTwitterアカウントがありません")
            self._show_cookie_setup_help()
            raise ValueError("利用可能なTwitterアカウントがありません")
        
        logger.info(f"合計 {len(self.all_accounts)} 個のTwitterアカウントを検出")
        
        # 各アカウント用のAPIインスタンスを作成
        for i, cookies in enumerate(self.all_accounts):
            api = self._create_api_instance()
            account_username = self._account_username(cookies)
            # twscrapeアカウントを追加
            await api.pool.add_account(
                username=account_username,
                password="dummy_password",
                email=f"event-autopin-{i+1}@example.invalid",
                email_password="dummy_email_password",
                cookies=cookies
            )

            # 共有accounts.db上の既存アカウントを再ログイン対象にしない。
            # 古いtwscrape互換実装には引数なしlogin_allしかないため、
            # その場合だけ後方互換fallbackを使う。
            try:
                await api.pool.login_all(usernames=[account_username])
            except TypeError:
                await api.pool.login_all()
            self.api_instances.append(api)
            logger.info(f"Twitter API instance {i+1} initialized successfully")
        
        self._initialized = True
        logger.info(f"すべてのTwitter APIインスタンスの初期化が完了")
    
    @staticmethod
    def _account_username(cookies: str) -> str:
        """Cookie値から既存アカウントと衝突しにくい追加用名を作る。

        生Cookieやファイル名をDBのusername・ログへ入れない。Cookieが同じ場合は
        同じ名前になるため、同一認証情報を実行のたびに無制限に増やさない。
        """

        digest = hashlib.sha256(cookies.encode("utf-8")).hexdigest()[:24]
        return f"event_autopin_{digest}"

    def _load_x_cookie_file(
        self,
        path: Path,
    ) -> Tuple[Optional[str], Optional[str], bool, bool]:
        """検証済みNetscapeファイルからX認証情報を読み込む。"""

        cookie_jar = _read_cookie_jar_without_logging(path)
        return _extract_x_cookie_pair(cookie_jar)

    def _discover_x_cookies(self) -> List[str]:
        """project_root/cookiesからX用Cookieを自動検出する。"""

        project_root = self._resolve_project_root(
            getattr(self, "project_root", None)
        )
        cookies_dir = project_root / "cookies"
        try:
            if not cookies_dir.is_dir():
                logger.warning(
                    "X用Cookieの自動検出先が見つかりません。"
                    "プロジェクトroot/cookiesを確認してください"
                )
                return []
            cookie_files = sorted(cookies_dir.glob("*.txt"))
        except OSError:
            logger.warning("X用Cookieの自動検出先を確認できません")
            return []

        all_cookies: List[str] = []
        for cookie_path in cookie_files:
            try:
                validated_path = validate_cookie_file_path(
                    str(cookie_path), project_root
                )
                auth_token, ct0, x_domain_seen, x_token_name_seen = (
                    self._load_x_cookie_file(validated_path)
                )
            except CookieFileValidationError:
                logger.warning("X用Cookie候補の検証に失敗したためスキップしました")
                continue

            if auth_token and ct0:
                all_cookies.append(
                    f"auth_token={auth_token}; ct0={ct0}"
                )
            elif x_domain_seen and x_token_name_seen:
                logger.warning(
                    "自動検出したX用Cookieのauth_tokenまたはct0が不足しています"
                )

        if all_cookies:
            logger.info(
                f"プロジェクトroot/cookiesからX用Cookieを"
                f"{len(all_cookies)}件自動検出しました"
            )
        else:
            logger.warning(
                "プロジェクトroot/cookiesに利用可能なX用Cookieがありません"
            )
        return all_cookies

    def _get_all_cookies_from_files(self) -> List[str]:
        """明示Cookieまたはproject_root/cookiesからX認証Cookieを取得する。"""

        self._cookie_routing_reason = None
        cookie_file = getattr(self, "cookie_file", None)
        if cookie_file:
            # 明示指定の失敗は自動検出へfallbackしない。選択内容と無関係な
            # credentialを使わず、validatorの日本語エラーだけを呼び出し元へ返す。
            try:
                project_root = self._resolve_project_root(
                    getattr(self, "project_root", None)
                )
                validated_path = validate_cookie_file_path(
                    str(cookie_file), project_root
                )
                auth_token, ct0, x_domain_seen, x_token_name_seen = (
                    self._load_x_cookie_file(validated_path)
                )
            except CookieFileValidationError:
                logger.error("選択されたCookieファイルを検証できませんでした")
                raise

            if auth_token and ct0:
                self._cookie_routing_reason = (
                    "選択されたCookieファイルからX用認証Cookieを使用します"
                )
                logger.info(self._cookie_routing_reason)
                return [f"auth_token={auth_token}; ct0={ct0}"]

            if x_domain_seen and x_token_name_seen:
                self._cookie_routing_reason = (
                    "選択されたX用Cookieのauth_tokenまたはct0が不足しています"
                )
                logger.error(self._cookie_routing_reason)
                raise ValueError(self._cookie_routing_reason)

            self._cookie_routing_reason = (
                "選択されたCookieにX用認証情報がないため、"
                "プロジェクトroot/cookiesからX用Cookieを自動検出します"
            )
            logger.warning(self._cookie_routing_reason)

        else:
            self._cookie_routing_reason = (
                "Cookie未指定のため、プロジェクトroot/cookiesから"
                "X用Cookieを自動検出します"
            )
            logger.info(self._cookie_routing_reason)

        return self._discover_x_cookies()

    def _create_api_instance(self) -> API:
        """共有project poolを使い、全アカウントロック時は長時間待たないAPIを作る。"""
        accounts_db = Path(__file__).resolve().parents[2] / "accounts.db"
        try:
            return API(str(accounts_db), raise_when_no_account=True)
        except TypeError:
            return API(str(accounts_db))

    def _is_no_account_error(self, exc: Exception) -> bool:
        if NoAccountError is not None and isinstance(exc, NoAccountError):
            return True
        error_msg = str(exc)
        return (
            "No account available" in error_msg
            or "Could not find any active account" in error_msg
        )

    def _is_twscrape_unknown_error(self, exc: Exception) -> bool:
        error_msg = str(exc)
        return (
            isinstance(exc, IndexError)
            or "list index out of range" in error_msg
            or "Unknown error. Account timeouted" in error_msg
        )

    def _mark_twscrape_unavailable(self, reason: str) -> None:
        if not self._twscrape_unavailable_reason:
            self._twscrape_unavailable_reason = reason
            logger.warning(f"twscrapeを一時停止します: {reason}")
    
    def _get_next_api_instance(self) -> API:
        """次のAPIインスタンスを取得（ラウンドロビン方式）"""
        if not self.api_instances:
            raise ValueError("APIインスタンスが初期化されていません")
        
        api = self.api_instances[self.current_account_index]
        self.current_account_index = (self.current_account_index + 1) % len(self.api_instances)
        return api
    
    def _show_cookie_setup_help(self):
        """Cookie設定方法のヘルプを表示"""
        logger.info("\n=== Twitter Cookie設定方法 ===")
        logger.info("1. Twitterにログイン")
        logger.info("2. 開発者ツール → Application → Cookies → twitter.com")
        logger.info("3. auth_token と ct0 の値をコピー")
        logger.info("4. .envファイルに設定:")
        logger.info('   TWITTER_AUTH_TOKEN=auth_tokenの値')
        logger.info('   TWITTER_CT0=ct0の値')
    
    async def extract_catalog_tweets(
        self,
        username: str,
        event_date: datetime,
        days_before: int = 30,
        days_after: int = 7,
        event_name: str = None,
        skip_tweet_ids: List[int] = None,
        *,
        use_decision_gate: bool = False,
        image_candidates: bool = False,
    ) -> List[Dict[str, Any]]:
        """
        指定ユーザーのタイムラインからお品書きツイートを抽出

        Args:
            username: Twitter ユーザー名
            event_date: イベント開催日
            days_before: イベント前何日分のツイートを取得するか
            days_after: イベント後何日分のツイートを取得するか
            event_name: イベント名
            skip_tweet_ids: スキップするツイートIDのリスト（再処理時に既チェック済みをスキップ）
            use_decision_gate: 共通判断クライアントの分類で本文判定へ渡す候補を決める
            image_candidates: 本文判定が拾わなかった画像付き投稿を `candidate_source=image_retained` で
                最大 image_only_limit 件、既存の画像解析用に末尾へ保持する（use_decision_gate が前提）

        Returns:
            お品書きツイートのリスト
        """
        stats: Dict[str, Any] = {
            **dict.fromkeys(TWITTER_POST_COUNT_FIELDS, 0),
            "outcome": "not_started",
            "reason": None,
            "user_lookup_success_count": 0,
            "tweet_fetch_success_count": 0,
            "catalog_tweet_count": 0,
            "failure_stage": None,
            "failure_queue": None,
            "failure_code": None,
            "exception_type": None,
            "failed_request_dispatched": None,
            "response_status_code": None,
            "partial_tweet_count": 0,
        }
        self._last_fetch_stats = stats
        self._last_checked_tweet_ids = []
        catalog_tweets = CatalogTweetResult(fetch_stats=stats)
        window = build_twitter_search_window(event_date, days_before, days_after)
        stats["search_window"] = window.as_metadata()
        if window.is_future():
            stats.update(outcome="future_period", reason="検索対象の日付はすべて未来です")
            logger.warning("Xの取得をスキップ: %s", stats["search_window"])
            return catalog_tweets
        try:
            await self.initialize()
        except Exception:
            stats.update(outcome="transport_unresolved", reason="Xの取得環境を初期化できません", failure_stage="initialize")
            raise

        if self._twscrape_unavailable_reason:
            logger.warning(
                f"twscrape停止中のため@{username}をスキップ: "
                f"{self._twscrape_unavailable_reason}"
            )
            stats.update(
                outcome="short_circuited",
                reason="twscrape unavailable",
            )
            return catalog_tweets
        
        # 複数回試行（アカウントローテーション）
        max_retries = min(3, len(self.api_instances))  # 最大3回またはアカウント数のいずれか小さい方
        last_exception = None
        user = None
        tweets = None

        if max_retries == 0:
            stats.update(outcome="transport_unresolved", reason="no API instances available")
            return catalog_tweets
        
        for retry in range(max_retries):
            stage = "user_lookup"
            tweet_count = 0
            try:
                # 次のAPIインスタンスを取得
                api = self._get_next_api_instance()
                logger.info(f"アカウント {self.current_account_index + 1}/{len(self.api_instances)} を使用中")
                
                # ユーザー名からユーザー情報を取得
                user = await api.user_by_login(username)
                if not user:
                    logger.error(f"User @{username} not found")
                    if retry < max_retries - 1:
                        continue
                    stats.update(
                        outcome="user_lookup_unresolved",
                        reason="user lookup returned no user",
                    )
                    return catalog_tweets

                stats["user_lookup_success_count"] = 1
                # 既存の lookup 応答を再利用し、人気指標のための追加通信は行わない。
                count = getattr(user, "followersCount", None)
                if isinstance(count, int) and not isinstance(count, bool) and count >= 0:
                    stats["follower_count"] = count
                    stats["follower_observed_at"] = datetime.now(timezone.utc).isoformat()
                    stats["follower_source"] = "twscrape_user_by_login"
                
                logger.info(f"Found user @{username} (ID: {user.id})")
                
                # ユーザーのツイートを取得
                tweets = []
                stage = "timeline_fetch"
                try:
                    # user_tweets APIを使用（Search APIは不要）
                    logger.info(f"Using user_tweets API for @{username}")
                    logger.info(
                        "X投稿の対象期間 UTC %s 以上、%s 未満",
                        window.start.isoformat(), window.end_exclusive.isoformat(),
                    )
                    
                    # 期間内のツイートのみ取得するために、limit を調整
                    # イベント前後の期間（デフォルト37日間）なら200件程度で十分
                    # 1日平均5ツイートとしても185件でカバー可能
                    limit = min(200, (days_before + days_after + 1) * 10)
                    
                    found_period_tweet = False  # 期間内のツイートを見つけたかどうか
                    consecutive_old = 0
                    
                    async for tweet in api.user_tweets(user.id, limit=limit):
                        tweet_count += 1
                        stats["raw_timeline_post_count"] += 1
                        # 期間内のツイートのみ保存
                        if window.contains(tweet.date):
                            tweets.append(tweet)
                            stats["in_period_post_count"] += 1
                            found_period_tweet = True
                        # タイムラインは固定ポストやRTの塊で日付順が崩れる。古い投稿を1件見ただけで
                        # 打ち切ると後ろの本物のお品書きを取り逃すため、連続して古い場合だけ終了する。
                        elif tweet.date < window.start and found_period_tweet:
                            consecutive_old += 1
                            if consecutive_old >= 8:
                                logger.info(f"Reached tweets before target period at tweet #{tweet_count}, stopping")
                                break
                            continue
                        if tweet.date >= window.start:
                            consecutive_old = 0
                        # まだ期間内のツイートを見つけていない場合は継続
                    
                    logger.info(f"Fetched {tweet_count} tweets total, {len(tweets)} within target period")

                    # twscrape 0.20.1 can translate an unavailable GraphQL
                    # response into a generator that simply yields nothing.
                    # Do not mistake that transport ambiguity for a confirmed
                    # empty timeline/no-catalog result.
                    if tweet_count == 0:
                        stats.update(
                            outcome="timeline_unresolved",
                            reason="user_tweets yielded no parsed tweets",
                        )
                        if retry < max_retries - 1:
                            logger.warning(
                                f"@{username} のタイムライン取得結果が0件のため別アカウントで再試行します"
                            )
                            continue
                        return catalog_tweets
                    
                    # 成功したらループを抜ける
                    stats.update(
                        tweet_fetch_success_count=1, reason=None, failure_stage=None,
                        failure_code=None, response_status_code=None,
                    )
                    break
                    
                except Exception as e:
                    if self._is_no_account_error(e):
                        self._record_queue_unavailable(
                            stats,
                            exception=e,
                            stage="timeline_fetch",
                            queue="UserTweets",
                            partial_tweet_count=tweet_count,
                        )
                        return catalog_tweets
                    if self._is_twscrape_unknown_error(e):
                        logger.warning(
                            f"twscrapeエラー: @{username} のツイート取得に失敗 "
                            f"({retry + 1}/{max_retries}): {type(e).__name__}: {e}"
                        )
                        last_exception = e
                        if retry < max_retries - 1:
                            continue
                        self._mark_twscrape_unavailable(f"{type(e).__name__}: {e}")
                        stats.update(outcome="timeline_unresolved", reason="timeline request failed")
                        return catalog_tweets
                    else:
                        raise
                        
            except Exception as e:
                last_exception = e
                if _is_rate_limit_error(e):
                    stats.update(
                        outcome="rate_limited",
                        reason="Xの取得制限に達しました",
                        failure_stage=stage,
                        failure_code="RATE_LIMITED",
                        response_status_code=429,
                        partial_tweet_count=tweet_count,
                    )
                    if retry < max_retries - 1:
                        continue
                    return catalog_tweets
                if self._is_no_account_error(e):
                    self._record_queue_unavailable(
                        stats,
                        exception=e,
                        stage="user_lookup",
                        queue="UserByScreenName",
                    )
                    return catalog_tweets
                if self._is_twscrape_unknown_error(e):
                    logger.warning(
                        f"twscrapeエラー: @{username} のユーザー取得に失敗 "
                        f"({retry + 1}/{max_retries}): {type(e).__name__}: {e}"
                    )
                    if retry < max_retries - 1:
                        continue
                    self._mark_twscrape_unavailable(f"{type(e).__name__}: {e}")
                    stats.update(outcome="transport_unresolved", reason="user lookup failed")
                    return catalog_tweets
                if retry < max_retries - 1:
                    logger.warning(f"エラーが発生しました: {e}. 別のアカウントで再試行します...")
                    await asyncio.sleep(1)
                    continue
                else:
                    stats.update(
                        outcome="timeline_unresolved" if stage == "timeline_fetch" else "transport_unresolved",
                        reason="Xの取得リクエストに失敗しました",
                        failure_stage=stage,
                        exception_type=type(e).__name__,
                    )
                    raise
        
        # すべての試行が失敗した場合
        if last_exception and self._is_no_account_error(last_exception):
            self._record_queue_unavailable(
                stats,
                exception=last_exception,
                stage="user_lookup",
                queue="UserByScreenName",
            )
            return catalog_tweets  # 利用可能なキューがなければ空を成功扱いせず返す
        
        # tweetsが定義されていない場合（すべて失敗）
        if tweets is None:
            if stats.get("outcome") == "not_started":
                stats.update(outcome="transport_unresolved", reason="no tweets fetched")
            return catalog_tweets
        if not tweets:
            stats.update(outcome="empty_period", reason="対象期間に投稿がありません")
            return catalog_tweets
        
        # リツイートを除外（retweetedTweetプロパティとユーザーIDで判定）
        original_tweets = []
        seen_tweet_ids = set()  # 重複チェック用
        
        for tweet in tweets:
            # 重複チェック
            if tweet.id in seen_tweet_ids:
                continue
            seen_tweet_ids.add(tweet.id)
            
            # リツイートチェック方法1: retweetedTweetプロパティを確認
            if hasattr(tweet, 'retweetedTweet') and tweet.retweetedTweet is not None:
                logger.debug(f"Filtered out retweet (has retweetedTweet): ID={tweet.id}")
                continue
            
            # リツイートチェック方法2: ツイートのユーザーIDと対象ユーザーのIDを比較
            if hasattr(tweet, 'user') and tweet.user and hasattr(tweet.user, 'id'):
                if str(tweet.user.id) != str(user.id):
                    logger.debug(f"Filtered out retweet: tweet user ID '{tweet.user.id}' != target user ID '{user.id}'")
                    continue
            
            # リツイートチェック方法3: URLのユーザー名で判定（フォールバック）
            if hasattr(tweet, 'url') and tweet.url:
                url_match = re.search(r'twitter\.com/([^/]+)/status/', tweet.url)
                if url_match:
                    url_username = url_match.group(1).lower()
                    if url_username != username.lower():
                        logger.debug(f"Filtered out retweet: URL user '{url_username}' != target user '{username}'")
                        continue
            
            # オリジナルツイートとして追加
            original_tweets.append(tweet)

        stats["original_post_count"] = len(original_tweets)
        if not original_tweets:
            stats.update(outcome="no_original_posts", reason="対象期間に本人の投稿がありません")
            return catalog_tweets

        # チェック済みツイートをスキップ
        if skip_tweet_ids:
            before_count = len(original_tweets)
            original_tweets = [t for t in original_tweets if t.id not in skip_tweet_ids]
            skipped = before_count - len(original_tweets)
            if skipped > 0:
                logger.info(f"Skipped {skipped} already-checked tweets for @{username}")
        if not original_tweets:
            stats.update(outcome="already_checked", reason="本人の投稿はすべて確認済みです")
            return catalog_tweets

        # お品書き関連ツイートをフィルタリング
        logger.info(f"Processing {len(original_tweets)} original tweets from @{username} (after retweet filtering)")

        # キーワードフィルタで候補を絞る。判定ゲートが使える場合は、共通判断クライアントの分類で
        # 本文判定へ渡す候補を決める（障害・不明・画像付きは落とさない）。
        def is_keyword_post(tweet) -> bool:
            return bool(self._is_catalog_tweet(tweet) or self._is_absence_tweet(tweet))

        selection = None
        gate = getattr(self, "decision_gate", None) if use_decision_gate else None
        if gate is not None:
            try:
                selection = await gate.select(
                    original_tweets,
                    is_keyword=is_keyword_post,
                    event_name=event_name or "",
                    event_date=event_date.strftime('%Y-%m-%d'),
                )
            except asyncio.CancelledError:
                raise
            except Exception as exc:
                logger.warning("投稿の候補判定に失敗したためキーワード判定へ戻します: %s", type(exc).__name__)
                selection = None
        if selection is not None:
            keyword_candidates = list(selection.pool)
            stats["decision_gate"] = dict(selection.counts)
        else:
            keyword_candidates = []
            for tweet in original_tweets:
                logger.debug(f"Checking tweet: ID={tweet.id}, date={tweet.date}, text={tweet.rawContent[:50]}...")
                if is_keyword_post(tweet):
                    keyword_candidates.append(tweet)

        stats["keyword_candidate_count"] = len(keyword_candidates)
        checked_tweet_ids = [tweet.id for tweet in original_tweets]
        image_limit = gate.image_only_limit if (gate is not None and image_candidates) else 0
        has_image_candidates = (
            selection is not None and image_limit > 0
            and bool(selection.image_only((), image_limit))
        )

        if not keyword_candidates and not has_image_candidates:
            logger.info(f"No keyword-matched tweets for @{username}")
            catalog_tweets.checked_tweet_ids = checked_tweet_ids
            self._last_checked_tweet_ids = checked_tweet_ids
            stats.update(outcome="no_keyword_candidates", reason="投稿に判定対象のキーワードがありません")
            return catalog_tweets

        # イベント名が指定されている場合、LLMでバッチ判定
        if event_name and keyword_candidates:
            tweets_data = [
                {
                    "index": i,
                    "text": tweet.rawContent,
                    "date": tweet.date.strftime('%Y-%m-%d %H:%M') if hasattr(tweet.date, 'strftime') else str(tweet.date),
                    "has_media": bool(tweet.media),
                }
                for i, tweet in enumerate(keyword_candidates)
            ]

            loop = asyncio.get_event_loop()
            stats["ai_checked_post_count"] = len(tweets_data)
            stats["ai_filter_call_count"] = 1
            try:
                batch_result = await loop.run_in_executor(
                    None,
                    self.llm_client.batch_filter_catalog_tweets,
                    tweets_data,
                    event_name,
                    event_date.strftime('%Y-%m-%d'),
                    self.effective_additional_prompt,
                )
            except Exception as exc:
                from .grok_build import GrokBuildError
                stats.update(outcome="ai_filter_failed", reason="投稿のAI判定に失敗しました")
                if isinstance(exc, GrokBuildError) and exc.code in {"unknown_delivery", "cancelled"}:
                    raise
                logger.warning("投稿のAI判定に失敗: %s", type(exc).__name__)
                return catalog_tweets

            catalog_indices = set(batch_result.get('catalog_indices', []))
            absence_indices = set(batch_result.get('absence_indices', []))
            best_index = batch_result.get('best_index')

            logger.info(f"Batch filter for @{username}: catalogs={catalog_indices}, best={best_index}, absences={absence_indices}")

            for i, tweet in enumerate(keyword_candidates):
                if i in catalog_indices or i in absence_indices:
                    tweet_data = {
                        'id': tweet.id,
                        'text': tweet.rawContent,
                        'date': tweet.date,
                        'media': [media.url for media in tweet.media.photos] if tweet.media else [],
                        'is_absence': i in absence_indices,
                        'is_best': i == best_index,
                        'url': f"https://twitter.com/{tweet.user.username}/status/{tweet.id}"
                    }
                    catalog_tweets.append(tweet_data)

            # best_indexが設定されている場合、ベストツイートを先頭に並べ替え
            if best_index is not None and catalog_tweets:
                best_tweets = [t for t in catalog_tweets if t.get('is_best')]
                other_tweets = [t for t in catalog_tweets if not t.get('is_best')]
                catalog_tweets = CatalogTweetResult(
                    best_tweets + other_tweets,
                    checked_tweet_ids=catalog_tweets.checked_tweet_ids,
                    fetch_stats=stats,
                )
        else:
            # イベント名なし：キーワードフィルタのみ
            for tweet in keyword_candidates:
                tweet_data = {
                    'id': tweet.id,
                    'text': tweet.rawContent,
                    'date': tweet.date,
                    'media': [media.url for media in tweet.media.photos] if tweet.media else [],
                    'is_absence': self._is_absence_tweet(tweet),
                    'is_best': False,
                    'url': f"https://twitter.com/{tweet.user.username}/status/{tweet.id}"
                }
                catalog_tweets.append(tweet_data)

        catalog_tweets.checked_tweet_ids = checked_tweet_ids
        self._last_checked_tweet_ids = checked_tweet_ids
        detected_count = sum(not tweet.get("is_absence", False) for tweet in catalog_tweets)
        if detected_count:
            outcome = "catalog_found"
        elif catalog_tweets:
            outcome = "absence_found"
        else:
            outcome = "no_catalog_found"
        logger.info("X投稿の判定結果: おしながき%d件、欠席%d件", detected_count, len(catalog_tweets) - detected_count)
        stats.update(
            outcome=outcome,
            catalog_tweet_count=len(catalog_tweets),
            catalog_detected_count=detected_count if stats["ai_filter_call_count"] else 0,
        )

        # 本文判定の結果にかかわらず、画像付き投稿は既存の画像解析へ回す候補として末尾に保持する。
        # 本文判定で確定した件数・outcomeには含めず、画像解析が採用した場合だけ呼び出し側が更新する。
        if selection is not None and image_limit > 0:
            chosen_ids = {tweet["id"] for tweet in catalog_tweets}
            retained = selection.image_only(chosen_ids, image_limit)
            for tweet in retained:
                catalog_tweets.append({
                    'id': tweet.id,
                    'text': tweet.rawContent,
                    'date': tweet.date,
                    'media': [media.url for media in tweet.media.photos] if tweet.media else [],
                    'is_absence': False,
                    'is_best': False,
                    'candidate_source': 'image_retained',
                    'url': f"https://twitter.com/{tweet.user.username}/status/{tweet.id}"
                })
            stats["decision_image_candidate_count"] = len(retained)
            if retained:
                logger.info("画像付き投稿%d件を既存の画像解析用に保持しました", len(retained))

        return catalog_tweets

    def _record_queue_unavailable(
        self,
        stats: Dict[str, Any],
        *,
        exception: Exception,
        stage: str,
        queue: str,
        partial_tweet_count: int = 0,
    ) -> None:
        """Record queue exhaustion without treating it as an HTTP/auth failure."""
        safe_queue = queue if queue in {"UserByScreenName", "UserTweets"} else "unknown"
        safe_stage = stage if stage in {"user_lookup", "timeline_fetch"} else "unknown"
        exception_type = type(exception).__name__
        if not exception_type.isidentifier() or len(exception_type) > 64:
            exception_type = "Exception"

        stats.update(
            outcome="queue_unavailable",
            reason="no eligible account in request queue",
            failure_stage=safe_stage,
            failure_queue=safe_queue,
            failure_code="NO_ACCOUNT_AVAILABLE",
            exception_type=exception_type,
            failed_request_dispatched=False,
            response_status_code=None,
            partial_tweet_count=max(0, int(partial_tweet_count)),
        )
        safe_reason = f"queue unavailable for {safe_queue}"
        logger.warning(
            "twscrapeの要求キューを利用できません: "
            f"段階={safe_stage}, キュー={safe_queue}, "
            f"分類=NO_ACCOUNT_AVAILABLE, 例外型={exception_type}"
        )
        self._mark_twscrape_unavailable(safe_reason)
    
    def _is_catalog_tweet(self, tweet: Tweet) -> bool:
        """お品書きツイートかどうか判定"""
        # リツイートは既に extract_catalog_tweets で除外されているので、
        # ここではお品書き関連のキーワードチェックのみ行う


        text = tweet.rawContent.lower()

        # 固定キーワードマッチング
        for keyword in self.catalog_keywords:
            if keyword in text:
                return True

        # 動的キーワードマッチング（イベント固有）
        for keyword in self.dynamic_keywords:
            if keyword.lower() in text:
                logger.debug(f"Tweet matched dynamic keyword: '{keyword}'")
                return True

        # 画像付きツイートで、イベント関連の文言がある場合
        if tweet.media and any(word in text for word in ['参加', 'スペース', 'ブース']):
            return True

        return False
    
    def _is_absence_tweet(self, tweet: Tweet) -> bool:
        """不参加・委託ツイートかどうか判定"""
        text = tweet.rawContent.lower()

        # 明確な欠席を示すキーワード（単独で欠席と判定）
        strong_absence_keywords = ['不参加', '欠席']
        for keyword in strong_absence_keywords:
            if keyword in text:
                return True

        # 委託・合同などは、参加を否定する文脈でのみ欠席と判定
        weak_absence_keywords = ['委託', '別スペース', '友人スペース', '合同', '合体']

        # 参加を否定する文脈パターン
        # 例: 「委託のみ」「委託参加」「委託になりました」など
        absence_patterns = [
            r'委託のみ',
            r'委託参加',
            r'委託に(?:なり|し)',
            r'(?:別|友人)スペース(?:で|に|から)',
            r'(?:今回|今度|次回).*(?:不参加|欠席|委託)',
            r'(?:申し訳|残念|すみません).*(?:不参加|欠席|委託)',
        ]

        import re
        for pattern in absence_patterns:
            if re.search(pattern, text):
                return True

        # 「参加」という肯定的な文言があれば、弱い欠席キーワードは無視
        positive_keywords = ['参加します', '参加予定', 'いらっしゃい', 'お待ちして', '当日']
        for positive in positive_keywords:
            if positive in text:
                return False

        return False
    
    async def download_catalog_image(self, image_url: str, save_dir: Path, filename: str = "") -> str:
        """
        お品書き画像をダウンロード・処理
        
        Args:
            image_url: 画像URL
            save_dir: 画像保存ディレクトリ
            filename: 保存するファイル名
            
        Returns:
            ダウンロードした画像のパス
        """
        # 画像をダウンロード
        if not filename:
            # 元のファイル名から拡張子を取得
            original_filename = image_url.split('/')[-1]
            # catalog_xxxxx.jpg形式に統一（拡張子を.jpgに変更）
            base_name = original_filename.rsplit('.', 1)[0] if '.' in original_filename else original_filename
            filename = f"catalog_{base_name}.jpg"
        
        # 一時ファイルとしてダウンロード
        temp_path = save_dir / f"temp_{filename}"
        final_path = save_dir / filename
        
        # 同期的にダウンロード（Downloaderクラスは非同期ではない）
        loop = asyncio.get_event_loop()
        success = await loop.run_in_executor(
            None,
            self.downloader.download_file,
            image_url,
            temp_path,
            f"{filename}"
        )
        
        if success and temp_path.exists():
            # JPGとして保存（拡張子を.jpgに統一）
            if temp_path.suffix.lower() != '.jpg':
                from PIL import Image
                img = Image.open(temp_path)
                if img.mode in ('RGBA', 'LA', 'P'):
                    # 透過画像は白背景でRGBに変換
                    rgb_img = Image.new('RGB', img.size, (255, 255, 255))
                    rgb_img.paste(img, mask=img.split()[-1] if img.mode == 'RGBA' else None)
                    img = rgb_img
                img.save(final_path, 'JPEG', quality=85)
                temp_path.unlink()  # 一時ファイルを削除
            else:
                # すでにJPGの場合はリネーム
                temp_path.replace(final_path)
        else:
            # ダウンロード失敗時
            if temp_path.exists():
                temp_path.unlink()
            return ""
        
        return str(final_path)
    
    async def extract_catalogs(
        self,
        event_file: str,
        event_date: datetime,
        output_dir: str = "twitter_catalogs",
        debug_limit: int = None,
        *,
        days_before: int = 30,
        days_after: int = 7,
    ) -> Dict[str, Any]:
        """
        イベントファイルからサークル情報を読み込み、お品書きを抽出

        Args:
            event_file: event.jsonのパス
            event_date: イベント開催日
            output_dir: 出力ディレクトリ
            debug_limit: デバッグ用に処理するサークル数を制限
            days_before: 開催日前の検索日数
            days_after: 開催日後の検索日数
            
        Returns:
            サークルごとのお品書き情報
        """
        # 出力ディレクトリを作成
        output_path = Path(output_dir)
        output_path.mkdir(exist_ok=True)
        
        # event.json を読み込み
        with open(event_file, "r", encoding="utf-8") as f:
            event_data = json.load(f)
        circles = event_data.get("circles", [])
        if not isinstance(circles, list):
            raise ValueError("event.json の circles が配列ではありません")
        
        results = {}
        # 全体で見つかったツイートIDを記録（重複チェック用）
        all_tweet_ids = set()
        
        # デバッグモードの場合は処理数を制限
        if debug_limit:
            logger.info(f"Debug mode: limiting to {debug_limit} circles")
            circles = circles[:debug_limit]

        def first_twitter_url(circle: Dict[str, Any]) -> str:
            for key in ("twitter_url", "x_url"):
                value = str(circle.get(key) or "").strip()
                if value:
                    return value
            memo = str(circle.get("memo") or "")
            match = re.search(r"https?://(?:twitter\.com|x\.com)/[^\s]+", memo)
            return match.group(0) if match else ""

        def safe_dir_name(name: str) -> str:
            return re.sub(r'[<>:"/\\|?*\x00-\x1f]', "_", name).strip() or "circle"
        
        # 各サークルを処理
        for idx, circle in enumerate(circles):
            if not isinstance(circle, dict):
                continue
            circle_name = str(circle.get("name") or "").strip()
            twitter_url = first_twitter_url(circle)
            
            if not twitter_url:
                results[circle_name] = {'status': '不明', 'reason': 'Twitter URL not provided'}
                continue
            
            # Twitter URLからユーザー名を抽出
            username_match = re.search(
                r'(?:twitter\.com|x\.com)/@?([A-Za-z0-9_]+)(?:[/?#]|$)',
                twitter_url,
            )
            if not username_match:
                results[circle_name] = {'status': '不明', 'reason': 'Invalid Twitter URL'}
                continue
            
            username = username_match.group(1)
            
            # お品書きツイートを抽出
            try:
                catalog_tweets = await self.extract_catalog_tweets(
                    username, event_date, days_before=days_before, days_after=days_after,
                )

                fetch_stats = getattr(catalog_tweets, "fetch_stats", None)
                fetch_outcome = (
                    fetch_stats.get("outcome")
                    if isinstance(fetch_stats, dict)
                    else None
                )
                observed = {
                    "fetch_outcome": fetch_outcome or "fetch_outcome_missing",
                    "fetch_stats": fetch_stats if isinstance(fetch_stats, dict) else {},
                    "twitter_url": twitter_url,
                }
                if fetch_outcome not in COMPLETED_FETCH_OUTCOMES:
                    results[circle_name] = {
                        "status": "取得判定不能",
                        "reason": observed["fetch_outcome"],
                        **observed,
                    }
                    continue
                
                # 重複ツイートを除外（他のサークルで既に見つけたツイート）
                filtered_tweets = []
                for tweet in catalog_tweets:
                    tweet_id = tweet['id']
                    if tweet_id not in all_tweet_ids:
                        all_tweet_ids.add(tweet_id)
                        filtered_tweets.append(tweet)
                    else:
                        logger.info(f"Skipping duplicate tweet {tweet_id} for {circle_name} (already found for another circle)")
                
                catalog_tweets = filtered_tweets
                
                if not catalog_tweets:
                    results[circle_name] = {
                        'status': 'お品書きなし',
                        **observed,
                    }
                    continue
                
                # 不参加・委託チェック
                if any(tweet['is_absence'] for tweet in catalog_tweets):
                    absence_tweet = next(t for t in catalog_tweets if t['is_absence'])
                    results[circle_name] = {
                        'status': '不参加/委託',
                        'details': absence_tweet['text'],
                        **observed,
                    }
                    continue
                
                # お品書き画像をダウンロード
                circle_dir = output_path / f"{idx:04d}_{safe_dir_name(circle_name)}"
                circle_dir.mkdir(exist_ok=True)
                
                catalogs = []
                for tweet in catalog_tweets:
                    tweet_info = {
                        'text': tweet['text'],
                        'url': tweet['url'],
                        'date': tweet['date'].isoformat()
                    }
                    
                    # 画像をダウンロード（最初の1枚のみ）
                    if tweet['media']:
                        first_image_url = tweet['media'][0]
                        image_path = await self.download_catalog_image(first_image_url, circle_dir, circle_name)
                        tweet_info['image_path'] = image_path
                    
                    catalogs.append(tweet_info)
                
                results[circle_name] = {
                    'status': 'お品書きあり',
                    'catalogs': catalogs,
                    **observed,
                }
                
            except Exception as e:
                logger.error(f"Error processing circle {circle_name}: {str(e)}")
                results[circle_name] = {
                    'status': 'エラー',
                    'error': str(e),
                    'twitter_url': twitter_url
                }
        
        # 結果を保存
        result_file = output_path / "catalog_extraction_results.json"
        with open(result_file, 'w', encoding='utf-8') as f:
            json.dump(results, f, ensure_ascii=False, indent=2)
        
        logger.info(f"Catalog extraction completed. Results saved to {result_file}")
        
        return results
