"""共通判断クライアント（vendor/aoitalk_decision）から投稿ゲートを組み立てる。

クライアントは41_AoiTalkを正本とする版固定の同梱物で、このリポジトリでは編集しない
（更新と差分検査は docs/decision-client.md）。41が稼働していれば41へ、不在のときだけ
同梱クライアントの単体経路へ接続する。導入不可・無効・設定不正のときは None を返し、
呼び出し側は従来のキーワード判定のまま動く。
"""
from __future__ import annotations

import json
import logging
import os
from pathlib import Path
import sys
from typing import Any, Callable, Dict, Mapping, Optional

from .catalog_post_gate import (
    APP_ID,
    DEFAULT_IMAGE_ONLY_LIMIT,
    PURPOSE_ID,
    QUESTION,
    QUESTION_ID,
    CatalogPostGate,
    Verdict,
    verdict_from_decision,
)

logger = logging.getLogger(__name__)

ENV_SWITCH = "EVENT_AUTOPIN_DECISION_GATE"
CONFIG_NAME = "decision.config.json"
EVALUATE_TIMEOUT_SECONDS = 12.0
_DISABLED = frozenset({"0", "false", "off", "no", "disabled"})
DEFAULT_CLIENT_CONFIG: Dict[str, Any] = {"torchcast": {"autostart": False}}


def _merge(base: Mapping[str, Any], override: Mapping[str, Any]) -> Dict[str, Any]:
    merged: Dict[str, Any] = {}
    for key in {*base, *override}:
        left, right = base.get(key), override.get(key)
        if isinstance(left, Mapping) and isinstance(right, Mapping):
            merged[key] = _merge(left, right)
        else:
            merged[key] = right if key in override else left
    return merged


def _project_root(project_root: Optional[Any]) -> Path:
    if project_root is not None and str(project_root).strip():
        return Path(project_root)
    return Path(__file__).resolve().parents[2]


def load_settings(root: Path, environ: Mapping[str, str]) -> Optional[Dict[str, Any]]:
    """`decision.config.json`（任意・秘密を含まない）を読む。不正なら None（=ゲートを使わない）。"""
    path = root / CONFIG_NAME
    if not path.is_file():
        return {}
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        logger.warning("%s を読めないため判定ゲートを使いません", CONFIG_NAME)
        return None
    if not isinstance(data, dict):
        logger.warning("%s の形式が不正なため判定ゲートを使いません", CONFIG_NAME)
        return None
    return data


def _import_client_class(root: Path):
    vendor = root / "vendor"
    if not (vendor / "aoitalk_decision" / "__init__.py").is_file():
        return None
    location = str(vendor)
    if location not in sys.path:
        sys.path.insert(0, location)
    try:
        from aoitalk_decision import DecisionClient  # type: ignore[import-not-found]
    except Exception as exc:  # 導入不良は障害にせず従来判定へ戻す。
        logger.warning("共通判断クライアントを読み込めません: %s", type(exc).__name__)
        return None
    return DecisionClient


def _number(value: Any, default: float, low: float, high: float) -> float:
    return float(value) if type(value) in (int, float) and low <= value <= high else default


def create_catalog_post_gate(
    project_root: Optional[Any] = None,
    *,
    environ: Optional[Mapping[str, str]] = None,
    client_factory: Optional[Callable[..., Any]] = None,
) -> Optional[CatalogPostGate]:
    env = os.environ if environ is None else environ
    if str(env.get(ENV_SWITCH, "")).strip().lower() in _DISABLED:
        return None
    root = _project_root(project_root)
    settings = load_settings(root, env)
    if settings is None or settings.get("enabled") is False:
        return None
    factory = client_factory or _import_client_class(root)
    if factory is None:
        return None
    # `decision` はクライアントの設定（契約 §5）。キーは環境変数だけで渡し、ここへ書かない。
    # Torchcast は常駐処理中に勝手にモデルを起動しない（起動済みの41/単体ランタイムがあれば使う）。
    configured = settings.get("decision")
    client_config = _merge(DEFAULT_CLIENT_CONFIG, configured if isinstance(configured, dict) else {})
    try:
        client = factory(app_id=APP_ID, config=client_config)
    except Exception as exc:
        logger.warning("共通判断クライアントを初期化できません: %s", type(exc).__name__)
        return None

    async def ask(text: str, posted_at: str, event_name: str, event_date: str) -> Verdict:
        state: Dict[str, Any] = {"text": text, "posted_at": posted_at}
        if event_name:
            state["event_name"] = event_name[:120]
        if event_date:
            state["event_date"] = event_date
        decision = await client.evaluate(
            PURPOSE_ID, state, {QUESTION_ID: QUESTION}, timeout_s=EVALUATE_TIMEOUT_SECONDS,
        )
        return verdict_from_decision(decision)

    return CatalogPostGate(
        ask,
        image_only_limit=int(_number(settings.get("image_only_limit"), DEFAULT_IMAGE_ONLY_LIMIT, 0, 10)),
        allow_local_negative=settings.get("allow_local_negative") is True,
    )
