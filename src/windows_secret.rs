//! Windows credentials belong to the service account on one machine.
//! Verify the target, user, type and persistence reported by the OS.
use std::io::{self, Error};
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    },
};
use zeroize::{Zeroize, Zeroizing};

type Secret = Zeroizing<String>;
const LIMIT: usize = CRED_MAX_CREDENTIAL_BLOB_SIZE as usize / 2;

#[derive(Clone, Copy, clap::ValueEnum)]
pub(crate) enum Purpose {
    Coordination,
    VpnKey,
    Vault,
}

fn invalid() -> Error {
    Error::other("credential unavailable or not private to this computer")
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub(crate) struct Entry {
    target: Vec<u16>,
    user: Vec<u16>,
}

struct Owned(*mut CREDENTIALW);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: this is the unique owner of the single allocation returned
        // by a successful CredReadW, including the credential's blob.
        unsafe {
            let item = &*self.0;
            if !item.CredentialBlob.is_null()
                && item.CredentialBlobSize <= CRED_MAX_CREDENTIAL_BLOB_SIZE
            {
                std::slice::from_raw_parts_mut(
                    item.CredentialBlob,
                    item.CredentialBlobSize as usize,
                )
                .zeroize();
            }
            CredFree(self.0.cast());
        }
    }
}

// SAFETY: raw must be null or a terminated Win32 string in a live allocation.
unsafe fn matches(raw: *const u16, expected: &[u16]) -> bool {
    !raw.is_null()
        && expected
            .iter()
            .enumerate()
            .all(|(i, ch)| unsafe { *raw.add(i) == *ch })
}

impl Entry {
    pub(crate) fn new(kind: Purpose, instance: &str) -> io::Result<Self> {
        if !crate::coordination::identifier(instance, 32) {
            return Err(invalid());
        }
        let domain = match kind {
            Purpose::Coordination => "coordination",
            Purpose::VpnKey => "vpn-key",
            Purpose::Vault => "vault",
        };
        Ok(Self {
            target: wide(&format!("ApolloOffice/{domain}/{instance}")),
            user: wide(instance),
        })
    }

    pub(crate) fn legacy(user: &str) -> io::Result<Self> {
        if !crate::coordination::identifier(user, 16) {
            return Err(invalid());
        }
        Ok(Self {
            target: wide(&format!("{user}.ApolloOffice")),
            user: wide(user),
        })
    }

    pub(crate) fn read(&self) -> io::Result<Option<Secret>> {
        let mut ptr = null_mut();
        // SAFETY: target has a trailing NUL. The system writes one pointer.
        if unsafe { CredReadW(self.target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) } == 0 {
            let error = Error::last_os_error();
            return if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                Ok(None)
            } else {
                Err(invalid())
            };
        }
        if ptr.is_null() {
            return Err(invalid());
        }
        let owned = Owned(ptr);
        // SAFETY: the returned credential, terminated strings and bounded
        // byte blob are valid while owned is live. No alignment is assumed.
        unsafe { self.decode(&*owned.0).map(Some) }
    }

    // SAFETY: the pointers in item must reference the length indicated in
    // the Win32 descriptor, with NUL-terminated target and username fields.
    unsafe fn decode(&self, item: &CREDENTIALW) -> io::Result<Secret> {
        let len = item.CredentialBlobSize;
        if item.Type != CRED_TYPE_GENERIC
            || item.Persist != CRED_PERSIST_LOCAL_MACHINE
            || item.Flags != 0
            || !(2..=CRED_MAX_CREDENTIAL_BLOB_SIZE).contains(&len)
            || !len.is_multiple_of(2)
            || item.CredentialBlob.is_null()
            || !unsafe { matches(item.TargetName, &self.target) }
            || !unsafe { matches(item.UserName, &self.user) }
        {
            return Err(invalid());
        }
        let bytes = unsafe { std::slice::from_raw_parts(item.CredentialBlob, len as usize) };
        let mut secret = Secret::new(String::with_capacity(bytes.len() / 2));
        for part in bytes.as_chunks::<2>().0 {
            if part[1] != 0 || !part[0].is_ascii_graphic() {
                return Err(invalid());
            }
            secret.push(char::from(part[0]));
        }
        Ok(secret)
    }

    pub(crate) fn create(&self, value: &str) -> io::Result<()> {
        if !(1..=LIMIT).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(invalid());
        }
        let mut blob = Zeroizing::new(value.encode_utf16().collect::<Vec<_>>());
        let item = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            TargetName: self.target.as_ptr().cast_mut(),
            UserName: self.user.as_ptr().cast_mut(),
            CredentialBlobSize: (blob.len() * 2) as u32,
            CredentialBlob: blob.as_mut_ptr().cast(),
            ..Default::default()
        };
        // The data-directory lock serializes service writes. CredWriteW
        // provides no CAS against an external writer under the same account.
        if self.read()?.is_some() {
            return Err(Error::other("credential already exists"));
        }
        // SAFETY: strings and blob remain live for the complete synchronous
        // call. All members of the input credential are read-only to Win32.
        if unsafe { CredWriteW(&item, 0) } == 0
            || !self.read()?.is_some_and(|s| s.as_str() == value)
        {
            return Err(invalid());
        }
        Ok(())
    }
}

