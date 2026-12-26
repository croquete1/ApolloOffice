//! Only the two Google HTTPS endpoints receive OAuth credentials. Responses
//! are bounded and strictly typed. Never surface provider text to a browser.
use super::{cfg, redir, ue, Ax};
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;
use std::time::Duration;
use zeroize::Zeroizing;

pub(super) struct Identity {
    pub(super) sub: String,
    pub(super) email: String,
}

const LIMIT: usize = 32 * 1024;

async fn response(mut r: Response) -> Option<Value> {
    if r.status() != StatusCode::OK || r.content_length().is_some_and(|n| n > LIMIT as u64) {
        return None;
    }
    let mut body = Zeroizing::new(Vec::new());
    while let Some(chunk) = r.chunk().await.ok()? {
        if chunk.len() > LIMIT - body.len() {
            return None;
        }
        body.extend_from_slice(&chunk);
    }
    let parsed = crate::codex_usage::unique_json(std::str::from_utf8(&body).ok()?).ok()?;
    parsed.is_object().then_some(parsed)
}

fn account(v: &Value) -> Option<Identity> {
    let sub = v["sub"].as_str()?;
    let email = v["email"].as_str()?;
    let safe = |s: &str| s.bytes().all(|b| b.is_ascii_graphic());
    let (local, domain) = email.split_once('@')?;
    if v["email_verified"] != true
        || !(1..=255).contains(&sub.len())
        || !safe(sub)
        || !safe(email)
        || email.len() > 254
        || local.is_empty()
        || domain.is_empty()
        || domain.contains('@')
    {
        return None;
    }
    Some(Identity {
        sub: sub.into(),
        email: email.into(),
    })
}

pub(super) async fn identify(a: &Ax, code: &str, verifier: &str) -> Option<Identity> {
    let (id, secret) = cfg();
    let secret = Zeroizing::new(secret);
    if id.is_empty()
        || secret.is_empty()
        || !(1..=4096).contains(&code.len())
        || !code.bytes().all(|b| b.is_ascii_graphic())
    {
        return None;
    }
    let client = Client::builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(Duration::from_secs(20))
        .build()
        .ok()?;
    let body = format!("code={}&client_id={}&client_secret={}&redirect_uri={}&grant_type=authorization_code&code_verifier={}", ue(code), ue(&id), ue(&secret), ue(&redir(a)), ue(verifier));
    let token = response(
        client
            .post("https://oauth2.googleapis.com/token")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .ok()?,
    )
    .await?;
    if !token["token_type"].as_str()?.eq_ignore_ascii_case("Bearer") || token.get("error").is_some()
    {
        return None;
    }
    let access = token["access_token"].as_str()?;
    if !(1..=8192).contains(&access.len()) || !access.bytes().all(|b| b.is_ascii_graphic()) {
        return None;
    }
    let user = response(
        client
            .get("https://openidconnect.googleapis.com/v1/userinfo")
            .bearer_auth(access)
            .send()
            .await
            .ok()?,
    )
    .await?;
    account(&user)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_verified_unique_google_identity_is_accepted() {
        let good = json!({"email":"a@example.invalid","email_verified":true,"sub":"123"});
        assert_eq!(account(&good).unwrap().sub, "123");
        for (k, v) in [
            ("email_verified", json!("true")),
            ("email_verified", json!(false)),
            ("sub", json!(123)),
            ("sub", json!("")),
            ("sub", json!("a".repeat(256))),
            ("email", json!("")),
            ("email", json!("a@b@c")),
            ("email", json!("a\n@b")),
        ] {
            let mut bad = good.clone();
            bad[k] = v;
            assert!(account(&bad).is_none());
        }
    }

    #[tokio::test]
    async fn malformed_duplicate_oversized_and_error_responses_are_rejected() {
        let object = r#"{"sub":"123"}"#;
        let reply = |code, body: String| {
            Response::from(
                axum::http::Response::builder()
                    .status(code)
                    .body(body)
                    .unwrap(),
            )
        };
        assert_eq!(
            response(reply(200, object.to_string())).await.unwrap()["sub"],
            "123"
        );
        for code in [301, 302, 307, 308, 400, 403, 500] {
            assert!(response(reply(code, object.to_string())).await.is_none());
        }
        for raw in [
            r#"{"sub":"1","sub":"2"}"#.into(),
            "[]".into(),
            format!("{}{}", object, " ".repeat(LIMIT)),
        ] {
            assert!(response(reply(200, raw)).await.is_none());
        }
    }
}
