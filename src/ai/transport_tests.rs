use super::*;
use axum::{
    http::{HeaderMap, StatusCode},
    response::Redirect,
    routing::post as route,
    Router,
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

#[tokio::test]
async fn provider_inference_rejects_replays_ambiguous_usage_and_error_echo() {
    let a = Arc::new(crate::app::App::new(
        crate::db::Db::mem(),
        std::env::temp_dir(),
        1,
        "fixture".into(),
    ));
    let visits = Arc::new(AtomicUsize::new(0));
    let observed = visits.clone();
    let routes = Router::new()
        .route(
            "/redirect",
            route(|| async { Redirect::temporary("/destination") }),
        )
        .route(
            "/destination",
            route(move |h: HeaderMap| async move {
                observed.fetch_add(1, Ordering::SeqCst);
                assert_eq!(h.get("x-api-key").unwrap(), "synthetic");
                axum::Json(
                    json!({"text":"quota report","usage":{"input_tokens":10,"output_tokens":5}}),
                )
            }),
        )
        .route(
            "/ambiguous",
            route(|| async { r#"{"usage":{"input_tokens":100,"input_tokens":1}}"# }),
        )
        .route(
            "/quota",
            route(|| async { (StatusCode::TOO_MANY_REQUESTS, "echoed-value") }),
        )
        .route(
            "/credit",
            route(|| async {
                (
                    StatusCode::BAD_REQUEST,
                    r#"{"error":{"message":"credit balance echoed-value"}}"#,
                )
            }),
        )
        .route(
            "/server",
            route(|| async { (StatusCode::BAD_GATEWAY, "echoed-value") }),
        )
        .route(
            "/failure",
            route(|| async { (StatusCode::UNAUTHORIZED, "echoed-value") }),
        )
        .route(
            "/embedded",
            route(|| async { axum::Json(json!({"error":{"message":"echoed-value"}})) }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let call = |name: &str| {
        let timeout = Duration::from_secs(3);
        let (client, request) = prepare_post(
            &a,
            &format!("{origin}/{name}"),
            &[("x-api-key", "synthetic".into())],
            &json!({"model":"fixture"}),
            timeout,
        )
        .unwrap();
        async move {
            let mut dispatched = false;
            let response = post(&client, request, timeout, &mut dispatched).await;
            assert!(dispatched);
            response
        }
    };
    let result = call("redirect").await;
    assert_eq!(visits.load(Ordering::SeqCst), 0);
    assert!(result.is_err());
    for name in [
        "quota",
        "credit",
        "server",
        "failure",
        "ambiguous",
        "embedded",
    ] {
        let error = call(name).await.unwrap_err();
        assert!(!error.to_string().contains("echoed-value"), "{name}");
        match name {
            "quota" | "credit" => assert!(matches!(error, X::Lim(_))),
            "server" => assert!(matches!(error, X::Net(_))),
            _ => assert!(matches!(error, X::E(_))),
        }
    }
    assert_eq!(
        call("destination").await.unwrap()["usage"]["input_tokens"],
        10
    );
    assert_eq!(visits.load(Ordering::SeqCst), 1);
    server.abort();
}

#[cfg(unix)]
#[tokio::test]
async fn provider_batch_is_validated_before_the_first_file_operation() {
    let (a, rn, _cleanup) = crate::mcp::argument_tests::workspace();
    let path = a.dd.join("existing");
    std::fs::write(&path, "marker").unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls = count.clone();
    let router=axum::Router::new().route("/v1/messages",axum::routing::post(move ||async move{
        calls.fetch_add(1,std::sync::atomic::Ordering::SeqCst);
        axum::Json(json!({"content":[
            {"type":"tool_use","id":"one","name":"write","input":{"path":"existing","text":"changed"}},
            {"type":"tool_use","id":"two","name":"edit","input":{"path":"existing","old":"changed"}}],
            "stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5}}))
    }));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    *a.vk.lock().unwrap() = Some(zeroize::Zeroizing::new([7; 32]));
    crate::vault::put(&a, "anthropic", "synthetic-only").unwrap();
    a.db.ks("set", &json!({"prov":{"anthropic":{"base":origin}}}));
    let mut request = crate::ai::Ask::new(
        "fixer",
        "anthropic:fixture".into(),
        "system".into(),
        "request".into(),
    );
    request.rn = Some(rn);
    request.turns = 1;
    let mut dispatched = false;
    let result = super::api(&a, request, &mut dispatched).await;
    assert!(result.is_err() && dispatched);
    assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "marker");
    server.abort();
}

#[tokio::test]
async fn changed_free_approval_prevents_a_cost_reservation_and_a_second_effect() {
    use crate::routing::{policy::tests::Fixture, FREE};
    let mut a = Arc::new(crate::app::App::new(
        crate::db::Db::mem(),
        std::env::temp_dir(),
        1,
        "fixture".into(),
    ));
    let fixture = Fixture::new(&mut a);
    a.db.ks("set", &json!({"free_first":true}));
    fixture.write("free.json", &Fixture::free_rows());
    let request = Ask::new(
        "guard",
        FREE[0].to_owned(),
        "system".into(),
        "request".into(),
    );
    let visits = AtomicUsize::new(0);
    let result = start_dispatch(&a, &request, None, || {
        visits.fetch_add(1, Ordering::SeqCst);
        std::fs::remove_file(fixture.root.join("free.json")).unwrap();
        Ok(())
    })
    .await;
    assert!(result.is_err());
    assert_eq!(visits.load(Ordering::SeqCst), 1);
    assert_eq!(a.db.n("select count(*) from cost", vec![]), 0);
    assert_eq!(a.db.n("select count(*) from tok", vec![]), 0);
    fixture.write("free.json", &Fixture::free_rows());
    let (receipt, effect) = start_dispatch(&a, &request, None, || Ok(())).await.unwrap();
    assert!(effect.is_none());
    a.db.finish_provider_usage(&receipt, [1, 0, 0, 1], Some(0.0), true)
        .unwrap();
}

#[test]
fn accounted_endpoint_model_and_credential_must_still_match() {
    let a = Arc::new(crate::app::App::new(
        crate::db::Db::mem(),
        std::env::temp_dir(),
        1,
        "fixture".into(),
    ));
    *a.vk.lock().unwrap() = Some(zeroize::Zeroizing::new([7; 32]));
    crate::vault::put(&a, "anthropic", "synthetic-only").unwrap();
    let request = Ask::new(
        "guard",
        "anthropic:fixture".into(),
        "system".into(),
        "request".into(),
    );
    let headers = crate::prov::hdr(&a, "anthropic").unwrap();
    let body = json!({"model":"fixture"});
    let post = AccountedPost {
        provider: "anthropic",
        format: "anthropic",
        url: "https://api.anthropic.com/v1/messages",
        headers: &headers,
        body: &body,
        timeout: Duration::from_secs(3),
    };
    post.verify(&a, &request).unwrap();
    a.db.ks(
        "set",
        &json!({"prov":{"anthropic":{"base":"https://other.invalid"}}}),
    );
    assert!(post.verify(&a, &request).is_err());
    a.db.ks("set", &json!({}));
    crate::vault::put(&a, "anthropic", "another-value").unwrap();
    assert!(post.verify(&a, &request).is_err());
    crate::vault::put(&a, "anthropic", "synthetic-only").unwrap();
    post.verify(&a, &request).unwrap();
    let wrong = AccountedPost {
        body: &json!({"model":"another"}),
        ..post
    };
    assert!(wrong.verify(&a, &request).is_err());
}
