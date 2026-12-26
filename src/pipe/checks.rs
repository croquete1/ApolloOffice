//! Validate an entire test request before recording it or executing any part.
use super::{Ax, Job, MAX_NAMED_CHECKS, MAX_NAMED_CHECK_NAME_BYTES, R, X};
use regex::Regex;
use serde_json::Value;
use std::collections::BTreeSet;

const MAX_TEST_COMMAND_BYTES: usize = 8192;

pub(super) fn requested(tests: &Value) -> Result<Vec<String>, String> {
    let Some(list) = tests.as_array().filter(|v| !v.is_empty()) else {
        return Err("answer without test_cmd or tests".into());
    };
    let invalid = || {
        format!(
        "answer must name at most {MAX_NAMED_CHECKS} distinct checks; each name must be non-empty, unpadded, at most {MAX_NAMED_CHECK_NAME_BYTES} bytes, and contain no control characters"
    )
    };
    if list.len() > MAX_NAMED_CHECKS {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    list.iter()
        .map(|value| {
            let name = value.as_str().ok_or_else(invalid)?;
            if name.is_empty()
                || name.len() > MAX_NAMED_CHECK_NAME_BYTES
                || name != name.trim()
                || name.chars().any(char::is_control)
                || !seen.insert(name)
            {
                return Err(invalid());
            }
            Ok(name.to_owned())
        })
        .collect()
}

#[derive(Eq, PartialEq)]
pub(super) struct Policy {
    tests: String,
    command: String,
    green: String,
}

impl Policy {
    pub(super) fn read(a: &Ax, j: &Job) -> R<Self> {
        a.db.0
            .lock()
            .unwrap()
            .query_row(
                "select tests,tcmd,green from rp where full=? and on_=1",
                [&j.repo],
                |row| {
                    Ok(Self {
                        tests: row.get(0)?,
                        command: row.get(1)?,
                        green: row.get(2)?,
                    })
                },
            )
            .map_err(|_| X::Defer("Test policy unavailable or repository disabled".into()))
    }

    pub(super) fn confirm(&self, a: &Ax, j: &Job) -> R<()> {
        super::kill(a, j)?;
        if *self != Self::read(a, j)? {
            return Err(X::Defer(
                "Repository test policy changed; preserve checkout".into(),
            ));
        }
        Ok(())
    }

    pub(super) fn bad_command(&self, tc: &str) -> Option<String> {
        if tc.trim().is_empty() {
            return Some("test_cmd is empty".into());
        }
        if tc.len() > MAX_TEST_COMMAND_BYTES || tc.contains('\0') {
            return Some("test_cmd exceeds the command limit or contains NUL".into());
        }
        if Regex::new(crate::mcp::BAD).unwrap().is_match(tc) {
            return Some("test_cmd contains forbidden commands".into());
        }
        if Regex::new(crate::mcp::STAGED_GIT).unwrap().is_match(tc) {
            return Some("test_cmd must only run the tests; it may not run git history, index or commit commands".into());
        }
        let re = self.command.trim();
        if !re.is_empty() {
            match Regex::new(re) {
                Ok(rx) if !rx.is_match(tc) => return Some(format!("test_cmd is not permitted by this repository's approved test-command policy ({re})")),
                Err(e) => return Some(format!("repository test-command policy regex is invalid ({e})")),
                _ => {}
            }
        }
        None
    }

    pub(super) fn classifier(&self) -> Result<Option<Regex>, String> {
        let re = self.tests.trim();
        if re.is_empty() {
            return Ok(None);
        }
        Regex::new(re).map(Some).map_err(|e| format!("repository test classifier regex is invalid ({e}); fix rp.tests before staged runs"))
    }

    pub(super) fn green_allow(&self) -> Result<Regex, String> {
        let re = self.green.trim();
        if re.is_empty() {
            return Err("staged GREEN requires a production-file allowlist for this repository (rp.green); none configured, so no fix may be committed".into());
        }
        Regex::new(re).map_err(|e| format!("repository GREEN allowlist regex is invalid ({e}); fix rp.green before staged runs"))
    }
}

pub(super) struct Request {
    command: String,
    names: Vec<String>,
}

fn command(value: &Value) -> Result<&str, String> {
    if !value.is_object() {
        return Err("invalid test_cmd request".into());
    }
    value.get("test_cmd").map_or(Ok(""), |v| {
        v.as_str().ok_or_else(|| "test_cmd must be a string".into())
    })
}

fn names(value: &Value) -> Result<Vec<String>, String> {
    match value.get("tests") {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) if items.is_empty() => Ok(Vec::new()),
        Some(value) => requested(value),
    }
}

