import MapCirclePopup from "./MapCirclePopup";
import {
  useState,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useImperativeHandle,
  forwardRef,
  type Dispatch,
  type SetStateAction,
} from "react";
import {
  StyleSheet,
  View,
  Text,
  Pressable,
  Alert,
  Modal,
  ScrollView,
  useWindowDimensions,
  type LayoutChangeEvent,
} from "react-native";
import { Image } from "expo-image";
import FontAwesome from "@expo/vector-icons/FontAwesome";
import {
  GestureDetector,
  Gesture,
  GestureHandlerRootView,
} from "react-native-gesture-handler";
import Animated, {
  useSharedValue,
  useAnimatedStyle,
  withTiming,
  runOnJS,
} from "react-native-reanimated";
import { getColors } from "@/constants/Colors";
import { useTheme } from "@/lib/theme-context";
import { usePriorityColors } from "@/lib/priority-color-context";
import type { Circle, EventMap as EventMapType } from "@/lib/types";
import {
  recordUiMetric,
  recordUiMetricAfterPaint,
  startUiMetric,
} from "@/lib/performance";
import { buildMapPinIndex, selectMapPins } from "@/lib/map-pin-index";
import { getCircleDisplayColor } from "@/lib/priority-row-theme";
import { calculateRecommendedRoute } from "@/lib/recommended-route";
import {
  calculatePinDisplayGeometry,
  getMapPinSpaceSpan,
  isPointInsideMapPinTouchTarget,
  inferMapPinOrientation,
  type MapPinOrientationMode,
} from "@/lib/map-pin-layout";
import {
  calculateFocalPinchTransform,
  viewportPointToMapPoint,
} from "@/lib/map-viewport-transform";

const DEFAULT_PIN_MAP_WIDTH = 77;
const DEFAULT_PIN_MAP_HEIGHT = 24;
const DEFAULT_PIN_MAP_OFFSET_X = 0;
const DEFAULT_PIN_MAP_OFFSET_Y = 0;
const MIN_PIN_MAP_DIMENSION = 10;
const MAX_PIN_MAP_DIMENSION = 160;
const MIN_PIN_TOUCH_SIZE = 28;
const MIN_MAP_SCALE = 0.5;
const MAX_MAP_SCALE = 5;
const PIN_MAP_DIMENSION_STEP = 2;
const PIN_FILL_ALPHA = 0.36;
const PIN_OUTLINE_ALPHA = 0.76;
const PIN_Z_INDEX = 1;
const HIGHLIGHTED_PIN_Z_INDEX = 100;
const ROUTE_OVERLAY_Z_INDEX = HIGHLIGHTED_PIN_Z_INDEX + 1;

export interface MapViewHandle {
  /** 指定サークルのピン位置にマップをアニメーション移動 */
  focusOnCircle: (circleId: number) => void;
  showRouteInfo: () => void;
}

interface MapViewProps {
  /** Route identity used to reset per-map performance metrics on navigation. */
  eventId?: number | null;
  /** Monotonic start captured by the parent when map display was requested. */
  mapFmpStartedAt?: number | null;
  /** Non-personal request identity used to reject stale paint callbacks. */
  mapFmpRequestKey?: string | null;
  circles: Circle[];
  orientationCandidates?: readonly Circle[];
  maps: EventMapType[];
  onCirclePress?: (circle: Circle) => void;
  onMapLongPress?: (
    normalizedX: number,
    normalizedY: number,
    mapNumber: number,
  ) => void;
  onPinRemove?: (circle: Circle) => void;
  onPinMove?: (circle: Circle, newNormX: number, newNormY: number) => void;
  highlightCircleId?: number | null;
  showFilters?: boolean;
  routeEnabled?: boolean;
  // 親のフィルター状態（M2: リストと同じフィルターをマップにも適用）
  parentStatusFilter?: ReadonlySet<number> | number | null;
  onPriorityFilterChange?: (value: Set<number>) => void;
  parentPriorityFilter?: Set<number>;
  parentHallFilter?: string | null;
  parentSearchQuery?: string;
  parentGlobalSearchEnabled?: boolean;
  parentSearchTextMap?: Map<number, string[]>;
  parentCatalogPostOnly?: boolean;
  parentHideSkipped?: boolean;
}

function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(max, value));
}

