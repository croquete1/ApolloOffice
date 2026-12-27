use super::*;

const PULL: &str = "repos/croquete1/r/pulls/17";
const ISSUE: &str = "repos/croquete1/r/issues/17/comments?per_page=100";
const REVIEW_COUNT: &str = "repos/croquete1/r/pulls/17/reviews?per_page=1";
const REVIEWS: &str = "repos/croquete1/r/pulls/17/reviews?per_page=100";
const LINES: &str = "repos/croquete1/r/pulls/17/comments?per_page=100";
const DATE: &str = "2026-02-01T00:01:00Z";
const OWNER: &str = "croquete1";

pub(super) fn sample() -> [Value; 4] {
    let (repo, base) = REMOTE_IO.with(|remote| {
        let f = remote.borrow();
        (f.repository(), f.base.clone())
    });
    let head = "c".repeat(40);
    let url = format!("https://api.github.com/{PULL}");
    let issue_url = "https://api.github.com/repos/croquete1/r/issues/17";
    let pull = json!({"id":51,"number":17,"url":url,"issue_url":issue_url,"user":repo["owner"],
        "html_url":"https://github.com/croquete1/r/pull/17",
        "state":"open","title":"Review","updated_at":DATE,"body":null,
        "merged":false,"comments":1,"review_comments":1,"commits":1,
        "head":{"repo":repo,"ref":"review","sha":head},
        "base":{"repo":repo,"ref":"main","sha":base}});
    object(
        "repos/croquete1/r/pulls/17/commits?per_page=100",
        json!([{
        "sha":head,"author":repo["owner"],"committer":repo["owner"],
        "commit":{"message":"Approved"},"url":format!("https://api.github.com/repos/{REPO}/commits/{head}")}]),
    );
    object(
        "repos/croquete1/r/activity?ref=refs%2Fheads%2Freview&direction=desc&per_page=100",
        json!([{
        "id":95,"actor":repo["owner"],"ref":"refs/heads/review","before":"0".repeat(40),
        "after":head,"activity_type":"branch_creation"}]),
    );
    let issue = json!({"id":1,"user":repo["owner"],"author_association":"OWNER",
        "issue_url":issue_url,"body":"Please check","created_at":DATE,"updated_at":DATE});
    let review = json!({"id":2,"user":repo["owner"],"author_association":"OWNER",
        "node_id":"PRR_review","pull_request_url":url,"state":"COMMENTED",
        "commit_id":head,"body":"Consider this","submitted_at":DATE});
    let line = json!({"id":3,"user":repo["owner"],"author_association":"OWNER",
        "pull_request_review_id":2,
        "pull_request_url":url,"body":"Keep this","created_at":DATE,"updated_at":DATE,
        "commit_id":head,"path":"src/lib.rs","line":2,"original_line":null,"diff_hunk":"@@ -1 +1 @@"});
    object(PULL, pull.clone());
    object(ISSUE, json!([issue]));
    object(REVIEW_COUNT, json!([review]));
    object(REVIEWS, json!([review]));
    object(LINES, json!([line]));
    [pull, issue, review, line]
}

pub(super) fn view() -> Value {
    let base = REMOTE_IO.with(|remote| remote.borrow().base.clone());
    json!({"number":17,"state":"OPEN","reviewDecision":null,"mergedAt":null,"updatedAt":DATE,"title":"Review","url":"https://github.com/croquete1/r/pull/17",
        "headRefOid":"c".repeat(40),"baseRefOid":base,"headRefName":"review","baseRefName":"main",
        "headRepositoryOwner":{"login":OWNER},"headRepository":{"name":"r"}})
}

fn permissions(decision: Value) -> Value {
    let owner = REMOTE_IO.with(|remote| remote.borrow().actor());
    let v = view();
    json!({"data":{"viewer":owner,
        "repository":{"fullDatabaseId":"42","nameWithOwner":REPO,"owner":owner,
        "pullRequest":{"number":17,"fullDatabaseId":"51","state":"OPEN","updatedAt":DATE,
        "headRefOid":v["headRefOid"],"baseRefOid":v["baseRefOid"],"author":owner,"reviewDecision":decision,
        "reviews":{"totalCount":1,"pageInfo":{"hasNextPage":false,"endCursor":"last"},
            "nodes":[{"id":"PRR_review","fullDatabaseId":"2","state":"CHANGES_REQUESTED",
                "author":owner,"authorCanPushToRepository":true}]}}}}})
}

async fn comments(a: &Ax) -> crate::app::R<Vec<Value>> {
    let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
    crate::wk::comments(&a.db, &grant, 17, OWNER, &view())
        .await
        .map(|input| input.comments)
}

