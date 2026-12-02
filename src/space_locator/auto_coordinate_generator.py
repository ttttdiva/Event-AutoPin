#!/usr/bin/env python3
"""
マップ画像から event.json のピン座標を自動生成する。

入力はマップ画像と event.json のみ。
"""

from __future__ import annotations

import argparse
import json
import logging
import math
import re
import statistics
import sys
import unicodedata
from collections import defaultdict
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple, Mapping

from dotenv import load_dotenv

sys.path.insert(0, str(Path(__file__).parent.parent))

from .coordinate_mapper import CoordinateMapper
from .catalog_geometry_assignment import global_min_cost_association
from .number_validator import (
    NumberValidator,
    NumberValidatorImageReadError,
    NumberValidationResult,
)
from .ocr_engine import OCREngine
from .pattern_analyzer import PatternAnalyzer


DASH_CHARS = "\u2010\u2011\u2012\u2013\u2014\u2212\u30fc\uff0d"
SEPARATOR_RE = re.compile(r"[\s\-_/]+")


def setup_logging() -> None:
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s - %(name)s - %(levelname)s - %(message)s",
    )


def normalize_space_text(value: str) -> str:
    text = unicodedata.normalize("NFKC", str(value or ""))
    text = text.replace("\u3000", " ").strip()
    for dash in DASH_CHARS:
        text = text.replace(dash, "-")
    return re.sub(r"\s+", " ", text)


def normalize_space_key(value: str) -> str:
    text = normalize_space_text(value)
    text = SEPARATOR_RE.sub("", text)
    match = re.match(r"^([^0-9]+)(\d+)([A-Za-z]?)$", text)
    if match:
        suffix = match.group(3) or ""
        return f"{match.group(1)}{int(match.group(2)):02d}{suffix}".lower()
    return text.lower()


def _split_space_prefix_suffix(space: str) -> Optional[Tuple[str, str]]:
    compact = normalize_space_text(space).replace(" ", "")
    match = re.match(r"^([^0-9]+)(.*)$", compact)
    if not match:
        return None
    prefix = match.group(1).rstrip("-")
    suffix = match.group(2).lstrip("-")
    if not prefix or not suffix:
        return None
    return prefix, suffix


def _parse_hall_prefix(hall: Optional[str]) -> Optional[str]:
    """hall を booth prefix として使える場合だけ正規化して返す。

    数字を含む hall (例: ``E1``, ``1F``) は誤結合の温床なので拒否する。
    """

    normalized = normalize_space_text(hall or "").replace(" ", "")
    if not normalized:
        return None
    if re.search(r"\d", normalized):
        return None
    core = normalized.rstrip("-_/")
    if not core or not re.fullmatch(r"[ぁ-んァ-ヶA-Za-z]+", core):
        return None
    return core


def _parse_numeric_space_members(space: str) -> Optional[List[int]]:
    """space が純粋な数値表現だけで構成される場合に番号列を返す。

    先頭一致だけで残りを無視する実装は禁止。token 化後に入力全体が
    消費されたことだけを成功とみなす。
    """

    normalized = normalize_space_text(space)
    if not normalized:
        return None
    if re.search(r"[A-Za-zぁ-んァ-ヶ]", normalized):
        return None

    text = normalized.replace("、", ",").replace("，", ",").replace("・", ",")
    numbers: List[int] = []
    for part in re.split(r"[,/]+", text):
        token = part.strip("- ")
        if not token:
            continue
        range_match = re.fullmatch(r"(\d+)\s*-\s*(\d+)", token)
        if range_match:
            start = int(range_match.group(1))
            end = int(range_match.group(2))
            step = 1 if start <= end else -1
            numbers.extend(range(start, end + step, step))
            continue
        if re.fullmatch(r"\d+", token):
            numbers.append(int(token))
            continue
        return None
    return numbers if numbers else None


def _space_ids_from_hall_and_numeric_space(
    space: str,
    hall: Optional[str] = None,
) -> List[Dict[str, Any]]:
    """安全確認済み hall prefix と numeric space から booth ID を構造的に生成する。"""

    prefix = _parse_hall_prefix(hall)
    numbers = _parse_numeric_space_members(space)
    if prefix is None or numbers is None:
        return []

    results: List[Dict[str, Any]] = []
    seen: set[Tuple[str, int]] = set()
    for number in numbers:
        key = (prefix, number)
        if key in seen:
            continue
        seen.add(key)
        results.append(
            {
                "space_id": f"{prefix}{number:02d}",
                "prefix": prefix,
                "number": number,
                "number_text": f"{number:02d}",
            }
        )
    return results


def combine_hall_and_space(space: str, hall: Optional[str] = None) -> str:
    """hall と space の表示用結合文字列を返す。

    解析は ``expand_circle_space_ids`` が構造的に行う。ここでは検証済み
    numeric space に対してのみ ``E-14`` のような表示文字列を作る。
    """

    normalized_space = normalize_space_text(space)
    if not normalized_space:
        return ""
    if expand_space_ids(normalized_space):
        return normalized_space

    prefix = _parse_hall_prefix(hall)
    numbers = _parse_numeric_space_members(normalized_space)
    if prefix is None or numbers is None:
        return normalized_space

    hall_compact = normalize_space_text(hall or "").replace(" ", "").rstrip("-_/")
    if not hall_compact:
        return normalized_space
    if len(numbers) == 1:
        return f"{hall_compact}-{numbers[0]:02d}"
    joined = ",".join(f"{number:02d}" for number in numbers)
    if hall_compact.endswith(("-", "_", "/")):
        return f"{hall_compact}{joined}"
    return f"{hall_compact}-{joined}"


def expand_circle_space_ids(
    space: str,
    hall: Optional[str] = None,
) -> List[Dict[str, Any]]:
    """circle の space/hall から booth ID 群を展開する。"""

    normalized_space = normalize_space_text(space)
    if not normalized_space:
        return []

    expanded = expand_space_ids(normalized_space)
    if expanded:
        return expanded

    return _space_ids_from_hall_and_numeric_space(normalized_space, hall)


def expand_space_ids(space: str) -> List[Dict[str, Any]]:
    """A-01,02 / A01-02 / あ 01 などを単一スペースIDへ展開する。"""
    split = _split_space_prefix_suffix(space)
    if split is None:
        return []
    prefix, suffix = split
    suffix = suffix.replace("、", ",").replace("，", ",").replace("・", ",")

    numbers: List[int] = []
    for part in re.split(r"[,/]+", suffix):
        part = part.strip("- ")
        if not part:
            continue
        # "A-15,A-16": a member that repeats the same hall prefix is another
        # booth of the same space, not text to be ignored.
        if prefix and part[: len(prefix)].casefold() == prefix.casefold():
            repeated = part[len(prefix):].lstrip(" -‐‑‒–—−ー－")
            if repeated[:1].isdigit():
                part = repeated
        range_match = re.match(r"^(\d+)[A-Za-z]?\s*-\s*(\d+)[A-Za-z]?$", part)
        if range_match:
            start = int(range_match.group(1))
            end = int(range_match.group(2))
            step = 1 if start <= end else -1
            numbers.extend(range(start, end + step, step))
            continue
        number_match = re.match(r"^(\d+)", part)
        if number_match:
            numbers.append(int(number_match.group(1)))

    results: List[Dict[str, Any]] = []
    seen: set[Tuple[str, int]] = set()
    for number in numbers:
        key = (prefix, number)
        if key in seen:
            continue
        seen.add(key)
        results.append(
            {
                "space_id": f"{prefix}{number:02d}",
                "prefix": prefix,
                "number": number,
                "number_text": f"{number:02d}",
            }
        )
    return results


def load_event_json(event_json_path: str) -> Dict[str, Any]:
    with open(event_json_path, "r", encoding="utf-8-sig") as f:
        data = json.load(f)
    if not isinstance(data, dict):
        raise ValueError("event.json のルートがオブジェクトではありません")
    return data


def calibration_points_from_event(
    event_data: Dict[str, Any],
    map_number: int,
) -> List[Dict[str, Any]]:
    def parse_map_number(value: Any) -> Optional[int]:
        if isinstance(value, bool):
            return None
        if isinstance(value, int):
            return value
        if isinstance(value, float):
            if not math.isfinite(value) or not value.is_integer():
                return None
            return int(value)
        text = str(value).strip()
        if not re.fullmatch(r"[+-]?\d+", text):
            return None
        try:
            return int(text)
        except (TypeError, ValueError, OverflowError):
            return None

    requested_map = parse_map_number(map_number)
    if requested_map is None:
        return []
    event = event_data.get("event", {})
    points = []
    if isinstance(event, dict):
        points = event.get("map_calibration_points") or []
    if not isinstance(points, list):
        return []

    result: List[Dict[str, Any]] = []
    for point in points:
        if not isinstance(point, dict):
            continue
        point_map_raw = point.get("map_number")
        if point_map_raw is None or point_map_raw == "":
            point_map = requested_map
        else:
            point_map = parse_map_number(point_map_raw)
            if point_map is None:
                continue
        if point_map != requested_map:
            continue
        space = str(point.get("space") or point.get("space_id") or "").strip()
        pin_x = point.get("pin_x", point.get("x"))
        pin_y = point.get("pin_y", point.get("y"))
        if isinstance(pin_x, bool) or isinstance(pin_y, bool):
            continue
        try:
            x = float(pin_x)
            y = float(pin_y)
        except (TypeError, ValueError, OverflowError):
            continue
        if not (
            space
            and math.isfinite(x)
            and math.isfinite(y)
            and 0 <= x <= 1
            and 0 <= y <= 1
        ):
            continue
        result.append({"space": space, "pin_x": x, "pin_y": y, "map_number": point_map})
    return result


def parse_map_number(value: Any) -> Optional[int]:
    if type(value) is int:
        return value if value > 0 else None
    if isinstance(value, float) and value.is_integer():
        return int(value) if value > 0 else None
    if isinstance(value, str) and re.fullmatch(r"[0-9]+", value.strip()):
        try:
            return int(value) or None
        except ValueError:
            return None
    return None


def analyze_space_catalog_from_event(
    event_json_path: str,
    map_number: int = 1,
    *,
    require_map_assignment: bool = False,
) -> Dict[str, Any]:
    event_data = load_event_json(event_json_path)
    circles = event_data.get("circles", [])
    if not isinstance(circles, list):
        raise ValueError("event.json の circles が配列ではありません")

    event = event_data.get("event", {})
    map_count = 1
    if isinstance(event, dict) and isinstance(event.get("maps"), list):
        map_count = max(1, len(event.get("maps") or []))

    order: List[str] = []
    counts: Dict[str, int] = defaultdict(int)
    number_map: Dict[str, set[int]] = defaultdict(set)
    spaces: List[Dict[str, Any]] = []
    target_keys: set[str] = set()

    # Keep the filtering decisions observable.  In particular, an event with
    # multiple maps must never silently treat an unassigned circle as belonging
    # to the requested map.  These counters are intentionally based on circles
    # (not expanded space ids) so the GUI can explain why the catalog became
    # empty without implying that OCR was attempted.
    space_blank_count = 0
    space_unparseable_count = 0
    map_mismatch_excluded_count = 0
    map_unassigned_excluded_count = 0
    invalid_circle_count = 0

    for circle_index, circle in enumerate(circles):
        if not isinstance(circle, dict):
            invalid_circle_count += 1
            continue
        raw_space = str(circle.get("space") or "").strip()
        raw_hall = circle.get("hall")
        hall = str(raw_hall).strip() if raw_hall is not None else ""
        if not raw_space:
            space_blank_count += 1
            expanded: List[Dict[str, Any]] = []
            resolved_space = ""
        else:
            resolved_space = combine_hall_and_space(raw_space, hall)
            expanded = expand_circle_space_ids(raw_space, hall)
            if not expanded:
                # Preserve the existing parser's fail-closed behavior (for
                # example, ``1F-A01`` is not silently reinterpreted), but
                # expose the parse failure to diagnostics.  Count this before
                # map filtering so the report can explain all malformed
                # circles, including circles excluded from another map.
                space_unparseable_count += 1
        circle_map_raw = circle.get("map_number")
        circle_map = parse_map_number(circle_map_raw)
        if circle_map_raw is not None and circle_map is None:
            invalid_circle_count += 1
            continue
        if (map_count > 1 or require_map_assignment) and circle_map is None:
            map_unassigned_excluded_count += 1
            continue
        if circle_map is not None and circle_map != map_number:
            map_mismatch_excluded_count += 1
            continue

        if not expanded:
            continue
        for item in expanded:
            prefix = item["prefix"]
            if prefix not in order:
                order.append(prefix)
            counts[prefix] += 1
            number_map[prefix].add(item["number"])
            space_item = {
                **item,
                "raw_space": raw_space,
                "resolved_space": resolved_space,
                "hall": hall,
                "circle_index": circle_index,
                "circle_name": circle.get("name", ""),
                "map_number": map_number,
            }
            spaces.append(space_item)
            target_keys.add(normalize_space_key(item["space_id"]))

    number_map_sorted = {
        prefix: sorted(values) for prefix, values in number_map.items()
    }

    horizontal_labels = [
        prefix
        for prefix in order
        if counts[prefix] > 6 or (number_map_sorted.get(prefix) and max(number_map_sorted[prefix]) > 6)
    ]
    vertical_labels = [prefix for prefix in order if prefix not in horizontal_labels]
    if not horizontal_labels and order:
        horizontal_labels = order[:]
        vertical_labels = []

    max_column_number = 0
    min_column_number = 1
    for label in horizontal_labels or order:
        numbers = number_map_sorted.get(label) or []
        if numbers:
            max_column_number = max(max_column_number, max(numbers))
            min_column_number = min(min_column_number, min(numbers))

    catalog_diagnostics = {
        "requested_map_number": map_number,
        "map_count": map_count,
        "circle_count": len(circles),
        "invalid_circle_count": invalid_circle_count,
        "space_blank_count": space_blank_count,
        "space_unparseable_count": space_unparseable_count,
        "map_mismatch_excluded_count": map_mismatch_excluded_count,
        "map_unassigned_excluded_count": map_unassigned_excluded_count,
        "target_space_count": len(spaces),
    }

    return {
        "order": order,
        "counts": dict(counts),
        "horizontal_labels": horizontal_labels,
        "vertical_labels": vertical_labels,
        "number_map": number_map_sorted,
        "max_column_number": max_column_number,
        "min_column_number": min_column_number,
        "spaces": spaces,
        "target_space_keys": sorted(target_keys),
        "calibration_points": calibration_points_from_event(event_data, map_number),
        "map_number": map_number,
        "event_catalog": catalog_diagnostics,
    }


def build_fallback_pattern(
    pattern_info: Dict[str, Any],
    catalog_info: Dict[str, Any],
) -> Dict[str, Any]:
    horizontal_labels = catalog_info.get("horizontal_labels") or [
        f"Row{i + 1}" for i in range(pattern_info.get("rows", 3) or 3)
    ]
    row_count = len(horizontal_labels)
    col_count = (
        catalog_info.get("max_column_number")
        or pattern_info.get("cols")
        or 10
    )
    col_count = max(int(col_count), int(pattern_info.get("cols", 0) or 0), 1)
    min_col = int(catalog_info.get("min_column_number") or 1)

    return {
        "layout_type": "横配置型",
        "rows": {
            "labels": horizontal_labels,
            "direction": "上から下",
            "count": row_count,
            "numbering": "上から下",
            "range": [1, row_count],
        },
        "columns": {
            "numbering": "左から右",
            "range": [col_count, min_col],
            "count": col_count,
        },
        "floor": None,
        "confidence": 0.5,
    }


def _interpolate_positions(positions: List[Optional[float]], base_spacing: float) -> List[float]:
    result = positions[:]
    n = len(result)

    def ensure_spacing(idx: int) -> None:
        if idx > 0 and result[idx] is not None and result[idx - 1] is not None:
            if result[idx] <= result[idx - 1]:
                result[idx] = result[idx - 1] + base_spacing

    i = 0
    while i < n:
        if result[i] is not None:
            i += 1
            continue

        j = i
        while j < n and result[j] is None:
            j += 1

        prev_val = result[i - 1] if i > 0 else None
        next_val = result[j] if j < n else None
        gap = j - i

        if prev_val is not None and next_val is not None and next_val > prev_val:
            step = (next_val - prev_val) / (gap + 1)
            for offset in range(gap):
                result[i + offset] = prev_val + step * (offset + 1)
        elif prev_val is not None:
            for offset in range(gap):
                result[i + offset] = prev_val + base_spacing * (offset + 1)
        elif next_val is not None:
            for offset in range(gap, 0, -1):
                result[i + gap - offset] = max(next_val - base_spacing * offset, 0.0)
        else:
            for offset in range(gap):
                result[i + offset] = base_spacing * (offset + 1)

        i = j

    for idx in range(1, n):
        ensure_spacing(idx)

    return [val if val is not None else base_spacing * idx for idx, val in enumerate(result)]


