//! HTTPS transport for the GitHub client tests. Keys are local to the test process.
use super::GitHub;
use axum::body::{to_bytes, Body};
use hyper::{body::Incoming, header, Request, Response};
use hyper_util::rt::TokioIo;
use reqwest::Method;
use serde_json::Value;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_rustls::{
    rustls::{
        self,
        pki_types::{pem::PemObject, CertificateDer, PrivatePkcs8KeyDer},
    },
    TlsAcceptor,
};

type Respond =
    dyn Fn(Method, String, Option<Value>) -> (hyper::http::response::Builder, Value) + Send + Sync;

pub(crate) async fn serve(
    dir: &Path,
    instance: &'static str,
    limit: u32,
    respond: impl Fn(Method, String, Option<Value>) -> (hyper::http::response::Builder, Value)
        + Send
        + Sync
        + 'static,
) -> GitHub {
    let respond: Arc<Respond> = Arc::new(respond);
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
        limit,
        addr.port().try_into().unwrap(),
        &std::fs::read(dir.join("root.crt")).unwrap(),
    );
    tokio::spawn(async move {
        while let Ok((stream, peer)) = listener.accept().await {
            assert!(peer.ip().is_loopback());
            let acceptor = acceptor.clone();
            let respond = respond.clone();
            tokio::spawn(async move {
                let stream = acceptor.accept(stream).await.unwrap();
                let service = hyper::service::service_fn(move |req| {
                    handle(req, instance, addr, respond.clone())
                });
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
    respond: Arc<Respond>,
) -> Result<Response<Body>, std::convert::Infallible> {
    let (parts, body) = request.into_parts();
    assert_eq!(parts.headers[header::HOST], addr.to_string());
    assert_eq!(parts.headers[header::ACCEPT], "application/vnd.github+json");
    assert!(
        parts.headers[header::AUTHORIZATION] == format!("Bearer apollo-paired-test-{instance}")
    );
    let path = parts
        .uri
        .path_and_query()
        .unwrap()
        .as_str()
        .strip_prefix('/')
        .unwrap()
        .to_owned();
    let bytes = to_bytes(Body::new(body), 8192).await.unwrap();
    let data = if bytes.is_empty() {
        None
    } else {
        Some(crate::codex_usage::unique_json(std::str::from_utf8(&bytes).unwrap()).unwrap())
    };
    let (builder, payload) = tokio::task::spawn_blocking(move || respond(parts.method, path, data))
        .await
        .unwrap();
    Ok(builder
        .header("x-ratelimit-remaining", "4000")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .unwrap())
}

pub(crate) struct Script {
    pub api: GitHub,
    seen: Arc<Mutex<Vec<(Method, String, bool)>>>,
    paths: Vec<String>,
}

impl Script {
    pub(crate) async fn start(
        steps: Vec<(String, Value)>,
        links: impl Fn(usize, &str) -> Option<String> + Send + Sync + 'static,
    ) -> Self {
        let paths = steps.iter().map(|(p, _)| p.clone()).collect();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let (dir, _cleanup) = crate::test_support::protected_directory();
        let api = serve(&dir, "inventory", 64, move |method, path, data| {
            let mut record = requests.lock().unwrap();
            let index = record.len();
            record.push((method, path.clone(), data.is_some()));
            let Some((_, body)) = steps.get(index) else {
                return (Response::builder().status(500), Value::Null);
            };
            let mut reply = Response::builder().status(200);
            if let Some(value) = links(index, &path) {
                reply = reply.header(header::LINK, value);
            }
            (reply, body.clone())
        })
        .await;
        Self { api, seen, paths }
    }

    pub(crate) fn assert_reads(&self, count: usize) {
        let expected = self.paths[..count]
            .iter()
            .map(|path| (Method::GET, path.clone(), false))
            .collect::<Vec<_>>();
        assert_eq!(*self.seen.lock().unwrap(), expected);
    }
}
