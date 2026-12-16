//! 購入状態・欠席・優先色。Android アプリ（`shopping-app/lib/types.ts`）と同じ意味で、
//! `event.json` の `checked`（0=未購入, 1=買えた, 2=買えなかった, 3=見送り）に保存される。

use serde_json::Value;

/// 欠席サークルの優先色（低）。欠席の解除後も優先度は元に戻さない。
pub const ABSENT_PRIORITY_COLOR: i64 = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PurchaseStatus {
    #[default]
    NotYet,
    Bought,
    CouldntBuy,
    Skipped,
}

impl PurchaseStatus {
    pub const ALL: [Self; 4] = [Self::NotYet, Self::Bought, Self::CouldntBuy, Self::Skipped];

    pub fn code(self) -> i64 {
        match self {
            Self::NotYet => 0,
            Self::Bought => 1,
            Self::CouldntBuy => 2,
            Self::Skipped => 3,
        }
    }

    /// 範囲外・不明な値は未購入へ寄せる（Android・旧デスクトップと同じ）。
    pub fn from_code(code: i64) -> Self {
        match code {
            1 => Self::Bought,
            2 => Self::CouldntBuy,
            3 => Self::Skipped,
            _ => Self::NotYet,
        }
    }

    /// JSON の値から読む。数値・真偽値・数字の文字列を受け付け、他は未購入。
    pub fn from_value(value: Option<&Value>) -> Self {
        match value {
            Some(Value::Number(number)) => number
                .as_f64()
                .filter(|float| float.fract() == 0.0)
                .map_or(Self::NotYet, |float| Self::from_code(float as i64)),
            Some(Value::Bool(true)) => Self::Bought,
            Some(Value::String(text)) => text
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|float| float.fract() == 0.0)
                .map_or(Self::NotYet, |float| Self::from_code(float as i64)),
            _ => Self::NotYet,
        }
    }

    /// タップで巡回する順（未購入→買えた→買えなかった→見送り→未購入）。
    pub fn next(self) -> Self {
        match self {
            Self::NotYet => Self::Bought,
            Self::Bought => Self::CouldntBuy,
            Self::CouldntBuy => Self::Skipped,
            Self::Skipped => Self::NotYet,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NotYet => "未購入",
            Self::Bought => "買えた",
            Self::CouldntBuy => "買えなかった",
            Self::Skipped => "見送り",
        }
    }
}

/// 頒布物の実効状態。頒布物に `checked` があればそれ、無ければサークルの状態。
pub fn effective_item_status(
    item_checked: Option<&Value>,
    circle_checked: Option<&Value>,
) -> PurchaseStatus {
    match item_checked {
        Some(value) if !value.is_null() => PurchaseStatus::from_value(Some(value)),
        _ => PurchaseStatus::from_value(circle_checked),
    }
}

/// 購入状態ごとの件数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StatusCounts {
    counts: [usize; 4],
}

impl StatusCounts {
    pub fn add(&mut self, status: PurchaseStatus) {
        self.counts[status.code() as usize] += 1;
    }

    pub fn get(&self, status: PurchaseStatus) -> usize {
        self.counts[status.code() as usize]
    }

    pub fn total(&self) -> usize {
        self.counts.iter().sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_normalization_matches_clients() {
        assert_eq!(PurchaseStatus::from_value(None), PurchaseStatus::NotYet);
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(null))),
            PurchaseStatus::NotYet
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(1))),
            PurchaseStatus::Bought
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(1.0))),
            PurchaseStatus::Bought
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!("2"))),
            PurchaseStatus::CouldntBuy
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(3))),
            PurchaseStatus::Skipped
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(4))),
            PurchaseStatus::NotYet
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(-1))),
            PurchaseStatus::NotYet
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(true))),
            PurchaseStatus::Bought
        );
        assert_eq!(
            PurchaseStatus::from_value(Some(&json!(1.5))),
            PurchaseStatus::NotYet
        );
    }

    #[test]
    fn next_cycles_through_all_states() {
        let mut status = PurchaseStatus::NotYet;
        let mut seen = Vec::new();
        for _ in 0..5 {
            status = status.next();
            seen.push(status.code());
        }
        assert_eq!(seen, [1, 2, 3, 0, 1]);
    }

    #[test]
    fn item_status_falls_back_to_circle_only_when_unset() {
        let circle = json!(1);
        assert_eq!(
            effective_item_status(None, Some(&circle)),
            PurchaseStatus::Bought
        );
        assert_eq!(
            effective_item_status(Some(&json!(null)), Some(&circle)),
            PurchaseStatus::Bought
        );
        assert_eq!(
            effective_item_status(Some(&json!(0)), Some(&circle)),
            PurchaseStatus::NotYet
        );
        assert_eq!(
            effective_item_status(Some(&json!(2)), Some(&circle)),
            PurchaseStatus::CouldntBuy
        );
    }
}
