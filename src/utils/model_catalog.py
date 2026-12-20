"""プロバイダー API から利用できるモデルの一覧を取得する（読み取りのみ）。

GPUI の設定画面で、手入力だけに頼らずモデルを選べるようにするための一覧取得。モデルそのものは
呼び出さない（一覧の GET だけ）。API キーは固定の 4 つのホストにだけ送り、リダイレクトは辿らない
（別のホストへキーが転送されるのを防ぐ）。応答にもキーや本文は含めず、結果は正規化した最小限の項目に絞る。
"""

from __future__ import annotations

import json
import os
import urllib.error
import urllib.parse
import urllib.request
from datetime import date
from typing import Any, Callable, Dict, List, Mapping, Optional

TIMEOUT_SECONDS = 8
MAX_PAGES = 10
MAX_RESPONSE_BYTES = 8 * 1024 * 1024

ENDPOINTS: Dict[str, str] = {
    "openai": "https://api.openai.com/v1/models",
    "gemini": "https://generativelanguage.googleapis.com/v1beta/models",
    "anthropic": "https://api.anthropic.com/v1/models",
    "xai": "https://api.x.ai/v1/language-models",
}

# provider ごとに、キーを読む環境変数（先に見つかったものを使う）。
KEY_ENV_NAMES: Dict[str, List[str]] = {
    "openai": ["OPENAI_API_KEY"],
    "gemini": ["GEMINI_API_KEY", "GOOGLE_API_KEY"],
    "anthropic": ["ANTHROPIC_API_KEY"],
    "xai": ["XAI_API_KEY"],
}

# 文章生成の候補にならない専用モデル（埋め込み・音声・画像生成など）。
_NON_TEXT_MARKERS = (
    "embedding",
    "moderation",
    "transcrib",
    "audio",
    "tts",
    "whisper",
    "dall-e",
    "gpt-image",
    "image-generation",
    "realtime",
)

GetJson = Callable[[str, Mapping[str, str]], Dict[str, Any]]


class CatalogError(Exception):
    """一覧を取得できなかった理由（短い固定語。キーや応答本文は含めない）。"""


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args: Any, **kwargs: Any) -> None:  # noqa: D401
        return None


def _http_get_json(url: str, headers: Mapping[str, str]) -> Dict[str, Any]:
    opener = urllib.request.build_opener(_NoRedirect)
    request = urllib.request.Request(url, headers=dict(headers), method="GET")
    try:
        with opener.open(request, timeout=TIMEOUT_SECONDS) as response:
            body = response.read(MAX_RESPONSE_BYTES + 1)
    except urllib.error.HTTPError as exc:
        raise CatalogError(f"HTTP {exc.code}") from None
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        reason = getattr(exc, "reason", exc)
        timed_out = isinstance(reason, TimeoutError) or "timed out" in str(reason)
        raise CatalogError("timeout" if timed_out else "transport_error") from None
    if len(body) > MAX_RESPONSE_BYTES:
        raise CatalogError("response_too_large")
    try:
        data = json.loads(body)
    except ValueError:
        raise CatalogError("invalid_response") from None
    if not isinstance(data, dict):
        raise CatalogError("invalid_response")
    return data


def _is_text_model(model_id: str) -> bool:
    lowered = model_id.lower()
    return not any(marker in lowered for marker in _NON_TEXT_MARKERS)


def _model(
    provider: str,
    model_id: str,
    label: str = "",
    availability: str = "available",
    efforts: Optional[List[str]] = None,
    image_input: Optional[bool] = None,
) -> Dict[str, Any]:
    entry: Dict[str, Any] = {
        "provider": provider,
        "id": model_id,
        "label": label or model_id,
        "availability": availability,
        "image_input": image_input,
    }
    if efforts:
        entry["reasoning_efforts"] = [str(e) for e in efforts if isinstance(e, str)]
    return entry


def _fetch_openai(api_key: str, get_json: GetJson) -> List[Dict[str, Any]]:
    data = get_json(ENDPOINTS["openai"], {"Authorization": f"Bearer {api_key}"})
    models = []
    for item in data.get("data") or []:
        model_id = item.get("id") if isinstance(item, dict) else None
        if not isinstance(model_id, str):
            continue
        efforts = item.get("reasoning_efforts")
        entry = _model(
            "openai",
            model_id,
            efforts=efforts if isinstance(efforts, list) else None,
        )
        shutdown = item.get("shutdown_date")
        if isinstance(shutdown, str) and shutdown:
            # 正規の日付だけを渡す。形式外の値は従来の比較結果だけを残す。
            try:
                parsed = date.fromisoformat(shutdown)
            except ValueError:
                parsed = None
            if parsed and parsed.isoformat() == shutdown:
                entry["shutdown_date"] = parsed.isoformat()
            else:
                entry["availability"] = _retirement_status(shutdown)
        models.append(entry)
    return models


