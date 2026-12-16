//! モバイル連携用 JSON の検証（現行 `validate_mobile_json` と同じ判定・同じ文言）。

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageCounts {
    pub map_image_data: usize,
    pub circle_cut_data: usize,
    pub item_image_data: usize,
}

impl ImageCounts {
    pub fn total(&self) -> usize {
        self.map_image_data + self.circle_cut_data + self.item_image_data
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ValidationReport {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub image_counts: ImageCounts,
}

impl ValidationReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|float| float != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

pub fn validate_mobile_json(data: &Value) -> ValidationReport {
    let mut report = ValidationReport::default();
    let Some(root) = data.as_object() else {
        report
            .errors
            .push("ルートがオブジェクトではありません".into());
        report.warnings.push(no_embedded_image_warning());
        return report;
    };
    for key in ["event", "circles", "metadata"] {
        if !root.contains_key(key) {
            report.errors.push(format!("必須キー不足: {key}"));
        }
    }

    let maps = root
        .get("event")
        .and_then(Value::as_object)
        .and_then(|event| event.get("maps"))
        .and_then(Value::as_array);
    for map in maps.into_iter().flatten() {
        if map
            .as_object()
            .is_some_and(|object| truthy(object.get("image_data")))
        {
            report.image_counts.map_image_data += 1;
        }
    }

    match root.get("circles") {
        None => {}
        Some(Value::Array(circles)) => {
            for (index, circle) in circles.iter().enumerate() {
                let Some(circle) = circle.as_object() else {
                    report
                        .errors
                        .push(format!("circles[{index}] がオブジェクトではありません"));
                    continue;
                };
                if !circle.contains_key("name") {
                    report.errors.push(format!("circles[{index}] name が不足"));
                }
                for key in [
                    "pin_x",
                    "pin_y",
                    "map_number",
                    "absence_status",
                    "existing_only_status",
                ] {
                    if !circle.contains_key(key) {
                        report
                            .warnings
                            .push(format!("circles[{index}] {key} が不足"));
                    }
                }
                if truthy(circle.get("circle_cut_data")) {
                    report.image_counts.circle_cut_data += 1;
                }
                for image in circle
                    .get("item_images")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    if image
                        .as_object()
                        .is_some_and(|object| truthy(object.get("image_data")))
                    {
                        report.image_counts.item_image_data += 1;
                    }
                }
            }
        }
        Some(_) => report.errors.push("circles が配列ではありません".into()),
    }

    if report.image_counts.total() == 0 {
        report.warnings.push(no_embedded_image_warning());
    }
    report
}

fn no_embedded_image_warning() -> String {
    "画像埋め込み（image_data）が検出されませんでした。モバイル連携で画像が欠ける可能性があります"
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reports_missing_keys_and_malformed_circles() {
        let report = validate_mobile_json(&json!({"circles": [1, {"x": 1}]}));
        assert_eq!(
            report.errors,
            [
                "必須キー不足: event",
                "必須キー不足: metadata",
                "circles[0] がオブジェクトではありません",
                "circles[1] name が不足",
            ]
        );
        assert!(!report.is_ok());
    }

    #[test]
    fn counts_embedded_images_and_warns_about_compat_keys() {
        let report = validate_mobile_json(&json!({
            "event": {"maps": [{"image_data": "AAA"}, {"image_data": ""}]},
            "circles": [{
                "name": "a", "pin_x": 0.1, "pin_y": 0.2, "map_number": 1,
                "absence_status": null, "existing_only_status": null,
                "circle_cut_data": "BBB", "item_images": [{"image_data": "CCC"}, {}]
            }],
            "metadata": {}
        }));
        assert!(report.is_ok());
        assert_eq!(
            report.image_counts,
            ImageCounts {
                map_image_data: 1,
                circle_cut_data: 1,
                item_image_data: 1
            }
        );
        assert!(report.warnings.is_empty());
    }

    #[test]
    fn non_object_root_is_an_error() {
        let report = validate_mobile_json(&json!([]));
        assert_eq!(report.errors, ["ルートがオブジェクトではありません"]);
    }
}
