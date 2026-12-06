const assert = require("node:assert/strict");
const Module = require("node:module");
const React = require("react");
const { act, create } = require("react-test-renderer");

async function runImageViewerTests() {
  const originalLoad = Module._load;
  const previousActEnvironment = globalThis.IS_REACT_ACT_ENVIRONMENT;
  globalThis.IS_REACT_ACT_ENVIRONMENT = true;
  const gestures = new Proxy({}, {
    get: () => () => new Proxy({}, { get: (_, name, receiver) => () => receiver }),
  });
  const mocks = {
    "react-native": {
      View: "View", Text: "Text", Modal: "Modal", Pressable: "Pressable",
      StyleSheet: { create: styles => styles }, Platform: { OS: "android" },
    },
    "expo-image": { Image: "Image" },
    "react-native-gesture-handler": {
      Gesture: gestures, GestureDetector: "GestureDetector",
      GestureHandlerRootView: "GestureHandlerRootView",
    },
    "react-native-reanimated": {
      __esModule: true, default: { createAnimatedComponent: component => component },
      useSharedValue: value => React.useRef({ value }).current,
      useAnimatedStyle: fn => fn(), withTiming: value => value, runOnJS: fn => fn,
    },
  };
  Module._load = function (name, ...args) {
    return Object.hasOwn(mocks, name) ? mocks[name] : originalLoad.call(this, name, ...args);
  };
  let renderer;
  try {
    const ImageViewer = require("../components/ImageViewer").default;
    let closed = 0, next = 0;
    let props = { visible: false, uri: "", onClose: () => closed++,
      canNavigateNext: true, onNavigateNext: () => next++ };
    const render = () => React.createElement(ImageViewer, props);
    await act(() => { renderer = create(render()); });
    const update = async changes => {
      props = { ...props, ...changes };
      await act(() => renderer.update(render()));
    };
    const images = () => renderer.root.findAllByType("Image");
    const layout = async (width, height) => {
      const overlay = renderer.root.findAllByType("View").find(node => node.props.onLayout);
      await act(() => overlay.props.onLayout({ nativeEvent: { layout: { width, height } } }));
    };
    const verify = (uri, width, height) => {
      assert.equal(images().length, 1);
      const image = images()[0].props;
      assert.equal(image.source.uri, uri);
      assert.equal(image.allowDownscaling, false);
      assert.equal(image.contentFit, "contain");
      assert.deepEqual(image.style[0], { width, height });
    };

    assert.equal(images().length, 0, "非表示時にロードしない");
    await update({ visible: true, uri: "file:///catalog-a.jpg" });
    assert.equal(images().length, 0, "初回レイアウト確定前にロードしない");
    await layout(1, 1);
    assert.equal(images().length, 0, "仮の極小レイアウトではロードしない");
    await layout(393, 852);
    verify("file:///catalog-a.jpg", 393, 852);
    await act(() => renderer.root.findByProps({ accessibilityLabel: "次の画像" }).props.onPress());
    assert.equal(next, 1);
    await update({ uri: "file:///catalog-b.jpg" });
    verify("file:///catalog-b.jpg", 393, 852);
    await layout(420, 780);
    verify("file:///catalog-b.jpg", 420, 780);
    await act(() => renderer.root.findByType("Modal").props.onRequestClose());
    assert.equal(closed, 1);
    await update({ visible: false, uri: "" });
    assert.equal(images().length, 0);
    await update({ visible: true, uri: "file:///catalog-a.jpg" });
    assert.equal(images().length, 0, "再表示でもレイアウトを再取得する");
    await layout(393, 852);
    verify("file:///catalog-a.jpg", 393, 852);
    await update({ uri: "" });
    assert.equal(images().length, 0, "空のURIをロードしない");
  } finally {
    if (renderer) await act(() => renderer.unmount());
    Module._load = originalLoad;
    globalThis.IS_REACT_ACT_ENVIRONMENT = previousActEnvironment;
  }
}

module.exports = { runImageViewerTests };
