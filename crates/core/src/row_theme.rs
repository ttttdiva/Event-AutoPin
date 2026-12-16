//! サークル行の優先度配色と購入状態の配色（デスクトップとモバイルの共有契約）。
//!
//! 契約は `docs/circle-row-appearance.md`。モバイルの `shopping-app/lib/priority-row-theme.ts` と
//! 同じトークン・同じ混色規則で、テストが両者の一致を確認する。優先度の値・ユーザーが設定した色・
//! 購入状態のデータは変えない。背景は半透明を重ねず、sRGB で混ぜた不透明な端点色同士を
//! 左端から右端まで補間する（途中で打ち切らない）。

/// `0xRRGGBB`。
pub type Rgb = u32;

/// `event.json` の `priority_color` が取る値と表示名・既定の色。
/// 旧デスクトップの `DEFAULT_COLOR_OPTIONS` とモバイルの優先度設定と同じ 4 値。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PriorityOption {
    pub value: i64,
    pub label: &'static str,
    pub color: Rgb,
}

pub const PRIORITY_OPTIONS: [PriorityOption; 4] = [
    PriorityOption {
        value: 5,
        label: "低",
        color: 0x0277bd,
    },
    PriorityOption {
        value: 11,
        label: "中",
        color: 0x2e7d32,
    },
    PriorityOption {
        value: 10,
        label: "高",
        color: 0xf57f17,
    },
    PriorityOption {
        value: 15,
        label: "最優先",
        color: 0xc62828,
    },
];

/// 欠席のサークルの表示色。優先度の値は変えない。
pub const ABSENT_CIRCLE_COLOR: Rgb = 0x808080;
/// 色が無効な時の既定（低の色）。
pub const DEFAULT_PRIORITY_COLOR: Rgb = 0x0277bd;

pub fn priority_option(value: i64) -> Option<&'static PriorityOption> {
    PRIORITY_OPTIONS.iter().find(|option| option.value == value)
}

/// 優先度の表示色。未知の値は「低」の色。
pub fn priority_color(value: i64) -> Rgb {
    priority_option(value).map_or(DEFAULT_PRIORITY_COLOR, |option| option.color)
}

