"""src.commands.desktop_bridge のテスト。

Tauri → Python サブプロセス呼び出しの入り口。引数/payload解釈と
コマンド組立ロジックを中心に検証する（subprocess実行は検証しない）。
"""

from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import subprocess
import sys
import threading
import zipfile
from pathlib import Path

import pytest

from src.commands.desktop_bridge import (
    _build_extract_command,
    _build_main_config,
    _bounded_diagnostic_stream,
    _hidden_process_options,
    _pipeline_diagnostic_fields,
    _aggregate_twitter_processing_results,
    _extract_twitter_processing_result,
    _job_create_mobile_zip,
    _job_reprocess_circle_from_image,
    _job_reprocess_circle_from_post,
    _job_run_main_pipeline,
    _job_run_multi_main_pipeline,
    _job_parse_site_preview,
    _merge_multi_event_outputs,
    _payload_url_list,
    _job_auto_place_map_pins,
    _run_main_process,
    _safe_diagnostic_text,
    _safe_config_for_result,
    _job_validate_mobile_json,
    _load_payload,
    run_job,
)
from src.utils.reprocess_deadline import ReprocessDeadlineExceeded


def test_bridge_ping_does_not_import_analysis_clients():
    # 他テストが読み込んだモジュールの影響を避け、実際の起動時と同じ状態で調べる。
    code = """
import sys
from src.commands.desktop_bridge import run_job
assert run_job("ping", {})["status"] == "ok"
assert not {"src.utils.llm_client", "src.utils.downloader", "src.utils.cookie_loader"} & sys.modules.keys()
from src.utils import setup_logger
from src.utils.logger import setup_logger as original
assert setup_logger is original
"""
    subprocess.run(
        [sys.executable, "-B", "-c", code],
        cwd=Path(__file__).resolve().parents[2],
        check=True,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )


