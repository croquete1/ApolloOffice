//! Validate the loadable image as data. Preparing or checking a distribution
//! must never run an executable supplied by that distribution.
use super::distribution::{self, LINUX, WINDOWS};
use object::{Architecture, BinaryFormat, FileFlags, Object, ObjectKind, ObjectSegment};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const PREFIX: &[u8; 32] = b"\0ApolloOffice.Private.Release.1\0";
const SUFFIX: &[u8; 16] = b"AO.Release.End.1";
const LENGTH: usize = 144;
pub(super) const COMMIT: &str = match option_env!("APOLLO_OFFICE_BUILD_COMMIT") {
    Some(value) => value,
    None => "",
};

const fn stamp(name: &str, version: &str, commit: &str) -> [u8; LENGTH] {
    let mut result = [0u8; LENGTH];
    if name.len() > 32 || version.len() > 24 || commit.len() != 40 {
        return result;
    }
    let parts: [(&[u8], usize); 5] = [
        (PREFIX, 0),
        (name.as_bytes(), 32),
        (version.as_bytes(), 64),
        (commit.as_bytes(), 88),
        (SUFFIX, 128),
    ];
    let mut i = 0;
    while i < parts.len() {
        let (part, offset) = parts[i];
        let mut j = 0;
        while j < part.len() {
            result[offset + j] = part[j];
            j += 1;
        }
        i += 1;
    }
    result
}

#[used]
static BUILD_STAMP: [u8; LENGTH] = stamp(super::asset(), crate::app::V, COMMIT);

fn stamp_position(bytes: &[u8], expected: &[u8; LENGTH]) -> Result<u64, String> {
    let mut position = None;
    for offset in memchr::memmem::find_iter(bytes, PREFIX) {
        if let Some(record) = bytes[offset..]
            .get(..LENGTH)
            .filter(|s| s.ends_with(SUFFIX))
        {
            if record != expected || position.replace(offset as u64).is_some() {
                return Err("mismatched or duplicate release identity".into());
            }
        }
    }
    position.ok_or_else(|| "missing release identity".into())
}

pub(super) fn validate(
    bytes: &[u8],
    name: &str,
    version: &str,
    commit: &str,
) -> Result<(), String> {
    distribution::validate_identity(version, commit)?;
    let (format, arch) = match name {
        WINDOWS => (BinaryFormat::Pe, Architecture::X86_64),
        LINUX => (BinaryFormat::Elf, Architecture::X86_64),
        _ => return Err("unsupported private release target".into()),
    };
    let position = stamp_position(bytes, &stamp(name, version, commit))?;
    let image = object::File::parse(bytes).map_err(|_| "invalid release executable")?;
    let valid_kind = match image.flags() {
        FileFlags::Coff { characteristics } => {
            image.kind() == ObjectKind::Executable
                && characteristics.contains(object::pe::IMAGE_FILE_EXECUTABLE_IMAGE)
                && !characteristics.contains(object::pe::IMAGE_FILE_SYSTEM)
        }
        FileFlags::Elf { .. } => {
            matches!(image.kind(), ObjectKind::Executable | ObjectKind::Dynamic)
        }
        _ => false,
    };
    if !valid_kind
        || image.format() != format
        || !image.is_little_endian()
        || !image.is_64()
        || image.architecture() != arch
        || image.entry() == 0
    {
        return Err("unexpected release platform, architecture or image type".into());
    }
    let mut entry = false;
    let mut identity = false;
    for segment in image.segments() {
        let permissions = segment.permissions();
        let (start, length) = segment.file_range();
        if (permissions.executable() && permissions.writable())
            || start
                .checked_add(length)
                .is_none_or(|end| end > bytes.len() as u64)
            || segment.address().checked_add(segment.size()).is_none()
        {
            return Err("invalid release segment".into());
        }
        let loaded = length.min(segment.size());
        if image
            .entry()
            .checked_sub(segment.address())
            .is_some_and(|off| off < loaded)
        {
            if entry || !permissions.executable() {
                return Err("invalid release entry point".into());
            }
            entry = true;
        }
        if position.checked_sub(start).is_some_and(|off| off < length) {
            if identity
                || !permissions.readable()
                || permissions.writable()
                || position - start + LENGTH as u64 > loaded
            {
                return Err("invalid release identity segment".into());
            }
            identity = true;
        }
    }
    if !entry || !identity {
        return Err("unmapped release entry or identity".into());
    }
    Ok(())
}

pub(super) fn identity() -> Result<Value, String> {
    std::hint::black_box(&BUILD_STAMP);
    let version = crate::app::V;
    distribution::validate_identity(version, COMMIT)?;
    let path = std::env::current_exe().map_err(|_| "unknown executable path")?;
    // Cargo may hard-link its own output. No distribution or staging path
    // uses this diagnostic-only read.
    let file = std::fs::File::open(path).map_err(|_| "cannot read executable")?;
    let bytes = super::read_bounded_update(file, super::MAX_UPDATE_BYTES)
        .map_err(|_| "invalid executable size")?;
    let name = super::asset();
    validate(&bytes, name, version, COMMIT)?;
    Ok(
        json!({"asset":name,"v":version,"source_commit":COMMIT,"size":bytes.len(),"sha256":hex::encode(Sha256::digest(&bytes))}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn release_identity_must_be_unique_and_bound_to_asset_version_and_commit() {
        let commit = "e".repeat(40);
        let id = stamp(WINDOWS, "0.10.16", &commit);
        assert!(stamp_position(&[], &id).is_err());
        assert_eq!(stamp_position(&id, &id), Ok(0));
        assert!(stamp_position(&[id, id].concat(), &id).is_err());
        for other in [
            stamp(LINUX, "0.10.16", &commit),
            stamp(WINDOWS, "0.10.17", &commit),
            stamp(WINDOWS, "0.10.16", &"f".repeat(40)),
        ] {
            assert!(stamp_position(&other, &id).is_err());
        }
        assert!(validate(&id, WINDOWS, "0.10.16", &commit).is_err());
    }
}
