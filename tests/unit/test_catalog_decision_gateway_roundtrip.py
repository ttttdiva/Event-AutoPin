"""同梱した実クライアントと模擬41ゲートウェイの往復試験（お品書き候補ゲート）。

実際の `vendor/aoitalk_decision` を使い、ループバックの模擬ゲートウェイ（41の認証付きローカルAPIと同じ契約）と
記録用の単体経路だけで、41稼働中・拒否・不在・復帰を確認する。実際の41・外部APIへは接続しない。
"""

import asyncio
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import threading
from types import SimpleNamespace

import pytest

import src.utils.catalog_decision_client as decision_client
from src.utils.catalog_post_gate import LABELS, PURPOSE_ID, QUESTION_ID

ROOT = Path(__file__).resolve().parents[2]
TOKEN = "B" * 43
BASE = datetime(2026, 12, 1, tzinfo=timezone.utc)


def answer(winner="unrelated", probability=0.94, confidence=0.93):
    rest = round((1 - probability) / (len(LABELS) - 1), 6)
    return {"type": "choice", "choice": winner, "confidence": confidence,
            "probabilities": {key: (probability if key == winner else rest) for key in LABELS}}


def envelope(status="ok", *, provider="jev", reason="", winner="unrelated", **kwargs):
    return {
        "contract": 1, "status": status, "route": provider, "provider": provider,
        "model": "fixture-model", "reason_code": reason, "attempts": [], "usage": {},
        "answers": {QUESTION_ID: answer(winner, **kwargs)} if status == "ok" else {},
    }


class FakeGateway:
    """41の `/api/decision-gateway/v1/{health,decide}` と同じ形で応答する模擬サーバー。"""

    def __init__(self, port=0):
        self.requests = []
        self.reply = envelope()
        self.http_status = 200
        owner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args):
                pass

            def _send(self, status, payload):
                body = json.dumps(payload).encode("utf-8")
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_GET(self):
                self._send(200, {"service": "aoitalk-decision-gateway", "contract": 1, "status": "ok"})

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                body = json.loads(self.rfile.read(length).decode("utf-8"))
                owner.requests.append((self.path, self.headers.get("Authorization"), body))
                self._send(owner.http_status, owner.reply)

        self.server = ThreadingHTTPServer(("127.0.0.1", port), Handler)
        self.port = self.server.server_address[1]
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def stop(self):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join(timeout=5)


class Clock:
    def __init__(self):
        self.now = 1000.0

    def __call__(self):
        return self.now


def tweet(id_, text, *, photos=0, keyword=False):
    media = SimpleNamespace(photos=[object()] * photos) if photos else None
    return SimpleNamespace(id=id_, date=BASE, rawContent=text, media=media, keyword=keyword)


KEYWORD_TEXT = tweet(1, "新刊のことは忘れて今日はラーメンを食べた", keyword=True)
IMAGE_POST = tweet(2, "今日のごはんの写真です。おいしかった", photos=1)


def select(gate):
    return asyncio.run(gate.select([KEYWORD_TEXT, IMAGE_POST], is_keyword=lambda t: t.keyword,
                                   event_name="テスト祭", event_date="2026-12-31"))


@pytest.fixture
def rig(tmp_path):
    client_class = decision_client._import_client_class(ROOT)
    if client_class is None:
        pytest.skip("vendor/aoitalk_decision が同梱されていない配布形態")
    from aoitalk_decision.config import Settings
    from aoitalk_decision.gateway import GatewayClient
    from aoitalk_decision.providers.base import Provider, Result

    standalone_calls = []

    class RecordingRoute(Provider):
        name, external, needs_key = "jev", False, False

        def enabled(self, settings):
            return True

        def send(self, call):
            standalone_calls.append(call.request_id)
            return Result(model="standalone-fixture", answers={QUESTION_ID: answer("catalog")})

    gateway = FakeGateway()
    key_file = tmp_path / "event-autopin.key"
    key_file.write_text(TOKEN, encoding="ascii")
    env = {"AOITALK_DECISION_STATE_DIR": str(tmp_path / "state"),
           "AOITALK_DECISION_GATEWAY_DIR": str(tmp_path / "gateway")}
    clock = Clock()
    (tmp_path / "decision.config.json").write_text(json.dumps({"decision": {"gateway": {
        "enabled": True, "url": f"http://127.0.0.1:{gateway.port}", "token_file": str(key_file)}}}), encoding="utf-8")

    def factory(app_id, config=None):
        settings = Settings.load(config, env)
        return client_class(app_id, config, env=env, providers=[RecordingRoute()],
                            gateway=GatewayClient(settings, app_id, clock=clock))

    def build():
        return decision_client.create_catalog_post_gate(tmp_path, environ={}, client_factory=factory)

    holder = {"gateway": gateway}
    yield build, holder, standalone_calls, clock, tmp_path
    try:
        holder["gateway"].stop()
    except Exception:
        pass


