use super::{label, System};
use anyhow::{ensure, Result};
use windows_sys::{
    Wdk::System::SystemServices::RtlGetVersion,
    Win32::System::{
        SystemInformation::{
            IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386,
            OSVERSIONINFOW,
        },
        Threading::{GetCurrentProcess, IsWow64Process2},
    },
};
use winreg::{
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
    RegKey,
};

// This reference only identifies builds older than the December 11 update.
// A higher registry revision cannot establish reboot or servicing status.
fn reference(installation: &str, build: u32, revision: u32) -> Option<&'static str> {
    (installation == "Client" && super::older_windows_build(build, revision))
        .then_some("registered_build_predates_KB5143899")
}

pub(super) fn current() -> Result<System> {
    let mut system = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    let (mut process, mut native) = (0, 0);
    // SAFETY: all output pointers are writable and correctly sized. The
    // pseudo-handle for this process never needs to be closed.
    unsafe {
        ensure!(
            RtlGetVersion(&mut system) == 0,
            "running Windows version unavailable"
        );
        ensure!(
            IsWow64Process2(GetCurrentProcess(), &mut process, &mut native) != 0,
            "native Windows architecture unavailable"
        );
    }
    let architecture = match native {
        IMAGE_FILE_MACHINE_AMD64 => "amd64",
        IMAGE_FILE_MACHINE_ARM64 => "arm64",
        IMAGE_FILE_MACHINE_I386 => "x86",
        _ => anyhow::bail!("unsupported Windows architecture"),
    };
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
        KEY_READ | KEY_WOW64_64KEY,
    )?;
    let build = system.dwBuildNumber;
    let registered: String = key.get_value("CurrentBuildNumber")?;
    let revision: u32 = key.get_value("UBR")?;
    let version: String = key.get_value("DisplayVersion")?;
    let edition: String = key.get_value("EditionID")?;
    let installation: String = key.get_value("InstallationType")?;
    ensure!(
        registered == build.to_string() && revision > 0,
        "Windows registry and running build disagree"
    );
    Ok(System {
        family: "windows",
        architecture: architecture.into(),
        distribution: label(&edition)?,
        version: label(&version)?,
        running_kernel: format!(
            "{}.{}.{}",
            system.dwMajorVersion, system.dwMinorVersion, build
        ),
        registered_build: format!("{build}.{revision}"),
        client: installation == "Client",
        update_reference: reference(&installation, build, revision),
        privileged: crate::windows_storage::elevated()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_identifies_older_revisions_on_the_applicable_builds() {
        for build in [26100, 26200, 26300] {
            assert!(reference("Client", build, 10251).is_some());
            assert!(reference("Client", build, 10253).is_none());
            assert!(reference("Client", build, 10254).is_none());
            assert!(reference("Server", build, 10251).is_none());
        }
        assert!(reference("Client", 22631, 10251).is_none());
    }
}
