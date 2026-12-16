#!/bin/bash
set -e

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_ROOT="$(dirname "$SCRIPT_DIR")"
if command -v readlink &>/dev/null; then
  PROJECT_ROOT="$(readlink -f "$PROJECT_ROOT")"
fi
EXE_PATH="$PROJECT_ROOT/EventAutoPin.exe"
TARGET_DIR="${CARGO_TARGET_DIR:-$PROJECT_ROOT/target}"
RELEASE_DIR="$TARGET_DIR/release"

echo "=== EventAutoPin.exe / event-autopin-desktop.exe 起動中チェック ==="
EXE_PID=$(tasklist 2>/dev/null | grep -E 'Event AutoPin\.exe|EventAutoPin\.exe|event-autopin-desktop\.exe' | awk '{print $2}' | head -1 || true)
if [ -n "$EXE_PID" ]; then
  echo "エラー: EventAutoPin が起動中です (PID:$EXE_PID)。終了してから再試行してください。" >&2
  exit 1
fi

cd "$PROJECT_ROOT"
echo "=== GPUI Desktop release build (cargo build --release --locked -p eap-desktop) ==="
cargo build --release --locked -p eap-desktop --bin event-autopin-desktop

SOURCE_EXE="$RELEASE_DIR/event-autopin-desktop.exe"
if [ ! -f "$SOURCE_EXE" ] && [ -f "$RELEASE_DIR/event-autopin-desktop" ]; then
  SOURCE_EXE="$RELEASE_DIR/event-autopin-desktop"
fi
if [ ! -f "$SOURCE_EXE" ]; then
  echo "エラー: release 配下に成果物が見つかりません: $RELEASE_DIR" >&2
  exit 1
fi

TMP_EXE="$EXE_PATH.$$.tmp"
cleanup_tmp() { rm -f "$TMP_EXE"; }
trap cleanup_tmp EXIT
cp "$SOURCE_EXE" "$TMP_EXE"
SOURCE_SIZE=$(stat -c %s "$SOURCE_EXE" 2>/dev/null || stat -f %z "$SOURCE_EXE" 2>/dev/null)
COPIED_SIZE=$(stat -c %s "$TMP_EXE" 2>/dev/null || stat -f %z "$TMP_EXE" 2>/dev/null)
if [ -z "$SOURCE_SIZE" ] || [ "$SOURCE_SIZE" -le 0 ] || [ "$COPIED_SIZE" != "$SOURCE_SIZE" ]; then
  echo "エラー: exeコピー後のサイズ検証に失敗しました" >&2
  exit 1
fi
mv -f "$TMP_EXE" "$EXE_PATH"
echo "完了: $EXE_PATH (bytes: $COPIED_SIZE)"
ls -la "$EXE_PATH"
