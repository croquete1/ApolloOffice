use crate::app::{Ax, Rn};
use crate::sh::q;
use base64::Engine;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const BAD: &str = r"(?i)\bgit\s+(push|remote|config|credential)|\.git/(hooks|config|info)|hooksPath|fsmonitor|\bgh\b|\bcurl\b.*\|\s*(ba)?sh|\bwget\b.*\|\s*(ba)?sh|\bssh\b|\bscp\b|rm\s+-rf\s+[~/$]|\bsudo\b|security\s+find|\.ssh\b|keychain|GIT_CONFIG|extraheader";

// In staged mode the office owns git history; model shell commands cannot forge
// the required RED/GREEN commits or move the branch away from verified checkpoints.
pub const STAGED_GIT: &str = r"(?i)\bgit\b[^|&;]*\b(commit|reset|rebase|cherry-pick|revert|merge|am|apply|stash|branch|checkout|switch|restore|tag|update-ref|update-index|commit-tree|hash-object|write-tree|fast-import|filter-branch|filter-repo|replace|notes|reflog|symbolic-ref|gc|prune|clean|mv|rm)\b";

fn pa(p: &str) -> Result<String, String> {
    let s = p.trim().trim_start_matches('/');
    let mut o: Vec<&str> = vec![];
    for c in s.split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => return Err("path outside repo".into()),
            x => o.push(x),
        }
    }
    Ok(if o.is_empty() {
        ".".into()
    } else {
        o.join("/")
    })
}

fn pw(p: &str) -> Result<String, String> {
    let s = pa(p)?;
    if s.split('/').any(|p| p.eq_ignore_ascii_case(".git")) {
        return Err("writing inside .git is not allowed".into());
    }
    Ok(s)
}

type Definition = (&'static str, &'static str, Value);
pub fn defs() -> &'static [Definition] {
    static TOOLS: std::sync::LazyLock<Vec<Definition>> = std::sync::LazyLock::new(|| {
        vec![
        ("read", "Read a file in the repo (path relative to repo root). Returns numbered lines.", json!({"type": "object", "properties": {"path": {"type": "string"}, "from": {"type": "integer","minimum":1,"maximum":u32::MAX}, "n": {"type": "integer","minimum":1,"maximum":2000}}, "required": ["path"]})),
        ("write", "Create or overwrite a file in the repo with the given text.", json!({"type": "object", "properties": {"path": {"type": "string"}, "text": {"type": "string"}}, "required": ["path", "text"]})),
        ("edit", "Replace an exact string in a file. old must match exactly once unless all=true.", json!({"type": "object", "properties": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}, "all": {"type": "boolean"}}, "required": ["path", "old", "new"]})),
        ("grep", "Search tracked files with git grep -n -E. Optional path or glob to narrow.", json!({"type": "object", "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}}, "required": ["pattern"]})),
        ("ls", "List a directory in the repo.", json!({"type": "object", "properties": {"path": {"type": "string"}}})),
        ("sh", "Run a shell command (bash) in the repo root on the build machine. For builds, tests and git (no push). Output is truncated to the last 30000 chars. Default timeout 20 min, max 60; free-first model commands are capped at 3 min.", json!({"type": "object", "properties": {"cmd": {"type": "string"}, "min": {"type": "integer","minimum":1,"maximum":60}}, "required": ["cmd"]})),
    ]
    });
    &TOOLS
}

