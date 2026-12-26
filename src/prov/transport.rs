//! Direct transport for catalogues and inference. Response text must never
//! reach the diagnostic path, where a remote error could reflect credentials.
use crate::app::{R, X};
use reqwest::{header::HeaderValue, RequestBuilder, Response};
use serde_json::Value;

pub(super) const CATALOGUE: usize = 4 * 1024 * 1024;
pub(crate) const INFERENCE: usize = 16 * 1024 * 1024;
const DIAGNOSTIC: usize = 64 * 1024;

pub(crate) fn headers(
    mut request: RequestBuilder,
    headers: &[(&str, String)],
) -> R<RequestBuilder> {
    for &(key, ref value) in headers {
        if !value.is_empty() {
            let mut field =
                HeaderValue::from_str(value).map_err(|_| X::E("invalid provider header".into()))?;
            field.set_sensitive(true);
            request = request.header(key, field);
        }
    }
    Ok(request)
}

async fn read(mut response: Response, limit: usize) -> R<String> {
    let overflow = || X::E("provider reply too large".into());
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(overflow());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| X::Net("provider reply unavailable".into()))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(overflow());
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes).map_err(|_| X::E("invalid provider encoding".into()))
}

fn quota(message: &str) -> bool {
    let s = message.to_ascii_lowercase();
    s.contains("quota") || s.contains("credit balance")
}

pub(crate) async fn document(response: Response, limit: usize) -> R<Value> {
    let status = response.status();
    let message = || format!("provider HTTP {}", status.as_u16());
    if matches!(status.as_u16(), 402 | 429 | 529) {
        return Err(X::Lim(message()));
    }
    if !status.is_success() {
        if status.is_redirection() {
            return Err(X::E(message()));
        }
        if read(response, DIAGNOSTIC)
            .await
            .is_ok_and(|text| quota(&text))
        {
            return Err(X::Lim(message()));
        }
        return Err(if status.is_server_error() {
            X::Net(message())
        } else {
            X::E(message())
        });
    }
    let text = read(response, limit).await?;
    let value = crate::codex_usage::unique_json(&text)
        .map_err(|_| X::E("invalid provider reply".into()))?;
    if !value.is_object() || value.get("error").is_some_and(|e| !e.is_null()) {
        let detail = value["error"]["message"]
            .as_str()
            .or_else(|| value[0]["error"]["message"].as_str());
        if detail.is_some_and(quota) {
            return Err(X::Lim("provider quota unavailable".into()));
        }
        return Err(X::E("provider rejected the request".into()));
    }
    Ok(value)
}
