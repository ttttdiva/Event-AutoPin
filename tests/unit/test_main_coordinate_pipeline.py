from __future__ import annotations

import json
from pathlib import Path

import pytest
import yaml

import main as main_module


def _generator(tmp_path: Path) -> main_module.CircleListGenerator:
    output = tmp_path / "out"
    output.mkdir()
    (output / "event.json").write_text(
        json.dumps({"event": {"maps": [{"filename": "maps/map_01.jpg", "map_number": 1}]}, "circles": []}),
        encoding="utf-8",
    )
    (output / "maps").mkdir()
    (output / "maps" / "map_01.jpg").write_bytes(b"map")
    config_path = tmp_path / "config.yaml"
    config_path.write_text(
        yaml.safe_dump(
            {
                "url": "https://example.com",
                "output_dir": str(output),
                "map_url": "https://map.example/1.jpg",
                "models": ["gpt-5-mini"],
                "ocr_config": {
                    "model": "org/custom",
                    "model_path": str(tmp_path / "model"),
                    "device": "cpu",
                    "strategy": "single",
                },
            }
        ),
        encoding="utf-8",
    )
    return main_module.CircleListGenerator(str(config_path))


def test_coordinate_generation_passes_gui_ocr_config_and_reports_failure(tmp_path, monkeypatch):
    generator = _generator(tmp_path)
    captured: dict[str, object] = {}

    def fake_generate(**kwargs):
        captured.update(kwargs)
        return None

    monkeypatch.setattr(main_module, "generate_coordinates_from_map", fake_generate, raising=False)
    # _generate_coordinates imports the package attribute at call time.
    import src.space_locator as package

    monkeypatch.setattr(package, "generate_coordinates_from_map", fake_generate)
    assert generator._generate_coordinates() is False
    assert captured["ocr_config"]["model"] == "org/custom"
    assert generator.coordinate_generation_summary["status"] == "failed"
    assert generator.coordinate_generation_summary["failed"] == 1


def test_coordinate_generation_zero_updates_is_failed(tmp_path, monkeypatch):
    generator = _generator(tmp_path)

    def fake_generate(**kwargs):
        return {"complete_grid": [{"space_id": "A01", "x": 10, "y": 20, "normalized_x": 0.1, "normalized_y": 0.2}]}

    class ZeroUpdate:
        def update_event_json(self, **kwargs):
            return {"updated_count": 0, "skipped_count": 1}

    import src.space_locator as package
    import src.space_locator.json_updater as updater_module

    monkeypatch.setattr(package, "generate_coordinates_from_map", fake_generate)
    monkeypatch.setattr(updater_module, "JSONUpdater", ZeroUpdate)

    assert generator._generate_coordinates() is False
    summary = generator.coordinate_generation_summary
    assert summary["status"] == "failed"
    assert summary["succeeded"] == 0
    assert summary["failed"] == 1
    assert summary["maps"][0]["error_code"] == "coordinate_update_zero"


def _seed_stale_coordinate_artifacts(output: Path) -> tuple[Path, Path]:
    summary_path = output / "coordinate_generation_summary.json"
    map_path = output / "coordinates_map_1.json"
    summary_path.write_text(
        json.dumps(
            {
                "status": "failed",
                "stage": "ocr",
                "error": {"code": "stale_previous_run"},
            }
        ),
        encoding="utf-8",
    )
    map_path.write_text(json.dumps({"status": "failed", "stage": "ocr"}), encoding="utf-8")
    return summary_path, map_path


def test_coordinate_generation_invalidates_stale_artifacts_before_missing_map_input(tmp_path):
    generator = _generator(tmp_path)
    output = Path(generator.config["output_dir"])
    summary_path, map_path = _seed_stale_coordinate_artifacts(output)
    generator.config["map_url"] = ""
    generator.config.pop("map_urls", None)
    (output / "maps" / "map_01.jpg").unlink()

    assert generator._generate_coordinates() is False

    # A fresh input-stage summary may be written, but it must not contain the
    # previous run's OCR failure and no per-map artifact may survive.
    assert map_path.exists() is False
    saved = json.loads(summary_path.read_text(encoding="utf-8"))
    assert saved["error"]["code"] == "map_image_missing"
    assert saved["stage"] == "input"


