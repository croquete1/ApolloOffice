use super::*;
use crate::repository::Grant;

const REPOSITORY: &str = "repos/croquete1/r";
const ISSUE: &str = "repos/croquete1/r/issues/3";
const COMMENTS: &str = "repos/croquete1/r/issues/3/comments?per_page=100";

fn job_grant(a: &Ax) -> (Job, Grant) {
    let job = fixture_issue(a);
    let grant = Grant::read(&a.db, REPO, Some(job.id)).unwrap();
    (job, grant)
}

fn change(a: &Ax, after: &'static str, sql: &'static str) {
    record(|r| r.change = Some((after, a.clone(), sql)));
}

fn object(path: &str, value: Value) {
    record(|r| r.objects.insert(path.into(), value));
}

#[tokio::test]
async fn suspended_and_stale_jobs_do_not_request_credentials_or_data() {
    let (a, _guard, remote) = app();
    let (job, grant) = job_grant(&a);
    REMOTE_IO
        .scope(remote, async {
            crate::actions::pause(&a.db, crate::db::now() + 60_000).unwrap();
            assert!(grant.verify(&a.db, Some(job.id)).await.is_err());
            assert!(grant.thread(&a.db, &job).await.is_err());
            assert!(history().is_empty());
            assert_eq!(record(|r| r.auth_requests), 0);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("delete from actions_quota")
                .unwrap();
            grant.verify(&a.db, Some(job.id)).await.unwrap();
            assert_eq!(history(), ["user", REPOSITORY]);
            assert_eq!(record(|r| r.auth_requests), 1);
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("update rp set on_=0")
                .unwrap();
            assert!(grant.verify(&a.db, Some(job.id)).await.is_err());
            assert!(history().is_empty());
            assert_eq!(record(|r| r.auth_requests), 1);
        })
        .await;
}

#[tokio::test]
async fn no_repository_request_when_the_actor_job_or_installation_changes() {
    for sql in [
        "update rp set on_=0",
        "delete from repository_jobs",
        "insert into actions_quota(slot,resume) values(1,4102444800000)",
        "update private_installation set instance=case when instance='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' then 'cccccccccccccccccccccccccccccccc' else 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' end",
        "update private_installation set instance='zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz'",
    ] {
        let (a, _guard, remote) = app();
        let (job, grant) = job_grant(&a);
        REMOTE_IO.scope(remote, async {
            object("user", json!({"login":"croquete1","id":123}));
            assert!(grant.verify(&a.db, Some(job.id)).await.is_err());
            assert_eq!(history(), ["user"]);
            record(|r| r.objects.clear());
            change(&a, "user", sql);
            assert!(grant.verify(&a.db, Some(job.id)).await.is_err(), "{sql}");
            assert_eq!(history(), ["user"], "{sql}");
            assert_eq!(record(|r| r.auth_requests), 2);
        }).await;
    }
}

fn comment(id: i64) -> Value {
    json!({"id":id,"user":{"login":"croquete1","id":crate::coordination::OWNER},
        "body":"Approved response","issue_url":format!("https://api.github.com/{ISSUE}"),
        "author_association":"OWNER","created_at":"2026-03-03T03:03:03Z"})
}

#[tokio::test]
async fn private_thread_requires_a_stable_owner_issue_and_complete_ordered_comments() {
    let (a, _guard, remote) = app();
    let (job, grant) = job_grant(&a);
    let mut issue = remote.borrow().get(ISSUE);
    issue["comments"] = json!(2);
    REMOTE_IO
        .scope(remote, async {
            assert_eq!(history(), [ISSUE]);
            object(ISSUE, issue.clone());
            let mut external = comment(2);
            external["user"]["id"] = json!(4);
            let mut other = comment(2);
            other["issue_url"] = json!("https://api.github.com/repos/croquete1/r/issues/4");
            for rows in [
                json!([comment(1), external]),
                json!([comment(1), other]),
                json!([comment(1)]),
                json!([comment(1), comment(1)]),
                json!([comment(2), comment(1)]),
                json!([comment(1), comment(2), comment(3)]),
            ] {
                object(COMMENTS, rows);
                assert!(grant.thread(&a.db, &job).await.is_err());
                assert_eq!(history(), ["user", REPOSITORY, ISSUE, COMMENTS]);
            }
            let mut own = comment(2);
            own["body"] = json!("<!-- apollo-office-reply:already-sent -->");
            object(COMMENTS, json!([comment(1), own]));
            let result = grant.thread(&a.db, &job).await.unwrap();
            assert_eq!(result["comments"].as_array().unwrap().len(), 1);
            assert_eq!(result["comments"][0]["body"], "Approved response");
            assert_eq!(history(), ["user", REPOSITORY, ISSUE, COMMENTS, ISSUE]);
            change(&a, ISSUE, "update rp set on_=0");
            assert!(grant.thread(&a.db, &job).await.is_err());
            assert_eq!(history(), ["user", REPOSITORY, ISSUE]);
        })
        .await;
}

