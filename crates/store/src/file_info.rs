//! ファイルの指紋と SHA-256。

use std::fs::{File, Metadata};
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use eap_core::fingerprint::{FileFingerprint, fnv1a64_hex};
use eap_core::identity::hex_lower;
use sha2::{Digest, Sha256};

use crate::error::{IoContext, StoreError, StoreResult};

/// 管理対象の配下でリンクや Windows のジャンクションを経由しない。
pub(crate) fn check_path(root: &Path, path: &Path) -> StoreResult<()> {
    let mut current = root.to_path_buf();
    for part in path
        .strip_prefix(root)
        .map_err(|_| StoreError::Invalid("管理領域外のパスです".into()))?
        .components()
    {
        let std::path::Component::Normal(name) = part else {
            return Err(StoreError::Invalid("不正な相対パスです".into()));
        };
        current.push(name);
        let info = match std::fs::symlink_metadata(&current) {
            Ok(info) => info,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(StoreError::io_at("パスの検査", &current, e)),
        };
        #[cfg(windows)]
        let linked = std::os::windows::fs::MetadataExt::file_attributes(&info) & 0x400 != 0;
        #[cfg(not(windows))]
        let linked = info.is_symlink();
        if linked {
            return Err(StoreError::Invalid(format!(
                "リンクを経由できません: {}",
                current.display()
            )));
        }
    }
    Ok(())
}

/// 現行の Python と同じ指紋。`modified_ns` は Windows の FILETIME（100ns 単位）から正確に求まる。
pub fn fingerprint_of(metadata: &Metadata, bytes: &[u8]) -> FileFingerprint {
    let modified_ns = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        });
    FileFingerprint {
        modified_ms: modified_ns / 1_000_000,
        modified_ns,
        file_size: metadata.len(),
        content_hash: fnv1a64_hex(bytes),
    }
}

/// 大きな画像でも全体をメモリへ載せずに SHA-256 を求める。
pub fn sha256_file(path: &Path) -> StoreResult<String> {
    let mut file = File::open(path).at("ファイルを開く", path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer).at("読み込み", path)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex_lower(&hasher.finalize()))
}