def estimate_column_positions(
    numbers: List[Dict[str, Any]],
    image_width: int,
    target_count: int,
    right_threshold: float = 0.88,
    row_positions: Optional[List[float]] = None,
    image_height: Optional[int] = None,
) -> List[float]:
    if target_count <= 0 or image_width <= 0:
        return []

    column_values: Dict[int, List[float]] = defaultdict(list)
    normalized_rows: Optional[List[float]] = None
    if row_positions and image_height:
        normalized_rows = [pos / image_height for pos in row_positions if pos > 0]

    for entry in numbers:
        try:
            value = int(entry["number"])
        except (ValueError, TypeError):
            continue
        if value < 1 or value > target_count:
            continue

        width = entry.get("width", 0)
        center_x = entry["x"] + width / 2
        normalized_x = center_x / image_width
        center_y = entry["y"] + entry.get("height", 0) / 2
        normalized_y = center_y / image_height if image_height else None

        if normalized_x >= right_threshold or normalized_x <= 0.33:
            continue
        if normalized_rows is not None and normalized_y is not None:
            nearest_delta = min(abs(normalized_y - row) for row in normalized_rows)
            if nearest_delta > 0.075:
                continue

        column_values[value].append(center_x)

    filled: List[Optional[float]] = [None] * target_count
    for value, xs in column_values.items():
        if xs:
            filled[value - 1] = statistics.median(xs)

    known_indices = [idx for idx, val in enumerate(filled) if val is not None]
    if not known_indices:
        step = image_width / (target_count + 1)
        return [step * (i + 1) for i in range(target_count)]

    spacing_samples: List[float] = []
    for prev_idx, next_idx in zip(known_indices[:-1], known_indices[1:]):
        delta_idx = next_idx - prev_idx
        if delta_idx <= 0:
            continue
        assert filled[prev_idx] is not None and filled[next_idx] is not None
        delta_x = filled[next_idx] - filled[prev_idx]
        if delta_x > 0:
            spacing_samples.append(delta_x / delta_idx)

    base_spacing = (
        statistics.median(spacing_samples)
        if spacing_samples
        else image_width / (target_count + 1)
    )
    if base_spacing <= 0:
        base_spacing = image_width / (target_count + 1)

    return [
        min(value, image_width * right_threshold)
        for value in _interpolate_positions(filled, base_spacing)
    ]


def _kmeans_1d(values: List[float], k: int, max_iter: int = 25) -> List[float]:
    if not values or k <= 0:
        return []
    values_sorted = sorted(values)
    if len(values_sorted) <= k:
        return values_sorted + [values_sorted[-1]] * (k - len(values_sorted))

    centers = [values_sorted[int(len(values_sorted) * (i + 0.5) / k)] for i in range(k)]
    for _ in range(max_iter):
        clusters: List[List[float]] = [[] for _ in range(k)]
        for value in values_sorted:
            idx = min(range(k), key=lambda i: abs(value - centers[i]))
            clusters[idx].append(value)
        new_centers = [
            sum(cluster) / len(cluster)
            if cluster
            else values_sorted[int(len(values_sorted) * (idx + 0.5) / k)]
            for idx, cluster in enumerate(clusters)
        ]
        if all(abs(new - old) < 1e-3 for new, old in zip(new_centers, centers)):
            centers = new_centers
            break
        centers = new_centers
    return sorted(centers)


def estimate_row_positions(
    numbers: List[Dict[str, Any]],
    image_width: int,
    image_height: int,
    row_count: int,
    right_threshold: float = 0.9,
    max_value: int = 99,
) -> List[float]:
    if row_count <= 0 or image_height <= 0:
        return []

    bottom_ratio = 0.75 if row_count >= 3 else 0.8 if row_count == 2 else 0.65
    by_value: Dict[int, List[float]] = defaultdict(list)

    for entry in numbers:
        try:
            value = int(entry["number"])
        except (ValueError, TypeError):
            continue
        if value < 1 or value > max_value:
            continue

        width = entry.get("width", 0)
        height = entry.get("height", 0)
        center_x = entry["x"] + width / 2
        center_y = entry["y"] + height / 2
        if center_x / image_width >= right_threshold:
            continue
        if center_y / image_height > bottom_ratio:
            continue
        by_value[value].append(center_y)

    candidate_positions: List[float] = []
    gap_threshold = image_height * 0.05
    for ys in by_value.values():
        if not ys:
            continue
        sorted_ys = sorted(ys)
        cluster = [sorted_ys[0]]
        for y in sorted_ys[1:]:
            if y - cluster[-1] > gap_threshold:
                avg = sum(cluster) / len(cluster)
                candidate_positions.extend([avg] * len(cluster))
                cluster = [y]
            else:
                cluster.append(y)
        avg = sum(cluster) / len(cluster)
        candidate_positions.extend([avg] * len(cluster))

    filtered = [y for y in candidate_positions if y > 0]
    if not filtered:
        step = image_height * 0.09
        return [step * (i + 1.5) for i in range(row_count)]

    centers = _kmeans_1d(filtered, row_count)
    if len(centers) < row_count:
        last = centers[-1]
        step = image_height * 0.09
        while len(centers) < row_count:
            last += step
            centers.append(last)
    return sorted(centers[:row_count])


def extract_vertical_points(
    numbers: List[Dict[str, Any]],
    image_width: int,
    image_height: int,
    expected_count: Optional[int] = None,
) -> List[Tuple[float, float]]:
    points: List[Tuple[float, float]] = []
    for num in numbers:
        try:
            number_value = int(num["number"])
        except (ValueError, TypeError):
            continue
        if number_value > 18:
            continue
        cx = (num["x"] + num.get("width", 0) / 2) / image_width
        cy = (num["y"] + num.get("height", 0) / 2) / image_height
        if cx > 0.9:
            points.append((cx, cy))

    if not points:
        return []

    points.sort(key=lambda p: p[1])
    clusters: List[List[Tuple[float, float]]] = [[points[0]]]
    for pt in points[1:]:
        if pt[1] - clusters[-1][-1][1] <= 0.03:
            clusters[-1].append(pt)
        else:
            clusters.append([pt])

    target_clusters = expected_count if expected_count and expected_count > 0 else 5
    while len(clusters) > target_clusters:
        merge_index = min(
            range(len(clusters) - 1),
            key=lambda idx: clusters[idx + 1][0][1] - clusters[idx][-1][1],
        )
        clusters[merge_index].extend(clusters[merge_index + 1])
        clusters.pop(merge_index + 1)

    return [
        (
            sum(p[0] for p in cluster) / len(cluster),
            sum(p[1] for p in cluster) / len(cluster),
        )
        for cluster in clusters
    ]


def detect_vertical_labels_from_catalog(catalog_info: Dict[str, Any]) -> List[Dict[str, Any]]:
    vertical_prefixes = set(catalog_info.get("vertical_labels") or [])
    results: List[Dict[str, Any]] = []
    seen: set[Tuple[str, int]] = set()
    for space in catalog_info.get("spaces", []):
        prefix = space.get("prefix")
        number = space.get("number")
        if prefix not in vertical_prefixes or not isinstance(number, int):
            continue
        key = (prefix, number)
        if key in seen:
            continue
        seen.add(key)
        results.append(
            {
                "prefix": prefix,
                "number": f"{number:02d}",
                "source_suffix": space.get("raw_space", ""),
            }
        )
    return results


def _number_center(entry: Mapping[str, Any]) -> Tuple[float, float]:
    """Return the centre of an OCR bbox without mutating the input."""
    try:
        x = float(entry.get("x", 0) or 0)
        y = float(entry.get("y", 0) or 0)
        width = float(entry.get("width", 0) or 0)
        height = float(entry.get("height", 0) or 0)
    except (TypeError, ValueError):
        return 0.0, 0.0
    return x + width / 2.0, y + height / 2.0


def _catalog_geometry_bbox(entry: Mapping[str, Any]) -> Optional[Tuple[float, float, float, float]]:
    """Return a finite, positive OCR bbox or ``None`` for malformed input."""
    try:
        x = float(entry.get("x", 0))
        y = float(entry.get("y", 0))
        width = float(entry.get("width", 0))
        height = float(entry.get("height", 0))
    except (TypeError, ValueError):
        return None
    if not all(math.isfinite(value) for value in (x, y, width, height)):
        return None
    if width <= 0 or height <= 0:
        return None
    return x, y, width, height


def _catalog_geometry_grid_dimensions(image_size: Any) -> Tuple[float, float]:
    """Accept the common image-size spellings used by callers/tests."""
    if isinstance(image_size, Mapping):
        width = image_size.get("width", image_size.get("image_width", 0))
        height = image_size.get("height", image_size.get("image_height", 0))
    else:
        try:
            width, height = image_size  # type: ignore[misc]
        except (TypeError, ValueError):
            width = height = 0
    try:
        return max(float(width), 1.0), max(float(height), 1.0)
    except (TypeError, ValueError):
        return 1.0, 1.0


def _catalog_geometry_number(value: Any) -> Optional[int]:
    try:
        number = int(str(value).strip())
    except (TypeError, ValueError):
        return None
    return number if 1 <= number <= 99 else None


def _cluster_catalog_axis(values: Sequence[float], threshold: float) -> List[List[float]]:
    """Deterministically cluster sorted one-dimensional coordinates."""
    if not values:
        return []
    clusters: List[List[float]] = [[float(sorted(values)[0])]]
    for value in sorted(float(item) for item in values)[1:]:
        if value - clusters[-1][-1] <= threshold:
            clusters[-1].append(value)
        else:
            clusters.append([value])
    return clusters


def _catalog_expected_spaces(catalog_info: Mapping[str, Any]) -> List[Dict[str, Any]]:
    """Normalise catalog entries while preserving range/circle membership."""
    spaces = catalog_info.get("spaces") or []
    result: List[Dict[str, Any]] = []
    seen: set[str] = set()
    for item in spaces:
        if not isinstance(item, Mapping):
            continue
        prefix = str(item.get("prefix") or "").strip()
        number = _catalog_geometry_number(item.get("number"))
        if not prefix or number is None:
            continue
        space_id = str(item.get("space_id") or f"{prefix}{number:02d}")
        key = normalize_space_key(space_id)
        if key in seen:
            continue
        seen.add(key)
        result.append({
            "space_id": space_id,
            "prefix": prefix,
            "number": number,
            "circle_index": item.get("circle_index"),
            "raw_space": item.get("raw_space", ""),
        })
    return result


def _catalog_geometry_row_clusters(
    numbers: Sequence[Mapping[str, Any]],
    image_width: float,
    image_height: float,
) -> Tuple[List[List[Dict[str, Any]]], List[List[Dict[str, Any]]]]:
    """Separate horizontal number bands from right-hand vertical labels."""
    valid: List[Dict[str, Any]] = []
    for raw in numbers:
        if not isinstance(raw, Mapping):
            continue
        number = _catalog_geometry_number(raw.get("number"))
        if number is None:
            continue
        bbox = _catalog_geometry_bbox(raw)
        if bbox is None:
            continue
        x, y, width, height = bbox
        cx, cy = x + width / 2.0, y + height / 2.0
        if not (0 < cx <= image_width * 1.05 and 0 < cy <= image_height * 1.05):
            continue
        item = dict(raw)
        item["number"] = number
        item["_cx"] = cx
        item["_cy"] = cy
        item["_width"] = width
        item["_height"] = height
        valid.append(item)

    # Vertical labels are isolated at the far right.  The 0.87 cut keeps
    # regular horizontal rows while accepting maps with a narrow right gutter.
    vertical = [item for item in valid if item["_cx"] >= image_width * 0.87]
    horizontal = [item for item in valid if item["_cx"] < image_width * 0.87]
    # Tiny 40px fragments are frequently a second OCR tile of a larger
    # grouped bbox (and can contain shifted/misread numbers).  Remove these
    # fragments from the horizontal resolver; vertical labels are handled
    # separately because their genuine bboxes are narrow by design.
    horizontal_widths = [item["_width"] for item in horizontal]
    if horizontal_widths:
        width_floor = statistics.median(horizontal_widths) * 0.75
        horizontal = [item for item in horizontal if item["_width"] >= width_floor]
    heights = [item["_height"] for item in valid]
    median_height = statistics.median(heights) if heights else 20.0
    # Keep adjacent map rows distinct (including the common 40-50px OCR
    # overlap bands), while still merging duplicate boxes for one label.
    y_threshold = max(18.0, min(55.0, median_height * 0.85))

    def by_y(items: Sequence[Dict[str, Any]]) -> List[List[Dict[str, Any]]]:
        if not items:
            return []
        clusters = _cluster_catalog_axis([item["_cy"] for item in items], y_threshold)
        result: List[List[Dict[str, Any]]] = []
        for cluster in clusters:
            lo, hi = min(cluster), max(cluster)
            group = [item for item in items if lo - 1e-6 <= item["_cy"] <= hi + 1e-6]
            result.append(sorted(group, key=lambda item: item["_cx"]))
        return result

    return by_y(horizontal), by_y(vertical)


def _catalog_order_violations(track: Sequence[Mapping[str, Any]], sort_axis: str) -> int:
    """Count adjacent number steps that break the track's dominant direction.

    A genuine booth line is numbered monotonically along its own axis.  Two
    parallel lines that were merged into one cluster interleave their numbers
    and therefore produce many reversals or repeated values.
    """
    ordered = sorted(track, key=lambda item: (float(item[sort_axis]), int(item["number"])))
    steps = [
        int(right["number"]) - int(left["number"])
        for left, right in zip(ordered[:-1], ordered[1:])
    ]
    if not steps:
        return 0
    rising = sum(1 for step in steps if step > 0)
    falling = sum(1 for step in steps if step < 0)
    return len(steps) - max(rising, falling)


def _catalog_split_interleaved_track(
    track: Sequence[Dict[str, Any]],
    cross_axis: str,
    sort_axis: str,
    typical_extent: float,
    *,
    depth: int = 0,
) -> List[List[Dict[str, Any]]]:
    """Split a cluster that merged several parallel booth lines.

    The cross-axis clustering threshold is derived from OCR bbox size, which can
    exceed the centre-to-centre distance of two adjacent parallel columns (for
    example the two number columns of one island).  When the merged cluster is
    not monotonic along its axis, cut it at the widest gap on the cross axis and
    keep the cut only when it removes order violations from the resulting parts.
    """
    members = sorted(track, key=lambda item: (float(item[cross_axis]), float(item[sort_axis])))
    if depth >= 3 or len(members) < 6:
        return [list(members)]
    before = _catalog_order_violations(members, sort_axis)
    if before < max(2, int(len(members) * 0.15)):
        return [list(members)]
    min_gap = max(6.0, typical_extent * 0.2)
    gaps = [
        (float(right[cross_axis]) - float(left[cross_axis]), index)
        for index, (left, right) in enumerate(zip(members[:-1], members[1:]), start=1)
    ]
    gap, cut = max(gaps)
    if gap < min_gap:
        return [list(members)]
    first, second = members[:cut], members[cut:]
    after = _catalog_order_violations(first, sort_axis) + _catalog_order_violations(second, sort_axis)
    if after >= before:
        return [list(members)]
    parts: List[List[Dict[str, Any]]] = []
    for part in (first, second):
        parts.extend(
            _catalog_split_interleaved_track(
                part, cross_axis, sort_axis, typical_extent, depth=depth + 1
            )
        )
    return [
        sorted(part, key=lambda item: (item[sort_axis], item[cross_axis], item["number"]))
        for part in parts
    ]


def _catalog_geometry_axis_tracks(
    numbers: Sequence[Mapping[str, Any]],
    image_width: float,
    image_height: float,
) -> Tuple[List[List[Dict[str, Any]]], List[List[Dict[str, Any]]], int]:
    """Build row and column hypotheses from every valid OCR candidate.

    Unlike the legacy right-gutter split, this treats orientation as a spatial
    property.  It therefore supports portrait maps made entirely of vertical
    columns as well as maps containing horizontal rows and vertical islands.
    """
    valid: List[Dict[str, Any]] = []
    invalid = 0
    for raw in numbers:
        if not isinstance(raw, Mapping):
            invalid += 1
            continue
        number = _catalog_geometry_number(raw.get("number"))
        bbox = _catalog_geometry_bbox(raw)
        if number is None or bbox is None:
            invalid += 1
            continue
        x, y, width, height = bbox
        cx, cy = x + width / 2.0, y + height / 2.0
        if not (0 < cx <= image_width * 1.05 and 0 < cy <= image_height * 1.05):
            invalid += 1
            continue
        item = dict(raw)
        item.update(number=number, _cx=cx, _cy=cy, _width=width, _height=height)
        valid.append(item)
    if not valid:
        return [], [], invalid

    median_width = statistics.median(item["_width"] for item in valid)
    median_height = statistics.median(item["_height"] for item in valid)
    # OCR text boxes are much narrower than the booth-to-booth jitter within a
    # physical line.  Four bbox widths merges that jitter without joining the
    # adjacent folded island (normally separated by several booth widths).
    x_threshold = max(10.0, min(image_width * 0.025, median_width * 0.9))
    y_threshold = max(10.0, min(image_height * 0.025, median_height * 0.9))

    def cluster(axis: str, threshold: float, sort_axis: str) -> List[List[Dict[str, Any]]]:
        groups = _cluster_catalog_axis([item[axis] for item in valid], threshold)
        result: List[List[Dict[str, Any]]] = []
        for values in groups:
            lo, hi = min(values), max(values)
            members = [item for item in valid if lo - 1e-6 <= item[axis] <= hi + 1e-6]
            result.append(sorted(members, key=lambda item: (item[sort_axis], item[axis], item["number"])))
        return result

    columns = cluster("_cx", x_threshold, "_cy")
    columns = [
        part
        for column in columns
        for part in _catalog_split_interleaved_track(column, "_cx", "_cy", median_width)
    ]
    return cluster("_cy", y_threshold, "_cx"), columns, invalid


def _catalog_lcs_length(left: Sequence[int], right: Sequence[int]) -> int:
    table = [0] * (len(right) + 1)
    for value in left:
        previous = 0
        for index, expected in enumerate(right, 1):
            saved = table[index]
            if value == expected:
                table[index] = previous + 1
            else:
                table[index] = max(table[index], table[index - 1])
            previous = saved
    return table[-1]


