//! Test-only loopback HTTPS. The parent owns a single simulated Git
//! namespace. Neither credentials nor TLS keys leave this process.
use super::{exchange, Query, Reply};
use crate::github_http::GitHub;
use axum::body::{to_bytes, Body};
use hyper::{body::Incoming, header, Request, Response};
use hyper_util::rt::TokioIo;
use std::io::Write;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{pem::PemObject, CertificateDer, PrivatePkcs8KeyDer},
    },
    TlsAcceptor,
};

pub(super) async fn client(dir: &Path, instance: &'static str) -> GitHub {
    crate::test_support::tls::certificates(dir);
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![CertificateDer::from_pem_file(dir.join("server.crt")).unwrap()],
        PrivatePkcs8KeyDer::from_pem_file(dir.join("server.key"))
            .unwrap()
            .into(),
    )
    .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(server));
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let client = GitHub::paired_fixture(
        instance,
        super::super::LIMIT,
        addr.port().try_into().unwrap(),
        &std::fs::read(dir.join("root.crt")).unwrap(),
    );
    tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            assert!(peer.ip().is_loopback());
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let stream = acceptor.accept(stream).await.unwrap();
                let service = hyper::service::service_fn(move |req| handle(req, instance, addr));
                hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await
                    .unwrap();
            });
        }
    });
    client
}

async fn handle(
    request: Request<Incoming>,
    instance: &str,
    addr: std::net::SocketAddr,
) -> Result<Response<Body>, std::convert::Infallible> {
    let (parts, body) = request.into_parts();
    assert_eq!(parts.headers[header::HOST], addr.to_string());
    assert_eq!(parts.headers[header::ACCEPT], "application/vnd.github+json");
    assert!(
        parts.headers[header::AUTHORIZATION] == format!("Bearer apollo-paired-test-{instance}")
    );
    assert!(parts.uri.query().is_none());
    let path = parts.uri.path().strip_prefix('/').unwrap().to_owned();
    assert!(path == "user" || path.starts_with(&format!("repos/{}", super::super::CONTROL)));
    let bytes = to_bytes(Body::new(body), 8192).await.unwrap();
    let data = if bytes.is_empty() {
        None
    } else {
        Some(crate::codex_usage::unique_json(std::str::from_utf8(&bytes).unwrap()).unwrap())
    };
    let request = Query::Http {
        method: parts.method.to_string(),
        path,
        data,
    };
    let answer = tokio::task::spawn_blocking(move || exchange(request))
        .await
        .unwrap();
    let (builder, payload) = match answer {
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
    };
    Ok(builder
        .header("x-ratelimit-remaining", "4000")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap())
}