def test_site_preview_passes_known_event_name_into_generic_adapter_config(tmp_path, monkeypatch):
    from src.adapters import adapter_factory
    from src.models import Event, SiteType
    from src.utils import cookie_loader, downloader, llm_client, pattern_manager

    captured = {}

    class FakeDownloader:
        def __init__(self, **_kwargs):
            self.session = object()

        def fetch_content(self, _url):
            return "<html><title>Synthetic fixture</title></html>"

    class FakeLLMClient:
        def __init__(self, **_kwargs):
            pass

    class FakeAdapter:
        def __init__(self, site_config):
            captured["site_type"] = site_config.site_type
            captured["event_name"] = site_config.event_name

        def extract_event_info(self, _soup):
            return Event(name=captured["event_name"], url="http://fixture.invalid/events/")

        def extract_circles(self, _soup):
            return []

    monkeypatch.setattr("dotenv.load_dotenv", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(
        adapter_factory.AdapterFactory,
        "detect_site_type",
        staticmethod(lambda _url: SiteType.CUSTOM),
    )
    monkeypatch.setattr(
        adapter_factory.AdapterFactory,
        "create_adapter",
        staticmethod(lambda site_config, *_args, **_kwargs: FakeAdapter(site_config)),
    )
    monkeypatch.setattr(downloader, "Downloader", FakeDownloader)
    monkeypatch.setattr(cookie_loader, "load_cookies_for_url", lambda *_args, **_kwargs: None)
    monkeypatch.setattr(llm_client, "LLMClient", FakeLLMClient)
    monkeypatch.setattr(pattern_manager, "PatternManager", lambda: object())

    result = _job_parse_site_preview(
        {
            "project_root": str(tmp_path),
            "url": "http://fixture.invalid/events/",
            "event_name": "Synthetic QA Event",
        }
    )

    assert result["status"] == "ok"
    assert captured == {"site_type": SiteType.CUSTOM, "event_name": "Synthetic QA Event"}


def test_twitter_processing_resultをstderrマーカーから復元できる():
    result = _extract_twitter_processing_result(
        [
            "通常ログ",
            'TWITTER_PROCESSING_RESULT={"status":"failed","failed_count":2}',
        ]
    )

    assert result == {"status": "failed", "failed_count": 2}


def test_複数イベントのTwitter成功と失敗を部分結果に集約できる():
    result = _aggregate_twitter_processing_results(
        [
            {
                "twitter_processing": {
                    "status": "ok",
                    "target_count": 2,
                    "processed_count": 2,
                    "failed_count": 0,
                    "invalid_url_count": 1,
                    "raw_timeline_post_count": 12,
                    "ai_checked_post_count": 4,
                    "saved_item_count": 2,
                    "target_outcomes": [{"fetch_outcome": "no_catalog_found"}],
                }
            },
            {
                "twitter_processing": {
                    "status": "failed",
                    "target_count": 3,
                    "processed_count": 0,
                    "failed_count": 3,
                    "invalid_url_count": 0,
                    "raw_timeline_post_count": 7,
                    "rate_limited_count": 3,
                    "target_outcomes": [{"fetch_outcome": "rate_limited"}],
                    "reason": "twscrape error",
                }
            },
        ]
    )

    assert result == {
        "status": "partial",
        "target_count": 5,
        "processed_count": 2,
        "failed_count": 3,
        "invalid_url_count": 1,
        "raw_timeline_post_count": 19,
        "ai_checked_post_count": 4,
        "saved_item_count": 2,
        "rate_limited_count": 3,
        "target_outcomes": [
            {"fetch_outcome": "no_catalog_found", "source_result_index": 0},
            {"fetch_outcome": "rate_limited", "source_result_index": 1},
        ],
        "reason": "twscrape error",
    }


def test_main_subprocess_retains_large_twitter_result_outside_log_limit(tmp_path, capsys):
    results = [{"fetch_outcome": "empty_period", "target_ordinal": i} for i in range(70)]
    summary = {
        "status": "partial",
        "target_outcomes": results,
        "ai_checked_post_count": 3,
        "saved_item_count": 2,
        "reason": "token=" + "fixture-value",
    }
    marker = "TWITTER_PROCESSING_RESULT="
    fixture_script = tmp_path / "main.py"
    fixture_script.write_text(
        "import sys\n"
        f"print({(marker + json.dumps(summary))!r}, file=sys.stderr)\n"
        "for _ in range(15):\n    print('x' * 1900, file=sys.stderr)\n",
        encoding="utf-8",
    )
    output_dir = tmp_path / "out"
    output_dir.mkdir()
    previous_coordinates = output_dir / "coordinate_generation_summary.json"
    previous_coordinates.write_text('{"status":"success"}', encoding="utf-8")

    result = _run_main_process(
        tmp_path, fixture_script, {"output_dir": str(output_dir)}, {}, tmp_path / "run"
    )

    assert result["status"] == "partial"
    assert result["returncode"] == 0
    assert result["diagnostic"]["failure_stage"] == "twitter_post_processing"
    assert result["diagnostic"]["stderr_truncated"] is True
    assert result["twitter_processing"] == {**summary, "reason": "token=<redacted>"}
    assert result["coordinate_generation"] == {"status": "not_requested", "attempted": 0}
    assert previous_coordinates.is_file()
    assert marker not in capsys.readouterr().err


@pytest.mark.parametrize("failure", ["twitter_post_processing", "coordinate_generation"])
def test_multi_pipeline_commits_successful_source_data_with_partial_result(tmp_path, monkeypatch, failure):
    urls = ["https://first.example.test/event", "https://second.example.test/event"]

    def run_source(_root, _main, config, _payload, _run_dir):
        first = config["url"] == urls[0]
        out = Path(config["output_dir"])
        out.mkdir(parents=True)
        (out / "event.json").write_text(
            json.dumps({"event": {"name": "first" if first else "second"}, "circles": [
                {"name": "processed" if first else "preserved", "space": "A-01"},
            ]}),
            encoding="utf-8",
        )
        twitter_failed = not first and failure == "twitter_post_processing"
        coordinate_failed = not first and failure == "coordinate_generation"
        return {
            "status": "ok" if first else "error",
            "returncode": 0 if first else 1,
            "diagnostic": {"failure_stage": None if first else failure},
            "twitter_processing": {
                "status": "failed" if twitter_failed else "ok",
                "raw_timeline_post_count": 4 if first else 2,
                "saved_item_count": 1 if first else 0,
            },
            "coordinate_generation": {
                "status": "failed" if coordinate_failed else "success",
                "attempted": 1,
                "succeeded": int(not coordinate_failed),
                "failed": int(coordinate_failed),
                "total_unresolved": 1 if coordinate_failed else 0,
            },
        }

    monkeypatch.setattr("src.commands.desktop_bridge._run_main_process", run_source)
    final = tmp_path / "final"
    result = _job_run_multi_main_pipeline(
        {"url": urls[0], "urls": urls, "output_dir": str(final)}, tmp_path, tmp_path / "main.py", urls
    )

    assert result["status"] == "partial"
    assert result["merged_circle_count"] == 2
    assert result["twitter_processing"]["raw_timeline_post_count"] == 6
    assert result["twitter_processing"]["saved_item_count"] == 1
    assert result["twitter_processing"]["status"] == ("partial" if failure == "twitter_post_processing" else "ok")
    assert result["coordinate_generation"]["status"] == ("partial" if failure == "coordinate_generation" else "success")
    saved = json.loads((final / "event.json").read_text(encoding="utf-8"))
    assert [item["name"] for item in saved["circles"]] == ["processed", "preserved"]
    assert saved["metadata"]["twitter_processing"] == result["twitter_processing"]
    assert saved["metadata"]["coordinate_generation"] == result["coordinate_generation"]


def test_ocr診断はパスとsecretを除去してbridgeエラーへ返す(tmp_path: Path, monkeypatch):
    event_dir = tmp_path / "event"
    event_dir.mkdir()
    event_json = event_dir / "event.json"
    event_json.write_text(
        json.dumps({"event": {"name": "診断テスト"}, "circles": []}, ensure_ascii=False),
        encoding="utf-8",
    )
    map_image = event_dir / "map_01.png"
    map_image.write_bytes(b"not-an-image")
    coordinate_json = event_dir / "coordinates_map_1.json"
    private_windows_path = "C:" + "\\private\\model"
    private_venv_path = "C:" + "\\private\\venv\\python.exe"
    private_posix_path = "/" + "home/private/runner.py"
    fake_secret = "sk-" + "abc1234567890123"
    coordinate_json.write_text(
        json.dumps(
            {
                "ocr_diagnostics": {
                    "error": {
                        "code": "runner_failed",
                        "message": f"runner failed at {private_windows_path}",
                        "returncode": 2,
                        "stderr": f"API_KEY={fake_secret} {private_venv_path}",
                        "stdout": f"trace {private_posix_path}",
                    },
                    "last_run": {
                        "model": "org/model",
                        "revision": "abc123",
                        "device": "cuda",
                        "strategy": "small_digits",
                        "image": str(map_image),
                    },
                    "config": {
                        "model": "org/model",
                        "model_path": str(tmp_path / "private-model"),
                        "venv_path": str(tmp_path / "private-venv"),
                        "hf_home": str(tmp_path / "private-cache"),
                        "device": "cuda",
                    },
                }
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )

    def fail_with_artifact(**kwargs):
        Path(kwargs["output_json_path"]).write_text(
            json.dumps(
                {
                    "status": "failed",
                    "stage": "ocr",
                    "error": {"code": "runner_failed", "message": "runner failed"},
                    "ocr": {"attempted": True, "runner_started": True},
                    "ocr_diagnostics": {
                        "error": {
                            "code": "runner_failed",
                            "message": f"runner failed at {private_windows_path}",
                            "returncode": 2,
                            "stderr": f"API_KEY={fake_secret} {private_venv_path}",
                            "stdout": f"trace {private_posix_path}",
                        },
                        "last_run": {
                            "model": "org/model",
                            "revision": "abc123",
                            "device": "cuda",
                            "strategy": "small_digits",
                            "image": str(map_image),
                        },
                        "config": {
                            "model": "org/model",
                            "model_path": str(tmp_path / "private-model"),
                            "venv_path": str(tmp_path / "private-venv"),
                            "hf_home": str(tmp_path / "private-cache"),
                            "device": "cuda",
                        },
                    },
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        return None

    monkeypatch.setattr(
        "src.space_locator.generate_coordinates_from_map",
        fail_with_artifact,
    )
    result = _job_auto_place_map_pins(
        {
            "event_json": str(event_json),
            "map_image": str(map_image),
            "map_number": 1,
            "ocr_config": {"model": "org/model", "device": "cuda"},
        }
    )

    assert result["status"] == "error"
    diagnostics = result["ocr_diagnostics"]
    assert diagnostics["error_code"] == "runner_failed"
    assert diagnostics["returncode"] == 2
    assert diagnostics["model"] == "org/model"
    assert diagnostics["device"] == "cuda"
    assert diagnostics["venv"] == {"configured": True}
    assert diagnostics["paths_redacted"] is True
    encoded = json.dumps(result, ensure_ascii=False)
    assert str(tmp_path) not in encoded
    assert fake_secret not in encoded
    assert "<redacted>" in encoded
    assert "<path>" in encoded


def test_safe_diagnostic_text_keeps_actionable_error_without_secrets():
    fake_secret = "abc" + "123"
    private_windows_path = "C:" + "\\ocr\\python.exe"
    value = _safe_diagnostic_text(
        f"CUDA unavailable; token={fake_secret}; see {private_windows_path}"
    )
    assert "CUDA unavailable" in value
    assert "abc123" not in value
    assert private_windows_path not in value


def _write_coordinate_test_event(tmp_path: Path) -> Path:
    event_json = tmp_path / "event.json"
    event_json.write_text(
        json.dumps(
            {
                "event": {"maps": [{"map_number": 1, "filename": "map_01.png"}]},
                "circles": [{"name": "one", "space": "A-01"}],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    return event_json


def test_auto_place_map_pins_missing_venv_keeps_structured_diagnostics(
    tmp_path: Path, monkeypatch
):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )
    private_venv = "C:" + "\\private\\ocr-venv"

    def fail_resolve(_venv_override=None):
        raise RuntimeError("OCR venv missing at " + private_venv)

    monkeypatch.setattr("src.space_locator.ocr_engine._resolve_ocr_python", fail_resolve)
    result = run_job(
        "auto_place_map_pins",
        {
            "event_json": str(event_json),
            "map_image": str(map_image),
            "map_number": 1,
            "ocr_config": {
                "model": "org/model",
                "device": "cuda",
                "venv_path": private_venv,
            },
        },
    )

    assert result["status"] == "error"
    diagnostics = result["ocr_diagnostics"]
    assert diagnostics["error_code"] == "venv_missing"
    assert diagnostics["model"] == ""
    assert diagnostics["device"] == ""
    assert diagnostics["venv"]["configured"] is None
    assert diagnostics["attempted"] is True
    assert diagnostics["runner_started"] is False
    assert "セットアップ" in diagnostics["recovery_hint"]
    encoded = json.dumps(result, ensure_ascii=False)
    assert private_venv not in encoded
    assert "<path>" in encoded
    assert (tmp_path / "coordinates_map_1.json").exists()


def test_auto_place_map_pins_image_read_exception_reaches_gui_recovery_hint(tmp_path: Path):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = tmp_path / "map_01.png"
    map_image.write_bytes(b"not-a-readable-image")

    result = run_job(
        "auto_place_map_pins",
        {
            "event_json": str(event_json),
            "map_image": str(map_image),
            "map_number": 1,
            "ocr_config": {"model": "org/model", "device": "cuda"},
        },
    )

    assert result["status"] == "error"
    diagnostics = result["ocr_diagnostics"]
    assert diagnostics["error_code"] == "image_read_failed"
    assert "画像" in diagnostics["recovery_hint"]
    assert result["stage"] == "input"
    assert diagnostics["model"] == ""
    assert diagnostics["device"] == ""
    assert diagnostics["venv"]["configured"] is None
    assert diagnostics["attempted"] is True
    assert diagnostics["runner_started"] is False
    encoded = json.dumps(result, ensure_ascii=False)
    assert str(map_image) not in encoded
    assert diagnostics["paths_redacted"] is True
    assert (tmp_path / "coordinates_map_1.json").exists()


def test_auto_place_map_pins_does_not_reuse_stale_failure_artifact(
    tmp_path: Path, monkeypatch
):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )
    stale = tmp_path / "coordinates_map_1.json"
    stale.write_text(
        json.dumps(
            {
                "status": "failed",
                "stage": "ocr",
                "error": {"code": "runner_failed", "message": "stale"},
                "ocr": {"attempted": True, "runner_started": True},
            }
        ),
        encoding="utf-8",
    )
    monkeypatch.setattr(
        "src.space_locator.generate_coordinates_from_map",
        lambda **_kwargs: None,
    )
    result = _job_auto_place_map_pins(
        {
            "event_json": str(event_json),
            "map_image": str(map_image),
            "map_number": 1,
        }
    )

    assert result["status"] == "error"
    assert result["error_code"] == "coordinate_diagnostic_missing"
    assert result["coordinate_generation"]["stage"] == "output"
    assert result["ocr"]["attempted"] is False
    published = json.loads(stale.read_text(encoding="utf-8"))
    assert published["error"]["code"] == "coordinate_diagnostic_missing"


@pytest.mark.parametrize(
    ("input_kind", "expected_code"),
    [
        ("missing_event", "event_json_missing"),
        ("invalid_event", "event_json_invalid"),
        ("missing_map", "map_image_missing"),
    ],
)
def test_auto_place_map_pins_input_failure_invalidates_stale_artifacts(
    tmp_path: Path, input_kind: str, expected_code: str
):
    event_json = tmp_path / "event.json"
    if input_kind == "missing_event":
        pass
    elif input_kind == "invalid_event":
        event_json.write_text("{", encoding="utf-8")
    else:
        event_json = _write_coordinate_test_event(tmp_path)

    summary = tmp_path / "coordinate_generation_summary.json"
    stale = tmp_path / "coordinates_map_1.json"
    summary.write_text(
        json.dumps(
            {
                "status": "failed",
                "stage": "ocr",
                "error": {"code": "stale_previous_run", "message": "stale"},
            }
        ),
        encoding="utf-8",
    )
    stale.write_text(
        json.dumps(
            {
                "status": "failed",
                "stage": "ocr",
                "error": {"code": "stale_previous_run", "message": "stale"},
            }
        ),
        encoding="utf-8",
    )
    other_map = tmp_path / "coordinates_map_2.json"
    other_map.write_text(
        json.dumps({"status": "success", "complete_grid": []}), encoding="utf-8"
    )

    result = _job_auto_place_map_pins(
        {
            "event_json": str(event_json),
            "map_number": 1,
        }
    )

    assert result["status"] == "error"
    assert result["error_code"] == expected_code
    assert result["coordinate_generation"]["stage"] == "input"
    assert result["ocr"]["attempted"] is False
    # Canonical map artifact is atomically replaced by this input failure;
    # summary is invalidated so neither path can expose the prior OCR result.
    assert not summary.exists()
    published = json.loads(stale.read_text(encoding="utf-8"))
    assert published["error"]["code"] == expected_code
    assert published["stage"] == "input"
    assert other_map.exists()


def test_auto_place_map_pins_event_catalog_failure_keeps_ocr_unattempted(
    tmp_path: Path, monkeypatch
):
    event_json = tmp_path / "event.json"
    event_json.write_text(
        json.dumps(
            {
                "event": {
                    "maps": [
                        {"map_number": 1, "filename": "map_01.png"},
                        {"map_number": 2, "filename": "map_02.png"},
                    ]
                },
                "circles": [{"space": "A-01"}, {"space": "B-01", "map_number": 2}],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    map_image = tmp_path / "map_01.png"
    map_image.write_bytes(
        (Path(__file__).resolve().parents[1] / "fixtures" / "unlimited_ocr_pin_center" / "map_01.png").read_bytes()
    )

    def fail_catalog(**kwargs):
        Path(kwargs["output_json_path"]).write_text(
            json.dumps(
                {
                    "status": "failed",
                    "stage": "event_catalog",
                    "error": {
                        "code": "event_catalog_empty",
                        "message": "対象マップに割り当て可能なスペースがありません",
                    },
                    "map_number": 1,
                    "event_catalog": {
                        "requested_map_number": 1,
                        "circle_count": 2,
                        "space_blank_count": 0,
                        "space_unparseable_count": 0,
                        "map_mismatch_excluded_count": 1,
                        "map_unassigned_excluded_count": 1,
                        "target_space_count": 0,
                    },
                    "ocr": {"attempted": False, "runner_started": False},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        return None

    monkeypatch.setattr("src.space_locator.generate_coordinates_from_map", fail_catalog)
    result = _job_auto_place_map_pins(
        {"event_json": str(event_json), "map_image": str(map_image), "map_number": 1}
    )
    assert result["error_code"] == "event_catalog_empty"
    assert result["stage"] == "event_catalog"
    assert result["ocr"]["attempted"] is False
    assert result["ocr_diagnostics"]["venv"]["configured"] is None


def test_auto_place_map_pins_returns_patches_without_writing_event_json(tmp_path: Path, monkeypatch):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )
    original = json.loads(event_json.read_text(encoding="utf-8"))

    monkeypatch.setattr(
        "src.space_locator.generate_coordinates_from_map",
        lambda **_kwargs: {
            "complete_grid": [
                {"space_id": "A01", "x": 10, "y": 20, "normalized_x": 0.1, "normalized_y": 0.2}
            ],
            "calibration": {"applied": False, "points": 0, "mode": "disabled"},
            "ocr_diagnostics": {},
        },
    )

    result = _job_auto_place_map_pins(
        {"event_json": str(event_json), "map_image": str(map_image), "map_number": 1}
    )

    assert result["status"] == "ok"
    assert result["updated_count"] == 1
    assert result["circle_patches"][0]["changes"] == {"pin_x": 0.1, "pin_y": 0.2}
    assert json.loads(event_json.read_text(encoding="utf-8")) == original


def test_auto_place_map_pins_zero_updates_returns_no_matching_error(tmp_path: Path, monkeypatch):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )
    original = json.loads(event_json.read_text(encoding="utf-8"))

    monkeypatch.setattr(
        "src.space_locator.generate_coordinates_from_map",
        lambda **_kwargs: {"complete_grid": [{"space_id": "Z99", "x": 10, "y": 20, "normalized_x": 0.1, "normalized_y": 0.2}]},
    )

    result = _job_auto_place_map_pins(
        {"event_json": str(event_json), "map_image": str(map_image), "map_number": 1}
    )

    assert result["status"] == "error"
    assert result["error_code"] == "no_matching_circles"
    assert result["updated_count"] == 0
    assert result["circle_patches"] == []
    assert json.loads(event_json.read_text(encoding="utf-8")) == original


def test_auto_place_map_pins_generator_exception_is_structured(tmp_path: Path, monkeypatch):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )

    def explode(**_kwargs):
        raise RuntimeError("generator exploded")

    monkeypatch.setattr("src.space_locator.generate_coordinates_from_map", explode)
    result = _job_auto_place_map_pins(
        {"event_json": str(event_json), "map_image": str(map_image), "map_number": 1}
    )

    assert result["status"] == "error"
    assert result["error_code"] == "coordinate_generation_internal"
    assert result["stage"] == "internal"
    published = json.loads((tmp_path / "coordinates_map_1.json").read_text(encoding="utf-8"))
    assert published["error"]["code"] == "coordinate_generation_internal"


def test_auto_place_map_pins_update_exception_is_structured(tmp_path: Path, monkeypatch):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )

    monkeypatch.setattr(
        "src.space_locator.generate_coordinates_from_map",
        lambda **_kwargs: {
            "complete_grid": [{"space_id": "A01", "x": 1, "y": 2}],
            "ocr_diagnostics": {},
        },
    )

    class ExplodingUpdater:
        def build_coordinate_patches(self, **_kwargs):
            raise RuntimeError("updater exploded")

    monkeypatch.setattr("src.space_locator.json_updater.JSONUpdater", ExplodingUpdater)
    result = _job_auto_place_map_pins(
        {"event_json": str(event_json), "map_image": str(map_image), "map_number": 1}
    )

    assert result["status"] == "error"
    assert result["error_code"] == "coordinate_update_failed"
    assert result["stage"] == "update"
    published = json.loads((tmp_path / "coordinates_map_1.json").read_text(encoding="utf-8"))
    assert published["error"]["code"] == "coordinate_update_failed"


def test_auto_place_map_pins_parallel_runs_keep_run_local_diagnostics(
    tmp_path: Path, monkeypatch
):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )
    barrier = threading.Barrier(2)
    lock = threading.Lock()
    run_codes: dict[str, str] = {}

    def parallel_failure(**kwargs):
        output_path = str(kwargs["output_json_path"])
        with lock:
            code = f"parallel_failure_{len(run_codes) + 1}"
            run_codes[output_path] = code
        barrier.wait(timeout=5)
        Path(output_path).write_text(
            json.dumps(
                {
                    "status": "failed",
                    "stage": "ocr",
                    "error": {"code": code, "message": code},
                    "ocr": {"attempted": True, "runner_started": True},
                }
            ),
            encoding="utf-8",
        )
        return None

    monkeypatch.setattr("src.space_locator.generate_coordinates_from_map", parallel_failure)
    payload = {
        "event_json": str(event_json),
        "map_image": str(map_image),
        "map_number": 1,
    }
    with ThreadPoolExecutor(max_workers=2) as executor:
        responses = list(
            executor.map(
                _job_auto_place_map_pins,
                (dict(payload), dict(payload)),
            )
        )

    assert sorted(response["error_code"] for response in responses) == [
        "parallel_failure_1",
        "parallel_failure_2",
    ]
    assert all(response["stage"] == "ocr" for response in responses)
    assert not list(tmp_path.glob(".coordinates_map_*.json"))


def test_auto_place_map_pins_error_object_drops_unknown_debug_fields(
    tmp_path: Path, monkeypatch
):
    event_json = _write_coordinate_test_event(tmp_path)
    map_image = (
        Path(__file__).resolve().parents[1]
        / "fixtures"
        / "unlimited_ocr_pin_center"
        / "map_01.png"
    )
    secret = "sk-secret-value"
    private_path = "C:" + "\\Users\\secret\\trace.log"

    def failure_with_debug(**kwargs):
        Path(kwargs["output_json_path"]).write_text(
            json.dumps(
                {
                    "status": "failed",
                    "stage": "ocr",
                    "error": {
                        "code": "runner_failed",
                        "message": "runner failed",
                        "debug": private_path,
                        "token": secret,
                    },
                    "ocr": {"attempted": True, "runner_started": True},
                }
            ),
            encoding="utf-8",
        )
        return None

    monkeypatch.setattr(
        "src.space_locator.generate_coordinates_from_map", failure_with_debug
    )
    result = _job_auto_place_map_pins(
        {"event_json": str(event_json), "map_image": str(map_image), "map_number": 1}
    )

    error = result["coordinate_generation"]["error"]
    assert error == {"code": "runner_failed", "message": "runner failed"}
    encoded = json.dumps(result, ensure_ascii=False)
    assert private_path not in encoded
    assert secret not in encoded


class TestLoadPayload:
    def test_インラインJSONをパースできる(self):
        ns = argparse.Namespace(payload=None, payload_json='{"foo": "bar"}')
        assert _load_payload(ns) == {"foo": "bar"}

    def test_ファイルから読み込める(self, tmp_path: Path):
        payload_file = tmp_path / "payload.json"
        payload_file.write_text('{"url": "https://example.com"}', encoding="utf-8")
        ns = argparse.Namespace(payload=str(payload_file), payload_json=None)
        assert _load_payload(ns) == {"url": "https://example.com"}

    def test_両方指定はエラー(self):
        ns = argparse.Namespace(payload="a", payload_json="{}")
        with pytest.raises(ValueError, match="cannot be used together"):
            _load_payload(ns)

    def test_存在しないファイルはFileNotFoundError(self, tmp_path: Path):
        ns = argparse.Namespace(
            payload=str(tmp_path / "missing.json"), payload_json=None
        )
        with pytest.raises(FileNotFoundError):
            _load_payload(ns)

    def test_両方未指定は空ディクト(self):
        ns = argparse.Namespace(payload=None, payload_json=None)
        assert _load_payload(ns) == {}


class TestBuildExtractCommand:
    def test_必須項のみでコマンドを組み立てる(self):
        cmd = _build_extract_command(
            {"event_file": "event.json", "event_date": "2026-03-29"}
        )
        assert cmd[0] == sys.executable
        assert cmd[1:4] == ["-m", "src.commands.extract_twitter_catalogs", "event.json"]
        assert "--event-date" in cmd
        assert "2026-03-29" in cmd

    def test_オプションを全て追加する(self):
        cmd = _build_extract_command(
            {
                "event_file": "e.json",
                "event_date": "2026-03-29",
                "output_dir": "/tmp/out",
                "days_before": 7,
                "days_after": 3,
                "backup": True,
            }
        )
        assert "--output-dir" in cmd and "/tmp/out" in cmd
        assert "--days-before" in cmd and "7" in cmd
        assert "--days-after" in cmd and "3" in cmd
        assert "--backup" in cmd

    def test_検索期間の空白はCLI既定値に委ねて明示ゼロは維持する(self):
        cmd = _build_extract_command(
            {"event_file": "e.json", "event_date": "2026-03-29", "days_before": " ", "days_after": 0}
        )

        assert "--days-before" not in cmd
        assert cmd[-2:] == ["--days-after", "0"]

    def test_backupがFalseならフラグは付かない(self):
        cmd = _build_extract_command(
            {"event_file": "e.json", "event_date": "2026-03-29", "backup": False}
        )
        assert "--backup" not in cmd

    def test_event_file不足はエラー(self):
        with pytest.raises(ValueError, match="event_file"):
            _build_extract_command({"event_date": "2026-03-29"})

    def test_event_date不足はエラー(self):
        with pytest.raises(ValueError, match="event_date"):
            _build_extract_command({"event_file": "e.json"})


class TestBuildMainConfig:
    def test_必須項のみでconfigを生成する(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "project_root": str(tmp_path),
            }
        )
        assert config["url"] == "https://example.com"
        assert config["models"] == ["gpt-5.6-luna"]
        assert config["enable_twitter_catalog"] is True
        assert Path(config["output_dir"]).is_absolute()

    def test_カンマ区切りモデルをリストに展開する(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "project_root": str(tmp_path),
                "model": "gpt-5-mini, gpt-5.6-terra , gemini-pro",
            }
        )
        assert config["models"] == ["gpt-5-mini", "gpt-5.6-terra", "gemini-pro"]

    def test_相対パスはproject_rootで解決される(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": "sub/out",
                "project_root": str(tmp_path),
            }
        )
        expected = str((tmp_path / "sub/out").resolve())
        assert Path(config["output_dir"]) == Path(expected)

    def test_絶対パスはそのまま使われる(self, tmp_path: Path):
        abs_dir = str((tmp_path / "abs_out").resolve())
        config = _build_main_config(
            {"url": "https://example.com", "output_dir": abs_dir}
        )
        assert config["output_dir"] == abs_dir

    def test_cookie_fileはproject_root基準で検証し絶対化される(self, tmp_path: Path):
        cookie_path = tmp_path / "cookies" / "site.txt"
        cookie_path.parent.mkdir()
        cookie_path.write_text(
            "# Netscape HTTP Cookie File\nexample.com\tFALSE\t/\tFALSE\t0\tname\tvalue\n",
            encoding="utf-8",
        )

        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "project_root": str(tmp_path),
                "cookie_file": "cookies/site.txt",
            }
        )

        assert Path(config["cookie_file"]) == cookie_path.resolve()

    def test_invalid_cookie_fileは自動検出へfallbackしない(self, tmp_path: Path):
        with pytest.raises(ValueError, match="Cookieファイル"):
            _build_main_config(
                {
                    "url": "https://example.com",
                    "output_dir": str(tmp_path / "out"),
                    "project_root": str(tmp_path),
                    "cookie_file": "cookies/not-found.txt",
                }
            )

    def test_オプションキーは空値なら省略される(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "map_url": "",
                "event_date": None,
                "debug_limit": 10,
            }
        )
        assert "map_url" not in config
        assert "event_date" not in config
        assert config["debug_limit"] == 10

    def test_url不足はエラー(self, tmp_path: Path):
        with pytest.raises(ValueError, match="url"):
            _build_main_config({"output_dir": str(tmp_path / "out")})

    def test_再処理はurlなしでもconfigを生成できる(self, tmp_path: Path):
        config = _build_main_config(
            {
                "output_dir": str(tmp_path / "out"),
                "project_root": str(tmp_path),
                "reprocess": True,
                "days_before": 14,
                "days_after": 3,
            }
        )
        assert config["url"] == ""
        assert Path(config["output_dir"]).is_absolute()
        assert config["days_before"] == 14
        assert config["days_after"] == 3

    def test_output_dir不足はエラー(self):
        with pytest.raises(ValueError, match="output_dir"):
            _build_main_config({"url": "https://example.com"})


    def test_event_name_is_preserved(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "event_name": "声音の宴6次会",
            }
        )
        assert config["event_name"] == "声音の宴6次会"

    def test_text_llm_cli_timeout_is_preserved(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "text_llm_cli_timeout": 900,
            }
        )
        assert config["text_llm_cli_timeout"] == 900

    def test_role別LLM設定がbridge_configまで届く(self, tmp_path: Path):
        payload = {
            "url": "https://example.com/list",
            "output_dir": str(tmp_path / "out"),
            "project_root": str(tmp_path),
            "site_parsing": {
                "provider": "cli:grok",
                "model": "grok-4.7",
                "effort": "high",
                "cli_model_map": {"grok": "grok-4.7"},
            },
            "oshinagaki_post": {
                "provider": "api:xai",
                "model": "grok-4.7",
                "effort": "high",
            },
        }

        config = _build_main_config(payload)

        assert config["site_parsing"] == payload["site_parsing"]
        assert config["oshinagaki_post"] == payload["oshinagaki_post"]