pub(crate) fn validate(name: &str, args: &Value) -> Result<(), String> {
    let invalid = || "invalid tool or arguments".to_string();
    let object = args.as_object().ok_or_else(invalid)?;
    let (_, _, schema) = defs()
        .iter()
        .find(|(n, _, _)| *n == name)
        .ok_or_else(invalid)?;
    if let Some(required) = schema["required"].as_array() {
        for key in required {
            if !object.contains_key(key.as_str().ok_or_else(invalid)?) {
                return Err(invalid());
            }
        }
    }
    for (key, value) in object {
        let field = &schema["properties"][key];
        let valid = match field["type"].as_str() {
            Some("string") => value.as_str().is_some_and(|s| {
                !s.contains('\0')
                    && match key.as_str() {
                        "path" => {
                            !s.chars().any(char::is_control)
                                && !s.trim().is_empty()
                                && (if matches!(name, "write" | "edit") {
                                    pw(s)
                                } else {
                                    pa(s)
                                })
                                .is_ok_and(|p| p != "." || matches!(name, "ls" | "grep"))
                        }
                        "old" => !s.is_empty(),
                        "cmd" | "pattern" => !s.trim().is_empty(),
                        _ => true,
                    }
            }),
            Some("boolean") => value.is_boolean(),
            Some("integer") => value.as_u64().is_some_and(|n| {
                field["minimum"].as_u64().is_some_and(|min| n >= min)
                    && field["maximum"].as_u64().is_some_and(|max| n <= max)
            }),
            _ => false,
        };
        if !valid {
            return Err(invalid());
        }
    }
    Ok(())
}

fn private_checkout(a: &Ax, r: &Rn) -> Result<String, String> {
    let denied = || "inactive private model session".to_owned();
    crate::routing::validate(a, &r.md).map_err(|_| denied())?;
    let (id, scope) = r.worker.as_ref().ok_or_else(denied)?;
    let job = a.db.observe_retry(*id).map_err(|_| denied())?.job;
    let path = crate::pipe::dir(a, &job);
    let checkout = path
        .strip_prefix(crate::sh::private::WORK)
        .and_then(|s| s.strip_prefix('/'))
        .filter(|s| !s.is_empty() && !s.contains('/') && *s != "." && *s != "..")
        .ok_or_else(denied)?;
    if r.repo != job.repo || job.h() != r.h || job.s("private_worker") != *scope || r.dir != path {
        return Err(denied());
    }
    Ok(checkout.to_owned())
}

async fn private_file(
    a: &Ax,
    r: &Rn,
    checkout: &str,
    tool: &str,
    args: &Value,
) -> Result<String, String> {
    // The controller never opens a worker path. The trusted interpreter and
    // stdlib live in the immutable image, not in the project's environment.
    let path = pa(args["path"].as_str().ok_or("missing path")?)?;
    let body = json!({"args":args,"path":path,"tool":tool,"checkout":checkout});
    let payload = base64::engine::general_purpose::STANDARD.encode(body.to_string().as_bytes());
    let script = format!(
        "/usr/bin/python3 -I -S - <<'APOLLO_FILES'\n{}\nmain('{payload}')\nAPOLLO_FILES\n",
        include_str!("mcp/private_files.py")
    );
    let out = crate::sh::hx_repo(a, &r.h, r, &script, 120).await;
    if out.c != 0 || out.o.is_empty() {
        return Err("private file operation unavailable, check the file before retrying".into());
    }
    Ok(out.o)
}

