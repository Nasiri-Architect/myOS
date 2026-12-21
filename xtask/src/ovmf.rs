// xtask/src/ovmf.rs
//! Automatic OVMF firmware discovery across Linux, macOS, and Windows hosts.

use std::env;
use std::path::PathBuf;

pub struct OvmfFiles {
    pub code_path: PathBuf,
    pub vars_path: PathBuf,
}

const CANDIDATE_PAIRS: &[(&str, &str)] = &[
    // Debian / Ubuntu (non-Secure-Boot images first for PoC testing).
    ("/usr/share/OVMF/OVMF_CODE_4M.fd", "/usr/share/OVMF/OVMF_VARS_4M.fd"),
    ("/usr/share/OVMF/OVMF_CODE.fd", "/usr/share/OVMF/OVMF_VARS.fd"),
    ("/usr/share/OVMF/OVMF_CODE_4M.ms.fd", "/usr/share/OVMF/OVMF_VARS_4M.ms.fd"),
    // Arch Linux / edk2-ovmf.
    ("/usr/share/edk2/x64/OVMF_CODE.4m.fd", "/usr/share/edk2/x64/OVMF_VARS.4m.fd"),
    ("/usr/share/edk2-ovmf/x64/OVMF_CODE.fd", "/usr/share/edk2-ovmf/x64/OVMF_VARS.fd"),
    // Fedora / RHEL.
    ("/usr/share/edk2/ovmf/OVMF_CODE.fd", "/usr/share/edk2/ovmf/OVMF_VARS.fd"),
    ("/usr/share/edk2/ovmf/OVMF_CODE_4M.qcow2", "/usr/share/edk2/ovmf/OVMF_VARS_4M.qcow2"),
    // openSUSE / NixOS-style / QEMU bundled.
    ("/usr/share/qemu/ovmf-x86_64-code.bin", "/usr/share/qemu/ovmf-x86_64-vars.bin"),
    ("/usr/share/qemu/edk2-x86_64-code.fd", "/usr/share/qemu/edk2-i386-vars.fd"),
    // Homebrew macOS.
    ("/opt/homebrew/share/qemu/edk2-x86_64-code.fd", "/opt/homebrew/share/qemu/edk2-i386-vars.fd"),
    ("/usr/local/share/qemu/edk2-x86_64-code.fd", "/usr/local/share/qemu/edk2-i386-vars.fd"),
    // Windows default QEMU install path.
    (
        "C:\\Program Files\\qemu\\share\\edk2-x86_64-code.fd",
        "C:\\Program Files\\qemu\\share\\edk2-i386-vars.fd",
    ),
];

pub fn locate_ovmf() -> Result<OvmfFiles, String> {
    if let (Ok(code), Ok(vars)) = (env::var("OVMF_CODE"), env::var("OVMF_VARS")) {
        let code_path = PathBuf::from(code);
        let vars_path = PathBuf::from(vars);
        if code_path.is_file() && vars_path.is_file() {
            return Ok(OvmfFiles {
                code_path,
                vars_path,
            });
        }
        return Err(format!(
            "OVMF_CODE/OVMF_VARS env vars set, but files were not found: {} / {}",
            code_path.display(),
            vars_path.display()
        ));
    }

    for &(code, vars) in CANDIDATE_PAIRS {
        let code_path = PathBuf::from(code);
        let vars_path = PathBuf::from(vars);
        // Skip qcow2 variants here because xtask drives pflash with format=raw.
        if code_path.extension().and_then(|s| s.to_str()) == Some("qcow2") {
            continue;
        }
        if code_path.is_file() && vars_path.is_file() {
            return Ok(OvmfFiles {
                code_path,
                vars_path,
            });
        }
    }

    Err(
        "Could not locate raw OVMF_CODE and OVMF_VARS files automatically. \
         Install ovmf/edk2-ovmf or set OVMF_CODE and OVMF_VARS environment variables."
            .to_string(),
    )
}
