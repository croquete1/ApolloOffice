//! Read only Git objects referenced by the approved commit. All API paths
//! come from checked object IDs, never from a returned URL or a file name.
use crate::github_http::{Api, Error, Result};
use crate::origin::oid;
use base64::Engine;
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;

const MAX_TREE_ENTRIES: usize = 4096;
const MAX_FILE: usize = 1024 * 1024;
const MAX_TEXT: usize = 2 * MAX_FILE;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Tree,
    File(usize),
    Link,
}

#[derive(Clone)]
struct Entry {
    sha: String,
    kind: Kind,
}

type Directory = BTreeMap<String, Entry>;

fn object_url(full: &str, collection: &str, sha: &str) -> String {
    format!("https://api.github.com/repos/{full}/git/{collection}/{sha}")
}

fn check_object(row: &Value, full: &str, collection: &str, sha: &str) -> Result<()> {
    if oid(&row["sha"])? != sha || row["url"] != object_url(full, collection, sha) {
        return Err(Error::Invalid);
    }
    Ok(())
}

// The Git object name is an interoperability check, not an authorization
// signature. Authority comes from the authenticated GitHub origin and grant.
fn matches_object(kind: &str, bytes: &[u8], sha: &str) -> bool {
    let digest = Sha1::new()
        .chain_update(format!("{kind} {}\0", bytes.len()))
        .chain_update(bytes);
    hex::encode(digest.finalize()) == sha
}

fn directory(full: &str, sha: &str, row: Value) -> Result<Directory> {
    check_object(&row, full, "trees", sha)?;
    let rows = row["tree"].as_array().ok_or(Error::Invalid)?;
    if row["truncated"] != false || rows.len() > MAX_TREE_ENTRIES {
        return Err(Error::Invalid);
    }
    let mut entries = Directory::new();
    let mut encoded = Vec::new();
    let mut previous: Option<String> = None;
    for item in rows {
        let name = item["path"]
            .as_str()
            .filter(|s| {
                !s.is_empty()
                    && s.len() <= 255
                    && !matches!(*s, "." | "..")
                    && !s.contains(['/', '\\', '\0'])
            })
            .ok_or(Error::Invalid)?;
        let id = oid(&item["sha"])?;
        let mode = item["mode"].as_str().ok_or(Error::Invalid)?;
        let kind = match (mode, item["type"].as_str()) {
            ("040000", Some("tree")) => {
                check_object(item, full, "trees", id)?;
                Kind::Tree
            }
            ("100644" | "100755" | "120000", Some("blob")) => {
                check_object(item, full, "blobs", id)?;
                let size = item["size"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(Error::Invalid)?;
                if mode == "120000" {
                    Kind::Link
                } else {
                    Kind::File(size)
                }
            }
            ("160000", Some("commit")) => Kind::Link,
            _ => return Err(Error::Invalid),
        };
        // Git sorts a directory as "name/" and serializes its mode as 40000.
        let key = if kind == Kind::Tree {
            format!("{name}/")
        } else {
            name.to_string()
        };
        if previous.as_ref().is_some_and(|last| last >= &key)
            || entries
                .insert(
                    name.into(),
                    Entry {
                        sha: id.into(),
                        kind,
                    },
                )
                .is_some()
        {
            return Err(Error::Invalid);
        }
        previous = Some(key);
        encoded.extend_from_slice(mode.trim_start_matches('0').as_bytes());
        encoded.push(b' ');
        encoded.extend_from_slice(name.as_bytes());
        encoded.push(0);
        encoded.extend_from_slice(&hex::decode(id).map_err(|_| Error::Invalid)?);
    }
    if !matches_object("tree", &encoded, sha) {
        return Err(Error::Invalid);
    }
    Ok(entries)
}

fn decode(full: &str, sha: &str, size: usize, row: Value) -> Result<String> {
    check_object(&row, full, "blobs", sha)?;
    if row["encoding"] != "base64" || row["size"].as_u64() != Some(size as u64) {
        return Err(Error::Invalid);
    }
    let content = row["content"].as_str().ok_or(Error::Invalid)?;
    let length = size.div_ceil(3) * 4;
    if content.len() > length + 2 * length.div_ceil(60) {
        return Err(Error::Invalid);
    }
    let raw = content.replace(['\n', '\r'], "");
    if raw.len() != length {
        return Err(Error::Invalid);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| Error::Invalid)?;
    if bytes.len() != size || bytes.contains(&0) || !matches_object("blob", &bytes, sha) {
        return Err(Error::Invalid);
    }
    String::from_utf8(bytes).map_err(|_| Error::Invalid)
}

pub(super) struct Project<'a, A> {
    api: &'a mut A,
    full: &'a str,
    directories: BTreeMap<String, Directory>,
    remaining: usize,
}

