//! Circuit breaker for repeated, deterministic Hunter setup failures.
//! A failed Hunter never makes other repository work ineligible.
use crate::app::Ax;
use crate::db::{now, Job};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

const LIMIT: i64 = 3;
const COOLDOWN_MS: i64 = 30 * 60 * 1000;

/// Identifica o estado persistente das falhas de pesquisa por repositório.
fn key(repo: &str) -> String {
    format!("hunt-fail:{repo}")
}

fn hold_key(repo: &str) -> String {
    format!("hunt-storage-hold:{repo}")
}

fn hold_file(a: &Ax, repo: &str) -> std::path::PathBuf {
    use sha2::{Digest, Sha256};
    a.dd.join(format!("hunt-hold-{}", hex::encode(Sha256::digest(repo))))
}

fn write_file_hold(a: &Ax, repo: &str) -> std::io::Result<()> {
    // Never truncate or follow a preexisting marker (including a symlink).
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(hold_file(a, repo))
    {
        Ok(file) => file.sync_all()?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    #[cfg(unix)]
    std::fs::File::open(&a.dd)?.sync_all()?;
    Ok(())
}

fn remove_file_hold(a: &Ax, repo: &str) -> std::io::Result<()> {
    match std::fs::remove_file(hold_file(a, repo)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Retry directory sync even when an earlier unlink already removed the
    // marker. A missing marker alone does not prove a durable deletion.
    #[cfg(unix)]
    match std::fs::File::open(&a.dd) {
        Ok(dir) => dir.sync_all()?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

fn hold_storage(a: &Ax, repo: &str) {
    a.hunt_storage_holds
        .lock()
        .unwrap()
        .insert(repo.to_string());
    let written = a.db.0.lock().unwrap().execute(
        "insert into kv(k,v) values(?,'true') on conflict(k) do update set v=excluded.v",
        [hold_key(repo)],
    );
    if !matches!(written, Ok(1)) && write_file_hold(a, repo).is_err() {
        a.say(
            "hunter",
            &format!("{repo}: storage hold could not be persisted"),
            None,
        );
    }
}

// An absent record is healthy; malformed or unreadable evidence is not.
fn decode_health(raw: Option<&str>) -> rusqlite::Result<Value> {
    let Some(raw) = raw else {
        return Ok(json!({"failures":0,"until":0}));
    };
    let value: Value = serde_json::from_str(raw).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let failures = value["failures"].as_i64().filter(|n| *n >= 0);
    let until = value["until"].as_i64().filter(|n| *n >= 0);
    if failures.is_none() || until.is_none() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(value)
}

fn read_health(db: &crate::db::Db, repo: &str) -> rusqlite::Result<Value> {
    let rows = db.try_all("select v from kv where k=?", crate::pa![key(repo)])?;
    let Some(row) = rows.first() else {
        return decode_health(None);
    };
    let raw = row["v"].as_str().ok_or(rusqlite::Error::InvalidQuery)?;
    decode_health(Some(raw))
}

/// Devolve as falhas acumuladas e a suspensão efetiva da pesquisa.
pub fn status(a: &Ax, repo: &str) -> Value {
    if a.hunt_storage_holds.lock().unwrap().contains(repo) {
        return json!({"blocked":true,"failures":null,"until":null,"stage":"storage_write_failed","exit_code":null});
    }
    match std::fs::symlink_metadata(hold_file(a, repo)) {
        Ok(_) => {
            return json!({"blocked":true,"failures":null,"until":null,"stage":"storage_write_failed","exit_code":null});
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            return json!({"blocked":true,"failures":null,"until":null,"stage":"state_unavailable","exit_code":null});
        }
    }
    match a
        .db
        .try_all("select k from kv where k=?", crate::pa![hold_key(repo)])
    {
        Ok(rows) if !rows.is_empty() => {
            return json!({"blocked":true,"failures":null,"until":null,"stage":"storage_write_failed","exit_code":null});
        }
        Err(_) => {
            return json!({"blocked":true,"failures":null,"until":null,"stage":"state_unavailable","exit_code":null});
        }
        _ => {}
    }
    let Ok(v) = read_health(&a.db, repo) else {
        return json!({"blocked":true,"failures":null,"until":null,"stage":"state_unavailable","exit_code":null});
    };
    let until = v["until"].as_i64().unwrap_or(0);
    json!({
        "blocked": until > now(),
        "failures": v["failures"],
        "until": until,
        "stage": v["stage"],
        "exit_code": v["exit_code"],
    })
}

/// Indica se o repositório não pode iniciar um novo Hunter.
pub fn blocked(a: &Ax, repo: &str) -> bool {
    status(a, repo)["blocked"] == true
}

fn snapshot_status(a: &Ax, repo: &str, values: Option<&HashMap<String, Value>>) -> Value {
    let unavailable = || json!({"blocked":true,"failures":null,"until":null,"stage":"state_unavailable","exit_code":null});
    let storage_failed = || json!({"blocked":true,"failures":null,"until":null,"stage":"storage_write_failed","exit_code":null});
    if a.hunt_storage_holds.lock().unwrap().contains(repo) {
        return storage_failed();
    }
    match std::fs::symlink_metadata(hold_file(a, repo)) {
        Ok(_) => return storage_failed(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return unavailable(),
    }
    let Some(values) = values else {
        return unavailable();
    };
    if values.contains_key(&hold_key(repo)) {
        return storage_failed();
    }
    let health_key = key(repo);
    let raw = match values.get(&health_key) {
        Some(value) => match value.as_str() {
            Some(raw) => Some(raw),
            None => return unavailable(),
        },
        None => None,
    };
    let Ok(value) = decode_health(raw) else {
        return unavailable();
    };
    let until = value["until"].as_i64().unwrap_or(0);
    json!({
        "blocked": until > now(),
        "failures": value["failures"],
        "until": until,
        "stage": value["stage"],
        "exit_code": value["exit_code"],
    })
}

fn snapshot_values<'a>(
    a: &Ax,
    repos: impl Iterator<Item = &'a str>,
) -> rusqlite::Result<HashMap<String, Value>> {
    let keys: Vec<String> = repos.flat_map(|repo| [key(repo), hold_key(repo)]).collect();
    let mut values = HashMap::new();
    if keys.is_empty() {
        return Ok(values);
    }
    let rows = a.db.try_all(
        "select k,v from kv where k in (select value from json_each(?))",
        crate::pa![json!(keys).to_string()],
    )?;
    for mut row in rows {
        let name = row["k"]
            .as_str()
            .ok_or(rusqlite::Error::InvalidQuery)?
            .to_owned();
        if values.insert(name, row["v"].take()).is_some() {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    Ok(values)
}

/// A fila inclui Hunters já criados mesmo em repositórios entretanto desativados.
pub(crate) fn queue_blocked_repos<'a>(
    a: &Ax,
    repos: impl Iterator<Item = &'a str>,
) -> rusqlite::Result<BTreeSet<&'a str>> {
    let mut blocked: BTreeSet<_> = repos.collect();
    let values = snapshot_values(a, blocked.iter().copied())?;
    blocked.retain(|repo| snapshot_status(a, repo, Some(&values))["blocked"] == true);
    Ok(blocked)
}

/// Lista suspensões ativas para o painel autenticado.
pub(crate) fn try_blocked_repos(a: &Ax) -> rusqlite::Result<Vec<Value>> {
    let rows = a.db.try_all(
        "select full from rp where on_=1 and hunt=1 order by full",
        crate::pa![],
    )?;
    let repos = rows
        .into_iter()
        .map(|row| {
            row["full"]
                .as_str()
                .map(str::to_owned)
                .ok_or(rusqlite::Error::InvalidQuery)
        })
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let values = snapshot_values(a, repos.iter().map(String::as_str))?;
    Ok(repos
        .iter()
        .filter_map(|repo| {
            let health = snapshot_status(a, repo, Some(&values));
            (health["blocked"] == true).then(|| json!({"repo": repo, "health": health}))
        })
        .collect())
}

/// Compara o diagnóstico estrito com a versão histórica nos testes.
#[cfg(test)]
pub fn blocked_repos(a: &Ax) -> Vec<Value> {
    try_blocked_repos(a).unwrap_or_else(|_| blocked_repos_compat(a))
}

/// Regista uma falha técnica, suspendendo novos Hunts após o limiar.
pub fn fail(a: &Ax, repo: &str, stage: &str, code: i32) {
    // The same gate is used for Hunter creation and final job admission.
    let (failures, until, was_blocked) = {
        let _transition = a.update_transition.lock().unwrap();
        let before = status(a, repo);
        let Some(previous) = before["failures"].as_i64() else {
            hold_storage(a, repo);
            crate::app::chg();
            a.say(
                "hunter",
                &format!("{repo}: failure state unavailable; Hunter held"),
                None,
            );
            return;
        };
        let failures = previous.saturating_add(1);
        let until = if failures >= LIMIT {
            now().saturating_add(COOLDOWN_MS)
        } else {
            0
        };
        let state = json!({
            "failures": failures,
            "until": until,
            "stage": stage,
            "exit_code": code,
        });
        let written = a.db.0.lock().unwrap().execute(
            "insert into kv(k,v) values(?,?) on conflict(k) do update set v=excluded.v",
            rusqlite::params![key(repo), state.to_string()],
        );
        if !matches!(written, Ok(1)) {
            hold_storage(a, repo);
            crate::app::chg();
            a.say(
                "hunter",
                &format!("{repo}: could not persist failure counter"),
                None,
            );
            return;
        }
        crate::app::chg();
        (failures, until, before["blocked"] == true)
    };
    if failures == LIMIT || (until > 0 && !was_blocked) {
        a.say(
            "hunter",
            &format!(
                "{repo}: pesquisa suspensa durante 30 minutos após {failures} falhas consecutivas de {stage}"
            ),
            None,
        );
        a.note(
            "Hunter suspenso",
            &format!("{repo}: {failures} falhas consecutivas de {stage}; corrigir o ambiente antes de reativar"),
            3,
        );
    }
}

#[cfg(test)]
fn blocked_repos_compat(a: &Ax) -> Vec<Value> {
    a.db.all(
        "select full from rp where on_=1 and hunt=1 order by full",
        crate::pa![],
    )
    .into_iter()
    .filter_map(|row| {
        let repo = row["full"].as_str()?;
        let health = status(a, repo);
        (health["blocked"] == true).then(|| json!({"repo": repo, "health": health}))
    })
    .collect()
}

/// Limpa o contador quando uma preparação real termina com sucesso.
pub fn success(a: &Ax, repo: &str) {
    let had_failures = {
        let _transition = a.update_transition.lock().unwrap();
        let failed = status(a, repo)["failures"].as_i64().unwrap_or(0) > 0;
        if !failed {
            return;
        }
        let deleted =
            a.db.0
                .lock()
                .unwrap()
                .execute("delete from kv where k=?", [key(repo)]);
        if deleted.is_err() {
            hold_storage(a, repo);
            crate::app::chg();
            a.say(
                "hunter",
                &format!("{repo}: could not clear failure counter"),
                None,
            );
            return;
        }
        crate::app::chg();
        true
    };
    if had_failures {
        a.say(
            "hunter",
            &format!("{repo}: preparação validada; contador de falhas limpo"),
            None,
        );
    }
}

/// Reposição explícita do bloqueio após corrigir o ambiente.
pub fn reset(a: &Ax, repo: &str) -> rusqlite::Result<()> {
    {
        let _transition = a.update_transition.lock().unwrap();
        let deleted = a.db.0.lock().unwrap().execute(
            "delete from kv where k in (?,?)",
            [key(repo), hold_key(repo)],
        );
        if let Err(error) = deleted {
            hold_storage(a, repo);
            crate::app::chg();
            return Err(error);
        }
        if let Err(error) = remove_file_hold(a, repo) {
            hold_storage(a, repo);
            crate::app::chg();
            return Err(rusqlite::Error::ToSqlConversionFailure(Box::new(error)));
        }
        a.hunt_storage_holds.lock().unwrap().remove(repo);
        crate::app::chg();
    }
    a.say(
        "hunter",
        &format!("{repo}: bloqueio de pesquisas reposto manualmente"),
        None,
    );
    Ok(())
}

/// Redact common credentials before saving the bounded diagnostic tail.
pub(crate) fn safe_tail(output: &str) -> String {
    static PATTERNS: std::sync::LazyLock<Vec<Regex>> = std::sync::LazyLock::new(|| {
        [
            // The entire DOCKER_AUTH_CONFIG assignment can be a JSON object
            // containing unrecognised registry auth formats. Redact its full
            // line before running generic token patterns.
            r#"(?im)(?:"|')?\bDOCKER_AUTH_CONFIG(?:"|')?[ \t]*[:=][ \t]*[^\r\n]*"#,
            // Docker credentials can also be printed across several JSON lines.
            r#"(?i)(?:"|')?(?:auth|identitytoken)(?:"|')?[ \t]*[:=][ \t]*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;}]+)"#,
            // Include the complete Basic/Bearer header value, never just its prefix.
            r#"(?im)(?:"|')?\bauthorization(?:"|')?[ \t]*[:=][ \t]*[^\r\n]*"#,
            // Strip URL userinfo, including a password containing an extra @.
            r"(?i)\b[a-z][a-z0-9+.-]*://[^\s/]*@",
            // Consume all quoted values rather than only the first word.
            r#"(?i)(?:"|')?(?:api[_-]?key|token|password|secret)(?:"|')?[ \t]*[:=][ \t]*(?:"[^"\r\n]*"|'[^'\r\n]*'|[^\s,;]+)"#,
            r"(?i)\bbearer[ \t]+[^\s,;]+",
            r"(?i)(?:github_pat_[A-Za-z0-9_]+|gh[pousr]_[A-Za-z0-9_]+|sk-[A-Za-z0-9_-]{12,})",
        ]
        .iter()
        .map(|pattern| Regex::new(pattern).expect("constant credential pattern"))
        .collect()
    });
    let mut clean = output.to_string();
    for pattern in PATTERNS.iter() {
        clean = pattern
            .replace_all(&clean, "[credencial ocultada]")
            .into_owned();
    }
    crate::sh::last(&clean, 8_000)
}

/// Record exhausted host retries without incrementing repository setup failures.
pub fn host_diagnostic(job: &mut Job, host: &str, output: &str) {
    job.d["failure"] = json!({
        "stage": "host",
        "exit_code": Value::Null,
        "host": host,
        "at": now(),
        "output": safe_tail(output),
    });
}

/// Persist stage, exit code, worker and a detailed tail before the job is dropped.
pub fn diagnostic(a: &Ax, job: &mut Job, stage: &str, code: i32, output: &str) -> String {
    let detail = safe_tail(output);
    let host = job.h();
    job.d["failure"] = json!({
        "stage": stage,
        "exit_code": code,
        "host": host,
        "at": now(),
        "output": detail.clone(),
    });
    a.db.jd(job);
    if job.kind == "hunt" {
        fail(a, &job.repo, stage, code);
    }
    format!(
        "{stage} command failed (exit {code}): {}",
        crate::sh::last(detail.trim(), 300)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::db::Db;
    use std::path::PathBuf;
    use std::sync::Arc;

    fn app() -> Ax {
        Arc::new(App::new(
            Db::mem(),
            PathBuf::from("/tmp/apollo-hunt-health-tests"),
            0,
            PathBuf::from("/tmp/apollo-hunt-health-tests/apollo-office"),
        ))
    }

    #[tokio::test]
    async fn breaker_is_isolated_by_repository_and_clears_after_success() {
        let a = app();
        for _ in 0..LIMIT {
            fail(&a, "example/one", "setup", 1);
        }
        assert!(blocked(&a, "example/one"));
        assert!(!blocked(&a, "example/two"));
        assert_eq!(status(&a, "example/one")["failures"], LIMIT);
        success(&a, "example/one");
        assert!(!blocked(&a, "example/one"));
        assert_eq!(status(&a, "example/one")["failures"], 0);
    }

    #[test]
    fn invalid_or_unreadable_breaker_state_holds_hunter_until_manual_reset() {
        let a = app();
        assert!(!blocked(&a, "example/one"));
        a.db.ks(&key("example/one"), &json!({"failures":"bad","until":0}));
        assert!(blocked(&a, "example/one"));
        assert!(status(&a, "example/one")["failures"].is_null());
        fail(&a, "example/one", "setup", 1);
        success(&a, "example/one");
        assert!(blocked(&a, "example/one"));
        reset(&a, "example/one").unwrap();
        assert!(!blocked(&a, "example/one"));
        a.db.run("drop table kv", vec![]);
        assert!(blocked(&a, "example/one"));
    }

    #[test]
    fn failed_health_read_holds_repo_even_after_read_recovers() {
        let a = app();
        let repo = "example/one";
        a.db.ks(&key(repo), &json!({"failures":2,"until":0}));
        assert!(!blocked(&a, repo));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv rename to kv_unavailable;")
            .unwrap();
        fail(&a, repo, "setup", 1);
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv_unavailable rename to kv;")
            .unwrap();
        assert_eq!(read_health(&a.db, repo).unwrap()["failures"], 2);
        assert!(blocked(&a, repo));
        assert!(!blocked(&a, "example/two"));
        success(&a, repo);
        assert!(blocked(&a, repo));
        reset(&a, repo).unwrap();
        assert!(!blocked(&a, repo));
    }

    #[test]
    fn blocked_repository_snapshot_preserves_breaker_and_storage_holds() {
        let dir =
            std::env::temp_dir().join(format!("apollo-blocked-repos-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let a = Arc::new(App::new(
            Db::mem(),
            dir.clone(),
            0,
            dir.join("apollo-office"),
        ));
        a.db.run(
            "insert into rp(full,on_,hunt) values
             ('o/active',1,1),('o/expired',1,1),('o/held',1,1),
             ('o/bad',1,1),('o/file',1,1),('o/off',0,1)",
            crate::pa![],
        );
        a.db.ks(
            &key("o/active"),
            &json!({"failures":3,"until":now()+60_000,"stage":"setup","exit_code":17}),
        );
        a.db.ks(&key("o/expired"), &json!({"failures":2,"until":0}));
        a.db.ks(&hold_key("o/held"), &json!(true));
        a.db.ks(&hold_key("o/off"), &json!(true));
        a.db.run(
            "insert into kv(k,v) values(?,?)",
            crate::pa![
                key("o/bad"),
                "{\"failures\":\"bad\",\"until\":0}".to_string()
            ],
        );
        write_file_hold(&a, "o/file").unwrap();

        let blocked = blocked_repos(&a);
        let repos: Vec<&str> = blocked
            .iter()
            .filter_map(|row| row["repo"].as_str())
            .collect();
        assert_eq!(repos, vec!["o/active", "o/bad", "o/file", "o/held"]);
        assert_eq!(blocked[0]["health"]["stage"], "setup");
        assert_eq!(blocked[0]["health"]["failures"], 3);
        assert_eq!(blocked[1]["health"]["stage"], "state_unavailable");
        assert_eq!(blocked[2]["health"]["stage"], "storage_write_failed");
        assert_eq!(blocked[3]["health"]["stage"], "storage_write_failed");
        a.hunt_storage_holds
            .lock()
            .unwrap()
            .insert("o/memory".to_owned());
        let repos = [
            "o/off",
            "o/memory",
            "o/active",
            "o/expired",
            "o/file",
            "o/held",
            "o/bad",
            "o/file",
        ];
        let queued = queue_blocked_repos(&a, repos.into_iter()).unwrap();
        assert_eq!(
            queued,
            BTreeSet::from(["o/active", "o/bad", "o/file", "o/held", "o/memory", "o/off"])
        );
        for repo in repos {
            assert_eq!(queued.contains(repo), super::blocked(&a, repo));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn duplicate_hunter_state_invalidates_queue_and_panel() {
        let a = app();
        a.db.run(
            "insert into rp(full,on_,hunt) values('o/a',1,1)",
            crate::pa![],
        );
        a.db.ks(&hold_key("o/a"), &json!(true));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(
                "alter table kv rename to kv_source;
             create view kv as select k,v from kv_source union all select k,v from kv_source",
            )
            .unwrap();
        assert!(try_blocked_repos(&a).is_err());
        assert!(queue_blocked_repos(&a, ["o/a"].into_iter()).is_err());
    }

    #[test]
    fn blocked_repository_batch_failure_fails_closed() {
        let a = app();
        a.db.run(
            "insert into rp(full,on_,hunt) values('o/a',1,1),('o/b',1,1)",
            crate::pa![],
        );
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv rename to kv_unavailable")
            .unwrap();

        assert!(try_blocked_repos(&a).is_err());
        assert!(queue_blocked_repos(&a, ["o/a"].into_iter()).is_err());
        assert!(queue_blocked_repos(&a, std::iter::empty())
            .unwrap()
            .is_empty());
        let blocked = blocked_repos(&a);
        assert_eq!(blocked.len(), 2);
        assert!(blocked
            .iter()
            .all(|row| row["health"]["blocked"] == true
                && row["health"]["stage"] == "state_unavailable"));
    }

    #[test]
    fn fallback_hold_survives_reopening_database_and_app() {
        let dir = std::env::temp_dir().join(format!("apollo-hunter-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let repo = "example/one";
        let make = || {
            Arc::new(App::new(
                Db::open(&dir.join("test.db")).unwrap(),
                dir.clone(),
                0,
                dir.join("apollo-office"),
            ))
        };
        let a = make();
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv rename to kv_unavailable")
            .unwrap();
        fail(&a, repo, "setup", 1);
        assert!(hold_file(&a, repo).exists());
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("alter table kv_unavailable rename to kv")
            .unwrap();
        drop(a);
        let a = make();
        assert!(blocked(&a, repo));
        assert!(!blocked(&a, "example/two"));
        reset(&a, repo).unwrap();
        assert!(!blocked(&a, repo));
        assert!(!hold_file(&a, repo).exists());
        write_file_hold(&a, repo).unwrap();
        assert!(blocked(&a, repo));
        // Simulate a prior unlink whose directory sync was interrupted.
        std::fs::remove_file(hold_file(&a, repo)).unwrap();
        a.db.ks(&hold_key(repo), &json!(true));
        assert!(blocked(&a, repo));
        reset(&a, repo).unwrap();
        assert!(!blocked(&a, repo));
        drop(a);
        let a = make();
        assert!(!blocked(&a, repo));
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn existing_symlink_marker_does_not_truncate_target() {
        let dir =
            std::env::temp_dir().join(format!("apollo-hunter-link-{}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let a = Arc::new(App::new(Db::mem(), dir.clone(), 0, dir.join("apollo")));
        let target = dir.join("target");
        std::fs::write(&target, b"untouched").unwrap();
        let repo = "example/one";
        std::os::unix::fs::symlink(&target, hold_file(&a, repo)).unwrap();
        write_file_hold(&a, repo).unwrap();
        assert!(blocked(&a, repo));
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
        reset(&a, repo).unwrap();
        assert!(!blocked(&a, repo));
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
        drop(a);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn failed_health_write_holds_only_affected_repo_until_verified_reset() {
        let a = app();
        a.db.ks(&key("example/one"), &json!({"failures":1,"until":0}));
        a.db.0.lock().unwrap().execute_batch(
            "create trigger reject_health_update before update on kv when new.k='hunt-fail:example/one' begin select raise(abort,'fixture write failure'); end;
             create trigger reject_health_delete before delete on kv when old.k='hunt-fail:example/one' begin select raise(abort,'fixture delete failure'); end;"
        ).unwrap();
        fail(&a, "example/one", "setup", 1);
        assert!(blocked(&a, "example/one"));
        assert_eq!(status(&a, "example/one")["stage"], "storage_write_failed");
        assert!(!blocked(&a, "example/two"));
        // Simulate loss of process-local state after the separate marker committed.
        a.hunt_storage_holds.lock().unwrap().clear();
        assert!(blocked(&a, "example/one"));
        assert!(!blocked(&a, "example/two"));
        success(&a, "example/one");
        assert!(reset(&a, "example/one").is_err());
        assert!(blocked(&a, "example/one"));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger reject_health_update; drop trigger reject_health_delete;")
            .unwrap();
        reset(&a, "example/one").unwrap();
        assert!(!blocked(&a, "example/one"));
    }

    #[tokio::test]
    async fn host_failure_diagnostic_does_not_trip_setup_breaker() {
        let a = app();
        let id = a.db.jnew(
            "example/one",
            0,
            "hunt",
            "fixture",
            "",
            "ready",
            "",
            json!({}),
            None,
            99.0,
        );
        let mut job = a.db.jg(id).unwrap();
        host_diagnostic(&mut job, "worker1", "docker: No such container");
        assert_eq!(job.d["failure"]["stage"], "host");
        assert_eq!(job.d["failure"]["host"], "worker1");
        assert_eq!(status(&a, "example/one")["failures"], 0);
    }

    #[test]
    fn credential_values_are_redacted_from_diagnostics() {
        let output = "npm error token=verysecret\nAuthorization: Bearer abcdef012345\nsetup failed";
        let tail = safe_tail(output);
        assert!(!tail.contains("verysecret"));
        assert!(!tail.contains("abcdef012345"));
        assert!(tail.contains("setup failed"));
    }

    #[test]
    fn docker_auth_config_is_redacted_from_setup_failure_diagnostics() {
        let output = concat!(
            "DOCKER_AUTH_CONFIG={\"auths\":{\"registry.example\":{\"auth\":\"YWxpY2U6c2VjcmV0\"}}}\n",
            "export DOCKER_AUTH_CONFIG='{\"auths\": {\"mirror.internal\": {\"auth\": \"more-secret\"}}}'\n",
            "\"DOCKER_AUTH_CONFIG\": \"{\\\"auths\\\":{\\\"mirror\\\":{\\\"auth\\\":\\\"quoted-secret\\\"}}}\"\n",
            "debug registry credentials:\n",
            "{\n  \"auth\": \"multiline-secret\",\n  \"identitytoken\": \"multiline-token\"\n}\n",
            "setup failed\n"
        );
        let tail = safe_tail(output);
        for secret in [
            "YWxpY2U6c2VjcmV0",
            "more-secret",
            "quoted-secret",
            "multiline-secret",
            "multiline-token",
        ] {
            assert!(!tail.contains(secret), "credential leaked: {secret}");
        }
        assert!(tail.contains("setup failed"));
        assert!(tail.contains("[credencial ocultada]"));
    }

    #[test]
    fn complete_authorization_urls_and_quoted_secrets_are_redacted() {
        let output = concat!(
            "Authorization: Basic dXNlcjpwYXNz\n",
            "\"Authorization\": \"Basic Zm9vOmJhcg==\"\n",
            "authorization: Bearer abcdef012345 trailing-value\n",
            "remote https://alice:my-password@github.example/repo.git\n",
            "password='long password with spaces'\n",
            "token=\"long token with spaces\"\n",
            "github_pat_abcdefgh123456\n",
        );
        let tail = safe_tail(output);
        for secret in [
            "dXNlcjpwYXNz",
            "Zm9vOmJhcg==",
            "abcdef012345",
            "trailing-value",
            "alice",
            "my-password",
            "long password with spaces",
            "long token with spaces",
            "github_pat_abcdefgh123456",
        ] {
            assert!(
                !tail.contains(secret),
                "credential fragment leaked: {secret}"
            );
        }
        assert!(tail.contains("github.example/repo.git"));
    }
}