def test_pipeline_diagnostic_keeps_exception_tail_and_redacts_secret():
    raw = "START " + "x" * 900 + "\nTraceback (most recent call last):\nKeyError('tail')"
    value = _bounded_diagnostic_stream(raw, max_chars=240)

    assert value.startswith("START ")
    assert value.endswith("KeyError('tail')")
    assert "truncated total_chars=" in value
    assert len(value) <= 240


def test_pipeline_diagnostic_keeps_only_safe_run_event_and_auth_classification():
    fields = _pipeline_diagnostic_fields(
        {
            "url": "https://list.example.test/circles?private=1",
            "event_name": "event title",
            "event_date": "2026-11-01",
        },
        {"run_id": "run-abc"},
        1,
        "partial output",
        [
            "=== Twitter処理を開始します ===",
            "Cookieファイルからアカウントを追加: private-cookie-name.txt",
            "invalid auth_token=not-a-real-token",
            "Traceback (most recent call last): KeyError('tail')",
        ],
    )

    assert fields["diagnostic"]["run_id"] == "run-abc"
    assert fields["diagnostic"]["event"]["source_host"] == "list.example.test"
    assert fields["diagnostic"]["returncode"] == 1
    assert fields["diagnostic"]["failure_stage"] == "twitter_post_processing"
    assert fields["diagnostic"]["twitter_auth"] == {
        "state": "authentication_failure_observed",
        "configured_account_count": 1,
    }
    assert "private-cookie-name.txt" not in fields["stderr"]
    assert "not-a-real-token" not in fields["stderr"]
    assert fields["stdout"] == "partial output"


