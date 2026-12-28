use super::*;
use crate::coordination::tests::two_installations;

fn batch(a: &Ax, sql: &str) {
    a.db.0.lock().unwrap().execute_batch(sql).unwrap();
}

fn fixture() -> Value {
    json!({
        "apollo_office": crate::app::V,
        "t": now(),
        "set": {"hunters": 1, "budday": 7.5, "wh":{"from":"08:00","to":"18:00","on":true}},
        "repos": [
            {"full":"croquete1/new","trust":"untrusted","on_":1,"steward_close":1,"bud":2.5,"ci":"cargo test","lang":"pt-PT"},
            {"full":"croquete1/r","on_":0,"ci":"should not replace"}
        ],
        "hosts": [{"id":"local","dk":1,"ssh":"","raw":0,"trust":"untrusted","ci":2}]
    })
}

async fn download(a: &Ax) -> (StatusCode, Value) {
    dashboard_for_test(
        a,
        Method::GET,
        "/api/export",
        String::new(),
        Audience::Local,
        None,
    )
    .await
}

async fn upload(a: &Ax, backup: &Value) -> (StatusCode, Value) {
    dashboard_for_test(
        a,
        Method::POST,
        "/api/import",
        backup.to_string(),
        Audience::Local,
        None,
    )
    .await
}

fn assert_original(a: &Ax) {
    assert_eq!(a.db.kg("set"), json!({"hunters":2,"budday":3.0}));
    assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
    assert_eq!(a.db.n("select count(*) from rp", pa![]), 1);
    assert_eq!(
        a.db.n(
            "select count(*) from rp where full='croquete1/r' and on_=1 and ci=''",
            pa![]
        ),
        1
    );
    assert_eq!(a.db.n("select count(*) from repository_bindings where approved=1 and full='croquete1/r' and repository_id=42",pa![]),1);
}

#[tokio::test]
async fn private_import_refuses_out_of_scope_or_ambiguous_decisions_before_mutation() {
    let ((a, _), _) = two_installations();
    a.db.ks("set", &json!({"hunters":2,"budday":3.0}));
    for (field, entry) in [
        ("repos", json!({"full":"other/fork"})),
        (
            "repos",
            json!({"full":"croquete1/ApolloOffice-coordination"}),
        ),
        ("repos", json!({"full":"croquete1/NEW"})),
        (
            "repos",
            json!({"full":"croquete1/a","repository_id":33,"approved":1}),
        ),
        ("repos", json!({"full":"croquete1/a","on_":2})),
        ("repos", json!({"full":"croquete1/a","bud":"free"})),
        ("repos", json!({"full":"croquete1/a","ci":"x".repeat(4001)})),
        ("repos", json!({"full":"croquete1/a","lang":1})),
        ("hosts", json!({"id":"remote","ssh":"remote","dk":1})),
        ("hosts", json!({"id":"local","dk":1})),
    ] {
        let mut data = fixture();
        data[field].as_array_mut().unwrap().push(entry);
        let (status, _) = upload(&a, &data).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}");
        assert_original(&a);
    }
    for host in [
        json!({"id":"local","dk":0}),
        json!({"id":"local","dk":1,"raw":1}),
        json!({"id":"local","dk":1,"ssh":"remote"}),
        json!({"id":"local","dk":1,"ci":9}),
        json!({"id":"local","dk":1,"on_":1}),
        json!({"id":"gh","dk":1}),
    ] {
        let mut data = fixture();
        data["hosts"][0] = host;
        assert_eq!(upload(&a, &data).await.0, StatusCode::BAD_REQUEST);
        assert_original(&a);
    }
    for invalid in [json!(false), json!(null), json!({})] {
        let mut data = fixture();
        data["hosts"] = invalid;
        assert_eq!(upload(&a, &data).await.0, StatusCode::BAD_REQUEST);
        assert_original(&a);
    }
}

