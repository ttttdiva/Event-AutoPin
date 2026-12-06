import { useRef, useState } from "react";
import { Alert, Pressable, StyleSheet, Text, View } from "react-native";
import { Image } from "expo-image";
import FontAwesome from "@expo/vector-icons/FontAwesome";
import { InputModal, InputScrollView, InputTextInput as TextInput } from "@/components/KeyboardLayout";
import { getColors } from "@/constants/Colors";
import { useTheme } from "@/lib/theme-context";
import { updateEvent, pickAndSaveEventImage, removeEventImage, type EventEditFields } from "@/lib/database";

type EditableEvent = EventEditFields & { id: number; eventImageFilename: string | null };
type EventPatch = Partial<EventEditFields & { eventImageFilename: string | null }>;

export default function EventEditModal({ event, onClose, onChanged, onMutationStart }: {
  event: EditableEvent;
  onClose: () => void;
  onChanged: (patch: EventPatch) => void;
  onMutationStart?: () => void;
}) {
  const { effectiveScheme } = useTheme();
  const colors = getColors(effectiveScheme);
  const [name, setName] = useState(event.name);
  const [date, setDate] = useState(event.date ?? "");
  const [venue, setVenue] = useState(event.venue ?? "");
  const [url, setUrl] = useState(event.url ?? "");
  const [memo, setMemo] = useState(event.memo ?? "");
  const busyRef = useRef(false);
  const [busy, setBusy] = useState(false);

  function close() {
    if (!busyRef.current) onClose();
  }

  async function mutate(action: () => Promise<void>) {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      onMutationStart?.();
      await action();
    } catch (error) {
      Alert.alert("イベント更新エラー", String((error as Error)?.message ?? error));
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  }

  function save() {
    if (!name.trim()) {
      Alert.alert("エラー", "イベント名を入力してください");
      return;
    }
    const fields: EventEditFields = {
      name: name.trim(),
      date: date.trim() || null,
      venue: venue.trim() || null,
      url: url.trim(),
      memo,
    };
    void mutate(async () => {
      await updateEvent(event.id, fields);
      onChanged(fields);
      onClose();
    });
  }

  function pickImage() {
    void mutate(async () => {
      const path = await pickAndSaveEventImage(event.id);
      if (path) onChanged({ eventImageFilename: path });
    });
  }

  function removeImage() {
    Alert.alert("画像を削除", "イベント画像を削除しますか？", [
      { text: "キャンセル", style: "cancel" },
      {
        text: "削除",
        style: "destructive",
        onPress: () => void mutate(async () => {
          await removeEventImage(event.id);
          onChanged({ eventImageFilename: null });
        }),
      },
    ]);
  }

  const inputStyle = [styles.input, {
    color: colors.text, borderColor: colors.border, backgroundColor: colors.background,
  }];

  return (
    <InputModal visible transparent animationType="fade" onRequestClose={close}>
      <View style={styles.overlay}>
        <Pressable style={StyleSheet.absoluteFill} onPress={close} accessibilityLabel="キャンセル" />
        <InputScrollView style={styles.scroll} contentContainerStyle={styles.scrollContent}>
          <View style={[styles.card, { backgroundColor: colors.card }]}>
            <Text style={[styles.title, { color: colors.text }]}>イベント情報編集</Text>
            <View style={styles.group}>
              <Text style={[styles.label, { color: colors.textSecondary }]}>イベント名 *</Text>
              <TextInput style={inputStyle} value={name} onChangeText={setName} placeholder="イベント名" placeholderTextColor={colors.textSecondary} editable={!busy} accessibilityLabel="イベント名" />
            </View>
            <View style={styles.group}>
              <Text style={[styles.label, { color: colors.textSecondary }]}>開催日</Text>
              <TextInput style={inputStyle} value={date} onChangeText={setDate} placeholder="例: 2026-08-15" placeholderTextColor={colors.textSecondary} editable={!busy} accessibilityLabel="開催日" />
            </View>
            <View style={styles.group}>
              <Text style={[styles.label, { color: colors.textSecondary }]}>会場</Text>
              <TextInput style={inputStyle} value={venue} onChangeText={setVenue} placeholder="例: 東京ビッグサイト" placeholderTextColor={colors.textSecondary} editable={!busy} accessibilityLabel="会場" />
            </View>
            <View style={styles.group}>
              <Text style={[styles.label, { color: colors.textSecondary }]}>イベントURL</Text>
              <TextInput style={inputStyle} value={url} onChangeText={setUrl} placeholder="https://..." placeholderTextColor={colors.textSecondary} keyboardType="url" autoCapitalize="none" autoCorrect={false} editable={!busy} accessibilityLabel="イベントURL" />
            </View>
            <View style={styles.group}>
              <Text style={[styles.label, { color: colors.textSecondary }]}>イベント画像</Text>
              <View style={styles.imageRow}>
                {event.eventImageFilename ? (
                  <Pressable disabled={busy} onPress={pickImage} accessibilityLabel="イベント画像を変更">
                    <Image source={{ uri: event.eventImageFilename }} style={styles.preview} contentFit="cover" />
                  </Pressable>
                ) : (
                  <Pressable disabled={busy} onPress={pickImage} style={[styles.placeholder, { borderColor: colors.border }]} accessibilityLabel="イベント画像を選択">
                    <FontAwesome name="camera" size={20} color={colors.textSecondary} />
                    <Text style={{ fontSize: 10, color: colors.textSecondary }}>画像を選択</Text>
                  </Pressable>
                )}
                {!!event.eventImageFilename && (
                  <Pressable disabled={busy} style={styles.removeImage} onPress={removeImage} accessibilityLabel="イベント画像を削除">
                    <FontAwesome name="trash" size={14} color="#c62828" />
                  </Pressable>
                )}
              </View>
            </View>
            <View style={styles.group}>
              <Text style={[styles.label, { color: colors.textSecondary }]}>メモ</Text>
              <TextInput style={[...inputStyle, styles.memo]} value={memo} onChangeText={setMemo} multiline placeholder="イベントに関するメモ（会場情報、持ち物など）" placeholderTextColor={colors.textSecondary} editable={!busy} accessibilityLabel="メモ" />
            </View>
            <View style={styles.buttons}>
              <Pressable disabled={busy} style={[styles.button, { borderColor: colors.border }]} onPress={close}>
                <Text style={{ color: colors.textSecondary }}>キャンセル</Text>
              </Pressable>
              <Pressable disabled={busy} style={[styles.button, { backgroundColor: colors.tint, borderColor: colors.tint, opacity: busy ? 0.6 : 1 }]} onPress={save}>
                <Text style={{ color: "#fff", fontWeight: "600" }}>保存</Text>
              </Pressable>
            </View>
          </View>
        </InputScrollView>
      </View>
    </InputModal>
  );
}

