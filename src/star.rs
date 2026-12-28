use crate::app::Ax;
use crate::db::now;
use crate::pa;
use serde_json::{json, Value};
use std::time::Duration;

pub fn repo() -> String {
    std::env::var("APOLLO_OFFICE_STAR_REPO")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "Silvertree2010/ApolloOffice".into())
}

const STAR_QUERY: &str = "query($owner:String!,$name:String!){repository(owner:$owner,name:$name){nameWithOwner visibility viewerHasStarred}}";

fn observation(repo: &str, result: &serde_json::Value) -> Option<(bool, bool)> {
    if result.get("errors").is_some() {
        return None;
    }
    let entry = &result["data"]["repository"];
    if !entry["nameWithOwner"].as_str()?.eq_ignore_ascii_case(repo) {
        return None;
    }
    let public = match entry["visibility"].as_str()? {
        "PUBLIC" => true,
        "PRIVATE" | "INTERNAL" => false,
        _ => return None,
    };
    Some((public, entry["viewerHasStarred"].as_bool()?))
}

pub async fn check(a: &Ax) {
    if a.coordinator.is_some() {
        return;
    }
    let r = repo();
    let Some((owner, name)) = r.split_once('/') else {
        return;
    };
    let result = crate::sh::ghj(
        &[
            "api",
            "graphql",
            "-f",
            &format!("query={STAR_QUERY}"),
            "-f",
            &format!("owner={owner}"),
            "-f",
            &format!("name={name}"),
        ],
        30,
    )
    .await;
    let state = match result.ok().and_then(|v| observation(&r, &v)) {
        Some((public, has)) => json!({"repo":r,"pub":public,"has":has,"t":now()}),
        None => json!({"repo":r,"t":now()}),
    };
    a.db.ks("star", &state);
}

pub(crate) fn try_show(a: &Ax) -> rusqlite::Result<bool> {
    if a.coordinator.is_some() {
        return Ok(false);
    }
    let s = a.db.try_kg("star")?.unwrap_or(Value::Null);
    let later = match a.db.try_kg("star_later")? {
        None => 0,
        Some(value) => value.as_i64().ok_or(rusqlite::Error::InvalidQuery)?,
    };
    let merged =
        a.db.try_n("select count(*) from prs where st='merged'", pa![])? > 0;

    Ok(s["pub"].as_bool() == Some(true)
        && s["has"].as_bool() == Some(false)
        && s["repo"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(&repo()))
        && later < now()
        && merged)
}

pub async fn star(a: &Ax) -> Result<(), String> {
    if a.coordinator.is_some() {
        return Err("disabled in private installations".into());
    }
    crate::sh::gh(
        &["api", "-X", "PUT", &format!("user/starred/{}", repo())],
        30,
    )
    .await?;
    let mut s = a.db.kg("star");
    s["has"] = json!(true);
    a.db.ks("star", &s);
    Ok(())
}

pub fn later(a: &Ax) {
    a.db.ks("star_later", &json!(now() + 86_400_000));
}

pub fn spawn(a: Ax) {
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        loop {
            check(&a).await;
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_show_propagates_sqlite_read_failures() {
        let db = crate::db::Db::mem();
        let app = std::sync::Arc::new(crate::app::App::new(
            db.clone(),
            std::env::temp_dir(),
            1,
            "x".into(),
        ));
        db.0.lock().unwrap().execute_batch("drop table kv").unwrap();

        assert!(try_show(&app).is_err());
    }

    #[test]
    fn only_a_complete_matching_observation_can_prompt() {
        let mut result = json!({"data":{"repository":{
            "nameWithOwner":"Org/Repo","visibility":"PUBLIC","viewerHasStarred":false
        }}});
        assert_eq!(observation("org/repo", &result), Some((true, false)));
        assert_eq!(observation("org/other", &result), None);
        result["data"]["repository"]["viewerHasStarred"] = json!(true);
        assert_eq!(observation("org/repo", &result), Some((true, true)));
        result["errors"] = json!([{"message":"unavailable"}]);
        assert_eq!(observation("org/repo", &result), None);
        assert_eq!(
            observation(
                "org/repo",
                &json!({"data":{"repository":{
                    "nameWithOwner":"Org/Repo","visibility":"PUBLIC"
                }}})
            ),
            None
        );
    }
}
