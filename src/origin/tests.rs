use super::*;
use crate::{coordination::tests::two_installations, db::Db};
use reqwest::Method;
use serde_json::json;
use std::collections::VecDeque;

use crate::github_http::fixture::Script;

mod closure;
mod issues;
mod merge;
mod publication;
mod reviews;

struct Fixture {
    steps: VecDeque<(String, Value)>,
    calls: Vec<String>,
    revoke: Option<(usize, Db)>,
}

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PREV: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TOPIC: &str = "cccccccccccccccccccccccccccccccccccccccc";
const OTHER: &str = "dddddddddddddddddddddddddddddddddddddddd";
const REPO: &str = "croquete1/r";

fn actor() -> Value {
    json!({"login":"croquete1","id":crate::coordination::OWNER})
}
fn repo() -> Value {
    json!({"full_name":REPO,"id":42,"default_branch":"main","private":true,"archived":false,"fork":false,"disabled":false,"owner":actor()})
}

fn commit(sha: &str, parent: &str) -> Value {
    json!({"sha":sha,"parents":[{"sha":parent}],"url":format!("https://api.github.com/repos/{REPO}/commits/{sha}"),
        "author":actor(),"committer":actor(),"commit":{"message":"ordinary change"}})
}

fn activity(branch: &str, old: &str, new: &str) -> Value {
    json!([{"id":93,"actor":actor(),"ref":format!("refs/heads/{branch}"),"before":old,"after":new,"activity_type":"push"}])
}

fn detail() -> Value {
    json!({"number":7,"state":"open","user":actor(),"title":"example","body":null,
       "updated_at":"2026-12-24T11:00:00Z","commits":2,"merged":false,
       "head":{"repo":repo(),"ref":"work/7","sha":TOPIC},"base":{"repo":repo(),"ref":"main","sha":BASE}})
}

impl Fixture {
    fn push(&mut self, path: &str, data: Value) {
        self.steps.push_back((format!("repos/{REPO}/{path}"), data))
    }
    fn default_branch() -> Self {
        let mut f = Self {
            steps: VecDeque::from([("user".into(), actor()), (format!("repos/{REPO}"), repo())]),
            calls: Vec::new(),
            revoke: None,
        };
        f.push(
            "branches/main",
            json!({"name":"main","commit":commit(BASE,PREV)}),
        );
        f.push(&format!("commits/{BASE}/pulls?per_page=100"), json!([]));
        f.push(
            "activity?ref=refs%2Fheads%2Fmain&direction=desc&per_page=1",
            activity("main", PREV, BASE),
        );
        f
    }
    fn review() -> Self {
        let mut f = Self::default_branch();
        f.push("pulls/7", detail());
        f.push(
            "pulls/7/commits?per_page=100",
            json!([commit(OTHER, BASE), commit(TOPIC, OTHER)]),
        );
        f.push(
            "activity?ref=refs%2Fheads%2Fwork%2F7&direction=desc&per_page=100",
            json!([activity("work/7", OTHER, TOPIC)[0],
                {"id":92,"actor":actor(),"before":"0".repeat(40),"after":OTHER,
                 "ref":"refs/heads/work/7","activity_type":"branch_creation"}]),
        );
        f.push("pulls/7", detail());
        f
    }
}

impl Api for Fixture {
    async fn request(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
        _page: Page,
    ) -> Result<Value> {
        self.calls.push(path.into());
        assert_eq!(method, Method::GET);
        assert!(data.is_none());
        let (expected, value) = self.steps.pop_front().expect("unexpected request");
        assert_eq!(path, expected);
        if let Some((n, db)) = &self.revoke {
            if self.calls.len() == *n {
                assert_eq!(db.run("update rp set on_=0", vec![]), 1);
            }
        }
        Ok(value)
    }
}

