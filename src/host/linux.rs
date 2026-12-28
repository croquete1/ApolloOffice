use super::{label, System};
use anyhow::{ensure, Context, Result};
use std::ffi::CStr;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

const MAX_RELEASE: usize = 64 * 1024;

// os-release is data, never a shell program. Only read the two portable
// identifiers. Do not copy pretty names, URLs or custom image metadata.
fn distribution(raw: &str) -> Result<(String, String)> {
    ensure!(
        !raw.contains('\0') && raw.len() <= MAX_RELEASE,
        "invalid OS metadata"
    );
    let mut id = None;
    let mut version = None;
    for line in raw.lines() {
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        let (key, value) = line.split_once('=').context("invalid OS metadata")?;
        ensure!(
            !key.is_empty()
                && key
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_'),
            "invalid OS metadata key"
        );
        let slot = match key {
            "ID" => &mut id,
            "VERSION_ID" => &mut version,
            _ => continue,
        };
        ensure!(slot.is_none(), "duplicate OS metadata");
        let text = if let Some(q @ ('"' | '\'')) = value.chars().next() {
            value[1..]
                .strip_suffix(q)
                .context("unclosed OS metadata field")?
        } else {
            value
        };
        ensure!(
            text.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c)),
            "invalid OS identifier"
        );
        *slot = Some(label(text)?);
    }
    Ok((
        id.context("missing OS ID")?,
        version.context("missing OS version")?,
    ))
}

fn read_release() -> Result<String> {
    let path = Path::new("/etc/os-release");
    let vendor = Path::new("/usr/lib/os-release");
    let input = match path.symlink_metadata() {
        Ok(meta) if meta.is_symlink() => {
            ensure!(
                meta.uid() == 0 && path.canonicalize()? == vendor,
                "unexpected OS metadata link"
            );
            vendor
        }
        Ok(_) => path,
        Err(e) if e.kind() == ErrorKind::NotFound => vendor,
        Err(e) => return Err(e.into()),
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(input)?;
    let before = file.metadata()?;
    ensure!(
        before.is_file()
            && before.uid() == 0
            && before.mode() & 0o022 == 0
            && before.len() <= MAX_RELEASE as u64,
        "untrusted OS metadata"
    );
    let mut text = String::new();
    (&file)
        .take(MAX_RELEASE as u64 + 1)
        .read_to_string(&mut text)?;
    let stable = |m: &std::fs::Metadata| {
        m.dev() == before.dev()
            && m.ino() == before.ino()
            && m.ctime() == before.ctime()
            && m.ctime_nsec() == before.ctime_nsec()
            && m.len() == before.len()
    };
    ensure!(
        text.len() as u64 == before.len()
            && stable(&file.metadata()?)
            && stable(&input.symlink_metadata()?),
        "unstable OS metadata"
    );
    Ok(text)
}

pub(super) fn current() -> Result<System> {
    let (distribution, version) = distribution(&read_release()?)?;
    let mut raw = std::mem::MaybeUninit::<libc::utsname>::zeroed();
    // SAFETY: uname populates the entire record on success. Its fields are
    // NUL-terminated. Deliberately omit the node and domain names.
    let (kernel, architecture, privileged) = unsafe {
        ensure!(libc::uname(raw.as_mut_ptr()) == 0, "kernel unavailable");
        let fields = raw.assume_init();
        (
            label(CStr::from_ptr(fields.release.as_ptr()).to_str()?)?,
            label(CStr::from_ptr(fields.machine.as_ptr()).to_str()?)?,
            libc::geteuid() == 0,
        )
    };
    ensure!(
        kernel.as_bytes()[0].is_ascii_digit(),
        "invalid kernel release"
    );
    Ok(System {
        family: "linux",
        architecture,
        distribution,
        version,
        running_kernel: kernel,
        privileged,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepts_vendor_formats_without_evaluating_shell_or_disclosing_other_keys() {
        assert_eq!(
            distribution("# OS\nNAME=\"hidden\"\nID=debian\nVERSION_ID=\"13\"\n").unwrap(),
            ("debian".into(), "13".into())
        );
        assert_eq!(
            distribution("ID='ubuntu'\nVERSION_ID=24.04").unwrap(),
            ("ubuntu".into(), "24.04".into())
        );
        for invalid in [
            "ID=x",
            "VERSION_ID=13",
            "ID=x\nID=y\nVERSION_ID=12",
            "ID=x\nVERSION_ID=13\nVERSION_ID=13",
            "ID=$(uname)\nVERSION_ID=12",
            "ID=x\nVERSION_ID=13\0",
            "ID=x\nVERSION_ID='13\"",
            "ID=x\nVERSION_ID=13\n ID=other",
        ] {
            assert!(distribution(invalid).is_err());
        }
        assert!(distribution(&format!(
            "ID=x\nVERSION_ID=1\nNAME={}",
            "x".repeat(MAX_RELEASE)
        ))
        .is_err());
    }
}
