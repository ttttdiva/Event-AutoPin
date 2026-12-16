import {
  getPriorityRowTheme, getRowStatusColors, mixRowColor, getCircleDisplayColor, ABSENT_CIRCLE_COLOR,
  PRIORITY_ROW_THEME, ROW_STATUS_COLORS, type RowScheme,
} from './priority-row-theme';
import { DEFAULT_PRIORITY, PRIORITY_COLORS, PURCHASE_STATUS } from './types';

function assert(value: unknown, message: string): asserts value {
  if (!value) throw new Error(message);
}

function luminance(hex: string): number {
  const channels = [1, 3, 5].map((offset) => {
    const value = parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  });
  return channels[0] * 0.2126 + channels[1] * 0.7152 + channels[2] * 0.0722;
}

function contrast(a: string, b: string): number {
  const x = luminance(a), y = luminance(b);
  return (Math.max(x, y) + 0.05) / (Math.min(x, y) + 0.05);
}

// Rust側 PurchaseStatus の variant 名と、モバイルの PURCHASE_STATUS のキー名の対応。
const RUST_STATUS_TO_MOBILE_KEY: Record<string, keyof typeof PURCHASE_STATUS> = {
  NotYet: 'NOT_YET',
  Bought: 'BOUGHT',
  CouldntBuy: 'COULDNT_BUY',
  Skipped: 'SKIPPED',
};

/**
 * デスクトップ（GPUI）とモバイルが共有するデータ契約を、Rustのデータ層
 * （crates/core/src/purchase.rs。GPUIアプリと同期サーバーの共通実装）と照合する。
 * 配色そのものはプラットフォームごとに持ち、契約は購入状態コードと欠席時の優先度に限る。
 */
function checkSharedContractWithRustCore(purchaseRs: string) {
  const absent = /pub const ABSENT_PRIORITY_COLOR: i64 = (\d+);/.exec(purchaseRs);
  assert(absent, 'purchase.rs に ABSENT_PRIORITY_COLOR があること');
  const absentPriority = Number(absent[1]);
  assert(absentPriority === DEFAULT_PRIORITY, `欠席時の優先度(${absentPriority})がモバイルの既定優先度(${DEFAULT_PRIORITY})と一致すること`);
  assert(absentPriority in PRIORITY_COLORS, '欠席時の優先度がモバイルの優先度定義に存在すること');

  const codeFn = /pub fn code\(self\) -> i64 \{([\s\S]*?)\n    \}/.exec(purchaseRs);
  assert(codeFn, 'purchase.rs に PurchaseStatus::code があること');
  const rustCodes = [...codeFn[1].matchAll(/Self::(\w+)\s*=>\s*(\d+),/g)].map((m) => [m[1], Number(m[2])] as const);
  assert(rustCodes.length === Object.keys(PURCHASE_STATUS).length, `購入状態の数がRustとモバイルで一致すること(${rustCodes.length})`);
  for (const [variant, code] of rustCodes) {
    const key = RUST_STATUS_TO_MOBILE_KEY[variant];
    assert(key, `未知のRust購入状態 ${variant} をモバイルへ対応付けること`);
    assert(PURCHASE_STATUS[key] === code, `購入状態 ${variant} のコード(${code})がモバイルの ${key} と一致すること`);
  }
  for (const scheme of ['light', 'dark'] as RowScheme[]) {
    assert(ROW_STATUS_COLORS[scheme].length === rustCodes.length, `${scheme}: 状態ボタンの配色が全購入状態に対応すること`);
  }
  return rustCodes.length;
}

