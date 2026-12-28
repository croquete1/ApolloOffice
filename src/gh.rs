use crate::app::App;
use crate::db::{now, CiMarkerRow};
use crate::repository::Grant;
use crate::sh::{apip, ghj};
use serde_json::{json, Value};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const MAX_APP_CACHE_ENTRIES: usize = 256;
const MAX_APP_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_APP_CACHE_VALUE_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEAD_OBSERVATIONS: usize = 256;
const HEAD_OBSERVATION_TTL: Duration = Duration::from_secs(600);

fn cache_is_fresh(at: i64, stored: i64, ttl: i64) -> bool {
    at.checked_sub(stored)
        .is_some_and(|age| (0..ttl).contains(&age))
}

fn cached_value_size(value: &Value) -> usize {
    let value_size = std::mem::size_of::<Value>();
    match value {
        Value::String(text) => value_size.saturating_add(text.len().saturating_mul(2)),
        Value::Array(values) => values.iter().fold(
            value_size.saturating_add(values.len().saturating_mul(value_size)),
            |total, child| {
                total.saturating_add(cached_value_size(child).saturating_sub(value_size))
            },
        ),
        Value::Object(fields) => fields.iter().fold(value_size, |total, (key, child)| {
            total
                .saturating_add(64)
                .saturating_add(key.len().saturating_mul(2))
                .saturating_add(cached_value_size(child))
        }),
        Value::Null | Value::Bool(_) | Value::Number(_) => value_size,
    }
}

pub fn cg(a: &App, k: &str, ttl: i64) -> Option<Value> {
    let at = now();
    let mut cache = a.cache.lock().unwrap();
    let (fresh, value) = cache
        .get(k)
        .map(|(stored, _, value)| (cache_is_fresh(at, *stored, ttl), value.clone()))?;
    if fresh {
        Some(value)
    } else {
        cache.remove(k);
        None
    }
}

pub fn cs(a: &App, k: &str, v: &Value) {
    let size = cached_value_size(v);
    let mut cache = a.cache.lock().unwrap();
    cache.remove(k);
    if size > MAX_APP_CACHE_VALUE_BYTES {
        return;
    }
    while cache.len() >= MAX_APP_CACHE_ENTRIES
        || cache
            .values()
            .fold(0usize, |total, (_, bytes, _)| total.saturating_add(*bytes))
            .saturating_add(size)
            > MAX_APP_CACHE_BYTES
    {
        let oldest = cache
            .iter()
            .min_by_key(|(_, (stored, _, _))| *stored)
            .map(|(key, _)| key.clone());
        let Some(oldest) = oldest else {
            return;
        };
        cache.remove(&oldest);
    }
    cache.insert(k.into(), (now(), size, v.clone()));
}

#[cfg(test)]
mod cache_retention_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn application_cache_is_bounded_and_releases_expired_or_oversized_values() {
        let app = App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47320,
            std::env::temp_dir(),
        );
        {
            let mut cache = app.cache.lock().unwrap();
            for index in 0..MAX_APP_CACHE_ENTRIES {
                cache.insert(format!("key:{index}"), (index as i64, 1, json!(index)));
            }
        }

        cs(&app, "newest", &json!("retained"));
        {
            let cache = app.cache.lock().unwrap();
            assert_eq!(cache.len(), MAX_APP_CACHE_ENTRIES);
            assert!(!cache.contains_key("key:0"));
            assert!(cache.contains_key("newest"));
            assert!(cache.values().map(|(_, size, _)| *size).sum::<usize>() <= MAX_APP_CACHE_BYTES);
        }

        let oversized = Value::String("x".repeat(MAX_APP_CACHE_VALUE_BYTES));
        cs(&app, "oversized", &oversized);
        assert!(!app.cache.lock().unwrap().contains_key("oversized"));

        let expired_at = now().saturating_sub(100);
        app.cache
            .lock()
            .unwrap()
            .insert("expired".into(), (expired_at, 1, json!(true)));
        assert!(cg(&app, "expired", 10).is_none());
        assert!(!app.cache.lock().unwrap().contains_key("expired"));
    }
}

// Serialize only misses for the same existing metadata cache key. Weak
// entries do not retain locks after all callers have finished or cancelled.
type MetadataLock = tokio::sync::Mutex<()>;

#[derive(Default)]
pub(crate) struct MetadataFlights {
    locks: std::sync::Mutex<std::collections::HashMap<String, std::sync::Weak<MetadataLock>>>,
}

impl MetadataFlights {
    fn lock(&self, key: &str) -> std::sync::Arc<MetadataLock> {
        let mut locks = self.locks.lock().unwrap();
        locks.retain(|_, entry| entry.strong_count() != 0);
        if let Some(lock) = locks.get(key).and_then(std::sync::Weak::upgrade) {
            return lock;
        }
        let lock = std::sync::Arc::new(MetadataLock::new(()));
        locks.insert(key.to_owned(), std::sync::Arc::downgrade(&lock));
        lock
    }
}

async fn cached_metadata_with<F, Fut>(
    a: &App,
    key: &str,
    ttl: i64,
    fetch: F,
) -> Result<Value, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    if let Some(value) = cg(a, key, ttl) {
        return Ok(value);
    }
    let lock = a.metadata_flights.lock(key);
    let _guard = lock.lock().await;
    // The leader may have populated the cache while we waited. Failures
    // are not cached; cancellation releases the per-key guard.
    if let Some(value) = cg(a, key, ttl) {
        return Ok(value);
    }
    let value = fetch().await?;
    cs(a, key, &value);
    Ok(value)
}

pub(crate) struct HeadObservation {
    generation: u64,
    started: Instant,
    ci_proof: Option<(Vec<CiMarkerRow>, Value)>,
}

/// Order requests per repository without holding a mutex across remote I/O.
pub(crate) fn begin_head_observation(a: &App, repo: &str) -> u64 {
    let mut observations = a.head_observations.lock().unwrap();
    if !observations.contains_key(repo) && observations.len() >= MAX_HEAD_OBSERVATIONS {
        let oldest = observations
            .iter()
            .min_by_key(|(_, observation)| observation.started)
            .map(|(key, _)| key.clone());
        if let Some(oldest) = oldest {
            observations.remove(&oldest);
        }
    }
    let generation = a
        .head_observation_generation
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .expect("HEAD observation generation exhausted")
        + 1;
    observations.insert(
        repo.to_owned(),
        HeadObservation {
            generation,
            started: Instant::now(),
            ci_proof: None,
        },
    );
    generation
}

#[cfg(test)]
mod head_observation_retention_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn eviction_is_bounded_and_never_reuses_an_in_flight_generation() {
        let app = App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47321,
            std::env::temp_dir(),
        );
        let repo = "org/old";
        let stale_generation = begin_head_observation(&app, repo);

        for index in 0..MAX_HEAD_OBSERVATIONS {
            begin_head_observation(&app, &format!("org/repo-{index}"));
        }
        let current_generation = begin_head_observation(&app, repo);
        assert_ne!(stale_generation, current_generation);

        let head = json!({"s":"a".repeat(40)});
        assert!(!publish_head_observation(
            &app,
            repo,
            stale_generation,
            &head
        ));
        assert!(publish_head_observation(
            &app,
            repo,
            current_generation,
            &head
        ));
        assert!(app.head_observations.lock().unwrap().len() <= MAX_HEAD_OBSERVATIONS);
    }
}

/// Reject malformed responses and results superseded by a later request.
pub(crate) fn publish_head_observation(a: &App, repo: &str, generation: u64, head: &Value) -> bool {
    publish_head(a, repo, generation, head, None)
}

pub(crate) fn publish_ci_head_observation(
    a: &App,
    repo: &str,
    generation: u64,
    head: &Value,
    markers: &[CiMarkerRow],
) -> bool {
    publish_head(a, repo, generation, head, Some(markers))
}

fn publish_head(
    a: &App,
    repo: &str,
    generation: u64,
    head: &Value,
    markers: Option<&[CiMarkerRow]>,
) -> bool {
    if !head["s"].as_str().is_some_and(crate::db::valid_git_sha) {
        return false;
    }
    let mut observations = a.head_observations.lock().unwrap();
    let Some(observation) = observations.get_mut(repo) else {
        return false;
    };
    if observation.generation != generation {
        return false;
    }
    observation.ci_proof = markers.map(|rows| (rows.to_vec(), head.clone()));
    cs(a, &format!("head:{repo}"), head);
    true
}

/// Only reuse a scheduler observation made for these exact CI marker rows.
/// Manual recovery observations are not proof of a particular marker snapshot.
pub(crate) fn cached_ci_head(a: &App, repo: &str, markers: &[CiMarkerRow]) -> Option<(u64, Value)> {
    with_cached_ci_head(a, repo, markers, |generation, head| {
        (generation, head.clone())
    })
}

// Keep the observation stable while a synchronous admission commits its
// decision. Callers must never await or acquire the database from this closure.
pub(crate) fn with_cached_ci_head<T>(
    a: &App,
    repo: &str,
    markers: &[CiMarkerRow],
    use_proof: impl FnOnce(u64, &Value) -> T,
) -> Option<T> {
    let observations = a.head_observations.lock().unwrap();
    let observation = observations.get(repo)?;
    let (observed, head) = observation.ci_proof.as_ref()?;
    if observation.started.elapsed() >= HEAD_OBSERVATION_TTL || observed.as_slice() != markers {
        return None;
    }
    let result = use_proof(observation.generation, head);
    drop(observations);
    Some(result)
}

// Call only with the database already locked if the closure commits a
// transaction. Never acquire the database or await while holding this lock.
pub(crate) fn with_current_head_observation<T>(
    a: &App,
    repo: &str,
    generation: u64,
    action: impl FnOnce() -> T,
) -> Option<T> {
    let observations = a.head_observations.lock().unwrap();
    let observation = observations.get(repo)?;
    if observation.generation != generation || observation.started.elapsed() >= HEAD_OBSERVATION_TTL
    {
        return None;
    }
    let result = action();
    drop(observations);
    Some(result)
}

pub(crate) fn head_observation_is_current(a: &App, repo: &str, generation: u64) -> bool {
    with_current_head_observation(a, repo, generation, || ()).is_some()
}

