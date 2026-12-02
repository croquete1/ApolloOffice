use std::ffi::{OsStr, OsString};
use std::sync::{Mutex, MutexGuard};

static PROVIDER_COMMAND_ENV_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn lock_provider_command_env() -> MutexGuard<'static, ()> {
    PROVIDER_COMMAND_ENV_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