#[tokio::test]
async fn inventories_over_the_limit_never_import_a_prefix() {
    let ((a, _), _) = two_installations();
    a.db.ks("set", &json!({"hunters":2,"budday":3.0}));
    let mut data = fixture();
    data["repos"] = json!((0..501)
        .map(|i| json!({"full":format!("croquete1/repo{i}")}))
        .collect::<Vec<_>>());
    assert_eq!(upload(&a, &data).await.0, StatusCode::BAD_REQUEST);
    assert_original(&a);
}

#[tokio::test]
async fn errors_in_the_local_inventory_prevent_exporting_a_partial_copy() {
    let ((a, _), _) = two_installations();
    batch(&a, "alter table hs rename to unavailable_hosts");
    let (status, body) = download(&a).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.get("repos").is_none());
    assert!(!body.to_string().contains("hs"));
    batch(&a, "alter table unavailable_hosts rename to hs");
    assert_eq!(download(&a).await.0, StatusCode::OK);
}

#[tokio::test]
async fn import_verifies_the_whole_transaction_before_reporting_success() {
    let ((a, _), _) = two_installations();
    a.db.ks("set", &json!({"hunters":2,"budday":3.0}));
    for change in [
        "before update on kv when new.k='set' begin select raise(ignore); end",
        "before update of ci on rp begin select raise(ignore); end",
        "before insert on hs begin select raise(ignore); end",
        "after insert on hs begin update hs set on_=1; end",
        "after insert on hs begin update hs set trust='any'; end",
        "after insert on hs begin update rp set ci='changed' where full='croquete1/new'; end",
        "after insert on hs begin update rp set on_=0 where full='croquete1/r'; end",
        "after insert on hs begin update kv set v='{}' where k='set'; end",
        "after insert on hs begin insert into repository_bindings values('croquete1/new',16768315,48,1); end",
        "after insert on hs begin select raise(abort,'private fault detail'); end",
    ] {
        batch(&a,&format!("create trigger transfer_fault {change};"));
        let (status,body) = upload(&a,&fixture()).await;
        assert!(!status.is_success(),"{change}");
        assert!(!body.to_string().contains("private fault detail"));
        assert_original(&a);
        assert_eq!(a.db.n("select count(*) from repository_bindings",pa![]),1);
        batch(&a,"drop trigger transfer_fault;");
    }
    assert_eq!(upload(&a, &fixture()).await.0, StatusCode::OK);
}

