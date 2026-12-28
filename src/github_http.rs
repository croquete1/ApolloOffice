//! Fixed-origin transport for private GitHub operations. Keep credentials
//! out of process arguments, error strings and automatically replayed writes.
use reqwest::{header, Client, Method, StatusCode, Url};
use serde_json::Value;
use std::time::Duration;

const MAX_BODY: usize = 8 * 1024 * 1024;
const QUOTA_RESERVE: u64 = 20;
const DEFAULT_PAUSE_MS: i64 = 3_600_000;

#[cfg(test)]
pub(crate) mod fixture;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Error {
    Invalid,
    Unavailable,
    Missing,
    Conflict,
    Quota(i64),
    Storage,
    Revoked,
}

impl From<rusqlite::Error> for Error {
    fn from(_: rusqlite::Error) -> Self {
        Error::Storage
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

mod pagination;
pub(crate) use pagination::{CommitFeed, Discussion, Page, COMMENTS_PER_PAGE, COMMIT_PAGE_SIZE};

pub(crate) trait Api {
    fn request(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
        page: Page,
    ) -> impl std::future::Future<Output = Result<Value>> + Send;

    fn call(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
    ) -> impl std::future::Future<Output = Result<Value>> + Send {
        self.request(method, path, data, Page::Complete)
    }

    fn get_page(
        &mut self,
        path: &str,
        page: Page,
    ) -> impl std::future::Future<Output = Result<Value>> + Send {
        self.request(Method::GET, path, None, page)
    }

    fn get(&mut self, path: &str) -> impl std::future::Future<Output = Result<Value>> + Send {
        self.call(Method::GET, path, None)
    }
}

#[derive(Clone)]
pub(crate) struct GitHub {
    client: Client,
    remaining: u32,
    remaining_bytes: usize,
    #[cfg(test)]
    fixture_port: Option<std::num::NonZeroU16>,
}

fn url(path: &str) -> Result<Url> {
    if !(path == "user" || path.starts_with("repos/"))
        || !path.is_ascii()
        || path.len() > 4096
        || path.contains(['\\', '#'])
        || path.contains("//")
        || path.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err(Error::Invalid);
    }
    let full = format!("https://api.github.com/{path}");
    let target = Url::parse(&full).map_err(|_| Error::Invalid)?;
    if target.as_str() != full {
        return Err(Error::Invalid);
    }
    Ok(target)
}

impl GitHub {
    pub(crate) async fn operator(limit: u32) -> Result<Self> {
        let token = crate::sh::gh(&["auth", "token", "--hostname", "github.com"], 30)
            .await
            .map_err(|_| Error::Unavailable)?;
        Self::new(token.trim_end_matches(['\r', '\n']), limit)
    }

    pub(crate) fn valid_token(token: &str) -> bool {
        (20..=512).contains(&token.len())
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    }

    fn builder(token: &str) -> Result<reqwest::ClientBuilder> {
        if !Self::valid_token(token) {
            return Err(Error::Invalid);
        }
        let mut auth = header::HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| Error::Invalid)?;
        auth.set_sensitive(true);
        let mut headers = header::HeaderMap::new();
        headers.insert(header::AUTHORIZATION, auth);
        headers.insert(
            header::ACCEPT,
            header::HeaderValue::from_static("application/vnd.github+json"),
        );
        Ok(Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .user_agent(concat!("ApolloOffice/", env!("CARGO_PKG_VERSION")))
            .default_headers(headers))
    }

    pub(crate) fn new(token: &str, limit: u32) -> Result<Self> {
        let client = Self::builder(token)?
            .build()
            .map_err(|_| Error::Unavailable)?;
        Ok(Self {
            client,
            remaining: limit,
            remaining_bytes: usize::MAX,
            #[cfg(test)]
            fixture_port: None,
        })
    }

    pub(crate) fn limit_bytes(&mut self, bytes: usize) {
        self.remaining_bytes = self.remaining_bytes.min(bytes);
    }

    #[cfg(test)]
    pub(crate) fn paired_fixture(
        instance: &str,
        limit: u32,
        port: std::num::NonZeroU16,
        root: &[u8],
    ) -> Self {
        let token = format!("apollo-paired-test-{instance}");
        let client = Self::builder(&token)
            .unwrap()
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(root).unwrap())
            .build()
            .unwrap();
        Self {
            client,
            remaining: limit,
            remaining_bytes: usize::MAX,
            fixture_port: Some(port),
        }
    }
}

