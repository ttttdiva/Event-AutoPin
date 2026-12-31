//! Rust 側の高速画像デコード・縮小・BGRA RenderImage キャッシュ。
//! UI スレッドを止めずにバックグラウンドでデコードし、境界付きのキャッシュでメモリ消費を抑える。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::RenderImage;
use image::Frame;
use smallvec::smallvec;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub path: PathBuf,
    pub max_edge: u32,
}

#[derive(Clone)]
pub struct DecodedImage {
    pub render: Arc<RenderImage>,
    pub orig_width: u32,
    pub orig_height: u32,
    pub decoded_width: u32,
    pub decoded_height: u32,
}

impl DecodedImage {
    /// CSSの回転中心と同じく、画像中心を保ち、外接矩形に収めたBGRA画像を作る。
    pub(crate) fn rotated_thumbnail(&self, degrees: f32) -> (Arc<RenderImage>, f32, f32) {
        let (w, h) = (self.decoded_width as f32, self.decoded_height as f32);
        let (sin, cos) = degrees.to_radians().sin_cos();
        let out_w = (w * cos + h * sin).ceil() as u32;
        let out_h = (h * cos + w * sin).ceil() as u32;
        let Some(bytes) = self.render.as_bytes(0) else {
            return (self.render.clone(), 1., 1.);
        };
        let pixels = image::RgbaImage::from_fn(out_w, out_h, |x, y| {
            let dx = x as f32 + 0.5 - out_w as f32 * 0.5;
            let dy = y as f32 + 0.5 - out_h as f32 * 0.5;
            let src_x = dx * cos + dy * sin + w * 0.5;
            let src_y = dy * cos - dx * sin + h * 0.5;
            if !(0.0..w).contains(&src_x) || !(0.0..h).contains(&src_y) {
                return image::Rgba([0; 4]);
            }
            // 旧CSSの回転に合わせ、画素の中心を基準に周囲4点を線形補間する。
            let x = (src_x - 0.5).max(0.);
            let y = (src_y - 0.5).max(0.);
            let (x0, y0) = (x as usize, y as usize);
            let x1 = (x0 + 1).min(self.decoded_width as usize - 1);
            let y1 = (y0 + 1).min(self.decoded_height as usize - 1);
            image::Rgba(std::array::from_fn(|channel| {
                let read = |i: usize, j: usize| {
                    bytes[(j * self.decoded_width as usize + i) * 4 + channel] as f32
                };
                let a = read(x0, y0) * (1. - x.fract()) + read(x1, y0) * x.fract();
                let b = read(x0, y1) * (1. - x.fract()) + read(x1, y1) * x.fract();
                (a * (1. - y.fract()) + b * y.fract()).round() as u8
            }))
        });
        (
            Arc::new(RenderImage::new(smallvec![Frame::new(pixels)])),
            out_w as f32 / w,
            out_h as f32 / h,
        )
    }
}

#[derive(Clone)]
pub enum ImageEntry {
    Ready(DecodedImage),
    Failed(String),
}

struct CacheInner {
    entries: HashMap<ImageKey, ImageEntry>,
    order: VecDeque<ImageKey>,
    in_flight: HashSet<ImageKey>,
    max_entries: usize,
}

/// スレッド安全な画像キャッシュ。デコードとリサイズはすべて Rust 側（`image` クレート）で行う。
#[derive(Clone)]
pub struct ImageStore {
    inner: Arc<Mutex<CacheInner>>,
}

impl Default for ImageStore {
    fn default() -> Self {
        Self::new(256)
    }
}