pub async fn call(a: &Ax, r: &Rn, n: &str, g: &Value) -> Result<String, String> {
    validate(n, g)?;
    let checkout = a
        .coordinator
        .as_ref()
        .map(|_| private_checkout(a, r))
        .transpose()?;
    let d = &r.dir;
    let s = |k: &str| g[k].as_str().unwrap_or("").to_string();
    if !r.w.is_empty() {
        let x = match n {
            "sh" => s("cmd"),
            "grep" => s("pattern"),
            _ => s("path"),
        };
        a.cmd(
            &r.w,
            &format!(
                "{}: {n} {}",
                r.h,
                x.split_whitespace().collect::<Vec<_>>().join(" ")
            ),
        );
    }
    if let Some(checkout) = checkout.filter(|_| matches!(n, "read" | "write" | "edit")) {
        return private_file(a, r, &checkout, n, g).await;
    }
    match n {
        "read" => {
            let f = g["from"].as_u64().unwrap_or(1).max(1);
            let c = g["n"].as_u64().unwrap_or(400).clamp(1, 2000);
            let o = crate::sh::hx_repo(a, &r.h, r, &format!("cd \"{d}\" && awk -v a={f} -v b={} 'NR>=a && NR<=b {{printf \"%6d\\t%s\\n\", NR, $0}}' {}", f + c - 1, q(&format!("./{}",pa(&s("path"))?))), 120).await;
            if o.c != 0 {
                return Err(if o.e.trim().is_empty() {
                    "read failed".into()
                } else {
                    o.e
                });
            }
            Ok(if o.o.is_empty() {
                "(empty or past end)".into()
            } else {
                o.o
            })
        }
        "write" => wr(a, r, &pw(&s("path"))?, &s("text"))
            .await
            .map(|_| "ok".into()),
        "edit" => {
            let p = pw(&s("path"))?;
            let o = crate::sh::hx_repo_output(
                a,
                &r.h,
                r,
                &format!(
                    "set -o pipefail; cd \"{d}\" && head -c {} < {} | base64",
                    REQUEST_LIMIT + 1,
                    q(&p)
                ),
                120,
                true,
            )
            .await;
            if o.c != 0 {
                return Err(if o.e.trim().is_empty() {
                    "read failed".into()
                } else {
                    o.e
                });
            }
            let b = base64::engine::general_purpose::STANDARD
                .decode(o.o.split_whitespace().collect::<String>())
                .map_err(|e| e.to_string())?;
            if b.len() > REQUEST_LIMIT {
                return Err("file too large to edit".into());
            }
            let t = String::from_utf8(b).map_err(|_| "file is not UTF-8".to_string())?;
            let (ol, nw) = (s("old"), s("new"));
            if ol.is_empty() {
                return Err("old must not be empty".into());
            }
            let k = t.matches(&ol).count();
            if k == 0 {
                return Err("old string not found".into());
            }
            let al = g["all"].as_bool().unwrap_or(false);
            if k > 1 && !al {
                return Err(format!(
                    "old string found {k} times, make it unique or set all"
                ));
            }
            if k.saturating_mul(nw.len().saturating_sub(ol.len())) > REQUEST_LIMIT - t.len() {
                return Err("edited file too large".into());
            }
            let nt = if al {
                t.replace(&ol, &nw)
            } else {
                t.replacen(&ol, &nw, 1)
            };
            wr(a, r, &p, &nt).await?;
            Ok(format!("replaced {}", if al { k } else { 1 }))
        }
        "grep" => {
            let pt = q(&pa(g["path"].as_str().unwrap_or("."))?);
            let o = crate::sh::hx_repo(
                a,
                &r.h,
                r,
                &format!(
                    "cd \"{d}\" && git grep -n -I -E -e {} -- {pt} | head -300",
                    q(&s("pattern"))
                ),
                120,
            )
            .await;
            Ok(if o.o.is_empty() {
                "(no matches)".into()
            } else {
                o.o
            })
        }
        "ls" => Ok(crate::sh::hx_repo(
            a,
            &r.h,
            r,
            &format!(
                "cd \"{d}\" && ls -la -- {}",
                q(&pa(g["path"].as_str().unwrap_or("."))?)
            ),
            60,
        )
        .await
        .all()),
        "sh" => {
            let c = s("cmd");
            if regex::Regex::new(BAD).unwrap().is_match(&c) {
                return Err("command not allowed here".into());
            }
            if r.staged && regex::Regex::new(STAGED_GIT).unwrap().is_match(&c) {
                return Err("git history is controlled by the office in staged mode: edit files only; the office creates the test and fix commits".into());
            }
            let m = g["min"].as_u64().unwrap_or(20).clamp(1, 60);
            let m = if crate::routing::enabled(a) && crate::routing::is_free(&r.md) {
                m.min(3)
            } else {
                m
            };
            // The controller already prepared this project environment. Make it
            // the default for model commands too, including commands that cd
            // into a subdirectory. Never source repository activation scripts.
            let env = "if [ -x .venv/bin/python ]; then export VIRTUAL_ENV=\"$PWD/.venv\"; export PATH=\"$PWD/.venv/bin:$PATH\"; fi";
            let o = crate::sh::hx_repo(
                a,
                &r.h,
                r,
                &format!(
                    "cd \"{d}\" && {{ {env}; to {} bash -c {}\n}} 2>&1; echo \"[exit $?]\"",
                    m * 60,
                    q(&c)
                ),
                m * 60 + 30,
            )
            .await;
            let t = o.all();
            Ok(if t.len() > 30000 {
                format!("…{}", crate::sh::last(&t, 30000))
            } else {
                t
            })
        }
        _ => Err("unknown tool".into()),
    }
}

