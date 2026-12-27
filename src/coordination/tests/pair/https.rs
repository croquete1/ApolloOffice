//! Test-only loopback HTTPS. The parent owns a single simulated Git
//! namespace. Neither credentials nor TLS keys leave this process.
use super::{exchange, Query, Reply};
use crate::github_http::GitHub;
use hyper::{header, Response};
use std::io::Write;
use std::path::Path;

pub(super) async fn client(dir: &Path, instance: &'static str) -> GitHub {
    crate::github_http::fixture::serve(dir, instance, super::super::LIMIT, |method, path, data| {
        assert!(!path.contains('?'));
        assert!(path == "user" || path.starts_with(&format!("repos/{}", super::super::CONTROL)));
        match exchange(Query::Http { method: method.to_string(), path, data }) {
        Reply::Http { status, payload } => (Response::builder().status(status), payload),
        Reply::Partial(payload) => (Response::builder().status(200).header(
            header::LINK,
            r#"<https://api.github.com/repos/croquete1/ApolloOffice-coordination/collaborators?page=2>; rel="next""#,
        ), payload),
        Reply::Crash => {
            // A confirmed change to the simulated remote exists. The client
            // has not received a status or body and cannot clean up the WAL.
            std::io::stdout().flush().unwrap();
            std::process::exit(super::LOST_RESPONSE)
        }
        _ => panic!("unexpected HTTP reply"),
        }
    }).await
}