/// `#rrggbb`（前後の空白と大文字を許す）。無効な値は `None`。
pub fn parse_hex(text: &str) -> Option<Rgb> {
    let hex = text.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

pub fn to_hex(color: Rgb) -> String {
    format!("#{:06x}", color & 0xff_ffff)
}

fn channels(color: Rgb) -> [f64; 3] {
    [
        f64::from((color >> 16) & 0xff),
        f64::from((color >> 8) & 0xff),
        f64::from(color & 0xff),
    ]
}

/// 不透明な sRGB 色同士を混ぜる（`weight` が `color` の割合）。範囲外・非有限の重みは丸める。
pub fn mix(color: Rgb, weight: f64, base: Rgb) -> Rgb {
    let weight = if weight.is_finite() {
        weight.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (from, to) = (channels(color), channels(base));
    let mixed = |index: usize| -> u32 {
        (from[index] * weight + to[index] * (1.0 - weight)).round() as u32
    };
    (mixed(0) << 16) | (mixed(1) << 8) | mixed(2)
}

fn relative_luminance(color: Rgb) -> f64 {
    let linear = |value: f64| {
        let value = value / 255.0;
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    let [red, green, blue] = channels(color);
    linear(red) * 0.2126 + linear(green) * 0.7152 + linear(blue) * 0.0722
}

/// WCAG のコントラスト比。
pub fn contrast_ratio(a: Rgb, b: Rgb) -> f64 {
    let (x, y) = (relative_luminance(a), relative_luminance(b));
    (x.max(y) + 0.05) / (x.min(y) + 0.05)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Light,
    Dark,
}

/// 行の背景トークン（モバイルの `PRIORITY_ROW_THEME` と同値）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowTokens {
    pub base: Rgb,
    pub start: f64,
    pub end: f64,
    pub hover_start: f64,
    pub hover_end: f64,
    pub text: Rgb,
    pub secondary: Rgb,
    pub ink_base: Rgb,
}

pub const fn tokens(scheme: Scheme) -> RowTokens {
    match scheme {
        Scheme::Light => RowTokens {
            base: 0xffffff,
            start: 0.34,
            end: 0.18,
            hover_start: 0.38,
            hover_end: 0.22,
            text: 0x172033,
            secondary: 0x273449,
            ink_base: 0x000000,
        },
        Scheme::Dark => RowTokens {
            base: 0x111827,
            start: 0.36,
            end: 0.22,
            hover_start: 0.38,
            hover_end: 0.24,
            text: 0xf8fafc,
            secondary: 0xf1f5f9,
            ink_base: 0xffffff,
        },
    }
}

/// 1 行ぶんの配色。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowTheme {
    /// 左端・右端の不透明な背景色（通常時）。
    pub start: Rgb,
    pub end: Rgb,
    /// ホバー・フォーカス時。
    pub hover_start: Rgb,
    pub hover_end: Rgb,
    /// 優先度ラベル・スペース番号に使う、背景に合わせて明度を調整した優先度色。
    pub ink: Rgb,
    pub text: Rgb,
    pub secondary: Rgb,
    /// 左端 4px の識別線（優先度色そのもの）。
    pub accent: Rgb,
}

/// 優先度色（`#rrggbb` 以外は既定色）と欠席から行の配色を作る。
/// 欠席は優先度に関係なく無彩色にする（元の優先度は変えない）。
pub fn row_theme(color: Rgb, scheme: Scheme, absent: bool) -> RowTheme {
    let token = tokens(scheme);
    let priority = if absent { ABSENT_CIRCLE_COLOR } else { color };
    let base = if absent {
        match scheme {
            Scheme::Dark => 0x303030,
            Scheme::Light => 0xe5e5e5,
        }
    } else {
        token.base
    };
    let (text, secondary) = if absent {
        match scheme {
            Scheme::Dark => (0xf5f5f5, 0xe0e0e0),
            Scheme::Light => (0x262626, 0x404040),
        }
    } else {
        (token.text, token.secondary)
    };
    RowTheme {
        start: mix(priority, token.start, base),
        end: mix(priority, token.end, base),
        hover_start: mix(priority, token.hover_start, base),
        hover_end: mix(priority, token.hover_end, base),
        ink: mix(priority, 0.35, token.ink_base),
        text,
        secondary,
        accent: priority,
    }
}

/// 文字列の色から行の配色を作る（無効な色は既定色へ戻す）。
pub fn row_theme_from_hex(color: &str, scheme: Scheme, absent: bool) -> RowTheme {
    row_theme(
        parse_hex(color).unwrap_or(DEFAULT_PRIORITY_COLOR),
        scheme,
        absent,
    )
}

/// 購入状態ボタンの背景色と文字色（状態番号 0..3。未知は未購入）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusColors {
    pub background: Rgb,
    pub foreground: Rgb,
}

