"""プロバイダー API のモデル一覧取得（実ネットワークは使わない）。"""

from __future__ import annotations

import json
import threading
import urllib.error
from http.server import BaseHTTPRequestHandler, HTTPServer
from typing import Any, Dict, List, Mapping

import pytest

from src.utils import model_catalog as mc


def make_get_json(responses: Dict[str, Any], calls: List[Dict[str, Any]]):
    def get_json(url: str, headers: Mapping[str, str]) -> Dict[str, Any]:
        calls.append({"url": url, "headers": dict(headers)})
        for prefix, response in responses.items():
            if url.startswith(prefix):
                if isinstance(response, Exception):
                    raise response
                if callable(response):
                    return response(url)
                return response
        raise AssertionError(f"想定外の URL: {url}")

    return get_json


def test_only_providers_with_a_key_are_queried_and_keys_go_to_their_own_host():
    calls: List[Dict[str, Any]] = []
    get_json = make_get_json(
        {
            mc.ENDPOINTS["openai"]: {
                "data": [
                    {"id": "gpt-5.6-luna"},
                    {"id": "text-embedding-3-large"},
                    {"id": "whisper-1"},
                    {"id": "old-model", "shutdown_date": "2020-01-01"},
                ]
            },
            mc.ENDPOINTS["xai"]: {
                "models": [
                    {
                        "id": "grok-4.7",
                        "input_modalities": ["text", "image"],
                        "capabilities": {"reasoning_effort": ["low", "high"]},
                    }
                ]
            },
        },
        calls,
    )
    result = mc.list_model_catalog(
        env={"OPENAI_API_KEY": "sk-openai", "XAI_API_KEY": "xai-key"}, get_json=get_json
    )
    ids = {(m["provider"], m["id"]) for m in result["models"]}
    assert ids == {
        ("openai", "gpt-5.6-luna"),
        ("openai", "old-model"),
        ("xai", "grok-4.7"),
    }, "埋め込み・音声の専用モデルは一覧に出さない"
    retired = next(m for m in result["models"] if m["id"] == "old-model")
    assert retired["availability"] == "retired"
    grok = next(m for m in result["models"] if m["id"] == "grok-4.7")
    assert grok["image_input"] is True
    assert grok["reasoning_efforts"] == ["low", "high"]
    assert result["providers_queried"] == ["openai", "xai"]
    assert result["providers_without_key"] == ["gemini", "anthropic"]
    # キーは自分のホストへの要求にだけ載り、結果には含まれない。
    assert [c["url"].split("/")[2] for c in calls] == ["api.openai.com", "api.x.ai"]
    assert calls[0]["headers"] == {"Authorization": "Bearer sk-openai"}
    assert "sk-openai" not in json.dumps(result) and "xai-key" not in json.dumps(result)


def test_gemini_follows_pagination_and_keeps_only_generate_content_models():
    pages = {
        "": {
            "models": [
                {"name": "models/gemini-4-neon", "displayName": "Gemini 4 Neon",
                 "supportedGenerationMethods": ["generateContent"]},
                {"name": "models/embedding-001", "supportedGenerationMethods": ["embedContent"]},
            ],
            "nextPageToken": "t2",
        },
        "t2": {
            "models": [
                {"name": "models/gemini-3-flash",
                 "supportedGenerationMethods": ["generateContent", "countTokens"]}
            ]
        },
    }

    def page(url: str) -> Dict[str, Any]:
        token = url.split("pageToken=")[1] if "pageToken=" in url else ""
        return pages[token]

    calls: List[Dict[str, Any]] = []
    result = mc.list_model_catalog(
        env={"GOOGLE_API_KEY": "g-key"},
        providers=["gemini"],
        get_json=make_get_json({mc.ENDPOINTS["gemini"]: page}, calls),
    )
    assert [m["id"] for m in result["models"]] == ["gemini-3-flash", "gemini-4-neon"]
    assert result["models"][1]["label"] == "Gemini 4 Neon"
    # キーは URL ではなくヘッダーで送る（ログや履歴に残さない）。
    assert all("g-key" not in c["url"] for c in calls)
    assert calls[0]["headers"] == {"x-goog-api-key": "g-key"}
    assert len(calls) == 2


