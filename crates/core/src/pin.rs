//! マップ上のピンと校正点。座標はマップ画像に対する 0〜1 の比率。

use serde_json::{Value, json};

use crate::error::{CoreError, CoreResult};
use crate::record::Record;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pin {
    pub x: f64,
    pub y: f64,
}

impl Pin {
    /// 0〜1 の範囲外・非有限の座標は受け付けない。
    pub fn new(x: f64, y: f64) -> CoreResult<Self> {
        let valid = |value: f64| value.is_finite() && (0.0..=1.0).contains(&value);
        if valid(x) && valid(y) {
            Ok(Self { x, y })
        } else {
            Err(CoreError::InvalidValue(format!(
                "ピン座標は 0〜1 の範囲で指定してください: ({x}, {y})"
            )))
        }
    }
}

/// 自動配置の補正に使う校正点（`event.map_calibration_points[]`）。
#[derive(Debug, Clone, PartialEq)]
pub struct CalibrationPoint {
    pub space: String,
    pub circle_name: String,
    pub map_number: i64,
    pub pin: Pin,
}

impl CalibrationPoint {
    fn to_value(&self) -> Value {
        json!({
            "space": self.space,
            "circle_name": self.circle_name,
            "map_number": self.map_number,
            "pin_x": self.pin.x,
            "pin_y": self.pin.y,
        })
    }
}

/// 同じスペース・同じマップの校正点は置き換え、無ければ末尾へ足す。
/// 既存の点が `map_number` を持たない（0・未設定）ときは追加先のマップ番号とみなす。
pub fn upsert_calibration_point(event: &mut Record, point: &CalibrationPoint) {
    let mut points = event
        .array("map_calibration_points")
        .cloned()
        .unwrap_or_default();
    let same_slot = |existing: &Value| {
        let Some(object) = existing.as_object() else {
            return false;
        };
        let existing_map = object
            .get("map_number")
            .and_then(Value::as_i64)
            .filter(|number| *number != 0)
            .unwrap_or(point.map_number);
        object.get("space").and_then(Value::as_str) == Some(point.space.as_str())
            && existing_map == point.map_number
    };
    match points.iter().position(same_slot) {
        Some(index) => points[index] = point.to_value(),
        None => points.push(point.to_value()),
    }
    event.set("map_calibration_points", Value::Array(points));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_rejects_out_of_range_and_non_finite() {
        assert!(Pin::new(0.0, 1.0).is_ok());
        assert!(Pin::new(-0.01, 0.5).is_err());
        assert!(Pin::new(0.5, 1.01).is_err());
        assert!(Pin::new(f64::NAN, 0.5).is_err());
    }

    #[test]
    fn calibration_points_are_replaced_per_space_and_map() {
        let mut event = Record::new();
        let point = |space: &str, map: i64, x: f64| CalibrationPoint {
            space: space.to_string(),
            circle_name: "サークル".to_string(),
            map_number: map,
            pin: Pin::new(x, 0.5).unwrap(),
        };
        upsert_calibration_point(&mut event, &point("A-01", 1, 0.1));
        upsert_calibration_point(&mut event, &point("A-01", 2, 0.2));
        upsert_calibration_point(&mut event, &point("A-01", 1, 0.3));
        let points = event.array("map_calibration_points").unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0]["pin_x"], 0.3);
        assert_eq!(points[1]["map_number"], 2);
    }

    #[test]
    fn legacy_point_without_map_number_matches_target_map() {
        let mut event: Record = serde_json::from_value(json!({
            "map_calibration_points": [{"space": "B-02", "pin_x": 0.1, "pin_y": 0.1}]
        }))
        .unwrap();
        let point = CalibrationPoint {
            space: "B-02".into(),
            circle_name: String::new(),
            map_number: 3,
            pin: Pin::new(0.4, 0.4).unwrap(),
        };
        upsert_calibration_point(&mut event, &point);
        assert_eq!(event.array("map_calibration_points").unwrap().len(), 1);
    }
}