impl<'a, A: Api + Send> Project<'a, A> {
    pub(super) async fn open(api: &'a mut A, full: &'a str, commit: &str) -> Result<Self> {
        let row = api
            .get(&format!("repos/{full}/git/commits/{commit}"))
            .await?;
        check_object(&row, full, "commits", commit)?;
        let sha = oid(&row["tree"]["sha"])?;
        check_object(&row["tree"], full, "trees", sha)?;
        let root = api.get(&format!("repos/{full}/git/trees/{sha}")).await?;
        Ok(Self {
            api,
            full,
            directories: BTreeMap::from([(String::new(), directory(full, sha, root)?)]),
            remaining: MAX_TEXT,
        })
    }

    async fn lookup(&mut self, path: &str) -> Result<Option<&Directory>> {
        let mut prefix = String::new();
        for part in path.split('/').filter(|s| !s.is_empty()) {
            let parent = self.directories.get(&prefix).ok_or(Error::Invalid)?;
            let Some(entry) = parent.get(part) else {
                return Ok(None);
            };
            if entry.kind != Kind::Tree {
                return Err(Error::Invalid);
            }
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(part);
            if !self.directories.contains_key(&prefix) {
                let sha = entry.sha.clone();
                let row = self
                    .api
                    .get(&format!("repos/{}/git/trees/{sha}", self.full))
                    .await?;
                self.directories
                    .insert(prefix.clone(), directory(self.full, &sha, row)?);
            }
        }
        Ok(self.directories.get(path))
    }
}

impl<A: Api + Send> crate::gh::Project for Project<'_, A> {
    const REQUIRE_COMPLETE: bool = true;

    async fn names(&mut self, path: &str) -> Result<Vec<String>> {
        let Some(entries) = self.lookup(path).await? else {
            return Ok(Vec::new());
        };
        let mut files = Vec::new();
        for (name, entry) in entries {
            let directory =
                path.is_empty() && matches!(name.as_str(), "xtask" | ".cargo" | "tool" | ".github");
            let file = match path {
                "" => matches!(
                    name.as_str(),
                    "Cargo.toml"
                        | "package.json"
                        | "pnpm-lock.yaml"
                        | "yarn.lock"
                        | "package-lock.json"
                        | "go.mod"
                        | "pyproject.toml"
                        | "pytest.ini"
                        | "setup.py"
                        | "setup.cfg"
                        | "tox.ini"
                        | "requirements-dev.txt"
                        | "requirements.txt"
                        | "Makefile"
                        | ".python-version"
                ),
                "tool" => name == "requirements-test.txt",
                ".github/workflows" => name.ends_with(".yml") || name.ends_with(".yaml"),
                _ => return Err(Error::Invalid),
            };
            if directory || file {
                if directory && entry.kind != Kind::Tree
                    || file && !matches!(entry.kind, Kind::File(_))
                {
                    return Err(Error::Invalid);
                }
                files.push(name.clone());
            }
        }
        Ok(files)
    }

    async fn text(&mut self, path: &str) -> Result<Option<String>> {
        let (dir, name) = path.rsplit_once('/').unwrap_or(("", path));
        let Some(entry) = self
            .lookup(dir)
            .await?
            .and_then(|entries| entries.get(name))
            .cloned()
        else {
            return Ok(None);
        };
        let Kind::File(size) = entry.kind else {
            return Err(Error::Invalid);
        };
        if size > MAX_FILE {
            return Err(Error::Invalid);
        }
        self.remaining = self.remaining.checked_sub(size).ok_or(Error::Invalid)?;
        let row = self
            .api
            .get(&format!("repos/{}/git/blobs/{}", self.full, entry.sha))
            .await?;
        let text = decode(self.full, &entry.sha, size, row)?;
        if path == "package.json"
            && !crate::codex_usage::unique_json(&text).is_ok_and(|v| v.is_object())
        {
            return Err(Error::Invalid);
        }
        Ok(Some(text))
    }
}