async fn wr(a: &Ax, r: &Rn, p: &str, t: &str) -> Result<(), String> {
    let b = base64::engine::general_purpose::STANDARD.encode(t.as_bytes());
    let o = crate::sh::hx_repo(a, &r.h, r, &format!("cd \"{}\" || exit 1; c=; IFS=/ read -ra xs <<< {p}; for x in \"${{xs[@]}}\"; do c=\"${{c:+$c/}}$x\"; if [ -L \"$c\" ]; then echo 'path goes through a symlink' >&2; exit 9; fi; done; mkdir -p -- \"$(dirname -- {p})\" && base64 -d > {p} <<'B64'\n{b}\nB64", r.dir, p = q(p)), 120).await;
    if o.c != 0 {
        return Err(if o.e.trim().is_empty() {
            "write failed".into()
        } else {
            o.e
        });
    }
    Ok(())
}

pub(crate) const REQUEST_LIMIT: usize = 16 << 20;

pub(crate) fn session_id(token: &str) -> Option<String> {
    use sha2::{Digest, Sha256};
    (token.len() == 64
        && token
            .bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f')))
    .then(|| hex::encode(Sha256::digest(token.as_bytes())))
}

pub(crate) fn active(a: &Ax, token: &str) -> bool {
    session_id(token).is_some_and(|id| a.runs.lock().unwrap().contains_key(&id))
}

pub(crate) fn request(raw: &[u8]) -> Option<Value> {
    let value = crate::codex_usage::unique_json(std::str::from_utf8(raw).ok()?).ok()?;
    (value["jsonrpc"] == "2.0"
        && (value["id"].is_string() || value["id"].is_i64() || value["id"].is_u64())
        && value["method"].is_string()
        && value.get("params").is_none_or(Value::is_object))
    .then_some(value)
}

pub async fn handle(a: &Ax, t: &str, m: &Value) -> Value {
    let id = m["id"].clone();
    let Some(r) = session_id(t).and_then(|key| a.runs.lock().unwrap().get(&key).cloned()) else {
        return json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32001, "message": "run is over"}});
    };
    match m["method"].as_str().unwrap_or("") {
        "initialize" => {
            json!({"jsonrpc": "2.0", "id": id, "result": {"protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"), "capabilities": {"tools": {}}, "serverInfo": {"name": "office", "version": crate::app::V}}})
        }
        "tools/list" => {
            json!({"jsonrpc": "2.0", "id": id, "result": {"tools": defs().iter().map(|(n, d, s)| json!({"name": n, "description": d, "inputSchema": s})).collect::<Vec<_>>()}})
        }
        "tools/call" => {
            let n = m["params"]["name"].as_str().unwrap_or("");
            let empty = json!({});
            let g = m["params"].get("arguments").unwrap_or(&empty);
            match call(a, &r, n, g).await {
                Ok(x) => {
                    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": crate::sh::head(&x, 100_000)}]}})
                }
                Err(e) => {
                    json!({"jsonrpc": "2.0", "id": id, "result": {"content": [{"type": "text", "text": format!("error: {e}")}], "isError": true}})
                }
            }
        }
        "ping" => json!({"jsonrpc": "2.0", "id": id, "result": {}}),
        _ => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "method not found"}})
        }
    }
}