#[tokio::test]
async fn https_inventory_requires_complete_associations_and_members_but_allows_history() {
    let ((app, grant), _) = two_installations();
    for incomplete in [None, Some(3), Some(6)] {
        let script = Script::start(Fixture::review().steps.into(), move |index, path| {
            if path.contains("/activity?") {
                Some(format!(
                    r#"<https://api.github.com/{path}&after=opaque>; rel="next""#
                ))
            } else {
                (Some(index) == incomplete)
                    .then(|| format!(r#"<https://api.github.com/{path}&page=2>; rel="next""#))
            }
        })
        .await;
        let mut api = Bound {
            db: &app.db,
            grant: &grant,
            access: Access::Active(None),
            api: script.api.clone(),
        };
        let result = inspect(&mut api, &grant, Some(7)).await;
        if let Some(at) = incomplete {
            assert!(
                matches!(result, Err(Error::Invalid)),
                "partial response {at}"
            );
            script.assert_reads(at + 1);
        } else {
            assert_eq!(result.unwrap().pull.unwrap(), detail());
            script.assert_reads(9);
        }
    }
}

#[tokio::test]
async fn https_inventory_history_must_start_at_the_authorized_tip() {
    let ((_, grant), _) = two_installations();
    for (activity_link, commit_link, expected) in [
        ("after=opaque", "page=2", None),
        ("before=opaque", "page=2", Some(5)),
        ("after=", "page=2", Some(5)),
        ("after=opaque&ref=other", "page=2", Some(5)),
        ("after=opaque", "page=1", Some(6)),
        ("after=opaque", "page=3", Some(6)),
    ] {
        let mut f = Fixture::default_branch();
        f.steps[4].1 = activity("main", OTHER, BASE);
        f.push(
            &format!("commits?sha={BASE}&per_page=100"),
            json!([commit(BASE, PREV), commit(PREV, OTHER)]),
        );
        let mut script = Script::start(f.steps.into(), move |index, path| {
            let route = path.replace("repos/croquete1/r/", "repositories/42/");
            let prefix = format!("https://api.github.com/{route}");
            match index {
                4 => Some(format!(r#"<{prefix}&{activity_link}>; rel="next""#)),
                5 => Some(format!(
                    r#"<{prefix}&{commit_link}>; rel="next", <{prefix}&page=22>; rel="last""#
                )),
                _ => None,
            }
        })
        .await;
        let result = head(&mut script.api, &grant).await;
        if let Some(reads) = expected {
            assert!(
                matches!(result, Err(Error::Invalid)),
                "{activity_link} {commit_link}"
            );
            script.assert_reads(reads);
        } else {
            assert_eq!(result.unwrap().sha, BASE);
            script.assert_reads(6);
        }
    }
}

#[tokio::test]
async fn verifies_all_members_the_activity_and_the_last_remote_observation() {
    let ((_, g), _) = two_installations();
    let mut ok = Fixture::review();
    let value = inspect(&mut ok, &g, Some(7)).await.unwrap();
    assert_eq!(value.snapshot.base.sha, BASE);
    assert_eq!(value.snapshot.topic.unwrap().sha, TOPIC);
    assert_eq!(value.pull.unwrap(), detail());
    assert!(ok.steps.is_empty());
    for (step, field, bad) in [
        (2, "/commit/author/id", json!(99)),
        (
            2,
            "/commit/commit/message",
            json!("X\nCo-authored-by: Other"),
        ),
        (5, "/base/sha", json!(OTHER)),
        (5, "/head/repo/id", json!(5)),
        (5, "/head/ref", json!("../other")),
        (5, "/commits", json!(101)),
        (6, "/0/author/id", json!(91)),
        (6, "/0/committer/login", json!("external")),
        (
            6,
            "/0/commit/message",
            json!("change\n\nCO-Authored-BY: a@example.invalid"),
        ),
        (6, "/0/sha", json!(TOPIC)),
        (
            6,
            "/1/url",
            json!("https://api.github.com/repos/croquete1/another"),
        ),
        (7, "/0/actor/id", json!(901)),
        (7, "/0/after", json!(OTHER)),
        (7, "/1/actor/id", json!(901)),
        (7, "/1/after", json!(PREV)),
        (7, "/1/id", json!(93)),
        (7, "/1/before", json!(PREV)),
        (7, "/1/ref", json!("refs/heads/main")),
        (8, "/number", json!(99)),
        (8, "/base/sha", json!(PREV)),
        (8, "/head/sha", json!(OTHER)),
        (8, "/title", json!("edited")),
        (8, "/commits", json!(1)),
        (8, "/user/id", json!(99)),
    ] {
        let mut f = Fixture::review();
        *f.steps[step].1.pointer_mut(field).unwrap() = bad;
        assert!(
            inspect(&mut f, &g, Some(7)).await.is_err(),
            "{step} {field}"
        );
        assert!(f
            .calls
            .iter()
            .all(|url| !url.contains("/files") && !url.contains("/compare/")));
    }
}

#[test]
fn exact_model_disclosures_preserve_the_owner_and_exclude_external_coauthors() {
    use crate::{prov::disclosure, routing};
    let ((_, grant), _) = two_installations();
    let mut row = commit(BASE, PREV);
    for model in routing::FREE
        .into_iter()
        .chain(routing::REVIEWERS)
        .chain(routing::OPENCODE)
        .chain(["cc:claude-sonnet-5-5"])
    {
        let line = disclosure(model);
        assert!(!line.contains("ollama"));
        row["commit"]["message"] = json!(format!("change\n\n{line}\r\n{}", disclosure("codex:")));
        assert!(activity::author(&grant, &row), "{line}");
        row["author"]["id"] = json!(123);
        assert!(!activity::author(&grant, &row));
        row["author"] = actor();
        for bad in [
            format!("{line} and another user"),
            format!("{line}\r co-aUTHored-By: Guest <guest@example.org>"),
            line.replace("noreply@", "guest@"),
            format!("{line}\nCo-Authored-By: Codex CLI <guest@example.org>"),
        ] {
            row["commit"]["message"] = json!(bad);
            assert!(!activity::author(&grant, &row));
        }
    }
}

#[tokio::test]
async fn later_owner_push_does_not_authorize_an_earlier_external_push() {
    let ((_, grant), _) = two_installations();
    let mut f = Fixture::review();
    f.steps[7].1[1]["actor"]["id"] = json!(98);
    assert!(inspect(&mut f, &grant, Some(7)).await.is_err());
    assert_eq!(f.calls.len(), 8);
    let mut partial = Fixture::review();
    partial.steps[7].1.as_array_mut().unwrap().truncate(1);
    assert!(inspect(&mut partial, &grant, Some(7)).await.is_err());
    assert_eq!(partial.calls.len(), 8);
}

#[tokio::test]
async fn merged_topic_requires_owner_creation_and_exact_deletion_receipt() {
    let ((_, grant), _) = two_installations();
    for case in ["deleted", "present", "external", "replaced", "gap", "open"] {
        let mut f = Fixture::review();
        let mut pr = detail();
        if case != "open" {
            pr["state"] = json!("closed");
            pr["merged"] = json!(true);
            pr["merged_by"] = actor();
        }
        f.steps[5].1 = pr.clone();
        f.steps[8].1 = pr;
        let mut deletion = json!({"id":94,"ref":"refs/heads/work/7","before":TOPIC,
            "after":"0".repeat(40),"activity_type":"branch_deletion","actor":actor()});
        match case {
            "external" => deletion["actor"]["id"] = json!(43),
            "replaced" => deletion["before"] = json!(OTHER),
            "gap" => f.steps[7].1[0]["before"] = json!(PREV),
            _ => (),
        }
        if case != "present" {
            f.steps[7].1.as_array_mut().unwrap().insert(0, deletion);
        }
        assert_eq!(
            inspect(&mut f, &grant, Some(7)).await.is_ok(),
            matches!(case, "deleted" | "present"),
            "{case}"
        );
    }
}

#[tokio::test]
async fn owner_push_with_multiple_commits_must_reach_the_prior_tip_without_gaps() {
    let ((_, g), _) = two_installations();
    for case in [
        "ok",
        "gap",
        "truncated",
        "other",
        "merge",
        "reordered",
        "duplicate",
        "opaque",
    ] {
        let mut f = Fixture::default_branch();
        f.steps[4].1 = activity("main", OTHER, BASE);
        let mut changes = vec![commit(BASE, PREV), commit(PREV, OTHER)];
        match case {
            "gap" => changes[1]["parents"][0]["sha"] = json!(TOPIC),
            "truncated" => {
                changes.pop();
            }
            "other" => changes[1]["author"]["id"] = json!(91),
            "merge" => changes[1]["parents"] = json!([{"sha":OTHER},{"sha":TOPIC}]),
            "reordered" => changes.reverse(),
            "duplicate" => changes[1] = changes[0].clone(),
            "opaque" => changes[1]["commit"]["message"] = Value::Null,
            _ => {}
        }
        f.push(&format!("commits?sha={BASE}&per_page=100"), json!(changes));
        assert_eq!(head(&mut f, &g).await.is_ok(), case == "ok", "{case}");
        assert!(f.steps.is_empty());
    }
}

#[tokio::test]
async fn file_inventory_has_both_immutable_endpoints_and_the_full_change_set() {
    let ((_, grant), _) = two_installations();
    let route = format!("compare/{BASE}...{TOPIC}");
    let endpoint = format!("{route}?per_page=100&page=1");
    let mut pr = detail();
    pr["changed_files"] = json!(2);
    let response = json!({"url":format!("https://api.github.com/repos/{REPO}/{route}"),
        "base_commit":{"sha":BASE},"merge_base_commit":{"sha":BASE},
        "total_commits":2,"ahead_by":2,"behind_by":0,"status":"ahead",
        "commits":[commit(OTHER,BASE),commit(TOPIC,OTHER)],
        "files":[{"filename":"a","status":"added"},{"filename":"b","status":"removed"}]});
    let mut api = Fixture::default_branch();
    api.steps.clear();
    api.push(&endpoint, response.clone());
    assert_eq!(compare(&mut api, &grant, &pr).await.unwrap().len(), 2);
    for extra in [false, true] {
        let path = format!("repos/{REPO}/{endpoint}");
        let mut script = Script::start(vec![(path, response.clone())], move |_, path| {
            extra.then(|| {
                format!(
                    r#"<https://api.github.com/{}>; rel="next""#,
                    path.replace("&page=1", "&page=2")
                )
            })
        })
        .await;
        let result = compare(&mut script.api, &grant, &pr).await;
        if extra {
            assert_eq!(result, Err(Error::Invalid));
        } else {
            assert_eq!(result.unwrap().len(), 2);
        }
        script.assert_reads(1);
    }
    for (field, invalid) in [
        (
            "/url",
            json!("https://api.github.com/repos/croquete1/another/compare"),
        ),
        ("/base_commit/sha", json!(OTHER)),
        ("/merge_base_commit/sha", json!(OTHER)),
        ("/ahead_by", json!(1)),
        ("/behind_by", json!(1)),
        ("/status", json!("identical")),
        ("/total_commits", json!(1)),
        ("/commits/0/author/id", json!(5)),
        ("/commits/0/sha", json!(TOPIC)),
        ("/commits/1/sha", json!(PREV)),
        ("/files", json!([{"filename":"a","status":"added"}])),
    ] {
        let mut changed = response.clone();
        *changed.pointer_mut(field).unwrap() = invalid;
        api.push(&endpoint, changed);
        assert!(compare(&mut api, &grant, &pr).await.is_err(), "{field}");
    }
    let calls = api.calls.len();
    pr["changed_files"] = json!(301);
    assert!(compare(&mut api, &grant, &pr).await.is_err());
    assert_eq!(api.calls.len(), calls);
}

#[tokio::test]
async fn revocation_during_any_lookup_stops_the_next_read_and_discards_the_response() {
    for stop in 1..=9 {
        let ((a, g), _) = two_installations();
        let mut api = Fixture::review();
        api.revoke = Some((stop, a.db.clone()));
        let mut bound = Bound {
            db: &a.db,
            grant: &g,
            access: Access::Active(None),
            api,
        };
        assert_eq!(
            inspect(&mut bound, &g, Some(7)).await.err(),
            Some(Error::Revoked)
        );
        assert_eq!(bound.api.calls.len(), stop);
        assert_eq!(a.db.n("select count(*) from jobs", vec![]), 0);
    }
}
