//! Exercise the real gh CLI against a disposable loopback HTTP server.
//! Counts are observed by the server, not inferred from subprocesses or JSON.
use super::*;
use axum::{
    extract::{OriginalUri, State},
    http::{header, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    Json, Router,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

type Counts = Arc<Mutex<BTreeMap<String, usize>>>;

#[derive(Clone)]
struct Fixture {
    counts: Counts,
    routes: Counts,
    origin: String,
}

const REPOS: &[&str] = &[
    "scout-single",
    "scout-batch",
    "scout-failure",
    "scout-drift",
    "guard",
    "guard-independent",
    "guard-failure",
    "guard-drift",
    "guard-fork",
    "guard-transfer",
];

fn pr(repo: &str, number: i64) -> Value {
    let owner = json!({"login":"fixture","id":1});
    let id = REPOS.iter().position(|name| *name == repo).unwrap() + 2;
    let identity = json!({"owner":owner,"id":id,"full_name":format!("fixture/{repo}")});
    json!({
        "number":number,"state":"open","title":"Fixture",
        "body":if number == 42 { "Fixes #7" } else { "Fixes #8" },
        "merged_at":null,"user":owner,
        "head":{"sha":"a".repeat(40),"repo":identity},"base":{"sha":"b".repeat(40),"repo":identity},
        "updated_at":"2026-01-01T00:00:00Z","changed_files":2
    })
}

fn unexpected(fixture: &Fixture, status: StatusCode) -> Response {
    *fixture
        .counts
        .lock()
        .unwrap()
        .entry("unexpected".into())
        .or_default() += 1;
    status.into_response()
}

async fn serve(
    State(fixture): State<Fixture>,
    OriginalUri(uri): OriginalUri,
    method: Method,
) -> Response {
    if method != Method::GET {
        return unexpected(&fixture, StatusCode::METHOD_NOT_ALLOWED);
    }
    let path = uri.path();
    let parts: Vec<_> = path.split('/').collect();
    let query = uri.query().unwrap_or("");
    let second = query.split('&').any(|arg| arg == "page=2");
    let Some(repo) = parts.get(3).copied() else {
        return unexpected(&fixture, StatusCode::NOT_FOUND);
    };
    if parts.get(1) != Some(&"repos") || parts.get(2) != Some(&"fixture") {
        return unexpected(&fixture, StatusCode::NOT_FOUND);
    }
    let (route, number) = match parts.as_slice() {
        ["", "repos", "fixture", _, "issues", number, "timeline"] => ("timeline", Some(*number)),
        ["", "repos", "fixture", _, "pulls"] => ("inventory", None),
        ["", "repos", "fixture", _, "pulls", number] => ("detail", Some(*number)),
        ["", "repos", "fixture", _, "pulls", number, "files"] => ("files", Some(*number)),
        _ => return unexpected(&fixture, StatusCode::NOT_FOUND),
    };
    if number.is_some_and(|n| n.parse::<i64>().is_err()) {
        return unexpected(&fixture, StatusCode::NOT_FOUND);
    }
    *fixture
        .routes
        .lock()
        .unwrap()
        .entry(format!("{repo}:{route}"))
        .or_default() += 1;
    let request_number = {
        let mut counts = fixture.counts.lock().unwrap();
        let number = counts.entry(repo.to_owned()).or_default();
        *number += 1;
        *number
    };
    let (value, paginate) = match parts.as_slice() {
        ["", "repos", "fixture", _, "issues", number, "timeline"] => {
            if repo == "scout-failure" && *number == "8" && second {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"message":"fixture rate limit"})),
                )
                    .into_response();
            }
            (json!([{"event":"commented"}]), true)
        }
        ["", "repos", "fixture", _, "pulls"] => {
            let mut row = pr(repo, if second { 43 } else { 42 });
            if repo == "guard-fork" && second {
                row["head"]["repo"]["id"] = json!(999);
            }
            // The final inventory may differ even though all pages were read
            // successfully. Drift must invalidate the observation, not renew it.
            if (repo == "scout-drift" && request_number >= 9)
                || (repo == "guard-drift" && (15..=16).contains(&request_number))
            {
                row["title"] = json!("Changed during scan");
            }
            (json!([row]), true)
        }
        ["", "repos", "fixture", _, "pulls", number] => {
            let Ok(number) = number.parse::<i64>() else {
                return StatusCode::NOT_FOUND.into_response();
            };
            let mut row = pr(repo, number);
            if repo == "guard-transfer" {
                row["user"]["id"] = json!(999);
            }
            (row, false)
        }
        ["", "repos", "fixture", _, "pulls", number, "files"] => {
            if repo == "guard-failure" && *number == "42" && second {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({"message":"fixture rate limit"})),
                )
                    .into_response();
            }
            let name = if second {
                "src/common.rs"
            } else if *number == "42" {
                "src/a.rs"
            } else {
                "src/b.rs"
            };
            (json!([{"filename":name,"status":"modified"}]), true)
        }
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let mut response = Json(value).into_response();
    if paginate && !second {
        let next = format!("{}{}?{}&page=2", fixture.origin, path, query);
        response.headers_mut().insert(
            header::LINK,
            HeaderValue::from_str(&format!("<{next}>; rel=\"next\"")).unwrap(),
        );
    }
    response
}