fn read_value(pipe: bool) -> io::Result<Secret> {
    use std::io::Read;
    use windows_sys::Win32::{
        Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE},
        System::Console::{
            GetConsoleMode, GetStdHandle, ReadConsoleW, SetConsoleMode, ENABLE_ECHO_INPUT,
            ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, STD_INPUT_HANDLE,
        },
    };
    let mut value = Secret::new(String::with_capacity(LIMIT + 3));
    // SAFETY: the inherited standard handle is borrowed, never closed.
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if pipe {
        // SAFETY: a failed type query also rejects the input.
        if unsafe { GetFileType(input) } != FILE_TYPE_PIPE {
            return Err(invalid());
        }
        let mut bytes = Zeroizing::new(Vec::with_capacity(LIMIT + 3));
        io::stdin()
            .lock()
            .take((LIMIT + 3) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| invalid())?;
        value.push_str(std::str::from_utf8(&bytes).map_err(|_| invalid())?);
    } else {
        let mut buf = Zeroizing::new([0u16; LIMIT + 3]);
        let mut old = 0;
        let mut len = 0;
        eprintln!("Enter the credential for this service account. Input will be hidden.");
        // SAFETY: the input buffer covers the declared count in UTF-16 code
        // units. Restore console state even on a failed or incomplete read.
        unsafe {
            if GetConsoleMode(input, &mut old) == 0
                || SetConsoleMode(
                    input,
                    (old | ENABLE_LINE_INPUT) & !(ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT),
                ) == 0
            {
                return Err(invalid());
            }
            let ok = ReadConsoleW(
                input,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                &mut len,
                std::ptr::null(),
            );
            if SetConsoleMode(input, old) == 0 || ok == 0 {
                return Err(invalid());
            }
        }
        let line = buf
            .get(..len as usize)
            .filter(|s| s.ends_with(&[13, 10]))
            .ok_or_else(invalid)?;
        for unit in line {
            if *unit > 127 {
                return Err(invalid());
            }
            value.push(char::from(*unit as u8))
        }
    }
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    if !(1..=LIMIT).contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(invalid());
    }
    Ok(value)
}

pub(crate) fn provision(kind: Purpose, id: &str, pipe: bool, db: &crate::db::Db) -> io::Result<()> {
    let entry = Entry::new(kind, id)?;
    if entry.read()?.is_some() {
        return Err(Error::other("credential already exists"));
    }
    let secret = read_value(pipe)?;
    let valid = match kind {
        Purpose::Coordination => crate::coordination::valid_credential(&secret),
        Purpose::VpnKey => crate::vpn::valid_secret(&secret),
        Purpose::Vault => crate::vault::valid_secret(db, id, &secret),
    };
    if !valid {
        return Err(invalid());
    }
    entry.create(&secret)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_ENTERPRISE, CRED_PERSIST_SESSION,
    };

    #[test]
    fn only_a_matching_local_generic_credential_is_accepted() {
        let id = "f".repeat(32);
        let mut entry = Entry::new(Purpose::Coordination, &id).unwrap();
        let other = Entry::new(Purpose::VpnKey, &id).unwrap();
        let mut data = "fixture".encode_utf16().collect::<Vec<_>>();
        let mut item = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: entry.target.as_mut_ptr(),
            UserName: entry.user.as_mut_ptr(),
            CredentialBlobSize: (data.len() * 2) as u32,
            CredentialBlob: data.as_mut_ptr().cast(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        // SAFETY: the two strings and blob remain live, and no length
        // change can increase the validated size of the original blob.
        unsafe {
            assert_eq!(entry.decode(&item).unwrap().as_str(), "fixture");
            assert!(other.decode(&item).is_err());
            for persist in [CRED_PERSIST_ENTERPRISE, CRED_PERSIST_SESSION] {
                item.Persist = persist;
                assert!(entry.decode(&item).is_err());
            }
            item.Persist = CRED_PERSIST_LOCAL_MACHINE;
            item.UserName = other.target.as_ptr().cast_mut();
            assert!(entry.decode(&item).is_err());
            item.UserName = entry.user.as_mut_ptr();
            item.CredentialBlobSize -= 1;
            assert!(entry.decode(&item).is_err());
            item.CredentialBlobSize += 1;
            data[0] = 0;
            assert!(entry.decode(&item).is_err());
            data[0] = 1 << 8;
            assert!(entry.decode(&item).is_err());
            data[0] = b'f'.into();
            assert_eq!(entry.decode(&item).unwrap().as_str(), "fixture");
        }
        assert!(Entry::new(Purpose::Vault, &"0".repeat(32)).is_err());
    }

    #[test]
    fn provisioning_does_not_claim_an_installation_or_adopt_orphaned_receipts() {
        use crate::coordination::check_provisioning;
        let db = crate::db::Db::mem();
        let id = "a".repeat(32);
        assert!(check_provisioning(&db, &id).is_ok());
        assert_eq!(db.n("select count(*) from private_installation", vec![]), 0);
        db.run(
            "insert into coordination_state(task,receipt) values(?,?)",
            crate::pa!["b".repeat(64), "{}".to_string()],
        );
        assert!(check_provisioning(&db, &id).is_err());
        db.run(
            "insert into private_installation(slot,instance) values(1,?)",
            crate::pa![id.clone()],
        );
        assert!(check_provisioning(&db, &"c".repeat(32)).is_err());
        assert!(check_provisioning(&db, &id).is_ok());
    }
}
