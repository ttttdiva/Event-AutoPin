import { useEffect, useState } from 'react';
import {
  StyleSheet,
  View,
  Modal,
  Pressable,
  Text,
  type LayoutChangeEvent,
  Platform,
} from 'react-native';
import { Image } from 'expo-image';
import {
  GestureDetector,
  Gesture,
  GestureHandlerRootView,
} from 'react-native-gesture-handler';
import Animated, {
  useSharedValue,
  useAnimatedStyle,
  withTiming,
  runOnJS,
} from 'react-native-reanimated';

interface ImageViewerProps {
  visible: boolean;
  uri: string;
  onClose: () => void;
  onNavigatePrevious?: () => void;
  onNavigateNext?: () => void;
  canNavigatePrevious?: boolean;
  canNavigateNext?: boolean;
  /** Remote catalog proxy: do not persist image bytes, show generic failure. */
  remotePreview?: boolean;
}

const AnimatedImage = Animated.createAnimatedComponent(Image);
const MAX_SCALE = 8;
const DOUBLE_TAP_SCALE = 4;

export default function ImageViewer({
  visible,
  uri,
  onClose,
  onNavigatePrevious,
  onNavigateNext,
  canNavigatePrevious = false,
  canNavigateNext = false,
  remotePreview = false,
}: ImageViewerProps) {
  const scale = useSharedValue(1);
  const savedScale = useSharedValue(1);
  const translateX = useSharedValue(0);
  const translateY = useSharedValue(0);
  const savedTranslateX = useSharedValue(0);
  const savedTranslateY = useSharedValue(0);

  const [containerSize, setContainerSize] = useState<{ width: number; height: number } | null>(null);
  const [remoteError, setRemoteError] = useState(false);
  useEffect(() => setRemoteError(false), [visible, uri]);

  useEffect(() => {
    if (!visible) setContainerSize(null);
  }, [visible]);

  function resetTransform() {
    scale.value = withTiming(1);
    savedScale.value = 1;
    translateX.value = withTiming(0);
    translateY.value = withTiming(0);
    savedTranslateX.value = 0;
    savedTranslateY.value = 0;
  }

  function handleNavigate(direction: -1 | 1) {
    resetTransform();
    if (direction < 0) {
      onNavigatePrevious?.();
    } else {
      onNavigateNext?.();
    }
  }

  useEffect(() => {
    if (!visible || Platform.OS !== 'web') return;
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === 'ArrowLeft' && canNavigatePrevious) {
        event.preventDefault();
        handleNavigate(-1);
      } else if (event.key === 'ArrowRight' && canNavigateNext) {
        event.preventDefault();
        handleNavigate(1);
      } else if (event.key === 'Escape') {
        event.preventDefault();
        handleClose();
      }
    };
    window.addEventListener('keydown', handleKey);
    return () => window.removeEventListener('keydown', handleKey);
  });

  const pinchGesture = Gesture.Pinch()
    .onUpdate((e) => {
      scale.value = savedScale.value * e.scale;
    })
    .onEnd(() => {
      if (scale.value < 1) {
        scale.value = withTiming(1);
        savedScale.value = 1;
        translateX.value = withTiming(0);
        translateY.value = withTiming(0);
        savedTranslateX.value = 0;
        savedTranslateY.value = 0;
      } else if (scale.value > MAX_SCALE) {
        scale.value = withTiming(MAX_SCALE);
        savedScale.value = MAX_SCALE;
      } else {
        savedScale.value = scale.value;
      }
    });

  const panGesture = Gesture.Pan()
    .minPointers(1)
    .onUpdate((e) => {
      translateX.value = savedTranslateX.value + e.translationX;
      translateY.value = savedTranslateY.value + e.translationY;
    })
    .onEnd((e) => {
      const absX = Math.abs(e.translationX);
      const absY = Math.abs(e.translationY);
      const isSwipe =
        savedScale.value <= 1.05 && absX > 70 && absX > absY * 1.4;
      if (isSwipe) {
        translateX.value = withTiming(0);
        translateY.value = withTiming(0);
        savedTranslateX.value = 0;
        savedTranslateY.value = 0;
        if (e.translationX > 0 && canNavigatePrevious) {
          runOnJS(handleNavigate)(-1);
        } else if (e.translationX < 0 && canNavigateNext) {
          runOnJS(handleNavigate)(1);
        }
        return;
      }

      if (scale.value <= 1.05) {
        translateX.value = withTiming(0);
        translateY.value = withTiming(0);
        savedTranslateX.value = 0;
        savedTranslateY.value = 0;
      } else {
        savedTranslateX.value = translateX.value;
        savedTranslateY.value = translateY.value;
      }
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
      } else {
        scale.value = withTiming(DOUBLE_TAP_SCALE);
        savedScale.value = DOUBLE_TAP_SCALE;
      }
    });

  const composedGesture = Gesture.Simultaneous(
    pinchGesture,
    panGesture,
    doubleTapGesture
  );

  const animatedStyle = useAnimatedStyle(() => ({
    transform: [
      { translateX: translateX.value },
      { translateY: translateY.value },
      { scale: scale.value },
    ],
  }));

  function handleLayout(e: LayoutChangeEvent) {
    const { width, height } = e.nativeEvent.layout;
    // Wait for the real modal dimensions before creating the image request.
    if (width > 1 && height > 1) {
      setContainerSize((previous) =>
        previous?.width === width && previous.height === height ? previous : { width, height }
      );
    }
  }

  function handleClose() {
    resetTransform();
    onClose();
  }

  return (
    <Modal
      visible={visible}
      transparent
      animationType="fade"
      onRequestClose={handleClose}
      statusBarTranslucent
    >
      {visible && <GestureHandlerRootView style={styles.root}>
        <View style={styles.overlay} onLayout={handleLayout}>
          {/* 閉じるボタン */}
          <Pressable style={styles.closeBtn} onPress={handleClose}>
            <Text style={styles.closeBtnText}>✕</Text>
          </Pressable>

          {canNavigatePrevious && <Pressable accessibilityRole="button" accessibilityLabel="前の画像" style={[styles.navBtn, { left: 12 }]} onPress={() => handleNavigate(-1)}><Text style={styles.closeBtnText}>‹</Text></Pressable>}
          {canNavigateNext && <Pressable accessibilityRole="button" accessibilityLabel="次の画像" style={[styles.navBtn, { right: 12 }]} onPress={() => handleNavigate(1)}><Text style={styles.closeBtnText}>›</Text></Pressable>}
          {containerSize && uri ? <GestureDetector gesture={composedGesture}>
            <AnimatedImage
              source={{ uri }}
              style={[
                {
                  width: containerSize.width,
                  height: containerSize.height,
                },
                animatedStyle,
              ]}
              contentFit="contain"
              allowDownscaling={false}
              {...(remotePreview ? { cachePolicy: "none" as const, onError: () => setRemoteError(true) } : {})}
            />
          </GestureDetector> : null}
          {remotePreview && remoteError ? <View pointerEvents="none" style={styles.remoteError}><Text style={styles.closeBtnText}>画像を取得できません。PC接続を確認してください。</Text></View> : null}
        </View>
      </GestureHandlerRootView>}
    </Modal>
  );
}

const styles = StyleSheet.create({
  remoteError: { position: "absolute", top: "45%", alignSelf: "center", backgroundColor: "#222d", borderRadius: 8, padding: 12 },
  root: {
    flex: 1,
  },
  overlay: {
    flex: 1,
    backgroundColor: 'rgba(0,0,0,0.92)',
    justifyContent: 'center',
    alignItems: 'center',
  },
  navBtn: { position: "absolute", top: "50%", zIndex: 10, width: 40, height: 40, borderRadius: 20, backgroundColor: "rgba(255,255,255,0.2)", alignItems: "center", justifyContent: "center" },
  closeBtn: {
    position: 'absolute',
    top: 50,
    right: 20,
    zIndex: 10,
    width: 40,
    height: 40,
    borderRadius: 20,
    backgroundColor: 'rgba(255,255,255,0.2)',
    alignItems: 'center',
    justifyContent: 'center',
  },
  closeBtnText: {
    color: '#fff',
    fontSize: 18,
    fontWeight: '600',
  },
});
