use super::*;
use axum::{
    http::{HeaderMap, StatusCode},
    response::Redirect,
    routing::get,
    Router,
};
use std::sync::{Arc, Mutex};

async fn serve(routes: Router) -> (String, tokio::task::JoinHandle<()>) {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", l.local_addr().unwrap());
    (
        url,
        tokio::spawn(async move { axum::serve(l, routes).await.unwrap() }),
    )
}

fn app() -> Ax {
    Arc::new(crate::app::App::new(
        crate::db::Db::mem(),
        std::env::temp_dir(),
        1,
        "fixture".into(),
    ))
}

fn configured(a: &Ax, base: &str) {
    *a.vk.lock().unwrap() = Some(zeroize::Zeroizing::new([7; 32]));
    crate::vault::put(a, "anthropic", "synthetic-only").unwrap();
    a.db.ks("set", &json!({"prov":{"anthropic":{"base":base}}}));
}

#[tokio::test]
async fn private_catalogue_never_inherits_a_cli_provider_default() {
    let visits = Arc::new(Mutex::new(Vec::new()));
    let record = visits.clone();
    let (url, server) = serve(Router::new().route(
        "/v1/models",
        get(move |h: HeaderMap| async move {
            record.lock().unwrap().push(h.contains_key("x-api-key"));
            axum::Json(json!({"data":[{"id":"listed"}]}))
        }),
    ))
    .await;
    let ((a, _), _) = crate::coordination::tests::two_installations();
    let list = models(&a, "cc").await;
    assert!(list.unwrap_or_default().is_empty());
    assert!(visits.lock().unwrap().is_empty());
    let control = app();
    configured(&control, &url);
    assert_eq!(models(&control, "anthropic").await.unwrap(), ["listed"]);
    assert_eq!(*visits.lock().unwrap(), [true]);
    server.abort();
}

#[tokio::test]
async fn provider_metadata_rejects_redirects_ambiguous_documents_and_error_echo() {
    let a = app();
    let visits = Arc::new(Mutex::new(0));
    let record = visits.clone();
    let (url, server) = serve(
        Router::new()
            .route(
                "/redirect",
                get(|| async { Redirect::temporary("/destination") }),
            )
            .route(
                "/destination",
                get(move || async move {
                    *record.lock().unwrap() += 1;
                    axum::Json(json!({"data":[]}))
                }),
            )
            .route(
                "/malformed",
                get(|| async { vec![b'{', b'"', 0xff, b'"', b':', b'1', b'}'] }),
            )
            .route(
                "/ambiguous",
                get(|| async { r#"{"data":[{"id":"first","id":"second"}]}"# }),
            )
            .route("/array", get(|| async { "[]" }))
            .route(
                "/error",
                get(|| async { (StatusCode::UNAUTHORIZED, "echoed-value") }),
            )
            .route(
                "/large",
                get(|| async { format!(r#"{{"x":"{}"}}"#, "x".repeat(4 * 1024 * 1024)) }),
            ),
    )
    .await;
    let read = |key: &str| {
        let request = format!("{url}/{key}");
        let a = a.clone();
        async move { hget(&a, &request, vec![("x-api-key", "synthetic".into())]).await }
    };
    let result = read("redirect").await;
    assert_eq!(*visits.lock().unwrap(), 0);
    assert!(result.is_err());
    for name in ["array", "malformed", "ambiguous", "large"] {
        assert!(read(name).await.is_err(), "{name}");
    }
    let diagnostic = read("error").await.unwrap_err();
    assert!(diagnostic.contains("401") && !diagnostic.contains("echoed-value"));
    assert_eq!(read("destination").await.unwrap(), json!({"data":[]}));
    assert_eq!(*visits.lock().unwrap(), 1);
    server.abort();
}

#[test]
fn private_dispatch_rejects_unknown_unapproved_or_ambiguous_models() {
    let ((a, _), _) = crate::coordination::tests::two_installations();
    for md in [
        "codex:",
        "cc:sonnet",
        "openai:model",
        "unknown:name",
        "--untrusted",
        "cc:--help",
        "claude-haiku-5-5",
    ] {
        assert!(crate::routing::validate(&a, md).is_err(), "{md}");
    }
}
