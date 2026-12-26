use crate::app::Ax;
use serde_json::json;
use std::future::Future;

async fn deliver<F, S>(mut attempt: impl FnMut() -> F, pause: impl Fn(u64) -> S)
where
    F: Future<Output = bool>,
    S: Future<Output = ()>,
{
    for delay_ms in [0, 30_000, 60_000] {
        if delay_ms != 0 {
            pause(delay_ms).await;
        }
        if attempt().await {
            return;
        }
    }
}

pub async fn send(a: &Ax, ti: &str, m: &str, p: u8) {
    // A restored webhook is not a private installation's outbound policy.
    if a.coordinator.is_some() {
        return;
    }
    let s = a.set();
    let n = s["ntfy"].as_str().unwrap_or("").trim();
    let d = s["discord"].as_str().unwrap_or("").trim();
    // A confirmed destination must never be retried because another one failed.
    let ntfy = async {
        if n.starts_with("https://") || n.starts_with("http://") {
            let title = ti.replace(|c: char| !c.is_ascii(), "");
            deliver(
                || async {
                    a.hc.post(n)
                        .header("Title", title.as_str())
                        .header("Priority", p.to_string())
                        .body(m.to_string())
                        .send()
                        .await
                        .is_ok_and(|r| r.status().is_success())
                },
                crate::app::sl,
            )
            .await;
        }
    };
    let discord = async {
        if d.starts_with("https://") {
            let c = crate::sh::head(&format!("**{ti}**\n{m}"), 1900);
            let payload = json!({"content": c, "allowed_mentions": {"parse": []}});
            deliver(
                || async {
                    a.hc.post(d)
                        .json(&payload)
                        .send()
                        .await
                        .is_ok_and(|r| r.status().is_success())
                },
                crate::app::sl,
            )
            .await;
        }
    };
    tokio::join!(ntfy, discord);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::future::ready;

    #[tokio::test]
    async fn independent_retries_stop_after_success_or_last_attempt() {
        let first = RefCell::new(Vec::new());
        let second = RefCell::new(Vec::new());
        let mut calls = 0;
        let mut failures = 0;
        tokio::join!(
            deliver(
                || {
                    calls += 1;
                    ready(true)
                },
                |ms| {
                    first.borrow_mut().push(ms);
                    ready(())
                }
            ),
            deliver(
                || {
                    failures += 1;
                    ready(false)
                },
                |ms| {
                    second.borrow_mut().push(ms);
                    ready(())
                }
            )
        );
        assert_eq!((calls, failures), (1, 3));
        assert!(first.borrow().is_empty());
        assert_eq!(*second.borrow(), [30_000, 60_000]);
        let mut recovered = 0;
        deliver(
            || {
                recovered += 1;
                ready(recovered == 2)
            },
            |ms| {
                assert_eq!(ms, 30_000);
                ready(())
            },
        )
        .await;
        assert_eq!(recovered, 2);
    }
}