#[tokio::test]
async fn import_does_not_replace_local_authority_or_enable_any_restored_work() {
    let ((a, grant), (b, _)) = two_installations();
    let data = fixture();
    a.db.ks("up:local", &json!(true));
    assert_eq!(upload(&a, &data).await.0, StatusCode::OK);
    assert_eq!(a.db.kg("set")["budday"], 7.5);
    assert_eq!(
        a.db.n(
            "select count(*) from rp where full='croquete1/new' and on_=0 and steward_close=0
             and ci='cargo test' and lang='pt-PT' and trust='untrusted' and bud=2.5",
            pa![]
        ),
        1
    );
    assert_eq!(
        a.db.n(
            "select count(*) from rp where full='croquete1/r' and on_=1 and ci=''",
            pa![]
        ),
        1
    );
    assert_eq!(a.db.n("select count(*) from repository_bindings", pa![]), 1);
    assert!(grant.current(&a.db, None));
    assert_eq!(a.db.n("select count(*) from hs where id='local' and ssh='' and dk=1 and raw=0 and on_=0 and trust='untrusted' and ci=2",pa![]),1);
    assert!(a.db.try_kg("up:local").unwrap().is_none());
    let (status, backup) = download(&a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(backup["repos"].as_array().unwrap().len(), 2);
    assert_eq!(backup["hosts"].as_array().unwrap().len(), 1);
    assert_eq!(upload(&b, &backup).await.0, StatusCode::OK);
    assert_eq!(upload(&b, &backup).await.0, StatusCode::OK);
    let (_, copy) = download(&b).await;
    for key in ["set", "repos", "hosts"] {
        assert_eq!(copy[key], backup[key], "{key}");
    }
}

#[tokio::test]
async fn settings_must_survive_parse_save_and_combination_without_loss() {
    let ((a, _), _) = two_installations();
    a.db.ks("set", &json!({"hunters":2,"budday":3.0}));
    for raw in [
        r#"{"budday":3,"budday":0}"#,
        r#"{"budday":1e-500}"#,
        r#"{"px":{"provider":[2,1e-500]}}"#,
        r#"{"px":{"provider":[2,3,4]}}"#,
        r#"{"px":{"A":[2,3],"a":[4,5]}}"#,
        r#"{"wh":{"on":false,"from":"00:00","to":"24:00"}}"#,
        r#"{"prov":{}}"#,
        r#"{"token":"unexpected"}"#,
        r#"{"hunters":13}"#,
        r#"{"tokday":1.1}"#,
        r#"{"md":{"unknown":"default"}}"#,
    ] {
        let data = format!(r#"{{"apollo_office":"0.10.16","repos":[],"hosts":[],"set":{raw}}}"#);
        let (status, _) =
            dashboard_for_test(&a, Method::POST, "/api/import", data, Audience::Local, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{raw}");
        assert_original(&a);
    }
    let raw = r#"{"apollo_office":"0.10.16","repos":[{"full":"croquete1/new","bud":1e-500}],"hosts":[],"set":{}}"#;
    assert_eq!(
        dashboard_for_test(
            &a,
            Method::POST,
            "/api/import",
            raw.into(),
            Audience::Local,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_original(&a);
    let mut data = fixture();
    data["repos"][0]["ci"] = json!(r#"echo "1e-500" && cargo test"#);
    data["set"] = json!({"tokday":9_007_199_254_740_993_i64,"px":{"provider":[1.25,2.0]}});
    let raw = data.to_string();
    let at_limit = format!("{raw}{}", " ".repeat(DASHBOARD_BODY_LIMIT - raw.len()));
    assert_eq!(
        dashboard_for_test(
            &a,
            Method::POST,
            "/api/import",
            format!("{at_limit} "),
            Audience::Local,
            None
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_original(&a);
    assert_eq!(
        dashboard_for_test(
            &a,
            Method::POST,
            "/api/import",
            at_limit,
            Audience::Local,
            None
        )
        .await
        .0,
        StatusCode::OK
    );
    let (status, backup) = download(&a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        backup["set"]["tokday"].as_i64(),
        Some(9_007_199_254_740_993_i64)
    );
    assert_eq!(backup["set"]["px"], data["set"]["px"]);
    assert_eq!(backup["repos"][0]["ci"], data["repos"][0]["ci"]);
}

#[tokio::test]
async fn settings_corruption_never_becomes_a_usable_export_or_an_overwrite() {
    let ((a, _), _) = two_installations();
    for raw in [
        r#"{"hunters":1,"hunters":0}"#,
        r#"{"md":"wrong"}"#,
        "not json",
        "null",
        r#"{"budday":1e-500}"#,
    ] {
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "insert into kv(k,v) values('set',?) on conflict(k) do update set v=excluded.v",
                [raw],
            )
            .unwrap();
        assert_eq!(
            download(&a).await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{raw}"
        );
        assert!(!upload(&a, &fixture()).await.0.is_success());
        assert_eq!(
            a.db.0
                .lock()
                .unwrap()
                .query_row("select v from kv where k='set'", [], |r| r
                    .get::<_, String>(0))
                .unwrap(),
            raw
        );
    }
    a.db.ks("set",&json!({"auto":true,"ntfy":"hidden","discord":"hidden","unknown":"hidden","prov":{"cc":{"kv":"hidden"}},"updates":true,"hunters":3}));
    let (status, file) = download(&a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["set"], json!({"hunters":3}));
    assert!(!file.to_string().contains("hidden"));
    batch(&a, "update rp set ci=cast(x'80' as text)");
    assert_eq!(download(&a).await.0, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn importing_rechecks_the_current_session_and_the_office_identity() {
    let ((a, grant), _) = two_installations();
    a.db.ks("set", &json!({"hunters":2,"budday":3.0}));
    for action in [
        "delete from ses",
        "delete from private_installation",
        "update repository_bindings set approved=0",
        "insert into kv(k,v) values('up:local','true')",
    ] {
        batch(
            &a,
            &format!("create trigger stale after insert on hs begin {action}; end;"),
        );
        assert!(!upload(&a, &fixture()).await.0.is_success(), "{action}");
        assert_original(&a);
        assert!(grant.current(&a.db, None));
        batch(&a, "drop trigger stale;");
    }
    a.drain.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(!upload(&a, &fixture()).await.0.is_success());
    assert_original(&a);
    a.drain.store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(upload(&a, &fixture()).await.0, StatusCode::OK);
}

#[tokio::test]
async fn combined_inventory_must_fit_the_next_restore() {
    let ((a, _), _) = two_installations();
    a.db.ks("set", &json!({"hunters":2,"budday":3.0}));
    let mut data = fixture();
    // The compact input fits. Adding the default columns to the file would exceed the limit.
    data["repos"] = json!((0..270)
        .map(|i| json!({"full":format!("croquete1/repo{i}"),"ci":"x".repeat(3700)}))
        .collect::<Vec<_>>());
    assert!(data.to_string().len() < DASHBOARD_BODY_LIMIT);
    assert!(!upload(&a, &data).await.0.is_success());
    assert_original(&a);
    data["repos"] = json!((0..500)
        .map(|i| json!({"full":format!("croquete1/repo{i}")}))
        .collect::<Vec<_>>());
    assert!(!upload(&a, &data).await.0.is_success());
    assert_original(&a);
    data["repos"].as_array_mut().unwrap().pop();
    assert_eq!(upload(&a, &data).await.0, StatusCode::OK);
    let (status, file) = download(&a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(file["repos"].as_array().unwrap().len(), 500);
    batch(&a, "insert into rp(full) values('croquete1/extra')");
    assert_eq!(download(&a).await.0, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn legacy_host_inventory_is_bounded_and_new_machines_are_off() {
    let a = std::sync::Arc::new(crate::app::App::new(
        crate::db::Db::mem(),
        std::env::temp_dir(),
        47302,
        "test".into(),
    ));
    let mut data = fixture();
    data["hosts"] = json!((0..51)
        .map(|i| json!({"id":format!("host{i}"),"ssh":format!("h{i}"),"dk":1}))
        .collect::<Vec<_>>());
    assert!(!upload(&a, &data).await.0.is_success());
    assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
    data["hosts"].as_array_mut().unwrap().pop();
    assert_eq!(upload(&a, &data).await.0, StatusCode::OK);
    assert_eq!(a.db.n("select count(*) from hs where on_=0", pa![]), 50);
    assert_eq!(download(&a).await.0, StatusCode::OK);
}

#[tokio::test]
async fn local_execution_policy_survives_transfer_and_invalid_existing_rows_block_it() {
    let ((a, _), _) = two_installations();
    let local = json!({"adaptive_routing":false,"updates":false,"resource_profile":"manual","codex_hunt_reserve_percent":48});
    a.db.ks("set", &local);
    let mut backup = fixture();
    backup["set"] = json!({"adaptive_routing":true,"updates":true,"resource_profile":"performance","codex_hunt_reserve_percent":0,"hunters":3});
    batch(&a, "insert into rp(full,on_) values('other/paused',0);");
    assert!(!upload(&a, &backup).await.0.is_success());
    assert_eq!(a.db.kg("set"), local);
    assert_eq!(a.db.n("select count(*) from hs", pa![]), 0);
    batch(&a, "delete from rp where full='other/paused';");
    assert_eq!(upload(&a, &backup).await.0, StatusCode::OK);
    let mut expected = local;
    expected["hunters"] = json!(3);
    assert_eq!(a.db.kg("set"), expected);
    assert_eq!(download(&a).await.1["set"], json!({"hunters":3}));
}
