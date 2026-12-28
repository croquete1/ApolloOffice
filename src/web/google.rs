use super::{auth, er, js, page, query_value, Ax, Body, HeaderMap, Response, StatusCode};
use crate::{
    goog::{self, Outcome},
    session::{Audience, Session},
};
use axum::http::HeaderValue;
use serde_json::{json, Value};

fn cookie_name(a: &Ax) -> String {
    format!("ao-oidc-{}", a.port)
}
fn canonical(a: &Ax, h: &HeaderMap) -> bool {
    auth::single(h, "host").is_some_and(|host| host == format!("127.0.0.1:{}", a.port))
}

fn start(a: &Ax, hd: &HeaderMap, owner: Option<Session>) -> Response<Body> {
    let link = owner.is_some();
    if !canonical(a, hd) {
        return er(
            StatusCode::CONFLICT,
            "Use the local 127.0.0.1 login link for Google sign-in.",
        );
    }
    let Some(challenge) = goog::start(a, owner) else {
        return er(
            StatusCode::CONFLICT,
            "Google sign-in is unavailable. Use the local login link.",
        );
    };
    let mut res = if link {
        js(json!({"url":challenge.url}))
    } else {
        Response::builder()
            .status(StatusCode::SEE_OTHER)
            .header("location", challenge.url)
            .body(Body::empty())
            .unwrap()
    };
    // Top-level GET from Google. Other dashboard cookies stay Strict.
    let cookie = format!(
        "{}={}; HttpOnly; SameSite=Lax; Path=/auth/google/cb; Max-Age=600",
        cookie_name(a),
        challenge.browser
    );
    res.headers_mut().insert(
        "set-cookie",
        HeaderValue::from_str(&cookie).expect("hex nonce and local port"),
    );
    res
}

pub(super) fn configure(a: &Ax, hd: &HeaderMap, b: &Value, owner: Session) -> Response<Body> {
    match b["op"].as_str() {
        Some("link") => start(a, hd, Some(owner)),
        Some("unlink") => match goog::unlink(a, &owner) {
            Ok(()) => js(json!({"ok":true})),
            Err(_) => er(StatusCode::CONFLICT, "Google account was not unlinked"),
        },
        _ => er(StatusCode::BAD_REQUEST, "unknown op"),
    }
}

pub(super) fn login(a: &Ax, hd: &HeaderMap) -> Response<Body> {
    if !goog::available() {
        return page(
            "Google sign-in is disabled. Use <code>apollo-office login-link</code> instead.",
        );
    }
    if goog::linked(a)["sub"].is_null() {
        return page("No Google account is connected yet. Log in with <code>apollo-office login-link</code>, then connect Google in Settings.");
    }
    start(a, hd, None)
}

fn parameters(q: &str) -> Option<(String, String)> {
    if q.len() > 8192 || q.contains('#') {
        return None;
    }
    let url = reqwest::Url::parse(&format!("http://localhost/?{q}")).ok()?;
    let mut names = std::collections::BTreeSet::new();
    for (name, value) in url.query_pairs() {
        if !names.insert(name.clone())
            || name == "error"
            || (name == "iss" && value != "https://accounts.google.com")
        {
            return None;
        }
    }
    let code = query_value(q, "code");
    let state = query_value(q, "state");
    if !(1..=4096).contains(&code.len())
        || !code.bytes().all(|b| b.is_ascii_graphic())
        || !crate::session::valid_code(&state)
    {
        return None;
    }
    Some((code, state))
}

pub(super) async fn callback(a: &Ax, h: &HeaderMap, q: &str) -> Response<Body> {
    let failure = || {
        page("This sign-in could not be confirmed. Start again from the local dashboard. <a href='/'>Back</a>")
    };
    if !canonical(a, h) {
        return failure();
    }
    let Some((code, state)) = parameters(q) else {
        return failure();
    };
    let Some(browser) = auth::cookie(h, &cookie_name(a)) else {
        return failure();
    };
    match goog::back(a, &code, &state, &browser).await {
        Some(Outcome::Linked) => {
            a.say("scout", "Google account connected for sign-in", None);
            page("Google account connected. <a href='/'>Back</a>")
        }
        Some(Outcome::SignedIn(raw)) => {
            // A same-site navigation after the callback sends the Strict cookie.
            let mut response=page("<meta http-equiv=refresh content='0;url=/'><p>Signed in. <a href='/'>Continue</a></p>");
            let signed = auth::signed_in(&raw, &Audience::Local);
            response
                .headers_mut()
                .insert("set-cookie", signed.headers()["set-cookie"].clone());
            response
        }
        None => failure(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn callback_rejects_duplicate_or_contradictory_parameters() {
        let state = "a".repeat(32);
        let q = format!("code=a%2Fb%2Bc%3D&state={state}");
        assert_eq!(
            parameters(&q).unwrap(),
            ("a/b+c=".to_owned(), state.clone())
        );
        for extra in [
            "&code=second",
            "&%63ode=first",
            "&state=bad",
            "&error=refused",
            "&error=",
            "&iss=other",
            "#fragment",
        ] {
            assert!(parameters(&format!("{q}{extra}")).is_none());
        }
        assert!(parameters(&format!("code=%FF&state={state}")).is_none());
    }
}