const styles = StyleSheet.create({
  overlay: { flex: 1, backgroundColor: "rgba(0,0,0,0.5)", justifyContent: "center", alignItems: "center" },
  scroll: { width: "100%", flexGrow: 0, maxHeight: "94%" },
  scrollContent: { alignItems: "center", paddingVertical: 12 },
  card: { width: "85%", borderRadius: 14, paddingTop: 20, paddingBottom: 16 },
  title: { fontSize: 17, fontWeight: "700", textAlign: "center", marginBottom: 16 },
  group: { paddingHorizontal: 20, marginBottom: 12 },
  label: { fontSize: 12, fontWeight: "600", marginBottom: 4 },
  input: { borderWidth: 1, borderRadius: 8, padding: 10, fontSize: 14 },
  memo: { minHeight: 72, textAlignVertical: "top" },
  imageRow: { flexDirection: "row", alignItems: "center", gap: 12 },
  preview: { width: 64, height: 64, borderRadius: 8 },
  placeholder: { width: 64, height: 64, borderRadius: 8, borderWidth: 1.5, borderStyle: "dashed", alignItems: "center", justifyContent: "center", gap: 4 },
  removeImage: { width: 32, height: 32, borderRadius: 6, borderWidth: 1, borderColor: "#c62828", alignItems: "center", justifyContent: "center" },
  buttons: { flexDirection: "row", justifyContent: "flex-end", gap: 8, paddingHorizontal: 20, marginTop: 4 },
  button: { borderWidth: 1, borderRadius: 8, paddingVertical: 10, paddingHorizontal: 16 },
});