def _catalog_track_support(
    track: Sequence[Mapping[str, Any]],
    expected_numbers: Sequence[int],
    axis: str,
) -> Tuple[int, float]:
    expected = sorted({int(number) for number in expected_numbers})
    expected_set = set(expected)
    ordered: List[int] = []
    for item in sorted(track, key=lambda value: (float(value[axis]), int(value["number"]))):
        number = int(item["number"])
        if number in expected_set and (not ordered or number != ordered[-1]):
            ordered.append(number)
    unique = set(ordered)
    if not unique:
        return 0, 0.0
    forward = _catalog_lcs_length(ordered, expected)
    backward = _catalog_lcs_length(ordered, list(reversed(expected)))
    return len(unique), max(forward, backward) / len(unique)


def normalize_prefix_text(value: Any) -> str:
    return unicodedata.normalize("NFKC", str(value or "")).strip().casefold()


def _catalog_infer_layout(
    numbers: Sequence[Mapping[str, Any]],
    expected: Sequence[Mapping[str, Any]],
    catalog_info: Mapping[str, Any],
    image_width: float,
    image_height: float,
) -> Dict[str, Any]:
    """Deterministically match catalog prefixes to spatial row/column tracks."""
    order = [str(label) for label in (catalog_info.get("order") or [])]
    for item in expected:
        prefix = str(item["prefix"])
        if prefix not in order:
            order.append(prefix)
    # A candidate that carries its own printed prefix (for example the "企-03"
    # corporate booths) can only describe a catalog circle with that prefix.
    known_prefixes = {normalize_prefix_text(label) for label in order}
    numbers = [
        item
        for item in numbers
        if not (
            isinstance(item, Mapping)
            and str(item.get("prefix") or "").strip()
            and normalize_prefix_text(item.get("prefix")) not in known_prefixes
        )
    ]
    expected_by_prefix = {
        prefix: sorted({int(item["number"]) for item in expected if item["prefix"] == prefix})
        for prefix in order
    }
    rows, columns, invalid = _catalog_geometry_axis_tracks(numbers, image_width, image_height)

    # Catalog orientation is only a prior, but on mixed maps it provides a
    # useful tie-breaker between a sparse real row and a vertical cross-section.
    prior_horizontal = {str(label) for label in (catalog_info.get("horizontal_labels") or [])}
    prior_vertical = {str(label) for label in (catalog_info.get("vertical_labels") or [])}
    prior_is_mixed = bool(prior_horizontal and prior_vertical)
    pair_horizontal = pair_vertical = 0
    valid_candidates = [item for row in rows for item in row]
    unique_candidates = {id(item): item for item in valid_candidates}.values()
    candidate_list = list(unique_candidates)
    for index, left in enumerate(candidate_list):
        for right in candidate_list[index + 1 :]:
            delta = abs(int(left["number"]) - int(right["number"]))
            if not 1 <= delta <= 3:
                continue
            dx = abs(float(left["_cx"]) - float(right["_cx"]))
            dy = abs(float(left["_cy"]) - float(right["_cy"]))
            if math.hypot(dx / image_width, dy / image_height) > 0.16:
                continue
            if dx > dy * 2:
                pair_horizontal += 1
            elif dy > dx * 2:
                pair_vertical += 1
    geometry_is_vertical = pair_vertical > pair_horizontal * 1.35

    # Pair counting can be fooled by islands made of several parallel columns:
    # neighbouring islands share nearly the same numbers at the same y, which
    # looks like horizontal adjacency.  Compare how many candidates sit on a
    # genuinely monotonic line in each direction instead.
    def monotonic_line_items(lines: Sequence[Sequence[Mapping[str, Any]]], sort_axis: str) -> int:
        return sum(
            len(line)
            for line in lines
            if len(line) >= 4
            and _catalog_order_violations(line, sort_axis) <= max(0, len(line) // 10)
        )

    column_evidence = monotonic_line_items(columns, "_cy")
    row_evidence = monotonic_line_items(rows, "_cx")
    if column_evidence >= 8 and column_evidence > row_evidence * 1.5:
        geometry_is_vertical = True
    if geometry_is_vertical:
        prior_is_mixed = False

    # A horizontal row must contain a real number sequence.  Cross-sections of
    # vertical columns contain one repeated number and are rejected here.
    row_candidates: List[Tuple[float, int, int, int]] = []
    prefix_count = max(len(order), 1)
    for prefix_index, prefix in enumerate(order):
        expected_numbers = expected_by_prefix[prefix]
        for row_index, row in enumerate(rows):
            matched, sequence = _catalog_track_support(row, expected_numbers, "_cx")
            coverage = matched / len(expected_numbers) if expected_numbers else 0.0
            # A cross-section through portrait columns can look like a short
            # 01,02,03 row.  A genuine horizontal map has approximately one
            # dense spatial row per catalog prefix, not dozens of y slices.
            plausible_row_count = len(rows) <= max(prefix_count * 2, 6)
            if (
                plausible_row_count
                and matched >= min(3, len(expected_numbers))
                and coverage >= 0.45
                and sequence >= 0.60
            ):
                prior_bonus = 1.0 if prior_is_mixed and prefix in prior_horizontal else 0.0
                prior_penalty = 1.0 if prior_is_mixed and prefix in prior_vertical else 0.0
                row_candidates.append((coverage * 0.75 + sequence * 0.25 + prior_bonus - prior_penalty, prefix_index, row_index, matched))
    horizontal: Dict[str, List[List[Dict[str, Any]]]] = {}
    used_rows: set[int] = set()
    # Stable maximum-score matching; catalog/y order resolves identical rows.
    if geometry_is_vertical:
        row_candidates = []
    for _, prefix_index, row_index, _ in sorted(
        row_candidates,
        key=lambda item: (-item[0], statistics.median(v["_cy"] for v in rows[item[2]]), item[1]),
    ):
        prefix = order[prefix_index]
        if prefix in horizontal or row_index in used_rows:
            continue
        horizontal[prefix] = [rows[row_index]]
        used_rows.add(row_index)

    if prior_is_mixed:
        eligible_rows = sorted(
            [
                row
                for row in rows
                if len({_catalog_geometry_number(item.get("number")) for item in row}) >= 3
                # A physical row is numbered monotonically along x.  A cross
                # section through parallel columns repeats/interleaves numbers.
                and _catalog_order_violations(row, "_cx") <= max(0, len(row) // 10)
            ],
            key=lambda row: statistics.median(item["_cy"] for item in row),
        )
        if len(eligible_rows) >= len(prior_horizontal):
            prior_prefixes = [prefix for prefix in order if prefix in prior_horizontal]
            horizontal = {
                prefix: [row]
                for prefix, row in zip(prior_prefixes, eligible_rows[: len(prior_prefixes)])
            }
        else:
            horizontal = {prefix: tracks for prefix, tracks in horizontal.items() if prefix in prior_horizontal}
        used_rows = {
            rows.index(tracks[0])
            for tracks in horizontal.values()
            if tracks and tracks[0] in rows
        }

    # The score matching above determines which prefixes/rows are horizontal;
    # their final correspondence follows catalog and top-to-bottom spatial
    # order, which is stable even when one row is missing an OCR token.
    if horizontal:
        selected_prefixes = [prefix for prefix in order if prefix in horizontal]
        selected_rows = sorted(
            [tracks[0] for tracks in horizontal.values()],
            key=lambda row: statistics.median(item["_cy"] for item in row),
        )
        horizontal = {prefix: [row] for prefix, row in zip(selected_prefixes, selected_rows)}

    horizontal_item_ids = {
        id(item)
        for row_index in used_rows
        for item in rows[row_index]
    }
    columns = [
        [item for item in column if id(item) not in horizontal_item_ids]
        for column in columns
    ]
    columns = [column for column in columns if column]
    remaining = [prefix for prefix in order if prefix not in horizontal]
    vertical: Dict[str, List[List[Dict[str, Any]]]] = {}

    # Split x-aligned but vertically disconnected islands (for example a short
    # corporate column above an otherwise unrelated numbered column).
    split_columns: List[List[Dict[str, Any]]] = []
    for column in columns:
        ordered_column = sorted(column, key=lambda item: item["_cy"])
        gaps = [right["_cy"] - left["_cy"] for left, right in zip(ordered_column[:-1], ordered_column[1:])]
        typical_gap = statistics.median(gaps) if gaps else 0.0
        split_gap = max(image_height * 0.08, typical_gap * 2.5)
        segments: List[List[Dict[str, Any]]] = [[]]
        for index, item in enumerate(ordered_column):
            if index and gaps[index - 1] > split_gap:
                segments.append([])
            segments[-1].append(item)
        split_columns.extend(segments)
    columns = sorted(split_columns, key=lambda column: (statistics.median(item["_cx"] for item in column), statistics.median(item["_cy"] for item in column)))
    if prior_is_mixed and prior_vertical:
        # In a mixed row/side-column map, vertical components occupy a compact
        # side band.  Remove distant OCR fragments before prefix assignment;
        # this is a spatial relationship, not an event/prefix special case.
        side_columns = [
            column
            for column in columns
            if statistics.median(item["_cx"] for item in column) >= image_width * 0.85
        ]
        if len(side_columns) >= len(prior_vertical):
            columns = side_columns

    # Separate islands at effectively the same x have no left/right ordering.
    # Assign them to consecutive catalog prefixes by expected numeric support,
    # so an upper 01-02 label and lower 01-10 label do not get swapped merely
    # because their x medians differ by a few pixels.
    for index in range(len(columns) - 1):
        left = columns[index]
        right = columns[index + 1]
        x_distance = abs(
            statistics.median(item["_cx"] for item in left)
            - statistics.median(item["_cx"] for item in right)
        )
        if x_distance > statistics.median(item["_width"] for item in left + right):
            continue
        prefix_index = min(index, max(0, len(remaining) - 2))
        left_support = _catalog_track_support(left, expected_by_prefix[remaining[prefix_index]], "_cy")[0]
        right_support = _catalog_track_support(right, expected_by_prefix[remaining[prefix_index]], "_cy")[0]
        if right_support > left_support or (
            right_support == left_support
            and statistics.median(item["_cy"] for item in right)
            < statistics.median(item["_cy"] for item in left)
        ):
            columns[index], columns[index + 1] = right, left

    def vertical_group_score(prefix: str, group: Sequence[Sequence[Mapping[str, Any]]]) -> float:
        expected_numbers = expected_by_prefix[prefix]
        matched_numbers: set[int] = set()
        sequence_sum = 0.0
        useful_tracks = 0
        for track in group:
            matched, sequence = _catalog_track_support(track, expected_numbers, "_cy")
            if matched:
                useful_tracks += 1
                sequence_sum += sequence
                matched_numbers.update(
                    int(item["number"]) for item in track if int(item["number"]) in expected_numbers
                )
        if not useful_tracks or not expected_numbers:
            return -1.0
        coverage = len(matched_numbers) / len(expected_numbers)
        sequence = sequence_sum / useful_tracks
        expected_set = set(expected_numbers)
        precision = len(matched_numbers) / max(
            1,
            len({int(item["number"]) for track in group for item in track}),
        )
        track_sets = [
            {int(item["number"]) for item in track if int(item["number"]) in expected_set}
            for track in group
        ]
        continuity = 0.0
        track_xs = [statistics.median(item["_cx"] for item in track) for track in group]
        if len(track_xs) > 1 and max(track_xs) - min(track_xs) > image_width * 0.12:
            return -1.0
        for left, right in zip(track_sets[:-1], track_sets[1:]):
            if not left or not right:
                continuity -= 0.08
                continue
            overlap = len(left & right) / min(len(left), len(right))
            gap = max(0, min(right) - max(left) - 1, min(left) - max(right) - 1)
            continuity += 0.05 * (1.0 - overlap) - min(gap, 5) * 0.01
        return coverage * 0.68 + sequence * 0.17 + precision * 0.15 + continuity - (len(group) - 1) * 0.008

    # Partition all x tracks jointly.  Greedy assignment steals the second
    # island of one prefix when neighbouring prefixes share the same numeric
    # range; suffix DP evaluates the complete catalog-order correspondence.
    cache: Dict[Tuple[int, int], Tuple[float, Tuple[Tuple[int, int], ...], float]] = {}

    def partition(prefix_index: int, column_index: int) -> Tuple[float, Tuple[Tuple[int, int], ...], float]:
        key = (prefix_index, column_index)
        if key in cache:
            return cache[key]
        if prefix_index >= len(remaining):
            return (-0.03 * (len(columns) - column_index), (), float("inf"))
        candidates: List[Tuple[float, Tuple[Tuple[int, int], ...], float]] = []
        # Evidence from a prefix with only a handful of catalog numbers is weak
        # (any column containing that number "matches"), so it must not steal a
        # column that a numerous prefix needs.  Weight evidence by how many
        # catalog numbers the prefix explains; prefixes with enough numbers keep
        # full weight.  A prefix may also be left without any observed column
        # (an island whose numbers OCR did not read) instead of being forced
        # onto an unrelated one.
        prefix_weight = min(1.0, len(expected_by_prefix[remaining[prefix_index]]) / 8.0)
        suffix_score, suffix, suffix_margin = partition(prefix_index + 1, column_index)
        candidates.append((
            suffix_score - 0.7 * prefix_weight,
            ((column_index, 0),) + suffix,
            suffix_margin,
        ))
        max_start = min(len(columns), column_index + 4)
        for start in range(column_index, max_start):
            max_count = min(4, len(columns) - start)
            for count in range(1, max_count + 1):
                group_score = vertical_group_score(remaining[prefix_index], columns[start : start + count])
                if group_score < 0:
                    continue
                suffix_score, suffix, suffix_margin = partition(prefix_index + 1, start + count)
                total = group_score * prefix_weight + suffix_score - 0.04 * (start - column_index)
                candidates.append((total, ((start, count),) + suffix, suffix_margin))
        if not candidates:
            best = (-float("inf"), (), 0.0)
        else:
            candidates.sort(key=lambda item: (-item[0], item[1]))
            best_score, best_assignment, suffix_margin = candidates[0]
            local_margin = best_score - candidates[1][0] if len(candidates) > 1 else float("inf")
            best = (best_score, best_assignment, min(local_margin, suffix_margin))
        cache[key] = best
        return best

    _, assignments, partition_margin = partition(0, 0)
    for prefix, assignment in zip(remaining, assignments):
        start, count = assignment
        vertical[prefix] = columns[start : start + count]

    return {
        "horizontal": horizontal,
        "vertical": vertical,
        "horizontal_labels": list(horizontal),
        "vertical_labels": list(vertical),
        "invalid_candidates": invalid,
        "partition_margin": partition_margin,
    }


def _catalog_monotonic_observations(
    row: Sequence[Mapping[str, Any]],
    expected_numbers: Sequence[int],
) -> Dict[int, float]:
    """Choose at most one observation per number in a monotonic row.

    OCR tiles can emit the same token more than once.  Taking the candidate
    closest to the monotonic number order (then the narrowest bbox) prevents a
    duplicate from shifting the lattice while remaining deterministic.
    """
    expected = [int(value) for value in expected_numbers if 1 <= int(value) <= 99]
    if not expected or not row:
        return {}
    candidates: Dict[int, List[Mapping[str, Any]]] = defaultdict(list)
    for item in row:
        number = _catalog_geometry_number(item.get("number"))
        if number in expected:
            candidates[number].append(item)
    selected: Dict[int, float] = {}
    previous_x = -float("inf")
    for number in expected:
        choices = candidates.get(number) or []
        if not choices:
            continue
        ranked = sorted(
            choices,
            key=lambda item: (
                0 if float(item.get("_cx", 0)) > previous_x else 1,
                float(item.get("_cx", 0)),
                float(item.get("_width", 0)),
            ),
        )
        chosen = ranked[0]
        x = float(chosen.get("_cx", 0))
        if x <= previous_x:
            continue
        selected[number] = x
        previous_x = x
    return selected


def _catalog_lcs_observations(
    row: Sequence[Mapping[str, Any]],
    expected_numbers: Sequence[int],
) -> Dict[int, float]:
    """Align OCR tokens to an ordered number sequence using LCS.

    Unlimited-OCR may duplicate tile edges or substitute one digit.  Exact
    monotonic matches are retained; unmatched tokens are intentionally treated
    as missing/imputed rather than allowed to shift every later slot.
    """
    observations, _ = _catalog_lcs_alignment(row, expected_numbers)
    return observations


def _catalog_lcs_alignment(
    row: Sequence[Mapping[str, Any]],
    expected_numbers: Sequence[int],
) -> Tuple[Dict[int, float], int]:
    """Return the strongest LCS alignment and its number-to-x direction.

    Rows are spatially sorted from left to right, but catalog numbering can run
    in either direction.  Comparing both catalog orders here prevents a valid
    right-to-left row from being reduced to one retained token before lattice
    construction.
    """
    expected = [int(value) for value in expected_numbers if 1 <= int(value) <= 99]
    tokens = sorted(
        [item for item in row if _catalog_geometry_number(item.get("number")) is not None],
        key=lambda item: float(item.get("_cx", _number_center(item)[0])),
    )
    if not expected or not tokens:
        return {}, 1
    values = [_catalog_geometry_number(item.get("number")) for item in tokens]
    # Keep one token for an adjacent duplicate before the DP; this is both
    # deterministic and matches the tile-overlap failure mode.
    deduped: List[Mapping[str, Any]] = []
    for item, value in zip(tokens, values):
        if deduped and value == _catalog_geometry_number(deduped[-1].get("number")):
            continue
        deduped.append(item)
    tokens = deduped
    values = [_catalog_geometry_number(item.get("number")) for item in tokens]
    n = len(tokens)

    def align(ordered_expected: Sequence[int]) -> Dict[int, float]:
        m = len(ordered_expected)
        table = [[0] * (m + 1) for _ in range(n + 1)]
        for i in range(n - 1, -1, -1):
            for j in range(m - 1, -1, -1):
                match = (
                    1 + table[i + 1][j + 1]
                    if values[i] == ordered_expected[j]
                    else 0
                )
                table[i][j] = max(match, table[i + 1][j], table[i][j + 1])
        result: Dict[int, float] = {}
        i = j = 0
        while i < n and j < m:
            if (
                values[i] == ordered_expected[j]
                and table[i][j] == 1 + table[i + 1][j + 1]
            ):
                result[int(ordered_expected[j])] = float(
                    tokens[i].get("_cx", _number_center(tokens[i])[0])
                )
                i += 1
                j += 1
            elif table[i + 1][j] >= table[i][j + 1]:
                i += 1
            else:
                j += 1
        return result

    forward = align(expected)
    reverse = align(list(reversed(expected)))
    if len(reverse) > len(forward):
        return reverse, -1
    if len(forward) > len(reverse):
        return forward, 1

    # Equal LCS lengths occur for sparse rows.  Use the observed endpoint trend
    # only as a deterministic tie-breaker; a singleton keeps the legacy LTR
    # default and will normally be rejected later by the observation gate.
    distinct_values = [value for index, value in enumerate(values) if value not in values[:index]]
    if len(distinct_values) >= 2 and distinct_values[-1] < distinct_values[0]:
        return reverse, -1
    return forward, 1


def _catalog_global_lattice(
    observations: Sequence[Mapping[int, float]],
    expected_numbers: Sequence[int],
    directions: Optional[Sequence[int]] = None,
) -> Dict[int, float]:
    """Build one robust x lattice from all horizontal rows."""
    expected = sorted({int(value) for value in expected_numbers if 1 <= int(value) <= 99})
    by_number: Dict[int, List[float]] = defaultdict(list)
    for row in observations:
        for number, x in row.items():
            by_number[int(number)].append(float(x))
    direct = {
        number: (
            max(xs)
            if len(xs) >= 2 and max(xs) - min(xs) > 60.0
            else statistics.median(xs)
        )
        for number, xs in by_number.items()
        if xs
    }
    slopes: List[float] = []
    direction_votes: List[int] = []
    for index, row in enumerate(observations):
        row_direction = (
            int(directions[index])
            if directions is not None and index < len(directions)
            else 0
        )
        ordered_numbers = sorted(int(number) for number in row)
        for left, right in zip(ordered_numbers[:-1], ordered_numbers[1:]):
            if right == left:
                continue
            slope = (float(row[right]) - float(row[left])) / (right - left)
            if not math.isfinite(slope) or abs(slope) <= 1e-9:
                continue
            slope_direction = 1 if slope > 0 else -1
            if row_direction and slope_direction != row_direction:
                continue
            slopes.append(slope)
            direction_votes.append(row_direction or slope_direction)

    if not slopes and len(direct) >= 2:
        direct_numbers = sorted(direct)
        slopes = [
            (direct[right] - direct[left]) / (right - left)
            for left, right in zip(direct_numbers[:-1], direct_numbers[1:])
            if right > left and abs(direct[right] - direct[left]) > 1e-9
        ]
        direction_votes.extend(1 if slope > 0 else -1 for slope in slopes)

    dominant_direction = 1
    if direction_votes and sum(direction_votes) < 0:
        dominant_direction = -1
    consistent_slopes = [
        slope for slope in slopes if (slope > 0) == (dominant_direction > 0)
    ]
    spacing = statistics.median(consistent_slopes) if consistent_slopes else 0.0
    if abs(spacing) <= 1e-9:
        # A single row may have only one OCR token.  Keep the fallback
        # data-derived and bounded; callers can reject a low-coverage result.
        spacing = float(dominant_direction)
    lattice: Dict[int, float] = dict(direct)
    if direct:
        anchor_number = min(direct, key=lambda number: (len(by_number[number]) * -1, number))
        anchor_x = direct[anchor_number]
        for number in expected:
            lattice.setdefault(number, anchor_x + spacing * (number - anchor_number))
    return {number: lattice[number] for number in expected if number in lattice}


def _catalog_geometry_group_center(
    expected: Mapping[str, Any],
    centers: Mapping[Tuple[str, int], Tuple[float, float]],
) -> Optional[Tuple[float, float]]:
    prefix = str(expected.get("prefix") or "")
    number = _catalog_geometry_number(expected.get("number"))
    if not prefix or number is None:
        return None
    raw_space = str(expected.get("raw_space") or "")
    resolved_space = str(expected.get("resolved_space") or raw_space)
    members = expand_circle_space_ids(resolved_space, expected.get("hall")) if resolved_space else []
    member_numbers = [int(item["number"]) for item in members if item.get("prefix") == prefix]
    if len(member_numbers) <= 1:
        return centers.get((prefix, number))
    points = [centers.get((prefix, member)) for member in member_numbers]
    points = [point for point in points if point is not None]
    if not points:
        return None
    return (
        statistics.mean(point[0] for point in points),
        statistics.mean(point[1] for point in points),
    )


def _catalog_reference_vertical_slope(
    number: int,
    track_x: float,
    models: Sequence[
        Tuple[str, List[int], float, float, float]
    ],
) -> Optional[float]:
    """Return a signed slope from nearby strongly observed vertical geometry.

    A singleton/sparse track has no usable pitch of its own.  Borrow only the
    Y-per-number slope from a track backed by at least three OCR observations;
    the sparse track keeps its own X axis and its own observed Y anchor.

    Ranking uses only OCR geometry/numbering:
    1. a model whose observed number span contains the target,
    2. spatially nearest X axis,
    3. nearest observed number,
    4. stronger observation count.

    No event pin/calibration data participates.
    """

    usable = [
        model
        for model in models
        if (
            len(model[1]) >= 3
            and math.isfinite(model[2])
            and math.isfinite(model[3])
            and math.isfinite(model[4])
            and abs(model[2]) > 1e-9
            and model[4] > 0
            and abs(model[2]) >= model[4] * 0.5
        )
    ]
    if not usable:
        return None

    pitches = [float(model[4]) for model in usable]
    if max(pitches) > min(pitches) * 1.5:
        # A single borrowed scale is unsafe when the available strong tracks
        # disagree materially.  Let the caller fail closed instead of mixing
        # unrelated vertical geometries.
        return None

    chosen = min(
        usable,
        key=lambda model: (
            0
            if min(model[1]) <= number <= max(model[1])
            else 1,
            abs(float(model[3]) - float(track_x)),
            min(abs(number - observed) for observed in model[1]),
            -len(model[1]),
            model[0],
        ),
    )
    return float(chosen[2])


def _build_catalog_geometry_grid(
    numbers: Sequence[Mapping[str, Any]],
    catalog_info: Mapping[str, Any],
    image_size: Any,
) -> List[Dict[str, Any]]:
    """Resolve catalog booth centres directly from OCR geometry.

    The resolver intentionally has no event pin/calibration inputs.  Horizontal
    rows share a robust number-indexed lattice; vertical labels use the OCR
    text centre minus a bbox-derived left offset.  Expanded range members are
    emitted with the same centre as their source circle.
    """
    image_width, image_height = _catalog_geometry_grid_dimensions(image_size)
    expected = _catalog_expected_spaces(catalog_info)
    if not expected:
        return []
    layout = _catalog_infer_layout(numbers, expected, catalog_info, image_width, image_height)
    horizontal_labels = list(layout["horizontal_labels"])
    vertical_labels = set(layout["vertical_labels"])

    # Map observed y clusters to catalog labels in order.  If OCR reports an
    # extra decorative row, select the densest clusters rather than letting it
    # shift all subsequent rows.
    expected_horizontal = {
        label: sorted({int(item["number"]) for item in expected if item["prefix"] == label})
        for label in horizontal_labels
    }
    row_observations: Dict[str, Dict[int, float]] = {}
    row_directions: Dict[str, int] = {}
    row_y: Dict[str, float] = {}
    observed_expected_numbers = [number for values in expected_horizontal.values() for number in values]
    if observed_expected_numbers:
        number_range = list(range(min(observed_expected_numbers), max(observed_expected_numbers) + 1))
    else:
        number_range = []
    all_numbers = number_range
    for label in horizontal_labels:
        assigned = layout["horizontal"].get(label) or []
        row = assigned[0] if assigned else []
        observations, direction = _catalog_lcs_alignment(row, number_range)
        row_observations[label] = observations
        row_directions[label] = direction
        if row:
            row_y[label] = statistics.median(item["_cy"] for item in row)
    lattice = _catalog_global_lattice(
        [row_observations[label] for label in horizontal_labels],
        all_numbers,
        [row_directions[label] for label in horizontal_labels],
    )
    centers: Dict[Tuple[str, int], Tuple[float, float]] = {}
    for label in horizontal_labels:
        observations = row_observations.get(label, {})
        y = row_y.get(label)
        if y is None and row_y:
            y = statistics.median(row_y.values())
        if y is None:
            continue
        for number in expected_horizontal.get(label, []):
            centers[(label, number)] = (float(lattice.get(number, observations.get(number, 0.0))), float(y))

    # Vertical labels: assign y clusters by catalog order and derive a stable
    # left offset from observed bbox widths (not from pin/calibration values).
    vertical_expected = [item for item in expected if item["prefix"] in vertical_labels]
    by_prefix_vertical: Dict[str, List[Dict[str, Any]]] = defaultdict(list)
    for item in vertical_expected:
        by_prefix_vertical[item["prefix"]].append(item)
    vertical_prefix_order = list(layout["vertical_labels"])

    # Sparse/singleton vertical fragments cannot derive their own pitch. Build
    # a read-only pool of strong OCR-derived tracks so such fragments can
    # borrow a signed Y-per-number slope while retaining their own X axis/Y
    # anchor.
    vertical_reference_models: List[
        Tuple[str, List[int], float, float, float]
    ] = []

    for reference_prefix in vertical_prefix_order:
        reference_tracks = (
            layout["vertical"].get(reference_prefix) or []
        )

        for reference_track in reference_tracks:
            observations = sorted({
                int(number): float(candidate["_cy"])
                for candidate in reference_track
                for number in [
                    _catalog_geometry_number(
                        candidate.get("number")
                    )
                ]
                if number is not None
            }.items())

            if len(observations) < 3:
                continue

            observed_numbers = [
                number for number, _ in observations
            ]

            slopes = [
                (right_y - left_y)
                / (right_number - left_number)
                for (
                    (left_number, left_y),
                    (right_number, right_y),
                ) in zip(observations[:-1], observations[1:])
                if right_number != left_number
            ]

            finite_slopes = [
                slope
                for slope in slopes
                if math.isfinite(slope)
                and abs(slope) > 1e-9
            ]

            if not finite_slopes:
                continue

            slope = statistics.median(finite_slopes)
            pitch = statistics.median(
                abs(value) for value in finite_slopes
            )
            track_x = statistics.median(
                float(candidate["_cx"])
                for candidate in reference_track
            )

            if (
                not math.isfinite(slope)
                or not math.isfinite(pitch)
                or pitch <= 0
            ):
                continue

            vertical_reference_models.append(
                (
                    reference_prefix,
                    observed_numbers,
                    slope,
                    track_x,
                    pitch,
                )
            )

    for prefix in vertical_prefix_order:
        expected_items = sorted(by_prefix_vertical.get(prefix, []), key=lambda item: item["number"])
        if not expected_items:
            continue
        tracks = layout["vertical"].get(prefix) or []
        row = [item for track in tracks for item in track]
        widths = [float(item["_width"]) for item in row]
        # Grounding bbox width is not a booth displacement: in ordinary
        # vertical islands its centre already identifies the printed booth
        # number.  The Aria-style far-right gutter is the exception, where
        # labels sit immediately to the right of the booth strip.  Detect that
        # spatially rather than applying the old width subtraction everywhere.
        track_center_x = statistics.median(float(item["_cx"]) for item in row) if row else 0.0
        vertical_offset = (
            statistics.median(widths) * 0.95
            if horizontal_labels and widths and track_center_x >= image_width * 0.90
            else 0.0
        )
        by_number: Dict[int, List[Dict[str, Any]]] = defaultdict(list)
        for candidate in row:
            number = _catalog_geometry_number(candidate.get("number"))
            if number is not None:
                by_number[number].append(candidate)
        accepted_observed_numbers: set[int] = set()
        track_models: List[Tuple[List[int], float, float, float, float]] = []
        zero_slope_fallbacks: Dict[
            int,
            Tuple[List[int], float, float, Dict[int, List[Dict[str, Any]]]],
        ] = {}
        for track in tracks:
            relevant = [item for item in track if int(item["number"]) in by_number]
            observations = sorted({int(item["number"]): float(item["_cy"]) for item in relevant}.items())
            observed_numbers = [number for number, _ in observations]
            slopes = [
                (right_y - left_y) / (right_number - left_number)
                for (left_number, left_y), (right_number, right_y) in zip(observations[:-1], observations[1:])
                if right_number != left_number
            ]
            slope = statistics.median(slopes) if slopes else 0.0
            intercept = statistics.median([y - slope * number for number, y in observations]) if observations else 0.0
            track_x = statistics.median(float(candidate["_cx"]) for candidate in track) - vertical_offset
            pitch = statistics.median(abs(value) for value in slopes) if slopes else 0.0
            track_models.append((observed_numbers, slope, intercept, track_x, pitch))

        for item in expected_items:
            number = item["number"]
            choices = by_number.get(number) or []
            observation = sorted(
                choices,
                key=lambda candidate: (
                    float(candidate.get("_width", 0)),
                    float(candidate.get("_cx", 0)),
                    float(candidate.get("_cy", 0)),
                ),
            )[0] if choices else None
            # An exact OCR number at a folded endpoint may be a duplicate or a
            # misread from the neighbouring connector.  Validate it against a
            # supported assigned-track model before preferring it over the
            # sequence extrapolation.  Singleton fragments are not models.
            adjacent_models = [
                model
                for model in track_models
                if len(model[0]) >= 3
                and min(model[0]) - 1 <= number <= max(model[0]) + 1
                and model[4] > 0
            ]
            supported_models = [
                model
                for model in adjacent_models
                if observation is not None
                and abs(float(observation["_cx"]) - model[3])
                <= max(10.0, model[4] * 0.35)
            ]
            if observation is not None and number >= 3 and adjacent_models and not supported_models:
                observation = None
            if observation is not None and supported_models:
                model_residual = min(
                    abs(float(observation["_cy"]) - (model[1] * number + model[2])) / model[4]
                    for model in supported_models
                )
                if model_residual > 0.75:
                    observation = None
            if observation is not None:
                centers[(prefix, number)] = (
                    float(observation["_cx"]) - vertical_offset,
                    float(observation["_cy"]),
                )
                accepted_observed_numbers.add(int(number))
                continue

            sequence_models = [
                model
                for model in track_models
                if len(model[0]) >= 3 and model[4] > 0
            ]
            usable_models = sequence_models or [model for model in track_models if model[0]]
            if not usable_models:
                continue
            chosen_model = min(
                usable_models,
                key=lambda model: (
                    0 if min(model[0]) <= number <= max(model[0]) else 1,
                    min(abs(number - observed) for observed in model[0]),
                    model[3],
                ),
            )
            observed_numbers, slope, intercept, track_x, _ = chosen_model
            chosen_track_index = next(
                index
                for index, model in enumerate(track_models)
                if model is chosen_model
            )
            chosen_track_by_number: Dict[
                int,
                List[Dict[str, Any]],
            ] = defaultdict(list)
            for candidate in tracks[chosen_track_index]:
                candidate_number = _catalog_geometry_number(
                    candidate.get("number")
                )
                if candidate_number is not None:
                    chosen_track_by_number[candidate_number].append(candidate)
            if abs(slope) <= 1e-9:
                nearest = min(observed_numbers, key=lambda observed: abs(number - observed))
                nearest_candidates = chosen_track_by_number.get(nearest) or []

                # The old fallback copied nearest_y verbatim for every
                # missing number, collapsing distinct booths onto one pin.
                # Keep this sparse track's own observed anchor but borrow a
                # signed pitch from strongly observed vertical geometry.
                reference_slope = _catalog_reference_vertical_slope(
                    number,
                    track_x,
                    vertical_reference_models,
                )

                if not nearest_candidates or reference_slope is None:
                    # Fail closed: without any observed anchor or independently
                    # observed vertical pitch, omitting this inferred slot is
                    # safer than emitting several distinct circles at the same
                    # point.
                    continue

                zero_slope_fallbacks[int(number)] = (
                    list(observed_numbers),
                    float(reference_slope),
                    float(track_x),
                    {
                        key: list(value)
                        for key, value in chosen_track_by_number.items()
                    },
                )

                anchor_y = statistics.median(
                    float(candidate["_cy"])
                    for candidate in nearest_candidates
                )
                predicted_y = anchor_y + reference_slope * (number - nearest)
            else:
                predicted_y = slope * number + intercept

            if not math.isfinite(predicted_y):
                continue
            centers[(prefix, number)] = (track_x, predicted_y)

        # Folded columns commonly end in a detached horizontal 02/01 pair.
        # When OCR instead places those two tokens vertically (or collapses
        # them), derive the connector from the two long-track axes and their
        # local pitch.  This uses only assigned OCR geometry and numbering.
        # An exactly observed 01/02 that already agrees with its own track model
        # is a real printed number, not a collapsed connector token; only
        # unobserved/rejected endpoints are re-derived from the fold geometry.
        if {1, 2}.issubset({item["number"] for item in expected_items}) and not {
            1,
            2,
        }.issubset(accepted_observed_numbers):
            strong_models = [model for model in track_models if len(model[0]) >= 3 and model[4] > 0]
            if len(strong_models) >= 2:
                pair = centers.get((prefix, 1)), centers.get((prefix, 2))
                pair_is_horizontal = bool(
                    pair[0]
                    and pair[1]
                    and abs(pair[0][1] - pair[1][1])
                    <= statistics.median(model[4] for model in strong_models) * 0.5
                    and abs(pair[0][0] - pair[1][0]) > 1.0
                )
                if not pair_is_horizontal:
                    left_model, right_model = sorted(strong_models, key=lambda model: model[3])[:2]
                    local_pitch = statistics.median([left_model[4], right_model[4]])
                    midpoint_x = (left_model[3] + right_model[3]) / 2.0
                    endpoint_y_values = [point[1] for point in pair if point is not None]
                    if endpoint_y_values:
                        endpoint_y = min(endpoint_y_values)
                    else:
                        endpoint_y = max(
                            left_model[1] * 2 + left_model[2],
                            right_model[1] * 2 + right_model[2],
                        )
                    centers[(prefix, 2)] = (midpoint_x - local_pitch / 2.0, endpoint_y)
                    centers[(prefix, 1)] = (midpoint_x + local_pitch / 2.0, endpoint_y)

        # A folded zero-slope track can still produce two distinct inferred
        # slots at the same rounded point when both slots use their own
        # rejected OCR token as the nearest anchor.  Re-anchor only the
        # synthetic zero-slope slots that participate in such a collision,
        # preferring the smallest deterministic move that clears every other
        # distinct circle.  Exact observations and grouped members are left
        # untouched.
        if zero_slope_fallbacks:
            expected_by_number = {
                int(item["number"]): item
                for item in expected_items
            }
            grouped_numbers: set[int] = set()
            for item in expected_items:
                raw_space = str(item.get("raw_space") or "")
                resolved_space = str(
                    item.get("resolved_space")
                    or raw_space
                )
                members = (
                    expand_circle_space_ids(
                        resolved_space,
                        item.get("hall"),
                    )
                    if resolved_space
                    else []
                )
                member_numbers = {
                    int(member["number"])
                    for member in members
                    if member.get("prefix") == prefix
                }
                if len(member_numbers) > 1:
                    grouped_numbers.update(member_numbers)

            def circle_identity(number: int) -> Any:
                item = expected_by_number[number]
                identity = item.get("circle_index")
                if identity is None:
                    return normalize_space_key(str(item["space_id"]))
                return (
                    identity,
                    item.get("prefix"),
                    item.get("raw_space"),
                )

            def current_points() -> Dict[int, Tuple[float, float]]:
                return {
                    number: centers[(prefix, number)]
                    for number in expected_by_number
                    if (prefix, number) in centers
                }

            def collision_threshold(
                points: Mapping[int, Tuple[float, float]],
            ) -> Tuple[float, bool]:
                unique_points: List[Tuple[Any, float, float]] = []
                seen: set[Tuple[Any, int, int]] = set()
                for number, point in points.items():
                    if number in grouped_numbers:
                        continue
                    identity = circle_identity(number)
                    key = (
                        identity,
                        round(float(point[0])),
                        round(float(point[1])),
                    )
                    if key in seen:
                        continue
                    seen.add(key)
                    unique_points.append(
                        (
                            identity,
                            float(round(point[0])),
                            float(round(point[1])),
                        )
                    )

                distances = [
                    math.hypot(right[1] - left[1], right[2] - left[2])
                    for index, left in enumerate(unique_points)
                    for right in unique_points[index + 1:]
                    if left[0] != right[0]
                ]
                positive = [distance for distance in distances if distance > 1.0]
                if not positive:
                    return 1.0, False
                local_pitch = statistics.median(
                    sorted(positive)[
                        :max(1, len(unique_points) // 2)
                    ]
                )
                return max(2.0, local_pitch * 0.20), True

            def candidate_for_anchor(
                number: int,
                anchor: int,
                fallback: Tuple[
                    List[int],
                    float,
                    float,
                    Dict[int, List[Dict[str, Any]]],
                ],
            ) -> Optional[Tuple[float, float]]:
                choices = fallback[3].get(anchor) or []
                if not choices:
                    return None
                anchor_y = statistics.median(
                    float(candidate["_cy"])
                    for candidate in choices
                )
                point = (
                    fallback[2],
                    anchor_y + fallback[1] * (number - anchor),
                )
                if not all(math.isfinite(float(value)) for value in point):
                    return None
                if not (
                    0.0 <= point[0] <= image_width
                    and 0.0 <= point[1] <= image_height
                ):
                    return None
                return point

            for _ in range(max(1, len(zero_slope_fallbacks))):
                points = current_points()
                threshold, has_positive = collision_threshold(points)
                pairs = []
                point_numbers = sorted(points)
                for index, left_number in enumerate(point_numbers):
                    for right_number in point_numbers[index + 1:]:
                        if (
                            left_number in grouped_numbers
                            or right_number in grouped_numbers
                        ):
                            continue
                        if circle_identity(left_number) == circle_identity(right_number):
                            continue
                        left_point = points[left_number]
                        right_point = points[right_number]
                        distance = math.hypot(
                            round(right_point[0]) - round(left_point[0]),
                            round(right_point[1]) - round(left_point[1]),
                        )
                        is_near = (
                            distance <= threshold
                            if has_positive
                            else distance <= 1.0
                        )
                        if is_near:
                            pairs.append((distance, left_number, right_number))

                if not pairs:
                    break

                changed = False
                for _, left_number, right_number in sorted(pairs):
                    targets = [
                        number
                        for number in (left_number, right_number)
                        if (
                            number in zero_slope_fallbacks
                            and number not in grouped_numbers
                        )
                    ]
                    best_option = None
                    for target in targets:
                        fallback = zero_slope_fallbacks[target]
                        current = points[target]
                        anchors = sorted(
                            set(fallback[0]),
                            key=lambda anchor: (
                                abs(target - anchor),
                                anchor,
                            ),
                        )
                        for anchor in anchors:
                            candidate_point = candidate_for_anchor(
                                target,
                                anchor,
                                fallback,
                            )
                            if candidate_point is None:
                                continue
                            if (
                                round(candidate_point[0]) == round(current[0])
                                and round(candidate_point[1]) == round(current[1])
                            ):
                                continue
                            candidate_collides = False
                            for other, other_point in points.items():
                                if other == target:
                                    continue
                                if other in grouped_numbers:
                                    continue
                                if circle_identity(target) == circle_identity(other):
                                    continue
                                distance = math.hypot(
                                    round(candidate_point[0]) - round(other_point[0]),
                                    round(candidate_point[1]) - round(other_point[1]),
                                )
                                is_near = (
                                    distance <= threshold
                                    if has_positive
                                    else distance <= 1.0
                                )
                                if is_near:
                                    candidate_collides = True
                                    break
                            if candidate_collides:
                                continue
                            score = (
                                abs(candidate_point[1] - current[1]),
                                abs(target - anchor),
                                anchor,
                                target,
                            )
                            if best_option is None or score < best_option[0]:
                                best_option = (score, target, candidate_point)
                    if best_option is not None:
                        _, target, candidate_point = best_option
                        centers[(prefix, target)] = candidate_point
                        changed = True
                        break
                if not changed:
                    break

    result: List[Dict[str, Any]] = []
    for item in expected:
        point = _catalog_geometry_group_center(item, centers)
        if point is None:
            continue
        x, y = point
        result.append({
            "space_id": item["space_id"],
            "number": f"{item['number']:02d}",
            "x": int(round(x)),
            "y": int(round(y)),
            "normalized_x": round(x / image_width, 9),
            "normalized_y": round(y / image_height, 9),
            "row": item["prefix"],
            "col": item["number"],
        })
    return result


def _catalog_geometry_quality(
    numbers: Sequence[Mapping[str, Any]],
    catalog_info: Mapping[str, Any],
    grid: Sequence[Mapping[str, Any]],
    image_size: Any,
) -> Dict[str, Any]:
    """Compute deterministic resolver diagnostics and the generation gate."""
    image_width, image_height = _catalog_geometry_grid_dimensions(image_size)
    expected = _catalog_expected_spaces(catalog_info)
    layout = _catalog_infer_layout(numbers, expected, catalog_info, image_width, image_height)
    expected_keys = {normalize_space_key(item["space_id"]) for item in expected}
    output_keys = {normalize_space_key(str(item.get("space_id") or "")) for item in grid}
    complete_count = len(expected_keys & output_keys)
    expected_count = len(expected_keys)

    # Match OCR evidence one-to-one to catalog circles.  Expanded range members
    # intentionally share one circle identity and therefore receive joint
    # credit, but one OCR token can never make several unrelated prefixes look
    # observed merely because their generated slots are nearby.
    observed_keys: set[str] = set()
    residuals: List[float] = []
    expected_by_key = {
        normalize_space_key(item["space_id"]): item
        for item in expected
    }
    circle_grid: Dict[Any, List[Tuple[str, int, float, float]]] = defaultdict(list)
    for item in grid:
        key = normalize_space_key(str(item.get("space_id") or ""))
        expected_item = expected_by_key.get(key)
        if expected_item is None:
            continue
        try:
            number = int(str(item.get("number") or "0"))
            x = float(item.get("x", 0))
            y = float(item.get("y", 0))
        except (TypeError, ValueError):
            continue
        circle_identity = expected_item.get("circle_index")
        if circle_identity is None:
            circle_identity = key
        else:
            circle_identity = (
                circle_identity,
                expected_item.get("prefix"),
                expected_item.get("raw_space"),
            )
        circle_grid[circle_identity].append((key, number, x, y))

    # Associate OCR candidates to circle geometry globally.  Iteration-order
    # greedy matching can consume a near duplicate for the wrong circle;
    # Hungarian assignment keeps one-to-one evidence deterministic while
    # preserving grouped/range circle identity.
    targets: List[Dict[str, Any]] = []
    for circle_identity, slots in circle_grid.items():
        for key, number, x, y in slots:
            expected_item = expected_by_key.get(key)
            if expected_item is None:
                continue
            targets.append(
                {
                    "space_id": key,
                    "prefix": expected_item.get("prefix"),
                    "number": number,
                    "center_x": x,
                    "center_y": y,
                    "group_identity": repr(circle_identity),
                }
            )
    association = global_min_cost_association(
        numbers,
        targets,
        distance_threshold=max(110.0, image_width * 0.045, image_height * 0.07),
        require_number=True,
        require_prefix_when_present=True,
        group_aware=True,
    )
    for match in association.get("matches", []):
        distance = match.get("distance_px")
        if distance is None:
            continue
        for target_index in match.get("target_indices", []):
            if 0 <= int(target_index) < len(targets):
                observed_keys.add(str(targets[int(target_index)]["space_id"]))
        residuals.append(float(distance))

    # Duplicate candidates are useful ambiguity diagnostics but do not make a
    # valid map fail by themselves.
    horizontal_rows = [tracks[0] for tracks in layout["horizontal"].values() if tracks]
    vertical_rows = [track for tracks in layout["vertical"].values() for track in tracks]
    ambiguous = 0
    for row in list(horizontal_rows) + list(vertical_rows):
        counts: Dict[int, int] = defaultdict(int)
        for raw in row:
            number = _catalog_geometry_number(raw.get("number"))
            if number is not None:
                counts[number] += 1
        ambiguous += sum(max(0, count - 1) for count in counts.values())

    horizontal_labels = set(layout["horizontal_labels"])
    vertical_labels = set(layout["vertical_labels"])
    horizontal_directions: Dict[str, int] = {}
    for prefix, tracks in layout["horizontal"].items():
        row = tracks[0] if tracks else []
        expected_numbers = sorted(
            {int(item["number"]) for item in expected if item["prefix"] == prefix}
        )
        _, horizontal_directions[prefix] = _catalog_lcs_alignment(
            row,
            expected_numbers,
        )
    monotonic = True
    by_prefix: Dict[str, List[Mapping[str, Any]]] = defaultdict(list)
    for item in grid:
        by_prefix[str(item.get("row") or "")].append(item)
    for prefix, items in by_prefix.items():
        ordered = sorted(items, key=lambda item: int(str(item.get("number") or "0")))
        if prefix in vertical_labels and prefix not in horizontal_labels:
            # Folded/sparse vertical islands legitimately reverse direction or
            # share one circle centre.  Track sequence support was already
            # validated during assignment; do not impose a second global-axis
            # monotonic rule here.
            continue
        else:
            values = [float(item.get("x", 0)) for item in ordered]
            direction = horizontal_directions.get(prefix, 1)
            if direction < 0:
                violates_direction = any(
                    right > left for left, right in zip(values[:-1], values[1:])
                )
            else:
                violates_direction = any(
                    right < left for left, right in zip(values[:-1], values[1:])
                )
            if violates_direction:
                monotonic = False
        if not monotonic:
            break

    coverage = complete_count / expected_count if expected_count else 0.0
    out_of_bounds = 0
    for item in grid:
        try:
            point_x = float(item.get("x", 0))
            point_y = float(item.get("y", 0))
        except (TypeError, ValueError):
            out_of_bounds += 1
            continue
        if not (
            math.isfinite(point_x)
            and math.isfinite(point_y)
            and 0 <= point_x <= image_width
            and 0 <= point_y <= image_height
        ):
            out_of_bounds += 1
    observed_coverage = len(observed_keys) / expected_count if expected_count else 0.0
    residual = statistics.median(residuals) if residuals else None
    # Distinct catalog circles may not collapse onto effectively the same pin.
    # Expanded members of one grouped/range circle intentionally share a centre.
    near_duplicate_circles = 0
    grid_by_prefix: Dict[str, List[Tuple[Any, float, float]]] = defaultdict(list)
    seen_circle_points: set[Tuple[Any, int, int]] = set()
    for item in grid:
        key = normalize_space_key(str(item.get("space_id") or ""))
        expected_item = expected_by_key.get(key)
        if expected_item is None:
            continue
        identity: Any = expected_item.get("circle_index")
        if identity is None:
            identity = key
        else:
            identity = (identity, expected_item.get("prefix"), expected_item.get("raw_space"))
        try:
            point = (identity, round(float(item.get("x", 0))), round(float(item.get("y", 0))))
        except (TypeError, ValueError):
            continue
        if point in seen_circle_points:
            continue
        seen_circle_points.add(point)
        grid_by_prefix[str(expected_item.get("prefix") or "")].append(
            (identity, float(item.get("x", 0)), float(item.get("y", 0)))
        )
    for points in grid_by_prefix.values():
        distinct_distances = [
            math.hypot(right[1] - left[1], right[2] - left[2])
            for index, left in enumerate(points)
            for right in points[index + 1 :]
            if left[0] != right[0]
        ]
        positive = [distance for distance in distinct_distances if distance > 1.0]
        if not positive:
            near_duplicate_circles += sum(distance <= 1.0 for distance in distinct_distances)
            continue
        # The lower quartile of nearest distances approximates local booth pitch
        # without allowing a single collapsed pair to define its own threshold.
        local_pitch = statistics.median(sorted(positive)[: max(1, len(points) // 2)])
        near_duplicate_circles += sum(
            distance < max(2.0, local_pitch * 0.20)
            for distance in distinct_distances
        )
    prefix_densities: List[float] = []
    for prefix in layout["vertical_labels"]:
        values = sorted({int(item["number"]) for item in expected if item["prefix"] == prefix})
        if values:
            prefix_densities.append(len(values) / (max(values) - min(values) + 1))
    sparse_vertical_ambiguity = bool(
        len(layout["vertical_labels"]) >= 3
        and len(layout["vertical_labels"]) <= 5
        and prefix_densities
        and statistics.median(prefix_densities) < 0.75
    )
    passed = bool(
        expected_count > 0
        and coverage >= 0.999
        and observed_coverage >= 0.50
        and monotonic
        and int(layout["invalid_candidates"]) == 0
        and (
            not layout["vertical_labels"]
            or float(layout["partition_margin"]) >= 0.01
        )
        and not sparse_vertical_ambiguity
        and near_duplicate_circles == 0
        and out_of_bounds == 0
        and (residual is None or residual <= max(120.0, image_width * 0.05))
    )
    return {
        "expected": expected_count,
        "generated": len(output_keys),
        "complete": complete_count,
        "coverage": round(coverage, 6),
        "observed": len(observed_keys),
        "observed_coverage": round(observed_coverage, 6),
        "imputed": max(0, complete_count - len(observed_keys)),
        "ambiguous": ambiguous,
        "invalid_candidates": int(layout["invalid_candidates"]),
        "orientation": {
            "horizontal_labels": list(layout["horizontal_labels"]),
            "vertical_labels": list(layout["vertical_labels"]),
        },
        "partition_margin": (
            round(float(layout["partition_margin"]), 6)
            if math.isfinite(float(layout["partition_margin"]))
            else None
        ),
        "sparse_vertical_ambiguity": sparse_vertical_ambiguity,
        "near_duplicate_circles": near_duplicate_circles,
        "out_of_bounds": out_of_bounds,
        "monotonic": monotonic,
        "horizontal_directions": {
            prefix: ("right_to_left" if direction < 0 else "left_to_right")
            for prefix, direction in horizontal_directions.items()
        },
        "residual_px": round(float(residual), 3) if residual is not None else None,
        "gate": {
            "passed": passed,
            "min_coverage": 0.999,
            "min_observed_coverage": 0.50,
        },
    }


def merge_catalog_into_llm_pattern(
    llm_pattern: Dict[str, Any],
    catalog_info: Dict[str, Any],
) -> Dict[str, Any]:
    merged = json.loads(json.dumps(llm_pattern))
    layout_type = merged.get("layout_type") or "横配置型"
    merged["layout_type"] = layout_type

    horizontal_labels = catalog_info.get("horizontal_labels") or []
    max_column = int(catalog_info.get("max_column_number") or 0)
    min_column = int(catalog_info.get("min_column_number") or 1)

    if layout_type == "縦配置型":
        columns = merged.setdefault("columns", {})
        if horizontal_labels:
            columns["labels"] = horizontal_labels
            columns["count"] = len(horizontal_labels)
        rows = merged.setdefault("rows", {})
        if max_column > 0:
            rows["range"] = [min_column, max_column]
            rows["count"] = max(int(rows.get("count") or 0), max_column)
    else:
        rows = merged.setdefault("rows", {})
        if horizontal_labels:
            rows["labels"] = horizontal_labels
            rows["count"] = len(horizontal_labels)
        columns = merged.setdefault("columns", {})
        if max_column > 0:
            columns["range"] = [max_column, min_column]
            columns["count"] = max(int(columns.get("count") or 0), max_column)

    return merged


def filter_grid_to_catalog_spaces(
    grid: Sequence[Dict[str, Any]],
    catalog_info: Dict[str, Any],
) -> List[Dict[str, Any]]:
    target_keys = set(catalog_info.get("target_space_keys") or [])
    if not target_keys:
        return list(grid)
    filtered = [item for item in grid if normalize_space_key(item.get("space_id", "")) in target_keys]
    return filtered or list(grid)


def _coordinate_lookup(grid: Iterable[Dict[str, Any]]) -> Dict[str, Dict[str, Any]]:
    lookup: Dict[str, Dict[str, Any]] = {}
    for item in grid:
        space_id = str(item.get("space_id") or "")
        if not space_id:
            continue
        lookup[normalize_space_key(space_id)] = item
    return lookup


def _coord_normalized(item: Dict[str, Any], image_width: int, image_height: int) -> Tuple[float, float]:
    if item.get("normalized_x") is not None and item.get("normalized_y") is not None:
        return float(item["normalized_x"]), float(item["normalized_y"])
    return float(item["x"]) / image_width, float(item["y"]) / image_height


def apply_calibration_points(
    grid: List[Dict[str, Any]],
    calibration_points: Sequence[Dict[str, Any]],
    image_width: int,
    image_height: int,
) -> Tuple[List[Dict[str, Any]], Dict[str, Any]]:
    if not grid or not calibration_points:
        return grid, {"applied": False, "points": 0, "mode": "none"}

    def rejected(points: int, reason: str) -> Tuple[List[Dict[str, Any]], Dict[str, Any]]:
        return grid, {
            "applied": False,
            "points": points,
            "mode": "rejected",
            "reason": reason,
        }

    try:
        width = float(image_width)
        height = float(image_height)
    except (TypeError, ValueError, OverflowError):
        return rejected(0, "invalid_image_dimensions")
    if not (
        math.isfinite(width)
        and math.isfinite(height)
        and width > 0
        and height > 0
    ):
        return rejected(0, "invalid_image_dimensions")

    lookup: Dict[str, Tuple[int, Dict[str, Any]]] = {}
    base_coordinates: List[Tuple[float, float]] = []
    for index, item in enumerate(grid):
        if not isinstance(item, dict):
            return rejected(0, "invalid_grid")
        try:
            nx, ny = _coord_normalized(item, int(round(width)), int(round(height)))
        except (KeyError, TypeError, ValueError, ZeroDivisionError, OverflowError):
            return rejected(0, "invalid_grid")
        if not (
            math.isfinite(nx)
            and math.isfinite(ny)
            and 0 <= nx <= 1
            and 0 <= ny <= 1
        ):
            return rejected(0, "invalid_grid")
        base_coordinates.append((nx, ny))
        space_id = str(item.get("space_id") or "")
        if space_id:
            lookup[normalize_space_key(space_id)] = (index, item)

    source: List[Tuple[float, float]] = []
    target: List[Tuple[float, float]] = []
    matched_keys: Dict[str, Tuple[float, float]] = {}
    for point in calibration_points:
        if not isinstance(point, Mapping):
            continue
        space = str(point.get("space") or point.get("space_id") or "")
        key = normalize_space_key(space)
        matched = lookup.get(key)
        if not matched:
            continue
        if isinstance(point.get("pin_x"), bool) or isinstance(point.get("pin_y"), bool):
            continue
        try:
            target_point = (float(point["pin_x"]), float(point["pin_y"]))
        except (KeyError, TypeError, ValueError, OverflowError):
            continue
        if not (
            math.isfinite(target_point[0])
            and math.isfinite(target_point[1])
            and 0 <= target_point[0] <= 1
            and 0 <= target_point[1] <= 1
        ):
            continue
        if key in matched_keys:
            if math.hypot(
                matched_keys[key][0] - target_point[0],
                matched_keys[key][1] - target_point[1],
            ) > 1e-9:
                return rejected(len(source), "conflicting_calibration_points")
            continue
        matched_keys[key] = target_point
        source.append(base_coordinates[matched[0]])
        target.append(target_point)

    if not source:
        return grid, {"applied": False, "points": 0, "mode": "no_match"}

    mode = "translation"
    transform: Any
    if len(source) >= 3:
        try:
            import numpy as np

            a = np.array([[x, y, 1.0] for x, y in source], dtype=float)
            bx = np.array([x for x, _ in target], dtype=float)
            by = np.array([y for _, y in target], dtype=float)
            if np.linalg.matrix_rank(a) < 3 or not np.isfinite(np.linalg.cond(a)):
                return rejected(len(source), "degenerate_affine_source")
            if float(np.linalg.cond(a)) > 1e4:
                return rejected(len(source), "degenerate_affine_source")
            coef_x, *_ = np.linalg.lstsq(a, bx, rcond=None)
            coef_y, *_ = np.linalg.lstsq(a, by, rcond=None)
            coefficients = np.concatenate((coef_x, coef_y))
            if not np.all(np.isfinite(coefficients)):
                return rejected(len(source), "non_finite_affine")

            linear = np.array(
                [[coef_x[0], coef_x[1]], [coef_y[0], coef_y[1]]],
                dtype=float,
            )
            determinant = float(np.linalg.det(linear))
            singular_values = np.linalg.svd(linear, compute_uv=False)
            column_norms = [float(np.linalg.norm(linear[:, index])) for index in range(2)]
            shear = abs(
                float(np.dot(linear[:, 0], linear[:, 1]))
                / max(column_norms[0] * column_norms[1], 1e-12)
            )
            if not math.isfinite(determinant) or determinant <= 0.0:
                return rejected(len(source), "invalid_affine_determinant")
            if not (
                0.25 <= determinant <= 4.0
                and float(min(singular_values)) >= 0.5
                and float(max(singular_values)) <= 2.0
                and all(0.5 <= value <= 2.0 for value in column_norms)
            ):
                return rejected(len(source), "unsafe_affine_scale")
            if not math.isfinite(shear) or shear > 0.35:
                return rejected(len(source), "unsafe_affine_shear")

            residuals = [
                math.hypot(
                    float(coef_x[0] * sx + coef_x[1] * sy + coef_x[2]) - tx,
                    float(coef_y[0] * sx + coef_y[1] * sy + coef_y[2]) - ty,
                )
                for (sx, sy), (tx, ty) in zip(source, target)
            ]
            rms_residual = math.sqrt(
                sum(residual * residual for residual in residuals) / len(residuals)
            )
            if max(residuals) > 0.04 or rms_residual > 0.025:
                return rejected(len(source), "affine_residual_too_large")

            def transform(nx: float, ny: float) -> Tuple[float, float]:
                return (
                    float(coef_x[0] * nx + coef_x[1] * ny + coef_x[2]),
                    float(coef_y[0] * nx + coef_y[1] * ny + coef_y[2]),
                )

            mode = "affine"
        except Exception:
            return rejected(len(source), "affine_validation_failed")
    else:
        dx_values = [
            target_x - source_x
            for (source_x, _), (target_x, _) in zip(source, target)
        ]
        dy_values = [
            target_y - source_y
            for (_, source_y), (_, target_y) in zip(source, target)
        ]
        dx = statistics.median(dx_values)
        dy = statistics.median(dy_values)
        residuals = [
            math.hypot(source_x + dx - target_x, source_y + dy - target_y)
            for (source_x, source_y), (target_x, target_y) in zip(source, target)
        ]
        rms_residual = math.sqrt(
            sum(residual * residual for residual in residuals) / len(residuals)
        )
        if max(residuals) > 0.04 or rms_residual > 0.025:
            return rejected(len(source), "translation_residual_too_large")

        def transform(nx: float, ny: float) -> Tuple[float, float]:
            return nx + dx, ny + dy

    transformed_coordinates = [transform(nx, ny) for nx, ny in base_coordinates]
    if any(
        not (
            math.isfinite(nx)
            and math.isfinite(ny)
            and 0 <= nx <= 1
            and 0 <= ny <= 1
        )
        for nx, ny in transformed_coordinates
    ):
        return rejected(len(source), "transformed_grid_out_of_bounds")

    # Distinct source pins must remain distinct after calibration.  Exact
    # duplicates are allowed only when the deterministic grid already shared a
    # center (for example a grouped/range circle).
    transformed_buckets: Dict[Tuple[int, int], Tuple[float, float]] = {}
    for original, transformed_point in zip(base_coordinates, transformed_coordinates):
        bucket = (
            int(round(transformed_point[0] * width * 1000)),
            int(round(transformed_point[1] * height * 1000)),
        )
        previous = transformed_buckets.get(bucket)
        if previous is not None and math.hypot(
            (previous[0] - original[0]) * width,
            (previous[1] - original[1]) * height,
        ) > 1e-6:
            return rejected(len(source), "transformed_grid_not_distinct")
        transformed_buckets[bucket] = original

    # Preserve the deterministic numeric direction of every spatial row.  This
    # catches reflections, 90-degree rotations, and near-collapses even when an
    # exactly fitted affine happens to have small point residuals.
    by_row: Dict[str, List[Tuple[int, int]]] = defaultdict(list)
    for index, item in enumerate(grid):
        row = str(item.get("row") or "")
        number = _catalog_geometry_number(item.get("number", item.get("col")))
        if not row or number is None:
            expanded = expand_space_ids(str(item.get("space_id") or ""))
            if expanded:
                row = str(expanded[0]["prefix"])
                number = int(expanded[0]["number"])
        if row and number is not None:
            by_row[row].append((number, index))
    for row_items in by_row.values():
        ordered = sorted(row_items)
        for (_, left_index), (_, right_index) in zip(ordered[:-1], ordered[1:]):
            left = base_coordinates[left_index]
            right = base_coordinates[right_index]
            next_left = transformed_coordinates[left_index]
            next_right = transformed_coordinates[right_index]
            original_dx = (right[0] - left[0]) * width
            original_dy = (right[1] - left[1]) * height
            transformed_dx = (next_right[0] - next_left[0]) * width
            transformed_dy = (next_right[1] - next_left[1]) * height
            original_distance = math.hypot(original_dx, original_dy)
            transformed_distance = math.hypot(transformed_dx, transformed_dy)
            if original_distance <= 1.0:
                continue
            if transformed_distance < max(1.0, original_distance * 0.35):
                return rejected(len(source), "transformed_grid_not_distinct")
            if abs(original_dx) >= abs(original_dy):
                direction_ok = (
                    original_dx * transformed_dx > 0
                    and abs(transformed_dx) >= max(1.0, abs(original_dx) * 0.25)
                )
            else:
                direction_ok = (
                    original_dy * transformed_dy > 0
                    and abs(transformed_dy) >= max(1.0, abs(original_dy) * 0.25)
                )
            if not direction_ok:
                return rejected(len(source), "transformed_grid_direction_changed")

    adjusted: List[Dict[str, Any]] = []
    for item, (nx, ny) in zip(grid, transformed_coordinates):
        next_item = dict(item)
        next_item["normalized_x"] = nx
        next_item["normalized_y"] = ny
        next_item["x"] = int(round(nx * width))
        next_item["y"] = int(round(ny * height))
        adjusted.append(next_item)
    return adjusted, {"applied": True, "points": len(source), "mode": mode}


def _load_ocr_result(ocr_result_path: str) -> List[Dict[str, Any]]:
    with open(ocr_result_path, "r", encoding="utf-8") as f:
        ocr_data = json.load(f)
    if isinstance(ocr_data, dict) and "numbers" in ocr_data:
        numbers = ocr_data["numbers"]
        if isinstance(numbers, list):
            return numbers
        raise ValueError("OCR結果の numbers キーが配列ではありません")
    if isinstance(ocr_data, list):
        return ocr_data
    raise ValueError("OCR結果JSONは numbers キー付きオブジェクトまたは配列である必要があります")


def _empty_ocr_summary(*, attempted: bool = False) -> Dict[str, Any]:
    """座標生成における OCR 到達状態の最小・安全な要約。"""

    return {
        "attempted": bool(attempted),
        "runner_started": False,
        "candidate_count": 0,
        "validated_count": 0,
    }


def _safe_nonnegative_int(value: Any, default: int = 0) -> int:
    """診断値の型崩れで元の失敗経路を隠さないための整数変換。"""

    try:
        return max(0, int(value))
    except (TypeError, ValueError, OverflowError):
        return default


def _safe_ocr_diagnostics(ocr_engine: Optional[OCREngine]) -> Dict[str, Any]:
    """OCREngine 側の壊れた diagnostics も artifact を妨げない。"""

    if ocr_engine is None:
        return {}
    try:
        diagnostics = ocr_engine.diagnostics
    except Exception:
        return {}
    return dict(diagnostics) if isinstance(diagnostics, Mapping) else {}


def _ocr_summary(
    ocr_engine: Optional[OCREngine],
    *,
    attempted: Optional[bool] = None,
    candidate_count: Optional[int] = None,
    validated_count: Optional[int] = None,
) -> Dict[str, Any]:
    """OCREngine の詳細を座標生成用の stage-aware 要約へ正規化する。

    ``ocr_diagnostics`` は既存 API 互換の詳細値として別キーに保存する。
    この要約は、catalog 段階で OCR が未実行だったことと、runner が本当に
    起動したことを区別するための機械可読な契約である。
    """

    if ocr_engine is None:
        summary = _empty_ocr_summary(attempted=bool(attempted))
        if candidate_count is not None:
            summary["candidate_count"] = _safe_nonnegative_int(candidate_count)
        if validated_count is not None:
            summary["validated_count"] = _safe_nonnegative_int(validated_count)
        return summary

    diagnostics = _safe_ocr_diagnostics(ocr_engine)
    last_run = diagnostics.get("last_run") if isinstance(diagnostics, dict) else {}
    if not isinstance(last_run, dict):
        last_run = {}
    summary = {
        "attempted": bool(
            diagnostics.get("attempted", attempted if attempted is not None else False)
        ),
        "runner_started": bool(
            diagnostics.get("runner_started", last_run.get("runner_started", False))
        ),
        "candidate_count": _safe_nonnegative_int(
                candidate_count
                if candidate_count is not None
                else diagnostics.get(
                    "candidate_count", last_run.get("number_count", 0)
                )
                or 0,
        ),
        "validated_count": _safe_nonnegative_int(validated_count or 0),
    }
    if attempted is not None:
        summary["attempted"] = bool(attempted)
    return summary


def _write_failure_artifact(
    output_json_path: Optional[str],
    *,
    image_path: str,
    event_json_path: str,
    map_number: int,
    stage: str,
    code: str,
    message: str,
    ocr_engine: Optional[OCREngine] = None,
    ocr: Optional[Mapping[str, Any]] = None,
    catalog: Optional[Mapping[str, Any]] = None,
    geometry_quality: Optional[Mapping[str, Any]] = None,
    calibration: Optional[Mapping[str, Any]] = None,
    candidate_count: Optional[int] = None,
    validated_count: Optional[int] = None,
    **details: Any,
) -> None:
    """失敗時の座標 JSON を必ず同じ stage-aware 契約で保存する。

    ``None`` を返す旧呼び出し元との互換性を維持しつつ、成功 JSON を
    上書きして stale な診断が再利用されることを防ぐ。OCR 詳細は既存の
    ``ocr_diagnostics`` キーにも残すが、GUI 境界では bridge が path/secret
    を redaction する前提であり、この層では設定の意味を捏造しない。
    """

    if not output_json_path:
        return
    ocr_summary = dict(ocr or _ocr_summary(
        ocr_engine,
        candidate_count=candidate_count,
        validated_count=validated_count,
    ))
    if candidate_count is not None:
        ocr_summary["candidate_count"] = _safe_nonnegative_int(candidate_count)
    if validated_count is not None:
        ocr_summary["validated_count"] = _safe_nonnegative_int(validated_count)

    payload: Dict[str, Any] = {
        "schema_version": 2,
        "status": "failed",
        "stage": str(stage),
        "error": {"code": str(code), "message": str(message)},
        "error_code": str(code),
        "error_message": str(message),
        # Existing consumers still use these identity fields on failure.
        "image_path": image_path,
        "event_json_path": event_json_path,
        "map_number": map_number,
        "ocr": ocr_summary,
        "ocr_diagnostics": _safe_ocr_diagnostics(ocr_engine),
    }
    if catalog is not None:
        payload["event_catalog"] = dict(catalog)
        # ``catalog`` is a concise alias used by some integrations; retaining
        # both avoids coupling the GUI to the internal analyzer name.
        payload["catalog"] = dict(catalog)
    if geometry_quality is not None:
        payload["geometry_quality"] = dict(geometry_quality)
    if calibration is not None:
        payload["calibration"] = dict(calibration)
    payload.update(details)
    # Failure artifacts are never consumed as a successful coordinate map,
    # but keeping the historical empty-grid keys prevents older callers from
    # treating a missing key as a stale/successful result.
    payload.setdefault("complete_grid", [])
    payload.setdefault("total_spaces", 0)

    try:
        output_path = Path(output_json_path)
        output_path.parent.mkdir(parents=True, exist_ok=True)
        output_path.write_text(
            json.dumps(payload, ensure_ascii=False, indent=2, default=str),
            encoding="utf-8",
        )
    except (OSError, TypeError, ValueError):
        # Artifact persistence is best effort; never replace the original
        # stage/code with an exception caused by a read-only output directory.
        logging.getLogger(__name__).debug(
            "座標生成 failure artifact の保存に失敗しました", exc_info=True
        )


def _read_image_unicode_safe(image_path: str) -> Any:
    """OpenCV の Windows 日本語パス問題を回避して画像を読み込む。

    ``cv2.imread`` は環境によって Unicode パスを扱えず ``None`` を返す。
    まず既存経路を試し、失敗時は ``np.fromfile`` + ``cv2.imdecode`` を使う。
    """

    import cv2

    try:
        image = cv2.imread(str(image_path))
    except Exception as exc:
        image = None
    if image is not None:
        return image
    try:
        import numpy as np

        encoded = np.fromfile(str(image_path), dtype=np.uint8)
        if encoded.size == 0:
            return None
        return cv2.imdecode(encoded, cv2.IMREAD_COLOR)
    except (OSError, ValueError, TypeError):
        return None


def _resolve_pattern_analyzer_attempt(
    image_llm_attempts: Optional[Sequence[Mapping[str, Any]]] = None,
) -> Optional[Dict[str, Any]]:
    """PatternAnalyzer 用 explicit attempt。CLI-only では None（LLM スキップ）。"""

    for attempt in image_llm_attempts or []:
        if attempt.get("kind") == "api":
            return dict(attempt)
    return None


def _ink_glyph_centre(
    gray: Any,
    bbox: Tuple[float, float, float, float],
) -> Optional[Tuple[float, float]]:
    """Centre of the printed digits that belong to one OCR box, or ``None``.

    Table-style OCR output reports the *cell* a number sits in, so the box can be
    wider than the glyphs, offset from them, or even cut them.  Find the digit
    connected components around the box (long booth outlines are rejected by
    size), group neighbouring digits and return the group nearest the box.
    """
    import cv2
    import numpy as np

    x, y, w, h = bbox
    height_px, width_px = gray.shape[:2]
    x0 = int(max(0, math.floor(x - 0.6 * w)))
    x1 = int(min(width_px, math.ceil(x + 1.6 * w)))
    y0 = int(max(0, math.floor(y - 0.1 * h)))
    y1 = int(min(height_px, math.ceil(y + 1.1 * h)))
    if x1 - x0 < 4 or y1 - y0 < 4:
        return None
    window = gray[y0:y1, x0:x1]
    background = float(np.median(window))
    if background < 120:
        return None  # light-on-dark maps: leave the OCR box untouched
    ink = (window < min(background - 60.0, 150.0)).astype(np.uint8)
    count, _, stats, _ = cv2.connectedComponentsWithStats(ink, connectivity=8)
    parts: List[Tuple[float, float, float, float]] = []
    for index in range(1, count):
        left, top, width, height, area = (int(v) for v in stats[index])
        if area < 4 or not (0.3 * h <= height <= 1.3 * h) or width > 1.4 * height:
            continue
        # Booth outlines run through the whole window; a glyph is always
        # fully inside it, so anything touching the top/bottom edge is a line.
        if top <= 0 or top + height >= window.shape[0]:
            continue
        centre_y = y0 + top + height / 2.0
        if not (y - 0.1 * h <= centre_y <= y + 1.1 * h):
            continue
        parts.append((x0 + left, y0 + top, x0 + left + width, y0 + top + height))
    if not parts:
        return None
    parts.sort()
    median_height = statistics.median(part[3] - part[1] for part in parts)
    groups: List[List[Tuple[float, float, float, float]]] = [[parts[0]]]
    for part in parts[1:]:
        if part[0] - max(item[2] for item in groups[-1]) <= 0.7 * median_height:
            groups[-1].append(part)
        else:
            groups.append([part])
    box_cx = x + w / 2.0
    best: Optional[Tuple[float, float, float]] = None
    for group in groups:
        left = min(item[0] for item in group)
        right = max(item[2] for item in group)
        top = min(item[1] for item in group)
        bottom = max(item[3] for item in group)
        if right - left > 3.6 * median_height:
            continue
        centre = ((left + right) / 2.0, (top + bottom) / 2.0)
        distance = abs(centre[0] - box_cx)
        if best is None or distance < best[0]:
            best = (distance, centre[0], centre[1])
    if best is None:
        return None
    return best[1], best[2]


def _refine_number_boxes_to_ink(image: Any, numbers: Sequence[Mapping[str, Any]]) -> List[Dict[str, Any]]:
    """Move OCR boxes onto the printed digits, one shared offset per column.

    Pins are placed at the box centre, which for table-derived boxes can sit
    tens of pixels away from the digits (even over the neighbouring booth
    outline).  The glyph offset is measured per candidate, then the *median
    offset of each physical column* is applied to every member so a few
    unreadable or mis-grouped candidates cannot pull individual pins around.
    A column whose measurements disagree is left as OCR reported it.
    """
    result = [dict(item) for item in numbers]
    try:
        import cv2

        if image is None or getattr(image, "ndim", 0) < 2:
            return result
        gray = image if image.ndim == 2 else cv2.cvtColor(image, cv2.COLOR_BGR2GRAY)
        boxes: List[Optional[Tuple[float, float, float, float]]] = [
            _catalog_geometry_bbox(item) for item in result
        ]
        offsets: List[Optional[Tuple[float, float]]] = []
        for bbox in boxes:
            centre = _ink_glyph_centre(gray, bbox) if bbox else None
            offsets.append(
                (centre[0] - (bbox[0] + bbox[2] / 2.0), centre[1] - (bbox[1] + bbox[3] / 2.0))
                if bbox and centre
                else None
            )
        # Columns: candidates whose OCR box centres share an x position.
        order = sorted(
            (index for index, bbox in enumerate(boxes) if bbox),
            key=lambda index: boxes[index][0] + boxes[index][2] / 2.0,  # type: ignore[index]
        )
        columns: List[List[int]] = []
        for index in order:
            bbox = boxes[index]
            centre_x = bbox[0] + bbox[2] / 2.0  # type: ignore[index]
            if columns:
                last = boxes[columns[-1][-1]]
                last_x = last[0] + last[2] / 2.0  # type: ignore[index]
                if centre_x - last_x <= max(6.0, 0.15 * bbox[2]):  # type: ignore[index]
                    columns[-1].append(index)
                    continue
            columns.append([index])
        for members in columns:
            measured = [offsets[i] for i in members if offsets[i] is not None]
            if not measured or len(measured) < max(1, math.ceil(len(members) / 2)):
                continue
            dxs = [value[0] for value in measured]  # type: ignore[index]
            dys = [value[1] for value in measured]  # type: ignore[index]
            dx = statistics.median(dxs)
            dy = statistics.median(dys)
            width = statistics.median(boxes[i][2] for i in members)  # type: ignore[index]
            spread = statistics.median(abs(value - dx) for value in dxs)
            if abs(dx) > 0.9 * width or spread > max(4.0, 0.15 * width):
                continue
            for i in members:
                result[i]["x"] = int(round(float(result[i]["x"]) + dx))
                result[i]["y"] = int(round(float(result[i]["y"]) + dy))
                result[i]["ink_refined"] = True
    except Exception:  # refinement is best-effort; OCR geometry stays valid
        return [dict(item) for item in numbers]
    return result


def _recover_geometry_with_supplemental_numbers(
    supplemental: List[Dict[str, Any]],
    validator: Any,
    image_path: str,
    numbers: List[Dict[str, Any]],
    catalog_info: Mapping[str, Any],
    image_size: Tuple[int, int],
    quality: Mapping[str, Any],
    refine: Optional[Any] = None,
) -> Optional[Tuple[List[Dict[str, Any]], List[Dict[str, Any]], Dict[str, Any]]]:
    """Retry geometry with numbers that only skipped context crops could see.

    OCR candidate selection stops at the catalog size, so a small island read
    only by a later crop is dropped and its spaces cannot be placed.  When the
    gate fails, validate those extra candidates with the same image validator
    and accept the retry only if the gate then passes; the original failure is
    otherwise kept untouched (no relaxed threshold, no unvalidated evidence).
    """
    logger = logging.getLogger(__name__)
    if not supplemental or validator is None:
        return None
    try:
        result = validator.validate_numbers(image_path, supplemental)
        if getattr(result, "status", None) != "validated":
            return None
        extra = list(result.numbers)
        if not extra:
            return None
        if refine is not None:
            extra = list(refine(extra))
        combined = list(numbers) + extra
        grid = _build_catalog_geometry_grid(combined, catalog_info, image_size)
        retry_quality = _catalog_geometry_quality(combined, catalog_info, grid, image_size)
    except Exception as exc:
        logger.warning("supplemental OCR recovery failed: %s", type(exc).__name__)
        return None
    gate = retry_quality.get("gate") if isinstance(retry_quality, Mapping) else None
    if not isinstance(gate, Mapping) or not gate.get("passed"):
        return None
    logger.info(
        "supplemental OCR recovery accepted: +%d candidates, coverage %s -> %s",
        len(extra),
        quality.get("coverage"),
        retry_quality.get("coverage"),
    )
    return combined, grid, retry_quality


def generate_coordinates_from_map(
    image_path: str,
    event_json_path: str,
    output_json_path: Optional[str] = None,
    model: str = "gpt-5-mini",
    ocr_result_path: Optional[str] = None,
    map_number: int = 1,
    use_calibration: bool = True,
    ocr_config: Optional[Mapping[str, Any]] = None,
    image_llm_attempts: Optional[Sequence[Mapping[str, Any]]] = None,
    image_api_reasoning_effort_map: Optional[Mapping[str, str]] = None,
    *,
    require_map_assignment: bool = False,
) -> Optional[Dict[str, Any]]:
    logger = logging.getLogger(__name__)

    if output_json_path is None:
        output_json_path = str(Path(image_path).with_suffix(".json"))

    load_dotenv()
    try:
        catalog_info = analyze_space_catalog_from_event(
            event_json_path,
            map_number=map_number,
            require_map_assignment=require_map_assignment,
        )
    except FileNotFoundError as exc:
        _write_failure_artifact(
            output_json_path,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="input",
            code="event_json_read_failed",
            message="event.json を読み込めませんでした",
            ocr=_empty_ocr_summary(),
            exception_type=type(exc).__name__,
        )
        return None
    except (json.JSONDecodeError, UnicodeError, ValueError, TypeError) as exc:
        _write_failure_artifact(
            output_json_path,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="event_catalog",
            code="event_catalog_invalid",
            message="event.json の形式を解析できませんでした",
            ocr=_empty_ocr_summary(),
            exception_type=type(exc).__name__,
        )
        return None
    except Exception as exc:
        logger.exception("event.json のスペース解析に失敗しました")
        _write_failure_artifact(
            output_json_path,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="event_catalog",
            code="event_catalog_unexpected",
            message="event.json のスペース解析中に予期しないエラーが発生しました",
            ocr=_empty_ocr_summary(),
            exception_type=type(exc).__name__,
        )
        return None

    catalog_diagnostics = dict(catalog_info.get("event_catalog") or {})
    if not catalog_diagnostics:
        catalog_diagnostics = {
            "requested_map_number": map_number,
            "circle_count": 0,
            "space_blank_count": 0,
            "space_unparseable_count": 0,
            "map_mismatch_excluded_count": 0,
            "map_unassigned_excluded_count": 0,
            "target_space_count": len(catalog_info.get("spaces") or []),
        }
    if not catalog_info.get("spaces"):
        logger.error("event.json からスペース情報を取得できませんでした")
        _write_failure_artifact(
            output_json_path,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="event_catalog",
            code="event_catalog_empty",
            message="対象マップに割り当て可能なスペースがありません",
            catalog=catalog_diagnostics,
            ocr=_empty_ocr_summary(),
        )
        return None

    logger.info("=" * 60)
    logger.info("マップピン座標の自動生成を開始")
    logger.info(f"入力画像: {image_path}")
    logger.info(f"event.json: {event_json_path}")
    logger.info(f"マップ番号: {map_number}")
    logger.info(f"対象スペース数: {len(catalog_info.get('spaces', []))}")
    logger.info("=" * 60)

    try:
        ocr_engine = OCREngine(dict(ocr_config) if ocr_config else None)
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="ocr",
            code="ocr_initialization_failed",
            message="OCR エンジンの初期化に失敗しました",
            catalog=catalog_diagnostics,
            ocr=_empty_ocr_summary(),
            exception_type=type(exc).__name__,
        )
        return None
    if ocr_result_path:
        logger.info("[Step 1] 既存OCR結果を読み込み")
        try:
            raw_numbers = _load_ocr_result(ocr_result_path)
        except (OSError, json.JSONDecodeError, UnicodeError, ValueError, TypeError) as exc:
            _write_failure_artifact(
                output_json_path,
                ocr_engine=ocr_engine,
                image_path=image_path,
                event_json_path=event_json_path,
                map_number=map_number,
                stage="ocr",
                code="ocr_result_load_failed",
                message="既存 OCR 結果を読み込めませんでした",
                catalog=catalog_diagnostics,
                ocr=_ocr_summary(ocr_engine, attempted=False),
                exception_type=type(exc).__name__,
            )
            return None
    else:
        logger.info("[Step 1] OCRで番号を検出")
        try:
            raw_numbers = ocr_engine.extract_numbers_with_coordinates(
                image_path,
                expected_candidate_count=len(_catalog_expected_spaces(catalog_info)),
            )
        except Exception as exc:
            # 専用venv未構築、画像読込失敗、runner起動例外などは
            # OCREngineが保持した診断を座標JSONへ保存してからNoneで返す。
            # bridge側はこのJSONを安全に要約してGUIへ返すため、mainの
            # generic outer errorでcode/messageだけに潰れない。
            if not ocr_engine.last_error:
                ocr_engine._set_error(
                    "runner_exception",
                    "Unlimited OCR runner実行中に失敗しました",
                    exception_type=type(exc).__name__,
                )
            safe_diagnostics = _safe_ocr_diagnostics(ocr_engine)
            safe_error = safe_diagnostics.get("error")
            safe_error = safe_error if isinstance(safe_error, Mapping) else {}
            logger.error(
                "OCR診断付き例外: code=%s returncode=%s attempted=%s runner_started=%s",
                safe_error.get("code"),
                safe_error.get("returncode"),
                safe_diagnostics.get("attempted"),
                safe_diagnostics.get("runner_started"),
            )
            raw_error = ocr_engine.last_error or {}
            raw_code = str(raw_error.get("code") or "runner_exception")
            code = {
                "runner_failed": "ocr_runner_failed",
                "runner_exception": "ocr_runner_failed",
                "timeout": "ocr_runner_timeout",
                "venv_missing": "ocr_venv_missing",
                "image_read_failed": "image_read_failed",
                "invalid_result": "ocr_result_invalid",
                "image_inference_failed": "ocr_inference_failed",
            }.get(raw_code, f"ocr_{raw_code}")
            failure_stage = "input" if raw_code == "image_read_failed" else "ocr"
            _write_failure_artifact(
                output_json_path,
                ocr_engine=ocr_engine,
                image_path=image_path,
                event_json_path=event_json_path,
                map_number=map_number,
                stage=failure_stage,
                code=code,
                message=str(raw_error.get("message") or "OCR の実行に失敗しました"),
                catalog=catalog_diagnostics,
                ocr=_ocr_summary(ocr_engine, attempted=True),
                exception_type=type(exc).__name__,
            )
            return None
        if not raw_numbers and ocr_engine.last_error:
            safe_diagnostics = _safe_ocr_diagnostics(ocr_engine)
            safe_error = safe_diagnostics.get("error")
            safe_error = safe_error if isinstance(safe_error, Mapping) else {}
            logger.error(
                "OCR診断: code=%s returncode=%s attempted=%s runner_started=%s",
                safe_error.get("code"),
                safe_error.get("returncode"),
                safe_diagnostics.get("attempted"),
                safe_diagnostics.get("runner_started"),
            )
    if not isinstance(raw_numbers, list):
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="ocr",
            code="ocr_result_invalid",
            message="OCR 結果の numbers が配列ではありません",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                attempted=not bool(ocr_result_path),
            ),
        )
        return None

    logger.info(f"検出番号数: {len(raw_numbers)}")
    if not raw_numbers:
        logger.error("番号を検出できませんでした")
        # GUIが「原因不明の0件」と表示しないよう、出力JSONへ診断だけ残す。
        raw_error = ocr_engine.last_error or {}
        raw_code = str(raw_error.get("code") or "no_numbers")
        code = {
            "runner_failed": "ocr_runner_failed",
            "runner_exception": "ocr_runner_failed",
            "timeout": "ocr_runner_timeout",
            "venv_missing": "ocr_venv_missing",
            "image_read_failed": "image_read_failed",
            "no_numbers": "ocr_no_numbers",
            "empty_result": "ocr_no_numbers",
            "invalid_result": "ocr_result_invalid",
            "image_inference_failed": "ocr_inference_failed",
        }.get(raw_code, "ocr_no_numbers")
        failure_stage = "input" if raw_code == "image_read_failed" else "ocr"
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage=failure_stage,
            code=code,
            message=str(raw_error.get("message") or "OCR 候補番号がありません"),
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                attempted=not bool(ocr_result_path),
                candidate_count=0,
            ),
        )
        return None

    logger.info("[Step 1.5] LLMでOCR番号を検証")
    number_validation_info: Dict[str, Any] = {}
    generation_warnings: List[str] = []
    try:
        validator_kwargs: Dict[str, Any] = {"model": model}
        if image_llm_attempts:
            validator_kwargs["attempts"] = [
                dict(attempt) for attempt in image_llm_attempts
            ]
        if image_api_reasoning_effort_map:
            validator_kwargs["api_reasoning_effort_map"] = dict(
                image_api_reasoning_effort_map
            )
        validator = NumberValidator(**validator_kwargs)
        validation_result = validator.validate_numbers(image_path, raw_numbers)
    except NumberValidatorImageReadError as exc:
        logger.error("NumberValidator がマップ画像を読み込めませんでした")
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="input",
            code="image_read_failed",
            message="マップ画像を読み込めませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
            exception_type=type(exc).__name__,
        )
        return None
    except Exception as exc:
        logger.warning("OCR番号検証で予期しないエラーのため座標生成を中断")
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="number_validation",
            code="number_validation_failed",
            message="NumberValidator が OCR 候補を検証できませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
            exception_type=type(exc).__name__,
        )
        return None

    if not isinstance(validation_result, NumberValidationResult):
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="number_validation",
            code="number_validation_failed",
            message="NumberValidator の結果形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
        )
        return None

    number_validation_info = dict(validation_result.diagnostics or {})
    number_validation_info.setdefault("raw_count", len(raw_numbers))

    if validation_result.status == "skipped_error":
        logger.warning(
            "[map-auto] number validation skipped provider=%s model=%s effort=%s reason=%s",
            number_validation_info.get("provider"),
            number_validation_info.get("model"),
            number_validation_info.get("effort"),
            number_validation_info.get("reason"),
        )
        generation_warnings.append(
            "画像LLMによるOCR候補検証をスキップしました。"
            "後段のgeometry安全検証を通過した候補のみ使用しています。"
        )
        numbers = list(validation_result.numbers)
    elif validation_result.status == "rejected_all":
        logger.error(
            "OCR番号検証結果が空のため座標生成を中断 (raw=%d)",
            len(raw_numbers),
        )
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="number_validation",
            code="number_validation_empty",
            message="NumberValidator が承認した OCR 候補はありません",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
            number_validation=number_validation_info,
        )
        return None
    elif validation_result.status == "validated":
        numbers = list(validation_result.numbers)
    else:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="number_validation",
            code="number_validation_failed",
            message="NumberValidator の結果形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
            number_validation=number_validation_info,
        )
        return None

    if not isinstance(numbers, list):
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="number_validation",
            code="number_validation_failed",
            message="NumberValidator の結果形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
        )
        return None
    if not numbers and validation_result.status != "skipped_error":
        logger.error(
            "OCR番号検証結果が空のため座標生成を中断 (raw=%d)",
            len(raw_numbers),
        )
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="number_validation",
            code="number_validation_empty",
            message="NumberValidator が承認した OCR 候補はありません",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=0,
            ),
            raw_count=len(raw_numbers),
            number_validation=number_validation_info,
        )
        return None

    img = _read_image_unicode_safe(image_path)
    if img is None:
        logger.error(f"画像を読み込めません: {image_path}")
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="input",
            code="image_read_failed",
            message="マップ画像を読み込めませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
        )
        return None
    try:
        image_height, image_width = img.shape[:2]
        image_height = int(image_height)
        image_width = int(image_width)
        if image_height <= 0 or image_width <= 0:
            raise ValueError("invalid image dimensions")
    except (AttributeError, TypeError, ValueError, IndexError) as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="input",
            code="image_dimensions_invalid",
            message="マップ画像のサイズが不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None

    def select_horizontal_numbers(source_numbers: List[Dict[str, Any]]) -> List[Dict[str, Any]]:
        selected: List[Dict[str, Any]] = []
        for item in source_numbers:
            width = item.get("width", 0)
            height = item.get("height", 0)
            center_x = (item["x"] + width / 2) / image_width if image_width else 0.0
            center_y = (item["y"] + height / 2) / image_height if image_height else 0.0
            variant = str(item.get("variant", ""))
            if center_x >= 0.88 or center_x <= 0.33:
                continue
            if center_y >= 0.85 and not variant.endswith("_0"):
                continue
            if variant and any(suffix in variant for suffix in ["_90", "_-90"]):
                continue
            selected.append(item)
        return selected

    try:
        horizontal_candidates = select_horizontal_numbers(numbers)
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_candidate_filter_failed",
            message="OCR 候補をグリッド解析用に整理できませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None
    if len(horizontal_candidates) < max(12, len(numbers) // 3):
        # Filtered candidates are only used for the coarse pattern estimate;
        # retain the validator-approved list for final geometry resolution.
        horizontal_candidates = numbers

    logger.info("[Step 2] OCR結果からグリッド候補を推定")
    try:
        pattern_info = ocr_engine.analyze_grid_pattern(horizontal_candidates)
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_pattern_analysis_failed",
            message="OCR 番号からグリッド候補を推定できませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None
    if not isinstance(pattern_info, Mapping):
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_result_invalid",
            message="OCR グリッド解析結果の形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
        )
        return None
    try:
        expected_columns = int(
            catalog_info.get("max_column_number")
            or pattern_info.get("cols")
            or 18
        )
        row_count_hint = (
            pattern_info.get("rows")
            or len(catalog_info.get("horizontal_labels") or [])
            or 3
        )
        expected_columns = max(1, expected_columns)
        row_count_hint = max(1, int(row_count_hint))
    except (TypeError, ValueError, OverflowError) as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_result_invalid",
            message="OCR グリッド解析結果の数値形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None
    try:
        preliminary_rows = estimate_row_positions(
            horizontal_candidates,
            image_width,
            image_height,
            int(row_count_hint),
            max_value=max(expected_columns, int(row_count_hint)),
        )
        x_positions = estimate_column_positions(
            horizontal_candidates,
            image_width,
            expected_columns,
            row_positions=preliminary_rows,
            image_height=image_height,
        )
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_grid_estimation_failed",
            message="画像上の行列位置を推定できませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None
    if x_positions:
        pattern_info["x_positions"] = x_positions
        pattern_info["cols"] = len(x_positions)

    logger.info("[Step 3] LLMで画像の配置規則を判定")
    calibration_points = (catalog_info.get("calibration_points") or []) if use_calibration else []
    pattern_attempt = _resolve_pattern_analyzer_attempt(image_llm_attempts)
    if pattern_attempt is None:
        logger.info(
            "CLI-only image LLM 設定のため PatternAnalyzer LLM をスキップ（geometry fallback を使用）"
        )
        llm_pattern = build_fallback_pattern(pattern_info, catalog_info)
    else:
        try:
            analyzer = PatternAnalyzer(
                attempt=pattern_attempt,
                api_reasoning_effort_map=image_api_reasoning_effort_map,
            )
            llm_pattern = analyzer.analyze_pattern(
                image_path,
                numbers,
                catalog_info=catalog_info,
                calibration_points=calibration_points,
            )
            if not isinstance(llm_pattern, Mapping):
                _write_failure_artifact(
                    output_json_path,
                    ocr_engine=ocr_engine,
                    image_path=image_path,
                    event_json_path=event_json_path,
                    map_number=map_number,
                    stage="geometry",
                    code="geometry_result_invalid",
                    message="LLM配置判定結果の形式が不正です",
                    catalog=catalog_diagnostics,
                    ocr=_ocr_summary(
                        ocr_engine,
                        candidate_count=len(raw_numbers),
                        validated_count=len(numbers),
                    ),
                )
                return None
            llm_pattern = merge_catalog_into_llm_pattern(llm_pattern, catalog_info)
        except Exception as exc:
            from src.space_locator.number_validator import _sanitize_llm_error_message

            logger.warning(
                "LLM配置判定に失敗したためフォールバックを使用: %s",
                _sanitize_llm_error_message(exc),
            )
            llm_pattern = build_fallback_pattern(pattern_info, catalog_info)

    if not isinstance(llm_pattern, Mapping):
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_result_invalid",
            message="LLM配置判定結果の形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
        )
        return None
    try:
        llm_rows = llm_pattern.get("rows", {})
        if llm_rows is None:
            llm_rows = {}
        if not isinstance(llm_rows, Mapping):
            raise TypeError("llm rows is not an object")
        row_count = (
            llm_rows.get("count")
            or len(catalog_info.get("horizontal_labels") or [])
            or pattern_info.get("rows")
            or 3
        )
        row_count = max(1, int(row_count))
    except (TypeError, ValueError, OverflowError) as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_result_invalid",
            message="LLM配置判定結果の数値形式が不正です",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None
    try:
        y_positions = estimate_row_positions(
            horizontal_candidates,
            image_width,
            image_height,
            row_count,
            max_value=max(expected_columns, row_count),
        )
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_row_estimation_failed",
            message="画像上の行位置を推定できませんでした",
            catalog=catalog_diagnostics,
            ocr=_ocr_summary(
                ocr_engine,
                candidate_count=len(raw_numbers),
                validated_count=len(numbers),
            ),
            exception_type=type(exc).__name__,
        )
        return None
    if y_positions:
        pattern_info["y_positions"] = y_positions
        pattern_info["rows"] = len(y_positions)

    logger.info("[Step 4] catalog geometry resolverで座標を生成")
    # Final geometry is deliberately resolved from validator-approved OCR
    # bboxes and the expanded catalog only.  LLM pattern output and event
    # pin/calibration points remain diagnostics until the explicit post-gate
    # calibration step (evaluation-leak guard).
    geometry_ocr = _ocr_summary(
        ocr_engine,
        candidate_count=len(raw_numbers),
        validated_count=len(numbers),
    )
    numbers = _refine_number_boxes_to_ink(img, numbers)
    try:
        complete_grid = _build_catalog_geometry_grid(
            numbers,
            catalog_info,
            (image_width, image_height),
        )
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_resolution_failed",
            message="catalog geometry resolver が座標を生成できませんでした",
            catalog=catalog_diagnostics,
            ocr=geometry_ocr,
            exception_type=type(exc).__name__,
        )
        return None
    try:
        geometry_quality = _catalog_geometry_quality(
            numbers,
            catalog_info,
            complete_grid,
            (image_width, image_height),
        )
    except Exception as exc:
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_quality_evaluation_failed",
            message="catalog geometry quality を評価できませんでした",
            catalog=catalog_diagnostics,
            ocr=geometry_ocr,
            exception_type=type(exc).__name__,
        )
        return None
    if not isinstance(geometry_quality, Mapping):
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="geometry_quality_invalid",
            message="catalog geometry quality の結果形式が不正です",
            catalog=catalog_diagnostics,
            ocr=geometry_ocr,
        )
        return None
    gate = geometry_quality.get("gate")
    if (not isinstance(gate, Mapping) or not gate.get("passed")) and not ocr_result_path:
        recovered = _recover_geometry_with_supplemental_numbers(
            list(getattr(ocr_engine, "supplemental_numbers", None) or []),
            validator,
            image_path,
            numbers,
            catalog_info,
            (image_width, image_height),
            geometry_quality,
            refine=lambda extra: _refine_number_boxes_to_ink(img, extra),
        )
        if recovered is not None:
            numbers, complete_grid, geometry_quality = recovered
            gate = geometry_quality.get("gate")
    if not isinstance(gate, Mapping) or not gate.get("passed"):
        logger.error("catalog geometry quality gate failed: %s", geometry_quality)
        _write_failure_artifact(
            output_json_path,
            ocr_engine=ocr_engine,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="geometry",
            code="catalog_geometry_quality_gate_failed",
            message="catalog geometry coverage/observation quality is below threshold",
            catalog=catalog_diagnostics,
            ocr=geometry_ocr,
            geometry_quality=geometry_quality,
            complete_grid=[],
            total_spaces=0,
        )
        return None

    # Resolve deterministic catalog geometry first, then apply calibration as
    # an explicit coordinate transform.  Quality/evaluation remains based on
    # the pre-calibration geometry so existing event pins cannot influence the
    # resolver gate.
    if use_calibration:
        try:
            complete_grid, calibration_summary = apply_calibration_points(
                complete_grid,
                catalog_info.get("calibration_points") or [],
                image_width=image_width,
                image_height=image_height,
            )
        except Exception as exc:
            _write_failure_artifact(
                output_json_path,
                ocr_engine=ocr_engine,
                image_path=image_path,
                event_json_path=event_json_path,
                map_number=map_number,
                stage="calibration",
                code="calibration_failed",
                message="calibration transform の適用に失敗しました",
                catalog=catalog_diagnostics,
                ocr=geometry_ocr,
                geometry_quality=geometry_quality,
                exception_type=type(exc).__name__,
            )
            return None
        if not isinstance(calibration_summary, Mapping):
            _write_failure_artifact(
                output_json_path,
                ocr_engine=ocr_engine,
                image_path=image_path,
                event_json_path=event_json_path,
                map_number=map_number,
                stage="calibration",
                code="calibration_result_invalid",
                message="calibration transform の結果形式が不正です",
                catalog=catalog_diagnostics,
                ocr=geometry_ocr,
                geometry_quality=geometry_quality,
            )
            return None
        if calibration_summary.get("mode") == "rejected":
            logger.error("calibration safety gate failed: %s", calibration_summary)
            _write_failure_artifact(
                output_json_path,
                ocr_engine=ocr_engine,
                image_path=image_path,
                event_json_path=event_json_path,
                map_number=map_number,
                stage="calibration",
                code="calibration_safety_gate_failed",
                message="calibration transform was rejected before pin update",
                catalog=catalog_diagnostics,
                ocr=geometry_ocr,
                geometry_quality=geometry_quality,
                calibration=calibration_summary,
                complete_grid=[],
                total_spaces=0,
            )
            return None
    else:
        calibration_summary = {
            "applied": False,
            "points": 0,
            "mode": "disabled",
        }

    result = {
        "schema_version": 2,
        "status": "success",
        "stage": "complete",
        "image_path": image_path,
        "event_json_path": event_json_path,
        "map_number": map_number,
        "ocr": geometry_ocr,
        "ocr_diagnostics": ocr_engine.diagnostics,
        "pattern_info": pattern_info,
        "llm_pattern": llm_pattern,
        "number_validation": number_validation_info,
        "warnings": generation_warnings,
        "catalog_info": {
            "order": catalog_info.get("order", []),
            "counts": catalog_info.get("counts", {}),
            "horizontal_labels": catalog_info.get("horizontal_labels", []),
            "vertical_labels": catalog_info.get("vertical_labels", []),
            "max_column_number": catalog_info.get("max_column_number", 0),
            "target_space_count": len(catalog_info.get("spaces", [])),
            "diagnostics": catalog_diagnostics,
        },
        "event_catalog": catalog_diagnostics,
        "calibration": calibration_summary,
        "geometry_quality": geometry_quality,
        "complete_grid": complete_grid,
        "total_spaces": len(complete_grid),
    }

    try:
        Path(output_json_path).parent.mkdir(parents=True, exist_ok=True)
        with open(output_json_path, "w", encoding="utf-8") as f:
            json.dump(result, f, ensure_ascii=False, indent=2)
    except (OSError, TypeError, ValueError) as exc:
        _write_failure_artifact(
            output_json_path,
            image_path=image_path,
            event_json_path=event_json_path,
            map_number=map_number,
            stage="update",
            code="coordinate_artifact_write_failed",
            message="座標生成 artifact を保存できませんでした",
            catalog=catalog_diagnostics,
            ocr=geometry_ocr,
            geometry_quality=geometry_quality,
            calibration=calibration_summary,
            exception_type=type(exc).__name__,
        )
        return None

    logger.info(f"座標マップを保存: {output_json_path}")
    logger.info(f"生成座標数: {len(complete_grid)}")
    logger.info("=" * 60)
    return result


def main() -> None:
    parser = argparse.ArgumentParser(
        description="マップ画像から event.json 用のピン座標を自動生成"
    )
    parser.add_argument("image_path", help="マップ画像のパス")
    parser.add_argument("event_json_path", help="event.json のパス")
    parser.add_argument("--output-json", help="座標マップJSONの出力先")
    parser.add_argument("--map-number", type=int, default=1, help="対象マップ番号")
    parser.add_argument("--model", default="gpt-5-mini", help="画像解析に使うモデル")
    parser.add_argument("--ocr-result", help="既存OCR結果JSONのパス")
    args = parser.parse_args()

    setup_logging()
    result = generate_coordinates_from_map(
        image_path=args.image_path,
        event_json_path=args.event_json_path,
        output_json_path=args.output_json,
        model=args.model,
        ocr_result_path=args.ocr_result,
        map_number=args.map_number,
        use_calibration=True,
    )
    if result is None:
        sys.exit(1)
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
