use super::*;
use crate::{coordination::tests::two_installations, db::now, pa, sh::private};
use axum::{
    body::{to_bytes, Body},
    extract::State,
    http::{Request, StatusCode},
};

fn proposal() -> (Ax, Job) {
    let ((mut app, _), _) = two_installations();
    private::tests::configure(&mut app, "docker", None);
    let db = &app.db;
    db.run("update rp set ci='cargo test',mode='ask'", pa![]);
    let grant = Grant::read(db, "croquete1/r", None).unwrap();
    let id = db.jnew(
        &grant.full,
        1,
        "fix",
        "First",
        "",
        "gate",
        "",
        json!({"h":"docker"}),
        None,
        0.0,
    );
    let job = db.try_jg(id).unwrap().unwrap();
    let scope = private::reserve(&app, &job, &grant).unwrap();
    let base = "a".repeat(40);
    let head = "b".repeat(40);
    let tree = "c".repeat(40);
    let diff = "diff --git a/a b/a\n+candidate\n";
    let at = now();
    let input = Input {
        base: base.clone(),
        head: head.clone(),
        tree: tree.clone(),
        diff: diff.into(),
        messages: format!("{head}\ncommit message\n"),
    };
    let next = json!({
        "private_source":{"base":{"branch":"main","sha":base},"topic":null},
        "private_grant":grant.evidence(),"private_worker":scope,"h":"docker",
        "mn":"main","br":crate::pipe::bslug(&job),"base":base,
        "ci_tree":tree,"ci_verified_at":at,"ci_evidence":{"candidate":head,"command":"cargo test","exit":0},
        "proof":{"fix_commit":head,"b_exit":0},
        "author":"cc:sonnet","last_review":{"t":at,"model":"codex:","verdict":{"ok":true},"input":input.receipt()},
        "pt":"Fix issue","pb":"Explain the change","df":diff,"pbase":base,"private_preview":"1".repeat(32)
    });
    db.jset(id, &[("d", next)]);
    let j = db.try_jg(id).unwrap().unwrap();
    private::verify_job(&app, &j).unwrap();
    crate::pipe::publish_approval(&app, &j, &j.d, "waiting").unwrap();
    db.run(
        "insert into ses(id,exp) values('owner-test',?)",
        pa![now() + 60_000],
    );
    (app.clone(), db.try_jg(id).unwrap().unwrap())
}