fn session_token(argument: &str) -> Option<zeroize::Zeroizing<String>> {
    let path = std::path::Path::new(argument.strip_prefix('@')?);
    if path.file_name()? != "office.tok" {
        return None;
    }
    let token = zeroize::Zeroizing::new(crate::service_file::private_text(path, 64, 64).ok()?);
    session_id(&token)?;
    Some(token)
}

async fn exchange(
    client: &reqwest::Client,
    port: u16,
    token: &str,
    message: &Value,
) -> Option<Value> {
    let mut response = client
        .post(format!("http://127.0.0.1:{port}/int/mcp"))
        .header("x-run", token)
        .json(message)
        .send()
        .await
        .ok()?;
    if response.status() != reqwest::StatusCode::OK {
        return None;
    }
    let mut raw = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if raw.len().checked_add(chunk.len())? > 1 << 20 {
            return None;
        }
        raw.extend_from_slice(&chunk)
    }
    let value = crate::codex_usage::unique_json(std::str::from_utf8(&raw).ok()?).ok()?;
    (value["jsonrpc"] == "2.0" && value["id"] == message["id"]).then_some(value)
}

pub async fn bridge(port: u16, argument: String) {
    use tokio::io::AsyncReadExt;
    let Some(token) = session_token(&argument) else {
        return;
    };
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .timeout(std::time::Duration::from_secs(4 * 3600))
        .build()
    else {
        return;
    };
    let mut input = BufReader::new(tokio::io::stdin());
    let mut out = tokio::io::stdout();
    loop {
        let mut line = Vec::new();
        let Ok(1..) = (&mut input)
            .take(REQUEST_LIMIT as u64 + 1)
            .read_until(b'\n', &mut line)
            .await
        else {
            break;
        };
        if line.len() > REQUEST_LIMIT {
            break;
        }
        let Some(m) = request(&line) else { continue };
        let reply=exchange(&client,port,&token,&m).await.unwrap_or_else(||json!({"jsonrpc":"2.0","id":m["id"],"error":{"code":-32000,"message":"office session unavailable"}}));
        if out
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .is_err()
            || out.flush().await.is_err()
        {
            break;
        }
    }
}

