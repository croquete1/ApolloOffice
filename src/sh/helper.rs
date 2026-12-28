//! Resolve host programs before private work. Explicit settings never fall
//! back to PATH, even when empty, malformed or no longer permitted.
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
pub(crate) enum HostTool {
    Git,
    Gh,
    Docker,
    Bash,
}

impl HostTool {
    pub(crate) fn resolve(self, private: bool) -> Option<String> {
        let name = match self {
            Self::Git => "git",
            Self::Gh => "gh",
            Self::Docker => "docker",
            Self::Bash => "bash",
        };
        if !private {
            return Some(match self {
                Self::Bash => super::bash(),
                _ => super::tool(name),
            });
        }
        let setting = format!("APOLLO_OFFICE_{}", name.to_ascii_uppercase());
        let path = if let Some(value) = std::env::var_os(setting) {
            let path = PathBuf::from(value);
            if !protected_executable(&path) {
                return None;
            }
            path
        } else {
            self.discover(name)?
        };
        path.into_os_string().into_string().ok()
    }

    fn discover(self, name: &str) -> Option<PathBuf> {
        #[cfg(windows)]
        if matches!(self, Self::Bash) {
            // The Windows system bash.exe launches WSL, not Git Bash.
            let git = Self::Git.resolve(true).map(PathBuf::from);
            return git_bash(git.as_deref(), protected_executable);
        }
        let paths = std::env::var_os("PATH")?;
        let binary = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        std::env::split_paths(&paths)
            .map(|dir| dir.join(&binary))
            .find(|path| protected_executable(path))
    }
}

#[cfg(windows)]
pub(super) fn git_bash(git: Option<&Path>, acceptable: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    git.into_iter()
        .flat_map(|path| path.ancestors().skip(2).take(2))
        .map(|root| root.join("bin").join("bash.exe"))
        .chain([
            PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"),
            PathBuf::from(r"C:\Program Files (x86)\Git\bin\bash.exe"),
        ])
        .find(|path| acceptable(path))
}

/// Validate private helper paths without following aliases, accepting
/// file associations or launching batch scripts through cmd.exe.
pub(crate) fn protected_executable(path: &Path) -> bool {
    if !path.is_absolute() {
        return false;
    }
    #[cfg(windows)]
    {
        path.extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
            && crate::windows_storage::protected_helper(path).is_ok()
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = path.symlink_metadata() else {
            return false;
        };
        // SAFETY: geteuid has no arguments.
        let uid = unsafe { libc::geteuid() };
        let owned = |m: &std::fs::Metadata| m.uid() == uid || m.uid() == 0;
        meta.is_file()
            && path.canonicalize().is_ok_and(|p| p == path)
            && owned(&meta)
            && meta.mode() & 0o6022 == 0
            && meta.mode() & 0o111 != 0
            && path.ancestors().skip(1).enumerate().all(|(depth, dir)| {
                dir.symlink_metadata().is_ok_and(|m| {
                    // A sticky ancestor such as /tmp protects an existing
                    // owned child. Never search a shared bin directory.
                    m.is_dir()
                        && owned(&m)
                        && (m.mode() & 0o022 == 0 || (depth > 0 && m.mode() & 0o1000 != 0))
                })
            })
    }
}
