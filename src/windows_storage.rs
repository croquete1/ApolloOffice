//! Windows service storage. Establish the DACL at creation, then check the
//! object that was actually opened. Never infer the account from environment
//! variables or silently change an existing directory's permissions.
use std::ffi::{c_void, OsStr};
use std::fs::{File, OpenOptions};
use std::io::{self, Error, ErrorKind};
use std::os::windows::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::path::{Component, Path, Prefix};
use std::ptr::{addr_of_mut, null_mut};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SDDL_REVISION_1,
        },
        GetTokenInformation, IsValidSid, TokenUser, PSID, SECURITY_ATTRIBUTES,
        SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    },
    Storage::FileSystem::{
        CreateDirectoryW, GetDriveTypeW, GetFileInformationByHandle, GetVolumeInformationW,
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, READ_CONTROL,
    },
    System::{
        SystemServices::FILE_PERSISTENT_ACLS,
        Threading::{GetCurrentProcess, OpenProcessToken},
        WindowsProgramming::DRIVE_FIXED,
    },
};

mod permissions;
pub(crate) use permissions::protected_helper;

fn invalid() -> Error {
    Error::new(
        ErrorKind::PermissionDenied,
        "unsafe service storage, use init-storage on a new local directory",
    )
}

fn wide(value: &OsStr) -> io::Result<Vec<u16>> {
    let path: Vec<_> = value.encode_wide().collect();
    if path.contains(&0) {
        return Err(invalid());
    }
    Ok(path.into_iter().chain([0]).collect())
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

struct Local(*mut c_void);
impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: constructed once per allocation returned by the Win32
        // conversion and security APIs with the LocalFree contract.
        unsafe {
            LocalFree(self.0);
        }
    }
}

fn process_token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: OpenProcessToken returns an owned handle on success.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        Ok(OwnedHandle::from_raw_handle(token))
    }
}

pub(crate) fn elevated() -> io::Result<bool> {
    use windows_sys::Win32::Security::{TokenElevation, TOKEN_ELEVATION};
    let token = process_token()?;
    let mut value = TOKEN_ELEVATION::default();
    let mut returned = 0;
    let length = size_of::<TOKEN_ELEVATION>() as u32;
    // SAFETY: the live token grants query access and the exact structure is writable.
    unsafe {
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            addr_of_mut!(value).cast(),
            length,
            &mut returned,
        ))?;
    }
    if returned != length {
        return Err(invalid());
    }
    Ok(value.TokenIsElevated != 0)
}

// TOKEN_USER contains a pointer into this allocation, which must not move.
#[repr(C)]
struct Account {
    user: TOKEN_USER,
    storage: [u8; SECURITY_MAX_SID_SIZE as usize],
}

impl Account {
    fn current() -> io::Result<Box<Self>> {
        let token = process_token()?;
        let mut buf = Box::new(Self {
            user: TOKEN_USER::default(),
            storage: [0; SECURITY_MAX_SID_SIZE as usize],
        });
        let mut bytes = 0;
        // SAFETY: the aligned buffer covers TOKEN_USER followed by a maximum SID.
        unsafe {
            check(GetTokenInformation(
                token.as_raw_handle(),
                TokenUser,
                addr_of_mut!(*buf).cast(),
                size_of::<Self>() as u32,
                &mut bytes,
            ))?;
            if buf.sid().is_null() || IsValidSid(buf.sid()) == 0 {
                return Err(invalid());
            }
        }
        Ok(buf)
    }

    fn sid(&self) -> PSID {
        self.user.User.Sid
    }

