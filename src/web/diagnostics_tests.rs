use super::t::reports_enabled;
use super::*;

fn app_with_job() -> (Ax, i64) {
    let a = reports_enabled();
    let id = a.db.jnew(
        "o/r",
        42,
        "fix",
        "fixture",
        "",
        "approve",
        "",
        json!({"api":1, "df":"fixture-private", "acceptance_proof":{"ok":true}}),
        None,
        0.0,
    );
    assert!(id > 0);
    (a, id)
}

fn alter(a: &Ax, sql: &str) {
    a.db.0.lock().unwrap().execute_batch(sql).unwrap();
}

async fn get(a: &Ax, path: &str, query: &str) -> (StatusCode, Value) {
    let response = api(a, &Method::GET, path, query, Value::Null).await;
    body(response).await
}

async fn body(response: Response<Body>) -> (StatusCode, Value) {
    let status = response.status();
    let data = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value: Value = serde_json::from_slice(&data).unwrap();
    if status == StatusCode::SERVICE_UNAVAILABLE {
        assert_eq!(value.as_object().unwrap().len(), 1);
        let message = value["error"].as_str().unwrap();
        assert!(!message.is_empty());
        for private in [
            "sqlite",
            "no such",
            "fixture-private",
            "offline_",
            "select ",
        ] {
            assert!(!message.to_ascii_lowercase().contains(private));
        }
    }
    (status, value)
}

async fn check_interruption(a: &Ax, path: &str, query: &str, remove: &str, restore: &str) {
    let before = get(a, path, query).await;
    assert_eq!(before.0, StatusCode::OK, "{path}");
    alter(a, remove);
    let writes = || a.db.0.lock().unwrap().total_changes();
    let changes = writes();
    let result = get(a, path, query).await;
    assert_eq!(writes(), changes, "{path}");
    alter(a, restore);
    assert_eq!(get(a, path, query).await, before, "{path}");
    assert_eq!(
        result.0,
        StatusCode::SERVICE_UNAVAILABLE,
        "{path} after {remove}"
    );
}

#[tokio::test]
async fn job_details_need_each_ancillary_read_even_when_empty() {
    let (a, id) = app_with_job();
    let q = format!("id={id}");
    let (code, job) = get(&a, "/api/job", &q).await;
    assert_eq!(code, StatusCode::OK);
    assert!(job["schedule"].is_null());
    assert_eq!(job["dependencies"], json!([]));
    assert_eq!(job["ev"], json!([]));
    assert_eq!(job["cost"]["n"], 0);
    assert_eq!(get(&a, "/api/job", "id=999").await.0, StatusCode::NOT_FOUND);
    for (remove, restore) in [
        (
            "alter table job_schedule rename to offline_schedule",
            "alter table offline_schedule rename to job_schedule",
        ),
        (
            "alter table job_dependencies rename to offline_dependencies",
            "alter table offline_dependencies rename to job_dependencies",
        ),
        (
            "alter table prs rename to offline_prs",
            "alter table offline_prs rename to prs",
        ),
        (
            "alter table cost rename to offline_cost",
            "alter table offline_cost rename to cost",
        ),
        (
            "alter table ev rename to offline_ev",
            "alter table offline_ev rename to ev",
        ),
    ] {
        check_interruption(&a, "/api/job", &q, remove, restore).await;
    }
}

