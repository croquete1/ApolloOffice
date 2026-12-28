use super::*;

// Only the unsigned observation parser is exercised here. Signed packages
// and worker statements are checked separately by the process drill.
fn sample(challenge: &Challenge, id: &str, windows: bool) -> Value {
    let system = if windows {
        json!({"family":"windows","distribution":"Professional","version":"25H2",
            "architecture":"amd64","running_kernel":"10.0.26200","registered_build":"26200.10253",
            "client":true, "update_reference":null,"privileged":false})
    } else {
        json!({"family":"linux","distribution":"debian","version":"13","architecture":"x86_64",
            "running_kernel":"6.12.0-1-amd64","privileged":false})
    };
    let mut report = json!({
        "scope":"inventory_only","system":system,"native_x64":true,
        "vpn_identity":crate::vpn::identity_report(),"wireguard":crate::vpn::tunnel_report(16).unwrap(),
        "installed_release":{},"worker_approval":{},"docker":{},
        "sqlite_runtime":crate::db::security::runtime::inspect().unwrap(),
        "review_required":REVIEW,"production_authorized":false,
    });
    attach(&mut report, challenge, id).unwrap();
    report
}

#[test]
fn separate_observations_require_one_fresh_comparison_and_distinct_installations() {
    for invalid in [
        "0".repeat(64),
        "a".repeat(63),
        "A".repeat(64),
        "a".repeat(65),
    ] {
        assert!(invalid.parse::<Challenge>().is_err());
    }
    let challenge = "1".repeat(64).parse::<Challenge>().unwrap();
    let next = "2".repeat(64).parse::<Challenge>().unwrap();
    let a = "a".repeat(32);
    let b = "b".repeat(32);
    let win = sample(&challenge, &a, true).to_string();
    let linux = sample(&challenge, &b, false).to_string();
    assert!(!win.contains(&a) && !win.contains(&challenge.0));
    assert_ne!(challenge.installation(&a), next.installation(&a));
    assert!(parse_pair(&win, &linux, &challenge).is_ok());
    assert!(parse_pair(&linux, &win, &challenge).is_err());
    assert!(parse_pair(&win, &linux, &next).is_err());
    for stale in [sample(&challenge, &a, false), sample(&next, &b, false)] {
        assert!(parse_pair(&win, &stale.to_string(), &challenge).is_err());
    }
    let duplicate = win.replacen('{', r#"{"scope":"inventory_only","#, 1);
    assert!(parse_pair(&duplicate, &linux, &challenge).is_err());
}

#[test]
fn incomplete_partial_inventories_or_reported_hazards_are_refused() {
    let challenge = "3".repeat(64).parse::<Challenge>().unwrap();
    let win = sample(&challenge, &"a".repeat(32), true);
    let linux = sample(&challenge, &"b".repeat(32), false).to_string();
    for (field, wrong) in [
        ("/format", json!("apollo-office.host-inventory/v2")),
        ("/native_x64", json!(false)),
        ("/production_authorized", json!(true)),
        ("/review_required", json!([])),
        ("/system/privileged", json!(true)),
        ("/system/registered_build", json!("26200.10251")),
        ("/system/registered_build", json!("26100.10253")),
        ("/system/update_reference", json!("pending")),
        ("/system/architecture", json!("arm64")),
        ("/system/version", json!("unknown\n")),
        ("/observation/installation_sha256", json!("0".repeat(64))),
        ("/observation/observed_at", json!(-1)),
        ("/wireguard/configured_peers", json!(17)),
        ("/wireguard/configured_peers", json!(0)),
        ("/wireguard/socket_policy", json!("unknown")),
        ("/wireguard", Value::Null),
        ("/vpn_identity/key_match", Value::Null),
    ] {
        let mut modified = win.clone();
        *modified.pointer_mut(field).unwrap() = wrong;
        assert!(
            parse_pair(&modified.to_string(), &linux, &challenge).is_err(),
            "{field}"
        );
    }
    for field in win.as_object().unwrap().keys() {
        let mut modified = win.clone();
        modified.as_object_mut().unwrap().remove(field);
        assert!(
            parse_pair(&modified.to_string(), &linux, &challenge).is_err(),
            "{field}"
        );
    }
    assert!(parse_pair(&win.to_string(), &linux, &challenge).is_ok());
}

#[test]
fn paired_reports_require_each_sqlite_observation() {
    let c = "a".repeat(64).parse::<Challenge>().unwrap();
    let mut win = sample(&c, &"1".repeat(32), true);
    let mut linux = sample(&c, &"2".repeat(32), false);
    assert!(parse_pair(&win.to_string(), &linux.to_string(), &c).is_ok());
    for (field, wrong) in [
        ("source_id", json!("other")),
        ("version", json!("3.55.1")),
        ("version_number", json!("3055000")),
        ("attach_write", json!(true)),
        ("trusted_schema", json!(0)),
        ("defensive", json!(1)),
        ("load_extension_functions", json!(1)),
        ("double_quoted_dml", json!(true)),
        ("fts_modules", json!(1)),
        ("quick_check_ok", json!(false)),
        ("json_triggers_ok", json!(false)),
        ("unknown", json!(false)),
    ] {
        let mut first = win.clone();
        let mut second = linux.clone();
        assert_ne!(first["sqlite_runtime"][field], wrong);
        first["sqlite_runtime"][field] = wrong.clone();
        second["sqlite_runtime"][field] = wrong;
        assert!(
            parse_pair(&first.to_string(), &linux.to_string(), &c).is_err(),
            "{field}"
        );
        assert!(
            parse_pair(&win.to_string(), &second.to_string(), &c).is_err(),
            "{field}"
        );
        assert!(
            parse_pair(&first.to_string(), &second.to_string(), &c).is_err(),
            "{field}"
        );
    }
    for report in [&mut win, &mut linux] {
        report["format"] = json!("apollo-office.host-inventory/v3");
    }
    assert!(parse_pair(&win.to_string(), &linux.to_string(), &c).is_err());
    win = sample(&c, &"1".repeat(32), true);
    linux = sample(&c, &"2".repeat(32), false);
    win.as_object_mut().unwrap().remove("sqlite_runtime");
    assert!(
        parse_pair(&win.to_string(), &linux.to_string(), &c).is_err(),
        "missing Windows database runtime accepted"
    );
    linux.as_object_mut().unwrap().remove("sqlite_runtime");
    assert!(
        parse_pair(&win.to_string(), &linux.to_string(), &c).is_err(),
        "two missing database runtimes accepted"
    );
    for report in [&mut win, &mut linux] {
        report["format"] = json!("apollo-office.host-inventory/v3");
    }
    assert!(parse_pair(&win.to_string(), &linux.to_string(), &c).is_err());
}
