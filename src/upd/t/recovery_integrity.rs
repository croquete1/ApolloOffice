use super::*;
use std::fs;

fn application(data: &Path, me: &Path) -> Ax {
    let db = crate::db::Db::open(&data.join("office.db")).unwrap();
    std::sync::Arc::new(crate::app::App::new(
        db,
        data.to_path_buf(),
        1,
        me.to_path_buf(),
    ))
}

// Model a historical database created by a writer without FK enforcement.
// The service connection never changes its own settings.
fn orphan(directory: &Path) {
    let db = rusqlite::Connection::open(directory.join("office.db")).unwrap();
    db.pragma_update(None, "foreign_keys", false).unwrap();
    db.execute(
        "insert into private_followups(job,observed,fingerprint) values(91,'fixture',?1)",
        ["a".repeat(64)],
    )
    .unwrap();
    db.pragma_update(None, "foreign_keys", true).unwrap();
    for check in ["pragma quick_check", "pragma integrity_check"] {
        let status: String = db.query_row(check, [], |row| row.get(0)).unwrap();
        assert_eq!(status, "ok");
    }
    let table: String = db
        .query_row("pragma foreign_key_check", [], |row| row.get(0))
        .unwrap();
    assert_eq!(table, "private_followups");
}

fn restore_job(a: &Ax) {
    let db = a.db.0.lock().unwrap();
    assert_eq!(
        db.execute(
            "insert into jobs(id,repo,kind,st,t0,t1)
        values(91,'fixture/suspended','followup','approve',1,1)",
            []
        )
        .unwrap(),
        1
    );
    assert!(!db
        .prepare("pragma foreign_key_check")
        .unwrap()
        .exists([])
        .unwrap());
}

#[test]
fn broken_source_never_installs_or_leaves_an_accepted_copy() {
    let (root, _guard) = pending_fixture("broken-source");
    let data = root.join("data");
    let me = exe_path(&root);
    let staged = root.join("staged.bin");
    fs::write(&me, b"old executable").unwrap();
    fs::write(&staged, b"new executable").unwrap();
    let app = application(&data, &me);
    orphan(&data);
    let writer = reserve_database_writer(&data.join("office.db")).unwrap();
    assert!(replace_verified_update(&app, b"new executable", &staged, None).is_err());
    assert_eq!(fs::read(&me).unwrap(), b"old executable");
    assert_eq!(fs::read(&staged).unwrap(), b"new executable");
    assert!(read_pending_install(&data).unwrap().is_none());
    assert!(!fs::read_dir(&data).unwrap().any(|entry| entry
        .unwrap()
        .file_name()
        .to_string_lossy()
        .starts_with(recovery::PREFIX)));
    drop(writer);
    restore_job(&app);
    let _writer = reserve_database_writer(&data.join("office.db")).unwrap();
    replace_verified_update(&app, b"new executable", &staged, None).unwrap();
    assert_eq!(fs::read(&me).unwrap(), b"new executable");
    verify_launch(&data, &me).unwrap();
}

#[test]
fn broken_live_database_does_not_confirm_health() {
    let (root, _guard) = pending_fixture("broken-live");
    let (data, me) = install_fixture(&root);
    assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Pending);
    let marker = pending(&data);
    let app = application(&data, &me);
    orphan(&data);
    assert!(confirm_install(&app).is_err());
    assert_eq!(pending(&data), marker);
    assert_eq!(app.db.kg("upd_confirmed"), Value::Null);
    restore_job(&app);
    confirm_install(&app).unwrap();
    assert!(read_pending_install(&data).unwrap().is_none());
    assert_eq!(app.db.kg("upd_confirmed")["recovery"], marker.recovery);
}

#[test]
fn matching_hashes_do_not_authorize_an_inconsistent_recovery() {
    let (root, _guard) = pending_fixture("broken-copy");
    let (data, me) = install_fixture(&root);
    let original = pending(&data);
    let copy = data.join(&original.recovery);
    let database = copy.join("office.db");
    let receipt = copy.join("recovery.json");
    let original_db = fs::read(&database).unwrap();
    let original_receipt = fs::read(&receipt).unwrap();
    let active = fs::read(data.join("office.db")).unwrap();
    orphan(&copy);
    // Construct a self-consistent fixture so that the digest gate cannot mask the check.
    let mut record: Value = serde_json::from_slice(&original_receipt).unwrap();
    record["database_sha256"] = json!(recovery_hash(&database).unwrap());
    fs::write(&receipt, serde_json::to_vec(&record).unwrap()).unwrap();
    let mut marker = pending(&data);
    marker.recovery_sha256 = Some(recovery_hash(&receipt).unwrap());
    write_pending_install(&data, &marker).unwrap();
    let destination = root.join("export");
    assert!(export_recovery(&copy, &destination, marker.recovery_sha256.as_deref()).is_err());
    assert!(!destination.exists());
    assert!(verify_launch(&data, &me).is_err());
    assert!(rollback_in_place(&data, &me).is_err());
    assert_eq!(pending(&data), marker);
    assert_eq!(fs::read(&me).unwrap(), b"new executable");
    assert_eq!(fs::read(data.join("office.db")).unwrap(), active);
    fs::write(&database, &original_db).unwrap();
    fs::write(&receipt, original_receipt).unwrap();
    write_pending_install(&data, &original).unwrap();
    export_recovery(&copy, &destination, original.recovery_sha256.as_deref()).unwrap();
    assert_eq!(
        fs::read(destination.join("office.db")).unwrap(),
        original_db
    );
    verify_launch(&data, &me).unwrap();
    rollback_in_place(&data, &me).unwrap();
    assert_eq!(fs::read(&me).unwrap(), b"old executable");
}

#[test]
fn failed_confirmation_write_preserves_the_prior_receipt_and_pending_update() {
    let (root, _guard) = pending_fixture("broken-confirmation");
    let (data, me) = install_fixture(&root);
    assert_eq!(begin_startup(&data, &me).unwrap(), StartupUpdate::Pending);
    let marker = pending(&data);
    let app = application(&data, &me);
    let previous = json!({"version":"older","at":1});
    app.db.try_ks("upd_confirmed", &previous).unwrap();
    for trigger in [
        "create trigger fault before update on kv when new.k='upd_confirmed'
            begin select raise(ignore); end",
        "create trigger fault after update on kv when new.k='upd_confirmed' and new.v<>'{}'
            begin update kv set v='{}' where k=new.k; end",
    ] {
        app.db.0.lock().unwrap().execute_batch(trigger).unwrap();
        assert!(confirm_install(&app).is_err());
        assert_eq!(pending(&data), marker);
        assert_eq!(app.db.kg("upd_confirmed"), previous);
        app.db
            .0
            .lock()
            .unwrap()
            .execute_batch("drop trigger fault")
            .unwrap();
    }
    confirm_install(&app).unwrap();
    assert!(read_pending_install(&data).unwrap().is_none());
    assert_eq!(app.db.kg("upd_confirmed")["recovery"], marker.recovery);
}
