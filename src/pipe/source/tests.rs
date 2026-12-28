use super::*;
use crate::{coordination::tests::two_installations, test_support::TempDirGuard};

const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TOPIC: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const OTHER: &str = "cccccccccccccccccccccccccccccccccccccccc";
const URL: &str = "https://github.com/croquete1/r.git";

fn job(kind: &str) -> Job {
    let mut j = Job::of(
        json!({"id":33,"repo":"croquete1/r","kind":kind,"st":"ready","title":"A change","d":{"h":"test"}}),
    );
    if matches!(kind, "review" | "rebase" | "mergecheck") {
        j.pr = Some(7);
        j.d["head"] = json!(j.repo);
        j.d["branch"] = json!("work/change");
        match kind {
            "review" => j.d["source_head"] = json!(TOPIC),
            "rebase" => {
                j.d["watcher_observed_head"] = json!(TOPIC);
                j.d["steward_rebase_base_ref"] = json!("main");
                j.d["steward_rebase_base_sha"] = json!(BASE);
            }
            _ => {
                j.d["expected_head"] = json!(TOPIC);
                j.d["expected_base"] = json!(BASE);
            }
        }
    }
    j
}

fn result() -> Verified {
    Verified {
        snapshot: Snapshot {
            base: Head {
                branch: "main".into(),
                sha: BASE.into(),
            },
            topic: Some(Head {
                branch: "work/change".into(),
                sha: TOPIC.into(),
            }),
        },
        pull: Some(json!({"number":7,"state":"open","merged":false,"draft":false})),
    }
}

#[test]
fn approved_job_and_exact_receipt_are_required_at_resume() {
    for kind in ["fix", "hunt", "review", "rebase", "mergecheck"] {
        let mut j = job(kind);
        let source = validate(&j, result()).unwrap();
        let topic = j.pr.is_some();
        let expected = if topic { TOPIC } else { BASE };
        let branch = if topic { j.s("branch") } else { bslug(&j) };
        assert_eq!(selected(&source).sha, expected);
        j.d["mn"] = json!("main");
        j.d["base"] = json!(expected);
        j.d["br"] = json!(branch);
        if topic {
            j.d["old"] = json!(expected);
        }
        assert!(validate(&j, result()).is_err());
        j.d["private_source"] = json!(source);
        assert!(validate(&j, result()).is_ok());
        let mut next = result();
        next.snapshot.base.sha = OTHER.into();
        assert!(validate(&j, next).is_err());
        if topic {
            let mut other = result();
            other.snapshot.topic.as_mut().unwrap().sha = OTHER.into();
            assert!(validate(&j, other).is_err());
            for field in ["branch", "head", "old"] {
                let mut altered = j.clone();
                altered.d[field] = json!(OTHER);
                assert!(validate(&altered, result()).is_err());
            }
        }
        for field in ["mn", "base", "br", "private_source"] {
            let mut altered = j.clone();
            altered.d[field] = json!(OTHER);
            assert!(validate(&altered, result()).is_err());
        }
        j.d["private_source"]["unexpected"] = json!(true);
        assert!(validate(&j, result()).is_err());
    }
}

#[test]
fn refuses_unpinned_actions_commit_overrides_and_pr_requests() {
    let mut j = job("fix");
    j.d["actions"] = json!({"branch":"main","sha":BASE});
    j.d["at"] = json!(BASE);
    assert!(validate(&j, result()).is_ok());
    for name in [
        json!("origin/main"),
        json!(OTHER),
        json!(false),
        Value::Null,
    ] {
        j.d["at"] = name;
        assert!(validate(&j, result()).is_err());
    }
    j.d["at"] = json!("");
    j.d["actions"]["sha"] = json!(OTHER);
    assert!(validate(&j, result()).is_err());
    for kind in ["review", "rebase", "mergecheck"] {
        let mut j = job(kind);
        let mut closed = result();
        closed.pull.as_mut().unwrap()["state"] = json!("closed");
        assert!(validate(&j, closed).is_err());
        j.d.as_object_mut()
            .unwrap()
            .retain(|k, _| matches!(k.as_str(), "head" | "branch"));
        assert!(validate(&j, result()).is_err());
    }
}