#[tokio::test]
async fn private_review_inventory_never_accepts_a_partial_or_foreign_feed() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let [_, issue, review, line] = sample();
            let result = comments(&a).await.unwrap();
            let ids = result
                .iter()
                .map(|row| row["id"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, ["i1", "r2", "c3"]);
            for (route, original) in [(ISSUE, issue), (REVIEWS, review), (LINES, line)] {
                let mut other = original.clone();
                other["user"]["id"] = json!(999);
                object(route, json!([other]));
                if route == REVIEWS {
                    object(REVIEW_COUNT, json!([other]));
                }
                assert!(comments(&a).await.is_err(), "foreign {route}");
                if route == REVIEWS {
                    object(REVIEW_COUNT, json!([original]));
                }
                object(route, json!([original, original]));
                assert!(comments(&a).await.is_err(), "duplicate {route}");
                object(route, json!([original]));
            }
            for route in [ISSUE, REVIEW_COUNT, REVIEWS, LINES] {
                sample();
                object(route, json!([]));
                assert!(comments(&a).await.is_err(), "partial {route}");
            }
            sample();
            assert_eq!(comments(&a).await.unwrap().len(), 3);
        })
        .await;
}

#[tokio::test]
async fn private_review_reads_end_at_revocation_or_quota_pause() {
    for (fault, reset) in [
        ("update rp set on_=0", "update repository_bindings set approved=1 where full='croquete1/r'; update rp set on_=1 where full='croquete1/r'"),
        (
            "insert into actions_quota(slot,resume) values(1,4102444800000)",
            "delete from actions_quota",
        ),
    ] {
        for route in [ISSUE, REVIEW_COUNT, REVIEWS, LINES] {
            let (a, _guard, remote) = app();
            REMOTE_IO
                .scope(remote, async {
                    sample();
                    change(&a, route, fault);
                    assert!(comments(&a).await.is_err());
                    assert_eq!(history().last().map(String::as_str), Some(route));
                    a.db.0.lock().unwrap().execute_batch(reset).unwrap();
                    record(|r| r.change = None);
                    assert_eq!(comments(&a).await.unwrap().len(), 3);
                })
                .await;
        }
    }
}

#[tokio::test]
async fn review_inventory_matches_the_exact_view_and_the_same_activation() {
    let (a, _guard, remote) = app();
    REMOTE_IO.scope(remote,async {
        let [pull,..]=sample();
        let original=crate::repository::Grant::read(&a.db,REPO,None).unwrap();
        let observed=comments(&a).await.unwrap();
        let reads=history();
        assert_eq!(&reads[reads.len()-5..],[ISSUE,REVIEW_COUNT,REVIEWS,LINES,PULL]);
        assert!(crate::wk::comments(&a.db,&original,17,"other",&view()).await.is_err());
        assert!(history().is_empty());

        for (field, changed) in [
            ("number",json!(18)), ("headRefOid",json!("a".repeat(40))),
            ("baseRefOid",json!("d".repeat(40))), ("baseRefName",json!("elsewhere")),
            ("headRefName",json!("stale")), ("headRepositoryOwner",json!({"login":"other"})),
            ("state",json!("CLOSED")), ("updatedAt",json!("2026-02-01T00:02:00Z")),
            ("url",json!("https://github.com/croquete1/other/pull/17")), ("title",json!("Updated")),
        ] {
            let mut expected=view();
            expected[field]=changed;
            assert!(crate::wk::comments(&a.db,&original,17,OWNER,&expected).await.is_err(),"{field}");
            let reads=history();
            assert!(reads.contains(&PULL.to_string()));
            assert!(!reads.iter().any(|route| [ISSUE,REVIEW_COUNT,REVIEWS,LINES].contains(&route.as_str())));
        }

        let mut malformed=pull;
        malformed["review_comments"]=json!(10001);
        object(PULL,malformed);
        assert!(comments(&a).await.is_err());
        assert!(!history().iter().any(|route|route==ISSUE));
        sample();
        change(&a,REVIEWS,"update rp set on_=0; update repository_bindings set approved=1 where full='croquete1/r'; update rp set on_=1 where full='croquete1/r'");
        assert!(crate::wk::comments(&a.db,&original,17,OWNER,&view()).await.is_err());
        assert_eq!(history().last().map(String::as_str),Some(REVIEWS));
        record(|r| r.change=None);
        assert!(!original.current(&a.db,None));
        assert!(crate::wk::recheck_review_evidence(&a.db,&original,17,OWNER,&view(),&observed,&[]).await.is_err());
        assert!(history().is_empty());
        assert_eq!(comments(&a).await.unwrap(),observed);
    }).await;
}