fn normalize_user_identity(v: &Value) -> Result<Value, String> {
    let login = v["login"]
        .as_str()
        .filter(|login| {
            let name = login.strip_suffix("[bot]").unwrap_or(login);
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or("Missing or invalid GitHub login")?;
    let id = v["id"]
        .as_i64()
        .filter(|id| *id > 0)
        .ok_or("Missing or invalid GitHub user ID")?;
    let name = match v.get("name") {
        None | Some(Value::Null) => login,
        Some(Value::String(name)) if !name.chars().any(char::is_control) => {
            if name.trim().is_empty() {
                login
            } else {
                name.as_str()
            }
        }
        _ => return Err("Invalid GitHub display name".into()),
    };
    Ok(
        json!({"login": login, "name": name, "mail": format!("{id}+{login}@users.noreply.github.com")}),
    )
}

pub async fn me(a: &App) -> Result<Value, String> {
    me_with(a, || async { ghj(&["api", "user"], 60).await }).await
}

pub(crate) async fn authenticated_owner() -> bool {
    ghj(&["api", "user"], 30).await.is_ok_and(|user| {
        user["id"] == crate::coordination::OWNER
            && user["type"] == "User"
            && normalize_user_identity(&user).is_ok()
    })
}

async fn me_with<F, Fut>(a: &App, fetch: F) -> Result<Value, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    cached_metadata_with(a, "me", 3_600_000, || async {
        normalize_user_identity(&fetch().await?)
    })
    .await
}

pub async fn login(a: &App) -> String {
    me(a)
        .await
        .ok()
        .and_then(|v| v["login"].as_str().map(String::from))
        .unwrap_or_default()
}

fn normalize_repository_metadata(v: &Value) -> Result<Value, String> {
    let private = v["private"]
        .as_bool()
        .ok_or("Missing or invalid repository visibility")?;
    let fork = v["fork"]
        .as_bool()
        .ok_or("Missing or invalid repository fork flag")?;
    let archived = v["archived"]
        .as_bool()
        .ok_or("Missing or invalid repository archive flag")?;
    let main = v["default_branch"]
        .as_str()
        .filter(|s| !s.is_empty() && !s.chars().any(|c| c.is_control() || c.is_whitespace()))
        .ok_or("Missing or invalid repository default branch")?;
    let full = v["full_name"]
        .as_str()
        .filter(|s| {
            let Some((owner, name)) = s.split_once('/') else {
                return false;
            };
            [owner, name].iter().all(|part| {
                !part.is_empty()
                    && *part != "."
                    && *part != ".."
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
        })
        .ok_or("Missing or invalid repository identity")?;
    // Permissions may legitimately be absent; never infer permission to push.
    let push = match v.get("permissions") {
        None | Some(Value::Null) => false,
        Some(Value::Object(p)) => match p.get("push") {
            None => false,
            Some(value) => value
                .as_bool()
                .ok_or("Invalid repository push permission")?,
        },
        _ => return Err("Invalid repository permissions".into()),
    };
    Ok(
        json!({"push": push, "main": main, "private": private, "fork": fork,
        "arch": archived, "full": full}),
    )
}

// The coordination repository must never become an automation target, even after a rename.
pub(crate) const COORDINATION_REPOSITORY_ID: i64 = 1_512_018_827;

pub(crate) fn reserved_repository(repo: &str) -> bool {
    repo.eq_ignore_ascii_case("croquete1/ApolloOffice-coordination")
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OwnedRepository {
    pub full: String,
    pub owner_id: i64,
    pub repository_id: i64,
    pub default_branch: String,
}

pub(crate) fn owned_repository(
    requested: &str,
    user: &Value,
    repo: &Value,
) -> Result<OwnedRepository, String> {
    let identity = normalize_user_identity(user)?;
    let metadata = normalize_repository_metadata(repo)?;
    let full = metadata["full"].as_str().ok_or("Missing repository")?;
    let login = identity["login"].as_str().ok_or("Missing owner")?;
    if !full.eq_ignore_ascii_case(requested)
        || reserved_repository(full)
        || !matches!(repo["id"].as_i64(), Some(id) if id > 0 && id != COORDINATION_REPOSITORY_ID)
        || repo["owner"]["id"].as_i64() != user["id"].as_i64()
        || !repo["owner"]["login"]
            .as_str()
            .is_some_and(|s| s.eq_ignore_ascii_case(login))
        || !full
            .split_once('/')
            .is_some_and(|(owner, _)| owner.eq_ignore_ascii_case(login))
        || metadata["arch"] != false
        || repo["disabled"] != false
    {
        return Err("Repository not eligible".into());
    }
    Ok(OwnedRepository {
        full: full.to_owned(),
        owner_id: user["id"].as_i64().ok_or("Missing owner ID")?,
        repository_id: repo["id"].as_i64().ok_or("Missing repository ID")?,
        default_branch: metadata["main"]
            .as_str()
            .ok_or("Missing default branch")?
            .to_owned(),
    })
}

pub(crate) async fn verify_owned_repository(repo: &str) -> Result<OwnedRepository, String> {
    if reserved_repository(repo) || !crate::repository::valid_name(repo) {
        return Err("Reserved repository".into());
    }
    // Admission must not use the ten-minute display cache.
    let user = ghj(&["api", "user"], 60).await?;
    let response = ghj(&["api", &format!("repos/{repo}")], 60).await?;
    owned_repository(repo, &user, &response)
}

pub async fn meta(a: &App, r: &str) -> Result<Value, String> {
    meta_with(a, r, |endpoint| async move {
        ghj(&["api", &endpoint], 60).await
    })
    .await
}

async fn meta_with<F, Fut>(a: &App, r: &str, fetch: F) -> Result<Value, String>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<Value, String>>,
{
    let k = format!("meta:{r}");
    cached_metadata_with(a, &k, 600_000, || async {
        let metadata = normalize_repository_metadata(&fetch(format!("repos/{r}")).await?)?;
        if !metadata["full"]
            .as_str()
            .is_some_and(|full| full.eq_ignore_ascii_case(r))
        {
            return Err("Repository identity changed".into());
        }
        Ok(metadata)
    })
    .await
}

// Validate the first inventory before spending another paginated request.
// A successful observation still requires two complete, equal inventories.
async fn stable_inventory_with<T, F, Fut>(
    endpoint: String,
    mut fetch: F,
    normalize: impl Fn(Vec<Value>) -> Result<T, String>,
    drift: &str,
) -> Result<T, String>
where
    T: PartialEq,
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    let before = normalize(fetch(endpoint.clone()).await?)?;
    let after = normalize(fetch(endpoint).await?)?;
    compare_inventory(before, after, drift)
}

fn compare_inventory<T: PartialEq>(before: T, after: T, drift: &str) -> Result<T, String> {
    if before != after {
        return Err(drift.into());
    }
    Ok(after)
}

/// Return every issue changed since a validated cursor. Stable creation-order
/// pagination avoids page shifts as issues are updated; two equal observations
/// are still required before the caller may advance its local cursor.
pub async fn issue_deltas_since(grant: &Grant, since: &str) -> Result<Vec<Value>, String> {
    issue_deltas_since_with(&grant.full, since, |endpoint| async move {
        grant.issue_inventory(apip(&endpoint).await?, true)
    })
    .await
}

async fn issue_deltas_since_with<F, Fut>(
    repo: &str,
    since: &str,
    fetch: F,
) -> Result<Vec<Value>, String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    if crate::clock::remote_time(since).is_err() {
        return Err("Invalid issue delta cursor".into());
    }
    let endpoint = format!(
        "repos/{repo}/issues?state=all&sort=created&direction=asc&per_page=100&since={since}"
    );
    stable_inventory_with(
        endpoint,
        fetch,
        normalize_issue_deltas,
        "Issue delta changed during pagination; retry with full reconciliation",
    )
    .await
}

fn normalize_issue_deltas(rows: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut deltas = Vec::new();
    for row in rows {
        let number = row["number"]
            .as_i64()
            .filter(|number| *number > 0)
            .ok_or("GitHub issue delta contains an invalid number")?;
        if !seen.insert(number) {
            return Err(format!(
                "GitHub issue delta duplicated #{number}; require full reconciliation"
            ));
        }
        if let Some(marker) = row.get("pull_request") {
            if !marker.is_object() {
                return Err(format!(
                    "GitHub issue delta #{number} has invalid PR metadata"
                ));
            }
            continue;
        }
        // Match the established full-snapshot contract: GitHub may omit the
        // user for deleted accounts, which is stored as an empty author.
        let author = row.get("user").cloned().unwrap_or(Value::Null);
        if !author.is_null()
            && !author["login"]
                .as_str()
                .is_some_and(|login| !login.is_empty())
        {
            return Err(format!(
                "GitHub issue delta #{number} has invalid author metadata"
            ));
        }
        if !matches!(row["state"].as_str(), Some("open" | "closed"))
            || !row["title"].is_string()
            || !row
                .get("body")
                .is_some_and(|body| body.is_null() || body.is_string())
            || !row["html_url"].as_str().is_some_and(|url| !url.is_empty())
            || !row["updated_at"]
                .as_str()
                .is_some_and(|value| crate::clock::remote_time(value).is_ok())
            || !row["labels"]
                .as_array()
                .is_some_and(|items| items.iter().all(|item| item["name"].is_string()))
            || !row["assignees"]
                .as_array()
                .is_some_and(|items| items.iter().all(|item| item["login"].is_string()))
        {
            return Err(format!(
                "GitHub issue delta #{number} has incomplete or invalid metadata"
            ));
        }
        deltas.push(json!({
            "number": number,
            "state": row["state"],
            "title": row["title"],
            "body": row["body"],
            "author": author,
            "updatedAt": row["updated_at"],
            "labels": row["labels"],
            "assignees": row["assignees"],
            "url": row["html_url"]
        }));
    }
    deltas.sort_by_key(|row| row["number"].as_i64().unwrap_or(0));
    Ok(deltas)
}

/// Fetch the complete open issue listing, excluding pull requests returned by REST.
/// A second inventory detects changes that could otherwise remove a live issue.
pub async fn open_issues(grant: &Grant) -> Result<Vec<Value>, String> {
    let repo = &grant.full;
    let endpoint =
        format!("repos/{repo}/issues?state=open&sort=created&direction=asc&per_page=100");
    stable_inventory_with(
        endpoint,
        |endpoint| async move { grant.issue_inventory(apip(&endpoint).await?, false) },
        normalize_open_issues,
        "Open issue inventory changed during scan; retry before reconciliation",
    )
    .await
}

#[cfg(test)]
fn reconcile_open_issues(before: Vec<Value>, after: Vec<Value>) -> Result<Vec<Value>, String> {
    compare_inventory(
        normalize_open_issues(before)?,
        normalize_open_issues(after)?,
        "Open issue inventory changed during scan; retry before reconciliation",
    )
}

/// Complete timestamp inventory for the Watcher's polling optimization.
pub async fn open_pr_updates(
    grant: &Grant,
) -> Result<std::collections::HashMap<i64, String>, String> {
    let repo = &grant.full;
    let endpoint = format!("repos/{repo}/pulls?state=open&sort=created&direction=asc&per_page=100");
    stable_inventory_with(
        endpoint,
        |endpoint| async move { grant.pull_inventory(apip(&endpoint).await?) },
        normalize_open_pr_updates,
        "Open PR timestamp inventory changed during scan",
    )
    .await
}

fn normalize_open_pr_updates(
    rows: Vec<Value>,
) -> Result<std::collections::HashMap<i64, String>, String> {
    let mut updates = std::collections::HashMap::new();
    for row in rows {
        let number = row["number"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("PR inventory contains an invalid number")?;
        let updated = row["updated_at"]
            .as_str()
            .filter(|value| crate::clock::remote_time(value).is_ok())
            .ok_or("PR inventory contains an invalid timestamp")?;
        if row["state"] != "open" || updates.insert(number, updated.to_string()).is_some() {
            return Err(format!(
                "PR #{number} changed state or was duplicated during pagination"
            ));
        }
    }
    Ok(updates)
}

#[cfg(test)]
fn reconcile_open_pr_updates(
    before: Vec<Value>,
    after: Vec<Value>,
) -> Result<std::collections::HashMap<i64, String>, String> {
    compare_inventory(
        normalize_open_pr_updates(before)?,
        normalize_open_pr_updates(after)?,
        "Open PR timestamp inventory changed during scan",
    )
}

/// Complete lightweight inventory for Hunter. Do not use capped CLI lists.
pub async fn open_pr_summaries(db: &crate::db::Db, grant: &Grant) -> Result<Vec<Value>, String> {
    open_pr_summaries_with(&grant.full, |endpoint| async move {
        grant.analysis_inventory(db, apip(&endpoint).await?).await
    })
    .await
}

pub(crate) async fn open_pr_summaries_with<F, Fut>(
    repo: &str,
    fetch: F,
) -> Result<Vec<Value>, String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    let endpoint = format!("repos/{repo}/pulls?state=open&sort=created&direction=asc&per_page=100");
    stable_inventory_with(
        endpoint,
        fetch,
        normalize_open_pr_summaries,
        "PR summary inventory changed during scan",
    )
    .await
}

#[cfg(test)]
fn reconcile_open_pr_summaries(
    before: Vec<Value>,
    after: Vec<Value>,
) -> Result<Vec<Value>, String> {
    compare_inventory(
        normalize_open_pr_summaries(before)?,
        normalize_open_pr_summaries(after)?,
        "PR summary inventory changed during scan",
    )
}

fn normalize_open_pr_summaries(rows: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut summaries = Vec::new();
    for row in rows {
        let number = row["number"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("PR inventory contains an invalid number")?;
        if !seen.insert(number)
            || row["state"] != "open"
            || !row["title"].is_string()
            || !row
                .get("body")
                .is_some_and(|body| body.is_null() || body.is_string())
        {
            return Err(format!(
                "PR #{number} has duplicate or incomplete inventory metadata"
            ));
        }
        summaries.push(json!({"number":number,"title":row["title"],"body":row["body"]}));
    }
    summaries.sort_by_key(|row| row["number"].as_i64().unwrap_or(0));
    Ok(summaries)
}

fn normalize_open_issues(rows: Vec<Value>) -> Result<Vec<Value>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut issues = Vec::new();
    for row in rows {
        let number = row["number"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("GitHub issue listing contains an invalid number")?;
        if !seen.insert(number) {
            return Err("GitHub issue listing changed during pagination (duplicate number)".into());
        }
        if let Some(marker) = row.get("pull_request") {
            if !marker.is_object() {
                return Err(format!("GitHub issue #{number} has invalid PR metadata"));
            }
            continue;
        }
        if row["state"] != "open"
            || !row["title"].is_string()
            || !row
                .get("body")
                .is_some_and(|body| body.is_null() || body.is_string())
            || !row["html_url"].as_str().is_some_and(|v| !v.is_empty())
            || !row["updated_at"]
                .as_str()
                .is_some_and(|v| crate::clock::remote_time(v).is_ok())
            || !row["created_at"]
                .as_str()
                .is_some_and(|v| crate::clock::remote_time(v).is_ok())
            || !row["labels"]
                .as_array()
                .is_some_and(|v| v.iter().all(|x| x["name"].is_string()))
            || !row["assignees"]
                .as_array()
                .is_some_and(|v| v.iter().all(|x| x["login"].is_string()))
        {
            return Err(format!(
                "GitHub issue #{number} has incomplete or invalid metadata"
            ));
        }
        issues.push(json!({
            "number":number,"title":row["title"],"body":row["body"],
            "author":row["user"],"createdAt":row["created_at"],"updatedAt":row["updated_at"],
            "labels":row["labels"],"assignees":row["assignees"],"url":row["html_url"]
        }));
    }
    issues.sort_by_key(|row| row["number"].as_i64().unwrap_or(0));
    Ok(issues)
}

#[cfg(test)]
mod issue_listing_tests {
    use super::*;

    #[test]
    fn cache_expiry_rejects_future_timestamps_and_overflow() {
        assert!(cache_is_fresh(100, 100, 10));
        assert!(cache_is_fresh(109, 100, 10));
        assert!(!cache_is_fresh(110, 100, 10));
        assert!(!cache_is_fresh(99, 100, 10));
        assert!(!cache_is_fresh(i64::MAX, i64::MIN, 10));
        assert!(!cache_is_fresh(i64::MIN, i64::MAX, 10));
        assert!(!cache_is_fresh(100, 100, 0));
        assert!(!cache_is_fresh(100, 100, -1));
    }

    #[test]
    fn github_user_identity_requires_positive_id_and_safe_login() {
        let v = json!({"login":"worker_1","id":9,"name":"Operador Técnico"});
        let normalized = normalize_user_identity(&v).unwrap();
        assert_eq!(normalized["login"], "worker_1");
        assert_eq!(normalized["name"], "Operador Técnico");
        assert_eq!(normalized["mail"], "9+worker_1@users.noreply.github.com");
        for bad in [Value::Null, json!(0), json!(-1), json!("9"), json!(1.5)] {
            let mut invalid = v.clone();
            invalid["id"] = bad;
            assert!(normalize_user_identity(&invalid).is_err());
        }
        let mut missing = v.clone();
        missing.as_object_mut().unwrap().remove("id");
        assert!(normalize_user_identity(&missing).is_err());
        for login in ["", " worker", "a@b", "a/b", "a\n", "[bot]", "a[bot][bot]"] {
            let mut invalid = v.clone();
            invalid["login"] = json!(login);
            assert!(normalize_user_identity(&invalid).is_err());
        }
        for name in [json!("a\nb"), json!("a\u{0}b"), json!(42)] {
            let mut invalid = v.clone();
            invalid["name"] = name;
            assert!(normalize_user_identity(&invalid).is_err());
        }
        let bot = normalize_user_identity(&json!({"login":"app[bot]","id":123})).unwrap();
        assert_eq!(bot["name"], "app[bot]");
        assert_eq!(bot["mail"], "123+app[bot]@users.noreply.github.com");
        let blank = normalize_user_identity(&json!({"login":"user","id":1,"name":" "})).unwrap();
        assert_eq!(blank["name"], "user");
    }

    #[tokio::test]
    async fn malformed_user_identity_cannot_populate_cache() {
        let a = App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47303,
            "apollo-office".into(),
        );
        assert!(me_with(&a, || async { Ok(json!({"login":"worker"})) })
            .await
            .is_err());
        assert!(cg(&a, "me", 3_600_000).is_none());
        let good = me_with(&a, || async { Ok(json!({"login":"worker","id":9})) })
            .await
            .unwrap();
        assert_eq!(good["mail"], "9+worker@users.noreply.github.com");
        let cached = me_with(&a, || async { Err("cache unexpectedly missed".into()) })
            .await
            .unwrap();
        assert_eq!(cached, good);
    }

    #[test]
    fn repository_admission_requires_current_owner_and_excludes_coordinator() {
        let user = json!({"login":"Owner","id":12});
        let mut repo = repository_metadata();
        repo["owner"] = user.clone();
        repo["id"] = json!(34);
        repo["disabled"] = json!(false);
        assert_eq!(
            owned_repository("owner/repo", &user, &repo).unwrap(),
            OwnedRepository {
                full: "Owner/Repo".into(),
                owner_id: 12,
                repository_id: 34,
                default_branch: "release/stable".into(),
            }
        );
        for (key, value) in [
            ("id", json!(COORDINATION_REPOSITORY_ID)),
            ("id", json!(null)),
            ("owner", json!({"id":13,"login":"Owner"})),
            ("owner", json!({"id":12,"login":"Other"})),
            ("full_name", json!("Other/Repo")),
            ("archived", json!(true)),
            ("disabled", json!(true)),
        ] {
            let mut invalid = repo.clone();
            invalid[key] = value;
            assert!(owned_repository("Owner/Repo", &user, &invalid).is_err());
        }
        assert!(reserved_repository("CROQUETE1/apollooffice-coordination"));
    }

    fn repository_metadata() -> Value {
        json!({"private": true, "fork": false, "archived": false,
            "default_branch": "release/stable", "full_name": "Owner/Repo",
            "permissions": {"push": true}})
    }

    #[test]
    fn repository_metadata_never_invents_public_visibility_or_identity() {
        let v = repository_metadata();
        let normalized = normalize_repository_metadata(&v).unwrap();
        assert_eq!(normalized["private"], true);
        assert_eq!(normalized["main"], "release/stable");
        assert_eq!(normalized["full"], "Owner/Repo");
        assert_eq!(normalized["push"], true);
        for field in ["private", "fork", "archived", "default_branch", "full_name"] {
            let mut malformed = v.clone();
            malformed.as_object_mut().unwrap().remove(field);
            assert!(
                normalize_repository_metadata(&malformed).is_err(),
                "{field}"
            );
            malformed[field] = Value::Null;
            assert!(
                normalize_repository_metadata(&malformed).is_err(),
                "{field}"
            );
        }
        for (field, value) in [
            ("private", json!("false")),
            ("archived", json!(0)),
            ("fork", json!([])),
            ("full_name", json!("owner/repo/other")),
            ("full_name", json!("owner/..")),
            ("default_branch", json!("")),
            ("default_branch", json!("main\nother")),
            ("permissions", json!({"push": "true"})),
        ] {
            let mut malformed = v.clone();
            malformed[field] = value;
            assert!(
                normalize_repository_metadata(&malformed).is_err(),
                "{field}"
            );
        }
        let mut no_permission = v;
        no_permission.as_object_mut().unwrap().remove("permissions");
        assert_eq!(
            normalize_repository_metadata(&no_permission).unwrap()["push"],
            false
        );
        no_permission["private"] = json!(false);
        assert_eq!(
            normalize_repository_metadata(&no_permission).unwrap()["private"],
            false
        );
    }

    #[tokio::test]
    async fn malformed_repository_metadata_is_not_cached() {
        let a = App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47301,
            "apollo-office".into(),
        );
        let mut invalid = repository_metadata();
        invalid.as_object_mut().unwrap().remove("private");
        assert!(meta_with(&a, "Owner/Repo", |_| async { Ok(invalid) })
            .await
            .is_err());
        assert!(cg(&a, "meta:Owner/Repo", 600_000).is_none());
        for other in ["Other/Repo", "Owner/Other"] {
            let mut redirected = repository_metadata();
            redirected["full_name"] = json!(other);
            assert!(meta_with(&a, "Owner/Repo", |_| async { Ok(redirected) })
                .await
                .is_err());
            assert!(cg(&a, "meta:Owner/Repo", 600_000).is_none());
        }
        let canonical = meta_with(&a, "owner/repo", |_| async { Ok(repository_metadata()) })
            .await
            .unwrap();
        assert_eq!(canonical["full"], "Owner/Repo");
        let good = meta_with(&a, "Owner/Repo", |endpoint| async move {
            assert_eq!(endpoint, "repos/Owner/Repo");
            Ok(repository_metadata())
        })
        .await
        .unwrap();
        assert_eq!(good["private"], true);
        let cached = meta_with(&a, "Owner/Repo", |_| async {
            Err("cached value should avoid another CLI invocation".into())
        })
        .await
        .unwrap();
        assert_eq!(cached, good);
    }

    #[tokio::test]
    async fn concurrent_identity_and_metadata_cache_misses_are_coalesced() {
        let a = App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47304,
            "apollo-office".into(),
        );
        let calls = std::cell::Cell::new(0);
        let release = tokio::sync::Notify::new();
        let mut readers = Box::pin(futures::future::join_all((0..10).map(|_| {
            me_with(&a, || async {
                calls.set(calls.get() + 1);
                release.notified().await;
                Ok(json!({"login":"worker","id":9}))
            })
        })));
        assert!(futures::poll!(&mut readers).is_pending());
        assert_eq!(calls.get(), 1);
        release.notify_one();
        let results = tokio::time::timeout(Duration::from_secs(2), readers)
            .await
            .unwrap();
        assert_eq!(calls.get(), 1);
        assert!(results
            .iter()
            .all(|v| v.as_ref().is_ok_and(|v| v["login"] == "worker")));

        calls.set(0);
        let mut readers = Box::pin(futures::future::join_all((0..10).map(|_| {
            meta_with(&a, "Owner/Repo", |endpoint| {
                assert_eq!(endpoint, "repos/Owner/Repo");
                async {
                    calls.set(calls.get() + 1);
                    release.notified().await;
                    Ok(repository_metadata())
                }
            })
        })));
        assert!(futures::poll!(&mut readers).is_pending());
        assert_eq!(calls.get(), 1);
        release.notify_one();
        let results = tokio::time::timeout(Duration::from_secs(2), readers)
            .await
            .unwrap();
        assert_eq!(calls.get(), 1);
        assert!(results
            .iter()
            .all(|v| v.as_ref().is_ok_and(|v| v["full"] == "Owner/Repo")));
    }

    #[tokio::test]
    async fn metadata_miss_cancellation_releases_only_its_key() {
        let a = App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47305,
            "apollo-office".into(),
        );
        let mut leader = Box::pin(meta_with(&a, "Owner/Repo", |_| {
            std::future::pending::<Result<Value, String>>()
        }));
        assert!(futures::poll!(&mut leader).is_pending());
        let mut follower = Box::pin(meta_with(&a, "Owner/Repo", |_| async {
            Ok(repository_metadata())
        }));
        assert!(futures::poll!(&mut follower).is_pending());
        let other = tokio::time::timeout(
            Duration::from_secs(2),
            meta_with(&a, "Owner/Other", |_| async {
                let mut value = repository_metadata();
                value["full_name"] = json!("Owner/Other");
                Ok(value)
            }),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(other["full"], "Owner/Other");
        assert!(cg(&a, "meta:Owner/Repo", 600_000).is_none());
        drop(leader);
        let value = tokio::time::timeout(Duration::from_secs(2), follower)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(value["full"], "Owner/Repo");
        assert_eq!(
            a.metadata_flights
                .locks
                .lock()
                .unwrap()
                .values()
                .filter(|entry| entry.strong_count() != 0)
                .count(),
            0
        );
    }

    fn issue(number: i64) -> Value {
        json!({"number":number,"state":"open","title":"Bug","body":null,"html_url":format!("https://github.com/o/r/issues/{number}"),
            "created_at":"2026-01-01T00:00:00Z","updated_at":"2026-01-02T00:00:00Z",
            "labels":[],"assignees":[],"user":{"login":"reporter"}})
    }

    #[tokio::test]
    async fn issue_delta_requires_two_equal_complete_paginated_observations() {
        let mut closed = issue(2);
        closed["state"] = json!("closed");
        let pull_request = json!({"number":3,"state":"closed","pull_request":{"url":"fixture"}});
        let rows = vec![issue(1), closed.clone(), pull_request];
        let mut calls = Vec::new();
        let result = issue_deltas_since_with("o/r", "2026-01-02T00:00:00Z", |endpoint| {
            calls.push(endpoint);
            let rows = if calls.len() == 1 {
                rows.clone()
            } else {
                vec![closed.clone(), issue(1), rows[2].clone()]
            };
            std::future::ready(Ok(rows))
        })
        .await
        .unwrap();

        assert_eq!(calls.len(), 2);
        assert!(calls.iter().all(|endpoint| endpoint
            == "repos/o/r/issues?state=all&sort=created&direction=asc&per_page=100&since=2026-01-02T00:00:00Z"));
        assert_eq!(result.len(), 2);
        assert_eq!(result[0]["number"], 1);
        assert_eq!(result[1]["state"], "closed");
    }

    #[tokio::test]
    async fn issue_delta_rejects_drift_duplicates_bad_metadata_and_invalid_cursor() {
        let mut calls = 0;
        let result = issue_deltas_since_with("o/r", "2026-01-02T00:00:00Z", |_| {
            calls += 1;
            let mut row = issue(1);
            if calls == 2 {
                row["title"] = json!("Changed during delta scan");
            }
            std::future::ready(Ok(vec![row]))
        })
        .await;
        assert!(result.unwrap_err().contains("changed during pagination"));
        assert_eq!(calls, 2);

        calls = 0;
        let result = issue_deltas_since_with("o/r", "2026-01-02T00:00:00Z", |_| {
            calls += 1;
            std::future::ready(Ok(vec![issue(1), issue(1)]))
        })
        .await;
        assert!(result.unwrap_err().contains("duplicated"));
        assert_eq!(calls, 1);

        let mut malformed = issue(1);
        malformed["labels"] = json!([{"name": 2}]);
        assert!(normalize_issue_deltas(vec![malformed]).is_err());
        let mut missing_body = issue(1);
        missing_body.as_object_mut().unwrap().remove("body");
        assert!(normalize_issue_deltas(vec![missing_body]).is_err());
        let mut missing_author = issue(1);
        missing_author.as_object_mut().unwrap().remove("user");
        assert_eq!(
            normalize_issue_deltas(vec![missing_author]).unwrap()[0]["author"],
            Value::Null
        );
        let mut malformed_author = issue(1);
        malformed_author["user"] = json!({});
        assert!(normalize_issue_deltas(vec![malformed_author]).is_err());

        calls = 0;
        assert!(issue_deltas_since_with("o/r", "not-a-date", |_| {
            calls += 1;
            std::future::ready(Ok(vec![]))
        })
        .await
        .is_err());
        assert_eq!(calls, 0);
    }

    #[tokio::test]
    async fn malformed_first_inventory_does_not_fetch_second() {
        async fn check<T: PartialEq + std::fmt::Debug>(
            normalize: impl Fn(Vec<Value>) -> Result<T, String>,
            valid: Value,
        ) {
            let mut calls = 0;
            let result = stable_inventory_with(
                "fixture".into(),
                |_| {
                    calls += 1;
                    std::future::ready(Ok(vec![valid.clone(), valid.clone()]))
                },
                &normalize,
                "drift",
            )
            .await;
            assert!(result.is_err());
            assert_eq!(calls, 1);

            let mut calls = 0;
            let result = stable_inventory_with(
                "fixture".into(),
                |_| {
                    calls += 1;
                    std::future::ready(Ok(vec![valid.clone()]))
                },
                &normalize,
                "drift",
            )
            .await;
            assert!(result.is_ok());
            assert_eq!(calls, 2);

            let mut calls = 0;
            let result = stable_inventory_with(
                "fixture".into(),
                |_| {
                    calls += 1;
                    let rows = if calls == 1 {
                        vec![valid.clone()]
                    } else {
                        vec![]
                    };
                    std::future::ready(Ok(rows))
                },
                &normalize,
                "drift",
            )
            .await;
            assert_eq!(result.unwrap_err(), "drift");
            assert_eq!(calls, 2);
        }

        check(normalize_open_issues, issue(1)).await;
        check(normalize_open_pr_updates, issue(1)).await;
        check(normalize_open_pr_summaries, issue(1)).await;
    }

    #[test]
    fn issue_reconciliation_detects_missing_and_changed_rows() {
        let first = issue(1);
        let second = issue(2);
        let before = vec![first.clone(), second.clone()];
        assert!(reconcile_open_issues(before.clone(), vec![second.clone(), first.clone()]).is_ok());
        assert!(reconcile_open_issues(before.clone(), vec![first.clone()]).is_err());
        let mut edited = second;
        edited["title"] = json!("Changed during scan");
        assert!(reconcile_open_issues(before, vec![first, edited]).is_err());
    }

    #[test]
    fn accepts_large_listing_and_excludes_pull_requests() {
        let mut rows: Vec<Value> = (1..=501).map(issue).collect();
        rows.push(json!({"number":502,"pull_request":{}}));
        let result = normalize_open_issues(rows).unwrap();
        assert_eq!(result.len(), 501);
        assert_eq!(result[500]["number"], 501);
        assert_eq!(result[0]["author"]["login"], "reporter");
    }

    #[test]
    fn watcher_pr_updates_require_complete_stable_inventory() {
        let row = |n| json!({"number":n,"state":"open","updated_at":"2026-01-02T00:00:00Z"});
        let rows: Vec<Value> = (1..=1001).map(row).collect();
        let mut reversed = rows.clone();
        reversed.reverse();
        let updates = reconcile_open_pr_updates(rows.clone(), reversed).unwrap();
        assert_eq!(updates.len(), 1001);
        assert_eq!(updates[&1001], "2026-01-02T00:00:00Z");
        let mut missing = rows.clone();
        missing.pop();
        assert!(reconcile_open_pr_updates(rows.clone(), missing).is_err());
        let mut changed = rows.clone();
        changed[1000]["updated_at"] = json!("2026-01-03T00:00:00Z");
        assert!(reconcile_open_pr_updates(rows.clone(), changed).is_err());
        assert!(normalize_open_pr_updates(vec![row(1), row(1)]).is_err());
        assert!(normalize_open_pr_updates(vec![json!({"number":1,"state":"open"})]).is_err());
        let mut closed = row(1);
        closed["state"] = json!("closed");
        assert!(normalize_open_pr_updates(vec![closed]).is_err());
        assert!(reconcile_open_pr_updates(vec![], vec![])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn pr_summaries_do_not_cap_or_accept_duplicate_and_incomplete_rows() {
        let row = |n| json!({"number":n,"state":"open","title":"Fix","body":null});
        let rows = (1..=1001).map(row).collect();
        assert_eq!(normalize_open_pr_summaries(rows).unwrap().len(), 1001);
        assert!(normalize_open_pr_summaries(vec![row(1), row(1)]).is_err());
        assert!(normalize_open_pr_summaries(vec![json!({"number":1})]).is_err());
        assert!(normalize_open_pr_summaries(vec![]).unwrap().is_empty());
    }

    #[test]
    fn hunter_requires_stable_complete_pr_summary_inventory() {
        let row = |n| json!({"number":n,"state":"open","title":"Fix","body":null});
        let before: Vec<Value> = (1..=1001).map(row).collect();
        let mut after = before.clone();
        after.reverse();
        assert_eq!(
            reconcile_open_pr_summaries(before.clone(), after)
                .unwrap()
                .len(),
            1001
        );
        let mut missing = before.clone();
        missing.pop();
        assert!(reconcile_open_pr_summaries(before.clone(), missing).is_err());
        for (field, value) in [
            ("body", json!("new description")),
            ("title", json!("changed title")),
            ("state", json!("closed")),
            ("number", json!(1)),
        ] {
            let mut changed = before.clone();
            changed[1000][field] = value;
            assert!(reconcile_open_pr_summaries(before.clone(), changed).is_err());
        }
        let mut incomplete = row(1001);
        incomplete.as_object_mut().unwrap().remove("body");
        assert!(normalize_open_pr_summaries(vec![incomplete]).is_err());
        assert!(reconcile_open_pr_summaries(vec![], vec![])
            .unwrap()
            .is_empty());
    }

    #[test]
    fn issue_inventory_requires_explicit_body_even_when_both_scans_agree() {
        let row = issue(1);
        assert!(reconcile_open_issues(vec![row.clone()], vec![row]).is_ok());
        let mut missing = issue(1);
        missing.as_object_mut().unwrap().remove("body");
        assert!(reconcile_open_issues(vec![missing.clone()], vec![missing]).is_err());
        let mut empty = issue(1);
        empty["body"] = json!("");
        assert!(reconcile_open_issues(vec![empty.clone()], vec![empty]).is_ok());
    }

    #[test]
    fn rejects_malformed_issue_body_and_pull_request_marker() {
        let mut row = issue(1);
        row["body"] = json!({"unexpected":true});
        assert!(normalize_open_issues(vec![row]).is_err());
        let mut row = issue(2);
        row["pull_request"] = json!(false);
        assert!(normalize_open_issues(vec![row]).is_err());
        let mut row = issue(3);
        row["body"] = json!("valid description");
        assert_eq!(normalize_open_issues(vec![row]).unwrap().len(), 1);
    }

    #[test]
    fn overlap_snapshot_detects_head_changes_and_duplicate_prs() {
        let row = json!({"number":1,"state":"open","title":"Fix","body":null,
            "head":{"sha":"a".repeat(40)},"base":{"sha":"b".repeat(40)},
            "updated_at":"2026-01-01T00:00:00Z"});
        let before = overlap_snapshot(vec![row.clone()]).unwrap();
        let mut changed = row.clone();
        changed["head"]["sha"] = json!("c".repeat(40));
        assert_ne!(before, overlap_snapshot(vec![changed]).unwrap());
        let mut missing = row.clone();
        missing.as_object_mut().unwrap().remove("body");
        assert!(overlap_snapshot(vec![missing]).is_err());
        assert!(overlap_snapshot(vec![row.clone(), row]).is_err());
    }

    #[test]
    fn overlap_cache_requires_exact_identity_and_original_freshness() {
        let identity = json!({"number":1,"head":"a","base":"b"});
        let entry = json!({"schema":2,"identity":identity,"verified_at":100,
            "paths":[{"path":"src/a.rs"}]});
        assert!(cached_overlap_paths(&entry, &identity, 100).is_some());
        let mut legacy = entry.clone();
        legacy.as_object_mut().unwrap().remove("schema");
        assert!(cached_overlap_paths(&legacy, &identity, 100).is_none());
        assert!(cached_overlap_paths(&entry, &identity, 99).is_none());
        assert!(cached_overlap_paths(&entry, &identity, 100 + OVERLAP_CACHE_MS).is_none());
        let changed = json!({"number":1,"head":"a","base":"c"});
        assert!(cached_overlap_paths(&entry, &changed, 100).is_none());
        let mut invalid = entry.clone();
        invalid["paths"] = json!([{"path":"src/a.rs"},{"path":"src/a.rs"}]);
        assert!(cached_overlap_paths(&invalid, &identity, 100).is_none());
    }

    #[test]
    fn overlap_inventory_checks_counts_duplicates_and_renames() {
        let renamed =
            json!({"filename":"src/new.rs","previous_filename":"src/old.rs","status":"renamed"});
        let paths = overlap_paths(vec![renamed.clone()], 1).unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[1]["path"], "src/old.rs");
        assert!(overlap_paths(vec![renamed.clone()], 2).is_err());
        assert!(overlap_paths(vec![renamed.clone(), renamed], 2).is_err());
        for status in [Value::Null, json!("unknown"), json!(1)] {
            assert!(
                overlap_paths(vec![json!({"filename":"src/new.rs","status":status})], 1).is_err()
            );
        }
        assert!(overlap_paths(vec![json!({"filename":"src/new.rs"})], 1).is_err());
        let copied =
            json!({"filename":"src/new.rs","status":"copied","previous_filename":"src/old.rs"});
        assert_eq!(overlap_paths(vec![copied], 1).unwrap().len(), 2);
        let previous =
            json!({"filename":"src/new.rs","status":"modified","previous_filename":"src/old.rs"});
        assert_eq!(overlap_paths(vec![previous], 1).unwrap().len(), 2);
        assert!(overlap_paths(
            vec![json!({"filename":"src/new.rs","status":"modified","previous_filename":123})],
            1
        )
        .is_err());
        assert!(
            overlap_paths(vec![json!({"filename":"src/new.rs","status":"renamed"})], 1).is_err()
        );
    }

    #[test]
    fn rejects_duplicate_and_incomplete_listing() {
        assert!(normalize_open_issues(vec![issue(1), issue(1)]).is_err());
        assert!(normalize_open_issues(vec![issue(1), json!({"number":2})]).is_err());
        assert!(normalize_open_issues(vec![]).unwrap().is_empty());
    }
}

#[derive(PartialEq, Eq)]
pub struct Rf {
    pub n: i64,
    pub rp: String,
    pub st: String,
    pub by: String,
}

// An incomplete cross-reference must not become evidence of absence. The
// source may be inaccessible (deleted or private), in which case defer this
// issue rather than authorize work from an incomplete timeline.
fn timeline_refs(rows: Vec<Value>) -> Result<Vec<Rf>, String> {
    let mut out = Vec::new();
    for event in rows {
        let kind = event["event"]
            .as_str()
            .filter(|kind| !kind.is_empty())
            .ok_or("Invalid GitHub timeline event")?;
        if kind != "cross-referenced" {
            continue;
        }
        let issue = event["source"]["issue"]
            .as_object()
            .ok_or("Cross-reference source issue unavailable")?;
        let Some(pr) = issue.get("pull_request") else {
            // Ordinary issue references have no pull_request field.
            if issue
                .get("number")
                .and_then(Value::as_i64)
                .is_some_and(|n| n > 0)
            {
                continue;
            }
            return Err("Cross-reference source has invalid issue number".into());
        };
        let number = issue
            .get("number")
            .and_then(Value::as_i64)
            .filter(|number| *number > 0)
            .ok_or("Cross-reference has invalid PR number")?;
        let repo = issue
            .get("repository")
            .and_then(|repo| repo["full_name"].as_str())
            .filter(|name| {
                name.split_once('/').is_some_and(|(owner, repo)| {
                    [owner, repo].iter().all(|part| {
                        !part.is_empty()
                            && *part != "."
                            && *part != ".."
                            && part.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
                            })
                    })
                })
            })
            .ok_or("Cross-reference has invalid PR repository")?;
        let merge = pr
            .as_object()
            .ok_or("Invalid cross-reference PR metadata")?;
        let state = match (
            issue.get("state").and_then(Value::as_str),
            merge.get("merged_at"),
        ) {
            (Some("open"), None | Some(Value::Null)) => "open",
            (Some("closed"), Some(Value::Null)) => "closed",
            (Some("closed"), Some(Value::String(at))) if crate::clock::remote_time(at).is_ok() => {
                "merged"
            }
            _ => {
                return Err(format!(
                    "Cross-reference PR {repo}#{number} has ambiguous state or merge metadata"
                ))
            }
        };
        let author = match issue.get("user") {
            None | Some(Value::Null) => "",
            Some(user) => user["login"]
                .as_str()
                .filter(|login| !login.is_empty())
                .ok_or("Cross-reference has invalid PR author")?,
        };
        out.push(Rf {
            n: number,
            rp: repo.into(),
            st: state.into(),
            by: author.into(),
        });
    }
    Ok(out)
}

