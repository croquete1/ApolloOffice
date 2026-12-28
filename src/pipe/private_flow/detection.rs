//! Real repository command handler with scoped, offline GitHub transports.
use super::*;
use crate::web::repository_for_test as post;
use axum::http::StatusCode;

mod authorization;
mod closures;
mod merges;
mod receipts;
mod reviews;
mod settings;

fn change(a: &Ax, after: &'static str, sql: &'static str) {
    record(|r| r.change = Some((after, a.clone(), sql)));
}

fn object(path: &str, value: Value) {
    record(|r| r.objects.insert(path.into(), value));
}

#[derive(Default)]
pub(super) struct Record {
    pub(super) auth_requests: usize,
    pub(super) cli_reads: usize,
    merge_app: Option<Ax>,
    puts: usize,
    cli_puts: usize,
    lose_merge_response: bool,
    reads: RefCell<Vec<String>>,
    objects: std::collections::BTreeMap<String, Value>,
    change: Option<(&'static str, Ax, &'static str)>,
    substitute: Option<(&'static str, usize, Value)>,
    lose_closure_response: bool,
    revoke: Option<Ax>,
    logout: Option<Ax>,
    disconnect: Option<tokio::sync::watch::Sender<bool>>,
    moved: bool,
}

impl Record {
    pub(super) fn read(&self, fixture: &Fixture, path: &str) -> Option<Value> {
        self.reads.borrow_mut().push(path.into());
        if let Some((target, first, value)) = &self.substitute {
            if path == *target
                && self.reads.borrow().iter().filter(|p| *p == target).count() >= *first
            {
                return Some(value.clone());
            }
        }
        if let Some((after, app, sql)) = &self.change {
            if path == *after && self.reads.borrow().iter().filter(|p| *p == after).count() == 1 {
                app.db.0.lock().unwrap().execute_batch(sql).unwrap();
            }
        }
        if path == "repos/croquete1/r" {
            if let Some(app) = &self.logout {
                crate::session::revoke_all(&app.db).unwrap();
            }
        }
        if path.contains("/git/trees/") {
            if let Some(signal) = &self.disconnect {
                signal.send(false).unwrap();
            }
            if let Some(app) = &self.revoke {
                app.db
                    .0
                    .lock()
                    .unwrap()
                    .execute_batch("update rp set on_=0")
                    .unwrap();
            }
        }
        if self.moved
            && self
                .reads
                .borrow()
                .iter()
                .any(|p| p.contains("/git/blobs/"))
        {
            let sha = "b".repeat(40);
            if path == "repos/croquete1/r/branches/main" {
                return Some(json!({"name":"main","commit":{
                    "sha":sha,"parents":[{"sha":fixture.base}],"author":fixture.actor(),
                    "committer":fixture.actor(),"commit":{"message":"later"},
                    "url":format!("https://api.github.com/repos/{REPO}/commits/{sha}")}}));
            }
            if path == format!("repos/{REPO}/commits/{sha}/pulls?per_page=100") {
                return Some(json!([]));
            }
            if path.starts_with("repos/croquete1/r/activity?") {
                return Some(
                    json!([{"id":95,"actor":fixture.actor(),"ref":"refs/heads/main",
                    "before":fixture.base,"after":sha,"activity_type":"push"}]),
                );
            }
        }
        match path {
            "repos/croquete1/r/contents/" => Some(json!([{"name":"Cargo.toml"}])),
            _ => self.objects.get(path).cloned(),
        }
    }