fn number(headers: &header::HeaderMap, key: &str) -> Result<Option<u64>> {
    let mut values = headers.get_all(key).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(Error::Invalid);
    }
    let s = value.to_str().map_err(|_| Error::Invalid)?;
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(Error::Invalid);
    }
    s.parse().map(Some).map_err(|_| Error::Invalid)
}

fn response_status(
    status: StatusCode,
    expected: StatusCode,
    headers: &header::HeaderMap,
    now: i64,
) -> Result<()> {
    let remaining = number(headers, "x-ratelimit-remaining")?;
    let retry = number(headers, "retry-after")?;
    if remaining.is_some_and(|n| n <= QUOTA_RESERVE)
        || retry.is_some()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::FORBIDDEN
        )
    {
        let ms = |s: u64| {
            i64::try_from(s)
                .ok()
                .and_then(|s| s.checked_mul(1000))
                .ok_or(Error::Invalid)
        };
        let reset = number(headers, "x-ratelimit-reset")?
            .map(ms)
            .transpose()?
            .unwrap_or(0);
        let wait = retry.map(ms).transpose()?.unwrap_or(DEFAULT_PAUSE_MS);
        let until = now
            .checked_add(wait.max(60_000))
            .ok_or(Error::Invalid)?
            .max(reset);
        return Err(Error::Quota(until));
    }
    match status {
        StatusCode::OK | StatusCode::CREATED | StatusCode::ACCEPTED if status != expected => {
            Err(Error::Invalid)
        }
        StatusCode::OK | StatusCode::CREATED | StatusCode::ACCEPTED if remaining.is_some() => {
            Ok(())
        }
        StatusCode::NOT_FOUND => Err(Error::Missing),
        StatusCode::CONFLICT | StatusCode::UNPROCESSABLE_ENTITY => Err(Error::Conflict),
        _ => Err(Error::Unavailable),
    }
}

fn parse_body(bytes: &[u8]) -> Result<Value> {
    let raw = std::str::from_utf8(bytes).map_err(|_| Error::Invalid)?;
    crate::codex_usage::unique_json(raw).map_err(|_| Error::Invalid)
}

impl Api for GitHub {
    async fn request(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
        page: Page,
    ) -> Result<Value> {
        if page != Page::Complete && (method != Method::GET || data.is_some()) {
            return Err(Error::Invalid);
        }
        let target = url(path)?;
        let expected = if method == Method::POST {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        };
        self.exchange(method, path, data, page, target, expected)
            .await
    }
}

impl GitHub {
    // This asynchronous endpoint acknowledges delivery only. A 202 is
    // never a sufficient response to another read or mutation.
    pub(crate) async fn update_branch(
        &mut self,
        repo: &str,
        number: i64,
        head: &str,
    ) -> Result<()> {
        if !crate::repository::valid_name(repo) || number <= 0 || !crate::db::valid_git_sha(head) {
            return Err(Error::Invalid);
        }
        let pull = format!("repos/{repo}/pulls/{number}");
        let path = format!("{pull}/update-branch");
        let body = self
            .exchange(
                Method::PUT,
                &path,
                Some(serde_json::json!({"expected_head_sha":head})),
                Page::Complete,
                url(&path)?,
                StatusCode::ACCEPTED,
            )
            .await?;
        if !body["message"]
            .as_str()
            .is_some_and(|s| !s.trim().is_empty())
            || (body["url"] != format!("https://github.com/{pull}")
                && body["url"] != format!("https://api.github.com/{pull}"))
        {
            return Err(Error::Invalid);
        }
        Ok(())
    }