async fn related_rows(grant: &Grant, endpoint: String) -> Result<Vec<Value>, String> {
    let rows = observed_api(&endpoint).await?;
    if endpoint.starts_with(&format!("repos/{}/pulls?", grant.full)) {
        grant.pull_inventory(rows)
    } else if endpoint.starts_with(&format!("repos/{}/issues/", grant.full))
        && endpoint.ends_with("/timeline?per_page=100")
    {
        grant.timeline(rows)
    } else {
        Err("Unexpected related PR inventory request".into())
    }
}

pub async fn refs(grant: &Grant, n: i64) -> Result<Vec<Rf>, String> {
    refs_with(&grant.full, n, |endpoint| related_rows(grant, endpoint)).await
}

async fn refs_with<F, Fut>(repo: &str, number: i64, mut read: F) -> Result<Vec<Rf>, String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    let mut out = timeline_refs(
        read(format!(
            "repos/{repo}/issues/{number}/timeline?per_page=100"
        ))
        .await?,
    )?;
    // GitHub search has a bounded result set. A missing related PR must
    // not authorize duplicate work merely because the search was truncated.
    let endpoint = format!("repos/{repo}/pulls?state=all&sort=created&direction=asc&per_page=100");
    let before = related_pr_inventory(read(endpoint.clone()).await?)?;
    let after = related_pr_inventory(read(endpoint).await?)?;
    if before != after {
        return Err("Related PR inventory changed during scan".into());
    }
    out.extend(related_pr_matches(repo, number, &after));
    Ok(out)
}

