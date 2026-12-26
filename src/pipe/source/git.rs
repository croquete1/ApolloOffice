//! Git runs on the operator host. No token, remote Git configuration or
//! ambient credential helper is needed on the worker.
use super::{branch_segment, changed, Head, Job, R};
use crate::sh::Rq;
use std::path::Path;

fn removed(key: &str) -> bool {
    let name = key.to_ascii_uppercase();
    crate::sh::worker_secret(&name)
        || ["GIT_", "GCM_", "CURL_", "GH_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || matches!(
            name.as_str(),
            "ALL_PROXY"
                | "HTTPS_PROXY"
                | "HTTP_PROXY"
                | "NO_PROXY"
                | "SSL_CERT_FILE"
                | "SSL_CERT_DIR"
        )
}

pub(in crate::pipe) fn request(private: bool, t: u64, env: Vec<(String, String)>) -> Rq<'static> {
    let mut request = Rq {
        t,
        env,
        private_helper: private,
        keep: private,
        ..Default::default()
    };
    if private {
        request.rm = std::env::vars_os()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .filter(|key| removed(key))
            .collect();
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        request.env.extend([
            ("GIT_CONFIG_GLOBAL".into(), null.into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_TERMINAL_PROMPT".into(), "0".into()),
            ("GIT_NO_REPLACE_OBJECTS".into(), "1".into()),
            ("GIT_NO_LAZY_FETCH".into(), "1".into()),
            ("GIT_TEMPLATE_DIR".into(), String::new()),
        ]);
    }
    request
}

fn bare_config(output: &str) -> bool {
    let Some(rows) = output.strip_suffix('\0') else {
        return false;
    };
    let mut seen = std::collections::BTreeSet::new();
    for row in rows.split('\0') {
        let Some((key, value)) = row.split_once('\n') else {
            return false;
        };
        let allowed = match key {
            "core.repositoryformatversion" => value == "0",
            "core.bare" => value == "true",
            "core.filemode" | "core.symlinks" | "core.ignorecase" | "core.precomposeunicode" => {
                matches!(value, "false" | "true")
            }
            _ => false,
        };
        if !allowed || !seen.insert(key) {
            return false;
        }
    }
    seen.contains("core.bare") && seen.contains("core.repositoryformatversion")
}

fn safe_path(file: &Path) -> bool {
    let Ok(meta) = file.symlink_metadata() else {
        return false;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !meta.is_symlink()
}

// A newly initialized, service-owned bare repository never needs a local
// URL rewrite, include, filter, helper, graft, alternate or remote.
pub(in crate::pipe) async fn validate_mirror(mirror: &Path) -> bool {
    let path = mirror.join("config");
    if !safe_path(mirror)
        || !safe_path(&path)
        || !path.metadata().is_ok_and(|m| m.is_file() && m.len() <= 4096)
        || ["objects/info/alternates","objects/info/http-alternates","info/grafts","shallow","config.worktree"]
            .iter().any(|name| !matches!(mirror.join(name).symlink_metadata(),Err(e) if e.kind()==std::io::ErrorKind::NotFound))
    {
        return false;
    }
    let Some(config) = path.to_str() else {
        return false;
    };
    let mut req = request(true, 30, vec![]);
    req.cwd = Some(mirror.to_owned());
    let out = crate::sh::run(
        &crate::sh::tool("git"),
        &[
            "config",
            "--file",
            config,
            "--no-includes",
            "--null",
            "--list",
        ]
        .map(String::from),
        req,
    )
    .await;
    out.c == 0 && out.e.is_empty() && bare_config(&out.o)
}

fn branch_ref(r: &str) -> bool {
    r.strip_prefix("refs/heads/")
        .is_some_and(|s| branch_segment(s).is_ok())
}

fn leased_push(lease: &str, spec: &str) -> bool {
    let Some((head, target)) = spec.split_once(':') else {
        return false;
    };
    let Some((destination, previous)) = lease
        .strip_prefix("--force-with-lease=")
        .and_then(|s| s.split_once(':'))
    else {
        return false;
    };
    crate::db::valid_git_sha(head)
        && branch_ref(target)
        && target == destination
        && (previous.is_empty() || crate::db::valid_git_sha(previous))
}

pub(in crate::pipe) fn remote(repo: &str, args: &[&str]) -> bool {
    let url = format!("https://github.com/{repo}.git");
    crate::sh::valid_repo(repo)
        && match args {
            ["ls-remote", "--refs", target, name] => *target == url && branch_ref(name),
            ["ls-remote", "--refs", target, base, topic] => {
                *target == url && base != topic && branch_ref(base) && branch_ref(topic)
            }
            ["push", "-q", lease, target, spec] => *target == url && leased_push(lease, spec),
            ["fetch", "-q", "--no-tags", "--no-recurse-submodules", "--no-write-fetch-head", "--", target, spec] => {
                *target == url
                    && spec
                        .strip_prefix('+')
                        .and_then(|s| s.split_once(':'))
                        .is_some_and(|(oid, reference)| {
                            crate::db::valid_git_sha(oid)
                                && reference.strip_prefix("refs/ao/in/").is_some_and(|id| {
                                    id.parse::<i64>()
                                        .is_ok_and(|n| n > 0 && n.to_string() == id)
                                })
                        })
            }
            _ => false,
        }
}

pub(in crate::pipe) fn fetch(
    j: &Job,
    url: &str,
    branch: &str,
    dst: &str,
    pinned: &Head,
) -> R<String> {
    if j.id <= 0
        || !crate::sh::valid_repo(&j.repo)
        || url != format!("https://github.com/{}.git", j.repo)
        || branch != pinned.branch
        || branch_segment(branch).is_err()
        || !crate::db::valid_git_sha(&pinned.sha)
        || (dst != "refs/ao/head" && dst != format!("refs/remotes/origin/{branch}"))
    {
        return Err(changed());
    }
    Ok(format!("+{}:refs/ao/in/{}", pinned.sha, j.id))
}

pub(in crate::pipe) fn flags(network: bool) -> Vec<String> {
    let mut args = Vec::new();
    for setting in [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "credential.helper=",
        "http.followRedirects=false",
        "http.sslVerify=true",
        "http.proxy=",
        "fetch.fsckObjects=true",
        "fetch.recurseSubmodules=false",
        "protocol.allow=never",
        if network {
            "protocol.https.allow=always"
        } else {
            "protocol.file.allow=always"
        },
    ] {
        args.extend(["-c".into(), setting.into()]);
    }
    args
}
