use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use tokio::sync::{Mutex, MutexGuard};

pub(crate) mod tls;

pub(crate) fn embedded_files<E: rust_embed::RustEmbed>(directory: &str) {
    use sha2::{Digest, Sha256};
    use std::collections::BTreeSet;
    use std::fs;
    use std::path::Path;

    fn collect(root: &Path, dir: &Path, names: &mut BTreeSet<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            let path = entry.path();
            if kind.is_dir() {
                collect(root, &path, names);
            } else {
                assert!(kind.is_file(), "unexpected resource type {path:?}");
                let name = path.strip_prefix(root).unwrap().to_str().unwrap();
                assert!(names.insert(name.replace('\\', "/")));
            }
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
    let mut names = BTreeSet::new();
    collect(&root, &root, &mut names);
    assert!(!names.is_empty());
    let mut embedded = E::iter().map(|name| name.into_owned()).collect::<Vec<_>>();
    embedded.sort_unstable();
    assert_eq!(embedded, names.into_iter().collect::<Vec<_>>());

    for name in embedded {
        let expected = fs::read(root.join(&name)).unwrap();
        let file = E::get(&name).unwrap();
        assert_eq!(file.data.as_ref(), expected, "different contents in {name}");
        let digest: [u8; 32] = Sha256::digest(&expected).into();
        assert_eq!(
            file.metadata.sha256_hash(),
            digest,
            "wrong SHA-256 for {name}"
        );
        // In debug, rust-embed serves the checkout directly for live development.
        if !cfg!(debug_assertions) {
            assert_eq!(file.metadata.last_modified(), Some(0), "mtime in {name}");
            assert_eq!(file.metadata.created(), Some(0), "creation time in {name}");
        }
    }
}

pub(crate) fn protected_directory() -> (PathBuf, TempDirGuard) {
    protected_directory_under(std::env::temp_dir())
}

pub(crate) fn helper_directory() -> (PathBuf, TempDirGuard) {
    // Shared ACLs on the Windows temp directory are not suitable for
    // runnable fixtures. Create a fresh private child of the user profile.
    #[cfg(windows)]
    {
        protected_directory_under(dirs::data_local_dir().unwrap())
    }
    #[cfg(unix)]
    protected_directory()
}

fn protected_directory_under(base: PathBuf) -> (PathBuf, TempDirGuard) {
    #[cfg(unix)]
    let base = base.canonicalize().unwrap();
    let root = base.join(format!("apollo-fixture-{:032x}", rand::random::<u128>()));
    #[cfg(windows)]
    crate::windows_storage::prepare(&root, true).unwrap();
    #[cfg(unix)]
    crate::service_file::directory(&root, true).unwrap();
    let cleanup = TempDirGuard::new(root.clone());
    (root, cleanup)
}

pub(crate) struct TempDirGuard(Option<PathBuf>);

impl TempDirGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    pub(crate) fn cleanup(mut self) -> std::io::Result<()> {
        self.0.take().map_or(Ok(()), std::fs::remove_dir_all)
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

static PROVIDER_COMMAND_ENV_LOCK: Mutex<()> = Mutex::const_new(());

pub(crate) async fn lock_provider_command_env() -> MutexGuard<'static, ()> {
    PROVIDER_COMMAND_ENV_LOCK.lock().await
}

pub(crate) fn approve_fixture(db: &crate::db::Db) {
    let c = db.0.lock().unwrap();
    c.execute(
        "insert into rp(full,on_) values('o/r',1) on conflict(full) do update set on_=1",
        [],
    )
    .unwrap();
    c.execute(
        "insert into repository_bindings(full,owner_id,repository_id,approved) values('o/r',1,2,1)",
        [],
    )
    .unwrap();
}

pub(crate) fn bind_scheduler_fixtures(db: &crate::db::Db) {
    db.0.lock()
        .unwrap()
        .execute(
            "insert into repository_bindings(full,owner_id,repository_id,approved)
         select full,1,id+1,1 from rp where on_=1
         and not exists(select 1 from repository_bindings b where b.full=rp.full)",
            [],
        )
        .unwrap();
}

// Hold lock_provider_command_env throughout the fixture's lifetime.
#[cfg(unix)]
pub(crate) fn github_fixture(root: &std::path::Path) -> EnvVarGuard {
    use std::os::unix::fs::PermissionsExt;
    let path = root.join("owner-gh");
    std::fs::write(&path, r#"#!/bin/sh
set -eu
case "$*" in
    'api user') echo '{"login":"o","id":1}' ;;
    'api repos/o/r') echo '{"id":2,"full_name":"o/r","default_branch":"main","private":true,"archived":false,"disabled":false,"fork":false,"owner":{"login":"o","id":1}}' ;;
    'api repos/o/r/issues/1') echo '{"number":1,"user":{"login":"o","id":1},"html_url":"https://github.com/o/r/issues/1","repository_url":"https://api.github.com/repos/o/r"}' ;;
    *) exit 64 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    EnvVarGuard::set("APOLLO_OFFICE_GH", path.as_os_str())
}

pub(crate) struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvVarGuard {
    pub(crate) fn set(key: &'static str, value: &OsStr) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.previous {
            std::env::set_var(self.key, value);
        } else {
            std::env::remove_var(self.key);
        }
    }
}
