//! 移行前後の照合。集計結果以外の設定値や認証情報を表示しない。
use crate::{
    DataRoot, StoreError, StoreResult,
    config_store::{value_to_yaml, yaml_to_value},
    data_backup::{backup_targets, reference_targets},
    error::IoContext,
    file_info::sha256_file,
};
use eap_core::{
    EventDocument,
    circle_master::CircleMaster,
    identity::sha256_hex,
    json::{self, JsonStyle},
    purchase::PurchaseStatus,
};
use std::{collections::BTreeMap, fs};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Counts {
    pub events: usize,
    pub circles: usize,
    pub items: usize,
    pub pins: usize,
    /// 座標が null のレコードも含む旧棚卸しの件数。
    pub pin_fields: usize,
    pub with_uid: usize,
    pub master: usize,
    pub cuts: usize,
    pub config_keys: usize,
    /// 未購入、購入済、買えなかった、見送りの順。
    pub item_status: [usize; 4],
    pub circle_status: [usize; 4],
}

#[derive(PartialEq, Eq)]
pub struct Audit {
    pub counts: Counts,
    hashes: BTreeMap<String, String>,
}

impl Audit {
    pub fn differences<'a>(&'a self, other: &'a Self) -> Vec<&'a str> {
        let mut names: Vec<_> = self
            .hashes
            .keys()
            .chain(other.hashes.keys())
            .filter(|key| self.hashes.get(*key) != other.hashes.get(*key))
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names.dedup();
        names
    }
}

pub fn audit(root: &DataRoot) -> StoreResult<Audit> {
    let mut counts = Counts::default();
    let mut hashes = BTreeMap::new();
    for (name, path) in backup_targets(root)? {
        let bytes = fs::read(&path).at("照合用読み込み", &path)?;
        let digest = if name == "config.yaml" {
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| StoreError::Invalid("設定の文字コードが不正です".into()))?;
            let value = yaml_to_value(text)?;
            counts.config_keys = value
                .as_object()
                .ok_or_else(|| StoreError::Invalid("設定はマップで指定してください".into()))?
                .len();
            if yaml_to_value(&value_to_yaml(&value)?)? != value {
                return Err(StoreError::Invalid(
                    "設定の再変換で内容が変化しました".into(),
                ));
            }
            sha256_hex(&json::to_canonical_bytes(&value))
        } else if name.ends_with(".json") {
            let value = json::parse_bytes(&bytes)?;
            let style = JsonStyle::detect(&bytes);
            let encoded = if name.starts_with("events/") {
                let doc = EventDocument::from_value(value.clone())?;
                let summary = doc.summary();
                counts.events += 1;
                counts.circles += summary.circles;
                counts.items += summary.items;
                counts.pins += summary.pins;
                counts.pin_fields += doc
                    .circles()
                    .iter()
                    .filter(|c| c.contains_key("pin_x") && c.contains_key("pin_y"))
                    .count();
                counts.with_uid += usize::from(
                    [&value, &value["event"], &value["metadata"]]
                        .iter()
                        .any(|v| {
                            v["event_uid"]
                                .as_str()
                                .is_some_and(|s| !s.trim().is_empty())
                        }),
                );
                for status in PurchaseStatus::ALL {
                    counts.item_status[status.code() as usize] += summary.item_status.get(status);
                    counts.circle_status[status.code() as usize] +=
                        summary.circle_status.get(status);
                }
                doc.to_bytes(style)
            } else if name == "circle_master.json" {
                let master = CircleMaster::from_value(value.clone())?;
                counts.master = master.len();
                json::to_pretty_bytes(&master.to_value(), style)
            } else {
                json::to_pretty_bytes(&value, style)
            };
            if json::parse_bytes(&encoded)? != value {
                return Err(StoreError::Invalid(format!(
                    "{name} の再変換で内容が変化しました"
                )));
            }
            sha256_hex(&json::to_canonical_bytes(&value))
        } else {
            sha256_hex(&bytes)
        };
        hashes.insert(name, digest);
    }
    if hashes.is_empty() {
        return Err(StoreError::Invalid("照合対象のないフォルダーです".into()));
    }
    for (name, path) in reference_targets(root)? {
        counts.cuts += 1;
        hashes.insert(name, sha256_file(&path)?);
    }
    Ok(Audit { counts, hashes })
}