#[tokio::test]
async fn drafts_and_automatic_replies_are_not_review_instructions() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let [mut pr, mut issue, mut review, mut inline] = sample();
            review["state"] = json!("PENDING");
            review.as_object_mut().unwrap().remove("submitted_at");
            object(REVIEW_COUNT, json!([review]));
            object(REVIEWS, json!([review]));
            object("graphql", permissions(Value::Null));
            let result = comments(&a).await.unwrap();
            assert_eq!(result.len(), 1);
            assert_eq!(result[0]["id"], "i1");
            inline["pull_request_review_id"] = Value::Null;
            object(LINES, json!([inline]));
            assert!(comments(&a).await.is_err());
            inline["pull_request_review_id"] = json!(82);
            object(LINES, json!([inline]));
            assert!(comments(&a).await.is_err());

            let marker = "<!-- apollo-office-reply:sample -->";
            issue["body"] = json!(marker);
            inline["pull_request_review_id"] = json!(2);
            inline["body"] = json!(marker);
            review["state"] = json!("COMMENTED");
            review["submitted_at"] = json!(DATE);
            review["body"] = json!(marker);
            object(ISSUE, json!([issue]));
            object(REVIEW_COUNT, json!([review]));
            object(REVIEWS, json!([review]));
            object(LINES, json!([inline]));
            assert!(comments(&a).await.unwrap().is_empty());
            inline["user"]["id"] = json!(843);
            object(LINES, json!([inline]));
            assert!(comments(&a).await.is_err());

            pr["comments"] = json!(0);
            pr["review_comments"] = json!(0);
            object(PULL, pr);
            for route in [ISSUE, REVIEW_COUNT, REVIEWS, LINES] {
                object(route, json!([]));
            }
            assert!(comments(&a).await.unwrap().is_empty());

            review["state"] = json!("CHANGES_REQUESTED");
            review["commit_id"] = Value::Null;
            review["body"] = Value::Null;
            object(REVIEW_COUNT, json!([review]));
            object(REVIEWS, json!([review]));
            let result = comments(&a).await.unwrap();
            assert_eq!(result.len(), 1);
            assert_eq!(result[0]["rid"], "PRR_review");
        })
        .await;
}

#[tokio::test]
async fn merged_discussion_needs_a_matching_merge_and_a_real_owner() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let [mut pr, ..] = sample();
            let mut expected = view();
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            expected["state"] = json!("MERGED");
            expected["mergedAt"] = json!(DATE);
            pr["state"] = json!("closed");
            pr["merged"] = json!(true);
            pr["merged_by"] = pr["user"].clone();
            pr["merged_at"] = json!(DATE);
            object(PULL, pr.clone());
            assert_eq!(
                crate::wk::comments(&a.db, &grant, 17, OWNER, &expected)
                    .await
                    .unwrap()
                    .comments
                    .len(),
                3
            );
            history();
            for (field, bad) in [
                ("merged", json!(false)),
                ("merged_at", json!("2026-02-01T00:02:00Z")),
                ("merged_by", json!({"id":999,"login":OWNER})),
            ] {
                let mut changed = pr.clone();
                changed[field] = bad;
                object(PULL, changed);
                assert!(
                    crate::wk::comments(&a.db, &grant, 17, OWNER, &expected)
                        .await
                        .is_err(),
                    "{field}"
                );
                assert!(!history().iter().any(|route| route == ISSUE));
            }
        })
        .await;
}

#[tokio::test]
async fn requested_changes_need_a_matching_permission_inventory() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            sample();
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            let mut original = view();
            original["reviewDecision"] = json!("CHANGES_REQUESTED");
            assert!(crate::wk::comments(&a.db, &grant, 17, OWNER, &original)
                .await
                .is_err());
            assert_eq!(history().last().map(String::as_str), Some(LINES));
            assert_eq!(comments(&a).await.unwrap().len(), 3);
        })
        .await;
}