pub(in crate::pipe) async fn send(
    a: &Ax,
    path: &str,
    payload: Option<Value>,
    signed_in: bool,
) -> (StatusCode, Value) {
    let mut req = if payload.is_some() {
        Request::post(path)
    } else {
        Request::get(path)
    }
    .header("host", "127.0.0.1:1")
    .header("origin", "http://127.0.0.1:1")
    .header("content-type", "application/json")
    .header("x-ao", "1");
    if signed_in {
        req = req.header("cookie", "ao=owner-test");
    }
    let req = req
        .body(payload.map_or_else(Body::empty, |v| Body::from(v.to_string())))
        .unwrap();
    let reply = crate::web::h(State(a.clone()), req).await;
    let status = reply.status();
    let bytes = to_bytes(reply.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn private_approval_requires_live_preview_and_atomic_readback() {
    let (a, j) = proposal();
    let id = j.id;
    let path = format!("/api/job?id={id}");
    let (code, view) = send(&a, &path, None, true).await;
    assert_eq!(code, StatusCode::OK);
    let revision = view["revision"].clone();
    assert!(hex_field(&revision, 64));
    let payload = json!({"a":"approve","id":id,"revision":revision,"pt":"Owner's title","pb":"Owner's description"});
    let approve = |data| send(&a, "/api/act", Some(data), true);
    assert_eq!(
        send(&a, "/api/act", Some(payload.clone()), false).await.0,
        StatusCode::UNAUTHORIZED
    );
    for data in [
        json!({"a":"approve","id":id}),
        json!({"a":"approve","id":id,"revision":1}),
        json!({"a":"approve","id":id,"revision":"a".repeat(64)}),
        json!({"a":"approve","id":id,"revision":revision,"pt":"first\nsecond"}),
        json!({"a":"approve","id":id,"revision":revision,"pb":true}),
    ] {
        assert_eq!(approve(data).await.0, StatusCode::CONFLICT);
        assert_eq!(a.db.try_jg(id).unwrap().unwrap().d, j.d);
    }
    let mut newer = j.d.clone();
    newer["private_preview"] = json!("2".repeat(32));
    a.db.jset(id, &[("d", newer.clone())]);
    assert_eq!(approve(payload.clone()).await.0, StatusCode::CONFLICT);
    assert_eq!(a.db.try_jg(id).unwrap().unwrap().d, newer);
    let (_, view) = send(&a, &path, None, true).await;
    let mut fresh = payload.clone();
    fresh["revision"] = view["revision"].clone();
    assert_ne!(fresh, payload);
    for fault in [
        "update rp set ci='replacement'",
        "update jobs set title='replacement' where id=new.id",
        "update jobs set d=json_remove(new.d,'$.private_approval') where id=new.id",
        "insert into kv(k,v) values('kill:'||new.id,'true')",
    ] {
        a.db.0.lock().unwrap().execute_batch(&format!(
            "create trigger approval_fault after update of st on jobs when new.st='submit' begin {fault}; end;"
        )).unwrap();
        assert_eq!(
            approve(fresh.clone()).await.0,
            StatusCode::CONFLICT,
            "{fault}"
        );
        let after = a.db.try_jg(id).unwrap().unwrap();
        assert_eq!(after.st, "approve");
        assert_eq!(after.d, newer);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger approval_fault")
            .unwrap();
    }
    assert_eq!(approve(fresh.clone()).await.0, StatusCode::OK);
    let approved = a.db.try_jg(id).unwrap().unwrap();
    assert_eq!(approved.st, "submit");
    assert_eq!(approved.d["pt"], "Owner's title");
    assert_eq!(approved.d["pb"], "Owner's description");
    assert!(confirmed(&approved));
    assert_eq!(approve(fresh).await.0, StatusCode::CONFLICT);
    let (head, tree) = ("b".repeat(40), "c".repeat(40));
    candidate(&a, &approved, &head, &tree).unwrap();
    assert!(candidate(&a, &approved, &tree, &tree).is_err());
    assert!(candidate(&a, &approved, &head, &head).is_err());
    let mut altered = approved.clone();
    altered.d["private_approval"]["revision"] = json!("f".repeat(64));
    assert!(!confirmed(&altered));
    assert!(candidate(&a, &altered, &head, &tree).is_err());
    altered.d["private_approval"] = approved.d["private_approval"].clone();
    altered.d["private_approval"]["extra"] = json!(false);
    assert!(!confirmed(&altered));
    for name in [
        "pt",
        "pb",
        "df",
        "pbase",
        "private_preview",
        "private_source",
        "private_worker",
        "ci_tree",
        "last_review",
        "private_approval",
    ] {
        let mut changed = approved.clone();
        changed.d[name] = json!("changed");
        assert!(candidate(&a, &changed, &head, &tree).is_err(), "{name}");
    }
    let mut rewritten = approved.clone();
    rewritten.d["sq"] = json!(true);
    assert!(candidate(&a, &rewritten, &head, &tree).is_err());
    rewritten.d["private_rewritten_head"] = json!("d".repeat(40));
    candidate(&a, &rewritten, &"d".repeat(40), &tree).unwrap();
    assert!(candidate(&a, &rewritten, &head, &tree).is_err());
    a.db.run("update rp set on_=0", pa![]);
    assert!(candidate(&a, &approved, &head, &tree).is_err());
}

#[test]
fn private_approval_rejects_missing_or_inconsistent_evidence() {
    let (a, j) = proposal();
    let c = a.db.0.lock().unwrap();
    assert!(allowed(&c, &j, &j.d).unwrap());
    for (field, invalid) in [
        ("ci_verified_at", json!(0)),
        ("private_grant", json!({})),
        ("private_worker", Value::Null),
        ("private_source", json!({})),
        (
            "private_source",
            json!({"base":{"branch":"main","sha":"d".repeat(40)},"topic":null}),
        ),
        ("mn", json!("moving")),
        ("br", json!("not-the-job-branch")),
        ("author", json!("codex:gpt-6")),
        ("private_preview", json!("missing")),
        ("df", json!("different")),
        ("br", json!("")),
    ] {
        let mut data = j.d.clone();
        data[field] = invalid;
        assert!(!allowed(&c, &j, &data).unwrap(), "{field}");
    }
    for field in ["head", "base", "tree", "diff_sha256", "messages_sha256"] {
        let mut data = j.d.clone();
        data["last_review"]["input"][field] = json!("missing");
        assert!(!allowed(&c, &j, &data).unwrap(), "{field}");
    }
}
