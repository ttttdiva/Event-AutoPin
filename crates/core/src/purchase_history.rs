//! 他のイベントで買えた頒布物の索引（「前に買った」表示用）。
//!
//! 現行デスクトップの `purchase-history-index` と同じ規則: サークル（名前・ペンネーム）と頒布物名を
//! 正規化したキーの組で、購入状態が「買えた」の頒布物だけを集める。派生値なので、いつでも作り直せる。

use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;

use crate::event::{Circle, EventDocument, ItemRef};
use crate::purchase::PurchaseStatus;

/// 照合用のキー: NFKC・前後の空白除去・小文字・内部の空白をすべて除く。
pub fn lookup_key(value: &str) -> String {
    value
        .nfkc()
        .collect::<String>()
        .trim()
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

fn circle_keys(circle: &Circle) -> Vec<String> {
    let mut keys: Vec<String> = [circle.name(), circle.penname()]
        .into_iter()
        .map(lookup_key)
        .filter(|key| !key.is_empty())
        .collect();
    keys.dedup();
    keys
}

fn item_key(circle_key: &str, item_key: &str) -> String {
    format!("{circle_key}\u{0}{item_key}")
}

/// 1 つのイベントで「買えた」頒布物のキー（サークルの名前・ペンネームそれぞれ × 頒布物名）。
pub fn purchased_keys(document: &EventDocument) -> HashSet<String> {
    let mut index = HashSet::new();
    for circle in document.circles() {
        let circles = circle_keys(circle);
        if circles.is_empty() {
            continue;
        }
        for item in circle.items() {
            if circle.item_status(&item) != PurchaseStatus::Bought {
                continue;
            }
            let name = lookup_key(item.name());
            if name.is_empty() {
                continue;
            }
            for circle_key in &circles {
                index.insert(item_key(circle_key, &name));
            }
        }
    }
    index
}

/// この頒布物を、索引（他のイベント）で買った記録があるか。
pub fn is_known_purchased(index: &HashSet<String>, circle: &Circle, item: &ItemRef<'_>) -> bool {
    let name = lookup_key(item.name());
    !name.is_empty()
        && circle_keys(circle)
            .iter()
            .any(|circle_key| index.contains(&item_key(circle_key, &name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn document(circles: serde_json::Value) -> EventDocument {
        EventDocument::from_value(json!({"event": {"name": "e"}, "circles": circles})).unwrap()
    }

    #[test]
    fn keys_are_normalized_like_the_previous_desktop() {
        assert_eq!(
            lookup_key(" Ａ b　Ｃ "),
            "abc",
            "全角・空白・大文字を揃える"
        );
        assert_eq!(lookup_key("ﾊﾟﾝ"), "パン", "半角カナも NFKC で揃う");
        assert_eq!(lookup_key("   "), "");
    }

    #[test]
    fn only_bought_items_are_indexed_and_circle_status_is_the_fallback() {
        let past = document(json!([
            {"name": "青空文庫", "penname": "あおい", "checked": 0, "items": [
                {"name": "新刊 セット", "checked": 1},
                {"name": "既刊", "checked": 2},
                {"name": "見送り", "checked": 3},
                {"name": "未設定は サークルの状態"}
            ]},
            {"name": "買えたサークル", "checked": 1, "items": [{"name": "継承された購入"}]},
            {"name": "", "penname": "", "items": [{"name": "名無し", "checked": 1}]}
        ]));
        let index = purchased_keys(&past);

        let today = document(json!([
            {"name": "青空文庫", "items": [{"name": "新刊セット"}, {"name": "既刊"}, {"name": "見送り"}]},
            {"name": "別名", "penname": "あおい", "items": [{"name": "新刊 セット"}]},
            {"name": "買えたサークル", "items": [{"name": "継承された購入"}, {"name": "別の本"}]},
            {"name": "", "items": [{"name": "名無し"}]}
        ]));
        let known = |circle: usize, item: usize| {
            let circle = &today.circles()[circle];
            let item = circle.items().nth(item).unwrap();
            is_known_purchased(&index, circle, &item)
        };
        assert!(known(0, 0), "名前の空白・全角差を無視して一致する");
        assert!(!known(0, 1), "買えなかったものは含めない");
        assert!(!known(0, 2), "見送りは含めない");
        assert!(known(1, 0), "ペンネームでも一致する");
        assert!(known(2, 0), "頒布物の状態が無ければサークルの状態を使う");
        assert!(!known(2, 1));
        assert!(!known(3, 0), "サークル名もペンネームも無い項目は対象外");
    }
}