#[test]
fn private_git_transport_requires_exact_named_refs_and_a_matching_lease() {
    let repo = "croquete1/r";
    let base = "refs/heads/main";
    let branch = "refs/heads/fix/change";
    let creation = format!("--force-with-lease={branch}:");
    let update = format!("{creation}{BASE}");
    let candidate = format!("{TOPIC}:{branch}");
    assert!(remote(repo, &["ls-remote", "--refs", URL, base]));
    assert!(remote(repo, &["ls-remote", "--refs", URL, base, branch]));
    assert!(!remote(repo, &["ls-remote", "--refs", URL, base, base]));
    for lease in [&creation, &update] {
        assert!(remote(repo, &["push", "-q", lease, URL, &candidate]));
    }
    for bad in [
        "refs/heads/*",
        "--tags",
        "refs/heads/../elsewhere",
        "refs/tags/main",
        "refs/heads/",
    ] {
        assert!(!remote(repo, &["ls-remote", "--refs", URL, bad]));
        assert!(!remote(repo, &["ls-remote", "--refs", URL, base, bad]));
        assert!(!remote(
            repo,
            &[
                "push",
                "-q",
                &format!("--force-with-lease={bad}:"),
                URL,
                &format!("{TOPIC}:{bad}")
            ]
        ));
    }
    for lease in [
        "--force",
        "--force-with-lease",
        "--force-with-lease=refs/heads/main:",
        "--force-with-lease=refs/heads/fix/change:truncated",
    ] {
        assert!(!remote(repo, &["push", "-q", lease, URL, &candidate]));
    }
    for src in ["", "HEAD", "+HEAD", "refs/heads/main"] {
        assert!(!remote(
            repo,
            &["push", "-q", &creation, URL, &format!("{src}:{branch}")]
        ));
    }
}

#[test]
fn only_the_exact_github_url_branch_and_oid_reach_git() {
    let j = job("fix");
    let base = result().snapshot.base;
    let dst = "refs/remotes/origin/main";
    let spec = fetch(&j, URL, "main", dst, &base).unwrap();
    assert_eq!(spec, format!("+{BASE}:refs/ao/in/33"));
    let valid = |url: &str, what: &str| {
        remote(
            &j.repo,
            &[
                "fetch",
                "-q",
                "--no-tags",
                "--no-recurse-submodules",
                "--no-write-fetch-head",
                "--",
                url,
                what,
            ],
        )
    };
    assert!(valid(URL, &spec));
    for url in [
        "https://github.com/croquete1/q.git",
        "https://github.com@invalid.example/croquete1/r.git",
        "git@github.com:croquete1/r.git",
        "file:///tmp/other",
    ] {
        assert!(fetch(&j, url, "main", dst, &base).is_err());
        assert!(!valid(url, &spec));
    }
    assert!(fetch(&j, URL, "feature", dst, &base).is_err());
    assert!(fetch(&j, URL, "main", "refs/heads/main", &base).is_err());
    assert!(!valid(URL, "+refs/heads/main:refs/ao/in/33"));
    assert!(checkout("--orphan", BASE).is_err());
    assert!(check(OTHER, Some(&base)).is_err());
    assert!(check(BASE, Some(&base)).is_ok());
}

async fn git_at(dir: &std::path::Path, args: &[&str]) -> String {
    let mut req = request(true, 30, vec![]);
    req.cwd = Some(dir.to_path_buf());
    let out = crate::sh::run(
        &crate::sh::tool("git"),
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
        req,
    )
    .await;
    assert_eq!(out.c, 0, "{}", out.e);
    out.o.trim().to_owned()
}