def test_coordinate_generation_invalidates_stale_artifacts_before_missing_event_input(tmp_path):
    generator = _generator(tmp_path)
    summary_path, map_path = _seed_stale_coordinate_artifacts(Path(generator.config["output_dir"]))
    Path(generator.config["output_dir"], "event.json").unlink()

    assert generator._generate_coordinates() is False

    assert map_path.exists() is False
    saved = json.loads(summary_path.read_text(encoding="utf-8"))
    assert saved["error"]["code"] == "event_json_missing"
    assert saved["stage"] == "input"


def test_reprocess_with_saved_map_and_no_url_respects_coordinate_switch(tmp_path, monkeypatch):
    import src.space_locator as package

    generator = _generator(tmp_path)
    output = Path(generator.config["output_dir"])
    event_path = output / "event.json"
    local_map = output / "maps" / "manual-map.png"
    (output / "maps" / "map_01.jpg").rename(local_map)
    generator.config.pop("map_url")
    event = {
        "event": {"date": "invalid legacy date", "maps": [{"filename": "maps/manual-map.png", "map_number": 7}]},
        "circles": [{"space": "エ-01", "map_number": 7, "pin_x": 0.9, "pin_y": 0.9}],
    }
    event_path.write_text(json.dumps(event), encoding="utf-8")
    calls = []

    class ExistingEvent:
        def __init__(self, *_args):
            pass

        def load_existing_json(self):
            return event

        def extract_circles_without_catalog(self, _data):
            return []

    def fake_generate(**kwargs):
        calls.append(kwargs)
        return {"complete_grid": [
            {"space_id": "エ01", "x": 10, "y": 20, "normalized_x": 0.1, "normalized_y": 0.2}
        ]}

    monkeypatch.setattr(main_module, "JSONReprocessor", ExistingEvent)
    monkeypatch.setattr(package, "generate_coordinates_from_map", fake_generate)
    assert generator.run(reprocess_mode=True, regenerate_coordinates=False) is True
    assert calls == []
    assert generator.coordinate_generation_summary["status"] == "not_requested"
    assert json.loads(event_path.read_text(encoding="utf-8")) == event

    assert generator.run(reprocess_mode=True, regenerate_coordinates=True) is True
    assert len(calls) == 1
    assert calls[0]["image_path"] == str(local_map)
    assert calls[0]["map_number"] == 7
    assert generator.coordinate_generation_summary["status"] == "success"
    saved = json.loads(event_path.read_text(encoding="utf-8"))
    assert (saved["circles"][0]["pin_x"], saved["circles"][0]["pin_y"]) == (0.1, 0.2)
    assert local_map.read_bytes() == b"map"


def test_coordinate_generation_reports_unresolved_spaces_on_a_partly_updated_map(tmp_path, monkeypatch):
    import src.space_locator as package

    generator = _generator(tmp_path)
    event_path = Path(generator.config["output_dir"]) / "event.json"
    event = json.loads(event_path.read_text(encoding="utf-8"))
    event["circles"] = [
        {"space": "エ-01", "map_number": 1},
        {"space": "エ-11,12", "map_number": 1},
        {"space": "ロ-01,02", "map_number": 1, "pin_x": 0.9, "pin_y": 0.9},
        {"space": "激", "map_number": 1},
        {"space": "エ-02", "map_number": 2},
    ]
    event_path.write_text(json.dumps(event), encoding="utf-8")
    grid = [
        {"space_id": label, "x": x, "y": 20, "normalized_x": x / 100, "normalized_y": 0.2}
        for label, x in (("エ01", 10), ("エ11", 30), ("エ12", 50), ("ロ01", 70))
    ]
    monkeypatch.setattr(package, "generate_coordinates_from_map", lambda **_: {"complete_grid": grid})

    assert generator._generate_coordinates() is True
    summary = generator.coordinate_generation_summary
    assert summary["status"] == "partial"
    assert (summary["partial"], summary["total_updated"], summary["total_unresolved"]) == (1, 2, 2)
    assert summary["maps"][0]["unresolved_spaces"] == ["ロ-01,02", "激"]
    saved = json.loads(event_path.read_text(encoding="utf-8"))["circles"]
    assert saved[0]["pin_x"] == 0.1
    assert saved[1]["pin_x"] == 0.4
    assert saved[2:] == event["circles"][2:]