type IssueRefs = std::collections::BTreeMap<i64, Result<Vec<Rf>, String>>;

// Limit read-only fan-out, including requests that internally paginate.
// Wait for each group to finish; never detach work or overlap a group's
// final inventory observation with the reads it is supposed to bracket.
pub(crate) const GH_READ_BATCH: usize = 4;

// The Scout, Guard and Watcher may run simultaneously for several repositories.
// Share a budget at the transport boundary, not just within each batch.
// Other gh callers retain their existing policy; this is not a global
// GitHub rate limiter, nor a count of the HTTP requests inside gh.
static GH_OBSERVATION_SLOTS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(GH_READ_BATCH);

async fn with_observation_slot<T>(
    slots: &tokio::sync::Semaphore,
    read: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let _permit = slots
        .acquire()
        .await
        .map_err(|_| "GitHub observation budget closed")?;
    read.await
}

pub(crate) async fn observed_pr_view(
    repo: &str,
    number: i64,
    fields: &str,
) -> Result<Value, String> {
    with_observation_slot(
        &GH_OBSERVATION_SLOTS,
        ghj(
            &[
                "pr",
                "view",
                &number.to_string(),
                "-R",
                repo,
                "--json",
                fields,
            ],
            60,
        ),
    )
    .await
}

async fn observed_api(endpoint: &str) -> Result<Vec<Value>, String> {
    with_observation_slot(&GH_OBSERVATION_SLOTS, apip(endpoint)).await
}

