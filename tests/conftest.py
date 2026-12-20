"""テスト共通設定。

外部API（OpenAI/Gemini/xAI）は決して叩かない。
ネットワークが必要なモジュールは各テストでmockする。
"""

from __future__ import annotations

import os
import sys
from pathlib import Path

# src/ をimport可能にするため、プロジェクトルートをsys.pathに追加
_PROJECT_ROOT = Path(__file__).resolve().parent.parent
if str(_PROJECT_ROOT) not in sys.path:
    sys.path.insert(0, str(_PROJECT_ROOT))


import pytest


@pytest.fixture(autouse=True)
def _no_real_grok_rescue(monkeypatch):
    """単体テストでは実際のgrok.exeを起動しない(Grok再探索段は各テストで差し替える)。"""
    monkeypatch.setenv("EVENT_AUTOPIN_DISABLE_GROK_RESCUE", "1")


@pytest.fixture(autouse=True)
def _no_real_decision_gate(monkeypatch):
    """単体テストでは41や外部の判断経路へ接続しない(ゲートのテストは偽クライアントを注入する)。"""
    monkeypatch.setenv("EVENT_AUTOPIN_DECISION_GATE", "0")


@pytest.fixture(autouse=True)
def _isolated_decision_profile(monkeypatch, tmp_path_factory):
    """USERPROFILE/LOCALAPPDATA が無い実行環境でも実クライアントの構築試験が
    実ユーザーのプロファイルを参照しないよう、未設定のものだけ一時領域へ向ける。"""
    if os.environ.get("USERPROFILE") and os.environ.get("LOCALAPPDATA"):
        return
    home = tmp_path_factory.mktemp("profile")
    if not os.environ.get("USERPROFILE"):
        monkeypatch.setenv("USERPROFILE", str(home))
    if not os.environ.get("LOCALAPPDATA"):
        monkeypatch.setenv("LOCALAPPDATA", str(home / "AppData" / "Local"))
