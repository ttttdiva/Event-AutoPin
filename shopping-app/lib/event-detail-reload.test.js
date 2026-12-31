const assert = require("node:assert/strict");
const Module = require("node:module");
const path = require("node:path");
const React = require("react");
const { act, create } = require("react-test-renderer");
const fixture = require("../../tests/fixtures/event_quality/event.json");

// 実画面のstateと操作を使い、nativeの描画・DB境界だけを置き換える。
async function runEventDetailReloadTests() {
  const nativeViews = Object.fromEntries(
    ["View", "Text", "FlatList", "ActivityIndicator", "RefreshControl", "Pressable", "Modal", "StatusBar"]
      .map((name) => [name, name]),
  );
  const eventId = 42;
  const rows = fixture.circles.map((circle, index) => ({
    id: index + 1, eventId, name: circle.name, space: circle.space, hall: circle.hall,
    memo: "", genres: JSON.stringify(circle.genres), priorityColor: circle.priority_color ?? 5,
    purchaseStatus: circle.checked, mapNumber: circle.map_number, pinX: circle.pin_x, pinY: circle.pin_y,
  }));
  const maps = fixture.event.maps.map((map, index) => ({
    id: index + 1, eventId, mapNumber: map.map_number ?? index + 1, filename: map.filename,
  }));
  const searchRequests = [];
  const statsRequests = [];
  let delayMapRefresh = false;
  let releaseMapRefresh;
  const mocks = {
    "react-native": { ...nativeViews, StyleSheet: { create: (styles) => styles, hairlineWidth: 1 } },
    "expo-router": { useLocalSearchParams: () => ({ id: String(eventId) }), useRouter: () => ({}) },
    "@react-navigation/native": { useFocusEffect() {} },
    "expo-image": { Image: "Image" },
    "expo-camera": { CameraView: "CameraView", useCameraPermissions: () => [null, () => {}] },
    // お品書き参照はDB層（expo-sqlite）を引き込むため、この試験では読み取り専用の偽物に置き換える。
    "@/lib/catalog-refs-store": {
      readCatalogSnapshot: async () => null,
      saveCatalogSnapshot: async () => {},
    },
    "@expo/vector-icons/FontAwesome": "Icon",
    "@/components/ScreenSafeArea": { ScreenSafeArea: "ScreenSafeArea" },
    "@/components/KeyboardLayout": { InputTextInput: "InputTextInput", InputModal: "InputModal", InputScrollView: "InputScrollView" },
    "@/lib/event-context": { useEvent: () => ({ setCurrentEventId() {}, refreshStats: (id) => { statsRequests.push(id); } }) },
    "@/lib/theme-context": { useTheme: () => ({ effectiveScheme: "light" }) },
    "@/lib/priority-color-context": { usePriorityColors: () => ({ options: [] }) },
    "@/lib/settings-store": {},
    "@/lib/performance": {
      beginSqlMetricsScope: () => () => ({ count: 0, elapsedMs: 0, wallElapsedMs: 0 }),
      recordUiMetric() {}, recordUiMetricAfterPaint: () => () => {}, startUiMetric: () => 0,
    },
    "@/lib/database": {
      getEventSummary: async () => ({ id: eventId, name: fixture.event.name }),
      getCircleListRows: async () => structuredClone(rows),
      getEventMaps: async () => {
        if (delayMapRefresh) await new Promise((resolve) => { releaseMapRefresh = resolve; });
        return structuredClone(maps);
      },
      searchItemsByEvent: async (id, query) => {
        searchRequests.push([id, query]);
        return [{ circleId: rows[0].id, name: fixture.circles[0].items[0].name }];
      },
    },
  };
  for (const name of ["CircleRow", "CircleExpandedDetail", "CollapsibleHeader", "BottomBar", "ImageViewer", "MapView"]) {
    mocks[`@/components/${name}`] = name;
  }
  const originalLoad = Module._load;
  const previousAct = globalThis.IS_REACT_ACT_ENVIRONMENT;
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  Module._load = function (request, parent, isMain) {
    if (Object.hasOwn(mocks, request)) return mocks[request];
    const resolved = request.startsWith("@/") ? path.resolve(__dirname, "..", request.slice(2)) : request;
    return originalLoad.call(this, resolved, parent, isMain);
  };
  let tree;
  const waitForSearch = () => act(async () => { await new Promise((resolve) => setTimeout(resolve, 225)); });
  try {
    const Screen = require("../app/event/[id].tsx").default;
    await act(async () => { tree = create(React.createElement(Screen)); });
    const props = (name) => tree.root.findByType(name).props;
    // お品書き参照パネルもFlatListを持つため、サークル一覧は refreshControl の有無で選ぶ。
    const listProps = () => {
      const node = tree.root.findAllByType("FlatList").find((candidate) => candidate.props.refreshControl);
      if (!node) throw new Error("サークル一覧のFlatListが見つかりません");
      return node.props;
    };
    const listSpaces = () => listProps().data.map((row) => row.space);
    await act(async () => {
      props("BottomBar").onViewModeChange("split");
      props("CollapsibleHeader").onHallFilterChange("北");
      props("CollapsibleHeader").onGenreFilterChange("漫画");
    });
    assert.deepEqual(listSpaces(), ["A-02", "A-10"]);
    assert.deepEqual(props("MapView").circles, listProps().data);
    await act(async () => { props("CollapsibleHeader").onSortChange("priority"); });
    assert.deepEqual(listSpaces(), ["A-10", "A-02"]);
    await act(async () => {
      props("CollapsibleHeader").onStatusFilterChange(new Set([0, 1]));
      props("CollapsibleHeader").onSearchChange("無料");
    });
    await waitForSearch();
    assert.deepEqual(listSpaces(), ["A-10"]);
    rows[0].purchaseStatus = 1;
    delayMapRefresh = true;
    const oldMaps = structuredClone(maps);
    maps[1].filename = "maps/replaced.png";
    await act(async () => { await listProps().refreshControl.props.onRefresh(); });
    assert.deepEqual(props("MapView").maps, oldMaps, "地図を再取得中も選択肢を保持する");
    await act(async () => { releaseMapRefresh(); });
    await waitForSearch();
    assert.deepEqual(searchRequests, [[eventId, "無料"], [eventId, "無料"]]);
    assert.deepEqual(statsRequests, [eventId]);
    assert.deepEqual(listSpaces(), ["A-10"]);
    assert.equal(listProps().data[0].purchaseStatus, 1);
    assert.deepEqual(props("MapView").circles, listProps().data);
    assert.deepEqual(props("MapView").maps, maps);
    assert.equal(props("CollapsibleHeader").sortBy, "priority");
  } finally {
    if (tree) await act(async () => { tree.unmount(); });
    globalThis.IS_REACT_ACT_ENVIRONMENT = previousAct;
    Module._load = originalLoad;
  }
}

module.exports = { runEventDetailReloadTests };