async fn observed_detail(endpoint: &str) -> Result<Value, String> {
    with_observation_slot(&GH_OBSERVATION_SLOTS, ghj(&["api", endpoint], 60)).await
}

// One bounded, double-observed complete PR inventory per Scout batch.
// Bracket all individual timelines; a changed inventory invalidates the
// entire batch. Never reuse this observation across batches or admissions.
async fn refs_batch_with<F, Fut>(
    repo: &str,
    numbers: &[i64],
    mut read: F,
) -> Result<IssueRefs, String>
where
    F: FnMut(String) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    let unique: std::collections::BTreeSet<_> = numbers.iter().copied().collect();
    if numbers.is_empty()
        || numbers.len() > 15
        || unique.len() != numbers.len()
        || numbers.iter().any(|number| *number <= 0)
    {
        return Err("Invalid related PR batch".into());
    }
    let endpoint = format!("repos/{repo}/pulls?state=all&sort=created&direction=asc&per_page=100");
    let before = related_pr_inventory(read(endpoint.clone()).await?)?;
    let mut result = IssueRefs::new();
    for chunk in numbers.chunks(GH_READ_BATCH) {
        let reads = chunk.iter().map(|&number| {
            let pending = read(format!(
                "repos/{repo}/issues/{number}/timeline?per_page=100"
            ));
            async move { (number, pending.await.and_then(timeline_refs)) }
        });
        result.extend(futures::future::join_all(reads).await);
    }
    let after = related_pr_inventory(read(endpoint).await?)?;
    if before != after {
        return Err("Related PR inventory changed during scan".into());
    }
    let valid: Vec<_> = result
        .iter()
        .filter_map(|(&number, refs)| refs.is_ok().then_some(number))
        .collect();
    for (number, matches) in related_pr_matches_batch(repo, &valid, &after) {
        if let Some(Ok(refs)) = result.get_mut(&number) {
            refs.extend(matches);
        }
    }
    Ok(result)
}

pub(crate) async fn refs_batch(grant: &Grant, numbers: &[i64]) -> Result<IssueRefs, String> {
    refs_batch_with(&grant.full, numbers, |endpoint| {
        related_rows(grant, endpoint)
    })
    .await
}

#[cfg(test)]
#[tokio::test]
async fn scout_related_pr_batch_bounds_inventory_reads_and_rejects_drift() {
    let row = |body: &str| json!({"number":42,"state":"open","merged_at":null,"title":"Fixture","body":body,"user":{"login":"owner"}});
    let mut calls = Vec::new();
    let result = refs_batch_with("o/r", &[7, 8, 9], |endpoint| {
        calls.push(endpoint.clone());
        std::future::ready(if endpoint.contains("/pulls?") {
            Ok(vec![row("Fixes #7")])
        } else if endpoint.contains("/8/") {
            Err("timeline unavailable".into())
        } else {
            Ok(vec![])
        })
    })
    .await
    .unwrap();
    assert_eq!(calls.len(), 5);
    assert!(calls.first().unwrap().contains("/pulls?"));
    assert_eq!(calls.first(), calls.last());
    assert_eq!(
        calls.iter().filter(|url| url.contains("/pulls?")).count(),
        2
    );
    assert_eq!(result[&7].as_ref().unwrap()[0].n, 42);
    assert!(result[&8].is_err());
    assert!(result[&9].as_ref().unwrap().is_empty());

    let mut inventories = 0;
    let changed = refs_batch_with("o/r", &[7, 9], |endpoint| {
        std::future::ready(if endpoint.contains("/pulls?") {
            inventories += 1;
            Ok(vec![row(if inventories == 1 { "" } else { "Fixes #9" })])
        } else {
            Ok(vec![])
        })
    })
    .await;
    assert!(changed.is_err());
    assert_eq!(inventories, 2);
    assert!(refs_batch_with("o/r", &[7, 7], |_| {
        panic!("invalid batch must not access the network");
        #[allow(unreachable_code)]
        std::future::ready(Ok(vec![]))
    })
    .await
    .is_err());
}

