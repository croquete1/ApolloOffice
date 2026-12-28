//! Private Hunter history may only use findings produced by this installation
//! for the approved repository. Older free-form reports stay in the database.
use crate::db::{Db, Job};
use crate::repository::Grant;
use rusqlite::{Connection, Error, Result};
use serde_json::{json, Value};

// An empty result also describes a particular checkout. Preserve any
// unexpected branch, commit or worktree instead of resetting it on failure.
pub(super) async fn checkout(a: &super::Ax, j: &Job) -> super::R<()> {
    let expected = j.s("base");
    let branch = j.s("br");
    let stale = || {
        super::X::Defer("Hunter checkout changed or incomplete; preserve for reconciliation".into())
    };
    if !crate::db::valid_git_sha(&expected) || crate::origin::branch_segment(&branch).is_err() {
        return Err(stale());
    }
    let script = format!(
        r#"{}
git rev-parse --verify HEAD || exit 1
git symbolic-ref --quiet HEAD || exit 1
git status --porcelain=v1 -z -uall --ignore-submodules=none"#,
        super::CI_OBJECT_GUARD
    );
    super::kill(a, j)?;
    let observation = super::git_observation(a, j, &script)
        .await
        .map_err(|_| stale())?;
    if observation != format!("{expected}\nrefs/heads/{branch}\n") {
        return Err(stale());
    }
    super::kill(a, j)
}

pub(super) async fn confirm(a: &super::Ax, j: &Job, grant: &Grant) -> super::R<()> {
    super::kill(a, j)?;
    if grant.private() {
        let expected =
            serde_json::from_value::<crate::origin::Snapshot>(j.d["private_source"].clone())
                .map_err(|_| super::X::Defer("Hunter source unavailable".into()))?;
        super::source::refresh(a, j, grant, Some(&expected)).await?;
        checkout(a, j).await?;
    }
    super::kill(a, j)
}

pub(super) fn evidence(parent: &Job, g: &Grant) -> Result<Value> {
    let source =
        serde_json::from_value::<crate::origin::Snapshot>(parent.d["private_source"].clone())
            .map_err(|_| Error::InvalidQuery)?;
    if !g.private()
        || !g.source_current(parent)
        || parent.repo != g.full
        || parent.kind != "hunt"
        || parent.id <= 0
        || parent.num != 0
        || parent.pr.is_some()
        || source.topic.is_some()
        || !crate::db::valid_git_sha(&source.base.sha)
        || crate::origin::branch_segment(&source.base.branch).is_err()
        || parent.d["mn"] != source.base.branch
        || parent.d["base"] != source.base.sha
    {
        return Err(Error::InvalidQuery);
    }
    Ok(
        json!({"parent":parent.id,"started":parent.t0,"owner":g.owner_id,
        "repository":g.repository_id,"activation":g.generation(),"source":source}),
    )
}

fn complete_report(data: &Value) -> bool {
    let (Some(title), Some(body)) = (data["title"].as_str(), data["body"].as_str()) else {
        return false;
    };
    data["hunt"]["title"] == data["title"]
        && !title.trim().is_empty()
        && !body.trim().is_empty()
        && title.len() + 2 + body.len() <= crate::wk::GUARD_INPUT_LIMIT
        && ["where", "proof"].iter().all(|field| {
            data["hunt"][field]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty() && s.len() <= crate::wk::GUARD_INPUT_LIMIT)
        })
}

pub(super) fn stamp(parent: &Job, g: &Grant, data: &Value) -> Result<Value> {
    let mut child = data.clone();
    if !child.is_object()
        || child.get("hunt_origin").is_some()
        || child.get("at").is_some()
        || !complete_report(&child)
    {
        return Err(Error::InvalidQuery);
    }
    child["hunt_origin"] = evidence(parent, g)?;
    child["at"] = parent.d["base"].clone();
    Ok(child)
}

