const assert = require("node:assert/strict");
const Module = require("node:module");
const React = require("react");
const { create, act } = require("react-test-renderer");
const refs = require("./catalog-refs");

async function runCatalogReconnectTests() {
  const session = refs.parseCatalogQr("http://192.168.1.25:18723/catalog_refs?mode=catalog-refs&target_uid=event-a&token=test", "event-a");
  refs.rememberCatalogSession(session);
  const mediaId = "586f8cb9-0075-4570-a85e-25af6d59cb1b";
  const snapshot = { schema_version: 1, event_uid: session.eventUid, as_of: "2026-12-31T00:00:00Z",
    notices: [{ platform: "twitter", post_id: "1234", source_url: "https://x.com/fixture/status/1234",
      observed_at: "2026-12-31T00:00:00Z", circle_key: "id:test", circle_name: "テスト", space: "A01",
      state: "ready", expected_pages: 1, verified_pages: 1, pages: [{ media_id: mediaId, slot: 0 }],
      manual: false, hint: "" }] };
  const mocks = {
    "react-native": { Modal: "Modal", View: "View", Text: "Text", Pressable: "Pressable",
      ActivityIndicator: "Spinner", StyleSheet: { create: x => x },
      FlatList: ({ data, renderItem, keyExtractor }) => data.map(item =>
        React.createElement(React.Fragment, { key: keyExtractor(item) }, renderItem({ item }))),
      AppState: { currentState: "active", addEventListener: () => ({ remove() {} }) } },
    "expo-camera": { useCameraPermissions: () => [{}] }, "expo-image": { Image: "Image" },
    "@/constants/Colors": { getColors: () => ({}) }, "@/lib/theme-context": { useTheme: () => ({}) },
    "@/components/ScreenSafeArea": { ScreenSafeArea: "Safe" }, "@/components/ImageViewer": "Viewer",
    "@/lib/database": { readEventSyncIdentity: async () => ({ syncUid: session.eventUid }) },
    "@/lib/catalog-refs-store": { readCatalogSnapshot: async () => snapshot, saveCatalogSnapshot: async () => {} },
    "@/lib/catalog-refs": refs,
  };
  const load = Module._load, original = { fetch, setInterval, clearInterval,
    IS_REACT_ACT_ENVIRONMENT: globalThis.IS_REACT_ACT_ENVIRONMENT };
  let renderer, retry = null, stale;
  try {
    globalThis.IS_REACT_ACT_ENVIRONMENT = true;
    Module._load = function(name, ...args) {
      return Object.hasOwn(mocks, name) ? mocks[name] : load.call(this, name, ...args);
    };
    globalThis.setInterval = fn => (retry = fn);
    globalThis.clearInterval = fn => { if (retry === fn) retry = null; };
    const connected = async () => new Response(JSON.stringify(snapshot));
    globalThis.fetch = connected;
    const Panel = require("../components/CatalogReferencesPanel").default;
    await act(() => { renderer = create(React.createElement(Panel, { visible: true, eventId: 1 })); });
    const update = () => renderer.root.findByProps({ children: "更新" }).parent.props.onPress();
    const online = () => {
      assert.ok(renderer.root.findByProps({ children: "PC接続確認済み" }));
      assert.ok(renderer.root.findByType("Image").props.source.uri.includes(mediaId));
      assert.equal(retry, null);
    };
    online();
    globalThis.fetch = async () => { throw new Error("切断"); };
    await act(async () => { update(); });
    assert.equal(renderer.root.findAllByType("Image").length, 0);
    assert.ok(renderer.root.findByProps({ children: "オフライン / 未接続（画像取得不可）" }));
    await act(async () => { retry(); });
    globalThis.fetch = connected;
    await act(async () => { retry(); });
    online();
    globalThis.fetch = (_, { signal }) => new Promise((_, reject) => {
      stale = signal;
      signal.addEventListener("abort", () => reject(new Error("中断")));
    });
    await act(async () => { update(); });
    globalThis.fetch = connected;
    await act(async () => { update(); });
    assert.equal(stale.aborted, true);
    online();
    console.log("お品書きパネルの自動復帰・画像再表示・手動更新の優先 PASS");
  } finally {
    await act(() => renderer?.unmount());
    Module._load = load;
    Object.assign(globalThis, original);
    refs.forgetCatalogSession(session.eventUid);
  }
}
module.exports = { runCatalogReconnectTests };