#[cfg(test)]
mod t {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn shell_uses_prepared_project_environment_after_changing_directory() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!(
            "apollo-venv-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir_all(root.join(".venv/bin")).unwrap();
        std::fs::create_dir(root.join("tool")).unwrap();
        let python = root.join(".venv/bin/python");
        std::fs::write(&python, "#!/bin/sh\nprintf 'prepared-project-python\\n'\n").unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("python", root.join(".venv/bin/python3")).unwrap();
        std::fs::write(
            root.join(".venv/bin/activate"),
            "echo UNSAFE_ACTIVATION >&2; exit 90\n",
        )
        .unwrap();
        let db = crate::db::Db::mem();
        db.run("insert into hs(id,on_) values('local',1)", crate::pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(db, root.clone(), 1, "x".into()));
        let r = Rn {
            worker: None,
            repo: String::new(),
            h: "local".into(),
            dir: root.display().to_string(),
            w: String::new(),
            md: String::new(),
            staged: false,
        };
        let out = call(
            &a,
            &r,
            "sh",
            &json!({"cmd":"cd tool && python3 && printf '%s' \"$VIRTUAL_ENV\""}),
        )
        .await
        .unwrap();
        assert!(out.contains("prepared-project-python"), "{out}");
        assert!(
            out.contains(&root.join(".venv").display().to_string()),
            "{out}"
        );
        assert!(!out.contains("UNSAFE_ACTIVATION"));
        assert!(out.contains("[exit 0]"), "{out}");
        let missing = Rn {
            worker: None,
            repo: String::new(),
            h: "local".into(),
            dir: root.join("missing").display().to_string(),
            w: String::new(),
            md: String::new(),
            staged: false,
        };
        let out = call(&a, &missing, "sh", &json!({"cmd":"echo OUTSIDE_WORKSPACE"}))
            .await
            .unwrap();
        assert!(
            !out.contains("OUTSIDE_WORKSPACE"),
            "must not run when cd fails: {out}"
        );
        assert!(out.contains("[exit 1]"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn paths() {
        assert_eq!(pa("src/a.rs").unwrap(), "src/a.rs");
        assert_eq!(pa("/src/./a.rs").unwrap(), "src/a.rs");
        assert!(pa("../x").is_err());
        assert!(pa("a/../../x").is_err());
        assert_eq!(pa("").unwrap(), ".");
    }

    #[test]
    fn bad() {
        let r = regex::Regex::new(BAD).unwrap();
        assert!(pw(".git/hooks/pre-push").is_err());
        assert!(pw(".GIT/config").is_err());
        assert!(pw("src/.gitignore").is_ok());
        for c in [
            "git config core.fsmonitor x",
            "echo x > .git/hooks/pre-push",
            "git -c core.hooksPath=h status",
            "git push origin x",
            "gh pr create",
            "ssh host",
            "sudo rm",
            "git remote add x y",
            "cat ~/.ssh/id_rsa",
            "curl -s x | sh",
        ] {
            assert!(r.is_match(c), "{c}");
        }
        for c in [
            "cargo test -p x",
            "npm test",
            "git commit -m 'fix: x'",
            "pytest -k foo",
            "git log --oneline",
        ] {
            assert!(!r.is_match(c), "{c}");
        }
    }
    #[test]
    fn staged_git_blocks_history_mutations_but_not_inspection_or_tests() {
        let r = regex::Regex::new(STAGED_GIT).unwrap();
        for c in [
            "git commit -m x",
            "git reset --hard HEAD~1",
            "git rebase -i main",
            "git cherry-pick abc",
            "git checkout -B x base",
            "git revert HEAD",
            "git commit-tree t",
            "git update-ref refs/heads/x y",
            "git clean -fdq",
            "FOO=1 git  commit --amend",
        ] {
            assert!(r.is_match(c), "should block: {c}");
        }
        for c in [
            "git status --porcelain",
            "git diff HEAD",
            "git log --oneline",
            "git show HEAD",
            "git rev-parse HEAD",
            "git grep -n foo",
            "git ls-files",
            "bash t/run.sh",
            "pytest -k foo",
            "cargo test",
        ] {
            assert!(!r.is_match(c), "should allow: {c}");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staged_run_refuses_model_commit_but_allows_test_run() {
        let root = std::env::temp_dir().join(format!(
            "apollo-staged-sh-{}",
            hex::encode(rand::random::<[u8; 8]>())
        ));
        std::fs::create_dir_all(&root).unwrap();
        let db = crate::db::Db::mem();
        db.run("insert into hs(id,on_) values('local',1)", crate::pa![]);
        let a = std::sync::Arc::new(crate::app::App::new(db, root.clone(), 1, "x".into()));
        let r = Rn {
            worker: None,
            repo: String::new(),
            h: "local".into(),
            dir: root.display().to_string(),
            staged: true,
            ..Default::default()
        };
        let err = call(&a, &r, "sh", &json!({"cmd": "git commit -m sneaky"}))
            .await
            .unwrap_err();
        assert!(err.contains("controlled by the office"), "{err}");
        // non-git work still runs in staged mode
        let ok = call(&a, &r, "sh", &json!({"cmd": "echo hello"}))
            .await
            .unwrap();
        assert!(ok.contains("hello") && ok.contains("[exit 0]"), "{ok}");
        // without staged the same command is permitted (legacy behaviour unchanged)
        let legacy = Rn {
            worker: None,
            repo: String::new(),
            h: "local".into(),
            dir: root.display().to_string(),
            ..Default::default()
        };
        let out = call(
            &a,
            &legacy,
            "sh",
            &json!({"cmd": "git init -q && git status --porcelain; echo done"}),
        )
        .await
        .unwrap();
        assert!(out.contains("done"), "{out}");
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(all(test, unix))]
pub(crate) mod argument_tests;