@pytest.mark.parametrize("reference", ["absolute", "../outside.png", "maps/not-an-image.txt", "maps/link.png"])
def test_coordinate_map_rejects_paths_outside_event_or_unapproved_types(tmp_path, monkeypatch, reference):
    import src.space_locator as package

    generator = _generator(tmp_path)
    output = Path(generator.config["output_dir"])
    (output / "maps" / "map_01.jpg").unlink()
    outside = tmp_path / "outside.png"
    outside.write_bytes(b"other")
    (output / "maps" / "not-an-image.txt").write_bytes(b"text")
    candidate = output / "maps" / "link.png"
    candidate.write_bytes(b"fixture")
    resolve = Path.resolve

    def resolve_fixture_path(path, strict=False):
        if path == candidate:
            return resolve(outside, strict=strict)
        return resolve(path, strict=strict)

    monkeypatch.setattr(Path, "resolve", resolve_fixture_path)
    event = {
        "event": {"maps": [{"filename": str(outside) if reference == "absolute" else reference, "map_number": 1}]},
        "circles": [{"space": "エ-01", "map_number": 1}],
    }
    (output / "event.json").write_text(json.dumps(event), encoding="utf-8")

    def unexpected_ocr(**_kwargs):
        pytest.fail("参照できない画像をOCRへ渡しました")

    monkeypatch.setattr(package, "generate_coordinates_from_map", unexpected_ocr)
    assert generator._generate_coordinates() is False
    assert generator.coordinate_generation_summary["error"]["code"] == "map_image_missing"


def test_multiple_local_maps_count_unassigned_circles_once_without_applying_pins(tmp_path, monkeypatch):
    import src.space_locator as package

    generator = _generator(tmp_path)
    generator.config.pop("map_url")
    output = Path(generator.config["output_dir"])
    (output / "map_02.png").write_bytes(b"map2")
    event_path = output / "event.json"
    event = {"circles": [
        {"space": "エ-01", "map_number": 1},
        {"space": "ロ-01", "map_number": 2},
        {"space": "エ-01", "pin_x": 0.9, "pin_y": 0.9},
        {"space": "ロ-01", "map_number": 99},
    ]}
    event_path.write_text(json.dumps(event), encoding="utf-8")
    calls = []

    def fake_generate(**kwargs):
        calls.append(kwargs)
        label = "エ01" if kwargs["map_number"] == 1 else "ロ01"
        return {"complete_grid": [{"space_id": label, "x": 10, "y": 20, "normalized_x": 0.1, "normalized_y": 0.2}]}

    monkeypatch.setattr(package, "generate_coordinates_from_map", fake_generate)
    assert generator._generate_coordinates() is True
    assert [call["map_number"] for call in calls] == [1, 2]
    assert all(call["require_map_assignment"] is True for call in calls)
    summary = generator.coordinate_generation_summary
    assert summary["status"] == "partial"
    assert summary["unassigned_count"] == 2
    assert summary["total_unresolved"] == 2
    assert summary["total_updated"] == 2
    saved = json.loads(event_path.read_text(encoding="utf-8"))["circles"]
    assert saved[2:] == event["circles"][2:]


def test_coordinate_save_detects_concurrent_change(tmp_path, monkeypatch):
    from src.space_locator.json_updater import JSONUpdater

    event_path = tmp_path / "event.json"
    event_path.write_text(json.dumps({"circles": [{"space": "エ-01"}]}), encoding="utf-8")
    updater = JSONUpdater()
    build_patches = updater.build_coordinate_patches
    updated = {"circles": [{"space": "エ-01", "memo": "編集中のメモ"}]}

    def simulate_edit(*args, **kwargs):
        patches = build_patches(*args, **kwargs)
        event_path.write_text(json.dumps(updated), encoding="utf-8")
        return patches

    monkeypatch.setattr(updater, "build_coordinate_patches", simulate_edit)
    with pytest.raises(FileExistsError):
        updater.update_event_json(str(event_path), [{"space_id": "エ01", "x": 10, "y": 20}])
    assert json.loads(event_path.read_text(encoding="utf-8")) == updated
    assert list(tmp_path.glob(".event.json.*.tmp")) == []