def _fetch_gemini(api_key: str, get_json: GetJson) -> List[Dict[str, Any]]:
    models: List[Dict[str, Any]] = []
    page_token = ""
    for page in range(MAX_PAGES):
        url = f"{ENDPOINTS['gemini']}?pageSize=1000"
        if page_token:
            url += f"&pageToken={urllib.parse.quote(page_token, safe='')}"
        data = get_json(url, {"x-goog-api-key": api_key})
        for item in data.get("models") or []:
            if not isinstance(item, dict):
                continue
            methods = item.get("supportedGenerationMethods") or []
            name = item.get("name")
            if "generateContent" not in methods or not isinstance(name, str):
                continue
            model_id = name[len("models/") :] if name.startswith("models/") else name
            label = item.get("displayName")
            models.append(
                _model("gemini", model_id, label if isinstance(label, str) else "")
            )
        page_token = data.get("nextPageToken") or ""
        if not page_token:
            return models
    raise CatalogError("pagination_limit_reached")


def _fetch_anthropic(api_key: str, get_json: GetJson) -> List[Dict[str, Any]]:
    headers = {"x-api-key": api_key, "anthropic-version": "2023-06-01"}
    models: List[Dict[str, Any]] = []
    after_id = ""
    for _ in range(MAX_PAGES):
        url = f"{ENDPOINTS['anthropic']}?limit=1000"
        if after_id:
            url += f"&after_id={urllib.parse.quote(after_id, safe='')}"
        data = get_json(url, headers)
        for item in data.get("data") or []:
            model_id = item.get("id") if isinstance(item, dict) else None
            if not isinstance(model_id, str):
                continue
            capabilities = item.get("capabilities") or {}
            image = (capabilities.get("image_input") or {}).get("supported")
            lifecycle = item.get("lifecycle")
            label = item.get("display_name")
            models.append(
                _model(
                    "anthropic",
                    model_id,
                    label if isinstance(label, str) else "",
                    availability=lifecycle if isinstance(lifecycle, str) else "available",
                    image_input=image if isinstance(image, bool) else None,
                )
            )
        after_id = data.get("last_id") or "" if data.get("has_more") else ""
        if not after_id:
            return models
    raise CatalogError("pagination_limit_reached")


def _fetch_xai(api_key: str, get_json: GetJson) -> List[Dict[str, Any]]:
    data = get_json(ENDPOINTS["xai"], {"Authorization": f"Bearer {api_key}"})
    items = data.get("models") or data.get("data") or []
    models = []
    for item in items:
        model_id = item.get("id") if isinstance(item, dict) else None
        if not isinstance(model_id, str):
            continue
        inputs = item.get("input_modalities")
        capabilities = item.get("capabilities") or {}
        efforts = capabilities.get("reasoning_effort")
        models.append(
            _model(
                "xai",
                model_id,
                efforts=efforts if isinstance(efforts, list) else None,
                image_input=("image" in inputs) if isinstance(inputs, list) else None,
            )
        )
    return models


_FETCHERS: Dict[str, Callable[[str, GetJson], List[Dict[str, Any]]]] = {
    "openai": _fetch_openai,
    "gemini": _fetch_gemini,
    "anthropic": _fetch_anthropic,
    "xai": _fetch_xai,
}


def configured_key(provider: str, env: Mapping[str, str]) -> str:
    for name in KEY_ENV_NAMES.get(provider, []):
        value = (env.get(name) or "").strip()
        if value:
            return value
    return ""


def _error_status(message: str) -> str:
    if message in ("HTTP 401", "HTTP 403"):
        return "permission_denied"
    if message == "HTTP 429":
        return "rate_limited"
    if message == "timeout":
        return "timeout"
    return "transport_error"


def _retirement_status(shutdown: str) -> str:
    return "retired" if shutdown <= date.today().isoformat() else "scheduled_retirement"


def _legacy_models(fetched: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
    """Python 単体・旧 EXE 向けに従来の一覧を組み立てる。"""
    models = []
    for model in fetched:
        if model["provider"] in ("openai", "gemini") and not _is_text_model(model["id"]):
            continue
        shutdown = model.pop("shutdown_date", None)
        if shutdown:
            model["availability"] = _retirement_status(shutdown)
        models.append(model)
    return sorted(models, key=lambda m: m["id"])


def list_model_catalog(
    env: Optional[Mapping[str, str]] = None,
    providers: Optional[List[str]] = None,
    get_json: GetJson = _http_get_json,
    *,
    native_catalog: bool = False,
) -> Dict[str, Any]:
    """キーが設定されている provider ごとに一覧を取得する。1 つの失敗が他を止めない。"""
    environment = os.environ if env is None else env
    wanted = [p for p in (providers or list(_FETCHERS)) if p in _FETCHERS]
    models: List[Dict[str, Any]] = []
    errors: List[Dict[str, str]] = []
    queried: List[str] = []
    for provider in wanted:
        key = configured_key(provider, environment)
        if not key:
            continue
        queried.append(provider)
        try:
            fetched = _FETCHERS[provider](key, get_json)
        except CatalogError as exc:
            message = str(exc)
            error = {"provider": provider, "message": message}
            if not native_catalog:
                error["status"] = _error_status(message)
            errors.append(error)
            continue
        models.extend(fetched if native_catalog else _legacy_models(fetched))
    return {
        **({"catalog_format": "candidates_v1"} if native_catalog else {}),
        "models": models,
        "errors": errors,
        "providers_queried": queried,
        "providers_without_key": [p for p in wanted if p not in queried],
    }
