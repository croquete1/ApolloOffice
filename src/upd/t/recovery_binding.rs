use super::*;

// Use two real pre-update copies with the same executable and schema, but
// different data. Each is valid for the installation that created it.
fn with_other_copy(check: impl FnOnce(&Path, &Path, &Path, &Path)) {
    let (root, _one) = pending_fixture("first-office");
    let (other, _two) = pending_fixture("other-office");
    let (data, me) = install_fixture(&root);
    let separate = crate::db::Db::open(&other.join("data/office.db")).unwrap();
    separate.ks("office_identity", &json!("second"));
    drop(separate);
    let (second, _) = install_fixture(&other);
    let recovery = data.join(pending_name(&data));
    let alternative = second.join(pending_name(&second));
    assert_ne!(
        std::fs::read(recovery.join("office.db")).unwrap(),
        std::fs::read(alternative.join("office.db")).unwrap()
    );
    assert_eq!(
        std::fs::read(recovery_executable(&recovery)).unwrap(),
        std::fs::read(recovery_executable(&alternative)).unwrap()
    );
    verify_launch(&second, &exe_path(&other)).unwrap();
    verify_launch(&data, &me).unwrap();
    check(&data, &me, &recovery, &alternative);
}

fn swap(left: &Path, right: &Path) {
    for name in ["office.db", "recovery.json"] {
        let first = std::fs::read(left.join(name)).unwrap();
        let second = std::fs::read(right.join(name)).unwrap();
        std::fs::write(left.join(name), second).unwrap();
        std::fs::write(right.join(name), first).unwrap();
    }
}

#[test]
fn refuse_another_snapshot_before_launch_or_marker_retirement() {
    with_other_copy(|data, me, ours, other| {
        let marker = pending(data);
        swap(ours, other);
        assert!(verify_launch(data, me).is_err());
        std::fs::write(me, b"old executable").unwrap();
        assert!(begin_startup(data, me).is_err());
        assert_eq!(pending(data), marker);
        swap(ours, other);
        assert_eq!(begin_startup(data, me).unwrap(), StartupUpdate::Normal);
    });
}

#[test]
fn refuse_another_snapshot_before_health_confirmation() {
    with_other_copy(|data, me, ours, other| {
        assert_eq!(begin_startup(data, me).unwrap(), StartupUpdate::Pending);
        let marker = pending(data);
        let db = crate::db::Db::open(&data.join("office.db")).unwrap();
        let app = std::sync::Arc::new(crate::app::App::new(
            db,
            data.to_path_buf(),
            1,
            me.to_path_buf(),
        ));
        swap(ours, other);
        assert!(confirm_install(&app).is_err());
        assert_eq!(pending(data), marker);
        assert_eq!(app.db.kg("upd_confirmed"), Value::Null);
        swap(ours, other);
        confirm_install(&app).unwrap();
        let record = app.db.kg("upd_confirmed");
        assert_eq!(
            record["recovery_sha256"].as_str(),
            marker.recovery_sha256.as_deref()
        );
        assert_eq!(record["recovery"], marker.recovery);
        assert_eq!(
            confirmed_recovery(&record),
            Some((
                marker.recovery.as_str(),
                marker.recovery_sha256.as_deref().unwrap()
            ))
        );
        let mut malformed = record.clone();
        malformed["recovery"] = json!("untrusted\nrecord");
        assert!(confirmed_recovery(&malformed).is_none());
        malformed = record;
        malformed["recovery_sha256"] = Value::Null;
        assert!(confirmed_recovery(&malformed).is_none());
        assert!(read_pending_install(data).unwrap().is_none());
    });
}

#[test]
fn rollback_uses_only_the_reserved_snapshot() {
    with_other_copy(|data, me, ours, other| {
        assert_eq!(begin_startup(data, me).unwrap(), StartupUpdate::Pending);
        let marker = pending(data);
        let path = data.join("office.db");
        let live = std::fs::read(&path).unwrap();
        swap(ours, other);
        assert!(rollback_in_place(data, me).is_err());
        assert_eq!(pending(data), marker);
        assert_eq!(std::fs::read(&path).unwrap(), live);
        assert_eq!(std::fs::read(me).unwrap(), b"new executable");
        assert_eq!(snapshot_count(data, "update-failed-"), 0);
        swap(ours, other);
        rollback_in_place(data, me).unwrap();
        assert_eq!(std::fs::read(me).unwrap(), b"old executable");
        assert_eq!(
            std::fs::read(path).unwrap(),
            std::fs::read(ours.join("office.db")).unwrap()
        );
    });
}

#[test]
fn verify_reserved_copy_before_database_open_and_offline_export() {
    with_other_copy(|data, me, ours, other| {
        let marker = pending(data);
        assert!(boot(data, me, true).is_err());
        assert_eq!(begin_startup(data, me).unwrap(), StartupUpdate::Pending);
        let pin = marker.recovery_sha256.as_deref();
        assert_eq!(
            pin,
            Some(recovery_hash(&ours.join("recovery.json")).unwrap().as_str())
        );
        assert_eq!(pending(data).recovery_sha256.as_deref(), pin);
        boot(data, me, true).unwrap();
        let destination = data.join("safe-export");
        swap(ours, other);
        assert!(boot(data, me, true).is_err());
        assert!(export_recovery(ours, &destination, pin).is_err());
        assert!(!destination.exists());
        assert_eq!(pending(data).starts, 1);
        assert_eq!(snapshot_count(data, "update-failed-"), 0);
        swap(ours, other);
        boot(data, me, true).unwrap();
        export_recovery(ours, &destination, pin).unwrap();
        assert_eq!(
            std::fs::read(ours.join("recovery.json")).unwrap(),
            std::fs::read(destination.join("recovery.json")).unwrap()
        );
    });
}

#[test]
fn marker_cannot_mix_legacy_and_bound_fields_or_directory_names() {
    let (root, _guard) = pending_fixture("marker-schema");
    let (data, _) = install_fixture(&root);
    let marker = pending(&data);
    let value = marker.to_json();
    assert_eq!(value["format"], 2);
    assert_eq!(PendingInstall::parse(&value.to_string()).unwrap(), marker);
    let reject = |bad: &Value| assert!(PendingInstall::parse(&bad.to_string()).is_err());
    for invalid in [
        Value::Null,
        json!(""),
        json!("a".repeat(63)),
        json!("A".repeat(64)),
        json!("g".repeat(64)),
        json!(20),
    ] {
        let mut bad = value.clone();
        bad["recovery_sha256"] = invalid;
        reject(&bad);
    }
    let mut bad = value.clone();
    bad["format"] = json!(1);
    reject(&bad);
    let mut missing = value.clone();
    missing.as_object_mut().unwrap().remove("recovery_sha256");
    reject(&missing);
    missing["format"] = json!(1);
    reject(&missing);
    let legacy_name = json!(format!("update-backup-{}", "b".repeat(32)));
    let mut mixed = value.clone();
    mixed["recovery"] = legacy_name.clone();
    reject(&mixed);
    missing["recovery"] = legacy_name;
    assert_eq!(
        PendingInstall::parse(&missing.to_string())
            .unwrap()
            .to_json(),
        missing
    );
    let duplicate = format!(
        r#"{{"recovery_sha256":"{}",{}"#,
        "d".repeat(64),
        &value.to_string()[1..]
    );
    assert!(PendingInstall::parse(&duplicate).is_err());
}
