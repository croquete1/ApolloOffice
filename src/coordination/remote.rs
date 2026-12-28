use super::{identifier, ledger, Entry, Stage, CONTROL, OWNER, ROOT, TREE};
use crate::db::Db;
use crate::github_http::{Api, Error, Result};
use crate::repository::Grant;
use reqwest::Method;
use serde_json::{json, Value};

fn commit_url(sha: &str) -> String {
    format!("https://api.github.com/repos/{CONTROL}/git/commits/{sha}")
}

fn reference(branch: &str, response: &Value) -> Result<String> {
    let obj = &response["object"];
    let sha = obj["sha"]
        .as_str()
        .filter(|s| identifier(s, 40))
        .ok_or(Error::Invalid)?;
    if response["ref"] != format!("refs/heads/{branch}")
        || obj["type"] != "commit"
        || response["url"]
            != format!("https://api.github.com/repos/{CONTROL}/git/refs/heads/{branch}")
        || obj["url"] != commit_url(sha)
    {
        return Err(Error::Invalid);
    }
    Ok(sha.to_owned())
}

async fn tip(api: &mut impl Api, branch: &str) -> Result<String> {
    let row = api
        .get(&format!("repos/{CONTROL}/git/ref/heads/{branch}"))
        .await?;
    reference(branch, &row)
}

async fn sole_collaborator(api: &mut impl Api) -> Result<bool> {
    // The default affiliation is all. Transport rejects any pagination,
    // including a short first page that still has a Link header.
    let rows = api.get(&format!("repos/{CONTROL}/collaborators")).await?;
    let Some([owner]) = rows.as_array().map(Vec::as_slice) else {
        return Ok(false);
    };
    Ok(owner["id"] == OWNER
        && owner["login"] == "croquete1"
        && owner["type"] == "User"
        && owner["url"] == "https://api.github.com/users/croquete1"
        && owner["permissions"]["admin"] == true
        && owner["permissions"]["push"] == true)
}