pub(super) fn receipt(id: i64, child: &Value) -> Value {
    json!({"job":id,"hunt":child["hunt"],"body":child["body"],"title":child["title"],
          "origin":child["hunt_origin"],"at":child["at"]})
}

fn read(db: &Db, id: i64) -> Result<Job> {
    read_in(&db.0.lock().unwrap(), id)
}

fn read_in(c: &Connection, id: i64) -> Result<Job> {
    let observed = Db::observe_retry_on(c, id)?;
    if crate::codex_usage::unique_json(observed.version().0)
        .ok()
        .as_ref()
        != Some(&observed.job.d)
    {
        return Err(Error::InvalidQuery);
    }
    Ok(observed.job)
}

fn recorded(db: &Db, g: &Grant, j: &Job) -> Result<()> {
    recorded_in(&db.0.lock().unwrap(), g, j)
}

fn recorded_in(c: &Connection, g: &Grant, j: &Job) -> Result<()> {
    let source = &j.d["hunt_origin"];
    let id = source["parent"]
        .as_i64()
        .filter(|n| *n > 0 && *n != j.id)
        .ok_or(Error::InvalidQuery)?;
    let parent = read_in(c, id)?;
    if !g.current_in(c, Some(id))?
        || !g.current_in(c, Some(j.id))?
        || j.repo != g.full
        || j.kind != "fix"
        || j.num != 0
        || !j.hunt()
        || !complete_report(&j.d)
        || ["api", "actions", "ext", "after", "source_comments"]
            .iter()
            .any(|key| j.d.get(*key).is_some())
        || j.url != format!("https://github.com/{}", g.full)
        || parent.d["hunter_result"] != 1
        || parent.d["hunter_child"] != receipt(j.id, &j.d)
        || j.d["at"] != parent.d["base"]
        || source != &evidence(&parent, g)?
    {
        return Err(Error::InvalidQuery);
    }
    Ok(())
}

pub(crate) fn verify(db: &Db, g: &Grant, j: &Job) -> std::result::Result<(), String> {
    check_in(&db.0.lock().unwrap(), g, j)
        .map_err(|_| "Private Hunter receipt unavailable or changed".to_owned())
}

pub(crate) fn check_in(c: &Connection, g: &Grant, j: &Job) -> Result<()> {
    if g.private() && (j.hunt() || j.d.get("hunt_origin").is_some()) {
        recorded_in(c, g, j)?;
    }
    Ok(())
}

pub(crate) fn vet_candidates(db: &Db, g: &Grant, id: i64) -> Result<Vec<Value>> {
    let rows = db.try_all(
        "select id, d from jobs where repo=? and num=0 and kind='fix' and id<>?
         and st not in ('drop','done') and (st<>'vet' or id<?) order by id desc",
        crate::pa![g.full.clone(), id, id],
    )?;
    if !g.private() {
        return Ok(rows);
    }
    // An unresolved active report cannot be silently ignored or used to
    // disqualify another job. Only authenticated local receipts supply text.
    for row in &rows {
        let candidate = row["id"].as_i64().ok_or(Error::InvalidQuery)?;
        let item = read(db, candidate)?;
        if candidate == id
            || item.repo != g.full
            || item.kind != "fix"
            || item.num != 0
            || matches!(item.st.as_str(), "done" | "drop")
            || (item.st == "vet" && candidate >= id)
            || item.d != row["d"]
            || !g.source_current(&item)
            || !g.current(db, Some(candidate))
        {
            return Err(Error::InvalidQuery);
        }
        if item.d.get("hunt_origin").is_some() {
            recorded(db, g, &item)?;
        } else if item.d["actions"].is_object() {
            crate::actions::check_in(&db.0.lock().unwrap(), g, &item)?;
        } else {
            crate::db::followup::recorded(db, g, &item)?;
        }
    }
    if !g.current(db, Some(id)) {
        return Err(Error::InvalidQuery);
    }
    Ok(rows)
}