#[cfg(test)]
#[tokio::test]
async fn scout_related_reads_overlap_but_finish_before_inventory_recheck() {
    use std::cell::Cell;

    let active = Cell::new(0);
    let peak = Cell::new(0);
    let inventories = Cell::new(0);
    let timelines = Cell::new(0);
    let numbers = [7, 8, 9, 10, 11, 12, 13];
    let result = refs_batch_with("o/r", &numbers, |endpoint| {
        let active = &active;
        let peak = &peak;
        let inventories = &inventories;
        let timelines = &timelines;
        async move {
            if endpoint.contains("/pulls?") {
                assert_eq!(active.get(), 0);
                inventories.set(inventories.get() + 1);
                return Ok(vec![]);
            }
            assert_eq!(inventories.get(), 1);
            timelines.set(timelines.get() + 1);
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            tokio::task::yield_now().await;
            active.set(active.get() - 1);
            if endpoint.contains("/8/") {
                Err("timeline unavailable".into())
            } else {
                Ok(vec![])
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(peak.get(), GH_READ_BATCH);
    assert_eq!(active.get(), 0);
    assert_eq!(inventories.get(), 2);
    assert_eq!(timelines.get(), numbers.len());
    assert!(result[&8].is_err());
    assert!(result[&13].as_ref().unwrap().is_empty());
}

#[cfg(test)]
#[tokio::test]
async fn shared_observation_budget_limits_concurrent_scout_and_guard_and_recovers() {
    use std::cell::Cell;

    let slots = tokio::sync::Semaphore::new(GH_READ_BATCH);
    let active = Cell::new(0);
    let peak = Cell::new(0);
    let requests = Cell::new(0);
    let probe = || async {
        with_observation_slot(&slots, async {
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            requests.set(requests.get() + 1);
            tokio::task::yield_now().await;
            active.set(active.get() - 1);
            Ok(vec![])
        })
        .await
    };
    let before: std::collections::BTreeMap<i64, Value> =
        (1..=8).map(|n| (n, json!({"number":n}))).collect();
    let prior = Value::Null;
    let (scout, guard) = tokio::join!(
        refs_batch_with("o/r", &[1, 2, 3, 4, 5, 6, 7, 8], |_| probe()),
        resolve_overlap_paths_with(&before, &prior, |_| probe())
    );
    assert_eq!(scout.unwrap().len(), 8);
    assert_eq!(guard.unwrap().len(), 8);
    assert_eq!(requests.get(), 18);
    assert_eq!(peak.get(), GH_READ_BATCH);
    assert_eq!(active.get(), 0);
    assert_eq!(slots.available_permits(), GH_READ_BATCH);

    let held = slots
        .acquire_many((GH_READ_BATCH - 1) as u32)
        .await
        .unwrap();
    let mut running = Box::pin(with_observation_slot(
        &slots,
        std::future::pending::<Result<(), String>>(),
    ));
    assert!(futures::poll!(&mut running).is_pending());
    assert_eq!(slots.available_permits(), 0);
    let invoked = Cell::new(false);
    let mut waiting = Box::pin(with_observation_slot(&slots, async {
        invoked.set(true);
        Ok(())
    }));
    assert!(futures::poll!(&mut waiting).is_pending());
    assert!(!invoked.get());
    drop(running);
    waiting.await.unwrap();
    assert!(invoked.get());
    drop(held);
    assert_eq!(slots.available_permits(), GH_READ_BATCH);
}

#[cfg(test)]
fn timeline_pr_fixture() -> Value {
    json!({
        "event":"cross-referenced",
        "source":{"issue":{
            "number":42, "state":"open", "repository":{"full_name":"other/repo"},
            "pull_request":{"merged_at":null}, "user":{"login":"owner"}
        }}
    })
}

#[cfg(test)]
#[test]
fn timeline_cross_references_distinguish_absence_and_uncertainty() {
    let open = timeline_pr_fixture();
    let mut merged = open.clone();
    merged["source"]["issue"]["state"] = json!("closed");
    merged["source"]["issue"]["pull_request"]["merged_at"] = json!("2026-01-02T00:00:00Z");
    let mut closed = merged.clone();
    closed["source"]["issue"]["pull_request"]["merged_at"] = Value::Null;
    let mut ordinary = open.clone();
    ordinary["source"]["issue"]
        .as_object_mut()
        .unwrap()
        .remove("pull_request");
    let mut deleted_author = open.clone();
    deleted_author["source"]["issue"]["user"] = Value::Null;
    let refs = timeline_refs(vec![
        json!({"event":"commented"}),
        ordinary,
        closed,
        merged,
        deleted_author,
    ])
    .unwrap();
    assert_eq!(refs.len(), 3);
    assert_eq!(refs[0].st, "closed");
    assert_eq!(refs[1].st, "merged");
    assert!(refs[2].by.is_empty());
    assert_eq!(live(refs).len(), 1);
    let mut missing_merge = open.clone();
    missing_merge["source"]["issue"]["pull_request"] = json!({});
    assert_eq!(
        timeline_refs(vec![missing_merge.clone()]).unwrap()[0].st,
        "open"
    );
    missing_merge["source"]["issue"]["state"] = json!("closed");
    for invalid in [
        json!({}),
        json!({"event":"cross-referenced"}),
        missing_merge,
        json!({"event":"cross-referenced","source":{"issue":{"number":0}}}),
    ] {
        assert!(timeline_refs(vec![invalid]).is_err());
    }
    for (field, value) in [
        ("number", json!(0)),
        ("state", json!("unknown")),
        ("repository", json!({"full_name":"other/repo/extra"})),
        ("pull_request", Value::Null),
        ("pull_request", json!({"merged_at":"invalid"})),
        ("user", json!({"login":17})),
    ] {
        let mut invalid = open.clone();
        invalid["source"]["issue"][field] = value;
        assert!(timeline_refs(vec![invalid]).is_err(), "{field}");
    }
}

#[cfg(test)]
#[tokio::test]
async fn related_pr_reads_fail_closed_per_issue_without_spending_extra_requests() {
    let mut calls = Vec::new();
    let single = refs_with("o/r", 7, |endpoint| {
        calls.push(endpoint);
        std::future::ready(Ok(vec![json!({"event":"cross-referenced"})]))
    })
    .await;
    assert!(single.is_err());
    assert_eq!(
        calls.len(),
        1,
        "invalid timeline must stop before inventory reads"
    );
    let mut calls = Vec::new();
    let batch = refs_batch_with("o/r", &[7, 8, 9], |endpoint| {
        calls.push(endpoint.clone());
        std::future::ready(Ok(if endpoint.contains("/7/") {
            vec![json!({"event":"cross-referenced"})]
        } else if endpoint.contains("/8/") {
            vec![timeline_pr_fixture()]
        } else {
            vec![]
        }))
    })
    .await
    .unwrap();
    assert_eq!(calls.len(), 5);
    assert_eq!(calls.first(), calls.last());
    assert!(batch[&7].is_err());
    assert_eq!(batch[&8].as_ref().unwrap()[0].rp, "other/repo");
    assert!(batch[&9].as_ref().unwrap().is_empty());
}

// Compare only the fields consumed by reference detection, not volatile
// metadata unrelated to the decision. Reject duplicate numbers and malformed
// rows even when they do not match the requested issue.
type RelatedPrInventory = std::collections::BTreeMap<i64, (String, String, String, String)>;

fn related_pr_inventory(rows: Vec<Value>) -> Result<RelatedPrInventory, String> {
    let mut inventory = RelatedPrInventory::new();
    for row in rows {
        let number = row["number"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("Related PR inventory has invalid number")?;
        if row.get("merged_at").is_none() || row.get("body").is_none() {
            return Err(format!("PR #{number} has missing merge or body metadata"));
        }
        let state = match (row["state"].as_str(), row["merged_at"].as_str()) {
            (Some("open"), None) if row["merged_at"].is_null() => "open",
            (Some("closed"), None) if row["merged_at"].is_null() => "closed",
            (Some("closed"), Some(at)) if crate::clock::remote_time(at).is_ok() => "merged",
            _ => return Err(format!("PR #{number} has invalid state or merge timestamp")),
        };
        let title = row["title"].as_str().ok_or("Invalid PR title")?;
        let body = match row["body"].as_str() {
            Some(body) => body,
            None if row["body"].is_null() => "",
            _ => return Err("Invalid PR body".into()),
        };
        let author = row["user"]["login"]
            .as_str()
            .filter(|login| !login.is_empty())
            .ok_or("Invalid PR author")?;
        if inventory
            .insert(
                number,
                (state.into(), title.into(), body.into(), author.into()),
            )
            .is_some()
        {
            return Err(format!("Duplicate related PR inventory number #{number}"));
        }
    }
    Ok(inventory)
}

fn related_pr_matches(repo: &str, issue: i64, inventory: &RelatedPrInventory) -> Vec<Rf> {
    let re = regex::Regex::new(&format!(r"#{issue}(\D|$)|issues/{issue}(\D|$)")).unwrap();
    inventory
        .iter()
        .filter(|(_, (_, title, body, _))| re.is_match(title) || re.is_match(body))
        .map(|(&number, (state, _, _, author))| Rf {
            n: number,
            rp: repo.into(),
            st: state.clone(),
            by: author.clone(),
        })
        .collect()
}

// Match all valid issues against each PR in one pass. Keep the existing
// Unicode digit boundary and deterministic PR-number ordering exactly.
fn related_pr_matches_batch(
    repo: &str,
    numbers: &[i64],
    inventory: &RelatedPrInventory,
) -> std::collections::BTreeMap<i64, Vec<Rf>> {
    let mut result: std::collections::BTreeMap<i64, Vec<Rf>> =
        numbers.iter().map(|&number| (number, Vec::new())).collect();
    if numbers.is_empty() {
        return result;
    }
    let patterns = numbers
        .iter()
        .map(|issue| format!(r"#{issue}(\D|$)|issues/{issue}(\D|$)"));
    let matcher = regex::RegexSet::new(patterns).unwrap();
    for (&number, (state, title, body, author)) in inventory {
        let title_matches = matcher.matches(title);
        let body_matches = matcher.matches(body);
        // Visit only matched patterns and emit each issue/PR pair once.
        for index in title_matches
            .iter()
            .chain(body_matches.iter().filter(|&i| !title_matches.matched(i)))
        {
            result.get_mut(&numbers[index]).unwrap().push(Rf {
                n: number,
                rp: repo.into(),
                st: state.clone(),
                by: author.clone(),
            });
        }
    }
    result
}

#[cfg(test)]
#[test]
fn batched_related_matching_preserves_individual_regex_semantics() {
    let numbers = [7, 70, 42, i64::MAX, 1];
    let rows = [
        ("#7 #70", "issues/42"),
        ("#7٣ #70", "issues/7９"),
        ("#07", "issues/042"),
        ("#7", "#7 issues/7"),
        ("#9223372036854775807", "issues/1"),
        ("issues/7x", "#70_ #42"),
        ("unrelated", ""),
    ];
    let inventory = related_pr_inventory(
        rows.iter()
            .enumerate()
            .map(|(i, (title, body))| {
                json!({"number":i+1,"state":"open","merged_at":null,
                    "title":title,"body":body,"user":{"login":"owner"}})
            })
            .collect(),
    )
    .unwrap();
    let batch = related_pr_matches_batch("o/r", &numbers, &inventory);
    for number in numbers {
        let project = |refs: &[Rf]| {
            refs.iter()
                .map(|r| (r.n, r.rp.clone(), r.st.clone(), r.by.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            project(&batch[&number]),
            project(&related_pr_matches("o/r", number, &inventory))
        );
    }
    assert!(related_pr_matches_batch("o/r", &[], &inventory).is_empty());
}

#[cfg(test)]
#[test]
fn related_pr_inventory_finds_matches_beyond_search_cap() {
    let row = |n, body: &str| json!({"number":n,"state":"open","merged_at":null,"title":"Fixture","body":body,"user":{"login":"owner"}});
    let mut rows: Vec<Value> = (1..=1001).map(|n| row(n, "")).collect();
    rows[1000]["body"] = json!("Fixes #7");
    rows[999]["body"] = json!("Fixes #70");
    rows[998]["body"] = json!("See issues/7");
    rows[998]["state"] = json!("closed");
    rows[998]["merged_at"] = json!("2026-01-02T00:00:00Z");
    let before = related_pr_inventory(rows.clone()).unwrap();
    rows.reverse();
    assert_eq!(before, related_pr_inventory(rows.clone()).unwrap());
    let matches = live(related_pr_matches("o/r", 7, &before));
    assert_eq!(
        matches.iter().map(|r| r.n).collect::<Vec<_>>(),
        vec![999, 1001]
    );
    assert_eq!(matches[0].st, "merged");
    rows.pop();
    assert_ne!(before, related_pr_inventory(rows).unwrap());
    assert!(related_pr_inventory(vec![row(1, ""), row(1, "")]).is_err());
    assert!(related_pr_inventory(vec![json!({"number":1})]).is_err());
    for field in ["merged_at", "body"] {
        let mut incomplete = row(1, "Fixes #7");
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(related_pr_inventory(vec![incomplete]).is_err());
    }
    let mut explicit_null = row(1, "");
    explicit_null["body"] = Value::Null;
    assert!(related_pr_inventory(vec![explicit_null]).is_ok());
}

pub fn live(x: Vec<Rf>) -> Vec<Rf> {
    let mut seen = std::collections::HashSet::new();
    x.into_iter()
        .filter(|p| (p.st == "open" || p.st == "merged") && seen.insert((p.rp.clone(), p.n)))
        .collect()
}

fn overlap_snapshot(rows: Vec<Value>) -> Result<std::collections::BTreeMap<i64, Value>, String> {
    let mut result = std::collections::BTreeMap::new();
    for row in rows {
        let number = row["number"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or("Invalid PR number")?;
        let sha = |v: &Value| {
            v.as_str()
                .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        };
        if row["state"] != "open"
            || !row["title"].is_string()
            || row.get("body").is_none()
            || !(row["body"].is_null() || row["body"].is_string())
            || !sha(&row["head"]["sha"])
            || !sha(&row["base"]["sha"])
            || !row["updated_at"]
                .as_str()
                .is_some_and(|s| crate::clock::remote_time(s).is_ok())
        {
            return Err("Incomplete overlap inventory metadata".into());
        }
        let entry = json!({"number":number,"title":row["title"],"body":row["body"],
            "head":row["head"]["sha"],"base":row["base"]["sha"],"updated_at":row["updated_at"]});
        if result.insert(number, entry).is_some() {
            return Err("Duplicate PR in overlap inventory".into());
        }
    }
    Ok(result)
}

fn overlap_paths(rows: Vec<Value>, expected: u64) -> Result<Vec<Value>, String> {
    if rows.len() as u64 != expected {
        return Err("Incomplete PR file inventory".into());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut paths = std::collections::BTreeSet::new();
    for row in rows {
        let path = row["filename"]
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or("Missing PR filename")?;
        if !seen.insert(path.to_string()) {
            return Err("Duplicate PR filename".into());
        }
        paths.insert(path.to_string());
        let status = row["status"].as_str().ok_or("Missing PR file status")?;
        if !matches!(
            status,
            "added" | "removed" | "modified" | "renamed" | "copied" | "changed" | "unchanged"
        ) {
            return Err("Invalid PR file status".into());
        }
        if matches!(status, "renamed" | "copied") || !row["previous_filename"].is_null() {
            let previous = row["previous_filename"]
                .as_str()
                .filter(|p| !p.is_empty())
                .ok_or("Missing previous PR filename")?;
            paths.insert(previous.to_string());
        }
    }
    Ok(paths.into_iter().map(|path| json!({"path":path})).collect())
}

const OVERLAP_CACHE_MS: i64 = 900_000;

fn cached_overlap_paths(entry: &Value, identity: &Value, at: i64) -> Option<Vec<Value>> {
    let verified = entry["verified_at"].as_i64()?;
    if entry["schema"] != 2
        || !cache_is_fresh(at, verified, OVERLAP_CACHE_MS)
        || entry["identity"] != *identity
    {
        return None;
    }
    let paths = entry["paths"].as_array()?;
    let mut seen = std::collections::BTreeSet::new();
    if !paths.iter().all(|row| {
        row["path"]
            .as_str()
            .is_some_and(|p| !p.is_empty() && seen.insert(p))
    }) {
        return None;
    }
    Some(paths.clone())
}

async fn fetch_overlap_paths(a: &App, grant: &Grant, p: &Value) -> Result<Vec<Value>, String> {
    let r = &grant.full;
    let number = p["number"].as_i64().ok_or("Invalid PR number")?;
    let endpoint = format!("repos/{r}/pulls/{number}");
    let read = || async {
        if grant.private() {
            with_observation_slot(&GH_OBSERVATION_SLOTS, grant.check_pr(&a.db, number)).await
        } else {
            observed_detail(&endpoint).await
        }
    };
    let detail = read().await?;
    if !grant.pull_request(&detail, number) || !grant.current(&a.db, None) {
        return Err("PR origin or approval changed before overlap scan".into());
    }
    let count = detail["changed_files"]
        .as_u64()
        .ok_or("Missing PR file count")?;
    let head = detail["head"]["sha"]
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Missing PR HEAD")?;
    if detail["number"] != number
        || detail["state"] != "open"
        || detail["title"] != p["title"]
        || detail.get("body").is_none()
        || detail["body"] != p["body"]
        || detail["head"]["sha"] != p["head"]
        || detail["base"]["sha"] != p["base"]
        || detail["updated_at"] != p["updated_at"]
    {
        return Err("PR changed before overlap scan".into());
    }
    let rows = if grant.private() {
        with_observation_slot(
            &GH_OBSERVATION_SLOTS,
            crate::origin::files(&a.db, grant, &detail),
        )
        .await?
    } else {
        observed_api(&format!("{endpoint}/files?per_page=100")).await?
    };
    let paths = overlap_paths(rows, count)?;
    let after = read().await?;
    if !grant.pull_request(&after, number)
        || !grant.current(&a.db, None)
        || after["state"] != "open"
        || after["head"]["sha"] != head
        || after["base"]["sha"] != detail["base"]["sha"]
        || after["updated_at"] != detail["updated_at"]
        || after["changed_files"] != count
        || after["title"] != p["title"]
        || after.get("body").is_none()
        || after["body"] != p["body"]
    {
        return Err("PR changed during overlap scan".into());
    }
    Ok(paths)
}

type ResolvedOverlapPaths = std::collections::BTreeMap<i64, (Vec<Value>, i64)>;

async fn resolve_overlap_paths_with<'a, F, Fut>(
    before: &'a std::collections::BTreeMap<i64, Value>,
    prior: &Value,
    mut fetch: F,
) -> Result<ResolvedOverlapPaths, String>
where
    F: FnMut(&'a Value) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    let entries: Vec<_> = before.iter().collect();
    let mut resolved = ResolvedOverlapPaths::new();
    for chunk in entries.chunks(GH_READ_BATCH) {
        let reads = chunk.iter().map(|&(number, identity)| {
            let id = number.to_string();
            let cached = cached_overlap_paths(&prior[&id], identity, now())
                .map(|paths| (paths, prior[&id]["verified_at"].as_i64().unwrap_or(0)));
            let request = if cached.is_none() {
                Some(fetch(identity))
            } else {
                None
            };
            async move {
                let paths = match cached {
                    Some(paths) => paths,
                    None => (request.ok_or("Missing overlap path request")?.await?, now()),
                };
                Ok::<_, String>((*number, paths))
            }
        });
        // Complete the current group, including on error, before returning.
        // Do not launch the next group or publish a partial cache on failure.
        for row in futures::future::join_all(reads).await {
            let (number, paths) = row?;
            resolved.insert(number, paths);
        }
    }
    Ok(resolved)
}

#[cfg(test)]
#[tokio::test]
async fn overlap_reads_bound_fanout_preserve_cache_age_and_stop_after_failure() {
    use std::cell::{Cell, RefCell};

    let before: std::collections::BTreeMap<i64, Value> =
        (1..=8).map(|n| (n, json!({"number":n}))).collect();
    let verified = now() - 1000;
    let prior = json!({"1":{"schema":2,"identity":before[&1],
        "paths":[{"path":"cached.rs"}],"verified_at":verified}});
    let active = Cell::new(0);
    let peak = Cell::new(0);
    let calls = RefCell::new(Vec::new());
    let resolved = resolve_overlap_paths_with(&before, &prior, |identity| {
        let n = identity["number"].as_i64().unwrap();
        let active = &active;
        let peak = &peak;
        let calls = &calls;
        async move {
            calls.borrow_mut().push(n);
            active.set(active.get() + 1);
            peak.set(peak.get().max(active.get()));
            tokio::task::yield_now().await;
            active.set(active.get() - 1);
            Ok(vec![json!({"path":format!("{n}.rs")})])
        }
    })
    .await
    .unwrap();
    assert_eq!(peak.get(), GH_READ_BATCH);
    assert_eq!(active.get(), 0);
    assert_eq!(*calls.borrow(), (2..=8).collect::<Vec<_>>());
    assert_eq!(resolved.len(), 8);
    assert_eq!(resolved[&1].1, verified);
    assert_eq!(resolved[&1].0, vec![json!({"path":"cached.rs"})]);

    calls.borrow_mut().clear();
    let failed = resolve_overlap_paths_with(&before, &prior, |identity| {
        let n = identity["number"].as_i64().unwrap();
        let active = &active;
        let calls = &calls;
        async move {
            calls.borrow_mut().push(n);
            active.set(active.get() + 1);
            tokio::task::yield_now().await;
            active.set(active.get() - 1);
            if n == 2 {
                Err("file inventory unavailable".into())
            } else {
                Ok(vec![])
            }
        }
    })
    .await;
    assert!(failed.is_err());
    assert_eq!(active.get(), 0);
    assert_eq!(*calls.borrow(), vec![2, 3, 4]);
}

// Index task tokens by final path component: only those tokens can match
// a file exactly or at a slash boundary. Borrow from the task text so long
// paths need neither copies nor a quadratic number of suffix hashes.
type OverlapPathIndex<'a> = std::collections::HashMap<&'a str, Vec<&'a str>>;

fn overlap_path_index(work: &str) -> OverlapPathIndex<'_> {
    static RE: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[\w./-]+\.\w+").unwrap());
    let mut index = OverlapPathIndex::new();
    for token in RE.find_iter(work).map(|m| m.as_str()) {
        let basename = token.rsplit('/').next().unwrap_or(token);
        index.entry(basename).or_default().push(token);
    }
    index
}

fn overlap_path_hit(index: &OverlapPathIndex<'_>, path: &str) -> bool {
    let basename = path.rsplit('/').next().unwrap_or(path);
    index.get(basename).is_some_and(|tokens| {
        tokens.iter().any(|token| {
            *token == path
                || token
                    .strip_suffix(path)
                    .is_some_and(|prefix| prefix.ends_with('/'))
        })
    })
}

#[cfg(test)]
#[test]
fn indexed_overlap_paths_preserve_suffix_and_boundary_semantics() {
    let mut work = "src/a.rs repo/src/a.rs src/other/a.rs xsrc/a.rs a.rs café/é.rs docs/read-me.md"
        .to_string();
    for i in 0..1500 {
        work.push_str(&format!(" repo/src/module{}/file{i}.rs", i % 17));
    }
    let re = regex::Regex::new(r"[\w./-]+\.\w+").unwrap();
    let tokens: Vec<_> = re.find_iter(&work).map(|m| m.as_str()).collect();
    let index = overlap_path_index(&work);
    let mut paths: Vec<String> = [
        "a.rs",
        "src/a.rs",
        "src/other/a.rs",
        "other/a.rs",
        "rc/a.rs",
        "src/missing/a.rs",
        "xsrc/a.rs",
        "café/é.rs",
        "é.rs",
        "docs/read-me.md",
        "read-me.md",
        "a.rs/",
        "",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    paths.extend((0..3000).map(|i| format!("src/module{}/file{i}.rs", i % 17)));
    for path in &paths {
        let expected = tokens.iter().any(|token| {
            *token == path.as_str()
                || token
                    .strip_suffix(path.as_str())
                    .is_some_and(|prefix| prefix.ends_with('/'))
        });
        assert_eq!(overlap_path_hit(&index, path), expected, "{path}");
    }
    assert!(overlap_path_hit(&index, "src/a.rs"));
    assert!(!overlap_path_hit(&index, "rc/a.rs"));
    assert!(!overlap_path_hit(
        &overlap_path_index("xsrc/a.rs"),
        "src/a.rs"
    ));
    assert!(!overlap_path_hit(&overlap_path_index(""), "src/a.rs"));
}

pub async fn twins(a: &App, r: &str, w: &str) -> Result<(Vec<Value>, Vec<Value>), String> {
    let grant = &Grant::read(&a.db, r, None)?;
    twins_with(
        a,
        r,
        w,
        |endpoint| async move {
            let rows = observed_api(&endpoint).await?;
            if !grant.current(&a.db, None) {
                return Err("Approval changed during overlap inventory".into());
            }
            grant.analysis_inventory(&a.db, rows).await
        },
        |identity| async move { fetch_overlap_paths(a, grant, &identity).await },
    )
    .await
}

async fn twins_with<R, RF, F, FF>(
    a: &App,
    r: &str,
    w: &str,
    mut read: R,
    mut fetch: F,
) -> Result<(Vec<Value>, Vec<Value>), String>
where
    R: FnMut(String) -> RF,
    RF: std::future::Future<Output = Result<Vec<Value>, String>>,
    F: FnMut(Value) -> FF,
    FF: std::future::Future<Output = Result<Vec<Value>, String>>,
{
    let fs = overlap_path_index(w);
    let endpoint = format!("repos/{r}/pulls?state=open&sort=created&direction=asc&per_page=100");
    let key = if a.coordinator.is_some() {
        let grant = Grant::read(&a.db, r, None)?;
        format!(
            "private_overlap:{}:{}:{}",
            grant.owner_id,
            grant.repository_id,
            grant.generation()
        )
    } else {
        format!("overlap_inventory:{r}")
    };
    // Coalesce cold file reads from simultaneous Guard requests for the
    // same repository. Each caller still independently brackets its result
    // with fresh complete inventories and validates cache identities.
    let lock = a.metadata_flights.lock(&key);
    let _guard = lock.lock().await;
    let before = overlap_snapshot(read(endpoint.clone()).await?)?;
    let prior = cg(a, &key, OVERLAP_CACHE_MS).unwrap_or(Value::Null);
    let mut resolved =
        resolve_overlap_paths_with(&before, &prior, |identity| fetch(identity.clone())).await?;
    let mut next = serde_json::Map::new();
    let mut h = Vec::new();
    let mut o = Vec::new();
    for (number, identity) in &before {
        let id = number.to_string();
        let (paths, verified_at) = resolved
            .remove(number)
            .ok_or("Incomplete resolved overlap inventory")?;
        next.insert(
            id,
            json!({"schema":2,"identity":identity,"paths":paths,"verified_at":verified_at}),
        );
        let hit = paths.iter().any(|x| {
            let path = x["path"].as_str().unwrap_or("");
            overlap_path_hit(&fs, path)
        });
        let mut p = identity.clone();
        p["files"] = json!(paths);
        if hit {
            h.push(p);
        } else {
            o.push(p);
        }
    }
    if overlap_snapshot(read(endpoint).await?)? != before {
        return Err("Open PR inventory changed during overlap scan".into());
    }
    // Publish only a complete, revalidated inventory. Cache hits do not renew
    // the original file verification time; removed PRs disappear from the cache.
    cs(a, &key, &Value::Object(next));
    Ok((h, o))
}

#[cfg(test)]
#[tokio::test]
async fn guard_concurrent_scans_coalesce_files_but_recheck_each_inventory() {
    use std::cell::Cell;

    let a = App::new(
        crate::db::Db::mem(),
        std::env::temp_dir(),
        47306,
        "apollo-office".into(),
    );
    let row = json!({"number":1,"state":"open","title":"Fix","body":null,
        "head":{"sha":"a".repeat(40)},"base":{"sha":"b".repeat(40)},
        "updated_at":"2026-01-01T00:00:00Z"});
    let inventory_calls = Cell::new(0);
    let file_calls = Cell::new(0);
    let release = tokio::sync::Notify::new();
    let read = |_| {
        inventory_calls.set(inventory_calls.get() + 1);
        std::future::ready(Ok(vec![row.clone()]))
    };
    let fetch = |_| async {
        file_calls.set(file_calls.get() + 1);
        release.notified().await;
        Ok(vec![json!({"path":"src/a.rs"})])
    };
    let mut first = Box::pin(twins_with(&a, "o/r", "src/a.rs", read, fetch));
    assert!(futures::poll!(&mut first).is_pending());
    let mut second = Box::pin(twins_with(&a, "o/r", "src/b.rs", read, fetch));
    assert!(futures::poll!(&mut second).is_pending());
    assert_eq!(inventory_calls.get(), 1);
    assert_eq!(file_calls.get(), 1);
    assert!(cg(&a, "overlap_inventory:o/r", OVERLAP_CACHE_MS).is_none());
    release.notify_one();
    let (first, second) = tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(first, second)
    })
    .await
    .unwrap();
    let (hit, miss) = first.unwrap();
    assert_eq!(hit.len(), 1);
    assert!(miss.is_empty());
    let (hit, miss) = second.unwrap();
    assert!(hit.is_empty());
    assert_eq!(miss.len(), 1);
    assert_eq!(inventory_calls.get(), 4);
    assert_eq!(file_calls.get(), 1);
    let saved = cg(&a, "overlap_inventory:o/r", OVERLAP_CACHE_MS).unwrap();

    let attempts = Cell::new(0);
    let drift = twins_with(
        &a,
        "o/r",
        "src/a.rs",
        |_| {
            let mut observed = row.clone();
            attempts.set(attempts.get() + 1);
            if attempts.get() == 2 {
                observed["head"]["sha"] = json!("c".repeat(40));
            }
            std::future::ready(Ok(vec![observed]))
        },
        |_| async { Err("warm cache must avoid another file read".into()) },
    )
    .await;
    assert!(drift.is_err());
    assert_eq!(attempts.get(), 2);
    assert_eq!(
        cg(&a, "overlap_inventory:o/r", OVERLAP_CACHE_MS).unwrap(),
        saved
    );
}

pub async fn files(r: &str, p: &str) -> Vec<Value> {
    ghj(&["api", &format!("repos/{r}/contents/{p}")], 60)
        .await
        .ok()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

pub async fn file(r: &str, p: &str) -> Option<String> {
    let v = ghj(&["api", &format!("repos/{r}/contents/{p}")], 60)
        .await
        .ok()?;
    let b = v["content"].as_str()?.replace(['\n', '\r'], "");
    use base64::Engine;
    String::from_utf8(base64::engine::general_purpose::STANDARD.decode(b).ok()?).ok()
}

pub fn pick_ci(
    names: &[String],
    pkg: Option<&str>,
    mk: Option<&str>,
    xtask: bool,
) -> (String, String) {
    let has = |n: &str| names.iter().any(|x| x == n);
    if has("Cargo.toml") {
        if xtask {
            return ("cargo xtask ci".into(), String::new());
        }
        return ("cargo test --workspace".into(), String::new());
    }
    if has("package.json") {
        let p: Value = pkg
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or(json!({}));
        let t = p["scripts"]["test"].as_str().unwrap_or("");
        if !t.is_empty() && !t.contains("no test specified") {
            let (m, i) = if has("pnpm-lock.yaml") {
                ("pnpm", "pnpm install --frozen-lockfile")
            } else if has("yarn.lock") {
                ("yarn", "yarn install --frozen-lockfile")
            } else if has("package-lock.json") {
                ("npm", "npm ci")
            } else {
                ("npm", "npm install")
            };
            return (format!("{m} test"), i.into());
        }
    }
    if has("go.mod") {
        return ("go test ./...".into(), String::new());
    }
    if has("pyproject.toml")
        || has("pytest.ini")
        || has("setup.py")
        || has("setup.cfg")
        || has("tox.ini")
    {
        let e = if has("pyproject.toml") || has("setup.py") {
            " -e ."
        } else {
            ""
        };
        let i = if has("requirements-dev.txt") {
            format!("python3 -m venv .venv && . .venv/bin/activate && pip install -q -r requirements-dev.txt{e}")
        } else if has("tool/requirements-test.txt") {
            format!("python3 -m venv .venv && . .venv/bin/activate && pip install -q -r tool/requirements-test.txt{e}")
        } else if has("requirements.txt") {
            format!("python3 -m venv .venv && . .venv/bin/activate && pip install -q pytest -r requirements.txt{e}")
        } else {
            format!("python3 -m venv .venv && . .venv/bin/activate && pip install -q pytest{e}")
        };
        return (". .venv/bin/activate && pytest".into(), i);
    }
    if has("Makefile")
        && mk
            .map(|m| m.lines().any(|l| l.starts_with("test:")))
            .unwrap_or(false)
    {
        return ("make test".into(), String::new());
    }
    (String::new(), String::new())
}

fn python_version(value: &str) -> Option<String> {
    let value = value.trim();
    regex::Regex::new(r"^3\.(12|13|14)(\.[0-9]{1,2})?$")
        .unwrap()
        .is_match(value)
        .then(|| value.to_string())
}

fn workflow_python_version(text: &str) -> Option<String> {
    if !text.contains("actions/setup-python@") {
        return None;
    }
    let pattern = regex::Regex::new(
        r#"(?m)^\s+python-version:\s*['\"]?(3\.(?:12|13|14)(?:\.[0-9]{1,2})?)['\"]?\s*(?:#.*)?$"#,
    )
    .unwrap();
    let versions: std::collections::BTreeSet<String> = pattern
        .captures_iter(text)
        .filter_map(|m| python_version(&m[1]))
        .collect();
    if versions.len() == 1 {
        versions.into_iter().next()
    } else {
        None
    }
}

fn isolated_python_setup(setup: &str, version: &str) -> String {
    let Some(version) = python_version(version) else {
        return setup.to_string();
    };
    // Only a validated version reaches this constant worker-only bootstrap.
    // Never copy run scripts, shell fragments or credentials from CI YAML.
    let prefix=format!("python3 -m venv .venv-bootstrap && .venv-bootstrap/bin/python -m pip install -q uv==0.13.3 && .venv-bootstrap/bin/uv venv --no-project --managed-python --seed --python {version} .venv");
    setup.replacen("python3 -m venv .venv", &prefix, 1)
}

pub(crate) trait Project {
    const REQUIRE_COMPLETE: bool;
    async fn names(&mut self, directory: &str) -> crate::github_http::Result<Vec<String>>;
    async fn text(&mut self, path: &str) -> crate::github_http::Result<Option<String>>;
}

struct Contents<'a>(&'a str);

impl Project for Contents<'_> {
    const REQUIRE_COMPLETE: bool = false;

    async fn names(&mut self, directory: &str) -> crate::github_http::Result<Vec<String>> {
        Ok(files(self.0, directory)
            .await
            .into_iter()
            .filter_map(|f| f["name"].as_str().map(String::from))
            .collect())
    }

    async fn text(&mut self, path: &str) -> crate::github_http::Result<Option<String>> {
        Ok(file(self.0, path).await)
    }
}

pub async fn detect(r: &str) -> (String, String) {
    suggest(&mut Contents(r)).await.unwrap_or_default()
}

async fn workflow_version<P: Project>(
    project: &mut P,
) -> crate::github_http::Result<Option<String>> {
    const MAX_WORKFLOWS: usize = 4;
    let mut files = project.names(".github/workflows").await?;
    files.retain(|name| name.ends_with(".yml") || name.ends_with(".yaml"));
    let safe = |name: &String| {
        name.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    };
    if P::REQUIRE_COMPLETE && (files.len() > MAX_WORKFLOWS || !files.iter().all(safe)) {
        return Err(crate::github_http::Error::Invalid);
    }
    files.retain(safe);
    files.sort();
    let mut versions = std::collections::BTreeSet::new();
    for name in files.into_iter().take(MAX_WORKFLOWS) {
        if let Some(text) = project.text(&format!(".github/workflows/{name}")).await? {
            if let Some(v) = workflow_python_version(&text) {
                versions.insert(v);
            }
        }
    }
    Ok(if versions.len() == 1 {
        versions.into_iter().next()
    } else {
        None
    })
}

pub(crate) async fn suggest<P: Project>(
    project: &mut P,
) -> crate::github_http::Result<(String, String)> {
    let mut names = project.names("").await?;
    let has = |name: &str| names.iter().any(|entry| entry == name);
    if has("Cargo.toml") {
        let xtask = has("xtask")
            || has(".cargo")
                && project
                    .text(".cargo/config.toml")
                    .await?
                    .is_some_and(|text| text.contains("xtask"));
        return Ok(pick_ci(&names, None, None, xtask));
    }
    let package = if has("package.json") {
        project.text("package.json").await?
    } else {
        None
    };
    let (ci, mut setup) = pick_ci(&names, package.as_deref(), None, false);
    if setup.starts_with("python3 -m venv .venv")
        && has("pyproject.toml")
        && !has("requirements-dev.txt")
        && has("tool")
        && project
            .names("tool")
            .await?
            .iter()
            .any(|entry| entry == "requirements-test.txt")
    {
        names.push("tool/requirements-test.txt".into());
        setup = pick_ci(&names, package.as_deref(), None, false).1;
    }
    if ci.is_empty() && names.iter().any(|entry| entry == "Makefile") {
        let makefile = project.text("Makefile").await?;
        return Ok(pick_ci(
            &names,
            package.as_deref(),
            makefile.as_deref(),
            false,
        ));
    }
    if setup.starts_with("python3 -m venv .venv") {
        let mut version = if names.iter().any(|entry| entry == ".python-version") {
            project
                .text(".python-version")
                .await?
                .and_then(|s| python_version(&s))
        } else {
            None
        };
        if version.is_none() && names.iter().any(|entry| entry == ".github") {
            version = workflow_version(project).await?;
        }
        if let Some(version) = version {
            setup = isolated_python_setup(&setup, &version);
        }
    }
    Ok((ci, setup))
}

#[cfg(test)]
mod t {
    use super::*;

    #[test]
    fn ci_python_runtime_is_validated_and_isolated_in_the_worker() {
        let workflow="      - uses: actions/setup-python@v6\n        with:\n          python-version: '3.13'\n          cache: pip\n";
        assert_eq!(workflow_python_version(workflow), Some("3.13".into()));
        assert!(
            workflow_python_version(&format!("{workflow}          python-version: '3.12'\n"))
                .is_none()
        );
        assert!(workflow_python_version("python-version: '${{ matrix.python }}'").is_none());
        let setup="python3 -m venv .venv && . .venv/bin/activate && pip install -q -r tool/requirements-test.txt -e .";
        let isolated = isolated_python_setup(setup, "3.13");
        assert!(isolated.contains("--managed-python --seed --python 3.13 .venv"));
        assert!(isolated.ends_with("pip install -q -r tool/requirements-test.txt -e ."));
        assert!(!isolated.contains("sudo"));
        for value in [
            "3.13;id",
            "../python",
            "3.13 && curl evil",
            "${PYTHON}",
            "2.7",
        ] {
            assert!(python_version(value).is_none());
            assert_eq!(isolated_python_setup(setup, value), setup);
        }
    }

    #[test]
    fn lives() {
        let r = |n: i64, st: &str| Rf {
            n,
            rp: "o/r".into(),
            st: st.into(),
            by: "x".into(),
        };
        let l = live(vec![
            r(1, "merged"),
            r(1, "merged"),
            r(2, "closed"),
            r(3, "open"),
        ]);
        assert_eq!(l.iter().map(|p| p.n).collect::<Vec<_>>(), vec![1, 3]);
    }

    #[test]
    fn ci() {
        let n = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pick_ci(&n(&["Cargo.toml", "xtask"]), None, None, true).0,
            "cargo xtask ci"
        );
        assert_eq!(
            pick_ci(&n(&["Cargo.toml"]), None, None, false).0,
            "cargo test --workspace"
        );
        assert_eq!(
            pick_ci(
                &n(&["package.json", "pnpm-lock.yaml"]),
                Some(r#"{"scripts":{"test":"vitest run"}}"#),
                None,
                false
            ),
            ("pnpm test".into(), "pnpm install --frozen-lockfile".into())
        );
        assert_eq!(
            pick_ci(
                &n(&["package.json"]),
                Some(r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#),
                None,
                false
            )
            .0,
            ""
        );
        assert_eq!(
            pick_ci(&n(&["go.mod"]), None, None, false).0,
            "go test ./..."
        );
        assert!(pick_ci(&n(&["pyproject.toml"]), None, None, false)
            .0
            .ends_with("pytest"));
        assert!(pick_ci(&n(&["pyproject.toml"]), None, None, false)
            .1
            .ends_with(" -e ."));
        assert_eq!(pick_ci(&n(&["pyproject.toml","tool/requirements-test.txt"]),None,None,false),
            (". .venv/bin/activate && pytest".into(),"python3 -m venv .venv && . .venv/bin/activate && pip install -q -r tool/requirements-test.txt -e .".into()));
        assert!(
            pick_ci(&n(&["pytest.ini", "requirements.txt"]), None, None, false)
                .1
                .ends_with("-r requirements.txt")
        );
        assert_eq!(
            pick_ci(
                &n(&["Makefile"]),
                None,
                Some("all:\n\ttrue\ntest:\n\t./t.sh\n"),
                false
            )
            .0,
            "make test"
        );
        assert_eq!(pick_ci(&n(&["README.md"]), None, None, false).0, "");
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "gh_http_tests.rs"]
mod http_acceptance;
