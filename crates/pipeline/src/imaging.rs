//! 高負荷な画像処理（サムネイル生成・並列縮小・寸法取得）を Rust 側で実行する。
use anyhow::{Result, ensure};
use std::{
    path::{Path, PathBuf},
    thread,
};

pub fn thumbnail(source: &Path, destination: &Path, edge: u32) -> Result<()> {
    ensure!((1..=4096).contains(&edge));
    let image = image::ImageReader::open(source)?
        .with_guessed_format()?
        .decode()?;
    let parent = destination.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    image
        .thumbnail(edge, edge)
        .write_to(&mut tmp, image::ImageFormat::Png)?;
    tmp.persist_noclobber(destination)?;
    Ok(())
}

pub fn batch_thumbnails(tasks: &[(PathBuf, PathBuf, u32)], workers: usize) -> Result<usize> {
    ensure!((1..=32).contains(&workers));
    if tasks.is_empty() {
        return Ok(0);
    }
    let chunk_size = tasks.len().div_ceil(workers);
    thread::scope(|s| {
        let mut handles = Vec::new();
        for chunk in tasks.chunks(chunk_size) {
            handles.push(s.spawn(move || -> Result<usize> {
                let mut count = 0;
                for (src, dst, edge) in chunk {
                    thumbnail(src, dst, *edge)?;
                    count += 1;
                }
                Ok(count)
            }));
        }
        let mut total = 0;
        for h in handles {
            total += h
                .join()
                .map_err(|_| anyhow::anyhow!("画像処理ワーカーが異常終了しました"))??;
        }
        Ok(total)
    })
}

pub fn dimensions(path: &Path) -> Result<(u32, u32)> {
    Ok(image::image_dimensions(path)?)
}
