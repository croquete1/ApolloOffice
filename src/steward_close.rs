//! Fecha apenas PRs próprias que foram claramente substituídas por uma PR já integrada.
//! A ação é opt-in por repositório e revalida o estado no GitHub imediatamente antes de fechar.
use crate::app::Ax;
use crate::pa;
use crate::sh::{gh_input, ghj};
mod receipt;
pub(crate) use receipt::reconcile;
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn author(pr: &Value) -> &str {
    pr["author"]["login"].as_str().unwrap_or("")
}

fn issue_refs(pr: &Value) -> BTreeSet<String> {
    crate::steward::issue_refs(pr)
}

fn valid_merged_replacement(
    pr: &Value,
    number: i64,
    repo: &str,
    login: &str,
    base: &str,
    issue: &str,
) -> bool {
    pr["number"].as_i64() == Some(number)
        && pr["state"] == "closed"
        && pr["merged"] == true
        && pr["merged_at"]
            .as_str()
            .is_some_and(|at| crate::clock::remote_time(at).is_ok())
        && pr["user"]["login"]
            .as_str()
            .is_some_and(|user| user.eq_ignore_ascii_case(login))
        && pr["base"]["ref"] == base
        && pr["base"]["repo"]["full_name"] == repo
        && issue_refs(pr).contains(issue)
}

fn valid_open_target(
    pr: &Value,
    number: i64,
    repo: &str,
    login: &str,
    base: &str,
    issues: &BTreeSet<String>,
) -> bool {
    pr["number"].as_i64() == Some(number)
        && pr["state"] == "open"
        && pr.get("merged_at").is_some_and(Value::is_null)
        && pr["merged"] == false
        && pr["user"]["login"]
            .as_str()
            .is_some_and(|user| user.eq_ignore_ascii_case(login))
        && pr["head"]["repo"]["owner"]["login"]
            .as_str()
            .is_some_and(|owner| owner.eq_ignore_ascii_case(login))
        && pr["base"]["ref"] == base
        && pr["base"]["repo"]["full_name"] == repo
        && issue_refs(pr).eq(issues)
}

const CLOSED_BY_QUERY: &str = "query=query($o:String!,$n:String!,$i:Int!){repository(owner:$o,name:$n){id nameWithOwner issue(number:$i){id number closed timelineItems(last:1,itemTypes:[CLOSED_EVENT]){pageInfo{hasNextPage} nodes{... on ClosedEvent{closer{__typename ... on PullRequest{id number merged repository{id nameWithOwner}}}}}}}}}";