// A new review can add checks. It cannot replace the original PR's checks.
// Old jobs without a PR-specific command still go through repository CI.
pub(super) fn pr_requests(
    policy: &Policy,
    job: &Value,
    proposal: Option<&Value>,
) -> Result<Vec<Request>, String> {
    let original = command(job)?;
    let mut requests: Vec<Request> = Vec::new();
    for value in std::iter::once(job).chain(proposal) {
        let supplied = command(value)?;
        let tc = if supplied.is_empty() {
            original
        } else {
            supplied
        };
        let names = names(value)?;
        if tc.is_empty() {
            if names.is_empty() {
                continue;
            }
            return Err("test_cmd required for named checks".into());
        }
        if let Some(message) = policy.bad_command(tc) {
            return Err(message);
        }
        if let Some(first) = requests.first_mut().filter(|first| first.command == tc) {
            for name in names {
                if !first.names.contains(&name) {
                    first.names.push(name);
                }
            }
            if first.names.len() > MAX_NAMED_CHECKS {
                return Err("too many distinct named checks for test_cmd".into());
            }
        } else {
            requests.push(Request {
                command: tc.into(),
                names,
            });
        }
    }
    Ok(requests)
}

pub(super) fn preflight(a: &Ax, j: &Job) -> R<()> {
    if matches!(j.kind.as_str(), "review" | "rebase") {
        let policy = Policy::read(a, j)?;
        pr_requests(&policy, &j.d, None).map_err(X::Drop)?;
    }
    Ok(())
}

pub(super) async fn run_pr_checks(
    a: &Ax,
    j: &Job,
    policy: &Policy,
    requests: &[Request],
    expected: &(String, String),
) -> R<String> {
    policy.confirm(a, j)?;
    for request in requests {
        super::require_ci_snapshot(expected, &super::ci_snapshot(a, j).await?)?;
        policy.confirm(a, j)?;
        let (exit, output) =
            super::run_t(a, j, &expected.0, &request.command, &request.names).await?;
        super::restore_test_branch(a, j, &expected.0).await?;
        super::require_ci_snapshot(expected, &super::ci_snapshot(a, j).await?)?;
        policy.confirm(a, j)?;
        if exit != 0 {
            return Ok(format!("Tests fail:\n{}", crate::sh::last(&output, 3000)));
        }
        let missing = super::missing_named_checks(&request.names, &output);
        if !missing.is_empty() {
            return Ok(format!("Missing passing checks: {}", missing.join(", ")));
        }
    }
    Ok(String::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_names_at_both_limits() {
        let mut checks: Vec<String> = (0..MAX_NAMED_CHECKS)
            .map(|i| format!("group test {i}"))
            .collect();
        checks[0] = "x".repeat(MAX_NAMED_CHECK_NAME_BYTES);
        assert_eq!(requested(&json!(checks)).unwrap(), checks);
        checks.push("extra".into());
        assert!(requested(&json!(checks)).is_err());
        for v in [
            Value::Null,
            json!("check"),
            json!([]),
            json!(["check", {}]),
            json!(["foo", "foo"]),
        ] {
            assert!(requested(&v).is_err());
        }
    }
}
