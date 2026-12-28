//! Confirm the same owner, pull request and review decision on every page.
use crate::github_http::COMMENTS_PER_PAGE;
use crate::origin::{graphql, guarded_request, issue, Bound, Error, GitHub, Grant, Result, Value};

// Missing, repeated or unresolved threads never authorize a merge.
#[derive(Default)]
pub(crate) struct ThreadScan {
    ids: std::collections::BTreeSet<String>,
    cursors: std::collections::BTreeSet<String>,
    total: Option<u64>,
}

impl ThreadScan {
    pub(crate) fn accept(
        &mut self,
        threads: &Value,
    ) -> std::result::Result<Option<String>, &'static str> {
        let total = threads["totalCount"]
            .as_u64()
            .ok_or("missing thread count")?;
        if self.total.is_some_and(|previous| previous != total) {
            return Err("thread count changed during pagination");
        }
        self.total = Some(total);
        let nodes = threads["nodes"]
            .as_array()
            .ok_or("missing review threads")?;
        for node in nodes {
            let id = node["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("missing thread id")?;
            if node["isResolved"] != true || !self.ids.insert(id.to_string()) {
                return Err("unresolved, invalid or repeated review thread");
            }
        }
        match threads["pageInfo"]["hasNextPage"].as_bool() {
            Some(false) if self.ids.len() as u64 == total => Ok(None),
            Some(true) if !nodes.is_empty() && (self.ids.len() as u64) < total => {
                let cursor = threads["pageInfo"]["endCursor"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("missing thread cursor")?;
                if !self.cursors.insert(cursor.to_string()) {
                    return Err("repeated thread cursor");
                }
                Ok(Some(cursor.to_string()))
            }
            _ => Err("incomplete thread inventory"),
        }
    }
}

impl ThreadScan {
    fn verified_page(
        &mut self,
        data: &Value,
        grant: &Grant,
        pull: &Value,
        decision: &Value,
    ) -> Result<Option<String>> {
        let remote = graphql::pull(data, grant, pull)?;
        if data["data"]["repository"]["id"] != pull["base"]["repo"]["node_id"]
            || remote["id"] != pull["node_id"]
            || remote["isDraft"] != false
            || remote["mergeable"] != "MERGEABLE"
            || remote["mergeStateStatus"] != "CLEAN"
            || remote.get("reviewDecision") != Some(decision)
            || !(decision.is_null() || decision == "APPROVED")
        {
            return Err(Error::Revoked);
        }
        let threads = &remote["reviewThreads"];
        let nodes = threads["nodes"].as_array().ok_or(Error::Invalid)?;
        let remaining = issue::size(&threads["totalCount"])?
            .checked_sub(self.ids.len())
            .ok_or(Error::Invalid)?;
        let last = &threads["pageInfo"];
        if nodes.len() != remaining.min(COMMENTS_PER_PAGE)
            || last["hasNextPage"] != (remaining > COMMENTS_PER_PAGE)
        {
            return Err(Error::Invalid);
        }
        for thread in nodes {
            graphql::node(&thread["id"])?;
            if thread["pullRequest"]["id"] != pull["node_id"] {
                return Err(Error::Revoked);
            }
        }
        let end = last.get("endCursor").ok_or(Error::Invalid)?;
        if nodes.is_empty() {
            if !end.is_null() {
                return Err(Error::Invalid);
            }
        } else if self.cursors.contains(graphql::node(end)?) {
            return Err(Error::Invalid);
        }
        self.accept(threads).map_err(|_| Error::Invalid)
    }
}

pub(super) async fn resolved(
    api: &mut Bound<'_, GitHub>,
    pull: &Value,
    decision: &Value,
) -> Result<()> {
    let grant = api.grant;
    let db = api.db;
    let number = crate::origin::positive(&pull["number"])?;
    let mut scan = ThreadScan::default();
    let mut cursor: Option<String> = None;
    for _ in 0..issue::MAX_PAGES {
        let data = guarded_request(
            db,
            || grant.current(db, None),
            || {
                api.api
                    .merge_threads(&grant.full, number, cursor.as_deref())
            },
        )
        .await?;
        cursor = scan.verified_page(&data, grant, pull, decision)?;
        if cursor.is_none() {
            return Ok(());
        }
    }
    Err(Error::Invalid)
}
