//! Validate the complete set of operations before executing the first one.
//! This applies only to executable replies, not historical tool references.
use super::{R, X};
use serde_json::Value;
use std::collections::HashSet;

const MAX_CALLS: usize = 128;

pub(super) struct Invocation {
    pub id: Value,
    pub name: String,
    pub arguments: Value,
}

fn invalid() -> X {
    X::E("invalid provider tool batch".into())
}

pub(super) fn decode(calls: &[Value], format: &str) -> R<Vec<Invocation>> {
    if calls.len() > MAX_CALLS {
        return Err(invalid());
    }
    let mut ids = HashSet::new();
    let mut result = Vec::with_capacity(calls.len());
    for call in calls {
        let id = &call["id"];
        if format != "ollama" || !id.is_null() {
            let key = id
                .as_str()
                .filter(|s| {
                    !s.is_empty() && s.len() <= 256 && s.bytes().all(|c| c.is_ascii_graphic())
                })
                .ok_or_else(invalid)?;
            if !ids.insert(key) {
                return Err(invalid());
            }
        }
        let (name, arguments) = if format == "anthropic" {
            (call["name"].as_str(), call["input"].clone())
        } else {
            if call.get("type").is_some_and(|kind| kind != "function") {
                return Err(invalid());
            }
            let function = &call["function"];
            let arguments = match &function["arguments"] {
                Value::String(raw) => {
                    crate::codex_usage::unique_json(raw).map_err(|_| invalid())?
                }
                v if v.is_object() => v.clone(),
                _ => return Err(invalid()),
            };
            (function["name"].as_str(), arguments)
        };
        let name = name.ok_or_else(invalid)?;
        crate::mcp::validate(name, &arguments).map_err(|_| invalid())?;
        result.push(Invocation {
            id: id.clone(),
            name: name.into(),
            arguments,
        });
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_complete_calls_are_executable_and_empty_values_are_not_omissions() {
        let call = json!({"id":"one","type":"function","function":{"name":"write","arguments":"{\"path\":\"file\",\"text\":\"\"}"}});
        assert_eq!(
            decode(std::slice::from_ref(&call), "openai").unwrap()[0].arguments["text"],
            ""
        );
        assert!(decode(&[call.clone(), call.clone()], "openai").is_err());
        assert!(decode(&[json!({"id":"id-only"})], "openai").is_err());
        let mut bad = call.clone();
        bad["function"]["arguments"] =
            json!("{\"path\":\"file\",\"text\":\"one\",\"text\":\"two\"}");
        assert!(decode(&[bad], "openai").is_err());
        for value in [
            json!(""),
            json!([]),
            json!(false),
            json!({"path":"x"}),
            json!(null),
        ] {
            let mut bad = call.clone();
            bad["function"]["arguments"] = value;
            assert!(decode(&[bad], "openai").is_err());
        }
        let mut batch = Vec::new();
        for n in 0..MAX_CALLS {
            batch.push(json!({"id":n.to_string(),"name":"ls","input":{}}));
        }
        assert_eq!(decode(&batch, "anthropic").unwrap().len(), MAX_CALLS);
        batch.push(json!({"id":"extra","name":"ls","input":{}}));
        assert!(decode(&batch, "anthropic").is_err());
    }
}