#[tokio::test]
async fn fixture_counts_unexpected_requests() {
    let fixture = Fixture {
        counts: Counts::default(),
        routes: Counts::default(),
        origin: "http://127.0.0.1:1".into(),
    };
    for (path, method, status) in [
        ("/", Method::GET, StatusCode::NOT_FOUND),
        (
            "/repos/other/test/pulls",
            Method::GET,
            StatusCode::NOT_FOUND,
        ),
        (
            "/repos/fixture/test/unknown",
            Method::GET,
            StatusCode::NOT_FOUND,
        ),
        (
            "/repos/fixture/test/pulls/no",
            Method::GET,
            StatusCode::NOT_FOUND,
        ),
        (
            "/repos/fixture/test/pulls",
            Method::POST,
            StatusCode::METHOD_NOT_ALLOWED,
        ),
    ] {
        let response = serve(
            State(fixture.clone()),
            OriginalUri(path.parse().unwrap()),
            method,
        )
        .await;
        assert_eq!(response.status(), status);
    }
    assert_eq!(
        *fixture.counts.lock().unwrap(),
        BTreeMap::from([("unexpected".into(), 5)])
    );
    assert!(fixture.routes.lock().unwrap().is_empty());
}

// The child owns all process-global environment variables. The parent test
// never changes gh overrides or credentials used by other concurrent tests.
#[tokio::test]
#[ignore = "spawned only by real_cli_counts_http_requests"]
async fn child() {
    assert_eq!(std::env::var("APOLLO_HTTP_FIXTURE").as_deref(), Ok("1"));
    let grant = |repo: &str| {
        let db = crate::db::Db::mem();
        let value = pr(repo.trim_start_matches("fixture/"), 42);
        db.run(
            "insert into rp(full,on_) values(?,1)",
            crate::pa![repo.to_owned()],
        );
        db.run(
            "insert into repository_bindings(full,owner_id,repository_id,approved) values(?,1,?,1)",
            crate::pa![
                repo.to_owned(),
                value["head"]["repo"]["id"].as_i64().unwrap()
            ],
        );
        Grant::read(&db, repo, None).unwrap()
    };
    let numbers = [7, 8, 9];
    let mut individual = BTreeMap::new();
    for number in numbers {
        individual.insert(
            number,
            refs(&grant("fixture/scout-single"), number).await.unwrap(),
        );
    }
    let batch = refs_batch(&grant("fixture/scout-batch"), &numbers)
        .await
        .unwrap();
    for number in numbers {
        let old = &individual[&number];
        let new = batch[&number].as_ref().unwrap();
        assert_eq!(
            old.iter().map(|r| (r.n, &r.st, &r.by)).collect::<Vec<_>>(),
            new.iter().map(|r| (r.n, &r.st, &r.by)).collect::<Vec<_>>()
        );
    }
    assert_eq!(batch[&7].as_ref().unwrap()[0].n, 42);
    assert_eq!(batch[&8].as_ref().unwrap()[0].n, 43);
    assert!(batch[&9].as_ref().unwrap().is_empty());

    let partial = refs_batch(&grant("fixture/scout-failure"), &numbers)
        .await
        .unwrap();
    assert!(partial[&7].is_ok());
    assert!(partial[&8].is_err());
    assert!(partial[&9].is_ok());
    let drift = refs_batch(&grant("fixture/scout-drift"), &numbers).await;
    assert!(matches!(drift, Err(ref reason) if reason.contains("inventory changed")));

    let make_app = || {
        let db = crate::db::Db::mem();
        for repo in REPOS {
            db.run(
                "insert into rp(full,on_) values(?,1)",
                crate::pa![format!("fixture/{repo}")],
            );
        }
        crate::test_support::bind_scheduler_fixtures(&db);
        App::new(db, std::env::temp_dir(), 47307, "apollo-office".into())
    };
    let app = make_app();
    // Two independent cold caches are a control for the shared-cache path.
    // They exercise exactly the same API reads and classification logic.
    let independent_a = make_app();
    let independent_b = make_app();
    let (a, b) = tokio::join!(
        twins(&independent_a, "fixture/guard-independent", "src/a.rs"),
        twins(&independent_b, "fixture/guard-independent", "src/b.rs")
    );
    for (result, number) in [(a, 42), (b, 43)] {
        let (hit, miss) = result.unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0]["number"], number);
        assert_eq!(miss.len(), 1);
    }
    let (left, right) = tokio::join!(
        twins(&app, "fixture/guard", "src/a.rs"),
        twins(&app, "fixture/guard", "src/b.rs")
    );
    for (result, number) in [(left, 42), (right, 43)] {
        let (hit, miss) = result.unwrap();
        assert_eq!(hit.len(), 1);
        assert_eq!(hit[0]["number"], number);
        assert_eq!(miss.len(), 1);
    }
    let (hit, miss) = twins(&app, "fixture/guard", "src/common.rs").await.unwrap();
    assert_eq!(hit.len(), 2);
    assert!(miss.is_empty());
    assert!(twins(&app, "fixture/guard-failure", "src/a.rs")
        .await
        .is_err());
    assert!(cg(
        &app,
        "overlap_inventory:fixture/guard-failure",
        OVERLAP_CACHE_MS
    )
    .is_none());

    let key = "overlap_inventory:fixture/guard-drift";
    twins(&app, "fixture/guard-drift", "src/a.rs")
        .await
        .unwrap();
    let original = cg(&app, key, OVERLAP_CACHE_MS).unwrap();
    let drift = twins(&app, "fixture/guard-drift", "src/a.rs").await;
    assert!(matches!(drift, Err(ref reason) if reason.contains("inventory changed")));
    assert_eq!(cg(&app, key, OVERLAP_CACHE_MS), Some(original.clone()));
    let (hit, miss) = twins(&app, "fixture/guard-drift", "src/b.rs")
        .await
        .unwrap();
    assert_eq!(hit.len(), 1);
    assert_eq!(hit[0]["number"], 43);
    assert_eq!(miss.len(), 1);
    assert_eq!(cg(&app, key, OVERLAP_CACHE_MS), Some(original));
    for repo in ["fixture/guard-fork", "fixture/guard-transfer"] {
        assert!(twins(&app, repo, "src/a.rs").await.is_err(), "{repo}");
        assert!(cg(&app, &format!("overlap_inventory:{repo}"), OVERLAP_CACHE_MS).is_none());
    }
}

