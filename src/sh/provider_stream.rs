//! Only validated, bounded JSONL events may reach private provider callbacks.
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader};

const MAX_TRACE: u64 = 64 * 1024 * 1024;
const MAX_EVENT: u64 = 16 * 1024 * 1024;

pub(super) async fn events(
    stdout: impl AsyncRead + Unpin,
    callback: &(dyn Fn(&str) + Send + Sync),
) -> Result<String, &'static str> {
    read(stdout, callback, MAX_TRACE, MAX_EVENT).await?;
    Ok(String::new())
}

async fn read(
    stdout: impl AsyncRead + Unpin,
    callback: &(dyn Fn(&str) + Send + Sync),
    total: u64,
    per_event: u64,
) -> Result<(), &'static str> {
    let mut left = total;
    // Limit the underlying reads as well as accumulation into each line.
    let mut reader = BufReader::new(stdout.take(total + 1));
    let mut line = Vec::new();
    loop {
        line.clear();
        let limit = left.min(per_event);
        let size = (&mut reader)
            .take(limit + 1)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| "provider stream unavailable")? as u64;
        if size == 0 {
            return Ok(());
        }
        if size > limit {
            return Err("provider stream exceeds safe limit");
        }
        left -= size;
        let text = std::str::from_utf8(&line).map_err(|_| "invalid provider encoding")?;
        if text.trim().is_empty() {
            continue;
        }
        let event = crate::codex_usage::unique_json(text).map_err(|_| "invalid provider event")?;
        if !event["type"].as_str().is_some_and(|kind| !kind.is_empty()) {
            return Err("unidentified provider event");
        }
        callback(text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[tokio::test]
    async fn private_event_limits_cover_real_reads_duplicate_fields_and_invalid_encoding() {
        let line = "{\"type\":\"ok\"}\n";
        let n = line.len() as u64;
        let events = Mutex::new(Vec::new());
        let push = |text: &str| events.lock().unwrap().push(text.to_owned());
        let data = line.repeat(3);
        let mut reader = data.as_bytes();
        assert_eq!(
            read(&mut reader, &push, 2 * n, n).await,
            Err("provider stream exceeds safe limit")
        );
        assert_eq!(reader.len(), line.len() - 1);
        assert_eq!(*events.lock().unwrap(), [line, line]);
        events.lock().unwrap().clear();
        for bad in [
            &b"{\"type\":\"ok\",\"type\":\"ok\"}\n"[..],
            b"{\"type\":\"ok\",\"x\":{\"i\":1,\"i\":2}}",
            b"{\"type\":\"ok\",\"x\":\"\xff\"}",
            b"{}",
            b"true",
            b"[]",
        ] {
            assert!(read(bad, &push, 128, 64).await.is_err());
        }
        assert!(read(line.as_bytes(), &push, n, n - 1).await.is_err());
        assert!(events.lock().unwrap().is_empty());
        read(line.as_bytes(), &push, n, n).await.unwrap();
        assert_eq!(*events.lock().unwrap(), [line]);
    }
}