pub const fn status_colors(status: i64, scheme: Scheme) -> StatusColors {
    let (background, foreground) = match (scheme, status) {
        (Scheme::Light, 1) => (0xdcfce7, 0x166534),
        (Scheme::Light, 2) => (0xfee2e2, 0x991b1b),
        (Scheme::Light, 3) => (0xf3e8ff, 0x6b21a8),
        (Scheme::Light, _) => (0xf1f5f9, 0x334155),
        (Scheme::Dark, 1) => (0x14532d, 0xdcfce7),
        (Scheme::Dark, 2) => (0x7f1d1d, 0xfee2e2),
        (Scheme::Dark, 3) => (0x581c87, 0xf3e8ff),
        (Scheme::Dark, _) => (0x334155, 0xe2e8f0),
    };
    StatusColors {
        background,
        foreground,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 検査する優先度色。既定 4 色・白・黒・任意色と、RGB 各 5 段階の全組み合わせ。
    fn sample_colors() -> Vec<Rgb> {
        let mut colors = vec![
            0x0277bd, 0x2e7d32, 0xf57f17, 0xc62828, 0xffffff, 0x000000, 0x123456, 0xff00ff,
        ];
        for red in [0u32, 64, 128, 192, 255] {
            for green in [0u32, 64, 128, 192, 255] {
                for blue in [0u32, 64, 128, 192, 255] {
                    colors.push((red << 16) | (green << 8) | blue);
                }
            }
        }
        colors
    }

    #[test]
    fn data_values_are_the_four_legacy_priorities() {
        let values: Vec<_> = PRIORITY_OPTIONS.iter().map(|option| option.value).collect();
        assert_eq!(values, [5, 11, 10, 15]);
        assert_eq!(priority_color(15), 0xc62828);
        assert_eq!(priority_color(10), 0xf57f17);
        // 1〜10 の連続値は優先度ではない。未知の値は低の色で表示するだけで、値は変えない。
        assert_eq!(priority_color(7), DEFAULT_PRIORITY_COLOR);
        assert!(priority_option(7).is_none());
    }

    #[test]
    fn mixing_clamps_weight_and_normalizes_colors() {
        assert_eq!(mix(0xffffff, 2.0, 0x000000), 0xffffff);
        assert_eq!(mix(0xffffff, -1.0, 0x000000), 0x000000);
        assert_eq!(mix(0xffffff, f64::NAN, 0x000000), 0x000000);
        assert_eq!(mix(0xff0000, 0.5, 0x000000), 0x800000);
        assert_eq!(parse_hex(" #ABCDEF "), Some(0xabcdef));
        assert_eq!(parse_hex("invalid"), None);
        assert_eq!(parse_hex("#abc"), None);
        assert_eq!(to_hex(0x0277bd), "#0277bd");
        assert_eq!(
            row_theme_from_hex("invalid", Scheme::Dark, false),
            row_theme(DEFAULT_PRIORITY_COLOR, Scheme::Dark, false),
            "無効な色は既定色へ戻す"
        );
        assert_eq!(
            row_theme_from_hex(" #ABCDEF ", Scheme::Dark, false),
            row_theme_from_hex("#abcdef", Scheme::Dark, false)
        );
    }

    #[test]
    fn row_text_stays_readable_across_the_whole_gradient_for_every_color() {
        let mut checks = 0;
        for scheme in [Scheme::Light, Scheme::Dark] {
            let token = tokens(scheme);
            for color in sample_colors() {
                let theme = row_theme(color, scheme, false);
                assert_eq!(theme.start, mix(color, token.start, token.base));
                assert_eq!(theme.end, mix(color, token.end, token.base));
                for hover in [false, true] {
                    let (start, end) = if hover {
                        (theme.hover_start, theme.hover_end)
                    } else {
                        (theme.start, theme.end)
                    };
                    for position in [0.0, 0.24, 0.44, 0.52, 0.56, 0.75, 1.0] {
                        let background = mix(end, position, start);
                        for foreground in [theme.text, theme.secondary, theme.ink] {
                            let ratio = contrast_ratio(foreground, background);
                            assert!(
                                ratio >= 4.5,
                                "{scheme:?} {color:06x} {position}: コントラスト {ratio:.3}"
                            );
                            checks += 1;
                        }
                    }
                }
            }
        }
        assert!(checks > 1000, "{checks}");
    }

    #[test]
    fn absence_is_neutral_gray_independent_of_priority_and_readable() {
        for scheme in [Scheme::Light, Scheme::Dark] {
            let gray = row_theme(0xff0000, scheme, true);
            for color in sample_colors() {
                assert_eq!(row_theme(color, scheme, true), gray, "優先度色によらず灰色");
            }
            assert_ne!(
                gray,
                row_theme(0xff0000, scheme, false),
                "解除で元の配色へ戻る"
            );
            assert_eq!(gray.accent, ABSENT_CIRCLE_COLOR);
            for color in [gray.start, gray.end, gray.ink, gray.text, gray.secondary] {
                assert_eq!(
                    (color >> 16) & 0xff,
                    (color >> 8) & 0xff,
                    "欠席配色は無彩色 {color:06x}"
                );
                assert_eq!((color >> 8) & 0xff, color & 0xff);
            }
            for foreground in [gray.text, gray.secondary, gray.ink] {
                for background in [gray.start, gray.end] {
                    assert!(contrast_ratio(foreground, background) >= 4.5);
                }
            }
        }
    }

    #[test]
    fn every_purchase_state_button_is_readable_and_unknown_means_not_yet() {
        for scheme in [Scheme::Light, Scheme::Dark] {
            for status in 0..4 {
                let colors = status_colors(status, scheme);
                assert!(contrast_ratio(colors.foreground, colors.background) >= 4.5);
            }
            assert_eq!(status_colors(-1, scheme), status_colors(0, scheme));
            assert_eq!(status_colors(9, scheme), status_colors(0, scheme));
        }
    }

    /// モバイルの `priority-row-theme.ts` とトークンが一致する（PC/モバイルの共有契約）。
    #[test]
    fn tokens_match_the_mobile_contract_source() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../shopping-app/lib/priority-row-theme.ts");
        let source = std::fs::read_to_string(&path).unwrap();
        let find = |scheme: &str| -> String {
            let start = source.find(&format!("  {scheme}: {{")).unwrap();
            let rest = &source[start..];
            rest[..rest.find("},").unwrap()].to_string()
        };
        let number = |block: &str, key: &str| -> f64 {
            let at = block.find(&format!("{key}: ")).unwrap() + key.len() + 2;
            block[at..]
                .split([',', '\n'])
                .next()
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        let color = |block: &str, key: &str| -> Rgb {
            let at = block.find(&format!("{key}: '")).unwrap() + key.len() + 3;
            parse_hex(&block[at..at + 7]).unwrap()
        };
        for (name, scheme) in [("light", Scheme::Light), ("dark", Scheme::Dark)] {
            let block = find(name);
            let token = tokens(scheme);
            assert_eq!(color(&block, "base"), token.base, "{name} base");
            assert_eq!(number(&block, "start"), token.start, "{name} start");
            assert_eq!(number(&block, "end"), token.end, "{name} end");
            assert!(token.hover_start > token.start && token.hover_end > token.end);
            assert_eq!(color(&block, "text"), token.text);
            assert_eq!(color(&block, "secondary"), token.secondary);
            assert_eq!(color(&block, "inkBase"), token.ink_base);
        }
        // 購入状態の配色（8 組）。
        for (index, scheme_name, scheme) in [(0, "light", Scheme::Light), (1, "dark", Scheme::Dark)]
        {
            let start = source.find(&format!("  {scheme_name}: [")).unwrap();
            let block = &source[start..];
            let block = &block[..block.find("],").unwrap()];
            let pairs: Vec<Rgb> = block
                .split('\'')
                .filter(|part| part.starts_with('#'))
                .filter_map(parse_hex)
                .collect();
            assert_eq!(pairs.len(), 8, "{scheme_name} は 4 状態 x 2 色 ({index})");
            for status in 0..4 {
                let expected = status_colors(status, scheme);
                assert_eq!(pairs[status as usize * 2], expected.background);
                assert_eq!(pairs[status as usize * 2 + 1], expected.foreground);
            }
        }
        // 欠席色と既定色も共有契約。
        assert!(source.contains("ABSENT_CIRCLE_COLOR = '#808080'"));
        assert!(source.contains("'#0277bd'"));
    }
}
