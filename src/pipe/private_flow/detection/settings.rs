//! Settings and removal via the repository handler against a private database.
use super::*;

fn mutation(a: &Ax, full: &str, operation: &str) -> Value {
    let generation = crate::repository::observe(&a.db.0.lock().unwrap(), full).unwrap();
    json!({"op":operation, "full":full, "generation":generation})
}

fn hold_rows(a: &Ax) -> Vec<(String, String, String)> {
    let c = a.db.0.lock().unwrap();
    let mut statement=c.prepare(
        "select k,v,token from kv join ci_hold_epochs using(k) where k glob 'cired:*' order by k"
    ).unwrap();
    statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[tokio::test]
async fn saving_a_repository_never_releases_ci_holds() {
    let (a, _guard, remote) = app();
    let full = "croquete1/r_test";
    a.db.0
        .lock()
        .unwrap()
        .execute_batch(
            "insert into rp(full,ci,on_) values('croquete1/r_test','cargo test',0);
         insert into repository_bindings(full,owner_id,repository_id,approved)
            values('croquete1/r_test',16768315,93,0);",
        )
        .unwrap();
    for key in [
        "cired:croquete1/r_test",
        "cired:croquete1/r_test@local",
        "cired:croquete1/rXtest@local",
        "cired:croquete1/r@local",
    ] {
        a.db.ks(key, &json!({"sha":"a".repeat(40)}));
    }
    let before = hold_rows(&a);
    assert_eq!(before.len(), 4);
    REMOTE_IO
        .scope(remote, async {
            for (field, val) in [("iss", json!(false)), ("ci", json!("cargo test --locked"))] {
                let mut query = mutation(&a, full, "set");
                query[field] = val;
                assert_eq!(post(&a, query).await.0, StatusCode::OK);
                assert_eq!(hold_rows(&a), before);
                assert!(history().is_empty());
            }
        })
        .await;
}

#[tokio::test]
async fn paused_unregistered_entries_from_an_old_backup_can_only_be_removed_locally() {
    let (a, _guard, remote) = app();
    run(&a, "insert into rp(full,on_) values('other/legacy',0)");
    REMOTE_IO
        .scope(remote, async {
            let full = "other/legacy";
            let mut body = mutation(&a, full, "set");
            body["on_"] = json!(true);
            assert_eq!(post(&a, body).await.0, StatusCode::CONFLICT);
            let mut read = mutation(&a, full, "detect");
            read["access"] = json!("read_once");
            assert_eq!(post(&a, read).await.0, StatusCode::FORBIDDEN);
            assert_eq!(post(&a, mutation(&a, full, "del")).await.0, StatusCode::OK);
            assert_eq!(
                a.db.n("select count(*) from rp where full='other/legacy'", pa![]),
                0
            );
            assert!(crate::repository::Grant::read(&a.db, REPO, None).is_ok());
            assert_eq!(record(|r| r.auth_requests), 0);
            assert!(history().is_empty());
        })
        .await;
}

#[tokio::test]
async fn dashboard_rechecks_the_current_session_before_activation() {
    let (a, _guard, remote) = app();
    run(&a, "update rp set on_=0,ci='',setup=''");
    REMOTE_IO
        .scope(remote, async {
            let mut change = mutation(&a, REPO, "set");
            change["on_"] = json!(true);
            change["ci"] = json!("cargo test");
            record(|r| r.logout = Some(a.clone()));
            let status = post(&a, change.clone()).await.0;
            assert_eq!(history(), ["user", "repos/croquete1/r"]);
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_paused(&a);
            record(|r| r.logout = None);
            assert_eq!(post(&a, change).await.0, StatusCode::OK);
            assert!(crate::repository::Grant::read(&a.db, REPO, None).is_ok());
        })
        .await;
}

#[tokio::test]
async fn vpn_dashboard_rechecks_the_tunnel_during_detection() {
    let (a, _guard, remote) = app();
    Record::project(&mut remote.borrow_mut(), NODE_FILES);
    let audience = crate::session::Audience::Vpn {
        instance: a.coordinator.as_ref().unwrap().instance().into(),
        listener: "10.10.0.1:8443".parse().unwrap(),
        peer: "10.10.0.2".parse().unwrap(),
    };
    REMOTE_IO
        .scope(remote, async {
            for lost in [true, false] {
                let (sender, receiver) = tokio::sync::watch::channel(true);
                record(|r| r.disconnect = lost.then(|| sender.clone()));
                let (status, response) = crate::web::repository_dashboard_for_test(
                    &a,
                    request(&a),
                    audience.clone(),
                    Some(receiver),
                )
                .await;
                let calls = history();
                if lost {
                    assert!(calls.last().is_some_and(|p| p.contains("/git/trees/")));
                    assert!(blob_reads(&calls).is_empty());
                    assert_eq!(status, StatusCode::FORBIDDEN);
                } else {
                    assert_eq!(status, StatusCode::OK);
                    assert_eq!(blob_reads(&calls).len(), 1);
                    assert_eq!(response["ci"], "npm test");
                }
            }
            assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
        })
        .await;
}

#[tokio::test]
async fn settings_require_complete_values_before_remote_access_and_exact_database_readback() {
    let (a, _guard, remote) = app();
    REMOTE_IO.scope(remote,async {
        for (key,value) in [
            ("on_",json!("1")),("ci",json!("x".repeat(4001))),("setup",json!("a\0b")),
            ("rules",json!(false)),("mode",json!("invalid")),("lang",json!("pt")),
            ("iss",json!(2)),("maxo",json!(0.5)),("maxd",json!(-1)),("bud",json!(100_001)),
            ("auto_merge",Value::Null),("not_a_setting",json!(true))
        ]{
            let mut query=mutation(&a,REPO,"set");
            query["on_"]=json!(true);
            query[key]=value;
            assert_eq!(post(&a,query).await.0,StatusCode::BAD_REQUEST,"{key}");
        }
        assert_eq!(record(|r|r.auth_requests),0);
        assert!(history().is_empty());
        run(&a,"update rp set on_=0,ci='',setup='',trust='trusted'");
        let mut query=mutation(&a,REPO,"set");
        query["ci"]=json!("cargo test");
        query["setup"]=json!("cargo fetch");
        for trigger in [
            "create trigger corrupt before update of setup on rp begin select raise(ignore); end",
            "create trigger corrupt after update of setup on rp begin update rp set ci='unexpected'; end",
            "create trigger corrupt after update of setup on rp begin update rp set trust='untrusted'; end",
            "create trigger corrupt after update of setup on rp begin update repository_bindings set repository_id=99; end",
            "create trigger corrupt after update of merge_activation on rp begin update rp set merge_activation=old.merge_activation; end",
        ]{
            run(&a,trigger);
            assert_eq!(post(&a,query.clone()).await.0,StatusCode::CONFLICT);
            assert_paused(&a);
            assert_eq!(mutation(&a,REPO,"set")["generation"],query["generation"]);
            assert_eq!(a.db.n("select count(*) from rp where trust='trusted'",pa![]),1);
            run(&a,"drop trigger corrupt");
        }
        assert_eq!(post(&a,query).await.0,StatusCode::OK);
        assert_eq!(a.db.n("select count(*) from rp where ci='cargo test' and setup='cargo fetch' and on_=0",pa![]),1);
        assert_eq!(record(|r|r.auth_requests),0);
    }).await;
}

#[tokio::test]
async fn removal_requires_the_exact_pinned_identity_and_all_pending_job_cancellations() {
    let (a, _guard, remote) = app();
    run(
        &a,
        "insert into jobs(repo,st) values('croquete1/r','ready'),('croquete1/r','park')",
    );
    REMOTE_IO.scope(remote,async {
        let query=mutation(&a,REPO,"del");
        for trigger in [
            "create trigger corrupt before delete on rp begin select raise(ignore); end",
            "create trigger corrupt after delete on rp begin delete from repository_bindings; end",
            "create trigger corrupt before update of st on jobs when old.st='park' begin select raise(ignore); end",
            "create trigger corrupt after update of st on jobs when old.st='ready' begin update jobs set why='wrong' where id=new.id; end"
        ]{
            run(&a,trigger);
            assert_eq!(post(&a,query.clone()).await.0,StatusCode::CONFLICT);
            assert_eq!(mutation(&a,REPO,"del"),query);
            assert!(crate::repository::Grant::read(&a.db,REPO,None).is_ok());
            assert_eq!(a.db.n("select count(*) from jobs where st in ('ready','park')",pa![]),2);
            run(&a,"drop trigger corrupt");
        }
        assert_eq!(post(&a,query).await.0,StatusCode::OK);
        assert_eq!(a.db.n("select count(*) from rp",pa![]),0);
        assert_eq!(a.db.n("select count(*) from repository_bindings where repository_id=42 and approved=0",pa![]),1);
        assert_eq!(a.db.n("select count(*) from jobs where st='drop' and why='repository removed'",pa![]),2);
        assert!(history().is_empty());
        assert_eq!(record(|r|r.auth_requests),0);
    }).await;
}

fn run(a: &Ax, sql: &str) {
    a.db.0.lock().unwrap().execute_batch(sql).unwrap();
}

#[tokio::test]
async fn saving_active_settings_requires_exact_identity_even_without_a_toggle() {
    let (a, _guard, remote) = app();
    let mut repo = remote.borrow().repository();
    repo["id"] = json!(95);
    REMOTE_IO.scope(remote,async {
        let mut body=mutation(&a,REPO,"set");
        body["setup"]=json!("cargo fetch --locked");
        record(|r| r.objects.insert(format!("repos/{REPO}"),repo));
        assert_eq!(post(&a,body.clone()).await.0,StatusCode::FORBIDDEN);
        assert_eq!(history(),["user","repos/croquete1/r"]);
        assert_eq!(a.db.n("select count(*) from rp where setup='cargo fetch --locked'",pa![]),0);
        record(|r| r.objects.clear());
        let (status,result)=post(&a,body.clone()).await;
        assert_eq!(status,StatusCode::OK);
        let mut fresh=mutation(&a,REPO,"set");
        assert_ne!(body["generation"],fresh["generation"]);
        assert_eq!(result,json!({"saved":true,"generation":fresh["generation"]}));
        assert_eq!(history(),["user","repos/croquete1/r"]);
        assert_eq!(a.db.n("select count(*) from rp where setup='cargo fetch --locked' and on_=1",pa![]),1);
        assert_eq!(post(&a,body).await.0,StatusCode::CONFLICT);
        assert!(history().is_empty());
        assert_eq!(record(|r|r.auth_requests),2);
        // Pausing is local even if GitHub is unavailable.
        crate::actions::pause(&a.db,crate::db::now()+60_000).unwrap();
        fresh["on_"]=json!(false);
        assert_eq!(post(&a,fresh).await.0,StatusCode::OK);
        assert_eq!(a.db.n("select count(*) from repository_bindings where approved=0 and repository_id=42",pa![]),1);
        assert!(crate::repository::Grant::read(&a.db,REPO,None).is_err());
        assert_eq!(record(|r|r.auth_requests),2);
        assert!(history().is_empty());
    }).await;
}

#[tokio::test]
async fn activation_of_a_legacy_registration_is_metadata_only_until_confirmed_again() {
    let (a, _guard, remote) = app();
    run(
        &a,
        "update rp set on_=0,ci='',setup=''; delete from repository_bindings",
    );
    REMOTE_IO
        .scope(remote, async {
            let mut body = mutation(&a, REPO, "set");
            body["ci"] = json!("cargo test --locked");
            body["on_"] = json!(true);
            let (status, identity) = post(&a, body.clone()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(identity["identity_only"], true);
            assert_eq!(history(), ["user", "repos/croquete1/r"]);
            assert_eq!(post(&a, body.clone()).await.0, StatusCode::CONFLICT);
            assert!(history().is_empty());
            assert_paused(&a);
            body["generation"] = identity["generation"].clone();
            let (status, result) = post(&a, body).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(result["saved"], true);
            assert_eq!(history(), ["user", "repos/croquete1/r"]);
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            assert_eq!(grant.repository_id, 42);
            assert_eq!(
                a.db.n(
                    "select count(*) from rp where on_=1 and ci='cargo test --locked'",
                    pa![]
                ),
                1
            );
        })
        .await;
}

#[tokio::test]
async fn saving_and_removing_a_recreated_registration_requires_a_fresh_form() {
    let (a, _guard, remote) = app();
    let mut change = mutation(&a, REPO, "set");
    change["setup"] = json!("obsolete");
    let remove = mutation(&a, REPO, "del");
    a.db.0
        .lock()
        .unwrap()
        .execute_batch(
            "delete from rp;
         insert into rp(full,setup,on_) values('croquete1/r','current',0)",
        )
        .unwrap();
    REMOTE_IO
        .scope(remote, async {
            for body in [change, remove] {
                assert_eq!(post(&a, body).await.0, StatusCode::CONFLICT);
                assert_eq!(
                    a.db.n(
                        "select count(*) from rp where setup='current' and on_=0",
                        pa![]
                    ),
                    1
                );
                assert!(history().is_empty());
                assert_eq!(record(|r| r.auth_requests), 0);
            }
        })
        .await;
}
