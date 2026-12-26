#[cfg(unix)]
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
#[cfg(unix)]
use tokio::sync::{Mutex, MutexGuard};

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

#[cfg(unix)]
static PROVIDER_COMMAND_ENV_LOCK: Mutex<()> = Mutex::const_new(());

#[cfg(unix)]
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

#[cfg(unix)]
pub(crate) struct EnvVarGuard {
    key: &'static str,
    previous: Option<OsString>,
}

#[cfg(unix)]
impl EnvVarGuard {
    pub(crate) fn set(key: &'static str, value: &OsStr) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

#[cfg(unix)]
impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        if let Some(value) = &self.previous {
            std::env::set_var(self.key, value);
        } else {
            std::env::remove_var(self.key);
        }
    }
}