#[tokio::test]
async fn real_fetch_after_branch_advance_imports_only_the_approved_object() {
    use crate::pipe::{lg, mir};
    let ((mut a, _), _) = two_installations();
    let dir = std::env::temp_dir().join(format!(
        "ao-private-source-{}",
        hex::encode(rand::random::<[u8; 16]>())
    ));
    std::fs::create_dir(&dir).unwrap();
    let guard = TempDirGuard::new(dir.clone());
    std::sync::Arc::get_mut(&mut a).unwrap().dd = dir.clone();
    let j = job("fix");
    let root = dir.join("origin");
    std::fs::create_dir(&root).unwrap();
    git_at(&root, &["init", "-q", "-b", "main"]).await;
    let commit = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "fixture",
    ];
    let template = "PULL_REQUEST_TEMPLATE.md";
    std::fs::write(root.join(template), b"Approved template\n").unwrap();
    git_at(&root, &["-c", "core.autocrlf=false", "add", template]).await;
    git_at(&root, &commit).await;
    let first = git_at(&root, &["rev-parse", "HEAD"]).await;
    let base = Head {
        branch: "main".into(),
        sha: first.clone(),
    };
    let spec = fetch(&j, URL, "main", "refs/remotes/origin/main", &base).unwrap();
    std::fs::write(root.join("later"), b"later").unwrap();
    std::fs::write(root.join(template), b"Changed template\n").unwrap();
    git_at(
        &root,
        &["-c", "core.autocrlf=false", "add", "later", template],
    )
    .await;
    git_at(&root, &commit).await;
    let second = git_at(&root, &["rev-parse", "HEAD"]).await;
    assert_ne!(first, second);
    // Only the transport is local. The refspec, operator mirror and Git
    // process are the same as the ones used for a private checkout.
    let transfer = lg(
        &a,
        &j.repo,
        &[
            "fetch",
            "-q",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--",
            root.to_str().unwrap(),
            &spec,
        ],
        false,
        60,
    )
    .await;
    assert_eq!(transfer.c, 0, "{}", transfer.e);
    let mirror = mir(&a, &j.repo);
    assert_eq!(
        git_at(&mirror, &["rev-parse", "refs/ao/in/33"]).await,
        first
    );
    assert_ne!(
        lg(&a, &j.repo, &["cat-file", "-e", &second], false, 30)
            .await
            .c,
        0
    );
    assert!(!mirror.join("FETCH_HEAD").exists());
    assert_eq!(
        crate::pipe::templates::at(&a, &j.repo, &first)
            .await
            .unwrap()
            .as_deref(),
        Some("Approved template\n")
    );
    assert!(crate::pipe::templates::at(&a, &j.repo, &second)
        .await
        .is_err());
    let git = crate::sh::HostTool::Git.resolve(true).unwrap();
    assert!(validate_mirror(&mirror, &git).await);
    git_at(
        &mirror,
        &[
            "config",
            "url.https://invalid.example/.insteadOf",
            "https://github.com/",
        ],
    )
    .await;
    assert!(!validate_mirror(&mirror, &git).await);
    assert_ne!(
        lg(&a, &j.repo, &["rev-parse", "refs/ao/in/33"], false, 30)
            .await
            .c,
        0
    );
    guard.cleanup().unwrap();
}

#[test]
fn checkouts_rollback_if_approval_rotates_during_checkpoint() {
    use crate::{pa, pipe::persist_worker_checkpoint};
    let ((mut a, g), _) = two_installations();
    crate::sh::private::tests::configure(&mut a, "docker", None);
    let db = &a.db;
    let id = db.jnew(
        &g.full,
        1,
        "fix",
        "First",
        "",
        "ready",
        "",
        json!({"h":"docker"}),
        None,
        0.0,
    );
    let mut j = db.jg(id).unwrap();
    let source = validate(&j, result()).unwrap();
    let scope = crate::sh::private::reserve(&a, &j, &g).unwrap();
    let next = json!({"h":"docker","private_worker":scope,"private_source":source,"private_grant":g.evidence(),
        "mn":"main","br":bslug(&j),"base":BASE});
    db.0.lock()
        .unwrap()
        .execute_batch(
            "create trigger revoke_at_checkout after update of d on jobs
       begin update rp set ci='replacement'; end;",
        )
        .unwrap();
    assert!(persist_worker_checkpoint(&a, &mut j, next.clone(), None).is_err());
    assert!(g.current(db, Some(id)));
    assert!(db.jg(id).unwrap().d.get("private_source").is_none());
    db.0.lock()
        .unwrap()
        .execute_batch("drop trigger revoke_at_checkout")
        .unwrap();
    persist_worker_checkpoint(&a, &mut j, next.clone(), None).unwrap();
    assert!(g.source_current(&j));
    let mut bad = next.clone();
    bad["private_source"]["base"]["sha"] = json!(OTHER);
    assert!(persist_worker_checkpoint(&a, &mut j, bad, None).is_err());
    assert_eq!(db.jg(id).unwrap().d, next);
    db.run("update rp set ci='changed'", pa![]);
    let replacement = Grant::read(db, &j.repo, Some(id)).unwrap();
    assert!(!replacement.source_current(&j));
    assert!(persist_worker_checkpoint(&a, &mut j, next, None).is_err());
}
