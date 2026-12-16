//! 保存前の競合検出に使う `event.json` の指紋（現行 `_event_file_fingerprint` と同じ値）。
//!
//! クライアントは読み込み時の指紋を保存要求に添え、ファイルが他の処理（Python の再処理、
//! 旧アプリ、Android の取込）で変わっていたら保存を拒否する。

use serde::{Deserialize, Serialize};

use crate::identity::sha256_hex;

/// FNV-1a 64 ビット（現行実装と同じ。`content_hash` は 16 桁の 16 進）。
pub fn fnv1a64_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    format!("{hash:016x}")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub modified_ms: u64,
    pub modified_ns: u64,
    pub file_size: u64,
    pub content_hash: String,
}

/// 保存要求が添える期待値。指定された項目だけを照合する（現行と同じ）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExpectedBase {
    pub modified_ms: Option<u64>,
    pub modified_ns: Option<u64>,
    pub file_size: Option<u64>,
    pub content_hash: Option<String>,
    /// SHA-256（小文字 16 進 64 桁）。
    pub sha256: Option<String>,
}

impl ExpectedBase {
    pub fn is_empty(&self) -> bool {
        self.modified_ms.is_none()
            && self.modified_ns.is_none()
            && self.file_size.is_none()
            && self.content_hash.is_none()
            && self.sha256.is_none()
    }

    /// 現在のファイルが期待値と一致するか。不一致の項目名を返す。
    pub fn check(&self, actual: &FileFingerprint, actual_bytes: &[u8]) -> Result<(), BaseMismatch> {
        if let Some(expected) = self.modified_ms
            && expected != actual.modified_ms
        {
            return Err(BaseMismatch::Fingerprint("modified_ms"));
        }
        if let Some(expected) = self.modified_ns
            && expected != actual.modified_ns
        {
            return Err(BaseMismatch::Fingerprint("modified_ns"));
        }
        if let Some(expected) = self.file_size
            && expected != actual.file_size
        {
            return Err(BaseMismatch::Fingerprint("file_size"));
        }
        if let Some(expected) = &self.content_hash
            && *expected != actual.content_hash
        {
            return Err(BaseMismatch::Fingerprint("content_hash"));
        }
        if let Some(expected) = &self.sha256 {
            let expected = expected.trim().to_lowercase();
            if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(BaseMismatch::InvalidSha256);
            }
            if expected != sha256_hex(actual_bytes) {
                return Err(BaseMismatch::Sha256);
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BaseMismatch {
    #[error("event.json が読み込み後に変更されています（{0} が一致しません）")]
    Fingerprint(&'static str),
    #[error("event.json の SHA-256 が一致しません")]
    Sha256,
    #[error("expected_sha256 は SHA-256（16 進 64 桁）で指定してください")]
    InvalidSha256,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv1a_matches_known_vectors() {
        // 標準の FNV-1a 64 ビットのテストベクタ。
        assert_eq!(fnv1a64_hex(b""), "cbf29ce484222325");
        assert_eq!(fnv1a64_hex(b"a"), "af63dc4c8601ec8c");
        assert_eq!(fnv1a64_hex(b"foobar"), "85944171f73967e8");
    }

    fn fingerprint(bytes: &[u8]) -> FileFingerprint {
        FileFingerprint {
            modified_ms: 1_700_000_000_000,
            modified_ns: 1_700_000_000_000_000_000,
            file_size: bytes.len() as u64,
            content_hash: fnv1a64_hex(bytes),
        }
    }

    #[test]
    fn only_supplied_fields_are_compared() {
        let bytes = b"{}\n";
        let actual = fingerprint(bytes);
        let expected = ExpectedBase {
            file_size: Some(3),
            ..ExpectedBase::default()
        };
        assert!(expected.check(&actual, bytes).is_ok());
        let stale = ExpectedBase {
            content_hash: Some("0000000000000000".into()),
            ..ExpectedBase::default()
        };
        assert_eq!(
            stale.check(&actual, bytes),
            Err(BaseMismatch::Fingerprint("content_hash"))
        );
        assert!(ExpectedBase::default().is_empty());
    }

    #[test]
    fn sha256_must_be_valid_and_match() {
        let bytes = b"hello";
        let actual = fingerprint(bytes);
        let good = ExpectedBase {
            sha256: Some(sha256_hex(bytes).to_uppercase()),
            ..ExpectedBase::default()
        };
        assert!(good.check(&actual, bytes).is_ok());
        let bad = ExpectedBase {
            sha256: Some("zz".into()),
            ..ExpectedBase::default()
        };
        assert_eq!(bad.check(&actual, bytes), Err(BaseMismatch::InvalidSha256));
        let other = ExpectedBase {
            sha256: Some(sha256_hex(b"other")),
            ..ExpectedBase::default()
        };
        assert_eq!(other.check(&actual, bytes), Err(BaseMismatch::Sha256));
    }
}