def test_running_gateway_drops_only_text_negative_and_keeps_the_image_post(rig):
    build, holder, standalone_calls, _, tmp_path = rig
    selection = select(build())
    assert selection.pool == []  # 本文だけの強い否定は除外
    assert [t.id for t in selection.image_only((), 5)] == [2]  # 本文の否定だけで画像付きを落とさない
    assert selection.counts["dropped_negative"] == 1 and standalone_calls == []
    path, authorization, body = holder["gateway"].requests[0]
    assert path == "/api/decision-gateway/v1/decide" and authorization == "Bearer " + TOKEN
    assert body["app_id"] == "event-autopin" and body["purpose_id"] == PURPOSE_ID
    assert set(body["state"]) == {"text", "posted_at", "event_name", "event_date"}
    log_text = "".join(p.read_text(encoding="utf-8") for p in (tmp_path / "state" / "logs").glob("*.jsonl"))
    assert '"route":"41"' in log_text.replace(" ", "")
    assert "ラーメン" not in log_text and TOKEN not in log_text  # 本文・資格情報は秘匿ログへ書かれない


@pytest.mark.parametrize("status,reason", [
    ("denied", "purpose_not_registered"), ("quota", "quota_exhausted"),
    ("cooldown", "cooldown"), ("unavailable", "no_route"), ("invalid", "invalid_response"),
])
def test_gateway_refusal_or_outage_keeps_candidates_and_is_never_routed_around(rig, status, reason):
    build, holder, standalone_calls, _, _ = rig
    holder["gateway"].reply = envelope(status, reason=reason)
    selection = select(build())
    assert [t.id for t in selection.pool] == [1]  # 障害は否定ではない。従来のキーワード候補のまま
    assert [t.id for t in selection.image_only((), 5)] == [2]
    assert selection.counts["unknown"] == 2 and selection.counts["dropped_negative"] == 0
    assert standalone_calls == []  # 41の拒否・枠超過を単体経路で迂回しない


@pytest.mark.parametrize("http_status", [401, 403])
def test_rejected_credential_is_an_outage_without_standalone_bypass(rig, http_status):
    build, holder, standalone_calls, _, _ = rig
    holder["gateway"].http_status = http_status
    holder["gateway"].reply = {"error": "rejected"}
    selection = select(build())
    assert [t.id for t in selection.pool] == [1] and standalone_calls == []


def test_local_model_negative_through_gateway_does_not_drop(rig):
    build, holder, _, _, _ = rig
    holder["gateway"].reply = envelope(provider="torchcast")
    selection = select(build())
    assert [t.id for t in selection.pool] == [1] and selection.counts["dropped_negative"] == 0


def test_absent_gateway_uses_standalone_and_returns_to_gateway_after_recovery(rig):
    build, holder, standalone_calls, clock, _ = rig
    gate = build()
    assert select(gate).pool == [] and standalone_calls == []
    port = holder["gateway"].port
    holder["gateway"].stop()  # 41停止
    clock.now += 60  # 健全性キャッシュ（成功15秒）の期限切れ
    assert [t.id for t in select(gate).pool] == [1, 2]  # 単体経路の肯定で継続
    assert len(standalone_calls) == 2
    holder["gateway"] = FakeGateway(port)  # 41復帰
    clock.now += 10  # 不在キャッシュ（3秒）の期限切れ
    assert select(gate).pool == []  # 次の呼び出しから自動で41へ戻る
    assert len(standalone_calls) == 2 and len(holder["gateway"].requests) == 2


def test_missing_credential_means_absent_and_standalone_works_alone(rig, tmp_path):
    build, holder, standalone_calls, _, _ = rig
    (tmp_path / "event-autopin.key").unlink()  # 41未導入（資格情報なし）= 単体動作
    assert [t.id for t in select(build()).pool] == [1, 2]
    assert len(standalone_calls) == 2 and holder["gateway"].requests == []
