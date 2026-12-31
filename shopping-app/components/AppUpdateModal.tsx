/**
 * ルート常駐のアプリ内更新モーダル（通知非依存）。
 * 起動時自動チェック・フォアグラウンド復帰・再入場で状態を復元し、
 * ダウンロード中は定量進捗（総量不明時は不定スピナー）を表示する。
 * 文言・ボタンの並びは4アプリ共通仕様に合わせる。
 */
import { useEffect, useState, useSyncExternalStore } from "react";
import {
  ActivityIndicator,
  AppState,
  Modal,
  Pressable,
  StyleSheet,
  Text,
  View,
} from "react-native";
import { getColors } from "@/constants/Colors";
import { useTheme } from "@/lib/theme-context";
import {
  cancelCurrentUpdate,
  closeUpdateModal,
  currentProgressLabel,
  dismissCurrentUpdate,
  getUpdateUiState,
  installCurrentUpdate,
  openInstallPermissionSettings,
  openUpdateInBrowser,
  refreshUpdateState,
  startUpdateDownload,
  subscribeUpdateUi,
} from "@/lib/update-service";
import { formatProgressLabel, statusDetailLabel } from "@/lib/update-core";

export default function AppUpdateModal() {
  const { effectiveScheme } = useTheme();
  const colors = getColors(effectiveScheme);
  const state = useSyncExternalStore(
    subscribeUpdateUi,
    getUpdateUiState,
    getUpdateUiState,
  );
  const [starting, setStarting] = useState(false);
  const [acting, setActing] = useState(false);

  useEffect(() => {
    void refreshUpdateState(false);
    const subscription = AppState.addEventListener("change", (next) => {
      if (next === "active") {
        void refreshUpdateState(false);
      }
    });
    return () => subscription.remove();
  }, []);

  const { kind, update, download } = state;
  if (!update || !state.visible) return null;

  const handleStart = async () => {
    if (starting) return;
    setStarting(true);
    try {
      await startUpdateDownload(update);
    } finally {
      setStarting(false);
    }
  };

  const handleInstall = async () => {
    if (acting) return;
    setActing(true);
    try {
      const result = await installCurrentUpdate();
      if (result === "permission_required") {
        await openInstallPermissionSettings();
      }
    } finally {
      setActing(false);
    }
  };

  const handleOpenSettings = async () => {
    if (acting) return;
    setActing(true);
    try {
      await openInstallPermissionSettings();
    } finally {
      setActing(false);
    }
  };

  const canInstall = state.canRequestInstalls !== false;
  const progressPercent = download?.progressPercent ?? null;
  const progressLabel = currentProgressLabel();

  const onRequestClose = () => {
    if (kind === "running" || kind === "failed") closeUpdateModal();
    else void dismissCurrentUpdate();
  };

  return (
    <Modal
      visible
      transparent
      animationType="fade"
      onRequestClose={onRequestClose}
    >
      <View style={styles.backdrop}>
        <View
          style={[
            styles.card,
            { backgroundColor: colors.card, borderColor: colors.border },
          ]}
        >
          {kind === "available" && (
            <>
              <Text style={[styles.title, { color: colors.text }]}>
                アプリの更新があります
              </Text>
              <Text style={[styles.body, { color: colors.textSecondary }]}>
                {update.description}
              </Text>
              <View style={styles.actions}>
                <Pressable
                  style={styles.textBtn}
                  onPress={() => void dismissCurrentUpdate()}
                >
                  <Text style={[styles.textBtnLabel, { color: colors.textSecondary }]}>
                    後で
                  </Text>
                </Pressable>
                <Pressable
                  style={[
                    styles.primaryBtn,
                    { backgroundColor: colors.tint, opacity: starting ? 0.6 : 1 },
                  ]}
                  onPress={() => void handleStart()}
                  disabled={starting}
                >
                  <Text style={styles.primaryBtnLabel}>
                    {starting ? "開始中…" : "更新する"}
                  </Text>
                </Pressable>
              </View>
            </>
          )}

          {kind === "running" && (
            <>
              <Text style={[styles.title, { color: colors.text }]}>
                更新をダウンロード中
              </Text>
              {progressPercent !== null ? (
                <>
                  <View style={[styles.progressTrack, { backgroundColor: colors.border }]}>
                    <View
                      style={[
                        styles.progressFill,
                        {
                          width: `${Math.max(0, Math.min(100, progressPercent))}%`,
                          backgroundColor: colors.tint,
                        },
                      ]}
                    />
                  </View>
                  <Text style={[styles.body, { color: colors.textSecondary }]}>
                    {formatProgressLabel(
                      download?.downloadedBytes ?? null,
                      download?.totalBytes ?? null,
                      download?.statusDetail ?? null,
                    )}
                  </Text>
                </>
              ) : (
                <>
                  <ActivityIndicator
                    size="small"
                    color={colors.tint}
                    style={styles.spinner}
                  />
                  <Text style={[styles.body, { color: colors.textSecondary }]}>
                    {progressLabel}
                  </Text>
                  {download?.statusDetail === "paused" ||
                  download?.statusDetail === "pending" ? (
                    <Text style={[styles.smallBody, { color: colors.textSecondary }]}>
                      {statusDetailLabel(download.statusDetail)}
                    </Text>
                  ) : null}
                </>
              )}
              <Text style={[styles.smallBody, { color: colors.textSecondary }]}>
                バージョン {update.version}
              </Text>
              <View style={styles.actions}>
                <Pressable
                  style={styles.textBtn}
                  onPress={() => void cancelCurrentUpdate()}
                >
                  <Text style={[styles.textBtnLabel, { color: colors.danger }]}>
                    キャンセル
                  </Text>
                </Pressable>
                <Pressable
                  style={[styles.primaryBtn, { backgroundColor: colors.tint }]}
                  onPress={closeUpdateModal}
                >
                  <Text style={styles.primaryBtnLabel}>閉じる</Text>
                </Pressable>
              </View>
            </>
          )}

          {kind === "ready" && (
            <>
              <Text style={[styles.title, { color: colors.text }]}>
                更新のダウンロードが完了しました
              </Text>
              <Text style={[styles.body, { color: colors.textSecondary }]}>
                バージョン {update.version}
              </Text>
              <Text style={[styles.body, { color: colors.textSecondary }]}>
                {canInstall
                  ? "アプリ内からそのままインストールを開始できます。"
                  : "インストールするには「不明なアプリのインストール」を許可してください。"}
              </Text>
              <View style={styles.actions}>
                <Pressable
                  style={styles.textBtn}
                  onPress={() => void dismissCurrentUpdate()}
                >
                  <Text style={[styles.textBtnLabel, { color: colors.textSecondary }]}>
                    後で
                  </Text>
                </Pressable>
                {canInstall ? (
                  <Pressable
                    style={[
                      styles.primaryBtn,
                      { backgroundColor: colors.tint, opacity: acting ? 0.6 : 1 },
                    ]}
                    onPress={() => void handleInstall()}
                    disabled={acting}
                  >
                    <Text style={styles.primaryBtnLabel}>インストール</Text>
                  </Pressable>
                ) : (
                  <Pressable
                    style={[
                      styles.primaryBtn,
                      { backgroundColor: colors.tint, opacity: acting ? 0.6 : 1 },
                    ]}
                    onPress={() => void handleOpenSettings()}
                    disabled={acting}
                  >
                    <Text style={styles.primaryBtnLabel}>許可を設定</Text>
                  </Pressable>
                )}
              </View>
            </>
          )}

          {kind === "failed" && (
            <>
              <Text style={[styles.title, { color: colors.text }]}>
                ダウンロードに失敗しました
              </Text>
              <Text style={[styles.body, { color: colors.textSecondary }]}>
                バージョン {update.version}
              </Text>
              <Text style={[styles.body, { color: colors.textSecondary }]}>
                {state.failureReason ?? "ダウンロードに失敗しました。もう一度お試しください。"}
              </Text>
              <View style={styles.actions}>
                <Pressable style={styles.textBtn} onPress={closeUpdateModal}>
                  <Text style={[styles.textBtnLabel, { color: colors.textSecondary }]}>
                    閉じる
                  </Text>
                </Pressable>
                <Pressable
                  style={styles.textBtn}
                  onPress={() => void cancelCurrentUpdate()}
                >
                  <Text style={[styles.textBtnLabel, { color: colors.danger }]}>
                    キャンセル
                  </Text>
                </Pressable>
                <Pressable
                  style={styles.textBtn}
                  onPress={() => void handleStart()}
                >
                  <Text style={[styles.textBtnLabel, { color: colors.tint }]}>
                    再試行
                  </Text>
                </Pressable>
                <Pressable
                  style={[styles.primaryBtn, { backgroundColor: colors.tint }]}
                  onPress={() => void openUpdateInBrowser()}
                >
                  <Text style={styles.primaryBtnLabel}>ブラウザで開く</Text>
                </Pressable>
              </View>
            </>
          )}
        </View>
      </View>
    </Modal>
  );
}

