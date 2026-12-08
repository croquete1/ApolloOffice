//! Fecha apenas PRs próprias que foram claramente substituídas por uma PR já integrada.
//! A ação é opt-in por repositório e revalida o estado no GitHub imediatamente antes de fechar.
use crate::app::Ax;
use crate::pa;
use crate::sh::{gh, ghj};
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
        && pr["merged_at"].is_string()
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
        && pr["merged_at"].is_null()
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

const CLOSED_BY_QUERY: &str = "query=query($o:String!,$n:String!,$i:Int!){repository(owner:$o,name:$n){nameWithOwner issue(number:$i){number timelineItems(last:20,itemTypes:[CLOSED_EVENT]){nodes{... on ClosedEvent{closer{__typename ... on PullRequest{number merged repository{nameWithOwner}}}}}}}}}";

/// True only when the queried repository and issue are exactly the expected
/// ones and the latest close event was performed by the given merged pull
/// request of that same repository (PR numbers are not globally unique).
fn closed_by_pr(response: &Value, repo: &str, issue: &str, number: i64) -> bool {
    let repository = &response["data"]["repository"];
    let same_repo = |name: &Value| name.as_str().is_some_and(|n| n.eq_ignore_ascii_case(repo));
    same_repo(&repository["nameWithOwner"])
        && repository["issue"]["number"]
            .as_i64()
            .map(|n| n.to_string())
            .as_deref()
            == Some(issue)
        && repository["issue"]["timelineItems"]["nodes"]
            .as_array()
            .and_then(|nodes| nodes.last())
            .is_some_and(|event| {
                let closer = &event["closer"];
                closer["__typename"] == "PullRequest"
                    && closer["number"].as_i64() == Some(number)
                    && closer["merged"] == true
                    && same_repo(&closer["repository"]["nameWithOwner"])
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
    let metadata = crate::gh::meta(a, repo).await?;
    let base = metadata["main"].as_str().unwrap_or("");
    if base.is_empty() || metadata["arch"] == true {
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
        for issue in &issue_set {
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
                    "number,title,body,url,author,baseRefName,mergedAt",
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
            let replacement = merged.iter().find(|pr| {
                pr["number"].as_i64() != Some(number)
                    && author(pr).eq_ignore_ascii_case(&login)
                    && pr["baseRefName"] == base
                    && pr["mergedAt"].is_string()
                    && issue_refs(pr).contains(issue)
            });
            let Some(replacement) = replacement else {
                continue;
            };
            let Some(replacement_number) = replacement["number"].as_i64().filter(|n| *n > 0) else {
                continue;
            };
            let issue_data = ghj(&["api", &format!("repos/{repo}/issues/{issue}")], 40).await?;
            if issue_data["state"] != "closed" || !issue_data["pull_request"].is_null() {
                continue;
            }

            // Revalida a PR substituta e a issue: a listagem pode estar desatualizada.
            let replacement_now = ghj(
                &["api", &format!("repos/{repo}/pulls/{replacement_number}")],
                40,
            )
            .await?;
            if !valid_merged_replacement(
                &replacement_now,
                replacement_number,
                repo,
                &login,
                base,
                issue,
            ) {
                continue;
            }
            let issue_now = ghj(&["api", &format!("repos/{repo}/issues/{issue}")], 40).await?;
            if issue_now["state"] != "closed" || !issue_now["pull_request"].is_null() {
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
            if !closed_by_pr(&closers, repo, issue, replacement_number) {
                continue;
            }

            // Última leitura do alvo e da configuração antes da alteração remota.
            let target_now = ghj(&["api", &format!("repos/{repo}/pulls/{number}")], 40).await?;
            if !valid_open_target(&target_now, number, repo, &login, base, &issue_set)
                || target_now["head"]["sha"].as_str() != Some(head)
                || a.hold("watcher")
                || !close_enabled(a, repo)?
            {
                continue;
            }

            ghj(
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
            let closed = ghj(&["api", &format!("repos/{repo}/pulls/{number}")], 40).await?;
            if closed["state"] != "closed" || closed["merged_at"].is_string() {
                return Err(format!("GitHub não confirmou o fecho de {repo}#{number}"));
            }

            let replacement_url = replacement_now["html_url"]
                .as_str()
                .or_else(|| replacement["url"].as_str())
                .unwrap_or("");
            let comment = if crate::pipe::rp(a, repo)["lang"] == "pt-PT" {
                format!(
                    "A fechar esta PR porque a issue #{issue} já foi fechada pela PR #{replacement_number}, integrada em `{base}`. PR que a substitui: {replacement_url}"
                )
            } else {
                format!(
                    "Closing this PR because issue #{issue} was closed by merged PR #{replacement_number} into `{base}`. Replacement PR: {replacement_url}"
                )
            };
            let comment_error = gh(
                &[
                    "pr",
                    "comment",
                    &number.to_string(),
                    "-R",
                    repo,
                    "--body",
                    &comment,
                ],
                60,
            )
            .await
            .err();
            // The remote close is confirmed; a local tracking failure must be
            // visible, but cannot undo or repeat it.
            let tracked = a.db.0.lock().unwrap().execute(
                "update prs set st='closed',upd=? where repo=? and num=?",
                rusqlite::params![closed["updated_at"].as_str().unwrap_or(""), repo, number],
            );
            let tracked = tracked.and_then(|rows| {
                if rows == 1 {
                    Ok(rows)
                } else {
                    Err(rusqlite::Error::StatementChangedRows(rows))
                }
            });
            match tracked {
                Ok(_) => {
                    crate::steward::record_diagnostic(
                        a,
                        &format!("steward:close_error:{repo}"),
                        &Value::Null,
                    );
                }
                Err(error) => {
                    crate::steward::record_diagnostic(
                        a,
                        &format!("steward:close_error:{repo}"),
                        &json!({"at":crate::db::now(),"pr":number,
                            "error":format!("PR fechada no GitHub; registo local falhou: {error}")}),
                    );
                }
            }
            let message = format!(
                "Fechada {repo}#{number}: substituída pela PR #{replacement_number} integrada; issue #{issue} fechada"
            );
            a.say("watcher", &message, None);
            a.note(
                "PR substituída fechada",
                &format!(
                    "{message}\n{}",
                    target_now["html_url"].as_str().unwrap_or("")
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
        let wrap = |repo: &str, issue: i64, nodes: Value| json!({"data":{"repository":{"nameWithOwner":repo,"issue":{"number":issue,"timelineItems":{"nodes":nodes}}}}});
        let by = |n: i64, repo: &str, merged: bool| json!({"closer":{"__typename":"PullRequest","number":n,"merged":merged,"repository":{"nameWithOwner":repo}}});
        let ok = by(7, "o/r", true);
        assert!(closed_by_pr(
            &wrap("o/r", 12, json!([ok.clone()])),
            "o/r",
            "12",
            7
        ));
        // Same number in another repository (e.g. a fork) is not the replacement.
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([by(7, "fork/r", true)])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([by(7, "o/r", false)])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(
            &wrap("other/r", 12, json!([ok.clone()])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 13, json!([ok.clone()])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([by(8, "o/r", true)])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([ok, by(8, "o/r", true)])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(
            &wrap("o/r", 12, json!([{"closer":{"__typename":"Commit"}}])),
            "o/r",
            "12",
            7
        ));
        assert!(!closed_by_pr(&wrap("o/r", 12, json!([])), "o/r", "12", 7));
        assert!(!closed_by_pr(&json!({}), "o/r", "12", 7));
    }
}
