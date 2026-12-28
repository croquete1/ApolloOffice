//! Resolve private PR templates from the approved immutable base already in
//! the service mirror. Never follow a symlink, a moving branch or a URL.
use super::{lg, source, Ax, Job, R, X};
use crate::db::valid_git_sha;
use std::collections::BTreeMap;

const PATHS: [&str; 5] = [
    ".github/pull_request_template.md",
    ".github/PULL_REQUEST_TEMPLATE.md",
    "pull_request_template.md",
    "PULL_REQUEST_TEMPLATE.md",
    "docs/pull_request_template.md",
];
const MAX: usize = 8000;

fn invalid() -> X {
    X::Defer("Approved PR template unavailable, invalid or oversized".into())
}

fn blobs(raw: &str) -> R<BTreeMap<&str, &str>> {
    let mut found = BTreeMap::new();
    if !raw.is_empty() && !raw.ends_with('\0') {
        return Err(invalid());
    }
    for entry in raw.split_terminator('\0') {
        let (metadata, path) = entry.split_once('\t').ok_or_else(invalid)?;
        let oid = metadata
            .strip_prefix("100644 blob ")
            .or_else(|| metadata.strip_prefix("100755 blob "))
            .ok_or_else(invalid)?;
        if !PATHS.contains(&path) || !valid_git_sha(oid) || found.insert(path, oid).is_some() {
            return Err(invalid());
        }
    }
    Ok(found)
}

async fn read(a: &Ax, repo: &str, args: &[&str]) -> R<String> {
    let out = lg(a, repo, args, false, 60).await;
    if out.c != 0 || !out.e.is_empty() {
        return Err(invalid());
    }
    Ok(out.o)
}

pub(super) async fn at(a: &Ax, repo: &str, base: &str) -> R<Option<String>> {
    if !valid_git_sha(base) || a.coordinator.is_none() {
        return Err(invalid());
    }
    let mut args = vec![
        "--literal-pathspecs",
        "ls-tree",
        "--full-tree",
        "-z",
        base,
        "--",
    ];
    args.extend(PATHS);
    let output = read(a, repo, &args).await?;
    let found = blobs(&output)?;
    for path in PATHS {
        let Some(&oid) = found.get(path) else {
            continue;
        };
        let size = read(a, repo, &["cat-file", "-s", oid]).await?;
        let n = size.trim_end().parse::<usize>().map_err(|_| invalid())?;
        if n > MAX || size != format!("{n}\n") {
            return Err(invalid());
        }
        let content = read(a, repo, &["cat-file", "blob", oid]).await?;
        if content.len() != n || content.contains(['\0', char::REPLACEMENT_CHARACTER]) {
            return Err(invalid());
        }
        if !content.trim().is_empty() {
            return Ok(Some(content));
        }
    }
    Ok(None)
}

pub(super) async fn get(a: &Ax, j: &Job) -> R<Option<String>> {
    if let Some(snapshot) = source::resumed(a, j).await? {
        source::check(&j.s("base"), Some(&snapshot.base))?;
        let result = at(a, &j.repo, &snapshot.base.sha).await?;
        if source::resumed(a, j).await?.as_ref() != Some(&snapshot) {
            return Err(invalid());
        }
        return Ok(result);
    }
    if a.coordinator.is_some() {
        return Err(invalid());
    }
    for path in PATHS {
        if let Some(text) = crate::gh::file(&j.repo, path).await {
            if !text.trim().is_empty() {
                return Ok(Some(text));
            }
        }
    }
    Ok(None)
}

#[test]
fn template_inventory_distinguishes_absence_from_an_ambiguous_entry() {
    let oid = "a".repeat(40);
    let entry = format!("100644 blob {oid}\t{}\0", PATHS[0]);
    assert!(blobs("").unwrap().is_empty());
    assert_eq!(blobs(&entry).unwrap()[PATHS[0]], oid);
    for invalid in [
        entry.repeat(2),
        entry.replace("100644", "120000"),
        entry.replace("blob", "tree"),
        entry.replace(PATHS[0], "other"),
        entry.replace(&oid, "missing"),
        entry.trim_end_matches('\0').to_owned(),
        format!("{entry}\0"),
    ] {
        assert!(blobs(&invalid).is_err());
    }
}