const styles = StyleSheet.create({
  backdrop: {
    flex: 1,
    backgroundColor: "rgba(0,0,0,0.55)",
    justifyContent: "center",
    padding: 20,
  },
  card: {
    borderRadius: 16,
    borderWidth: 1,
    padding: 20,
  },
  title: {
    fontSize: 18,
    fontWeight: "700",
    marginBottom: 12,
  },
  body: {
    fontSize: 14,
    lineHeight: 20,
    marginBottom: 8,
  },
  smallBody: {
    fontSize: 12,
    lineHeight: 18,
    marginBottom: 8,
  },
  progressTrack: {
    height: 8,
    borderRadius: 4,
    overflow: "hidden",
    marginBottom: 12,
  },
  progressFill: {
    height: "100%",
    borderRadius: 4,
  },
  spinner: {
    alignSelf: "flex-start",
    marginBottom: 12,
  },
  actions: {
    flexDirection: "row",
    flexWrap: "wrap",
    justifyContent: "flex-end",
    gap: 8,
    marginTop: 8,
  },
  textBtn: {
    paddingHorizontal: 12,
    paddingVertical: 10,
    borderRadius: 8,
  },
  textBtnLabel: {
    fontSize: 14,
    fontWeight: "600",
  },
  primaryBtn: {
    paddingHorizontal: 16,
    paddingVertical: 10,
    borderRadius: 8,
  },
  primaryBtnLabel: {
    color: "#ffffff",
    fontSize: 14,
    fontWeight: "600",
  },
});
