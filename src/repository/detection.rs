//! A single authenticated request to suggest test commands. Registering a
//! repository pins its identity without approving work or fetching any files.
use super::registration::{register_legacy, Operator, Selection};
use super::Grant;
use crate::coordination::OWNER;
use crate::db::Db;
use crate::gh;
use crate::github_http::{Api, Error, GitHub, Page, Result};
use crate::origin;
use serde_json::{json, Value};

mod objects;

// Two complete source checks, a commit, and bounded, non-recursive
// reads of the root, configuration directories and selected blobs.
const DETECTION_REQUESTS: u32 = 32;

struct Reader<'a> {
    db: &'a Db,
    profile: &'a Operator<'a>,
    selected: &'a Selection,
    api: GitHub,
}

impl Api for Reader<'_> {
    async fn request(
        &mut self,
        method: reqwest::Method,
        path: &str,
        data: Option<Value>,
        page: Page,
    ) -> Result<Value> {
        if method != reqwest::Method::GET || data.is_some() {
            return Err(Error::Revoked);
        }
        origin::guarded_read(&mut self.api, self.db, path, page, || {
            self.selected.current(self.db, self.profile)
        })
        .await
    }
}

pub(crate) async fn preview(
    db: &Db,
    profile: &Operator<'_>,
    full: &str,
    body: &Value,
) -> Result<Value> {
    if body["access"] != "read_once" {
        return Err(Error::Revoked);
    }
    let selected = Selection::from_request(db, profile, full, body)?;
    let Some(repository_id) = selected.repository_id else {
        return register_legacy(db, profile, selected).await;
    };
    crate::actions::quota_ready(db)?;
    let api = GitHub::operator(DETECTION_REQUESTS).await?;
    let mut reader = Reader {
        db,
        profile,
        selected: &selected,
        api,
    };
    // Empty generation cannot authorize jobs. Only use the identity to
    // verify the owner, branch, push, associated PR and commit history.
    let identity = Grant {
        full: full.into(),
        owner_id: OWNER,
        repository_id,
        generation: String::new(),
        profile: super::Profile::Observation,
    };
    let base = origin::head(&mut reader, &identity).await?;
    let mut project = objects::Project::open(&mut reader, full, &base.sha).await?;
    let (ci, setup) = gh::suggest(&mut project).await?;
    if origin::head(&mut reader, &identity).await? != base || !selected.current(db, profile) {
        return Err(Error::Revoked);
    }
    Ok(json!({"ci":ci, "setup":setup, "source_sha":base.sha}))
}