    fn create(&self, path: &Path) -> io::Result<()> {
        let path = wide(path.as_os_str())?;
        let mut text = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: self retains the token buffer. The API returns a terminated
        // SID string; both allocated buffers live through CreateDirectoryW.
        unsafe {
            check(ConvertSidToStringSidW(self.sid(), &mut text))?;
            let _text = Local(text.cast());
            let mut size = 0;
            while *text.add(size) != 0 {
                size += 1
            }
            let sid = String::from_utf16(std::slice::from_raw_parts(text, size))
                .map_err(|_| invalid())?;
            let sddl = format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})");
            let policy = wide(OsStr::new(&sddl))?;
            check(ConvertStringSecurityDescriptorToSecurityDescriptorW(
                policy.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            ))?;
            let security = Local(descriptor);
            let attributes = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: security.0,
                bInheritHandle: 0,
            };
            check(CreateDirectoryW(path.as_ptr(), &attributes))
        }
    }

    fn verify(&self, file: &File, dir: bool, root: bool) -> io::Result<()> {
        permissions::private(self, file, dir, root)
    }
}

pub(crate) fn unique(file: &File) -> io::Result<()> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the File owns the live handle and info is writable throughout.
    check(unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) })?;
    if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn private_file(file: &File) -> io::Result<()> {
    unique(file)?;
    Account::current()?.verify(file, false, false)
}

fn open_entry(path: &Path, dir: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .access_mode(READ_CONTROL | FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let meta = file.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !(if dir { meta.is_dir() } else { meta.is_file() })
    {
        return Err(invalid());
    }
    Ok(file)
}

fn inspect(account: &Account, path: &Path, dir: bool, root: bool) -> io::Result<()> {
    let file = open_entry(path, dir)?;
    if !dir {
        unique(&file)?
    }
    account.verify(&file, dir, root)
}

pub(crate) fn directory(path: &Path) -> io::Result<()> {
    inspect(Account::current()?.as_ref(), path, true, false)
}

pub(crate) fn installed(path: &Path) -> io::Result<()> {
    validate_local_path(path)?;
    let account = Account::current()?;
    inspect(&account, path.parent().ok_or_else(invalid)?, true, true)?;
    inspect(&account, path, false, false)
}

fn local_volume(path: &Path) -> io::Result<()> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(invalid());
    };
    if !matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        || !matches!(parts.next(), Some(Component::RootDir))
        || path.file_name().is_none()
    {
        return Err(invalid());
    }
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(invalid());
        };
        let name = name.to_str().ok_or_else(invalid)?;
        if name.contains(':') || name.ends_with(['.', ' ']) {
            return Err(invalid());
        }
    }
    let root = path.ancestors().last().ok_or_else(invalid)?;
    let drive = wide(root.as_os_str())?;
    let mut flags = 0;
    // SAFETY: drive is NUL terminated, unused outputs are null.
    unsafe {
        if GetDriveTypeW(drive.as_ptr()) != DRIVE_FIXED {
            return Err(invalid());
        }
        check(GetVolumeInformationW(
            drive.as_ptr(),
            null_mut(),
            0,
            null_mut(),
            null_mut(),
            &mut flags,
            null_mut(),
            0,
        ))?;
    }
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn validate_local_path(path: &Path) -> io::Result<()> {
    local_volume(path)?;
    for parent in path.ancestors().skip(1) {
        let meta = parent.symlink_metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn prepare(path: &Path, create_only: bool) -> io::Result<()> {
    local_volume(path)?;
    let account = Account::current()?;
    let mut parents = path.ancestors().skip(1).collect::<Vec<_>>();
    parents.reverse();
    for parent in parents {
        match parent.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => account.create(parent)?,
            Err(e) => return Err(e),
            Ok(meta)
                if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 =>
            {
                return Err(invalid())
            }
            Ok(_) => {}
        }
    }
    match account.create(path) {
        Err(e) if !create_only && e.kind() == ErrorKind::AlreadyExists => {}
        other => other?,
    }
    inspect(&account, path, true, true)?;
    if create_only {
        if path.read_dir()?.next().is_some() {
            return Err(invalid());
        }
        return Ok(());
    }
    for name in [
        "office.lock",
        "office-update.lock",
        "office.db",
        "office.db-wal",
        "office.db-shm",
        "office.db-journal",
        "installed-release.json",
        "next-release.json",
        "update-pending.json",
        "update-rejected.json",
        "vault.key",
        "run",
    ] {
        match inspect(&account, &path.join(name), name == "run", false) {
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            other => other?,
        }
    }
    Ok(())
}