export function runPriorityRowThemeTests() {
  const req = eval('require') as (id: string) => any;
  const fs = req('node:fs');
  const path = req('node:path');
  const Buffer = req('node:buffer').Buffer;
  const appRoot = path.resolve(path.dirname(eval('__filename')), '..');
  const repoRoot = path.resolve(appRoot, '..');
  const source = fs.readFileSync(path.join(appRoot, 'components/CircleRow.tsx'), 'utf8');
  const manifest = fs.readFileSync(path.join(repoRoot, 'scripts/public-sync-manifest.txt'), 'utf8');
  const doc = fs.readFileSync(path.join(repoRoot, 'docs/circle-row-appearance.md'), 'utf8');
  const purchaseRs = fs.readFileSync(path.join(repoRoot, 'crates/core/src/purchase.rs'), 'utf8');
  const priorities = ['#0277bd', '#2e7d32', '#f57f17', '#c62828', '#ffffff', '#000000', '#123456', '#ff00ff'];
  // カスタム配色の極端な明度・色相でも文字が読めることを確認する。
  for (const r of [0, 64, 128, 192, 255]) {
    for (const g of [0, 64, 128, 192, 255]) {
      for (const b of [0, 64, 128, 192, 255]) {
        priorities.push('#' + [r, g, b].map((value) => value.toString(16).padStart(2, '0')).join(''));
      }
    }
  }
  let checks = 0;
  for (const scheme of ['light', 'dark'] as RowScheme[]) {
    const theme = PRIORITY_ROW_THEME[scheme];
    for (const priority of priorities) {
      const row = getPriorityRowTheme(priority, scheme);
      const svg = Buffer.from(row.gradientUri.split(',')[1], 'base64').toString('utf8');
      assert(svg.startsWith('<svg ') && svg.endsWith('</svg>'), 'SVGが完全なbase64 data URIであること');
      assert((svg.match(/<stop /g) ?? []).length === 2, '単色の短冊ではなく連続補間の両端だけを定義すること');
      assert(svg.includes(`offset="0%" stop-color="${row.start}"`) && svg.includes(`offset="100%" stop-color="${row.end}"`), '背景が右端まで連続すること');
      assert(!svg.includes('stop-opacity') && !svg.includes('transparent'), '背景の薄めすぎにつながる二重透過がないこと');
      assert(row.start === mixRowColor(priority, theme.start, theme.base) && row.end === mixRowColor(priority, theme.end, theme.base), '設定した優先度色を背景へ反映すること');
      const start = mixRowColor(priority, theme.start, theme.base);
      const end = mixRowColor(priority, theme.end, theme.base);
      for (const position of [0, 0.24, 0.44, 0.52, 0.56, 0.75, 1]) {
        const background = mixRowColor(end, position, start);
        for (const foreground of [row.text, row.secondary, row.ink]) {
          const ratio = contrast(foreground, background);
          assert(ratio >= 4.5, `${scheme} ${priority} ${position}: 文字のコントラスト ${ratio.toFixed(3)} >= 4.5`);
          checks++;
        }
      }
    }
    for (const absence of ['欠席', 'absent']) {
      const gray = getPriorityRowTheme('#ff0000', scheme, absence);
      for (const color of priorities) {
        const row = getPriorityRowTheme(color, scheme, absence);
        assert(row.gradientUri === gray.gradientUri, '欠席はカスタム優先度色によらず灰色');
        assert(getCircleDisplayColor(color, absence) === ABSENT_CIRCLE_COLOR, '欠席ピンは灰色');
        assert(getCircleDisplayColor(color, null) === color, '欠席解除で元の優先度色に戻る');
      }
      for (const color of [gray.start, gray.end, gray.ink, gray.text, gray.secondary]) {
        assert(color.slice(1, 3) === color.slice(3, 5) && color.slice(3, 5) === color.slice(5, 7), '欠席配色は無彩色');
      }
      for (const foreground of [gray.text, gray.secondary, gray.ink]) {
        for (const background of [gray.start, gray.end]) {
          assert(contrast(foreground, background) >= 4.5, '欠席中も可読性を維持');
        }
      }
      assert(gray.gradientUri !== getPriorityRowTheme('#ff0000', scheme, null).gradientUri, '欠席解除で元の背景に戻る');
    }
    for (let status = 0; status < 4; status++) {
      const colors = getRowStatusColors(status, scheme);
      assert(contrast(colors.foreground, colors.background) >= 4.5, '全購入状態のボタン文字が読めること');
      assert(colors === ROW_STATUS_COLORS[scheme][status], '状態番号の意味を維持すること');
    }
    assert(getRowStatusColors(-1, scheme) === ROW_STATUS_COLORS[scheme][0], '不明な状態は未購入の表示へ戻すこと');
    assert(getPriorityRowTheme('invalid', scheme).gradientUri === getPriorityRowTheme('#0277bd', scheme).gradientUri, '無効な色は既定色へ戻すこと');
    assert(getPriorityRowTheme(' #ABCDEF ', scheme).gradientUri === getPriorityRowTheme('#abcdef', scheme).gradientUri, '大文字と空白を正規化すること');
  }
  assert(mixRowColor('#ffffff', 2, '#000000') === '#ffffff', '重みの上限を守ること');
  assert(mixRowColor('#ffffff', -1, '#000000') === '#000000', '重みの下限を守ること');
  assert(mixRowColor('#ffffff', NaN, '#000000') === '#000000', '非有限の重みを安全に処理すること');
  assert(!/priorityTint(?:Strong|Mid|Soft)|priorityMeter|rowOpacity|opacity:/.test(source), '短冊・段付きメーター・行全体の透過が戻らないこと');
  assert(source.includes('getPriorityRowTheme(priority.color, effectiveScheme, circle.absenceStatus)') && source.includes('[priority.color, effectiveScheme, circle.absenceStatus]'), 'テーマ変更とカスタム色変更で再計算すること');
  assert(source.includes('source={{ uri: surface.gradientUri }}') && source.includes('contentFit="fill"') && source.includes('decodeFormat="argb"'), '実コンポーネントが全幅・32bitの連続グラデーションを使うこと');
  assert(source.includes('pointerEvents="none"') && source.includes('accessible={false}') && source.includes('recyclingKey={surface.gradientUri}'), '背景が操作や読み上げを遮らず、再利用時に旧色を残さないこと');
  assert(source.includes('textDecorationLine: \'line-through\'') && source.includes('onCyclePurchaseStatus(circle.id)') && source.includes('onPurchaseStatusMenu?.(circle)'), '購入済み表現と既存タップ・長押し操作を維持すること');

  // デスクトップ（GPUI）との共有契約は、Rustのデータ層と照合する。
  const statusCount = checkSharedContractWithRustCore(purchaseRs);

  // 公開用同期から必要な実装・テスト・文書・契約元が欠落しないこと。削除済みの旧WebView実装へ依存しないこと。
  const manifestLines = manifest.split(/\r?\n/);
  for (const file of ['shopping-app/lib/priority-row-theme.ts', 'shopping-app/lib/priority-row-theme.test.ts', 'docs/circle-row-appearance.md', 'crates/core/src/purchase.rs']) {
    assert(manifestLines.includes(file), `${file}が公開用同期から欠落しないこと`);
    assert(fs.existsSync(path.join(repoRoot, file)), `${file}が存在すること`);
  }
  assert(!/desktop-app\/|styles\.css/.test(doc), 'サークル行の文書が削除済みの旧WebView実装を参照しないこと');
  assert(!/desktop-app\/|styles\.css/.test(source), 'サークル行の実装が削除済みの旧WebView実装を参照しないこと');
  console.log(`サークル行: ${checks}件の文字コントラスト、${statusCount}状態配色、SVG、Rustデータ層との購入状態・欠席優先度の契約を検証しました`);
}
