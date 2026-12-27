use super::{url, Error, Result};
use reqwest::{header, Url};
use serde_json::Value;
use std::collections::BTreeMap;

const MAX_LINK_BYTES: usize = 16 * 1024;
pub(crate) const COMMIT_PAGE_SIZE: usize = 100;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Discussion {
    Issues(i64),
    Reviews(i64),
    Inline(i64),
}

impl Discussion {
    pub(crate) fn route(self) -> Result<String> {
        match self {
            Self::Issues(n) if n > 0 => Ok(format!("issues/{n}/comments")),
            Self::Reviews(n) if n > 0 => Ok(format!("pulls/{n}/reviews")),
            Self::Inline(n) if n > 0 => Ok(format!("pulls/{n}/comments")),
            _ => Err(Error::Invalid),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommitFeed {
    Suites,
    Runs,
    Status,
}

impl CommitFeed {
    pub(crate) fn segment(self) -> &'static str {
        match self {
            Self::Suites => "check-suites",
            Self::Runs => "check-runs",
            Self::Status => "status",
        }
    }

    pub(crate) fn field(self) -> &'static str {
        match self {
            Self::Suites => "check_suites",
            Self::Runs => "check_runs",
            Self::Status => "statuses",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Page {
    Complete,
    // These consume only the history up to a checked SHA or branch creation.
    Activity(i64),
    Commits(i64),
    ReviewCount {
        repository: i64,
        pull: i64,
    },
    Discussion {
        repository: i64,
        feed: Discussion,
        number: usize,
        last: usize,
    },
    Checks {
        repository: i64,
        feed: CommitFeed,
        number: usize,
    },
    Runs {
        repository: i64,
        number: usize,
        size: usize,
    },
}

impl Page {
    pub(super) fn link(self, headers: &header::HeaderMap) -> Result<Option<header::HeaderValue>> {
        let mut fields = headers.get_all(header::LINK).iter();
        let Some(link) = fields.next() else {
            return Ok(None);
        };
        if self == Self::Complete
            || fields.next().is_some()
            || link.as_bytes().len() > MAX_LINK_BYTES
        {
            return Err(Error::Invalid);
        }
        Ok(Some(link.clone()))
    }

    pub(super) fn validate(
        self,
        path: &str,
        link: Option<&header::HeaderValue>,
        body: Value,
    ) -> Result<Value> {
        match self {
            Self::Complete if link.is_none() => Ok(()),
            Self::Complete => Err(Error::Invalid),
            Self::Activity(repo) => {
                let links = relations(path, link, repo, "activity", "after")?;
                if !links.is_empty() && (links.len() != 1 || !links.contains_key("next")) {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
            Self::Commits(repo) => {
                let mut links = relations(path, link, repo, "commits", "page")?;
                if links.is_empty() {
                    return Ok(body);
                }
                let next = links.remove("next");
                let last = links.remove("last");
                if next.as_deref() != Some("2")
                    || last.is_some_and(|s| {
                        !s.parse::<u64>().is_ok_and(|n| n >= 2 && n.to_string() == s)
                    })
                    || !links.is_empty()
                {
                    return Err(Error::Invalid);
                }
                Ok(())
            }
            // GitHub has no review count on the pull resource. The page number
            // of the last one-item page supplies an independent cardinality.
            Self::ReviewCount { repository, pull } => {
                if !path.ends_with("?per_page=1") {
                    return Err(Error::Invalid);
                }
                let route = Discussion::Reviews(pull).route()?;
                let links = relations(path, link, repository, &route, "page")?;
                let rows = body.as_array().ok_or(Error::Invalid)?;
                if rows.len() > 1 {
                    return Err(Error::Invalid);
                }
                let count = if links.is_empty() {
                    rows.len()
                } else {
                    let last = links
                        .get("last")
                        .and_then(|v| v.parse::<usize>().ok())
                        .filter(|&n| n >= 2 && rows.len() == 1)
                        .ok_or(Error::Invalid)?;
                    check_numbered(links, 1, last)?;
                    last
                };
                // Build the internal envelope only after checking the wire array.
                return Ok(Value::Array(vec![Value::from(count), body]));
            }
            Self::Discussion {
                repository,
                feed,
                number,
                last,
            } => {
                if number == 0
                    || last < 2
                    || !path.ends_with(&format!("?per_page={COMMENTS_PER_PAGE}&page={number}"))
                {
                    return Err(Error::Invalid);
                }
                let route = feed.route()?;
                let links = relations(path, link, repository, &route, "page")?;
                check_numbered(links, number, last)
            }
            Self::Checks {
                repository,
                feed,
                number,
            } => {
                let suffix = format!(
                    "/{}?per_page={COMMIT_PAGE_SIZE}&page={number}",
                    feed.segment()
                );
                let (_, head) = path
                    .strip_suffix(&suffix)
                    .and_then(|p| p.rsplit_once("/commits/"))
                    .ok_or(Error::Invalid)?;
                let total = body["total_count"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(Error::Invalid)?;
                if number == 0 || !crate::db::valid_git_sha(head) {
                    return Err(Error::Invalid);
                }
                let route = format!("commits/{head}/{}", feed.segment());
                let links = relations(path, link, repository, &route, "page")?;
                check_numbered(links, number, total.div_ceil(COMMIT_PAGE_SIZE).max(1))
            }
            Self::Runs {
                repository,
                number,
                size,
            } => {
                let total = body["total_count"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(Error::Invalid)?;
                if number == 0
                    || size == 0
                    || !path.ends_with(&format!("&per_page={size}&page={number}"))
                {
                    return Err(Error::Invalid);
                }
                let links = relations(path, link, repository, "actions/runs", "page")?;
                check_numbered(links, number, total.div_ceil(size).max(1))
            }
        }?;
        Ok(body)
    }
}

pub(crate) const COMMENTS_PER_PAGE: usize = 100;

fn check_numbered(links: BTreeMap<&str, String>, number: usize, last: usize) -> Result<()> {
    if number > last
        || links.contains_key("prev") != (number > 1)
        || links.contains_key("next") != (number < last)
    {
        return Err(Error::Invalid);
    }
    for (rel, page) in links {
        let expected = match rel {
            "prev" if number > 1 => number - 1,
            "first" if number > 1 => 1,
            "next" if number < last => number + 1,
            "last" if number < last => last,
            _ => return Err(Error::Invalid),
        };
        if page != expected.to_string() {
            return Err(Error::Invalid);
        }
    }
    Ok(())
}

// Never follow a returned URL. Check its route and filters, accepting the
// numeric repository form emitted by GitHub as well as the requested name.
fn relations<'a>(
    path: &str,
    link: Option<&'a header::HeaderValue>,
    repository: i64,
    route: &str,
    key: &str,
) -> Result<BTreeMap<&'a str, String>> {
    let mut links = BTreeMap::new();
    if repository <= 0
        || !path
            .split_once('?')
            .is_some_and(|(p, _)| p.ends_with(&format!("/{route}")))
    {
        return Err(Error::Invalid);
    }
    let Some(header) = link else { return Ok(links) };
    let request = url(path)?;
    let named = format!("https://api.github.com{}", request.path());
    let numeric = format!("https://api.github.com/repositories/{repository}/{route}");
    let mut filters = parameters(&request)?;
    filters.remove(key);
    for item in header.to_str().map_err(|_| Error::Invalid)?.split(',') {
        let (raw, rel) = item
            .trim()
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('"'))
            .and_then(|s| s.split_once(">; rel=\""))
            .ok_or(Error::Invalid)?;
        let (endpoint, _) = raw.split_once('?').ok_or(Error::Invalid)?;
        let target = Url::parse(raw).map_err(|_| Error::Invalid)?;
        if !matches!(rel, "next" | "prev" | "first" | "last")
            || target.as_str() != raw
            || target.fragment().is_some()
            || (endpoint != named && endpoint != numeric)
        {
            return Err(Error::Invalid);
        }
        let mut params = parameters(&target)?;
        let page = params
            .remove(key)
            .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or(Error::Invalid)?;
        if params != filters || links.insert(rel, page).is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(links)
}

fn parameters(url: &Url) -> Result<BTreeMap<String, String>> {
    let mut fields = BTreeMap::new();
    for (key, value) in url.query_pairs().into_owned() {
        if fields.insert(key, value).is_some() {
            return Err(Error::Invalid);
        }
    }
    Ok(fields)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workflow_link_identity_order_and_bounds() {
        let page = Page::Runs {
            repository: 42,
            number: 2,
            size: 100,
        };
        let request = "repos/o/r/actions/runs?event=push&branch=team%2Fmain&per_page=100&page=2";
        let target = "https://api.github.com/repos/o/r/actions/runs";
        let first =
            format!(r#"<{target}?page=1&per_page=100&branch=team%2Fmain&event=push>; rel="prev""#);
        let next =
            format!(r#"<{target}?event=push&branch=team%2Fmain&per_page=100&page=3>; rel="next""#);
        let check = |links: &str| {
            let value = header::HeaderValue::from_str(links).unwrap();
            page.validate(request, Some(&value), json!({"total_count":201}))
                .map(drop)
        };
        assert_eq!(check(&format!("{next}, {first}")), Ok(()));
        for bad in [
            next.replace("github.com", "example.invalid"),
            next.replace("o/r", "o/s"),
            next.replace("team%2Fmain", "main"),
            next.replace("page=3", "page=3&page=3"),
            next.replace("push", "push&event=push"),
            next.replace("page=3", "page=3#fragment"),
            next.replace("next", "other"),
            next.replace("per_page=100", "per_page=50"),
            format!("{next}, {next}"),
        ] {
            assert_eq!(check(&format!("{first}, {bad}")), Err(Error::Invalid));
        }
        assert_eq!(check(&next), Err(Error::Invalid));
        let mut headers = header::HeaderMap::new();
        headers.append(header::LINK, header::HeaderValue::from_str(&next).unwrap());
        headers.append(header::LINK, header::HeaderValue::from_str(&first).unwrap());
        assert_eq!(page.link(&headers), Err(Error::Invalid));
        headers.insert(
            header::LINK,
            header::HeaderValue::from_str(&"x".repeat(MAX_LINK_BYTES + 1)).unwrap(),
        );
        assert_eq!(page.link(&headers), Err(Error::Invalid));
    }
}