#[tokio::test]
async fn each_permission_belongs_to_the_observed_repository_pull_and_author() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            let [_, _, mut review, _] = sample();
            review["state"] = json!("CHANGES_REQUESTED");
            for route in [REVIEW_COUNT, REVIEWS] {
                object(route, json!([review]));
            }
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            let mut original = view();
            original["reviewDecision"] = json!("CHANGES_REQUESTED");
            let answer = permissions(original["reviewDecision"].clone());
            object("graphql", answer.clone());
            let approved = crate::wk::comments(&a.db, &grant, 17, OWNER, &original)
                .await
                .unwrap();
            assert_eq!(approved.comments.len(), 3);
            assert_eq!(approved.authorized, ["PRR_review"]);
            assert_eq!(history().last().map(String::as_str), Some(PULL));
            record(|r| assert_eq!(r.auth_requests, 1));

            for (path, bad) in [
                ("/viewer/id", json!(31)),
                ("/repository/nameWithOwner", json!("croquete1/other")),
                ("/repository/owner/login", json!("other")),
                ("/repository/fullDatabaseId", json!("042")),
                ("/repository/pullRequest/author/id", json!(7)),
                ("/repository/pullRequest/fullDatabaseId", json!(52)),
                ("/repository/pullRequest/number", json!(18)),
                ("/repository/pullRequest/state", json!("MERGED")),
                ("/repository/pullRequest/headRefOid", json!("f".repeat(40))),
                ("/repository/pullRequest/baseRefOid", json!("a".repeat(40))),
                (
                    "/repository/pullRequest/updatedAt",
                    json!("2026-02-01T00:01:03Z"),
                ),
                ("/repository/pullRequest/reviewDecision", Value::Null),
                ("/repository/pullRequest/reviews/totalCount", json!(2)),
                (
                    "/repository/pullRequest/reviews/nodes/0/id",
                    json!("PRR_other"),
                ),
                (
                    "/repository/pullRequest/reviews/nodes/0/fullDatabaseId",
                    json!(4),
                ),
                (
                    "/repository/pullRequest/reviews/nodes/0/author/login",
                    json!("other"),
                ),
                (
                    "/repository/pullRequest/reviews/nodes/0/authorCanPushToRepository",
                    json!(false),
                ),
                (
                    "/repository/pullRequest/reviews/nodes/0/state",
                    json!("APPROVED"),
                ),
            ] {
                let mut changed = answer.clone();
                let slot = changed["data"].pointer_mut(path).unwrap();
                assert_ne!(*slot, bad, "invalid control {path}");
                *slot = bad;
                object("graphql", changed);
                assert!(
                    crate::wk::comments(&a.db, &grant, 17, OWNER, &original)
                        .await
                        .is_err(),
                    "{path}"
                );
                assert_eq!(history().last().map(String::as_str), Some("graphql"));
            }
            let mut partial = answer.clone();
            partial["errors"] = json!([{"message":"partial"}]);
            object("graphql", partial);
            assert!(crate::wk::comments(&a.db, &grant, 17, OWNER, &original)
                .await
                .is_err());
            assert_eq!(history().last().map(String::as_str), Some("graphql"));
            object("graphql", answer);
            let recovered = crate::wk::comments(&a.db, &grant, 17, OWNER, &original)
                .await
                .unwrap();
            assert_eq!(recovered.comments, approved.comments);
            assert_eq!(recovered.authorized, approved.authorized);
        })
        .await;
}

#[tokio::test]
async fn steward_rechecks_comments_permissions_and_activation_through_the_last_view() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            const VIEW: &str = "pr-view/17/recheck";
            let [_, mut issue, _, _] = sample();
            let original = view();
            object(VIEW, original.clone());
            let grant = crate::repository::Grant::read(&a.db, REPO, None).unwrap();
            let seen = comments(&a).await.unwrap();
            history();

            let check = || {
                crate::wk::recheck_review_evidence(&a.db, &grant, 17, OWNER, &original, &seen, &[])
            };
            check().await.unwrap();
            assert_eq!(history().last().map(String::as_str), Some(VIEW));
            issue["body"] = json!("Changed at the same time");
            object(ISSUE, json!([issue]));
            assert!(check().await.is_err());
            assert_eq!(history().last().map(String::as_str), Some(PULL));
            sample();
            assert!(crate::wk::recheck_review_evidence(
                &a.db,
                &grant,
                17,
                OWNER,
                &original,
                &seen,
                &["unexpected".into()]
            )
            .await
            .is_err());
            assert_eq!(history().last().map(String::as_str), Some(PULL));

            let mut stale = original.clone();
            stale["headRefOid"] = json!("e".repeat(40));
            object(VIEW, stale);
            assert!(check().await.is_err());
            assert_eq!(history().last().map(String::as_str), Some(VIEW));
            object(VIEW, original.clone());
            change(
                &a,
                VIEW,
                "insert into actions_quota(slot,resume) values(1,4102444800000)",
            );
            assert!(check().await.is_err());
            assert_eq!(history().last().map(String::as_str), Some(VIEW));
            assert!(check().await.is_err());
            assert!(history().is_empty());
            a.db.0
                .lock()
                .unwrap()
                .execute_batch("delete from actions_quota")
                .unwrap();
            record(|r| r.change = None);
            check().await.unwrap();
            history();
            change(&a, VIEW, "update rp set on_=0");
            assert!(check().await.is_err());
            assert_eq!(history().last().map(String::as_str), Some(VIEW));
            assert!(!grant.current(&a.db, None));
        })
        .await;
}