#[tokio::test]
async fn job_details_reject_a_partial_event_list_and_ambiguous_identifier() {
    let (a, id) = app_with_job();
    let q = format!("id={id}");
    assert_ne!(
        get(&a, "/api/job", &format!("{q}&{q}")).await.0,
        StatusCode::OK
    );
    {
        let c = a.db.0.lock().unwrap();
        c.execute("insert into ev(t,w,m,j) values(1,'fixer',cast(x'80' as text),?),(2,'fixer','latest',?)", [id, id]).unwrap();
        c.execute(
            "insert into job_schedule(job,manual_priority) values(?,3)",
            [id],
        )
        .unwrap();
    }
    assert_eq!(
        get(&a, "/api/job", &q).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    alter(&a, "update ev set m='older' where t=1");
    let (code, job) = get(&a, "/api/job", &q).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(job["schedule"]["manual_priority"], 3);
    assert_eq!(job["ev"][0]["m"], "latest");
    assert_eq!(job["ev"][1]["m"], "older");
}

#[tokio::test]
async fn failure_diagnostics_require_jobs_and_hunter_inventory() {
    let (a, _) = app_with_job();
    assert_eq!(
        get(&a, "/api/failures", "").await.1,
        json!({"jobs":[], "blocked":[]})
    );
    for (remove, restore) in [
        (
            "alter table rp rename to offline_rp",
            "alter table offline_rp rename to rp",
        ),
        (
            "alter table jobs rename to offline_jobs",
            "alter table offline_jobs rename to jobs",
        ),
        (
            "alter table kv rename to offline_kv",
            "alter table offline_kv rename to kv",
        ),
    ] {
        alter(&a, "update rp set hunt=1");
        check_interruption(&a, "/api/failures", "", remove, restore).await;
    }
    alter(&a, "update jobs set st='drop',why='failure',d='{'");
    assert_eq!(
        get(&a, "/api/failures", "").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    alter(&a, "update jobs set d='{}'");
    assert_eq!(
        get(&a, "/api/failures", "").await.1["jobs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn report_detail_distinguishes_absence_from_unreadable_evidence() {
    let (a, id) = app_with_job();
    let q = format!("id={id}");
    assert_eq!(
        get(&a, "/api/report", "id=999").await.0,
        StatusCode::NOT_FOUND
    );
    for (remove, restore) in [
        (
            "alter table jobs rename to offline_jobs",
            "alter table offline_jobs rename to jobs",
        ),
        (
            "alter table kv rename to offline_kv",
            "alter table offline_kv rename to kv",
        ),
    ] {
        check_interruption(&a, "/api/report", &q, remove, restore).await;
    }
    assert_ne!(
        get(&a, "/api/report", &format!("{q}&id=999")).await.0,
        StatusCode::OK
    );
    for kind in ["lesson", "routing"] {
        let key = format!("{kind}:{id}:1");
        a.db.try_ks(&key, &json!({"model":"fixture"})).unwrap();
        let correct = get(&a, "/api/report", &q).await;
        assert_eq!(correct.0, StatusCode::OK);
        assert_eq!(correct.1["diff"], "fixture-private");
        for raw in ["{", r#"{"model":"a","model":"b"}"#] {
            a.db.0
                .lock()
                .unwrap()
                .execute("update kv set v=? where k=?", [raw, &key])
                .unwrap();
            assert_eq!(
                get(&a, "/api/report", &q).await.0,
                StatusCode::SERVICE_UNAVAILABLE
            );
        }
        a.db.try_ks(&key, &json!({"model":"fixture"})).unwrap();
        assert_eq!(get(&a, "/api/report", &q).await, correct);
    }
    alter(&a, r#"update jobs set d='{"api":true,"api":false}'"#);
    assert_eq!(
        get(&a, "/api/report", &q).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    alter(&a, "update jobs set d='{}'");
    assert_eq!(get(&a, "/api/report", &q).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn steward_distinguishes_no_projects_from_incomplete_recovery_data() {
    let (a, _) = app_with_job();
    a.db.try_ks("steward:o/r", &json!({"prs":[{"number":42}]}))
        .unwrap();
    for (remove, restore) in [
        (
            "alter table rp rename to offline_rp",
            "alter table offline_rp rename to rp",
        ),
        (
            "alter table jobs rename to offline_jobs",
            "alter table offline_jobs rename to jobs",
        ),
        (
            "alter table kv rename to offline_kv",
            "alter table offline_kv rename to kv",
        ),
        (
            "alter table rp rename column auto_recover_drops to offline_flag",
            "alter table rp rename column offline_flag to auto_recover_drops",
        ),
    ] {
        check_interruption(&a, "/api/steward", "", remove, restore).await;
    }
    for key in [
        "steward:o/r",
        "steward:merge_error:o/r",
        "steward:update:o/r#42",
        "steward:update_blocked:o/r#42",
    ] {
        let prior = a.db.try_kg_strict(key).unwrap();
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "insert or replace into kv(k,v) values(?,?)",
                [key, r#"{"value":1,"value":2}"#],
            )
            .unwrap();
        assert_eq!(
            get(&a, "/api/steward", "").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        if let Some(value) = prior {
            a.db.try_ks(key, &value).unwrap();
        } else {
            a.db.kd(key);
        }
    }
    alter(&a, "update rp set on_=0");
    assert_eq!(
        get(&a, "/api/steward", "").await,
        (StatusCode::OK, json!({"repos":[]}))
    );
}

#[tokio::test]
async fn steward_keeps_legacy_data_but_rejects_malformed_previews_and_counters() {
    let (a, _) = app_with_job();
    let key = "steward:o/r";
    a.db.try_ks(key, &json!({"prs":[{"state":"draft"}]}))
        .unwrap();
    let (status, data) = get(&a, "/api/steward", "").await;
    assert_eq!(status, StatusCode::OK);
    let pr = &data["repos"][0]["report"]["prs"][0];
    assert_eq!(pr["state"], "draft");
    assert!(pr["recheck"].is_null() && pr["branch_update"].is_null());
    assert_eq!(try_pr_steward_state(&a).unwrap()["total"], 1);
    for value in [
        json!({"prs":["invalid"]}),
        json!({"prs":true}),
        json!({"summary":"invalid"}),
        json!({"summary":{"total":-1}}),
        json!({"summary":{"total":"2"}}),
        json!({"summary":{"total":1,"blocked":2}}),
        json!({"summary":{"total":0},"prs":[{}]}),
        json!({"summary":{"total":2,"draft":-1}}),
        json!({"summary":{"total":2,"states":[]}}),
        json!({"summary":{"total":1,"states":{"draft":2}}}),
    ] {
        a.db.try_ks(key, &value).unwrap();
        assert_eq!(
            get(&a, "/api/steward", "").await.0,
            StatusCode::SERVICE_UNAVAILABLE,
            "{value}"
        );
        assert!(try_pr_steward_state(&a).is_err(), "{value}");
    }
    a.db.try_ks(key, &json!({"summary":{"total":1}})).unwrap();
    for legacy_error in [json!("failed"), json!({"error":"failed"})] {
        a.db.try_ks("steward:error:o/r", &legacy_error).unwrap();
        assert!(try_pr_steward_state(&a).is_ok());
        assert_eq!(get(&a, "/api/steward", "").await.0, StatusCode::OK);
    }
    a.db.try_ks("steward:error:o/r", &json!(["invalid"]))
        .unwrap();
    assert!(try_pr_steward_state(&a).is_err());
    assert_eq!(
        get(&a, "/api/steward", "").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn steward_compares_only_full_nonzero_object_ids() {
    let (a, _) = app_with_job();
    let id = a.db.jnew(
        "o/r",
        0,
        "mergecheck",
        "fixture",
        "",
        "done",
        "",
        json!({}),
        Some(42),
        0.0,
    );
    assert!(id > 0);
    let at = now();
    for (head, base, expected) in [
        (Value::Null, Value::Null, false),
        (json!("a"), json!("b"), false),
        (json!("0".repeat(40)), json!("0".repeat(40)), false),
        (json!("a".repeat(40)), json!("b".repeat(40)), true),
    ] {
        let data = json!({"expected_head":head,"expected_base":base});
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update jobs set d=?1,t1=?2 where id=?3",
                rusqlite::params![data.to_string(), at, id],
            )
            .unwrap();
        a.db.try_ks(
            "steward:o/r",
            &json!({"prs":[{"number":42,"head_sha":head,"base_sha":base}]}),
        )
        .unwrap();
        a.db.try_ks(
            "steward:update:o/r#42",
            &json!({"status":"observed","observed_head":head,"at":at}),
        )
        .unwrap();
        let (status, result) = get(&a, "/api/steward", "").await;
        assert_eq!(status, StatusCode::OK);
        let pr = &result["repos"][0]["report"]["prs"][0];
        let recheck = &pr["recheck"];
        assert_eq!(recheck["id"], id);
        assert_eq!(recheck["matches_head"], expected);
        assert_eq!(recheck["matches_base"], expected);
        assert_eq!(pr["branch_update"].is_object(), expected);
    }
}

#[test]
fn steward_rejects_aggregate_overflow_and_recovers() {
    let (a, _) = app_with_job();
    alter(&a, "insert into rp(full,on_) values('o/s',1)");
    a.db.try_ks("steward:o/r", &json!({"summary":{"total":i64::MAX}}))
        .unwrap();
    a.db.try_ks("steward:o/s", &json!({"summary":{"total":1}}))
        .unwrap();
    assert!(try_pr_steward_state(&a).is_err());
    a.db.try_ks("steward:o/r", &json!({"summary":{"total":2}}))
        .unwrap();
    assert_eq!(try_pr_steward_state(&a).unwrap()["total"], 3);
}

#[tokio::test]
async fn failures_expose_only_stage_and_code_from_well_formed_metadata() {
    let (a, _) = app_with_job();
    alter(&a, "update jobs set st='drop',why='failure'");
    let set = |raw: &str| {
        a.db.0
            .lock()
            .unwrap()
            .execute("update jobs set d=?", [raw])
            .unwrap();
    };
    for data in [
        r#"{"failure":{"stage":1}}"#,
        r#"{"failure":{"stage":"test","stage":"build"}}"#,
        r#"{"failure":{"exit_code":"1"}}"#,
        r#"{"failure":"fixture-private"}"#,
    ] {
        set(data);
        assert_eq!(
            get(&a, "/api/failures", "").await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
    set(
        r#"{"failure":{"stage":"test","exit_code":1,"output":"fixture-private"},"df":"fixture-private"}"#,
    );
    let (status, data) = get(&a, "/api/failures", "").await;
    assert_eq!(status, StatusCode::OK);
    let entry = &data["jobs"][0];
    assert_eq!(entry["stage"], "test");
    assert_eq!(entry["exit_code"], 1);
    assert!(entry.get("metadata").is_none());
    assert!(!data.to_string().contains("fixture-private"));
}

#[tokio::test]
async fn public_summary_limits_and_authentication_survive_strict_reads() {
    let (a, first) = app_with_job();
    for path in ["/v1/report", "/v1/reports", "/v1/repos"] {
        let response = v1(
            &a,
            &Method::GET,
            path,
            "id=1",
            &HeaderMap::new(),
            Body::empty(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let mut last = first;
    for n in 1..52 {
        last = a.db.jnew(
            "o/r",
            42 + n,
            "fix",
            "fixture",
            "",
            "approve",
            "",
            json!({"api":true}),
            None,
            0.0,
        );
    }
    assert_eq!(last - first, 51);
    for n in 0..68 {
        a.db.try_ks(
            &format!("routing:{last}:{n:03}"),
            &json!({"model":format!("m{}",n/2)}),
        )
        .unwrap();
    }
    let before = diagnostics::public_reports(&a).unwrap();
    assert_eq!(before.as_array().unwrap().len(), 50);
    assert_eq!(before[0]["id"], last);
    assert_eq!(before[49]["id"], first + 2);
    let models = before[0]["routing_models"].as_array().unwrap();
    assert_eq!(models.len(), 32);
    for (i, model) in models.iter().enumerate() {
        assert!(!models[..i].contains(model));
    }
    assert_eq!(
        diagnostics::public_report(&a, last).unwrap().unwrap(),
        before[0]
    );
    let update = |data: &str| {
        a.db.0
            .lock()
            .unwrap()
            .execute(
                "update jobs set d=?1 where id=?2",
                rusqlite::params![data, last],
            )
            .unwrap();
    };
    for raw in [r#"{"api":0}"#, r#"{"api":false}"#] {
        update(raw);
        assert!(diagnostics::public_report(&a, last).unwrap().is_none());
        let still_full = diagnostics::public_reports(&a).unwrap();
        assert_eq!(still_full.as_array().unwrap().len(), 50);
        assert_eq!(still_full[0]["id"], last - 1);
    }
    for raw in [
        r#"{"api":1,"api":0}"#,
        r#"{"api":0,"api":1}"#,
        r#"{"api":1.0}"#,
        r#"{"api":1,"acceptance_proof":{"ok":2}}"#,
    ] {
        update(raw);
        assert!(diagnostics::public_reports(&a).is_err(), "{raw}");
        assert!(diagnostics::public_report(&a, last).is_err(), "{raw}");
    }
    update(r#"{"api":true}"#);
    assert_eq!(diagnostics::public_reports(&a).unwrap(), before);
}

#[tokio::test]
async fn public_summaries_refuse_partial_results_and_never_serve_private_fields() {
    let (a, id) = app_with_job();
    let query = format!("id={id}");
    let token = "test_fixture_only_diagnostics";
    a.db.try_ks("api", &json!({"h":th(token),"t0":1})).unwrap();
    a.db.try_ks(
        &format!("routing:{id}:1"),
        &json!({"model":"fixture","evidence":"fixture-private"}),
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    for path in ["/v1/report", "/v1/reports", "/v1/repos"] {
        let q = if path == "/v1/report" {
            query.as_str()
        } else {
            ""
        };
        let request = || v1(&a, &Method::GET, path, q, &headers, Body::empty());
        let before = body(request().await).await;
        assert_eq!(before.0, StatusCode::OK);
        assert!(!before.1.to_string().contains("fixture-private"));
        let (remove, restore) = if path == "/v1/repos" {
            assert_eq!(before.1, json!(["o/r"]));
            (
                "alter table rp rename to offline_rp",
                "alter table offline_rp rename to rp",
            )
        } else {
            let item = if path == "/v1/report" {
                &before.1
            } else {
                &before.1[0]
            };
            assert_eq!(item["routing_models"], json!(["fixture"]));
            assert_eq!(item["acceptance_ok"], 1);
            (
                "alter table jobs rename to offline_jobs",
                "alter table offline_jobs rename to jobs",
            )
        };
        alter(&a, remove);
        let result = body(request().await).await;
        alter(&a, restore);
        assert_eq!(body(request().await).await, before);
        assert_eq!(result.0, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        if path != "/v1/repos" {
            alter(&a, "update kv set v='{' where k like 'routing:%'");
            assert_eq!(
                body(request().await).await.0,
                StatusCode::SERVICE_UNAVAILABLE
            );
            a.db.try_ks(&format!("routing:{id}:1"), &json!({"model":"fixture"}))
                .unwrap();
        }
    }
}