@pytest.mark.parametrize("twitter_status", ["failed", "partial"])
def test_pipeline_diagnostic_marks_twitter_stage_when_partial_run_exits_zero(
    twitter_status,
):
    fields = _pipeline_diagnostic_fields(
        {"url": "https://list.example.test/event", "event_date": "2026-11-01"},
        {"run_id": "run-partial"},
        0,
        "",
        [
            "TWITTER_PROCESSING_RESULT="
            + json.dumps(
                {
                    "status": twitter_status,
                    "target_count": 3,
                    "processed_count": 1,
                    "failed_count": 2,
                }
            )
        ],
    )

    assert fields["diagnostic"]["returncode"] == 0
    assert fields["diagnostic"]["failure_stage"] == "twitter_post_processing"

    def test_multiple_urls_are_preserved_as_sources(self, tmp_path: Path):
        payload = {
            "url": "https://one.test/list/\nhttps://two.test/list/",
            "output_dir": str(tmp_path / "out"),
        }
        config = _build_main_config(payload)
        assert config["url"] == "https://one.test/list/"
        assert config["source_urls"] == [
            "https://one.test/list/",
            "https://two.test/list/",
        ]

    def test_map_urls_are_preserved(self, tmp_path: Path):
        payload = {
            "url": "https://one.test/list/",
            "map_urls": ["https://map.test/1.png", "https://map.test/2.png"],
            "output_dir": str(tmp_path / "out"),
        }
        config = _build_main_config(payload)
        assert config["map_url"] == "https://map.test/1.png"
        assert config["map_urls"] == [
            "https://map.test/1.png",
            "https://map.test/2.png",
        ]

    def test_ocr_config_is_preserved_for_main_pipeline(self, tmp_path: Path):
        config = _build_main_config(
            {
                "url": "https://example.com",
                "output_dir": str(tmp_path / "out"),
                "ocr_config": {
                    "model": "org/custom-ocr",
                    "model_path": str(tmp_path / "model"),
                    "device": "cpu",
                    "strategy": "single",
                },
            }
        )
        assert config["ocr_config"]["model"] == "org/custom-ocr"
        assert config["ocr_config"]["model_path"] == str(tmp_path / "model")
        assert config["ocr_config"]["device"] == "cpu"
        assert config["ocr_config"]["strategy"] == "single"


