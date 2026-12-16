use eap_core::config::{ConfigView, Role};
use eap_store::{
    DataRoot,
    audit::audit,
    circle_master_store::CircleMasterStore,
    config_store::ConfigStore,
    data_backup::{create_data_backup, restore_data_backup, verify_backup},
    events::{EventStore, SaveOptions, save_event},
};
use std::fs;

#[test]
fn rejects_invalid_event_names_and_preserves_broken_master() {
    let dir = tempfile::tempdir().unwrap();
    let store = EventStore::new(dir.path());
    for name in ["..", "../b", "A/B", "C:outside", ".hidden", ""] {
        assert!(store.entry(name).is_err());
    }
    let path = dir.path().join("circle_master.json");
    let master = CircleMasterStore::new(&path, dir.path().join("default_cuts"));
    let loaded = master.load().unwrap();
    fs::write(&path, b"broken").unwrap();
    assert!(master.save(&loaded.master, loaded.style, None).is_err());
    assert_eq!(fs::read(&path).unwrap(), b"broken");
}

#[test]
fn equal_counts_do_not_hide_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = DataRoot::new(dir.path());
    let folder = root.events_dir().join("A");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir(root.default_cuts_dir()).unwrap();
    fs::write(root.config_yaml(), "model: old").unwrap();
    let path = folder.join("event.json");
    fs::write(
        &path,
        br#"{"circles":[{"pin_x":null,"pin_y":null,"checked":1,"unknown":1}]}"#,
    )
    .unwrap();
    let before = audit(&root).unwrap();
    assert_eq!((before.counts.pin_fields, before.counts.pins), (1, 0));
    fs::write(
        &path,
        br#"{"circles":[{"unknown":2,"pin_x":null,"pin_y":null,"checked":1}]}"#,
    )
    .unwrap();
    fs::write(root.config_yaml(), "model: new").unwrap();
    let after = audit(&root).unwrap();
    assert_eq!(before.counts, after.counts);
    assert_eq!(
        before.differences(&after),
        ["config.yaml", "events/A/event.json"]
    );
    fs::write(root.default_cuts_dir().join("a.jpg"), b"img").unwrap();
    assert_eq!(
        after.differences(&audit(&root).unwrap()),
        ["default_cuts/a.jpg"]
    );
}

#[test]
fn refuses_unrelated_file_in_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = DataRoot::new(dir.path());
    fs::write(root.config_yaml(), "model: old").unwrap();
    let backup = create_data_backup(&root, &root.data_backups_dir(), false)
        .unwrap()
        .dir;
    let path = backup.join("manifest.json");
    let original = fs::read_to_string(&path).unwrap();
    fs::rename(
        backup.join("files/config.yaml"),
        backup.join("files/main.py"),
    )
    .unwrap();
    fs::write(path, original.replace("config.yaml", "main.py")).unwrap();
    assert!(verify_backup(&backup).is_err());
    assert!(!dir.path().join("main.py").exists());
}

#[test]
#[ignore = "EAP_COPY に稼働データの一時コピーを指定"]
fn real_copy_round_trip() -> Result<(), Box<dyn std::error::Error>> {
    let source = DataRoot::new(std::env::var_os("EAP_COPY").ok_or("EAP_COPY 未指定")?);
    let before = audit(&source)?;
    assert!(
        before.counts.events > 0
            && before.counts.master > 0
            && before.counts.cuts > 0
            && before.counts.config_keys > 0
    );
    let dir = tempfile::tempdir()?;
    let dest = DataRoot::new(dir.path());
    let backup = create_data_backup(&source, &dest.data_backups_dir(), true)?;
    fs::create_dir(dest.default_cuts_dir())?;
    for file in fs::read_dir(source.default_cuts_dir())? {
        let file = file?;
        fs::copy(file.path(), dest.default_cuts_dir().join(file.file_name()))?;
    }
    let report = restore_data_backup(&backup.dir, &dest, false)?;
    assert_eq!(report.restored.len(), backup.files);
    assert!(report.changed_references.is_empty());
    let events = EventStore::new(dest.events_dir());
    for entry in events.list()? {
        let loaded = events.load(&entry)?;
        save_event(&entry.json_path, &loaded.document, &SaveOptions::default())?;
        events.load(&entry)?;
    }
    let master = CircleMasterStore::new(dest.circle_master_json(), dest.default_cuts_dir());
    let loaded = master.load()?;
    master.save(&loaded.master, loaded.style, None)?;
    let config = ConfigStore::new(dest.config_yaml());
    let original = config.load_value()?;
    config.save_merged("{}")?;
    let saved = config.load_value()?;
    for role in [
        Role::Text,
        Role::SiteStructure,
        Role::Vision,
        Role::OshinagakiPost,
    ] {
        assert!(
            ConfigView::new(&original).unwrap().role(role)
                == ConfigView::new(&saved).unwrap().role(role)
        );
    }
    let after = audit(&dest)?;
    assert_eq!(before.counts, after.counts);
    assert!(before.differences(&after).is_empty());
    println!("照合一致 {:?}", after.counts);
    Ok(())
}
