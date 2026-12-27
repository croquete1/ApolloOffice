//! Handle checks shared by provisioning, the vault and temporary MCP files.
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
use std::{
    fs::{File, OpenOptions},
    io::{Error, Read, Result, Write},
    path::{Path, PathBuf},
};

fn invalid() -> Error {
    Error::other("expected a private service file")
}

fn check_owner(file: &File) -> Result<()> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no arguments and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } || meta.nlink() != 1 {
            return Err(invalid());
        }
    }
    #[cfg(windows)]
    crate::windows_storage::private_file(file)?;
    Ok(())
}

fn check(file: &File) -> Result<()> {
    check_owner(file)?;
    #[cfg(unix)]
    if !matches!(file.metadata()?.mode() & 0o7777, 0o400 | 0o600) {
        return Err(invalid());
    }
    Ok(())
}

fn input(path: &Path) -> Result<File> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        if path.canonicalize()?.as_path() != path {
            return Err(invalid());
        }
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        crate::windows_storage::validate_local_path(path)?;
        opts.custom_flags(windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT);
    }
    opts.read(true).open(path)
}

pub(crate) fn private_text(path: &Path, min: u64, max: u64) -> Result<String> {
    let file = input(path)?;
    check(&file)?;
    let meta = file.metadata()?;
    if !(min..=max).contains(&meta.len()) {
        return Err(invalid());
    }
    let mut secret = String::new();
    file.take(max + 1).read_to_string(&mut secret)?;
    if secret.len() as u64 != meta.len() {
        return Err(invalid());
    }
    Ok(secret)
}

/// Git writes with the process umask inside a fresh, private spool. Enforce
/// the mode on the observed single-link handle, never on a path or a secret.
pub(crate) fn git_bundle(path: &Path, create: bool) -> Result<File> {
    directory(path.parent().ok_or_else(invalid)?, false)?;
    let file = if create {
        let mut options = OpenOptions::new();
        #[cfg(unix)]
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        options.read(true).write(true).create_new(true).open(path)?
    } else {
        let file = input(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            check_owner(&file)?;
            file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        file
    };
    check(&file)?;
    Ok(file)
}

pub(crate) fn directory(path: &Path, exclusive: bool) -> Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.recursive(false).create(path) {
        Err(e) if !exclusive && e.kind() == std::io::ErrorKind::AlreadyExists => {}
        other => other?,
    }
    check_directory(path)
}

pub(crate) fn check_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let meta = path.symlink_metadata()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        if !meta.is_dir()
            || meta.uid() != unsafe { libc::geteuid() }
            || meta.mode() & 0o7777 != 0o700
            || path.canonicalize()? != path
        {
            return Err(invalid());
        }
    }
    #[cfg(windows)]
    crate::windows_storage::directory(path)?;
    Ok(())
}

/// Remove only a file we created, including when a future is cancelled.
pub(crate) struct Temporary(Option<PathBuf>);

impl Temporary {
    pub(crate) fn write(path: &Path, value: &str) -> Result<Self> {
        let mut opts = OpenOptions::new();
        #[cfg(unix)]
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        let mut file = opts.read(true).write(true).create_new(true).open(path)?;
        let temp = Self(Some(path.to_owned()));
        check(&file)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        drop(file);
        let len = value.len() as u64;
        let read = zeroize::Zeroizing::new(private_text(path, len, len)?);
        if read.as_str() != value {
            return Err(invalid());
        }
        Ok(temp)
    }

    pub(crate) fn persist(mut self) -> Result<()> {
        #[cfg(unix)]
        File::open(
            self.0
                .as_deref()
                .and_then(Path::parent)
                .ok_or_else(invalid)?,
        )?
        .sync_all()?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            if let Err(e) = std::fs::remove_file(path) {
                if e.kind() != std::io::ErrorKind::NotFound {
                    eprintln!("temporary service file cleanup failed: {e}")
                }
            }
        }
    }
}
