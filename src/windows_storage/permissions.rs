//! Read permissions once from the opened object. Keep the strict storage
//! policy separate from the policy for shared, read-only system programs.
use super::{check, invalid, local_volume, open_entry, wide, Account, Local};
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Error};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::{GENERIC_EXECUTE, GENERIC_READ},
    Security::{
        Authorization::{ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT},
        EqualSid, GetAce, GetSecurityDescriptorControl, IsValidAcl, IsValidSid, IsWellKnownSid,
        WinBuiltinAdministratorsSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, INHERITED_ACE, INHERIT_ONLY_ACE,
        NO_PROPAGATE_INHERIT_ACE, OBJECT_INHERIT_ACE, OWNER_SECURITY_INFORMATION, PSID,
        SECURITY_MAX_SID_SIZE, SE_DACL_PROTECTED,
    },
    Storage::FileSystem::{
        FILE_ADD_FILE, FILE_ADD_SUBDIRECTORY, FILE_ALL_ACCESS, FILE_GENERIC_EXECUTE,
        FILE_GENERIC_READ,
    },
    System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, ACCESS_DENIED_ACE_TYPE},
};

#[derive(PartialEq)]
enum Principal {
    Account,
    System,
    Other,
}

struct Entry {
    allowed: bool,
    flags: u32,
    rights: u32,
    principal: Principal,
}

struct Permissions {
    protected: bool,
    entries: Vec<Entry>,
}

// SAFETY: sid must point to a complete SID in a live security descriptor.
// installer, when supplied, owns a SID returned by ConvertStringSidToSidW.
unsafe fn principal(
    account: &Account,
    sid: PSID,
    installer: Option<&Local>,
) -> io::Result<Principal> {
    unsafe {
        if sid.is_null() || IsValidSid(sid) == 0 {
            return Err(invalid());
        }
        Ok(if EqualSid(account.sid(), sid) != 0 {
            Principal::Account
        } else if IsWellKnownSid(sid, WinLocalSystemSid) != 0
            || IsWellKnownSid(sid, WinBuiltinAdministratorsSid) != 0
            || installer.is_some_and(|trusted| EqualSid(sid, trusted.0) != 0)
        {
            Principal::System
        } else {
            Principal::Other
        })
    }
}

// SAFETY: acl must be a validated ACL retained by the caller through this
// read. Only ordinary allow/deny entries have the layout read below.
unsafe fn entry(
    account: &Account,
    acl: *const ACL,
    index: u32,
    installer: Option<&Local>,
) -> io::Result<Entry> {
    unsafe {
        let mut raw = null_mut();
        check(GetAce(acl, index, &mut raw))?;
        let header = &*raw.cast::<ACE_HEADER>();
        let allowed = match header.AceType as u32 {
            ACCESS_ALLOWED_ACE_TYPE => true,
            ACCESS_DENIED_ACE_TYPE => false,
            _ => return Err(invalid()),
        };
        let offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
        if (header.AceSize as usize) < offset + 8 {
            return Err(invalid());
        }
        let sid = raw.cast::<u8>().add(offset);
        // The entire SID, including all sub-authorities, must fit in this ACE.
        let bytes = 8 + 4 * usize::from(*sid.add(1));
        if bytes + offset != header.AceSize as usize || bytes > SECURITY_MAX_SID_SIZE as usize {
            return Err(invalid());
        }
        Ok(Entry {
            allowed,
            flags: header.AceFlags as u32,
            rights: (*raw.cast::<ACCESS_ALLOWED_ACE>()).Mask,
            principal: principal(account, sid.cast(), installer)?,
        })
    }
}

fn read(account: &Account, file: &File, installer: Option<&Local>) -> io::Result<Permissions> {
    let mut owner = null_mut();
    let mut acl: *mut ACL = null_mut();
    let mut raw = null_mut();
    // SAFETY: the live file handle supplies a descriptor. The returned
    // owner and DACL point into the same allocation retained below.
    unsafe {
        let code = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut acl,
            null_mut(),
            &mut raw,
        );
        if code != 0 {
            return Err(Error::from_raw_os_error(code as i32));
        }
        let descriptor = Local(raw);
        let mut control = 0;
        let mut revision = 0;
        check(GetSecurityDescriptorControl(
            descriptor.0,
            &mut control,
            &mut revision,
        ))?;
        if principal(account, owner, installer)? == Principal::Other
            || acl.is_null()
            || IsValidAcl(acl) == 0
        {
            return Err(invalid());
        }
        let entries = (0..u32::from((*acl).AceCount))
            .map(|index| entry(account, acl, index, installer))
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Permissions {
            protected: control & SE_DACL_PROTECTED != 0,
            entries,
        })
    }
}

pub(super) fn private(account: &Account, file: &File, dir: bool, root: bool) -> io::Result<()> {
    let permissions = read(account, file, None)?;
    if root && !permissions.protected {
        return Err(invalid());
    }
    let inheritance = if dir {
        OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
    } else {
        0
    };
    let mut full = false;
    for ace in permissions.entries {
        if !ace.allowed
            || ace.flags & !INHERITED_ACE != inheritance
            || ace.principal == Principal::Other
        {
            return Err(invalid());
        }
        if ace.principal == Principal::Account && ace.rights == FILE_ALL_ACCESS {
            full = true;
        }
    }
    if !full {
        return Err(invalid());
    }
    Ok(())
}

fn trusted_installer() -> io::Result<Local> {
    // Windows Modules Installer owns Program Files and some system binaries.
    // Resolve the fixed service SID locally, without an account lookup.
    const SID: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
    let text = wide(OsStr::new(SID))?;
    let mut sid = null_mut();
    // SAFETY: text is terminated. Local frees the allocation from Win32.
    check(unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) })?;
    Ok(Local(sid))
}

fn safe_for_helper(permissions: Permissions, depth: usize) -> bool {
    const FLAGS: u32 = INHERITED_ACE
        | INHERIT_ONLY_ACE
        | CONTAINER_INHERIT_ACE
        | OBJECT_INHERIT_ACE
        | NO_PROPAGATE_INHERIT_ACE;
    let mut readonly = FILE_GENERIC_READ | FILE_GENERIC_EXECUTE | GENERIC_READ | GENERIC_EXECUTE;
    if depth > 1 {
        // A volume root may allow creation of unrelated children. Deleting
        // or modifying an existing path component must still be forbidden.
        readonly |= FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY;
    }
    permissions.entries.iter().all(|ace| {
        ace.flags & !FLAGS == 0
            && (!ace.allowed
                || ace.flags & INHERIT_ONLY_ACE != 0
                || ace.principal != Principal::Other
                || ace.rights & !readonly == 0)
    })
}

pub(crate) fn protected_helper(path: &Path) -> io::Result<()> {
    local_volume(path)?;
    let account = Account::current()?;
    let installer = trusted_installer()?;
    let chain = path.ancestors().collect::<Vec<_>>();
    for (depth, entry) in chain.into_iter().enumerate().rev() {
        let file = open_entry(entry, depth > 0)?;
        if !safe_for_helper(read(&account, &file, Some(&installer))?, depth) {
            return Err(invalid());
        }
    }
    Ok(())
}