/// Match the last event to the REST objects, including their global IDs.
/// A copied name or a number shared by two repositories is not proof.
fn closed_by_pr(response: &Value, repo: &str, issue: &Value, pr: &Value) -> bool {
    let repository = &response["data"]["repository"];
    let remote_issue = &repository["issue"];
    let timeline = &remote_issue["timelineItems"];
    let matches_node = |node: &Value, expected: &Value| {
        expected["node_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && node["id"] == id)
    };
    let same_repo = |node: &Value| {
        matches_node(node, &pr["base"]["repo"])
            && node["nameWithOwner"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(repo))
    };
    response.get("errors").is_none()
        && same_repo(repository)
        && matches_node(remote_issue, issue)
        && remote_issue["number"] == issue["number"]
        && remote_issue["closed"] == true
        && timeline["pageInfo"]["hasNextPage"] == false
        && timeline["nodes"].as_array().is_some_and(|events| {
            let [event] = events.as_slice() else {
                return false;
            };
            let closer = &event["closer"];
            closer["__typename"] == "PullRequest"
                && matches_node(closer, pr)
                && closer["number"] == pr["number"]
                && closer["merged"] == true
                && same_repo(&closer["repository"])
        })
}

/// A PR that resolves several issues is not superseded because one of them
/// was closed elsewhere: only single-issue PRs with a known HEAD qualify.
fn close_scope(candidate: &Value) -> Option<(BTreeSet<String>, String)> {
    let issues = issue_refs(candidate);
    let head = candidate["headRefOid"].as_str().filter(|h| !h.is_empty())?;
    (issues.len() == 1).then(|| (issues, head.to_string()))
}

/// Lê a política sem confundir falha SQLite com política desligada.
fn close_enabled(a: &Ax, repo: &str) -> Result<bool, String> {
    match a.db.try_n(
        "select coalesce((select steward_close from rp where full=? and on_=1),0)",
        pa![repo.to_string()],
    ) {
        Ok(1) => Ok(true),
        Ok(_) => Ok(false),
        Err(error) => Err(format!(
            "{repo}: política steward_close indisponível; nenhuma PR foi fechada: {error}"
        )),
    }
}

async fn post_comment(
    a: &Ax,
    grant: &crate::repository::Grant,
    intent: &receipt::Closure,
    closed: &Value,
) -> Result<(), String> {
    if !intent.confirmed(closed) || grant.private() != a.coordinator.is_some() {
        return Err("Closure changed before comment".into());
    }
    let at = closed["updated_at"]
        .as_str()
        .ok_or("Missing closure timestamp")?;
    let shared = intent.operation(grant, true)?;
    let mut prepared = None;
    let ready = shared
        .admit(
            a,
            async {
                if grant.private() {
                    let target = crate::origin::publication::Target::open(
                        a,
                        grant,
                        intent.number,
                        closed,
                        None,
                    )
                    .await?;
                    prepared = Some(target.prepare().await?);
                }
                Ok(true)
            },
            |dispatch| {
                let effect = dispatch.snapshot();
                let authorized = !a.hold("watcher")
                    && !a.drain.load(std::sync::atomic::Ordering::SeqCst)
                    && intent
                        .comment_authorized(dispatch, grant, at)
                        .map_err(|_| "Comment receipt unavailable")?;
                Ok(authorized.then_some(effect))
            },
        )
        .await?;
    let Some(effect) = ready else {
        return Err("Closure comment authorization changed".into());
    };
    match (prepared, effect.as_ref()) {
        (Some(comment), Some(effect)) => {
            comment
                .post(a, &shared, Some(effect), &intent.comment, |c| {
                    intent.comment_ready_in(c, grant, at)
                })
                .await?;
        }
        (None, None) if !grant.private() => post_standard_comment(grant, intent).await?,
        _ => return Err("Closure comment dispatch unavailable".into()),
    }
    shared.observed(a).await?;
    intent
        .comment_recorded(&a.db, at)
        .map_err(|_| "Closure comment receipt unavailable".into())
}

async fn post_standard_comment(
    grant: &crate::repository::Grant,
    intent: &receipt::Closure,
) -> Result<(), String> {
    let path = format!("repos/{}/issues/{}", grant.full, intent.number);
    let response = gh_input(
        &[
            "api",
            "-X",
            "POST",
            &format!("{path}/comments"),
            "--input",
            "-",
        ],
        60,
        Some(json!({"body":intent.comment}).to_string()),
    )
    .await
    .map_err(|_| "Closure comment delivery uncertain")?;
    let row = crate::codex_usage::unique_json(&response)
        .map_err(|_| "Invalid closure comment receipt")?;
    if !grant.owner(&row["user"])
        || row["body"] != intent.comment
        || row["issue_url"] != format!("https://api.github.com/{path}")
        || !row["id"].as_i64().is_some_and(|id| id > 0)
    {
        return Err("Unconfirmed closure comment identity".into());
    }
    Ok(())
}
/// Fecha no máximo uma PR por ciclo, para poder reconciliar novamente após cada alteração.
pub async fn run(a: &Ax, repo: &str, open: &[Value]) -> Result<(), String> {
    if a.hold("watcher") || !close_enabled(a, repo)? {
        return Ok(());
    }
    crate::steward::record_diagnostic(a, &format!("steward:close_error:{repo}"), &Value::Null);
    let login = crate::gh::login(a).await;
    if login.is_empty() {
        return Ok(());
    }
    let grant = crate::repository::Grant::read(&a.db, repo, None)?;
    let epoch = receipt::epoch(&a.db, repo).map_err(|_| "Closure authorization unavailable")?;
    let metadata = grant.verify(&a.db, None).await?;
    let base = metadata.default_branch.as_str();
    if base.is_empty()
        || !repo
            .split_once('/')
            .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(&login))
    {
        return Ok(());
    }

    let candidates: Vec<_> = open
        .iter()
        .filter(|pr| {
            author(pr).eq_ignore_ascii_case(&login)
                && pr["baseRefName"] == base
                && !issue_refs(pr).is_empty()
        })
        .collect();
    if candidates.is_empty() {
        return Ok(());
    }

    for candidate in candidates {
        if a.hold("watcher") {
            return Ok(());
        }
        let Some(number) = candidate["number"].as_i64().filter(|n| *n > 0) else {
            continue;
        };
        let Some((issue_set, head)) = close_scope(candidate) else {
            continue;
        };
        let head = head.as_str();
        let initial = grant.check_pr(&a.db, number).await?;
        if !valid_open_target(&initial, number, repo, &login, base, &issue_set)
            || initial["head"]["sha"] != head
            || !grant.current(&a.db, None)
        {
            continue;
        }
        for issue in &issue_set {
            let Some(issue_number) = issue
                .parse::<i64>()
                .ok()
                .filter(|n| *n > 0 && n.to_string() == *issue)
            else {
                continue;
            };
            let issue_data = ghj(&["api", &format!("repos/{repo}/issues/{issue}")], 40).await?;
            if !grant.remote_issue(&issue_data, issue_number) || issue_data["state"] != "closed" {
                continue;
            }
            // Targeted lookup per issue instead of a capped list of every
            // merged PR; every hit is revalidated through REST below.
            let merged = ghj(
                &[
                    "pr",
                    "list",
                    "-R",
                    repo,
                    "--state",
                    "merged",
                    "--author",
                    &login,
                    "--base",
                    base,
                    "--search",
                    &format!("{issue} in:title,body"),
                    "--limit",
                    "100",
                    "--json",
                    "number",
                ],
                90,
            )
            .await?;
            let Some(merged) = merged.as_array() else {
                return Err(format!(
                    "{repo}: lista de PRs integradas inválida; nenhuma PR foi fechada"
                ));
            };
            if merged.len() >= 100 {
                // Ambiguous search result: skip this candidate, keep the others.
                continue;
            }
            let mut selected = None;
            let mut checked = BTreeSet::new();
            for entry in merged {
                let n = entry["number"]
                    .as_i64()
                    .filter(|n| *n > 0 && *n != number)
                    .ok_or("Invalid replacement PR number")?;
                if !checked.insert(n) {
                    return Err("Duplicate replacement PR".into());
                }
                let candidate = grant.check_pr(&a.db, n).await?;
                if valid_merged_replacement(&candidate, n, repo, &login, base, issue)
                    && selected.replace(n).is_some()
                {
                    return Err("Multiple possible replacements".into());
                }
            }
            let Some(replacement_number) = selected else {
                continue;
            };

            // Revalida a PR substituta e a issue: a listagem pode estar desatualizada.
            let replacement_now = grant.check_pr(&a.db, replacement_number).await?;
            if !grant.owner(&replacement_now["merged_by"])
                || !valid_merged_replacement(
                    &replacement_now,
                    replacement_number,
                    repo,
                    &login,
                    base,
                    issue,
                )
            {
                continue;
            }
            let issue_now = ghj(&["api", &format!("repos/{repo}/issues/{issue}")], 40).await?;
            if !grant.remote_issue(&issue_now, issue_number) || issue_now["state"] != "closed" {
                continue;
            }

            // The issue must have been closed by this merged PR itself (GitHub
            // closing reference), not merely mention the same number.
            let (owner, name) = repo.split_once('/').unwrap_or(("", ""));
            let closers = ghj(
                &[
                    "api",
                    "graphql",
                    "-f",
                    CLOSED_BY_QUERY,
                    "-F",
                    &format!("o={owner}"),
                    "-F",
                    &format!("n={name}"),
                    "-F",
                    &format!("i={issue}"),
                ],
                40,
            )
            .await?;
            if !closed_by_pr(&closers, repo, &issue_now, &replacement_now) {
                continue;
            }

            // Última leitura do alvo e da configuração antes da alteração remota.
            if grant.verify(&a.db, None).await?.default_branch != base {
                return Err("Default branch changed before closure".into());
            }
            let target_now = grant.check_pr(&a.db, number).await?;
            if !valid_open_target(&target_now, number, repo, &login, base, &issue_set)
                || target_now["head"]["sha"].as_str() != Some(head)
                || a.hold("watcher")
                || !close_enabled(a, repo)?
                || !grant.current(&a.db, None)
            {
                continue;
            }

            let replacement_url = format!("https://github.com/{repo}/pull/{replacement_number}");
            let comment = if crate::pipe::rp(a, repo)["lang"] == "pt-PT" {
                format!(
                    "A fechar esta PR porque a issue #{issue} já foi fechada pela PR #{replacement_number}, integrada em `{base}`. PR que a substitui: {replacement_url}"
                )
            } else {
                format!(
                    "Closing this PR because issue #{issue} was closed by merged PR #{replacement_number} into `{base}`. Replacement PR: {replacement_url}"
                )
            };
            let intent = receipt::Closure {
                repo: repo.to_owned(),
                number,
                owner_id: grant.owner_id,
                repository_id: grant.repository_id,
                epoch: epoch.clone(),
                head: head.to_owned(),
                base: base.to_owned(),
                issue: issue_number,
                updated: target_now["updated_at"]
                    .as_str()
                    .ok_or("Missing PR snapshot")?
                    .to_owned(),
                replacement: replacement_number,
                comment: format!(
                    "{comment}\n\n<!-- apollo-office-closure:{:032x} -->",
                    rand::random::<u128>()
                ),
            };
            let shared = intent.operation(&grant, false)?;
            let ready = shared
                .admit(
                    a,
                    async {
                        if a.coordinator.is_some() {
                            if grant.verify(&a.db, None).await?.default_branch != base {
                                return Err("Default branch changed during coordination".into());
                            }
                            let current = grant.check_pr(&a.db, number).await?;
                            if !valid_open_target(&current, number, repo, &login, base, &issue_set)
                                || current["head"]["sha"] != intent.head
                                || current["updated_at"] != intent.updated
                            {
                                return Ok(false);
                            }
                        }
                        Ok(true)
                    },
                    |dispatch| {
                        if a.hold("watcher")
                            || a.drain.load(std::sync::atomic::Ordering::SeqCst)
                            || !intent
                                .reserve(dispatch, &grant)
                                .map_err(|_| "Closure reservation failed")?
                        {
                            return Ok(None);
                        }
                        Ok(Some(()))
                    },
                )
                .await?;
            if ready.is_none() {
                continue;
            }
            let receipt = ghj(
                &[
                    "api",
                    "-X",
                    "PATCH",
                    &format!("repos/{repo}/pulls/{number}"),
                    "-f",
                    "state=closed",
                ],
                60,
            )
            .await?;
            if !grant.pull_request(&receipt, number) || !intent.confirmed(&receipt) {
                return Err("PR closure response did not confirm the requested identity".into());
            }
            let closed = grant.check_pr(&a.db, number).await?;
            if !intent.confirmed(&closed) {
                return Err("Closure target changed during readback".into());
            }
            shared.observed(a).await?;
            let at = closed["updated_at"]
                .as_str()
                .ok_or("Missing closure timestamp")?;
            if !intent
                .finish(&a.db, &closed, Some(&grant))
                .map_err(|_| "Closure receipt unavailable. Verify GitHub before retrying.")?
            {
                return Err("Closure observed. No new comment authorized.".into());
            }
            if a.hold("watcher")
                || a.drain.load(std::sync::atomic::Ordering::SeqCst)
                || !intent.comment_pending(&a.db, &grant, at).unwrap_or(false)
            {
                return Err("Closure confirmed but comment authorization changed".into());
            }
            let comment_error = post_comment(a, &grant, &intent, &closed).await.err();
            let message = format!(
                "Fechada {repo}#{number}: substituída pela PR #{replacement_number} integrada; issue #{issue} fechada"
            );
            a.say("watcher", &message, None);
            a.note(
                "PR substituída fechada",
                &format!(
                    "{message}\n{}",
                    format_args!("https://github.com/{repo}/pull/{number}")
                ),
                3,
            );
            if let Some(error) = comment_error {
                crate::steward::record_diagnostic(
                    a,
                    &format!("steward:close_comment_error:{repo}#{number}"),
                    &json!({"error":crate::sh::head(&error,500)}),
                );
                a.say(
                    "watcher",
                    &format!(
                        "{repo}#{number} foi fechada, mas não foi possível publicar o comentário: {}",
                        crate::sh::head(&error, 200)
                    ),
                    None,
                );
            }
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn closure_writes_are_reserved_and_never_repeated_after_reopen() {
        use crate::db::Db;
        use crate::test_support::{
            approve_fixture, lock_provider_command_env, EnvVarGuard, TempDirGuard,
        };
        use std::{fs, os::unix::fs::PermissionsExt, sync::Arc};

        let _lock = lock_provider_command_env().await;
        for (case, expected, patches, posts) in [
            ("foreign", "", 0, 0),
            ("lost-patch", "observed", 1, 0),
            ("lost-post", "complete", 1, 1),
            ("success", "complete", 1, 1),
        ] {
            let root =
                std::env::temp_dir().join(format!("apollo-close-{:032x}", rand::random::<u128>()));
            fs::create_dir(&root).unwrap();
            let _clean = TempDirGuard::new(root.clone());
            let path = root.join("gh");
            fs::write(&path, include_str!("../tests/fixtures/steward-close-gh.py")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            let _cli = EnvVarGuard::set("APOLLO_OFFICE_GH", path.as_os_str());
            fs::write(root.join("case"), case).unwrap();
            let db_path = root.join("store.db");
            let db = Db::open(&db_path).unwrap();
            approve_fixture(&db);
            db.run("update rp set steward_close=1", pa![]);
            let head = "a".repeat(40);
            db.run("insert into prs(repo,num,st,upd,d) values('o/r',8,'open','2026-02-01T00:00:00Z',?)",
                pa![json!({"watcher_head":head}).to_string()]);
            let open = [
                json!({"number":8,"author":{"login":"o"},"body":"Closes #1","headRefOid":head,"baseRefName":"main"}),
            ];
            let app = |db| Arc::new(crate::app::App::new(db, root.clone(), 1, "x".into()));
            let a = app(db);
            let first = run(&a, "o/r", &open).await;
            assert_eq!(first.is_err(), case == "lost-patch", "{case}: {first:?}");
            drop(a);
            let a = app(Db::open(&db_path).unwrap());
            let grant = crate::repository::Grant::authorized(&a.db, "o/r", None)
                .await
                .unwrap();
            reconcile(&a, &grant).await.unwrap();
            reconcile(&a, &grant).await.unwrap();
            run(&a, "o/r", &open).await.unwrap();
            let state:String = a.db.0.lock().unwrap().query_row(
                "select coalesce((select state from steward_closures where repo='o/r' and num=8),'')",
                [],|r|r.get(0)).unwrap();
            let calls = fs::read_to_string(root.join("calls")).unwrap();
            assert!(calls.contains("graphql"), "{case}: {calls}");
            assert_eq!(state, expected, "{case}: {calls}");
            assert_eq!(
                calls.matches("\"PATCH\"").count(),
                patches,
                "{case}: {calls}"
            );
            assert_eq!(calls.matches("\"POST\"").count(), posts, "{case}: {calls}");
        }
    }

    #[test]
    fn close_policy_distinguishes_disabled_from_unavailable() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        assert_eq!(close_enabled(&a, "o/r"), Ok(false), "missing repository");
        a.db.run(
            "insert into rp(full,on_,steward_close) values('o/r',1,0)",
            pa![],
        );
        assert_eq!(close_enabled(&a, "o/r"), Ok(false));
        a.db.run("update rp set steward_close=1", pa![]);
        assert_eq!(close_enabled(&a, "o/r"), Ok(true));
        a.db.run("update rp set on_=0", pa![]);
        assert_eq!(close_enabled(&a, "o/r"), Ok(false), "inactive repository");
        a.db.run("update rp set on_=1", pa![]);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table rp rename to unavailable_rp")
            .unwrap();
        assert!(
            close_enabled(&a, "o/r").is_err_and(|error| error.contains("nenhuma PR foi fechada"))
        );
    }

    #[tokio::test]
    async fn close_run_fails_closed_before_github_when_policy_is_unavailable() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table rp rename to unavailable_rp")
            .unwrap();
        // No GitHub call can be reached: the policy read fails first.
        assert!(run(&a, "o/r", &[]).await.is_err());
    }

    #[test]
    fn only_single_issue_prs_with_a_known_head_can_be_closed() {
        let single = json!({"title":"fix: crash","body":"Fixes #12","headRefOid":"abc"});
        let (issues, head) = close_scope(&single).unwrap();
        assert_eq!(issues.len(), 1);
        assert_eq!(head, "abc");
        let multi = json!({"title":"fix","body":"Fixes #12\nFixes #13","headRefOid":"abc"});
        assert!(close_scope(&multi).is_none());
        let headless = json!({"title":"fix","body":"Fixes #12"});
        assert!(close_scope(&headless).is_none());
    }

    #[test]
    fn issue_must_be_closed_by_the_replacement_pull_request() {
        let issue = json!({"number":12,"node_id":"I_12"});
        let pr = json!({"number":7,"node_id":"PR_7","base":{"repo":{"node_id":"R_1"}}});
        let wrap = |repo: &str, issue: i64, nodes: Value| json!({"data":{"repository":{"id":"R_1","nameWithOwner":repo,"issue":{"id":"I_12","closed":true,"number":issue,"timelineItems":{"pageInfo":{"hasNextPage":false},"nodes":nodes}}}}});
        let by = |n: i64, repo: &str, merged: bool| json!({"closer":{"__typename":"PullRequest","id":"PR_7","number":n,"merged":merged,"repository":{"id":"R_1","nameWithOwner":repo}}});
        let ok = by(7, "o/r", true);
        let valid = wrap("o/r", 12, json!([ok.clone()]));
        for path in [
            "/data/repository/id",
            "/data/repository/issue/id",
            "/data/repository/issue/closed",
            "/data/repository/issue/timelineItems/pageInfo/hasNextPage",
            "/data/repository/issue/timelineItems/nodes/0/closer/id",
            "/data/repository/issue/timelineItems/nodes/0/closer/repository/id",
        ] {
            let mut other = valid.clone();
            *other.pointer_mut(path).unwrap() = json!("foreign");
            assert!(!closed_by_pr(&other, "o/r", &issue, &pr), "{path}");
        }
        let mut partial = valid;
        partial["errors"] = json!([{}]);
        assert!(!closed_by_pr(&partial, "o/r", &issue, &pr));
        assert!(closed_by_pr(
            &wrap("o/r", 12, json!([ok.clone()])),
            "o/r",
            &issue,
            &pr
        ));
        // Same number in another repository (e.g. a fork) is not the replacement.
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([by(7, "fork/r", true)])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([by(7, "o/r", false)])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("other/r", 12, json!([ok.clone()])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 13, json!([ok.clone()])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([by(8, "o/r", true)])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([ok, by(8, "o/r", true)])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([{"closer":{"__typename":"Commit"}}])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([])),
            "o/r",
            &issue,
            &pr
        ));
        assert!(!closed_by_pr(&json!({}), "o/r", &issue, &pr));
    }
}