function withAlpha(hex: string, alpha: number): string {
  const normalized = hex.trim().replace(/^#/, "");
  if (!/^[0-9a-f]{6}$/i.test(normalized)) return hex;
  const r = parseInt(normalized.slice(0, 2), 16);
  const g = parseInt(normalized.slice(2, 4), 16);
  const b = parseInt(normalized.slice(4, 6), 16);
  return `rgba(${r}, ${g}, ${b}, ${alpha})`;
}

/** ドラッグ移動可能なピンコンポーネント */
function DraggablePin({
  width,
  height,
  left,
  top,
  fillColor,
  outlineColor,
  bw,
  minTouchSize,
  isHighlighted,
  onPress,
  onLongPress,
  onDragEnd,
}: {
  width: number;
  height: number;
  left: number;
  top: number;
  fillColor: string;
  outlineColor: string;
  bw: number;
  minTouchSize: number;
  isHighlighted: boolean;
  onPress: () => void;
  onLongPress: () => void;
  onDragEnd?: (translationX: number, translationY: number) => void;
}) {
  const hitWidth = Math.max(width, minTouchSize);
  const hitHeight = Math.max(height, minTouchSize);
  const insetX = (hitWidth - width) / 2;
  const insetY = (hitHeight - height) / 2;
  const offsetX = useSharedValue(0);
  const offsetY = useSharedValue(0);
  const isDragging = useSharedValue(false);

  const panGesture = Gesture.Pan()
    .activateAfterLongPress(250)
    .onStart(() => {
      isDragging.value = true;
    })
    .onUpdate((e) => {
      offsetX.value = e.translationX;
      offsetY.value = e.translationY;
    })
    .onEnd((e) => {
      if (onDragEnd && isDragging.value) {
        runOnJS(onDragEnd)(e.translationX, e.translationY);
      }
      offsetX.value = 0;
      offsetY.value = 0;
      isDragging.value = false;
    });

  const tapGesture = Gesture.Tap().onEnd(() => {
    runOnJS(onPress)();
  });

  const longPressGesture = Gesture.LongPress()
    .minDuration(600)
    .onEnd((_, success) => {
      if (success) runOnJS(onLongPress)();
    });

  const composed = Gesture.Exclusive(panGesture, longPressGesture, tapGesture);

  const animStyle = useAnimatedStyle(() => ({
    transform: [{ translateX: offsetX.value }, { translateY: offsetY.value }],
  }));

  return (
    <GestureDetector gesture={composed}>
      <Animated.View
        style={[
          styles.pinTouchTarget,
          {
            left: left - insetX,
            top: top - insetY,
            width: hitWidth,
            height: hitHeight,
            zIndex: isHighlighted ? HIGHLIGHTED_PIN_Z_INDEX : PIN_Z_INDEX,
          },
          animStyle,
        ]}
      >
        <View
          pointerEvents="none"
          style={[
            styles.pin,
            {
              left: insetX,
              top: insetY,
              width,
              height,
              backgroundColor: fillColor,
              borderColor: outlineColor,
              borderWidth: bw,
            },
            isHighlighted && styles.pinHighlighted,
          ]}
        />
      </Animated.View>
    </GestureDetector>
  );
}

/** 通常表示用の軽量ピン。ジェスチャー worklet は選択中のピンだけ生成する。 */
const StaticPin = ({
  width,
  height,
  left,
  top,
  fillColor,
  outlineColor,
  bw,
  minTouchSize,
  isHighlighted,
  onPress,
  onLongPress,
}: {
  width: number;
  height: number;
  left: number;
  top: number;
  fillColor: string;
  outlineColor: string;
  bw: number;
  minTouchSize: number;
  isHighlighted: boolean;
  onPress: () => void;
  onLongPress: () => void;
}) => {
  const hitWidth = Math.max(width, minTouchSize);
  const hitHeight = Math.max(height, minTouchSize);
  const insetX = (hitWidth - width) / 2;
  const insetY = (hitHeight - height) / 2;
  return (
    <Pressable
      onPress={onPress}
      onLongPress={onLongPress}
      style={[
        styles.pinTouchTarget,
        {
          left: left - insetX,
          top: top - insetY,
          width: hitWidth,
          height: hitHeight,
          zIndex: isHighlighted ? HIGHLIGHTED_PIN_Z_INDEX : PIN_Z_INDEX,
        },
      ]}
    >
      <View
        pointerEvents="none"
        style={[
          styles.pin,
          {
            left: insetX,
            top: insetY,
            width,
            height,
            backgroundColor: fillColor,
            borderColor: outlineColor,
            borderWidth: bw,
          },
          isHighlighted && styles.pinHighlighted,
        ]}
      />
    </Pressable>
  );
};

const MapViewComponent = forwardRef<MapViewHandle, MapViewProps>(
  function MapViewComponent(
    {
      eventId,
      mapFmpStartedAt,
      mapFmpRequestKey,
      circles,
      orientationCandidates = circles,
      maps,
      onCirclePress,
      onMapLongPress,
      onPinRemove,
      onPinMove,
      highlightCircleId: externalHighlight,
      showFilters = true,
      routeEnabled = false,
      parentStatusFilter,
      parentPriorityFilter,
      onPriorityFilterChange,
      parentHallFilter,
      parentSearchQuery,
      parentGlobalSearchEnabled,
      parentSearchTextMap,
      parentCatalogPostOnly,
      parentHideSkipped,
    },
    ref,
  ) {
    const { effectiveScheme } = useTheme();
    const colors = getColors(effectiveScheme);
    const { options: priorityOptions, getColor } = usePriorityColors();
    const [currentMap, setCurrentMap] = useState<EventMapType | null>(
      maps.length > 0 ? maps[0] : null,
    );
    // 画像の実サイズ（naturalWidth/Height相当）
    const [naturalSize, setNaturalSize] = useState<{
      w: number;
      h: number;
    } | null>(null);
    const [containerSize, setContainerSize] = useState({ width: 1, height: 1 });
    const { width: screenWidth } = useWindowDimensions();

    const [localColorFilter, setLocalColorFilter] = useState<Set<number>>(new Set());
    const colorFilter = parentPriorityFilter ?? localColorFilter;
    const [highlightedCircleId, setHighlightedCircleId] = useState<
      number | null
    >(null);
    const [currentScale, setCurrentScale] = useState(1);
    const [routeInfoVisible, setRouteInfoVisible] = useState(false);
    const [pinMapWidth, setPinMapWidth] = useState(DEFAULT_PIN_MAP_WIDTH);
    const [pinMapHeight, setPinMapHeight] = useState(DEFAULT_PIN_MAP_HEIGHT);
    const [pinSettingsExpanded, setPinSettingsExpanded] = useState(false);
    const [pinOrientation, setPinOrientation] =
      useState<MapPinOrientationMode>("vertical");
    const autoOrientations = useMemo(() => {
      const result = new Map<number, "vertical" | "horizontal">();
      if (pinOrientation === "auto" && naturalSize) {
        for (const circle of circles) {
          result.set(circle.id, inferMapPinOrientation(circle, orientationCandidates, naturalSize));
        }
      }
      return result;
    }, [pinOrientation, naturalSize, circles, orientationCandidates]);
    const [pendingFocusCircleId, setPendingFocusCircleId] = useState<
      number | null
    >(null);
    const mapReadyRecorded = useRef(false);
    const mapDataReadyStartedAt = useRef<number | null>(null);
    const mapMetricKeyRef = useRef<string | null>(null);
    const mapReadyCancelRef = useRef<() => void>(() => undefined);
    const mapFmpCancelRef = useRef<() => void>(() => undefined);
    const mapFmpRecordedRequestRef = useRef<string | null>(null);
    const activeEventIdRef = useRef(eventId);
    const activeMapFmpRequestKeyRef = useRef(mapFmpRequestKey);
    activeEventIdRef.current = eventId;
    activeMapFmpRequestKeyRef.current = mapFmpRequestKey;
    // Include the full map list identity so navigating between events with the
    // same map count still starts a fresh FMP→image-load measurement. The
    // selected map identity covers tab changes within one event.
    const mapsMetricIdentity = useMemo(
      () =>
        maps
          .map((map) => `${map.id}:${map.eventId}:${map.mapNumber}:${map.filename}`)
          .join("|"),
      [maps],
    );
    const mapMetricKey = `${eventId ?? "none"}|${mapsMetricIdentity}|${currentMap?.id ?? "none"}:${currentMap?.mapNumber ?? "none"}:${currentMap?.filename ?? ""}`;

    useLayoutEffect(() => {
      if (mapMetricKeyRef.current === mapMetricKey) return;
      mapReadyCancelRef.current();
      mapFmpCancelRef.current();
      mapMetricKeyRef.current = mapMetricKey;
      mapReadyRecorded.current = false;
      mapDataReadyStartedAt.current = maps.length > 0 && currentMap ? startUiMetric() : null;
    }, [mapMetricKey, maps.length, currentMap]);

    useEffect(
      () => () => {
        mapFmpCancelRef.current();
      },
      [mapFmpRequestKey],
    );

    useEffect(
      () => () => {
        mapReadyCancelRef.current();
        mapFmpCancelRef.current();
      },
      [],
    );

    const activeHighlight = externalHighlight ?? highlightedCircleId;

    const scale = useSharedValue(1);
    const savedScale = useSharedValue(1);
    const translateX = useSharedValue(0);
    const translateY = useSharedValue(0);
    const savedTranslateX = useSharedValue(0);
    const savedTranslateY = useSharedValue(0);
    const pinchStartScale = useSharedValue(1);
    const pinchStartTranslateX = useSharedValue(0);
    const pinchStartTranslateY = useSharedValue(0);
    const pinchStartFocalX = useSharedValue(0);
    const pinchStartFocalY = useSharedValue(0);
    const transformRevision = useSharedValue(0);
    const tapStartRevision = useSharedValue(0);

    // 画像の表示サイズ（コンテナにフィット）
    const displaySize = useMemo(() => {
      const containerW =
        containerSize.width > 1 ? containerSize.width : screenWidth;
      if (!naturalSize) return { w: containerW, h: containerW };
      // 画像のアスペクト比を維持してコンテナ幅にフィット
      const displayW = containerW;
      const displayH = (containerW / naturalSize.w) * naturalSize.h;
      return { w: displayW, h: displayH };
    }, [naturalSize, screenWidth, containerSize.width]);

    const selectMap = useCallback((map: EventMapType) => {
      setNaturalSize(null);
      setCurrentMap(map);
    }, []);

    useEffect(() => {
      if (maps.length === 0) {
        setCurrentMap(null);
        setNaturalSize(null);
        return;
      }
      const matchingMap = currentMap
        ? maps.find((map) => map.id === currentMap.id)
        : null;
      if (!matchingMap) {
        selectMap(maps[0]);
      } else if (
        matchingMap.eventId !== currentMap?.eventId ||
        matchingMap.mapNumber !== currentMap?.mapNumber ||
        matchingMap.filename !== currentMap?.filename
      ) {
        // The same map row can be re-imported with a new image/number. Keep
        // current-tab selection while refreshing its metric identity.
        selectMap(matchingMap);
      }
    }, [maps, currentMap, selectMap]);

    const focusCircleNow = useCallback(
      (circleId: number) => {
        const circle = circles.find((c) => c.id === circleId);
        if (!circle || circle.pinX == null || circle.pinY == null) {
          return false;
        }

        const targetMap =
          circle.mapNumber != null && circle.mapNumber !== 0
            ? maps.find((m) => m.mapNumber === circle.mapNumber)
            : null;
        if (targetMap && currentMap?.id !== targetMap.id) {
          selectMap(targetMap);
          return false;
        }
        if (!currentMap && maps.length > 0) {
          selectMap(maps[0]);
          return false;
        }
        if (
          !naturalSize ||
          containerSize.width <= 1 ||
          containerSize.height <= 1
        ) {
          return false;
        }

        const geometry = calculatePinDisplayGeometry({
          naturalSize,
          displaySize,
          normalizedX: circle.pinX,
          normalizedY: circle.pinY,
          pinWidth: pinMapWidth,
          pinHeight: pinMapHeight,
          pinOffsetX: DEFAULT_PIN_MAP_OFFSET_X,
          pinOffsetY: DEFAULT_PIN_MAP_OFFSET_Y,
          span: getMapPinSpaceSpan(circle.space),
          orientation: pinOrientation === "auto" ? autoOrientations.get(circle.id) ?? "vertical" : pinOrientation,
        });
        if (!geometry) return false;

        setHighlightedCircleId(circleId);
        const targetScale = 2;
        const pinScreenX = geometry.centerX;
        const pinScreenY = geometry.centerY;
        const centerOffsetX =
          containerSize.width / 2 - pinScreenX * targetScale;
        const centerOffsetY =
          containerSize.height / 2 - pinScreenY * targetScale;
        scale.value = withTiming(targetScale, { duration: 300 });
        savedScale.value = targetScale;
        translateX.value = withTiming(centerOffsetX, { duration: 300 });
        translateY.value = withTiming(centerOffsetY, { duration: 300 });
        savedTranslateX.value = centerOffsetX;
        savedTranslateY.value = centerOffsetY;
        setCurrentScale(targetScale);
        return true;
      },
      [
        circles,
        maps,
        currentMap,
        naturalSize,
        containerSize,
        displaySize,
        selectMap,
        scale,
        savedScale,
        translateX,
        translateY,
        savedTranslateX,
        savedTranslateY,
        pinMapWidth,
        pinMapHeight,
        autoOrientations,
        pinOrientation,
      ],
    );

    useEffect(() => {
      if (pendingFocusCircleId == null) return;
      if (focusCircleNow(pendingFocusCircleId)) {
        setPendingFocusCircleId(null);
      }
    }, [pendingFocusCircleId, focusCircleNow]);

    const mapPinIndex = useMemo(() => buildMapPinIndex(circles), [circles]);

    // The helper applies all map filters in one predicate pass, avoiding up to
    // eight intermediate arrays when the map has hundreds of pins.
    const pinsForMap = useMemo(
      () =>
        selectMapPins(mapPinIndex, {
          mapNumber: currentMap?.mapNumber ?? null,
          colors: colorFilter,
          status: parentStatusFilter,
          priorities: parentPriorityFilter,
          hall: parentHallFilter,
          searchQuery: parentSearchQuery,
          globalSearchEnabled: parentGlobalSearchEnabled,
          itemSearchText: parentSearchTextMap,
          catalogPostOnly: parentCatalogPostOnly,
          hideSkipped: parentHideSkipped,
        }),
      [
        mapPinIndex,
        currentMap?.mapNumber,
        colorFilter,
        parentStatusFilter,
        parentPriorityFilter,
        parentHallFilter,
        parentSearchQuery,
        parentGlobalSearchEnabled,
        parentSearchTextMap,
        parentCatalogPostOnly,
        parentHideSkipped,
      ],
    );

    // The parent already applies the list filters. Keep coordinate-less and
    // unassigned entries here so the route can report them as unavailable.
    const route = useMemo(() => {
      if (!routeEnabled || !currentMap || !naturalSize) return null;
      const allRows = new Map<number, Circle[]>([[0, [...circles]]]);
      const candidates = selectMapPins(allRows, {
        mapNumber: null, colors: colorFilter, status: parentStatusFilter,
        priorities: parentPriorityFilter, hall: parentHallFilter,
        searchQuery: parentSearchQuery, globalSearchEnabled: parentGlobalSearchEnabled,
        itemSearchText: parentSearchTextMap, catalogPostOnly: parentCatalogPostOnly,
        hideSkipped: parentHideSkipped,
      });
      return calculateRecommendedRoute(candidates, {
        mapNumber: currentMap.mapNumber,
        mapNumberUnique: maps.filter(map => map.mapNumber === currentMap.mapNumber).length === 1,
        imageWidth: naturalSize.w,
        imageHeight: naturalSize.h,
      });
    }, [routeEnabled, currentMap, naturalSize, maps, circles, colorFilter, parentStatusFilter,
      parentPriorityFilter, parentHallFilter, parentSearchQuery, parentGlobalSearchEnabled,
      parentSearchTextMap, parentCatalogPostOnly, parentHideSkipped]);

    useImperativeHandle(ref, () => ({
      focusOnCircle(circleId: number) {
        if (!focusCircleNow(circleId)) setPendingFocusCircleId(circleId);
      },
      showRouteInfo() { setRouteInfoVisible(true); },
    }), [focusCircleNow]);

    const updateScaleJS = useCallback((s: number) => setCurrentScale(s), []);

    const getPinDisplayGeometry = useCallback(
      (circle: Circle) => {
        if (!naturalSize || circle.pinX == null || circle.pinY == null) {
          return null;
        }
        return calculatePinDisplayGeometry({
          naturalSize,
          displaySize,
          normalizedX: circle.pinX,
          normalizedY: circle.pinY,
          pinWidth: pinMapWidth,
          pinHeight: pinMapHeight,
          pinOffsetX: DEFAULT_PIN_MAP_OFFSET_X,
          pinOffsetY: DEFAULT_PIN_MAP_OFFSET_Y,
          span: getMapPinSpaceSpan(circle.space),
          orientation: pinOrientation === "auto" ? autoOrientations.get(circle.id) ?? "vertical" : pinOrientation,
        });
      },
      [
        naturalSize,
        displaySize,
        pinMapWidth,
        pinMapHeight,
        autoOrientations,
        pinOrientation,
      ],
    );

    const pinchGesture = Gesture.Pinch()
      .onStart((e) => {
        pinchStartScale.value = scale.value;
        pinchStartTranslateX.value = translateX.value;
        pinchStartTranslateY.value = translateY.value;
        pinchStartFocalX.value = e.focalX;
        pinchStartFocalY.value = e.focalY;
      })
      .onUpdate((e) => {
        transformRevision.value += 1;
        const next = calculateFocalPinchTransform({
          startScale: pinchStartScale.value,
          startTranslateX: pinchStartTranslateX.value,
          startTranslateY: pinchStartTranslateY.value,
          startFocalX: pinchStartFocalX.value,
          startFocalY: pinchStartFocalY.value,
          currentFocalX: e.focalX,
          currentFocalY: e.focalY,
          gestureScale: e.scale,
          minScale: MIN_MAP_SCALE,
          maxScale: MAX_MAP_SCALE,
        });
        scale.value = next.scale;
        translateX.value = next.translateX;
        translateY.value = next.translateY;
      })
      .onEnd(() => {
        savedScale.value = scale.value;
        savedTranslateX.value = translateX.value;
        savedTranslateY.value = translateY.value;
        runOnJS(updateScaleJS)(scale.value);
      });

    const panGesture = Gesture.Pan()
      .minPointers(1)
      .maxPointers(1)
      .onTouchesDown((e, manager) => {
        if (e.numberOfTouches > 1) {
          savedTranslateX.value = translateX.value;
          savedTranslateY.value = translateY.value;
          manager.fail();
        }
      })
      .onUpdate((e) => {
        transformRevision.value += 1;
        translateX.value = savedTranslateX.value + e.translationX;
        translateY.value = savedTranslateY.value + e.translationY;
      })
      .onEnd(() => {
        savedTranslateX.value = translateX.value;
        savedTranslateY.value = translateY.value;
      });

    const doubleTapGesture = Gesture.Tap()
      .numberOfTaps(2)
      .onEnd(() => {
        if (scale.value > 1.5) {
          scale.value = withTiming(1);
          savedScale.value = 1;
          translateX.value = withTiming(0);
          translateY.value = withTiming(0);
          savedTranslateX.value = 0;
          savedTranslateY.value = 0;
          runOnJS(updateScaleJS)(1);
        } else {
          scale.value = withTiming(3);
          savedScale.value = 3;
          runOnJS(updateScaleJS)(3);
        }
      });

    const handleLongPressJS = useCallback(
      (x: number, y: number) => {
        if (!onMapLongPress || !currentMap || !naturalSize) return;
        const mapX = (x - translateX.value) / scale.value;
        const mapY = (y - translateY.value) / scale.value;
        const normX = mapX / displaySize.w;
        const normY = mapY / displaySize.h;
        if (normX >= 0 && normX <= 1 && normY >= 0 && normY <= 1) {
          onMapLongPress(normX, normY, currentMap.mapNumber);
        }
      },
      [onMapLongPress, currentMap, naturalSize, displaySize],
    );

    const longPressGesture = Gesture.LongPress()
      .minDuration(600)
      .onEnd((e, success) => {
        if (!success) return;
        runOnJS(handleLongPressJS)(e.x, e.y);
      });

    // M13: 空白タップでフォーカス解除
    const clearHighlightJS = useCallback(() => {
      setHighlightedCircleId(null);
    }, []);

    const clearHighlightIfBlankJS = useCallback(
      (
        viewportX: number,
        viewportY: number,
        currentScale: number,
        currentTranslateX: number,
        currentTranslateY: number,
        gestureRevision: number,
      ) => {
        // パン・ピンチで変形した後に届く古いタップで選択を消さない。
        if (transformRevision.value !== gestureRevision) return;
        if (!naturalSize) {
          clearHighlightJS();
          return;
        }
        const mapPoint = viewportPointToMapPoint(
          { x: viewportX, y: viewportY },
          {
            scale: currentScale,
            translateX: currentTranslateX,
            translateY: currentTranslateY,
          },
        );
        if (!mapPoint) {
          clearHighlightJS();
          return;
        }
        const minimumTouchSizeInMapSpace = MIN_PIN_TOUCH_SIZE / currentScale;
        for (const circle of pinsForMap) {
          const geometry = getPinDisplayGeometry(circle);
          if (!geometry) continue;
          if (
            isPointInsideMapPinTouchTarget(
              geometry,
              mapPoint.x,
              mapPoint.y,
              minimumTouchSizeInMapSpace,
            )
          ) {
            return;
          }
        }
        clearHighlightJS();
      },
      [naturalSize, pinsForMap, getPinDisplayGeometry, clearHighlightJS, transformRevision],
    );

    const singleTapGesture = Gesture.Tap()
      .numberOfTaps(1)
      .maxDistance(8)
      .maxDuration(250)
      .onBegin(() => { tapStartRevision.value = transformRevision.value; })
      .onEnd((e, success) => {
        if (success && tapStartRevision.value === transformRevision.value) {
          runOnJS(clearHighlightIfBlankJS)(
            e.x,
            e.y,
            scale.value,
            translateX.value,
            translateY.value,
            transformRevision.value,
          );
        }
      });

    const composedGesture = Gesture.Race(
      longPressGesture,
      Gesture.Simultaneous(
        pinchGesture,
        panGesture,
        Gesture.Exclusive(doubleTapGesture, singleTapGesture),
      ),
    );

    const mapAnimatedStyle = useAnimatedStyle(() => ({
      transform: [
        { translateX: translateX.value },
        { translateY: translateY.value },
        { scale: scale.value },
      ],
    }));

    function toggleColorFilter(value: number) {
      const next = new Set(colorFilter);
      if (next.has(value)) next.delete(value); else next.add(value);
      if (onPriorityFilterChange) onPriorityFilterChange(next);
      else setLocalColorFilter(next);
    }

    function adjustPinDimension(
      setter: Dispatch<SetStateAction<number>>,
      delta: number,
    ) {
      setter((value) =>
        clamp(value + delta, MIN_PIN_MAP_DIMENSION, MAX_PIN_MAP_DIMENSION),
      );
    }

    function handlePinPress(circle: Circle) {
      setHighlightedCircleId(circle.id);
      if (onCirclePress) onCirclePress(circle);
    }

    function handleContainerLayout(e: LayoutChangeEvent) {
      const { width, height } = e.nativeEvent.layout;
      setContainerSize({ width, height });
    }

    if (maps.length === 0) {
      return (
        <View style={[styles.center, { backgroundColor: colors.background }]}>
          <Text style={{ color: colors.textSecondary, textAlign: "center" }}>
            マップデータがありません
          </Text>
        </View>
      );
    }

    return (
      <GestureHandlerRootView
        style={[styles.container, { backgroundColor: "#1a1a2e" }]}
      >
        {/* マップタブ切り替え */}
        {maps.length > 1 && (
          <View style={styles.mapTabs}>
            {maps.map((m) => (
              <Pressable
                key={m.id}
                style={[
                  styles.mapTab,
                  { backgroundColor: colors.border },
                  currentMap?.id === m.id && { backgroundColor: colors.tint },
                ]}
                onPress={() => {
                  if (currentMap?.id !== m.id) selectMap(m);
                }}
              >
                <Text
                  style={[
                    styles.mapTabText,
                    { color: colors.textSecondary },
                    currentMap?.id === m.id && {
                      color: "#fff",
                      fontWeight: "600",
                    },
                  ]}
                >
                  マップ {m.mapNumber}
                </Text>
              </Pressable>
            ))}
          </View>
        )}

        {/* マップ専用の操作バー。閉じているときは1行だけ。 */}
        {showFilters && (
          <View style={{ borderBottomWidth: StyleSheet.hairlineWidth, borderBottomColor: colors.border }}>
            <View style={styles.filterRow}>
              <ScrollView horizontal showsHorizontalScrollIndicator={false}
                style={styles.priorityScroll} contentContainerStyle={styles.priorityRow}>
                {priorityOptions.map((opt) => {
                  const isActive = colorFilter.has(opt.value);
                  return (
                    <Pressable key={opt.value} accessibilityRole="checkbox"
                      accessibilityLabel={opt.label} accessibilityState={{ checked: isActive }}
                      style={[
                        styles.filterChip,
                        { borderColor: opt.color },
                        isActive && { backgroundColor: opt.bgColor },
                        !isActive && colorFilter.size > 0 && { opacity: 0.35 },
                      ]}
                      onPress={() => toggleColorFilter(opt.value)}>
                      <View style={[styles.filterDot, { backgroundColor: opt.color }]} />
                      <Text numberOfLines={1} style={[styles.filterChipText, { color: opt.color }]}>{opt.label}</Text>
                    </Pressable>
                  );
                })}
              </ScrollView>
              <View style={[styles.filterDivider, { backgroundColor: colors.border }]} />
              <Pressable testID="map-pin-settings-toggle" accessibilityRole="button"
                accessibilityLabel="ピン設定" accessibilityState={{ expanded: pinSettingsExpanded }}
                onPress={() => setPinSettingsExpanded(v => !v)} style={styles.pinSettingsToggle}>
                <Text numberOfLines={1} style={[styles.filterChipText, { color: colors.textSecondary }]}>ピン設定</Text>
                <FontAwesome name={pinSettingsExpanded ? "caret-up" : "caret-down"} size={12} color={colors.textSecondary} />
              </Pressable>
            </View>
            {pinSettingsExpanded && (
              <View testID="map-pin-settings" style={[styles.pinSettingsPanel, { borderTopColor: colors.border }]}>
                <View style={styles.pinSettingsRow}>
                  <Text style={[styles.pinControlLabel, { color: colors.textSecondary }]}>サイズ</Text>
                  {([
                    ["幅", "width", pinMapWidth, setPinMapWidth],
                    ["高", "height", pinMapHeight, setPinMapHeight],
                  ] as const).map(([label, key, value, setter]) => (
                    <View key={key} style={styles.pinDimensionGroup}>
                      <Text style={[styles.pinDimensionLabel, { color: colors.textSecondary }]}>{label}</Text>
                      <View style={[styles.pinStepper, { borderColor: colors.border }]}>
                        <Pressable testID={'map-pin-' + key + '-decrease'} accessibilityRole="button"
                          accessibilityLabel={label + "を小さく"} disabled={value <= MIN_PIN_MAP_DIMENSION}
                          onPress={() => adjustPinDimension(setter, -PIN_MAP_DIMENSION_STEP)}
                          style={[styles.pinStepButton, { opacity: value <= MIN_PIN_MAP_DIMENSION ? 0.35 : 1 }]}>
                          <Text style={[styles.pinStepText, { color: colors.text }]}>−</Text>
                        </Pressable>
                        <Text style={[styles.pinDimensionValue, { color: colors.text }]}>{value}</Text>
                        <Pressable testID={'map-pin-' + key + '-increase'} accessibilityRole="button"
                          accessibilityLabel={label + "を大きく"} disabled={value >= MAX_PIN_MAP_DIMENSION}
                          onPress={() => adjustPinDimension(setter, PIN_MAP_DIMENSION_STEP)}
                          style={[styles.pinStepButton, { opacity: value >= MAX_PIN_MAP_DIMENSION ? 0.35 : 1 }]}>
                          <Text style={[styles.pinStepText, { color: colors.text }]}>＋</Text>
                        </Pressable>
                      </View>
                    </View>
                  ))}
                </View>
                <View style={styles.pinSettingsRow}>
                  <Text style={[styles.pinControlLabel, { color: colors.textSecondary }]}>縦横</Text>
                  <View style={[styles.pinOrientationGroup, { borderColor: colors.border }]}>
                    {([["vertical", "縦"], ["horizontal", "横"], ["auto", "自動"]] as const).map(([value, label]) => (
                      <Pressable key={value} testID={'map-pin-orientation-' + value} accessibilityRole="radio"
                        accessibilityState={{ checked: pinOrientation === value }} onPress={() => setPinOrientation(value)}
                        style={[styles.pinOrientationButton, pinOrientation === value && { backgroundColor: colors.tint }]}>
                        <Text style={[styles.filterChipText, { color: pinOrientation === value ? "#fff" : colors.text }]}>{label}</Text>
                      </Pressable>
                    ))}
                  </View>
                </View>
                <View style={styles.pinSettingsActions}>
                  <Pressable testID="map-pin-settings-reset" accessibilityRole="button"
                    onPress={() => {
                      setPinMapWidth(DEFAULT_PIN_MAP_WIDTH);
                      setPinMapHeight(DEFAULT_PIN_MAP_HEIGHT);
                      setPinOrientation("vertical");
                    }} style={[styles.pinActionButton, { borderColor: colors.border }]}>
                    <Text style={[styles.filterChipText, { color: colors.text }]}>リセット</Text>
                  </Pressable>
                  <Pressable testID="map-pin-settings-apply" accessibilityRole="button"
                    onPress={() => setPinSettingsExpanded(false)}
                    style={[styles.pinActionButton, { borderColor: colors.tint, backgroundColor: colors.tint }]}>
                    <Text style={[styles.filterChipText, { color: "#fff" }]}>適用</Text>
                  </Pressable>
                </View>
              </View>
            )}
          </View>
        )}

        {/* マップ本体 */}
        <View style={styles.mapArea} onLayout={handleContainerLayout}>
          <GestureDetector gesture={composedGesture}>
            <View
              style={{ flex: 1 }}
            >
            <Animated.View
              style={[
                {
                  width: displaySize.w,
                  height: displaySize.h,
                  transformOrigin: "top left",
                },
                mapAnimatedStyle,
              ]}
            >
              {currentMap && (
                <Image
                  key={mapMetricKey}
                  source={{ uri: currentMap.filename }}
                  style={{ width: displaySize.w, height: displaySize.h }}
                  contentFit="fill"
                  onLoad={(e) => {
                    const { width, height } = e.source;
                    if (width > 0 && height > 0) {
                      // An old image can finish after navigation/tab switch;
                      // do not even publish its natural size into the new map
                      // before the metric-key guard.
                      if (mapMetricKeyRef.current !== mapMetricKey) return;
                      setNaturalSize({ w: width, h: height });
                      if (!mapReadyRecorded.current) {
                        mapReadyRecorded.current = true;
                        const metricEventId = eventId;
                        const metricMapKey = mapMetricKey;
                        const metricRequestKey = mapFmpRequestKey ?? null;
                        recordUiMetric("map-pin-count", pinsForMap.length);
                        mapReadyCancelRef.current();
                        mapReadyCancelRef.current = recordUiMetricAfterPaint(
                          "map-ready-after-data",
                          mapDataReadyStartedAt.current,
                          () =>
                            activeEventIdRef.current === metricEventId &&
                            mapMetricKeyRef.current === metricMapKey,
                        );
                        if (
                          metricRequestKey &&
                          mapFmpRecordedRequestRef.current !== metricRequestKey
                        ) {
                          mapFmpCancelRef.current();
                          mapFmpCancelRef.current = recordUiMetricAfterPaint(
                            "map-fmp",
                            mapFmpStartedAt ?? null,
                            () => {
                              const isCurrent =
                                activeEventIdRef.current === metricEventId &&
                                activeMapFmpRequestKeyRef.current === metricRequestKey &&
                                mapMetricKeyRef.current === metricMapKey;
                              if (isCurrent) {
                                mapFmpRecordedRequestRef.current = metricRequestKey;
                              }
                              return isCurrent;
                            },
                          );
                        }
                      }
                    }
                  }}
                />
              )}
              {/* ピン描画: 正規化座標 × 表示サイズ */}
              {naturalSize &&
                pinsForMap.map((circle) => {
                if (circle.pinX == null || circle.pinY == null) return null;
                const pinColor = getCircleDisplayColor(getColor(circle.priorityColor).color, circle.absenceStatus);
                const geometry = getPinDisplayGeometry(circle);
                if (!geometry) return null;
                const isHighlighted = circle.id === activeHighlight;
                const bw = Math.max(
                  isHighlighted ? 2.5 / currentScale : 0.7 / currentScale,
                  StyleSheet.hairlineWidth,
                );
                const fillColor = withAlpha(
                  pinColor,
                  isHighlighted ? 0.5 : PIN_FILL_ALPHA,
                );
                const outlineColor = isHighlighted ? '#ffffff' : withAlpha(pinColor, PIN_OUTLINE_ALPHA);
                const handlePinLongPress = () => {
                  if (!onPinRemove) return;
                  Alert.alert("ピン削除", `「${circle.name}」のピンを削除しますか？`, [
                    { text: "キャンセル", style: "cancel" },
                    { text: "削除", style: "destructive", onPress: () => onPinRemove(circle) },
                  ]);
                };
                const handlePinDragEnd = onPinMove
                  ? (tx: number, ty: number) => {
                      const deltaNormX = tx / (currentScale * displaySize.w);
                      const deltaNormY = ty / (currentScale * displaySize.h);
                      const newNormX = Math.max(0, Math.min(1, (circle.pinX ?? 0) + deltaNormX));
                      const newNormY = Math.max(0, Math.min(1, (circle.pinY ?? 0) + deltaNormY));
                      onPinMove(circle, newNormX, newNormY);
                    }
                  : undefined;
                const commonPinProps = {
                  key: circle.id,
                  width: geometry.width,
                  height: geometry.height,
                  left: geometry.left,
                  top: geometry.top,
                  fillColor,
                  outlineColor,
                  bw,
                  minTouchSize: MIN_PIN_TOUCH_SIZE / currentScale,
                  isHighlighted,
                  onPress: () => handlePinPress(circle),
                  onLongPress: handlePinLongPress,
                };
                return isHighlighted ? (
                  <DraggablePin {...commonPinProps} onDragEnd={handlePinDragEnd} />
                ) : (
                  <StaticPin {...commonPinProps} />
                );
                })}
              {route && (() => {
                const points = route.steps.map((step, index) => {
                  const geometry = getPinDisplayGeometry(step.circle);
                  return geometry ? { x: geometry.centerX, y: geometry.centerY, index, id: step.circle.id } : null;
                }).filter((point): point is { x: number; y: number; index: number; id: number } => point != null);
                const badgeSize = 24 / currentScale;
                const badgePosition = (point: { x: number; y: number }) => ({
                  x: Math.max(0, Math.min(displaySize.w - badgeSize, point.x - badgeSize / 2)),
                  y: Math.max(0, Math.min(displaySize.h - badgeSize, point.y - badgeSize / 2)),
                });
                const start = route.startPoint ? { x: route.startPoint.x * displaySize.w, y: route.startPoint.y * displaySize.h } : null;
                const startPosition = start && badgePosition(start);
                const positioned = points.map(point => ({ ...point, position: badgePosition(point) }));
                const selected = positioned.find(point => point.id === activeHighlight);
                const occupied: { x: number; y: number }[] = [];
                const visible = new Set<number>();
                const fits = (position: { x: number; y: number }) => occupied.every(other =>
                  Math.abs(position.x - other.x) * currentScale >= 26 || Math.abs(position.y - other.y) * currentScale >= 26);
                if (selected) {
                  occupied.push(selected.position);
                  visible.add(selected.index);
                }
                const showStart = startPosition != null && fits(startPosition);
                if (showStart) occupied.push(startPosition);
                for (const point of positioned) {
                  if (!visible.has(point.index) && fits(point.position)) {
                    occupied.push(point.position);
                    visible.add(point.index);
                  }
                }
                const path = start ? [start, ...points] : points;
                return <View testID="route-overlay" pointerEvents="none" style={[StyleSheet.absoluteFillObject, { zIndex: ROUTE_OVERLAY_Z_INDEX }]}>
                  {path.slice(1).map((point, i) => {
                    const previous = path[i];
                    const dx = point.x - previous.x, dy = point.y - previous.y;
                    const length = Math.hypot(dx, dy);
                    return <View key={`segment-${i}`} testID="route-segment" style={{ position: "absolute", left: (previous.x + point.x - length) / 2, top: (previous.y + point.y) / 2 - 1 / currentScale, width: length, height: 2 / currentScale, backgroundColor: "#155eef", opacity: 0.7, transform: [{ rotate: `${Math.atan2(dy, dx)}rad` }] }} />;
                  })}
                  {points.map(point => <View key={`dot-${point.id}`} testID="route-dot" style={{ position: "absolute", left: point.x - 3 / currentScale, top: point.y - 3 / currentScale, width: 6 / currentScale, height: 6 / currentScale, borderRadius: 3 / currentScale, backgroundColor: "#155eef" }} />)}
                  {showStart && startPosition && <View testID="route-start" style={[styles.routeStart, { left: startPosition.x, top: startPosition.y, width: badgeSize, height: badgeSize, borderRadius: badgeSize / 2 }]}><Text style={[styles.routeNumberText, { fontSize: 11 / currentScale }]}>起</Text></View>}
                  {positioned.filter(point => visible.has(point.index)).map(point => <View key={`route-${point.id}`} testID="route-badge" style={[styles.routeNumber, { left: point.position.x, top: point.position.y, width: badgeSize, height: badgeSize, borderRadius: badgeSize / 2 }]}>
                    <Text style={[styles.routeNumberText, { fontSize: 11 / currentScale }]}>{point.index + 1}</Text>
                  </View>)}
                </View>;
              })()}

            </Animated.View>
            {naturalSize && activeHighlight != null && (() => {
              const circle = pinsForMap.find((p) => p.id === activeHighlight);
              const pin = circle ? getPinDisplayGeometry(circle) : null;
              return circle && pin ? <MapCirclePopup key={circle.id} circle={circle} pin={pin}
                viewport={containerSize} scale={scale} translateX={translateX} translateY={translateY}
                color={getCircleDisplayColor(getColor(circle.priorityColor).color, circle.absenceStatus)} /> : null;
            })()}
            </View>
          </GestureDetector>

        </View>
        <Modal visible={routeInfoVisible} animationType="slide" onRequestClose={() => setRouteInfoVisible(false)}>
          <View style={{ flex: 1, backgroundColor: colors.background, padding: 20, paddingTop: 48 }}>
            <Text style={{ color: colors.text, fontSize: 20, fontWeight: "700" }}>巡回の推定</Text>
            <ScrollView>
              {!route ? <Text style={{ color: colors.text }}>地図画像の読み込みを待っています。</Text> : <>
                <Text style={{ color: colors.text, marginVertical: 12 }}>{route.ambiguousMap ? "同じ地図番号の画像が複数あるため巡回を表示できません。" : `表示中の候補 ${route.steps.length}件`} / 地図・座標不明 {route.unavailableCount}件 / 対象外 {route.excludedCount}件</Text>
                {!route.ambiguousMap && <Text style={{ color: colors.textSecondary, marginBottom: 12 }}>左上を仮の開始点とした直線距離の目安です。優先度と人気の参考値から推定し、人気情報は30日以内 {route.popularityCounts.fresh}件・古い {route.popularityCounts.stale}件・不明 {route.popularityCounts.unknown}件。古い・不明は中立に扱い、混雑や待ち時間は示しません。開始点と選択中の番号が重なる場合は番号を優先します。</Text>}
                {route.steps.map((step, index) => <Text key={step.circle.id} testID="route-list-row" style={{ color: colors.text, paddingVertical: 8, borderBottomWidth: StyleSheet.hairlineWidth, borderBottomColor: colors.border }}>#{index + 1}　{step.circle.space || "スペース不明"}　{step.circle.name || "名称不明"}</Text>)}
              </>}
            </ScrollView>
            <Pressable accessibilityRole="button" onPress={() => setRouteInfoVisible(false)} style={{ padding: 16, alignItems: "center" }}><Text style={{ color: colors.tint }}>閉じる</Text></Pressable>
          </View>
        </Modal>
      </GestureHandlerRootView>
    );
  },
);

export default MapViewComponent;

const styles = StyleSheet.create({
  container: { flex: 1 },
  center: {
    flex: 1,
    alignItems: "center",
    justifyContent: "center",
    padding: 32,
  },
  mapTabs: {
    flexDirection: "row",
    paddingHorizontal: 8,
    paddingTop: 8,
    gap: 8,
  },
  mapTab: { paddingHorizontal: 16, paddingVertical: 6, borderRadius: 16 },
  mapTabText: { fontSize: 13 },
  filterRow: {
    flexDirection: "row",
    paddingHorizontal: 8,
    paddingVertical: 4,
    gap: 6,
    alignItems: "center",
    minHeight: 38,
  },
  priorityScroll: { flex: 1, minWidth: 0 },
  priorityRow: { alignItems: "center", gap: 5 },
  filterChip: {
    flexDirection: "row",
    alignItems: "center",
    gap: 3,
    paddingHorizontal: 8,
    minHeight: 28,
    borderRadius: 14,
    borderWidth: 1.5,
  },
  filterDot: { width: 7, height: 7, borderRadius: 4 },
  filterChipText: { fontSize: 11, fontWeight: "600" },
  filterDivider: { width: StyleSheet.hairlineWidth, height: 22 },
  pinSettingsToggle: { flexDirection: "row", alignItems: "center", justifyContent: "center", minHeight: 34, gap: 5, paddingHorizontal: 4 },
  pinSettingsPanel: { paddingHorizontal: 10, paddingVertical: 8, gap: 7, borderTopWidth: StyleSheet.hairlineWidth },
  pinSettingsRow: { flexDirection: "row", alignItems: "center", gap: 6 },
  pinControlLabel: { fontSize: 12, width: 42, fontWeight: "600" },
  pinDimensionGroup: { flex: 1, minWidth: 0, flexDirection: "row", alignItems: "center", gap: 3 },
  pinDimensionLabel: { fontSize: 11 },
  pinStepper: { flex: 1, flexDirection: "row", alignItems: "center", borderWidth: 1, borderRadius: 8, minWidth: 0 },
  pinStepButton: { minHeight: 34, flex: 1, alignItems: "center", justifyContent: "center" },
  pinStepText: { fontSize: 18, fontWeight: "500" },
  pinDimensionValue: { fontSize: 12, minWidth: 26, textAlign: "center", fontVariant: ["tabular-nums"] },
  pinOrientationGroup: { flex: 1, flexDirection: "row", borderWidth: 1, borderRadius: 8, overflow: "hidden" },
  pinOrientationButton: { flex: 1, minHeight: 34, alignItems: "center", justifyContent: "center" },
  pinSettingsActions: { flexDirection: "row", justifyContent: "space-between", paddingLeft: 48, gap: 8 },
  pinActionButton: { flex: 1, alignItems: "center", justifyContent: "center", minHeight: 32, borderWidth: 1, borderRadius: 8 },
  mapArea: { flex: 1, overflow: "hidden", backgroundColor: "#1a1a2e" },
  routeNumber: { position: "absolute", backgroundColor: "#155eef", borderRadius: 10, height: 20, alignItems: "center", justifyContent: "center" },
  routeStart: { position: "absolute", backgroundColor: "#343434", borderRadius: 10, width: 20, height: 20, alignItems: "center", justifyContent: "center" },
  routeNumberText: { color: "white", fontSize: 11, fontWeight: "700" },
  pinTouchTarget: {
    position: "absolute",
  },
  pin: {
    position: "absolute",
    borderRadius: 1,
  },
  pinHighlighted: {
    opacity: 0.95,
  },
});