#[tokio::test]
async fn real_cli_counts_http_requests() {
    // gh is an existing runtime prerequisite, installed on hosted Linux CI.
    // Local offline test environments may lack it, but CI may not silently
    // skip this acceptance.
    let gh = match crate::sh::which("gh") {
        Some(path) => path,
        None if std::env::var_os("GITHUB_ACTIONS").is_none() => {
            eprintln!("real HTTP acceptance unavailable locally: gh not installed");
            return;
        }
        None => panic!("hosted Linux CI requires the real gh executable"),
    };
    let root = std::env::temp_dir().join(format!(
        "apollo-gh-http-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    std::fs::create_dir(&root).unwrap();
    let cleanup = crate::test_support::TempDirGuard::new(root.clone());
    let wrapper = root.join("gh");
    // Only the destination is adapted. All production gh API flags and
    // pagination remain real. No fixture response is generated by the wrapper.
    // The child has no credentials, proxy configuration or inherited HOME.
    std::fs::write(
        &wrapper,
        r#"#!/usr/bin/python3
import os
import re
import sys
args = sys.argv[1:]
if not (len(args) == 2 and args[0] == "api" or
        len(args) == 5 and args[:4] == ["api", "--paginate", "-H", "Accept: application/vnd.github+json"]):
    sys.exit(97)
if not re.fullmatch(r"repos/fixture/[a-z-]+/(?:pulls(?:/[0-9]+(?:/files)?)?|issues/[0-9]+/timeline)(?:\?[a-zA-Z0-9_=&-]+)?", args[-1]):
    sys.exit(98)
args[-1] = os.environ["APOLLO_FIXTURE_ORIGIN"] + "/" + args[-1]
os.execv(os.environ["APOLLO_FIXTURE_REAL_GH"], [os.environ["APOLLO_FIXTURE_REAL_GH"], *args])
"#,
    )
    .unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let counts = Counts::default();
    let routes = Counts::default();
    let router = Router::new().fallback(serve).with_state(Fixture {
        counts: counts.clone(),
        routes: routes.clone(),
        origin: origin.clone(),
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    // libtest names omit the crate name from module_path!().
    let (_, test_module) = module_path!().split_once("::").unwrap();
    let test_name = format!("{test_module}::child");
    command
        .args(["--ignored", "--exact", &test_name, "--nocapture"])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &root)
        .env("TMPDIR", &root)
        .env("GH_CONFIG_DIR", root.join("config"))
        .env("GH_TOKEN", "apollo-synthetic-gh-http")
        .env("GH_HOST", "github.com")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("GH_NO_EXTENSION_UPDATE_NOTIFIER", "1")
        .env("GH_PROMPT_DISABLED", "1")
        .env("APOLLO_HTTP_FIXTURE", "1")
        .env("APOLLO_OFFICE_GH", &wrapper)
        .env("APOLLO_FIXTURE_REAL_GH", gh)
        .env("APOLLO_FIXTURE_ORIGIN", origin)
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(90), command.output())
        .await
        .expect("real gh HTTP child exceeded deadline")
        .unwrap();
    server.abort();
    assert!(
        output.status.success(),
        "child failed: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    // Each inventory has two pages. Timelines have two pages per issue.
    // Individual Scout: 3 * (2 + 2 + 2). Batch: 2 + 6 + 2.
    // Guard: two independent cold scans 24; shared cold + follower 16,
    // subsequent warm scan 4. Drift: cold 12, rejected warm 4, recovery 4.
    // A failed file page prevents its trailing detail and final inventory.
    let observed = counts.lock().unwrap().clone();
    assert_eq!(
        observed,
        BTreeMap::from([
            ("guard".into(), 20),
            ("guard-drift".into(), 20),
            ("guard-failure".into(), 9),
            ("guard-independent".into(), 24),
            ("guard-fork".into(), 2),
            ("guard-transfer".into(), 4),
            ("scout-batch".into(), 10),
            ("scout-drift".into(), 10),
            ("scout-failure".into(), 10),
            ("scout-single".into(), 18),
        ])
    );
    let observed_routes = routes.lock().unwrap().clone();
    assert_eq!(
        observed_routes,
        BTreeMap::from([
            ("guard:detail".into(), 4),
            ("guard:files".into(), 4),
            ("guard:inventory".into(), 12),
            ("guard-drift:detail".into(), 4),
            ("guard-drift:files".into(), 4),
            ("guard-drift:inventory".into(), 12),
            ("guard-failure:detail".into(), 3),
            ("guard-failure:files".into(), 4),
            ("guard-failure:inventory".into(), 2),
            ("guard-independent:detail".into(), 8),
            ("guard-independent:files".into(), 8),
            ("guard-independent:inventory".into(), 8),
            ("guard-fork:inventory".into(), 2),
            ("guard-transfer:inventory".into(), 2),
            ("guard-transfer:detail".into(), 2),
            ("scout-batch:inventory".into(), 4),
            ("scout-batch:timeline".into(), 6),
            ("scout-drift:inventory".into(), 4),
            ("scout-drift:timeline".into(), 6),
            ("scout-failure:inventory".into(), 4),
            ("scout-failure:timeline".into(), 6),
            ("scout-single:inventory".into(), 12),
            ("scout-single:timeline".into(), 6),
        ])
    );
    // Write directly to stderr, as in E2E timing, so libtest cannot hide
    // successful acceptance evidence. The keys are synthetic fixture labels.
    writeln!(
        std::io::stderr().lock(),
        "real gh loopback HTTP counts: {observed:?}; routes: {observed_routes:?}"
    )
    .unwrap();
    cleanup.cleanup().unwrap();
}