pub(super) fn history(db: &Db, g: &Grant) -> Result<Vec<String>> {
    if !g.private() || !g.current(db, None) {
        return Err(Error::InvalidQuery);
    }
    let ids = db.try_all(
        "select j.id from jobs j join repository_jobs b on b.job=j.id
        where j.repo=? and b.owner_id=? and b.repository_id=? and j.num=0
        and j.kind='fix' and j.st<>'drop' order by j.id desc",
        crate::pa![g.full.clone(), g.owner_id, g.repository_id],
    )?;
    let mut rows = Vec::new();
    for row in ids {
        let id = row["id"].as_i64().ok_or(Error::InvalidQuery)?;
        let item = read(db, id)?;
        if !g.current(db, Some(id))
            || item.repo != g.full
            || item.kind != "fix"
            || item.num != 0
            || item.st == "drop"
        {
            return Err(Error::InvalidQuery);
        }
        let text = if item.d.get("hunt_origin").is_some() {
            recorded(db, g, &item)?;
            format!(
                "{}\n  where: {}",
                item.s("title"),
                item.d["hunt"]["where"]
                    .as_str()
                    .ok_or(Error::InvalidQuery)?
            )
        } else if let Some(title) = crate::actions::history_title(db, g, id)? {
            title
        } else {
            // Preserve deduplication visibility without passing historical
            // report text to a model. Open PRs are verified separately.
            "report content excluded from private processing".into()
        };
        rows.push(format!("office find #{id}: {text}"));
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{coordination::tests::two_installations, pa, pipe::persist_hunter_result_tx};
    const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn private_history_requires_both_receipts_and_never_uses_legacy_report_text() {
        let ((a, g), _) = two_installations();
        let db = &a.db;
        db.run("update rp set ci='true',hunt=1", pa![]);
        let stale = g;
        let g = Grant::read(db, &stale.full, None).unwrap();
        assert_ne!(g.generation(), stale.generation());
        let historical = db.jnew(
            &g.full,
            0,
            "fix",
            "untrusted",
            "",
            "done",
            "",
            json!({
                "title":"external content","ext":{"where":"external context","src":"old uploader"}
            }),
            None,
            0.0,
        );
        let id = db.jnew(
            &g.full,
            0,
            "hunt",
            "Hunter",
            "",
            "hunt",
            "",
            json!({
                "h":"docker","mn":"main","base":BASE,
                "private_grant":g.evidence(),
                "private_source":{"base":{"branch":"main","sha":BASE},"topic":null}
            }),
            None,
            0.0,
        );
        let mut parent = db.jg(id).unwrap();
        let data = json!({"title":"Approved","body":"reproduce",
            "hunt":{"title":"Approved","where":"src/lib.rs","proof":"result"}});
        assert_eq!(
            persist_hunter_result_tx(&a, &mut parent, Some(&data)).unwrap(),
            Some(1)
        );
        let child = parent.d["hunter_child"]["job"].as_i64().unwrap();
        let mut item = db.jg(child).unwrap();
        assert_eq!(item.d["at"], BASE);
        assert!(verify(db, &stale, &item).is_err());
        assert!(history(db, &stale).is_err());
        assert!(verify(db, &g, &item).is_ok());
        let inventory = history(db, &g).unwrap();
        assert_eq!(inventory.len(), 2);
        assert!(inventory[0].contains("Approved"));
        assert!(inventory[1].contains(&format!("#{historical}:")));
        assert!(!inventory.join(" ").contains("external"));
        let next = db.jnew(
            &g.full,
            0,
            "fix",
            "next",
            "",
            "vet",
            "",
            json!({}),
            None,
            0.0,
        );
        let rows = vet_candidates(db, &g, next).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["id"], child);
        assert_eq!(rows[0]["d"]["body"], "reproduce");
        assert!(vet_candidates(db, &g, child).unwrap().is_empty());
        db.run("update jobs set st='vet' where id=?", pa![historical]);
        assert!(vet_candidates(db, &g, next).is_err());
        db.run("update jobs set st='done' where id=?", pa![historical]);
        assert!(vet_candidates(db, &stale, next).is_err());
        assert_eq!(vet_candidates(db, &g, next).unwrap(), rows);
        item.d["body"] = json!("unverified");
        assert!(verify(db, &g, &item).is_err());
        db.run(
            "update jobs set d=json_set(d,'$.hunt.where','other') where id=?",
            pa![child],
        );
        assert!(history(db, &g).is_err());
        assert!(vet_candidates(db, &g, next).is_err());
        db.run(
            "update jobs set d=json_set(d,'$.hunt.where','src/lib.rs') where id=?",
            pa![child],
        );
        assert!(history(db, &g).is_ok());
        assert_eq!(vet_candidates(db, &g, next).unwrap(), rows);
        db.run("delete from repository_jobs where job=?", pa![id]);
        assert!(history(db, &g).is_err());
        assert!(vet_candidates(db, &g, next).is_err());
        assert!(verify(db, &g, &db.jg(child).unwrap()).is_err());
    }

    #[test]
    fn empty_hunter_result_needs_the_same_pinned_source_as_a_finding() {
        let ((a, g), _) = two_installations();
        let db = &a.db;
        db.run("update rp set ci='true',hunt=1", pa![]);
        let g = Grant::read(db, &g.full, None).unwrap();
        let data = json!({"h":"docker","mn":"main","base":BASE,
            "private_grant":g.evidence(),
            "private_source":{"base":{"branch":"main","sha":BASE},"topic":null}});
        let id = db.jnew(
            &g.full,
            0,
            "hunt",
            "Hunter",
            "",
            "hunt",
            "",
            data.clone(),
            None,
            0.0,
        );
        for field in ["base", "private_grant", "private_source", "mn"] {
            let mut invalid = data.clone();
            invalid[field] = Value::Null;
            db.jset(id, &[("d", invalid.clone())]);
            let mut job = db.jg(id).unwrap();
            assert!(persist_hunter_result_tx(&a, &mut job, None).is_err());
            assert_eq!(db.jg(id).unwrap().d, invalid);
        }
        db.jset(id, &[("d", data)]);
        let mut job = db.jg(id).unwrap();
        assert_eq!(
            persist_hunter_result_tx(&a, &mut job, None).unwrap(),
            Some(0)
        );
        assert_eq!(db.jg(id).unwrap().d["hunter_result"], 0);
    }

    #[test]
    fn lost_hunter_authorization_rolls_back_both_rows() {
        let ((a, g), _) = two_installations();
        let db = &a.db;
        db.run("update rp set ci='true',hunt=1", pa![]);
        let g = Grant::read(db, &g.full, None).unwrap();
        let id = db.jnew(
            &g.full,
            0,
            "hunt",
            "Hunter",
            "",
            "hunt",
            "",
            json!({
                "h":"docker","mn":"main","base":BASE,
                "private_grant":g.evidence(),
                "private_source":{"base":{"branch":"main","sha":BASE},"topic":null}
            }),
            None,
            0.0,
        );
        let mut parent = db.jg(id).unwrap();
        let data = json!({"title":"Approved","body":"reproduce",
            "hunt":{"title":"Approved","where":"src/lib.rs","proof":"result"}});
        db.0.lock().unwrap().execute_batch("create trigger lose_finding after update of d on jobs when old.kind='hunt'
            begin delete from repository_jobs where job=json_extract(new.d,'$.hunter_child.job'); end;").unwrap();
        assert!(persist_hunter_result_tx(&a, &mut parent, Some(&data)).is_err());
        assert_eq!(
            db.n("select count(*) from jobs where kind='fix'", vec![]),
            0
        );
        assert!(db.jg(id).unwrap().d.get("hunter_result").is_none());
        db.0.lock()
            .unwrap()
            .execute_batch("drop trigger lose_finding")
            .unwrap();
        assert_eq!(
            persist_hunter_result_tx(&a, &mut parent, Some(&data)).unwrap(),
            Some(1)
        );
    }
}