    // Only the fixed read queries below are exposed. Callers supply typed
    // variables, never a document, operation name or destination.
    pub(crate) async fn review_permissions(
        &mut self,
        repo: &str,
        number: i64,
        cursor: Option<&str>,
    ) -> Result<Value> {
        const QUERY: &str = r#"query ReviewPermissions($owner:String!,$name:String!,$number:Int!,$cursor:String) {
          viewer { login id:databaseId }
          repository(owner:$owner,name:$name) {
            nameWithOwner fullDatabaseId owner { login ... on User { id:databaseId } }
            pullRequest(number:$number) {
              number fullDatabaseId state headRefOid baseRefOid updatedAt reviewDecision
              author { login ... on User { id:databaseId } }
              reviews(first:100,after:$cursor,states:[CHANGES_REQUESTED]) {
                totalCount pageInfo { hasNextPage endCursor }
                nodes { id fullDatabaseId state authorCanPushToRepository
                  author { login ... on User { id:databaseId } }
                }
              }
            }
          }
        }"#;
        self.pull_connection(QUERY, repo, number, cursor).await
    }

    pub(crate) async fn merge_threads(
        &mut self,
        repo: &str,
        number: i64,
        cursor: Option<&str>,
    ) -> Result<Value> {
        const QUERY: &str = r#"query MergeThreads($owner:String!,$name:String!,$number:Int!,$cursor:String) {
          viewer { login id:databaseId }
          repository(owner:$owner,name:$name) {
            id nameWithOwner fullDatabaseId owner { login ... on User { id:databaseId } }
            pullRequest(number:$number) {
              id number fullDatabaseId state headRefOid baseRefOid updatedAt isDraft mergeable mergeStateStatus reviewDecision
              author { login ... on User { id:databaseId } }
              reviewThreads(first:100,after:$cursor) {
                totalCount pageInfo { hasNextPage endCursor }
                nodes { id isResolved pullRequest { id } }
              }
            }
          }
        }"#;
        self.pull_connection(QUERY, repo, number, cursor).await
    }

    async fn pull_connection(
        &mut self,
        query: &'static str,
        repo: &str,
        number: i64,
        cursor: Option<&str>,
    ) -> Result<Value> {
        if cursor.is_some_and(|s| {
            s.is_empty() || s.len() > 1024 || !s.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err(Error::Invalid);
        }
        let mut variables = Self::pull_variables(repo, number)?;
        variables["cursor"] = serde_json::json!(cursor);
        self.graphql(query, variables).await
    }

    pub(crate) async fn merged_candidates(
        &mut self,
        repo: &str,
        base: &str,
        issue: i64,
    ) -> Result<Value> {
        if !crate::repository::valid_name(repo) || !(1..=i32::MAX as i64).contains(&issue) {
            return Err(Error::Invalid);
        }
        crate::origin::branch_segment(base)?;
        let (owner, _) = repo.split_once('/').ok_or(Error::Invalid)?;
        let query =
            format!("repo:{repo} is:pr is:merged author:{owner} base:{base} {issue} in:title,body");
        let mut target =
            Url::parse("https://api.github.com/search/issues").map_err(|_| Error::Invalid)?;
        target
            .query_pairs_mut()
            .append_pair("q", &query)
            .append_pair("per_page", "100");
        let path = format!("search/issues?{}", target.query().ok_or(Error::Invalid)?);
        self.exchange(
            Method::GET,
            &path,
            None,
            Page::Complete,
            target,
            StatusCode::OK,
        )
        .await
    }

    pub(crate) async fn closing_event(&mut self, repo: &str, number: i64) -> Result<Value> {
        const QUERY: &str = r#"query ClosingEvent($owner:String!,$name:String!,$number:Int!) {
          viewer { login id:databaseId }
          repository(owner:$owner,name:$name) {
            id nameWithOwner fullDatabaseId owner { login ... on User { id:databaseId } }
            issue(number:$number) {
              id fullDatabaseId number closed closedAt updatedAt
              author { login ... on User { id:databaseId } }
              timelineItems(last:1,itemTypes:[CLOSED_EVENT]) {
                pageInfo { hasNextPage }
                nodes { ... on ClosedEvent {
                  id createdAt actor { login ... on User { id:databaseId } }
                  closer { __typename ... on PullRequest {
                    id fullDatabaseId number merged mergedAt headRefOid baseRefOid
                    repository { id fullDatabaseId nameWithOwner }
                  } }
                } }
              }
            }
          }
        }"#;
        self.graphql(QUERY, Self::pull_variables(repo, number)?)
            .await
    }

    pub(crate) async fn comment_target(&mut self, repo: &str, number: i64) -> Result<Value> {
        const QUERY: &str = r#"query CommentTarget($owner:String!,$name:String!,$number:Int!) {
          viewer { login id:databaseId }
          repository(owner:$owner,name:$name) {
            nameWithOwner fullDatabaseId owner { login ... on User { id:databaseId } }
            pullRequest(number:$number) {
              number fullDatabaseId state headRefOid baseRefOid updatedAt
              author { login ... on User { id:databaseId } }
            }
          }
        }"#;
        self.graphql(QUERY, Self::pull_variables(repo, number)?)
            .await
    }

    fn pull_variables(repo: &str, number: i64) -> Result<Value> {
        if !crate::repository::valid_name(repo) || !(1..=i32::MAX as i64).contains(&number) {
            return Err(Error::Invalid);
        }
        let (owner, name) = repo.split_once('/').ok_or(Error::Invalid)?;
        Ok(serde_json::json!({"owner":owner,"name":name,"number":number}))
    }

    async fn graphql(&mut self, query: &'static str, variables: Value) -> Result<Value> {
        let payload = serde_json::json!({"query":query,"variables":variables});
        let url = Url::parse("https://api.github.com/graphql").map_err(|_| Error::Invalid)?;
        self.exchange(
            Method::POST,
            "graphql",
            Some(payload),
            Page::Complete,
            url,
            StatusCode::OK,
        )
        .await
    }

    async fn exchange(
        &mut self,
        method: Method,
        path: &str,
        data: Option<Value>,
        page: Page,
        target: Url,
        expected: StatusCode,
    ) -> Result<Value> {
        if self.remaining_bytes == 0 {
            return Err(Error::Unavailable);
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Unavailable)?;
        #[cfg(test)]
        let target = if let Some(port) = self.fixture_port {
            Url::parse(&format!("https://127.0.0.1:{port}/{path}")).map_err(|_| Error::Invalid)?
        } else {
            target
        };
        #[cfg(test)]
        if let Some(value) = crate::pipe::private_flow::api(&method, path, data.as_ref()) {
            return page.validate(path, None, value);
        }
        let mut req = self.client.request(method.clone(), target.clone());
        if let Some(value) = data {
            req = req.json(&value);
        }
        let mut response = req.send().await.map_err(|_| Error::Unavailable)?;
        if response.url() != &target {
            return Err(Error::Invalid);
        }
        response_status(
            response.status(),
            expected,
            response.headers(),
            crate::db::now(),
        )?;
        let link = page.link(response.headers())?;
        let body_limit = MAX_BODY.min(self.remaining_bytes);
        if response
            .content_length()
            .is_some_and(|n| n > body_limit as u64)
        {
            return Err(Error::Invalid);
        }
        let mut bytes = Vec::new();
        while let Some(part) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            if part.len() > body_limit - bytes.len() {
                return Err(Error::Invalid);
            }
            bytes.extend_from_slice(&part);
        }
        self.remaining_bytes -= bytes.len();
        let value = parse_body(&bytes)?;
        page.validate(path, link.as_ref(), value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_origin_unique_json_and_quota_are_required() {
        for path in [
            "https://other.invalid",
            "//other.invalid",
            "repos/a/b#x",
            "repos/a/../user",
            "repos/a/%2e%2e/user",
            "repos/a/b\\c",
            "user\n",
        ] {
            assert_eq!(url(path), Err(Error::Invalid));
        }
        assert_eq!(
            url("repos/o/r/actions/runs?page=1").unwrap().host_str(),
            Some("api.github.com")
        );
        assert_eq!(parse_body(br#"{"id":1,"id":2}"#), Err(Error::Invalid));
        assert_eq!(parse_body(&[255]), Err(Error::Invalid));
        let mut headers = header::HeaderMap::new();
        assert!(response_status(StatusCode::OK, StatusCode::OK, &headers, 1000).is_err());
        headers.insert("x-ratelimit-remaining", "30".parse().unwrap());
        assert_eq!(
            response_status(StatusCode::OK, StatusCode::OK, &headers, 1000),
            Ok(())
        );
        assert!(response_status(
            StatusCode::MOVED_PERMANENTLY,
            StatusCode::OK,
            &headers,
            1000
        )
        .is_err());
        headers.insert("retry-after", "70".parse().unwrap());
        headers.insert("x-ratelimit-reset", "101".parse().unwrap());
        assert_eq!(
            response_status(
                StatusCode::TOO_MANY_REQUESTS,
                StatusCode::OK,
                &headers,
                1000
            ),
            Err(Error::Quota(101000))
        );
        headers.append("x-ratelimit-remaining", "0".parse().unwrap());
        assert_eq!(
            response_status(StatusCode::OK, StatusCode::OK, &headers, 1000),
            Err(Error::Invalid)
        );
    }
}
