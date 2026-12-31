import { useEffect, useRef, useState } from "react";
import { Modal, View, Text, Pressable, StyleSheet, FlatList, ActivityIndicator, Linking, Alert, AppState } from "react-native";
import { CameraView, useCameraPermissions } from "expo-camera";
import { Image } from "expo-image";
import { getColors } from "@/constants/Colors";
import { useTheme } from "@/lib/theme-context";
import { ScreenSafeArea } from "@/components/ScreenSafeArea";
import ImageViewer from "@/components/ImageViewer";
import { readEventSyncIdentity } from "@/lib/database";
import { readCatalogSnapshot, saveCatalogSnapshot } from "@/lib/catalog-refs-store";
import { CATALOG_RECEIPT_LABEL, CATALOG_STATE_LABEL, catalogMediaUrl, catalogStateSummary, fetchCatalogSnapshot, forgetCatalogSession,
  getCatalogSession, parseCatalogQr, rememberCatalogSession,
  type CatalogNotice, type CatalogPage, type CatalogSession, type CatalogSnapshot } from "@/lib/catalog-refs";

type Props = { visible: boolean; eventId: number; eventName: string; onClose: () => void;
  onOpenCircle: (notice: CatalogNotice) => boolean };

function Thumbnail({ uri, mediaId, onPress }: { uri: string; mediaId: string; onPress: () => void }) {
  const [failed, setFailed] = useState(false);
  useEffect(() => setFailed(false), [uri]);
  return (
    <Pressable accessibilityRole="button" accessibilityLabel="お品書き画像を拡大" onPress={onPress}
      style={styles.thumbnail}>
      {failed ? <Text style={styles.thumbError}>画像取得不可</Text> :
        <Image source={{ uri }} style={styles.image} contentFit="contain" cachePolicy="none"
          recyclingKey={mediaId} onError={() => setFailed(true)} />}
    </Pressable>
  );
}

