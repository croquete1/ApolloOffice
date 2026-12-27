//! A private comment must use the exact client that observed its target.
//! Neither a stored recovery receipt nor a second CLI login can publish.
use super::{
    graphql, guarded_request, inspect, operator, receipt, reviews, same_pull, Api, Bound, Error,
    GitHub, Grant, Result, Value, SOURCE_REQUESTS,
};
use crate::app::Ax;
use crate::coordination::{Effect, Operation};
use crate::db::Db;
use reqwest::Method;

type Outcome<T> = std::result::Result<T, String>;

pub(crate) struct Target<'a> {
    api: Bound<'a, GitHub>,
    number: i64,
    observed: &'a Value,
    view: Value,
    login: String,
}

impl<'a> Target<'a> {
    pub(crate) async fn open(
        a: &'a Ax,
        grant: &'a Grant,
        number: i64,
        observed: &'a Value,
        author: Option<&str>,
    ) -> Outcome<Self> {
        if a.coordinator.is_none() || receipt::validate_pull(grant, number, observed).is_err() {
            return Err("Private comment target unavailable".into());
        }
        // One independent PR view, one login, the full source check,
        // one POST and its readback share a single response budget.
        let api = operator(&a.db, grant, None, SOURCE_REQUESTS + 4).await?;
        Self::observe(api, number, observed, author).await
    }

    pub(super) async fn observe(
        mut api: Bound<'a, GitHub>,
        number: i64,
        observed: &'a Value,
        author: Option<&str>,
    ) -> Outcome<Self> {
        if !matches!(api.access, super::Access::Active(None)) || !api.grant.private() {
            return Err("Private comment authorization unavailable".into());
        }
        api.api.limit_bytes(crate::sh::MAX_GH_STDOUT);
        let (login, view) = Self::check(&mut api, number, observed, author)
            .await
            .map_err(|_| "Private comment identity or target changed")?;
        Ok(Self {
            api,
            number,
            observed,
            view,
            login,
        })
    }

    async fn check(
        api: &mut Bound<'_, GitHub>,
        number: i64,
        observed: &Value,
        author: Option<&str>,
    ) -> Result<(String, Value)> {
        let grant = api.grant;
        let db = api.db;
        let user = api.get("user").await?;
        let login = user["login"].as_str().ok_or(Error::Invalid)?;
        if !grant.owner(&user) || author.is_some_and(|expected| login != expected) {
            return Err(Error::Revoked);
        }
        let data = guarded_request(
            db,
            || grant.current(db, None),
            || api.api.comment_target(&grant.full, number),
        )
        .await?;
        let view = graphql::pull(&data, grant, observed)?;
        if data["data"]["viewer"]["login"] != login {
            return Err(Error::Revoked);
        }
        Ok((login.to_owned(), view.clone()))
    }

    pub(crate) fn view(&self) -> &Value {
        &self.view
    }

    // Repeat the REST and source checks after coordination. A moved or
    // replaced PR cannot reuse the first view even if its HEAD is unchanged.
    pub(crate) async fn prepare(mut self) -> Outcome<Comment<'a>> {
        let grant = self.api.grant;
        let fresh = inspect(&mut self.api, grant, Some(self.number))
            .await
            .ok()
            .and_then(|verified| verified.pull)
            .ok_or("Comment source unavailable")?;
        if receipt::validate_pull(grant, self.number, &fresh).is_err()
            || !same_pull(self.observed, &fresh)
        {
            return Err("Private comment source changed".into());
        }
        Ok(Comment {
            api: self.api,
            number: self.number,
            login: self.login,
        })
    }
}

pub(crate) struct Comment<'a> {
    api: Bound<'a, GitHub>,
    number: i64,
    login: String,
}

impl Comment<'_> {
    // Consume this permission even on an unavailable response. The caller
    // has already committed the uncertain state for a read-only recovery.
    pub(crate) async fn post(
        mut self,
        a: &Ax,
        operation: &Operation,
        effect: Option<&Effect>,
        body: &str,
        pending: impl Fn(&rusqlite::Transaction<'_>) -> rusqlite::Result<bool> + Sync,
    ) -> Outcome<Created> {
        let db: &Db = &a.db;
        let grant = self.api.grant;
        let effect = effect.ok_or("Private comment reservation unavailable")?;
        if !std::ptr::eq(db, self.api.db) || body.trim().is_empty() {
            return Err("Private comment binding unavailable".into());
        }
        let current = || {
            !a.hold("watcher") && operation.authorizes_pull(a, grant, self.number, effect, &pending)
        };
        let path = format!("repos/{}/issues/{}/comments", grant.full, self.number);
        let data = serde_json::json!({"body":body});
        let row = guarded_request(db, current, || {
            self.api.api.call(Method::POST, &path, Some(data))
        })
        .await
        .map_err(|_| "Private comment delivery uncertain")?;
        let proof = confirm(grant, self.number, &self.login, body, &row)
            .map_err(|_| "Unconfirmed private comment receipt")?;
        let path = format!("repos/{}/issues/comments/{}", grant.full, proof.id);
        let readback = guarded_request(db, current, || self.api.api.get(&path))
            .await
            .map_err(|_| "Private comment readback unavailable")?;
        let actual = confirm(grant, self.number, &self.login, body, &readback)
            .map_err(|_| "Private comment readback invalid")?;
        if actual != proof {
            return Err("Private comment changed during readback".into());
        }
        Ok(proof)
    }
}

#[derive(Eq, PartialEq)]
pub(crate) struct Created {
    id: i64,
    node: String,
    created: String,
    updated: String,
}

impl Created {
    pub(crate) fn matches(&self, row: &Value) -> bool {
        row["id"] == self.id
            && row["node_id"] == self.node
            && row["created_at"] == self.created
            && row["updated_at"] == self.updated
    }
}

fn confirm(grant: &Grant, number: i64, login: &str, body: &str, row: &Value) -> Result<Created> {
    let node = receipt_node(grant, number, row)?;
    if row["user"]["login"] != login || row["body"] != body {
        return Err(Error::Revoked);
    }
    Ok(Created {
        id: super::positive(&row["id"])?,
        node: node.into(),
        created: row["created_at"].as_str().ok_or(Error::Invalid)?.into(),
        updated: row["updated_at"].as_str().ok_or(Error::Invalid)?.into(),
    })
}

pub(super) fn receipt_node<'r>(grant: &Grant, number: i64, row: &'r Value) -> Result<&'r str> {
    let id = super::positive(&row["id"])?;
    reviews::dated(row)?;
    if !grant.owner(&row["user"])
        || row["user"]["type"] != "User"
        || row["issue_url"]
            != format!(
                "https://api.github.com/repos/{}/issues/{number}",
                grant.full
            )
        || row["url"]
            != format!(
                "https://api.github.com/repos/{}/issues/comments/{id}",
                grant.full
            )
    {
        return Err(Error::Revoked);
    }
    row["node_id"]
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= 1024 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or(Error::Invalid)
}