def test_bridge結果のcookie_fileはbasenameを含めず固定ラベルにする(tmp_path: Path):
    cookie_path = str(tmp_path / "private" / "session.txt")
    safe = _safe_config_for_result({"url": "https://example.com", "cookie_file": cookie_path})

    assert safe["cookie_file"] == "<選択済みCookieファイル>"
    assert cookie_path not in str(safe)


def test_bridge結果のnested_ocr設定もpathとsecretを除去する(tmp_path: Path):
    model_path = str(tmp_path / "private" / "model")
    venv_path = str(tmp_path / "private" / "venv")
    hf_home = str(tmp_path / "private" / "hf-cache")
    safe = _safe_config_for_result(
        {
            "ocr_config": {
                "model_path": model_path,
                "venv_path": venv_path,
                "hf_home": hf_home,
                "device": "cuda",
                "token": "sk-secret-value",
            }
        }
    )

    encoded = json.dumps(safe, ensure_ascii=False)
    assert model_path not in encoded
    assert venv_path not in encoded
    assert hf_home not in encoded
    assert "sk-secret-value" not in encoded
    assert safe["ocr_config"]["model_path"] == "<path>"
    assert safe["ocr_config"]["token"] == "<redacted>"


def test_unlimited_ocr_doctor_uses_project_root_for_default_cache(tmp_path: Path, monkeypatch):
    from src.commands.desktop_bridge import _job_unlimited_ocr_doctor

    cache = tmp_path / "temp" / "hf_cache" / "hub" / "models--org--model"
    cache.mkdir(parents=True)
    revision = "ee63731b6461c8afcdcc7b15352e7d2ffecc2ead"
    snapshot = cache / "snapshots" / revision
    snapshot.mkdir(parents=True)
    (snapshot / "config.json").write_text("{}", encoding="utf-8")
    (snapshot / "model.safetensors").write_bytes(b"weights")
    (snapshot / "tokenizer.json").write_text("{}", encoding="utf-8")
    venv = tmp_path / "temp" / "unlimited_ocr_venv" / "Scripts"
    venv.mkdir(parents=True)
    python_path = venv / "python.exe"
    python_path.write_text("", encoding="utf-8")

    class Probe:
        returncode = 0
        stdout = "2.10.0\nTrue\n"
        stderr = ""

    monkeypatch.setattr("src.commands.desktop_bridge.subprocess.run", lambda *args, **kwargs: Probe())
    result = _job_unlimited_ocr_doctor(
        {
            "project_root": str(tmp_path),
            "ocr_config": {"model": "org/model", "device": "cuda"},
        }
    )
    assert result["ready"] is True
    assert result["model_cache"] == str(cache)


def test_unlimited_ocr_doctor_rejects_empty_local_model_directory(tmp_path: Path, monkeypatch):
    from src.commands.desktop_bridge import _job_unlimited_ocr_doctor

    model_dir = tmp_path / "model"
    model_dir.mkdir()
    venv = tmp_path / "ocr" / "Scripts"
    venv.mkdir(parents=True)
    (venv / "python.exe").write_text("", encoding="utf-8")

    class Probe:
        returncode = 0
        stdout = "2.10.0\nTrue\n"
        stderr = ""

    monkeypatch.setattr("src.commands.desktop_bridge.subprocess.run", lambda *args, **kwargs: Probe())
    result = _job_unlimited_ocr_doctor(
        {
            "project_root": str(tmp_path),
            "ocr_config": {
                "model_path": str(model_dir),
                "venv_path": str(tmp_path / "ocr"),
                "device": "cuda",
            },
        }
    )
    assert result["ready"] is False
    assert any("実ロード用ファイル" in issue for issue in result["issues"])


def test_unlimited_ocr_doctor_fails_closed_for_cuda_only_model_on_cpu(tmp_path: Path, monkeypatch):
    from src.commands.desktop_bridge import _job_unlimited_ocr_doctor

    model_dir = tmp_path / "model"
    model_dir.mkdir()
    (model_dir / "config.json").write_text("{}", encoding="utf-8")
    (model_dir / "model.safetensors").write_bytes(b"weights")
    (model_dir / "tokenizer.json").write_text("{}", encoding="utf-8")
    (model_dir / "modeling_unlimitedocr.py").write_text(
        'x.cuda(); torch.autocast("cuda")', encoding="utf-8"
    )
    venv = tmp_path / "ocr" / "Scripts"
    venv.mkdir(parents=True)
    (venv / "python.exe").write_text("", encoding="utf-8")

    class Probe:
        returncode = 0
        stdout = "2.10.0\nFalse\n"
        stderr = ""

    monkeypatch.setattr("src.commands.desktop_bridge.subprocess.run", lambda *args, **kwargs: Probe())
    result = _job_unlimited_ocr_doctor(
        {
            "project_root": str(tmp_path),
            "ocr_config": {
                "model_path": str(model_dir),
                "venv_path": str(tmp_path / "ocr"),
                "device": "cpu",
            },
        }
    )

    assert result["ready"] is False
    assert result["model_requires_cuda"] is True
    assert any("CPU実行できません" in issue for issue in result["issues"])