#[tokio::test]
async fn recovery_reads_only_the_requested_owner_pr_in_one_scope() {
    const PULL: &str = "repos/croquete1/r/pulls/17";
    let (a, _guard, remote) = app();
    let (job, grant) = job_grant(&a);
    a.db.0
        .lock()
        .unwrap()
        .execute("update jobs set pr=17 where id=?", [job.id])
        .unwrap();
    let job = a.db.try_jg(job.id).unwrap().unwrap();
    let repo = remote.borrow().repository();
    let closed = json!({"user":repo["owner"],"number":17,"state":"closed",
        "base":{"repo":repo},"head":{"repo":repo}});
    REMOTE_IO
        .scope(remote, async {
            object(PULL, closed.clone());
            assert_eq!(Grant::for_recovery(&a.db, &job).await.unwrap(), grant);
            assert_eq!(history(), ["user", REPOSITORY, PULL]);
            assert_eq!(record(|r| r.auth_requests), 1);
            for path in ["/number", "/user/id", "/head/repo/id", "/base/repo/id"] {
                let mut other = closed.clone();
                *other.pointer_mut(path).unwrap() = json!(999);
                object(PULL, other);
                assert!(Grant::for_recovery(&a.db, &job).await.is_err());
                assert_eq!(history(), ["user", REPOSITORY, PULL]);
            }
            object(PULL, closed);
            change(&a, PULL, "delete from repository_jobs");
            assert!(Grant::for_recovery(&a.db, &job).await.is_err());
            assert_eq!(history(), ["user", REPOSITORY, PULL]);
            REMOTE_IO.with(|remote| {
                let f = remote.borrow();
                assert_eq!((f.creates, f.pushes, f.comments.len()), (0, 0, 0));
            });
        })
        .await;
}

#[tokio::test]
async fn actions_read_stops_immediately_when_quota_or_scan_ownership_changes() {
    for sql in [
        "insert into actions_quota(slot,resume) values(1,4102444800000)",
        "update actions_cursor set ticket='bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb'",
    ] {
        let (a, _guard, remote) = app();
        REMOTE_IO
            .scope(remote, async {
                change(&a, "user", sql);
                assert!(crate::actions::once(&a).await.is_err(), "{sql}");
                assert_eq!(history(), ["user"], "{sql}");
                assert_eq!(a.db.n("select count(*) from actions_failures", pa![]), 0);
                assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
                assert_eq!(
                    a.db.n(
                        "select count(*) from actions_cursor where observed=0 and ticket<>''",
                        pa![]
                    ),
                    1
                );
                record(|r| r.change = None);
                a.db.0
                    .lock()
                    .unwrap()
                    .execute_batch(
                        "delete from actions_quota; update actions_cursor set not_before=0",
                    )
                    .unwrap();
                crate::actions::once(&a).await.unwrap();
                assert_eq!(
                    a.db.n(
                        "select count(*) from actions_failures where job is not null",
                        pa![]
                    ),
                    1
                );
                assert_eq!(a.db.n("select count(*) from jobs", pa![]), 1);
            })
            .await;
    }
}

#[tokio::test]
async fn actions_job_receipt_is_required_between_requests() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            crate::actions::once(&a).await.unwrap();
            history();
            let id =
                a.db.try_n("select job from actions_failures where run=41", pa![])
                    .unwrap();
            let job = a.db.try_jg(id).unwrap().unwrap();
            let grant = Grant::read(&a.db, REPO, Some(id)).unwrap();
            crate::actions::verify_job(&a.db, &grant, &job)
                .await
                .unwrap();
            assert_eq!(
                history().last().unwrap(),
                "repos/croquete1/r/actions/runs/41"
            );
            change(&a, "user", "update actions_failures set payload='{}'");
            assert!(crate::actions::verify_job(&a.db, &grant, &job)
                .await
                .is_err());
            assert_eq!(history(), ["user"]);
            assert_eq!(a.db.try_jg(id).unwrap().unwrap().st, "vet");
        })
        .await;
}
