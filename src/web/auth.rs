use super::{er, page, Body, HeaderMap, Method, Response, StatusCode};
use crate::{
    app::Ax,
    session::{Audience, Session},
};
use axum::body::to_bytes;
use std::time::Duration;

pub(super) fn single<'a>(h: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = h.get_all(name).iter();
    let raw = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(raw)
}

pub(super) fn cookie(h: &HeaderMap, name: &str) -> Option<String> {
    let mut value = None;
    for header in h.get_all("cookie") {
        for pair in header.to_str().ok()?.split(';') {
            let (key, token) = pair.trim().split_once('=')?;
            if key == name && value.replace(token.to_owned()).is_some() {
                return None;
            }
        }
    }
    value
}

pub(super) fn host(a: &Ax, scope: &Audience, h: &HeaderMap) -> bool {
    let Some(host) = single(h, "host") else {
        return false;
    };
    match scope {
        Audience::Local => ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .any(|local| host == format!("{local}:{}", a.port)),
        Audience::Vpn { listener, .. } => host == listener.to_string(),
    }
}

pub(super) fn origin(scope: &Audience, h: &HeaderMap, required: bool) -> bool {
    if h.contains_key("sec-fetch-site")
        && !matches!(single(h, "sec-fetch-site"), Some("same-origin" | "none"))
    {
        return false;
    }
    if !h.contains_key("origin") {
        return !required;
    }
    let (Some(host), Some(origin)) = (single(h, "host"), single(h, "origin")) else {
        return false;
    };
    let scheme = match scope {
        Audience::Local => "http",
        Audience::Vpn { .. } => "https",
    };
    origin == format!("{scheme}://{host}")
}

pub(super) fn session(a: &Ax, scope: &Audience, h: &HeaderMap) -> Option<Session> {
    let name = match scope {
        Audience::Local => "ao",
        Audience::Vpn { .. } => "__Host-ao-vpn",
    };
    scope.authenticate(&a.db, &cookie(h, name)?)
}

pub(super) fn json(h: &HeaderMap) -> bool {
    if single(h, "x-ao") != Some("1") || h.contains_key("content-encoding") {
        return false;
    }
    let Some(ty) = single(h, "content-type") else {
        return false;
    };
    let mut fields = ty.split(';').map(str::trim);
    fields
        .next()
        .is_some_and(|x| x.eq_ignore_ascii_case("application/json"))
        && fields
            .next()
            .is_none_or(|x| x.eq_ignore_ascii_case("charset=utf-8"))
        && fields.next().is_none()
}

pub(super) fn signed_in(raw: &str, scope: &Audience) -> Response<Body> {
    let cookie = match scope {
        Audience::Local => format!(
            "ao={raw}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
            crate::session::LOCAL_SECONDS
        ),
        Audience::Vpn { .. } => format!(
            "__Host-ao-vpn={raw}; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
            crate::session::VPN_SECONDS
        ),
    };
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header("location", "/")
        .header("cache-control", "no-store")
        .header("set-cookie", cookie)
        .body(Body::empty())
        .unwrap()
}

pub(super) fn vpn_form() -> Response<Body> {
    page("<h1>Apollo Office</h1><form action='/auth/vpn' method='post'><label for='c'>Código de acesso VPN</label> <input id='c' name='c' type='password' pattern='[a-f0-9]{32}' minlength='32' maxlength='32' autocomplete='one-time-code' required> <button type='submit'>Entrar</button></form>")
}

pub(super) fn tunnel_online(signal: &tokio::sync::watch::Receiver<bool>) -> bool {
    *signal.borrow() && signal.has_changed().is_ok()
}

pub(super) async fn vpn_login(
    a: &Ax,
    scope: &Audience,
    m: &Method,
    h: &HeaderMap,
    b: Body,
    signal: &tokio::sync::watch::Receiver<bool>,
) -> Response<Body> {
    if m == Method::GET {
        return vpn_form();
    }
    if m != Method::POST
        || !origin(scope, h, true)
        || single(h, "content-type") != Some("application/x-www-form-urlencoded")
        || h.contains_key("content-encoding")
    {
        return er(StatusCode::FORBIDDEN, "forbidden");
    }
    let Ok(Ok(bytes)) = tokio::time::timeout(Duration::from_secs(8), to_bytes(b, 34)).await else {
        return er(StatusCode::BAD_REQUEST, "body");
    };
    let Some(code) = std::str::from_utf8(&bytes)
        .ok()
        .and_then(|v| v.strip_prefix("c="))
    else {
        return er(StatusCode::BAD_REQUEST, "body");
    };
    if !tunnel_online(signal) {
        return er(StatusCode::FORBIDDEN, "forbidden");
    }
    match scope.redeem(&a.db, code) {
        Ok(Some(cookie)) => signed_in(&cookie, scope),
        Ok(None) => er(StatusCode::UNAUTHORIZED, "login"),
        Err(_) => er(StatusCode::SERVICE_UNAVAILABLE, "login unavailable"),
    }
}