def test_既存イベントのTwitter再処理は複数urlでも再マージしない(tmp_path: Path):
    event_dir = tmp_path / "event"
    event_dir.mkdir()
    (event_dir / "event.json").write_text(
        json.dumps(
            {
                "event": {"name": "テストイベント", "url": ""},
                "circles": [],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )

    result = _job_run_main_pipeline(
        {
            "project_root": str(Path.cwd()),
            "output_dir": str(event_dir),
            "reprocess": True,
            "enable_twitter_catalog": True,
            "urls": ["https://example.com/a", "https://example.com/b"],
        }
    )

    assert result["status"] == "ok"
    assert result["returncode"] == 0
    assert "--reprocess" in result["command"]
    assert result.get("mode") != "multi_event"


def test_既存イベントのTwitter再処理は実在しないイベント日を拒否する(tmp_path: Path):
    event_dir = tmp_path / "event"
    event_dir.mkdir()
    (event_dir / "event.json").write_text(
        json.dumps({"event": {"name": "テスト"}, "circles": []}, ensure_ascii=False),
        encoding="utf-8",
    )

    result = _job_run_main_pipeline(
        {
            "project_root": str(Path.cwd()),
            "output_dir": str(event_dir),
            "reprocess": True,
            "event_date": "2026-02-31",
        }
    )

    assert result["status"] == "error"
    assert result["returncode"] != 0
    assert "event_date" in result["stderr"]


def test_run_main_pipeline_coordinate_invalidation_failure_is_structured(
    tmp_path: Path, monkeypatch
):
    def fail_invalidation(*_args, **_kwargs):
        raise OSError("output directory is read-only")

    monkeypatch.setattr(
        "src.commands.desktop_bridge._invalidate_coordinate_artifacts",
        fail_invalidation,
    )
    result = _job_run_main_pipeline(
        {
            "project_root": str(Path.cwd()),
            "output_dir": str(tmp_path / "event"),
            "url": "https://example.com/event",
            "map_url": "https://example.com/map.jpg",
            "regenerate_coordinates": True,
        }
    )

    assert result["status"] == "error"
    assert result["returncode"] == 1
    assert result["stage"] == "output"
    assert result["error_code"] == "coordinate_artifact_invalidation_failed"
    assert result["coordinate_generation"]["error"]["code"] == (
        "coordinate_artifact_invalidation_failed"
    )


def test_main_pipeline_stream_redaction_hides_path_and_secret(
    tmp_path: Path, monkeypatch
):
    secret = "sk-secret-value"
    private_path = "C:" + "\\Users\\private\\trace.log"

    class Stream:
        def __init__(self, lines):
            self.lines = lines

        def __iter__(self):
            return iter(self.lines)

        def read(self):
            return "".join(self.lines)

    class FakeProcess:
        returncode = 1
        pid = 1

        def __init__(self):
            self.stderr = Stream([f"token={secret} {private_path}\n"])
            self.stdout = Stream([f"stdout path={private_path}\n"])

        def poll(self):
            return self.returncode

        def wait(self, *args, **kwargs):
            return self.returncode

    monkeypatch.setattr(
        "src.commands.desktop_bridge.subprocess.Popen",
        lambda *args, **kwargs: FakeProcess(),
    )
    result = _run_main_process(
        Path.cwd(),
        Path.cwd() / "main.py",
        {"output_dir": str(tmp_path / "out")},
        {},
        tmp_path / "run",
    )

    assert result["status"] == "error"
    encoded = json.dumps(result, ensure_ascii=False)
    assert secret not in encoded
    assert private_path not in encoded
    assert "<redacted>" in encoded
    assert "<path>" in encoded


def test_bridge_subprocesses_are_hidden_on_windows():
    options = _hidden_process_options()
    if os.name == "nt":
        assert options["creationflags"] & subprocess.CREATE_NO_WINDOW
    else:
        assert options == {}


class TestMultiEventHelpers:
    def test_payload_url_list_extracts_and_deduplicates_urls(self):
        assert _payload_url_list(
            {
                "url": "https://one.test/list/\nhttps://two.test/list/",
                "urls": ["https://two.test/list/", "https://three.test/list/"],
            }
        ) == [
            "https://two.test/list/",
            "https://three.test/list/",
            "https://one.test/list/",
        ]

    def test_payload_url_list_trims_section_punctuation(self):
        assert _payload_url_list({"url": "[https://one.test/list/]"}) == [
            "https://one.test/list/"
        ]

    def test_invalid_source_leaves_existing_merged_output(self, tmp_path: Path):
        source = tmp_path / "source"
        final = tmp_path / "final"
        source.mkdir()
        final.mkdir()
        (source / "event.json").write_text("{", encoding="utf-8")
        old_event = final / "event.json"
        old_event.write_text('{"event":{"name":"previous"}}', encoding="utf-8")

        with pytest.raises(json.JSONDecodeError):
            _merge_multi_event_outputs([{"url": "https://example.test", "output_dir": source}], final)

        assert json.loads(old_event.read_text(encoding="utf-8"))["event"]["name"] == "previous"

    def test_merge_multi_event_outputs_copies_files_and_marks_sources(
        self, tmp_path: Path
    ):
        source1 = tmp_path / "source1"
        source2 = tmp_path / "source2"
        final = tmp_path / "final"
        source1.mkdir()
        source2.mkdir()
        (source1 / "cut.jpg").write_bytes(b"cut1")
        (source1 / "item.jpg").write_bytes(b"item1")
        (source2 / "cut.jpg").write_bytes(b"cut2")
        (source1 / "event.json").write_text(
            json.dumps(
                {
                    "event": {"name": "Event A", "url": "https://a.test"},
                    "circles": [
                        {
                            "name": "Circle A",
                            "circle_cut_filename": "cut.jpg",
                            "item_images": [{"path": "item.jpg", "source": "twitter"}],
                            "tags": [],
                        }
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        (source2 / "event.json").write_text(
            json.dumps(
                {
                    "event": {"name": "Event B", "url": "https://b.test"},
                    "circles": [
                        {
                            "name": "Circle B",
                            "circle_cut_filename": "cut.jpg",
                            "item_images": [],
                        }
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )

        merged = _merge_multi_event_outputs(
            [
                {"url": "https://a.test", "output_dir": str(source1)},
                {"url": "https://b.test", "output_dir": str(source2)},
            ],
            final,
            final_event_name="Joint Event",
        )

        assert merged["event"]["name"] == "Joint Event"
        assert merged["event"]["source_urls"] == ["https://a.test", "https://b.test"]
        assert len(merged["circles"]) == 2
        assert merged["circles"][0]["circle_cut_filename"] == "ev01_cut.jpg"
        assert merged["circles"][1]["circle_cut_filename"] == "ev02_cut.jpg"
        assert (final / "ev01_cut.jpg").read_bytes() == b"cut1"
        assert (final / "ev01_item.jpg").read_bytes() == b"item1"
        assert any(tag.startswith("併催:") for tag in merged["circles"][0]["tags"])

    def test_merge_multi_event_outputs_deduplicates_common_map(self, tmp_path: Path):
        source1 = tmp_path / "source1"
        source2 = tmp_path / "source2"
        final = tmp_path / "final"
        source1.mkdir()
        source2.mkdir()
        (source1 / "map_01.jpg").write_bytes(b"map1")
        (source2 / "map_01.jpg").write_bytes(b"map2")
        for source, name, circle in [
            (source1, "Event A", "Circle A"),
            (source2, "Event B", "Circle B"),
        ]:
            (source / "event.json").write_text(
                json.dumps(
                    {
                        "event": {
                            "name": name,
                            "url": "https://shared.test/map.png",
                            "maps": [
                                {
                                    "url": "https://shared.test/map.png",
                                    "filename": "map_01.jpg",
                                    "map_number": 1,
                                }
                            ],
                        },
                        "circles": [{"name": circle, "map_number": 1}],
                        "metadata": {},
                    },
                    ensure_ascii=False,
                ),
                encoding="utf-8",
            )

        merged = _merge_multi_event_outputs(
            [
                {"url": "https://a.test", "output_dir": str(source1)},
                {"url": "https://b.test", "output_dir": str(source2)},
            ],
            final,
        )

        assert len(merged["event"]["maps"]) == 1
        assert [c["map_number"] for c in merged["circles"]] == [1, 1]


class TestCreateMobileZip:
    def test_event_map_filename_is_included_even_with_prefixed_name(
        self, tmp_path: Path
    ):
        output_dir = tmp_path / "output"
        output_dir.mkdir()
        (output_dir / "ev01_map.png").write_bytes(b"map")
        event_json = output_dir / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {
                        "name": "Joint Event",
                        "maps": [{"filename": "ev01_map.png"}],
                    },
                    "circles": [],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        zip_path = tmp_path / "mobile.zip"

        result = _job_create_mobile_zip(
            {
                "event_json": str(event_json),
                "output_dir": str(output_dir),
                "zip_output_path": str(zip_path),
            }
        )

        assert result["status"] == "ok"
        with zipfile.ZipFile(zip_path) as zf:
            names = zf.namelist()
            assert "asset_manifest.json" in names
            manifest = json.loads(zf.read("asset_manifest.json"))
            assert manifest["aliases"]["ev01_map.png"].startswith("assets/sha256/")
            assert manifest["aliases"]["ev01_map.png"] in names

    def test_event_image_is_included_from_event_metadata(self, tmp_path: Path):
        output_dir = tmp_path / "output"
        output_dir.mkdir()
        (output_dir / "event_image.png").write_bytes(b"thumbnail")
        event_json = output_dir / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {
                        "name": "Thumbnail Event",
                        "event_image": "event_image.png",
                    },
                    "circles": [],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        zip_path = tmp_path / "mobile.zip"

        result = _job_create_mobile_zip(
            {
                "event_json": str(event_json),
                "output_dir": str(output_dir),
                "zip_output_path": str(zip_path),
            }
        )

        assert result["status"] == "ok"
        assert result["event_images"] == 1
        with zipfile.ZipFile(zip_path) as zf:
            names = zf.namelist()
            manifest = json.loads(zf.read("asset_manifest.json"))
            asset_name = manifest["aliases"]["event_image/event_image.png"]
            assert asset_name.startswith("assets/sha256/")
            assert asset_name in names

    def test_same_image_content_is_stored_once_with_manifest_aliases(self, tmp_path: Path):
        output_dir = tmp_path / "output"
        output_dir.mkdir()
        (output_dir / "circles").mkdir()
        (output_dir / "items").mkdir()
        (output_dir / "circles" / "cut.jpg").write_bytes(b"same-image")
        (output_dir / "items" / "catalog.jpg").write_bytes(b"same-image")
        event_json = output_dir / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Dedupe Event", "maps": []},
                    "circles": [
                        {
                            "name": "Circle A",
                            "circle_cut_filename": "circles/cut.jpg",
                            "item_images": [
                                {"path": "items/catalog.jpg", "source": "catalog"}
                            ],
                        }
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        zip_path = tmp_path / "mobile.zip"

        result = _job_create_mobile_zip(
            {
                "event_json": str(event_json),
                "output_dir": str(output_dir),
                "zip_output_path": str(zip_path),
            }
        )

        assert result["status"] == "ok"
        assert result["circle_images"] == 1
        assert result["item_images"] == 1
        with zipfile.ZipFile(zip_path) as zf:
            names = zf.namelist()
            manifest = json.loads(zf.read("asset_manifest.json"))
            cut_asset = manifest["aliases"]["circles/cut.jpg"]
            item_asset = manifest["aliases"]["items/catalog.jpg"]
            assert cut_asset == item_asset
            assert names.count(cut_asset) == 1
            assert "circles/cut.jpg" not in names
            assert "items/catalog.jpg" not in names


class TestValidateMobileJson:
    def _write_json(self, path: Path, data: dict) -> Path:
        path.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")
        return path

    def test_正常なJSONはokを返す(self, tmp_path: Path):
        json_file = self._write_json(
            tmp_path / "event.json",
            {
                "event": {"name": "test", "maps": [{"image_data": "xxx"}]},
                "circles": [
                    {
                        "name": "サークルA",
                        "pin_x": 0.5,
                        "pin_y": 0.5,
                        "map_number": 1,
                        "absence_status": None,
                        "existing_only_status": None,
                        "circle_cut_data": "yyy",
                    }
                ],
                "metadata": {},
            },
        )
        result = _job_validate_mobile_json({"json_file": str(json_file)})
        assert result["status"] == "ok"
        assert result["errors"] == []
        assert result["image_counts"]["map_image_data"] == 1
        assert result["image_counts"]["circle_cut_data"] == 1

    def test_必須キー不足はstatusがerror(self, tmp_path: Path):
        json_file = self._write_json(tmp_path / "broken.json", {"event": {}})
        result = _job_validate_mobile_json({"json_file": str(json_file)})
        assert result["status"] == "error"
        assert any("circles" in e for e in result["errors"])
        assert any("metadata" in e for e in result["errors"])

    def test_画像が0件ならwarningを出す(self, tmp_path: Path):
        json_file = self._write_json(
            tmp_path / "noimg.json",
            {
                "event": {"name": "x", "maps": []},
                "circles": [{"name": "A"}],
                "metadata": {},
            },
        )
        result = _job_validate_mobile_json({"json_file": str(json_file)})
        assert result["status"] == "ok"
        assert any("image_data" in w for w in result["warnings"])

    def test_json_file不足はValueError(self):
        with pytest.raises(ValueError, match="json_file"):
            _job_validate_mobile_json({})

    def test_存在しないファイルはFileNotFoundError(self, tmp_path: Path):
        with pytest.raises(FileNotFoundError):
            _job_validate_mobile_json({"json_file": str(tmp_path / "nope.json")})


class TestReprocessCircleFromPost:
    def test_oshinagaki_post_role_reaches_direct_post_processor(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [{"name": "Circle A", "space": "A-01", "items": []}],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        role = {
            "provider": "api:xai",
            "model": "grok-4.7",
            "effort": "high",
            "cli_model_map": {},
            "cli_effort_map": {},
        }
        received = {}
        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, config):
                received["role"] = config.oshinagaki_post_role

            async def process_circle_from_post_url(self, circle, *_args, **_kwargs):
                circle.items = [{"name": "New Book"}]
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)

        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
                "oshinagaki_post": role,
            }
        )

        assert result["status"] == "ok"
        assert received["role"] == role

    def test_latest_event_json_is_patched_without_overwriting_parallel_edits(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [
                        {
                            "name": "Circle A",
                            "space": "A-01",
                            "memo": "old",
                            "items": [],
                            "item_images": [],
                        },
                        {"name": "Circle B", "space": "B-01", "memo": "keep"},
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )

        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(
                self, circle, _post_url, _event_name, use_text_detail=True
            ):
                assert use_text_detail is True
                latest = json.loads(event_json.read_text(encoding="utf-8"))
                latest["circles"][1]["memo"] = "parallel edit"
                event_json.write_text(
                    json.dumps(latest, ensure_ascii=False),
                    encoding="utf-8",
                )
                circle.items = [{"name": "New Book", "price": 500}]
                circle.catalog_status = "confirmed"
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)

        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
            }
        )

        saved = json.loads(event_json.read_text(encoding="utf-8"))
        assert result["status"] == "ok"
        # Worker returns a patch; the live event writer applies it later.
        assert saved["circles"][0]["items"] == []
        assert "catalog_status" not in saved["circles"][0]
        assert saved["circles"][1]["memo"] == "parallel edit"
        assert result["circle_patch"]["items"] == [{"name": "New Book", "price": 500}]
        assert result["updated_circle"]["catalog_status"] == "confirmed"

    def test_direct_post_review_memo_reaches_patch(self, tmp_path, monkeypatch):
        event_json = tmp_path / "event.json"
        original = {"event": {"name": "Event"}, "circles": [{"name": "Circle A", "memo": "手編集", "items": []}]}
        event_json.write_text(json.dumps(original, ensure_ascii=False), encoding="utf-8")
        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(self, circle, *_args, **_kwargs):
                circle.memo += "\n要確認: 商品名未確定: 判読不能"
                circle.catalog_status = "needs_recheck"
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)
        result = _job_reprocess_circle_from_post({"event_json": str(event_json), "circle_index": 0,
            "post_url": "https://x.com/user/status/1234567890", "output_dir": str(tmp_path), "project_root": str(tmp_path)})
        assert "手編集\n要確認: 商品名未確定: 判読不能" in result["circle_patch"]["memo"]
        assert result["circle_patch"]["catalog_status"] == "needs_recheck"
        assert json.loads(event_json.read_text(encoding="utf-8")) == original

    def test_direct_post_absence_is_returned_without_losing_goods(self, tmp_path, monkeypatch):
        event_json = tmp_path / "event.json"
        original = {"event": {"name": "Event"}, "circles": [{"name": "Circle A", "items": [{"name": "old", "checked": 1}], "absence_status": None}]}
        event_json.write_text(json.dumps(original), encoding="utf-8")
        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(self, circle, *_args, **_kwargs):
                assert circle.absence_status is None
                circle.absence_status = "欠席"
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)
        result = _job_reprocess_circle_from_post({"event_json": str(event_json), "circle_index": 0,
            "post_url": "https://x.com/user/status/1234567890", "output_dir": str(tmp_path), "project_root": str(tmp_path)})
        assert result["circle_patch"]["absence_status"] == "欠席"
        assert result["circle_patch"]["items"] == original["circles"][0]["items"]
        assert json.loads(event_json.read_text(encoding="utf-8")) == original

    def test_circle_identity_resolves_shifted_index(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [
                        {"name": "Circle A", "space": "A-01", "items": []},
                        {"name": "Circle B", "space": "B-01", "items": []},
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )

        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(self, circle, *_args, **_kwargs):
                latest = json.loads(event_json.read_text(encoding="utf-8"))
                latest["circles"].insert(0, {"name": "Inserted", "space": "Z-99"})
                event_json.write_text(
                    json.dumps(latest, ensure_ascii=False),
                    encoding="utf-8",
                )
                circle.items = [{"name": "Shifted Item"}]
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)

        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
            }
        )

        saved = json.loads(event_json.read_text(encoding="utf-8"))
        assert result["circle_index"] == 0
        assert result["requested_circle_index"] == 0
        assert saved["circles"][0]["name"] == "Inserted"
        assert saved["circles"][1]["name"] == "Circle A"
        assert saved["circles"][1]["items"] == []
        assert result["circle_patch"]["items"] == [{"name": "Shifted Item"}]
        assert result["circle_identity"]["space"] == "A-01"

    def test_reprocess_replaces_item_images(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [
                        {
                            "name": "Circle A",
                            "space": "A-01",
                            "items": [],
                            "item_images": [{"path": "old.jpg", "source": "twitter"}],
                        },
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )

        import src.processors.twitter_post_processor as tpp
        from src.models import ItemImage

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(self, circle, *_args, **_kwargs):
                assert [img.path for img in circle.item_images] == ["old.jpg"]
                circle.items = [{"name": "New Book", "image": "new_a.jpg"}]
                circle.item_images = [
                    ItemImage(path="new_a.jpg", source="twitter"),
                    ItemImage(path="new_b.jpg", source="twitter"),
                ]
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)

        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
            }
        )

        saved = json.loads(event_json.read_text(encoding="utf-8"))
        assert result["status"] == "ok"
        assert result["image_updated"] is True
        assert saved["circles"][0]["item_images"] == [
            {"path": "old.jpg", "source": "twitter"}
        ]
        assert saved["circles"][0]["items"] == []
        assert result["circle_patch"]["item_images"] == [
            {"path": "new_a.jpg", "source": "twitter"},
            {"path": "new_b.jpg", "source": "twitter"},
        ]
        assert result["updated_circle"]["items"] == [
            {"name": "New Book", "image": "new_a.jpg"}
        ]

    def test_success_returns_run_id_without_leaking_deadline_or_run_id_into_patch(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [{
                        "name": "Circle A",
                        "space": "A-01",
                        "memo": "old",
                        "items": [],
                        "item_images": [],
                    }],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        before_hash = hashlib.sha256(event_json.read_bytes()).hexdigest()

        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(
                self, circle, _post_url, _event_name, **kwargs
            ):
                assert kwargs["run_id"] == "run-success"
                assert kwargs["deadline"] is not None
                circle.items = [{"name": "New Book", "price": 500}]
                circle.catalog_status = "confirmed"
                return True

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)
        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
                "run_id": "run-success",
                "reprocess_deadline_ms": 5000,
            }
        )

        assert result["status"] == "ok"
        assert result["run_id"] == "run-success"
        assert "run_id" not in json.dumps(result["circle_patch"])
        assert "reprocess_deadline" not in json.dumps(result["circle_patch"])
        assert "run_id" not in json.dumps(result["updated_circle"])
        assert "reprocess_deadline" not in json.dumps(result["updated_circle"])
        assert hashlib.sha256(event_json.read_bytes()).hexdigest() == before_hash

    def test_deadline_failure_returns_typed_error_without_patch_or_live_write(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [{
                        "name": "Circle A",
                        "space": "A-01",
                        "memo": "old",
                        "items": [{"name": "Existing"}],
                        "item_images": [],
                    }],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        before_hash = hashlib.sha256(event_json.read_bytes()).hexdigest()

        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(
                self, circle, _post_url, _event_name, **_kwargs
            ):
                circle.items.append({"name": "Partial"})
                raise ReprocessDeadlineExceeded(stage="catalog.ocr_a")

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)
        trace = []
        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
                "run_id": "run-timeout",
                "reprocess_deadline_ms": 5000,
                "trace": trace,
            }
        )

        assert result["status"] == "error"
        assert result["error_code"] == "deadline_exceeded"
        assert result["stage"] == "catalog.ocr_a"
        assert result["run_id"] == "run-timeout"
        assert "circle_patch" not in result
        assert "updated_circle" not in result
        assert hashlib.sha256(event_json.read_bytes()).hexdigest() == before_hash
        assert any(
            event["stage"] == "processor.direct_post"
            and event["outcome"] == "timeout"
            for event in trace
        )

    def test_processor_no_update_is_error_without_memo_patch_or_live_write(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [{
                        "name": "Circle A",
                        "space": "A-01",
                        "memo": "old",
                        "items": [{"name": "Existing"}],
                        "item_images": [],
                    }],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        before = event_json.read_bytes()

        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(self, *_args, **_kwargs):
                return False

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)
        result = _job_reprocess_circle_from_post(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "post_url": "https://x.com/user/status/1234567890",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
                "run_id": "run-no-update",
            }
        )

        assert result["status"] == "error"
        assert result["error_code"] == "processor_no_update"
        assert result["run_id"] == "run-no-update"
        assert "circle_patch" not in result
        assert "updated_circle" not in result
        assert event_json.read_bytes() == before

    def test_processor_exception_keeps_live_event_unchanged(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [{"name": "Circle A", "space": "A-01", "memo": "old"}],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        before = event_json.read_bytes()

        import src.processors.twitter_post_processor as tpp

        class FakeProcessor:
            def __init__(self, _config):
                pass

            async def process_circle_from_post_url(self, *_args, **_kwargs):
                raise RuntimeError("processor exploded")

        monkeypatch.setattr(tpp, "TwitterPostProcessor", FakeProcessor)
        with pytest.raises(RuntimeError, match="processor exploded"):
            _job_reprocess_circle_from_post(
                {
                    "event_json": str(event_json),
                    "circle_index": 0,
                    "circle_identity": {"name": "Circle A", "space": "A-01"},
                    "post_url": "https://x.com/user/status/1234567890",
                    "output_dir": str(tmp_path),
                    "project_root": str(tmp_path),
                    "run_id": "run-error",
                }
            )

        assert event_json.read_bytes() == before


class TestReprocessCircleFromImage:
    def test_image_analysis_merges_items_and_sets_local_image(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
    ):
        image_file = tmp_path / "dropped.jpg"
        image_file.write_bytes(b"fake-image")
        event_json = tmp_path / "event.json"
        event_json.write_text(
            json.dumps(
                {
                    "event": {"name": "Event"},
                    "circles": [
                        {
                            "name": "Circle A",
                            "space": "A-01",
                            "items": [
                                {"name": "Existing Book", "type": "book", "price": 100}
                            ],
                            "item_images": [{"path": "old.jpg", "source": "twitter"}],
                        }
                    ],
                    "metadata": {},
                },
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )

        import src.utils.catalog_image_analyzer as cia

        class FakeAnalyzer:
            def __init__(self, **_kwargs):
                pass

            def analyze_catalog_items(self, path):
                assert Path(path) == image_file
                return [
                    {"name": "Existing Book", "type": "book", "price": 200},
                    {"name": "New Book", "type": "book", "price": 500},
                ]

        monkeypatch.setattr(cia, "CatalogImageAnalyzer", FakeAnalyzer)

        result = _job_reprocess_circle_from_image(
            {
                "event_json": str(event_json),
                "circle_index": 0,
                "circle_identity": {"name": "Circle A", "space": "A-01"},
                "image_path": str(image_file),
                "image_filename": "dropped.jpg",
                "output_dir": str(tmp_path),
                "project_root": str(tmp_path),
            }
        )

        saved = json.loads(event_json.read_text(encoding="utf-8"))
        circle = saved["circles"][0]
        assert result["status"] == "ok"
        assert result["detected_items_count"] == 2
        assert result["image_updated"] is True
        assert "catalog_status" not in circle
        assert circle["item_images"] == [{"path": "old.jpg", "source": "twitter"}]
        assert circle["items"] == [
            {"name": "Existing Book", "type": "book", "price": 100}
        ]
        assert result["updated_circle"]["catalog_status"] == "confirmed"
        assert result["updated_circle"]["item_images"] == [{"path": "dropped.jpg", "source": "local"}]
        assert result["updated_circle"]["items"] == [
            {
                "name": "Existing Book",
                "type": "book",
                "price": 200,
                "image": "dropped.jpg",
            },
            {
                "name": "New Book",
                "type": "book",
                "price": 500,
                "image": "dropped.jpg",
            },
        ]


class TestRunJobDispatch:
    def test_pingジョブが返る(self):
        result = run_job("ping", {"hello": "world"})
        assert result["status"] == "ok"
        assert result["job"] == "ping"
        assert result["echo"] == {"hello": "world"}

    def test_list_jobsはpingを含む(self):
        result = run_job("list_jobs", {})
        assert result["status"] == "ok"
        assert "ping" in result["jobs"]
        assert "auto_place_map_pins" in result["jobs"]
        assert "reprocess_circle_from_image" in result["jobs"]

    def test_未知ジョブはValueError(self):
        with pytest.raises(ValueError, match="Unknown job"):
            run_job("nonexistent_job", {})