impl ImageStore {
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(CacheInner {
                entries: HashMap::new(),
                order: VecDeque::new(),
                in_flight: HashSet::new(),
                max_entries: max_entries.max(16),
            })),
        }
    }

    /// キャッシュ済み画像を返す。未取得なら `None` を返し、同時に重複ロードを防ぐため `should_load` を true にする。
    pub fn get_or_mark_loading(&self, path: &Path, max_edge: u32) -> (Option<ImageEntry>, bool) {
        let key = ImageKey {
            path: path.to_path_buf(),
            max_edge,
        };
        let Ok(mut guard) = self.inner.lock() else {
            return (None, false);
        };
        if let Some(entry) = guard.entries.get(&key) {
            return (Some(entry.clone()), false);
        }
        if guard.in_flight.contains(&key) {
            return (None, false);
        }
        guard.in_flight.insert(key);
        (None, true)
    }

    /// デコード結果をキャッシュへ格納する（上限を超えた古い項目を破棄）。
    pub fn insert(&self, path: PathBuf, max_edge: u32, entry: ImageEntry) {
        let key = ImageKey { path, max_edge };
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        guard.in_flight.remove(&key);
        if !guard.entries.contains_key(&key) {
            guard.order.push_back(key.clone());
        }
        guard.entries.insert(key, entry);
        while guard.entries.len() > guard.max_entries {
            if let Some(oldest) = guard.order.pop_front() {
                guard.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.entries.clear();
            guard.order.clear();
            guard.in_flight.clear();
        }
    }

    pub fn len(&self) -> usize {
        self.inner.lock().map_or(0, |g| g.entries.len())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// 画像ファイルを Rust でデコード・縮小し、GPUI の BGRA `RenderImage` へ変換する。
pub fn decode_to_render_image(path: &Path, max_edge: u32) -> Result<DecodedImage, String> {
    let reader = image::ImageReader::open(path)
        .map_err(|e| format!("画像を開けません: {e}"))?
        .with_guessed_format()
        .map_err(|e| format!("画像形式を判定できません: {e}"))?;
    let dyn_img = reader
        .decode()
        .map_err(|e| format!("画像をデコードできません: {e}"))?;
    render_decoded(dyn_img, max_edge)
}

/// Memory-only catalog image decoder. Never writes a second copy on disk.
pub fn decode_catalog_image(bytes: &[u8], max_edge: u32) -> Result<DecodedImage, String> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(96 * 1024 * 1024);
    reader.limits(limits);
    let dyn_img = reader.decode().map_err(|e| e.to_string())?;
    render_decoded(dyn_img, max_edge)
}

fn render_decoded(dyn_img: image::DynamicImage, max_edge: u32) -> Result<DecodedImage, String> {
    let orig_width = dyn_img.width();
    let orig_height = dyn_img.height();

    let resized = if max_edge > 0 && (orig_width > max_edge || orig_height > max_edge) {
        if max_edge <= 512 {
            dyn_img.resize(max_edge, max_edge, image::imageops::FilterType::Triangle)
        } else {
            dyn_img.thumbnail(max_edge, max_edge)
        }
    } else {
        dyn_img
    };

    let mut rgba = resized.to_rgba8();
    let decoded_width = rgba.width();
    let decoded_height = rgba.height();
    // GPUI RenderImage は BGRA バイト順を期待する。
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let frame = Frame::new(rgba);
    let render = Arc::new(RenderImage::new(smallvec![frame]));
    Ok(DecodedImage {
        render,
        orig_width,
        orig_height,
        decoded_width,
        decoded_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn decode_scales_large_image_and_swaps_rb_to_bgra() {
        let dir = tempfile::tempdir().ok();
        let Some(dir) = dir else {
            return;
        };
        let path = dir.path().join("sample.png");
        let mut img = RgbaImage::new(400, 200);
        for pixel in img.pixels_mut() {
            *pixel = Rgba([0x10, 0x20, 0x30, 0xff]);
        }
        assert!(img.save(&path).is_ok());

        let decoded = decode_to_render_image(&path, 100);
        assert!(decoded.is_ok());
        if let Ok(decoded) = decoded {
            assert_eq!((decoded.orig_width, decoded.orig_height), (400, 200));
            assert_eq!((decoded.decoded_width, decoded.decoded_height), (100, 50));
            let bytes = decoded.render.as_bytes(0).unwrap_or(&[]);
            assert!(bytes.len() >= 4);
            // RGBA [0x10, 0x20, 0x30, 0xff] -> BGRA [0x30, 0x20, 0x10, 0xff]
            assert_eq!(&bytes[..4], &[0x30, 0x20, 0x10, 0xff]);
        }
    }

    #[test]
    fn image_store_enforces_capacity_limit() {
        let store = ImageStore::new(16);
        for i in 0..24 {
            let p = PathBuf::from(format!("img_{i}.png"));
            let (_, should) = store.get_or_mark_loading(&p, 128);
            assert!(should);
            store.insert(p, 128, ImageEntry::Failed("test".into()));
        }
        assert!(store.len() <= 16);
    }
}
