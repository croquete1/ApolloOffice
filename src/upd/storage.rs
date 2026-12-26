//! Files used for staged updates and recovery must be ordinary, private
//! directory entries. Never open a predictable temporary path for truncation.
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn invalid() -> io::Error {
    io::Error::other("unsafe update file")
}

pub(super) fn installed(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    crate::windows_storage::installed(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if path.canonicalize()? != path {
            return Err(invalid());
        }
        let dir = parent(path)?.symlink_metadata()?;
        let file = open(path)?.metadata()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        let uid = unsafe { libc::geteuid() };
        if !dir.is_dir()
            || dir.uid() != uid
            || file.uid() != uid
            || dir.mode() & 0o7777 != 0o700
            || file.mode() & 0o7777 != 0o700
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn open(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(invalid());
    }
    let file = opts.read(true).open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 || meta.mode() & 0o6000 != 0 {
            return Err(invalid());
        }
    }
    #[cfg(windows)]
    crate::windows_storage::unique(&file)?;
    Ok(file)
}

pub(super) fn directory(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_dir() {
        return Err(invalid());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(super) fn available(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
        Ok(_) => open(path).map(drop),
    }
}

pub(super) fn new_file(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.write(true).create_new(true).open(path)
}

pub(super) struct Temporary(Option<PathBuf>);

impl Temporary {
    pub(super) fn create(dir: &Path) -> io::Result<(Self, File)> {
        directory(dir)?;
        let name = format!(".ao-update-{}", hex::encode(rand::random::<[u8; 16]>()));
        let path = dir.join(name);
        let file = new_file(&path)?;
        Ok((Self(Some(path)), file))
    }

    pub(super) fn path(&self) -> &Path {
        self.0.as_deref().expect("uncommitted temporary file")
    }

    pub(super) fn install(self, me: &Path, aside: &Path) -> io::Result<()> {
        #[cfg(windows)]
        {
            // A running image can be renamed, but cannot be overwritten.
            available(aside)?;
            relocate(me, aside, true)?;
            if let Err(e) = self.publish(me) {
                relocate(aside, me, false)?;
                return Err(e);
            }
            Ok(())
        }
        #[cfg(not(windows))]
        {
            let _ = aside;
            self.publish(me)
        }
    }

    pub(super) fn publish(mut self, path: &Path) -> io::Result<()> {
        available(path)?;
        relocate(self.path(), path, true)?;
        self.0 = None;
        super::sync_dir(path.parent().ok_or_else(invalid)?)
    }

    pub(super) fn discard(mut self) -> io::Result<()> {
        std::fs::remove_file(self.path())?;
        self.0 = None;
        Ok(())
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let (temp, mut file) = Temporary::create(path.parent().ok_or_else(invalid)?)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    temp.publish(path)
}

#[cfg(windows)]
pub(super) fn relocate(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut result = path.as_os_str().encode_wide().collect::<Vec<_>>();
        if result.contains(&0) {
            return Err(invalid());
        }
        result.push(0);
        Ok(result)
    }
    let from = wide(from)?;
    let to = wide(to)?;
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    // SAFETY: both owned NUL-terminated paths live until the call returns.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn relocate(from: &Path, to: &Path, replace: bool) -> io::Result<()> {
    if !replace && to.try_exists()? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

pub(super) fn parent(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(invalid)
}

pub(super) fn checked_copy(from: &Path, dir: &Path, expected: &str) -> io::Result<Temporary> {
    let mut input = open(from)?;
    let (temp, mut output) = Temporary::create(dir)?;
    let meta = input.metadata()?;
    if io::copy(&mut input, &mut output)? != meta.len() {
        return Err(invalid());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // A recovery copy never needs more than owner rx or rw.
        output.set_permissions(std::fs::Permissions::from_mode(
            if meta.permissions().mode() & 0o100 != 0 {
                0o700
            } else {
                0o600
            },
        ))?;
    }
    output.sync_all()?;
    drop(output);
    if super::recovery_hash(temp.path())? != expected {
        return Err(invalid());
    }
    Ok(temp)
}