    // Let Git name the actual files and trees. Do not copy the production
    // encoder into the tests or derive expected IDs from it.
    fn project(f: &mut Fixture, files: &[(&str, &str)]) {
        use base64::Engine;
        let repo = &f.repo;
        git(repo, &["config", "core.autocrlf", "false"]);
        git(repo, &["rm", "--quiet", "value"]);
        for (path, text) in files {
            let path = repo.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        git(repo, &["add", "--all"]);
        git(repo, &["commit", "--amend", "--no-edit", "--quiet"]);
        f.base = git(repo, &["rev-parse", "HEAD"]);
        let tree = git(repo, &["rev-parse", "HEAD^{tree}"]);
        let commit = format!("repos/{REPO}/git/commits/{}", f.base);
        let prefix = "https://api.github.com";
        let record = f.detection.as_mut().unwrap();
        record.objects.insert(
            commit.clone(),
            json!({
                "sha":f.base,"url":format!("{prefix}/{commit}"),
                "tree":{"sha":tree,"url":format!("{prefix}/repos/{REPO}/git/trees/{tree}")}
            }),
        );
        let mut todo = vec![tree];
        while let Some(sha) = todo.pop() {
            let mut rows = Vec::new();
            for entry in git_output(repo, &["ls-tree", "-z", &sha]).split_terminator('\0') {
                let (data, name) = entry.split_once('\t').unwrap();
                let fields = data.split_whitespace().collect::<Vec<_>>();
                let [mode, kind, id] = fields.as_slice() else {
                    panic!("unexpected tree row")
                };
                let path = format!("repos/{REPO}/git/{kind}s/{id}");
                let url = format!("{prefix}/{path}");
                let mut row = json!({"sha":id,"type":kind,"mode":mode,"url":url,"path":name});
                if *kind == "tree" {
                    todo.push((*id).into());
                } else {
                    let content = git_output(repo, &["cat-file", "blob", id]);
                    row["size"] = json!(content.len());
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&content);
                    record.objects.insert(
                        path,
                        json!({"sha":id,"url":url,"size":content.len(),
                        "content":if encoded.is_empty() {encoded} else {format!("{encoded}\n")},"encoding":"base64"}),
                    );
                }
                rows.push(row);
            }
            let path = format!("repos/{REPO}/git/trees/{sha}");
            record.objects.insert(
                path.clone(),
                json!({"sha":sha,"url":format!("{prefix}/{path}"),"tree":rows,"truncated":false}),
            );
        }
    }
}

fn history() -> Vec<String> {
    REMOTE_IO.with(|remote| {
        std::mem::take(
            &mut *remote
                .borrow()
                .detection
                .as_ref()
                .unwrap()
                .reads
                .borrow_mut(),
        )
    })
}

fn app() -> (Ax, crate::test_support::TempDirGuard, RefCell<Fixture>) {
    let ((mut a, _), _) = crate::coordination::tests::two_installations();
    let (path, guard) = crate::test_support::protected_directory();
    std::sync::Arc::get_mut(&mut a).unwrap().dd = path;
    let mut fixture = Fixture::new(&a);
    fixture.detection = Some(Record::default());
    (a, guard, RefCell::new(fixture))
}

#[tokio::test]
async fn adding_a_paused_private_repository_only_reads_identity() {
    let (a, _guard, remote) = app();
    a.db.0
        .lock()
        .unwrap()
        .execute_batch("delete from rp; delete from repository_bindings;")
        .unwrap();
    REMOTE_IO.scope(remote, async {
        let (status, body) = post(&a, json!({"op":"add","full":REPO})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(history(), ["user","repos/croquete1/r"]);
        assert_eq!(body["ci"], "");
        assert_eq!(body["setup"], "");
        assert_eq!(body["cfg"]["repos"][0]["on_"], 0);
        assert_eq!(a.db.n("select count(*) from repository_bindings where repository_id=42 and owner_id=16768315 and approved=0",pa![]),1);
        assert!(crate::repository::Grant::read(&a.db,REPO,None).is_err());
    }).await;
}

#[tokio::test]
async fn private_read_permissions_require_this_installation_owner_and_current_quota() {
    let (a, _guard, remote) = app();
    let sql = |statement: &str| a.db.0.lock().unwrap().execute_batch(statement).unwrap();
    REMOTE_IO
        .scope(remote, async {
            let body = request(&a);
            let add = json!({"op":"add","full":REPO});
            for name in [
                "other/r",
                "croquete1/ApolloOffice-coordination",
                "croquete1/unregistered",
            ] {
                let mut query = body.clone();
                query["full"] = json!(name);
                assert_eq!(post(&a, query).await.0, StatusCode::FORBIDDEN);
            }
            crate::actions::pause(&a.db, crate::db::now() + 60_000).unwrap();
            for row in [body.clone(), add.clone()] {
                assert_eq!(post(&a, row).await.0, StatusCode::FORBIDDEN);
            }
            sql("delete from actions_quota");
            assert_eq!(record(|r| r.auth_requests), 0);
            assert!(history().is_empty());
            record(|r| {
                r.objects
                    .insert("user".into(), json!({"id":33,"login":"croquete1"}))
            });
            assert_eq!(post(&a, add.clone()).await.0, StatusCode::FORBIDDEN);
            assert_eq!(history(), ["user"]);
            assert_eq!(record(|r| r.auth_requests), 1);
            record(|r| r.objects.clear());
            sql("update private_installation set instance=lower(hex(randomblob(16)))");
            for row in [body, add] {
                assert_eq!(post(&a, row).await.0, StatusCode::FORBIDDEN);
            }
            assert_eq!(record(|r| r.auth_requests), 1);
            assert!(history().is_empty());
            assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
        })
        .await;
}

async fn detect_project(files: &[(&str, &str)]) -> (StatusCode, Value, Vec<String>) {
    let (a, _guard, remote) = app();
    Record::project(&mut remote.borrow_mut(), files);
    REMOTE_IO
        .scope(remote, async {
            let (status, result) = post(&a, request(&a)).await;
            assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
            (status, result, history())
        })
        .await
}

#[tokio::test]
async fn detection_reads_only_configuration_required_for_the_selected_tool() {
    // The dot and hyphen exercise Git's ordering of a directory and an
    // unrelated file sharing its prefix. Neither file names nor scripts run.
    let (status,python,calls)=detect_project(&[
        ("pyproject.toml",""),
        ("tool/requirements-test.txt","pytest"),
        (".github-note","unused"),
        (".github/workflows/ci.yml","  - uses: actions/setup-python@v6\n    with:\n      python-version: '3.13'\n  - run: never-import-this\n"),
    ]).await;
    assert_eq!(status, StatusCode::OK);
    let setup = python["setup"].as_str().unwrap();
    assert!(setup.contains("--python 3.13 .venv"));
    assert!(setup.ends_with("pip install -q -r tool/requirements-test.txt -e ."));
    assert!(!python.to_string().contains("never-import"));
    assert_eq!(blob_reads(&calls).len(), 1);
    assert_eq!(
        calls.iter().filter(|s| s.contains("/git/trees/")).count(),
        4
    );

    let (status, rust, calls) = detect_project(&[
        ("Cargo.toml", "[workspace]"),
        (".cargo/config.toml", "[alias]\nxtask = 'run'\n"),
        ("package.json", "unused"),
    ])
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(rust["ci"], "cargo xtask ci");
    assert_eq!(blob_reads(&calls).len(), 1);

    let (status, go, calls) = detect_project(&[
        ("go.mod", "module example"),
        ("pyproject.toml", ""),
        ("tool/requirements-test.txt", "ignored"),
    ])
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(go["ci"], "go test ./...");
    assert!(blob_reads(&calls).is_empty());
    assert_eq!(
        calls.iter().filter(|s| s.contains("/git/trees/")).count(),
        1
    );
}

#[tokio::test]
async fn detection_refuses_ambiguous_manifests_and_partial_workflow_inventories() {
    let (status, result, calls) = detect_project(&[
        (
            "package.json",
            r#"{"scripts":{},"scripts":{"test":"conflicting"}}"#,
        ),
        ("Makefile", "test:\n\tnever-import"),
    ])
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(result.get("ci").is_none());
    assert_eq!(blob_reads(&calls).len(), 1);
    let (status, result, calls) = detect_project(&[
        ("pyproject.toml", ""),
        (".github/workflows/one.yml", ""),
        (".github/workflows/two.yaml", ""),
        (".github/workflows/three.yml", ""),
        (".github/workflows/four.yml", ""),
        (".github/workflows/five.yml", ""),
    ])
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(result.get("ci").is_none());
    assert!(calls.last().unwrap().contains("/git/trees/"));
    assert!(blob_reads(&calls).is_empty());
}

fn blob_reads(calls: &[String]) -> Vec<&str> {
    calls
        .iter()
        .map(String::as_str)
        .filter(|p| p.contains("/git/blobs/"))
        .collect()
}

#[tokio::test]
async fn detection_requires_complete_matching_git_objects_before_returning_suggestions() {
    use base64::Engine;
    let (a, _guard, remote) = app();
    Record::project(&mut remote.borrow_mut(), NODE_FILES);
    let query = request(&a);
    let commit = format!("repos/{REPO}/git/commits/{}", remote.borrow().base);
    REMOTE_IO
        .scope(remote, async {
            let saved = record(|r| r.objects.clone());
            let tree = format!(
                "repos/{REPO}/git/trees/{}",
                saved[&commit]["tree"]["sha"].as_str().unwrap()
            );
            let entries = saved[&tree]["tree"].as_array().unwrap();
            assert_eq!(entries[1]["path"], "package.json");
            let blob = format!(
                "repos/{REPO}/git/blobs/{}",
                entries[1]["sha"].as_str().unwrap()
            );
            let elsewhere = json!("https://api.github.com/repos/croquete1/another");
            let changed = NODE_FILES[0].1.replace("run-private", "Run-private");
            assert_ne!(changed, NODE_FILES[0].1);
            assert_eq!(changed.len(), NODE_FILES[0].1.len());
            let encoded = base64::engine::general_purpose::STANDARD.encode(changed);
            let mut duplicate = entries.clone();
            duplicate[2] = duplicate[1].clone();
            for (path, pointer, replacement) in [
                (&commit, "/sha", json!("1".repeat(40))),
                (&commit, "/url", elsewhere.clone()),
                (&commit, "/tree/url", elsewhere.clone()),
                (&tree, "/truncated", json!(true)),
                (&tree, "/truncated", Value::Null),
                (&tree, "/url", elsewhere.clone()),
                (&tree, "/tree", json!(duplicate)),
                (&tree, "/tree", json!(entries[..2])),
                (&tree, "/tree/2/path", json!("unexpected")),
                (&tree, "/tree/1/size", json!(1_048_577)),
                (&tree, "/tree/1/url", elsewhere.clone()),
                (&blob, "/url", elsewhere),
                (&blob, "/sha", json!("2".repeat(40))),
                (&blob, "/encoding", json!("utf8")),
                (&blob, "/size", json!(NODE_FILES[0].1.len() + 1)),
                (&blob, "/content", json!("!".repeat(encoded.len()))),
                (&blob, "/content", json!(encoded)),
            ] {
                record(|r| {
                    r.objects = saved.clone();
                    *r.objects
                        .get_mut(path)
                        .unwrap()
                        .pointer_mut(pointer)
                        .unwrap() = replacement;
                });
                let (status, result) = post(&a, query.clone()).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{path}{pointer}");
                assert!(result.get("ci").is_none() && result.get("setup").is_none());
                let calls = history();
                assert_eq!(calls.last(), Some(path), "{pointer}");
                assert_eq!(blob_reads(&calls).len(), usize::from(path == &blob));
            }
            record(|r| r.objects = saved);
            assert_eq!(post(&a, query).await.1["ci"], "npm test");
            assert_eq!(blob_reads(&history()), [blob.as_str()]);
        })
        .await;
}

#[tokio::test]
async fn detection_requires_explicit_read_consent_for_the_saved_repository() {
    let (a, _guard, remote) = app();
    REMOTE_IO
        .scope(remote, async {
            for data in [
                json!({"op":"detect","full":REPO}),
                json!({"op":"detect","full":REPO,"access":"read_once","generation":"0".repeat(32)}),
                json!({"op":"detect","full":REPO,"access":"read_once","generation":true}),
            ] {
                let (status, _) = post(&a, data).await;
                assert_eq!(history(), Vec::<String>::new());
                assert_eq!(record(|r| r.auth_requests), 0);
                assert_eq!(status, StatusCode::FORBIDDEN);
            }
        })
        .await;
}

fn request(a: &Ax) -> Value {
    let generation = crate::repository::observe(&a.db.0.lock().unwrap(), REPO).unwrap();
    json!({"op":"detect","full":REPO,"access":"read_once","generation":generation})
}

fn record<T>(operation: impl FnOnce(&mut Record) -> T) -> T {
    REMOTE_IO.with(|remote| operation(remote.borrow_mut().detection.as_mut().unwrap()))
}

fn assert_paused(a: &Ax) {
    assert_eq!(
        a.db.n(
            "select count(*) from rp where on_=0 and ci='' and setup=''",
            pa![]
        ),
        1
    );
    assert_eq!(
        a.db.n(
            "select count(*) from repository_bindings where approved<>0",
            pa![]
        ),
        0
    );
    assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
    assert!(crate::repository::Grant::read(&a.db, REPO, None).is_err());
    crate::coordination::tests::assert_offline(a);
}

const NODE_FILES: &[(&str, &str)] = &[
    (
        "package.json",
        r#"{"scripts":{"test":"run-private-project"}}"#,
    ),
    ("package-lock.json", "{}"),
    ("unrelated", "not configuration"),
];

#[tokio::test]
async fn paused_suggestions_check_exact_source_without_activating_or_saving() {
    let (a, _guard, remote) = app();
    Record::project(&mut remote.borrow_mut(), NODE_FILES);
    let base = remote.borrow().base.clone();
    a.db.0
        .lock()
        .unwrap()
        .execute_batch("update rp set on_=0,ci='',setup=''; delete from repository_bindings;")
        .unwrap();
    REMOTE_IO
        .scope(remote, async {
            let first = request(&a);
            let (status, response) = post(&a, first.clone()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(history(), ["user", "repos/croquete1/r"]);
            assert_paused(&a);
            // A retry after losing the response must still be metadata-only.
            let repeated = post(&a, first.clone()).await;
            assert!(
                history().is_empty(),
                "retried metadata request started an inventory"
            );
            assert_eq!(repeated.0, StatusCode::FORBIDDEN);
            assert_eq!(record(|r| r.auth_requests), 1);
            let body = request(&a);
            assert_ne!(body["generation"], first["generation"]);
            assert_eq!(
                response,
                json!({"identity_only":true, "generation":body["generation"]})
            );
            let (status, result) = post(&a, body.clone()).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(
                result,
                json!({"ci":"npm test","setup":"npm ci","source_sha":base})
            );
            let calls = history();
            assert_eq!(calls.iter().filter(|p| p.as_str() == "user").count(), 2);
            assert_eq!(
                calls.iter().filter(|p| p.contains("/git/blobs/")).count(),
                1
            );
            assert!(!calls.iter().any(|p| p.contains("/contents/")));
            assert_paused(&a);
            REMOTE_IO.with(|f| f.borrow_mut().stale = true);
            assert_eq!(post(&a, body.clone()).await.0, StatusCode::FORBIDDEN);
            assert!(!history().iter().any(|p| p.contains("/git/")));
            REMOTE_IO.with(|f| f.borrow_mut().stale = false);
            record(|r| r.moved = true);
            assert_eq!(post(&a, body.clone()).await.0, StatusCode::FORBIDDEN);
            let calls = history();
            assert!(calls.iter().any(|p| p.contains("/git/blobs/")));
            assert!(calls.last().unwrap().contains("/activity?"));
            record(|r| r.moved = false);
            assert_eq!(post(&a, body).await.1, result);
            assert_paused(&a);
        })
        .await;
}

#[tokio::test]
async fn legacy_registration_commits_identity_and_generation_together() {
    let (a, _guard, remote) = app();
    let sql = |statement: &str| a.db.0.lock().unwrap().execute_batch(statement).unwrap();
    sql("update rp set on_=0,ci='',setup=''; delete from repository_bindings;");
    let body = request(&a);
    REMOTE_IO.scope(remote, async {
        for trigger in [
            "create trigger corrupt before update of merge_activation on rp begin select raise(ignore); end",
            "create trigger corrupt after update of merge_activation on rp begin update rp set merge_activation=old.merge_activation; end",
            "create trigger corrupt after update of merge_activation on rp begin update repository_bindings set approved=1; end",
            "create trigger corrupt after insert on repository_bindings begin update rp set setup='unexpected'; end",
        ] {
            sql(trigger);
            assert_eq!(post(&a,body.clone()).await.0,StatusCode::FORBIDDEN);
            assert_eq!(history(),["user","repos/croquete1/r"]);
            assert_eq!(request(&a),body);
            assert_eq!(a.db.n("select count(*) from repository_bindings",pa![]),0);
            assert_paused(&a);
            sql("drop trigger corrupt");
        }
        let (status,result)=post(&a,body.clone()).await;
        assert_eq!(status,StatusCode::OK);
        assert_eq!(result["identity_only"],true);
        assert_eq!(history(),["user","repos/croquete1/r"]);
        assert_ne!(request(&a),body);
        assert_paused(&a);
    }).await;
}

#[tokio::test]
async fn revoking_work_mid_inventory_stops_before_file_contents_and_requires_fresh_consent() {
    let (a, _guard, remote) = app();
    Record::project(&mut remote.borrow_mut(), NODE_FILES);
    REMOTE_IO
        .scope(remote, async {
            let original = request(&a);
            record(|r| r.revoke = Some(a.clone()));
            assert_eq!(post(&a, original.clone()).await.0, StatusCode::FORBIDDEN);
            assert!(history().last().unwrap().contains("/git/trees/"));
            record(|r| r.revoke = None);
            assert_eq!(post(&a, original).await.0, StatusCode::FORBIDDEN);
            assert!(history().is_empty());
            assert_eq!(post(&a, request(&a)).await.1["ci"], "npm test");
            assert!(history().iter().any(|p| p.contains("/git/blobs/")));
            assert_eq!(a.db.n("select count(*) from jobs", pa![]), 0);
            assert!(crate::repository::Grant::read(&a.db, REPO, None).is_err());
        })
        .await;
}

#[tokio::test]
async fn private_registration_rolls_back_ignored_or_changed_identity_and_never_adopts_recreated_repo(
) {
    let (a, _guard, remote) = app();
    a.db.0
        .lock()
        .unwrap()
        .execute_batch("delete from rp; delete from repository_bindings;")
        .unwrap();
    REMOTE_IO.scope(remote,async {
        let body=json!({"op":"add","full":REPO});
        for trigger in [
            "create trigger corrupt before insert on repository_bindings begin select raise(ignore); end",
            "create trigger corrupt after insert on repository_bindings begin update repository_bindings set repository_id=99; end",
            "create trigger corrupt after insert on repository_bindings begin update repository_bindings set approved=1; end",
            "create trigger corrupt after insert on repository_bindings begin update rp set ci='unexpected'; end",
        ] {
            a.db.0.lock().unwrap().execute_batch(trigger).unwrap();
            assert_eq!(post(&a,body.clone()).await.0,StatusCode::CONFLICT);
            assert_eq!(history(),["user","repos/croquete1/r"]);
            assert_eq!(a.db.n("select count(*) from rp",pa![]),0);
            assert_eq!(a.db.n("select count(*) from repository_bindings",pa![]),0);
            a.db.0.lock().unwrap().execute_batch("drop trigger corrupt").unwrap();
        }
        assert_eq!(post(&a,body.clone()).await.0,StatusCode::OK);
        assert_paused(&a);
        a.db.0.lock().unwrap().execute_batch("delete from rp; update repository_bindings set repository_id=99;").unwrap();
        assert_eq!(post(&a,body).await.0,StatusCode::CONFLICT);
        assert_eq!(a.db.n("select count(*) from rp",pa![]),0);
        assert_eq!(a.db.n("select count(*) from repository_bindings where repository_id=99 and approved=0",pa![]),1);
        assert!(!history().iter().any(|p|p.contains("/contents/") || p.contains("/git/")));
    }).await;
}