pub(super) async fn repository(api: &mut impl Api) -> Result<()> {
    let owner = api.get("user").await?;
    if owner["id"] != OWNER || owner["login"] != "croquete1" {
        return Err(Error::Revoked);
    }
    let repo = api.get(&format!("repos/{CONTROL}")).await?;
    if repo["id"] != crate::gh::COORDINATION_REPOSITORY_ID
        || repo["full_name"] != CONTROL
        || repo["owner"]["id"] != OWNER
        || repo["owner"]["login"] != "croquete1"
        || repo["archived"] != false
        || repo["disabled"] != false
        || repo["fork"] != false
        || repo["default_branch"] != "main"
        || repo["private"] != true
        || repo["visibility"] != "private"
        || repo["permissions"]["push"] != true
        || !sole_collaborator(api).await?
        || tip(api, "main").await? != ROOT
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

fn commit(entry: &Entry, row: &Value) -> Result<String> {
    let sha = row["sha"]
        .as_str()
        .filter(|s| identifier(s, 40))
        .ok_or(Error::Invalid)?;
    let parent = &entry.parent;
    if sha == ROOT
        || sha == parent
        || entry.sha.as_deref().is_some_and(|s| s != sha)
        || row["url"] != commit_url(sha)
        || row["tree"]["sha"] != TREE
        || row["tree"]["url"] != format!("https://api.github.com/repos/{CONTROL}/git/trees/{TREE}")
        || row["message"] != entry.record.message()?
        || !row["parents"].as_array().is_some_and(|parents| {
            matches!(parents.as_slice(),
            [p] if p["sha"]==*parent && p["url"]==commit_url(parent))
        })
    {
        return Err(Error::Invalid);
    }
    Ok(sha.into())
}

fn branch(entry: &Entry) -> String {
    format!("apollo/v1/{}", entry.record.task)
}

async fn verify_object(api: &mut impl Api, entry: &Entry) -> Result<()> {
    let sha = entry.sha.as_deref().ok_or(Error::Invalid)?;
    let row = api
        .get(&format!("repos/{CONTROL}/git/commits/{sha}"))
        .await?;
    commit(entry, &row)?;
    Ok(())
}

pub(super) async fn verify(api: &mut impl Api, entry: &Entry) -> Result<()> {
    verify_object(api, entry).await?;
    let sha = entry.sha.as_deref().ok_or(Error::Invalid)?;
    if tip(api, &branch(entry)).await? != sha {
        return Err(Error::Conflict);
    }
    Ok(())
}

// A push and creation share one ref. Replaying a confirmed push is only
// valid through consecutive, explicitly unsent attempts of the same PR.
pub(super) async fn verify_unsent_history(
    api: &mut impl Api,
    previous: &Entry,
    latest: &Entry,
) -> Result<()> {
    // Four repository reads, steps - 1 parents, both stored objects and
    // the final tip. Longer histories require reconciliation outside this call.
    let steps = latest
        .record
        .seq
        .checked_sub(previous.record.seq)
        .ok_or(Error::Invalid)?;
    if steps < 2 || !steps.is_multiple_of(2) || steps > u64::from(super::LIMIT - 6) {
        return Err(Error::Conflict);
    }
    let mut expected = latest.record.clone();
    let mut sha = latest.parent.clone();
    for _ in 1..steps {
        expected.seq -= 1;
        expected.phase = if expected.seq.is_multiple_of(2) {
            super::Phase::NotSent
        } else {
            super::Phase::Intent
        };
        let row = api
            .get(&format!("repos/{CONTROL}/git/commits/{sha}"))
            .await?;
        let parent = row["parents"][0]["sha"].as_str().ok_or(Error::Invalid)?;
        let entry = Entry {
            record: expected.clone(),
            stage: Stage::Confirmed,
            sha: Some(sha),
            parent: parent.into(),
        };
        entry.raw()?;
        commit(&entry, &row)?;
        sha = parent.into();
    }
    if previous.sha.as_deref() != Some(&sha) {
        return Err(Error::Conflict);
    }
    verify_object(api, previous).await?;
    verify(api, latest).await
}

pub(super) fn confirm(db: &Db, g: &Grant, mut entry: Entry, active: bool) -> Result<Entry> {
    if entry.stage == Stage::Publishing {
        let old = entry.clone();
        entry.stage = Stage::Confirmed;
        ledger::write(db, g, Some(&old), &entry, active)?;
    }
    if entry.stage != Stage::Confirmed {
        return Err(Error::Conflict);
    }
    ledger::check(&db.0.lock().unwrap(), g, &entry, active)?;
    Ok(entry)
}

/// A failed GET is never permission to replace a ref. Even a confirmed
/// absence only authorizes creation, which GitHub rejects on collision.
pub(super) async fn publish(
    api: &mut impl Api,
    db: &Db,
    g: &Grant,
    previous: Option<&Entry>,
    entry: Entry,
    active: bool,
) -> Result<Entry> {
    let observed = publish_observed(api, db, g, previous, entry, active).await?;
    confirm(db, g, observed, active)
}

pub(super) async fn publish_first_intent(
    api: &mut impl Api,
    db: &Db,
    g: &Grant,
    first: Entry,
    operation: &str,
) -> Result<Entry> {
    let observed = publish_observed(api, db, g, None, first, true).await?;
    // The full readback is also the precondition of the next intent. No
    // intervening async work or separate confirmation commit is allowed.
    let intent = ledger::reserve_first(db, g, &observed, operation)?;
    let result = send_prepared(api, db, g, intent, true).await?;
    confirm(db, g, result, true)
}

async fn publish_observed(
    api: &mut impl Api,
    db: &Db,
    g: &Grant,
    previous: Option<&Entry>,
    entry: Entry,
    active: bool,
) -> Result<Entry> {
    entry.raw()?;
    repository(api).await?;
    let name = branch(&entry);
    if let Some(old) = previous {
        verify(api, old).await?;
    } else {
        match tip(api, &name).await {
            Err(Error::Missing) => {}
            Ok(_) => return Err(Error::Conflict),
            Err(error) => return Err(error),
        }
    }
    ledger::write(db, g, previous, &entry, active)?;
    send_prepared(api, db, g, entry, active).await
}

async fn send_prepared(
    api: &mut impl Api,
    db: &Db,
    g: &Grant,
    mut entry: Entry,
    active: bool,
) -> Result<Entry> {
    ledger::check(&db.0.lock().unwrap(), g, &entry, active)?;
    let name = branch(&entry);
    let advance = entry.record.seq > 0;
    let author = json!({"name":"Apollo Office","email":"coordination@apollo.invalid"});
    let created = api
        .call(
            Method::POST,
            &format!("repos/{CONTROL}/git/commits"),
            Some(
                json!({"tree":TREE,"parents":[entry.parent],"message":entry.record.message()?,
            "author":author,"committer":author}),
            ),
        )
        .await?;
    let sha = commit(&entry, &created)?;
    let old = entry.clone();
    entry.sha = Some(sha.clone());
    entry.stage = Stage::Publishing;
    ledger::write(db, g, Some(&old), &entry, active)?;
    let observed = api
        .get(&format!("repos/{CONTROL}/git/commits/{sha}"))
        .await?;
    commit(&entry, &observed)?;
    repository(api).await?;
    if advance && tip(api, &name).await? != entry.parent {
        return Err(Error::Conflict);
    }
    ledger::check(&db.0.lock().unwrap(), g, &entry, active)?;
    let result = if advance {
        api.call(
            Method::PATCH,
            &format!("repos/{CONTROL}/git/refs/heads/{name}"),
            Some(json!({"sha":sha,"force":false})),
        )
        .await
    } else {
        api.call(
            Method::POST,
            &format!("repos/{CONTROL}/git/refs"),
            Some(json!({"ref":format!("refs/heads/{name}"),"sha":sha})),
        )
        .await
    };
    match result {
        Ok(row) if reference(&name, &row)? == sha => {}
        Ok(_) => return Err(Error::Invalid),
        Err(Error::Unavailable | Error::Conflict) => {}
        Err(error) => return Err(error),
    }
    // A lost response can be reconciled, but never by replaying the write.
    repository(api).await?;
    verify(api, &entry).await?;
    Ok(entry)
}
