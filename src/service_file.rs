//! Service secrets live outside the project and job worktrees.
use std::{
    fs::OpenOptions,
    io::{Error, Read, Result},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(crate) fn private_text(path: &Path, min: u64, max: u64) -> Result<String> {
    let invalid = || Error::other("expected a private service file");
    if !path.is_absolute() || path.canonicalize()?.as_path() != path {
        return Err(invalid());
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)?;
    let meta = file.metadata()?;
    // SAFETY: geteuid has no arguments and cannot fail.
    if !meta.is_file()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.nlink() != 1
        || !matches!(meta.mode() & 0o7777, 0o400 | 0o600)
        || !(min..=max).contains(&meta.len())
    {
        return Err(invalid());
    }
    let mut secret = String::new();
    file.take(max + 1).read_to_string(&mut secret)?;
    if secret.len() as u64 != meta.len() {
        return Err(invalid());
    }
    Ok(secret)
}