export default function CatalogReferencesPanel({ visible, eventId, eventName, onClose, onOpenCircle }: Props) {
  const { effectiveScheme } = useTheme();
  const colors = getColors(effectiveScheme);
  const [permission, requestPermission] = useCameraPermissions();
  const [uid, setUid] = useState<string|null>(null);
  const [snapshot, setSnapshot] = useState<CatalogSnapshot|null>(null);
  const [session, setSession] = useState<CatalogSession|null>(null);
  const [online, setOnline] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [viewer, setViewer] = useState<string|null>(null);
  const epoch = useRef(0);
  const scanLock = useRef(false);
  const pending = useRef<AbortController|null>(null);

  function cancelRefresh() {
    pending.current?.abort();
    pending.current = null;
  }

  async function refresh(nextSession: CatalogSession, generation: number) {
    if (generation !== epoch.current || getCatalogSession(nextSession.eventUid) !== nextSession) return;
    cancelRefresh();
    const request = new AbortController();
    pending.current = request;
    const active = () => generation === epoch.current && pending.current === request
      && getCatalogSession(nextSession.eventUid) === nextSession;
    setBusy(true); setOnline(false); setViewer(null);
    try {
      const fresh = await fetchCatalogSnapshot(nextSession, fetch, request);
      if (!active()) return;
      await saveCatalogSnapshot(nextSession.eventUid, fresh);
      if (!active()) return;
      setSnapshot(fresh); setOnline(true); setError("");
    } catch {
      if (!active()) return;
      // Never discard the last metadata snapshot on connection/auth/network errors.
      setOnline(false); setError("PCに接続できません。最終同期のお品書き情報を表示しています。画像は取得できません。");
    } finally {
      if (pending.current === request) { pending.current = null; setBusy(false); }
    }
  }
  useEffect(() => {
    const generation = ++epoch.current;
    scanLock.current = false;
    setUid(null); setSnapshot(null); setSession(null); setOnline(false);
    setBusy(false); setError(""); setScanning(false); setViewer(null);
    if (visible) {
      void (async () => {
        try {
          const identity = await readEventSyncIdentity(eventId);
          if (generation !== epoch.current) return;
          if (!identity.syncUid) {
            setError("このイベントはまだPCと同期UIDが紐付いていません。既存の単一イベント同期で紐付けてください。");
            return;
          }
          setUid(identity.syncUid);
          const cached = await readCatalogSnapshot(identity.syncUid);
          if (generation !== epoch.current) return;
          setSnapshot(cached);
          const current = getCatalogSession(identity.syncUid);
          if (current) { setSession(current); void refresh(current, generation); }
        } catch {
          if (generation === epoch.current) setError("端末のお品書き情報を読み込めませんでした。");
        }
      })();
    }
    return () => { ++epoch.current; cancelRefresh(); };
  }, [visible, eventId]);

  // 失敗後だけ再試行する。手動更新は進行中のリクエストを中断して優先する。
  useEffect(() => {
    if (!visible || !session || online || scanning) return;
    const generation = epoch.current;
    const timer = setInterval(() => {
      if (!pending.current && AppState.currentState === "active") void refresh(session, generation);
    }, 3000);
    return () => clearInterval(timer);
  }, [visible, session, online, scanning]);

  // The 20-minute pairing is ephemeral. Disable all image links at expiry.
  useEffect(() => {
    if (!visible || !session) return;
    const timeout = setTimeout(() => {
      cancelRefresh(); setBusy(false);
      forgetCatalogSession(session.eventUid);
      setSession(null); setOnline(false); setViewer(null);
      setError("PCとの接続期限が切れました。保存済みの参照情報のみ表示しています。");
    }, Math.max(0, session.expiresAt - Date.now()));
    return () => clearTimeout(timeout);
  }, [visible, session]);

  useEffect(() => {
    if (!visible || !session) return;
    const listener = AppState.addEventListener("change", state => {
      if (state === "active") {
        if (getCatalogSession(session.eventUid)) void refresh(session, epoch.current);
        else { setOnline(false); setSession(null); setViewer(null); }
      }
    });
    return () => listener.remove();
  }, [visible, session]);

  async function scan() {
    if (!uid) return;
    if (!permission?.granted) {
      const result = await requestPermission();
      if (!result.granted) { setError("QRを読むためカメラの許可が必要です。"); return; }
    }
    scanLock.current = false;
    setScanning(true);
    setError("");
  }
  function acceptQr(data: string) {
    if (!uid || scanLock.current) return;
    scanLock.current = true;
    try {
      const next = parseCatalogQr(data, uid);
      rememberCatalogSession(next);
      setSession(next); setOnline(false); setScanning(false); setError("");
      void refresh(next, epoch.current);
    } catch {
      setScanning(false);
      setError("このイベント用のお品書き接続QRではありません。PCで選択したイベントを確認してください。");
    }
  }
  function uriFor(notice: CatalogNotice, page: CatalogPage, variant: "thumbnail" | "content") {
    if (!online || !session || !snapshot) return null;
    try { return catalogMediaUrl(session, snapshot, notice, page, variant); }
    catch { return null; }
  }
  function sourceLink(notice: CatalogNotice) {
    void Linking.openURL(notice.source_url).catch(() => Alert.alert("元投稿を開けませんでした"));
  }
  function close() {
    setScanning(false); setViewer(null);
    ++epoch.current;
    setOnline(false);
    onClose();
  }

  const titleStyle = [styles.title, { color: colors.text }];
  const textStyle = { color: colors.text };
  return (
    <Modal visible={visible} animationType="slide" onRequestClose={close}>
      <ScreenSafeArea style={{ flex: 1 }}>
        <View style={[styles.root, { backgroundColor: colors.background }]}>
          <View style={styles.header}>
            <Text style={titleStyle}>お品書き一覧</Text>
            <Pressable accessibilityRole="button" onPress={close}><Text style={[styles.link, { color: colors.tint }]}>閉じる</Text></Pressable>
          </View>
          <Text style={textStyle} numberOfLines={2}>{eventName}</Text>
          <Text style={textStyle}>{snapshot ? "最終同期: " + new Date(snapshot.as_of).toLocaleString() : "最終同期: なし"}</Text>
          <Text style={textStyle}>{online ? "PC接続確認済み" : "オフライン / 未接続（画像取得不可）"}</Text>
          {snapshot ? <Text style={textStyle}>{catalogStateSummary(snapshot.notices)}</Text> : null}
          {error ? <Text accessibilityRole="alert" style={styles.error}>{error}</Text> : null}
          <View style={styles.buttons}>
            <Pressable accessibilityRole="button" disabled={!uid || busy} onPress={() => void scan()}>
              <Text style={[styles.link, { color: uid && !busy ? colors.tint : colors.text }]}>PC接続QRを読む</Text>
            </Pressable>
            <Pressable accessibilityRole="button" disabled={!session} onPress={() => session && void refresh(session, epoch.current)}>
              <Text style={[styles.link, { color: session ? colors.tint : colors.text }]}>更新</Text>
            </Pressable>
            {busy ? <ActivityIndicator /> : null}
          </View>
          {scanning ? <View style={styles.scannerBox}>
            <CameraView style={styles.scanner} barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
              onBarcodeScanned={({data}) => acceptQr(data)} />
            <Pressable accessibilityRole="button" onPress={() => setScanning(false)}>
              <Text style={[styles.link, { color: colors.tint }]}>QR読取を中止</Text>
            </Pressable>
          </View> : <FlatList
            data={snapshot?.notices ?? []}
            keyExtractor={item => item.platform + ":" + item.post_id}
            initialNumToRender={6}
            maxToRenderPerBatch={6}
            windowSize={5}
            ListEmptyComponent={<Text style={[styles.empty, textStyle]}>お品書き情報がありません。</Text>}
            renderItem={({item}) => (
              <View style={[styles.card, { borderColor: colors.border, backgroundColor: colors.card }]}>
                <Text style={[styles.title, textStyle]}>{item.circle_name || (item.state === "unlinked" ? "未紐付け" : "サークル未特定")} {item.space}</Text>
                <Text style={textStyle}>{CATALOG_STATE_LABEL[item.state]}（{item.verified_pages}/{item.expected_pages}枚）</Text>
                {item.receipt ? <Text style={styles.hint}>100側: {CATALOG_RECEIPT_LABEL[item.receipt]}</Text> : null}
                {item.hint ? <Text style={styles.hint}>{item.hint}</Text> : null}
                {item.state === "unlinked" ? <Text style={styles.hint}>{item.receipt === "unregistered"
                  ? "100にまだ登録されていない過去の投稿です。PCで関連付けても画像は表示できません。"
                  : item.receipt === "pending"
                    ? "100の登録待ちです。受領が済むと表示できます。"
                    : "PCで関連付けると画像を表示できます。"}</Text> : null}
                {item.manual ? <Text style={styles.hint}>PCで確認した関連付けです。</Text> : null}
                {item.observed_at ? <Text style={textStyle}>{item.observed_at}</Text> : null}
                {item.pages.length > 0 ? <FlatList horizontal
                  data={item.pages} keyExtractor={page => String(page.slot)}
                  initialNumToRender={3} maxToRenderPerBatch={3} windowSize={3}
                  contentContainerStyle={styles.images}
                  renderItem={({item: page}) => {
                    const uri = uriFor(item, page, "thumbnail");
                    return uri ? <Thumbnail mediaId={page.media_id} uri={uri} onPress={() => setViewer(uriFor(item, page, "content"))} />
                      : <View style={styles.thumbnail}><Text style={styles.thumbError}>画像取得不可</Text></View>;
                  }}
                /> : null}
                <View style={styles.buttons}>
                  <Pressable accessibilityRole="button" onPress={() => sourceLink(item)}><Text style={[styles.link, { color: colors.tint }]}>元投稿を開く</Text></Pressable>
                  {item.circle_key && item.circle_name && item.space ? <Pressable accessibilityRole="button" onPress={() => {
                    if (onOpenCircle(item)) close();
                    else Alert.alert("サークルを開けません", "このイベントの表示中のサークルから一意に確認できません。");
                  }}><Text style={[styles.link, { color: colors.tint }]}>サークル詳細</Text></Pressable> : null}
                </View>
              </View>
            )}
          />}
          <ImageViewer visible={viewer !== null} uri={viewer ?? ""} onClose={() => setViewer(null)}
             remotePreview />
        </View>
      </ScreenSafeArea>
    </Modal>
  );
}

const styles = StyleSheet.create({
  root: { flex: 1, padding: 12, gap: 7 },
  header: { flexDirection: "row", justifyContent: "space-between", alignItems: "center" },
  title: { fontSize: 16, fontWeight: "600" },
  link: { fontSize: 14, fontWeight: "600", paddingVertical: 10 },
  buttons: { flexDirection: "row", gap: 20, alignItems: "center", flexWrap: "wrap" },
  error: { color: "#b45309", fontSize: 13 },
  hint: { color: "#a16207", fontSize: 12 },
  scannerBox: { flex: 1 },
  scanner: { flex: 1 },
  card: { padding: 10, borderWidth: 1, borderRadius: 8, marginBottom: 10, gap: 5 },
  images: { flexDirection: "row", gap: 5 },
  thumbnail: { width: 124, height: 146, backgroundColor: "#7772", alignItems: "center", justifyContent: "center" },
  image: { width: "100%", height: "100%" },
  thumbError: { color: "#a16207", fontSize: 12, textAlign: "center" },
  empty: { marginVertical: 20, textAlign: "center" },
});