def test_anthropic_reads_lifecycle_and_image_support_and_pages_by_last_id():
    def page(url: str) -> Dict[str, Any]:
        if "after_id=m1" in url:
            return {"data": [{"id": "m2", "display_name": "Model 2"}], "has_more": False}
        return {
            "data": [
                {"id": "m1", "lifecycle": "retired",
                 "capabilities": {"image_input": {"supported": True}}}
            ],
            "has_more": True,
            "last_id": "m1",
        }

    result = mc.list_model_catalog(
        env={"ANTHROPIC_API_KEY": "a-key"},
        providers=["anthropic"],
        get_json=make_get_json({mc.ENDPOINTS["anthropic"]: page}, []),
    )
    first, second = result["models"]
    assert (first["id"], first["availability"], first["image_input"]) == ("m1", "retired", True)
    assert (second["id"], second["label"], second["image_input"]) == ("m2", "Model 2", None)


def test_one_provider_failing_does_not_hide_the_others_and_is_reported_without_details():
    get_json = make_get_json(
        {
            mc.ENDPOINTS["openai"]: mc.CatalogError("HTTP 401"),
            mc.ENDPOINTS["xai"]: {"data": [{"id": "grok-4.6"}]},
        },
        [],
    )
    result = mc.list_model_catalog(
        env={"OPENAI_API_KEY": "bad", "XAI_API_KEY": "ok"}, get_json=get_json
    )
    assert [m["id"] for m in result["models"]] == ["grok-4.6"]
    assert result["errors"] == [
        {"provider": "openai", "status": "permission_denied", "message": "HTTP 401"}
    ]
    for status, message in (("rate_limited", "HTTP 429"), ("timeout", "timeout"),
                            ("transport_error", "HTTP 500")):
        assert mc._error_status(message) == status


def test_pagination_loops_are_cut_off():
    forever = {"models": [], "nextPageToken": "again"}
    result = mc.list_model_catalog(
        env={"GEMINI_API_KEY": "k"},
        providers=["gemini"],
        get_json=make_get_json({mc.ENDPOINTS["gemini"]: forever}, []),
    )
    assert result["models"] == []
    assert result["errors"][0]["message"] == "pagination_limit_reached"


def test_blank_keys_are_treated_as_missing():
    assert mc.configured_key("openai", {"OPENAI_API_KEY": "   "}) == ""
    assert mc.configured_key("gemini", {"GOOGLE_API_KEY": "g"}) == "g"
    result = mc.list_model_catalog(env={"OPENAI_API_KEY": " "}, get_json=lambda *_: pytest.fail("呼ばれない"))
    assert result["providers_queried"] == [] and result["models"] == []


class _Handler(BaseHTTPRequestHandler):
    seen_auth: List[str] = []

    def do_GET(self):  # noqa: N802
        if self.path == "/redirect":
            self.send_response(302)
            self.send_header("Location", f"http://127.0.0.1:{self.server.server_port}/leak")
            self.end_headers()
            return
        _Handler.seen_auth.append(self.headers.get("Authorization", ""))
        body = json.dumps({"data": []}).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args):
        return


def test_redirects_are_not_followed_so_a_key_cannot_be_forwarded():
    server = HTTPServer(("127.0.0.1", 0), _Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        base = f"http://127.0.0.1:{server.server_port}"
        with pytest.raises(mc.CatalogError, match="HTTP 302"):
            mc._http_get_json(f"{base}/redirect", {"Authorization": "Bearer secret"})
        assert _Handler.seen_auth == [], "リダイレクト先へは要求が出ない"
        assert mc._http_get_json(f"{base}/ok", {"Authorization": "Bearer secret"}) == {"data": []}
        assert _Handler.seen_auth == ["Bearer secret"]
    finally:
        server.shutdown()
        server.server_close()


def test_transport_errors_become_short_codes(monkeypatch):
    class Opener:
        def open(self, *_a, **_k):
            raise urllib.error.URLError("boom with secret-token")

    monkeypatch.setattr(mc.urllib.request, "build_opener", lambda *_a: Opener())
    with pytest.raises(mc.CatalogError) as caught:
        mc._http_get_json("https://api.openai.com/v1/models", {})
    assert str(caught.value) == "transport_error"
