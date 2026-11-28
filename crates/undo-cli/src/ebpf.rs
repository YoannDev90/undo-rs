//! Can this machine capture syscalls without `LD_PRELOAD`?
//!
//! The probe answers with facts rather than a guess: a kernel that has BTF,
//! whether unprivileged BPF is disabled, whether this process holds
//! `CAP_BPF`/`CAP_SYS_ADMIN`, and whether `bpf(BPF_MAP_CREATE)` actually
//! returns a file descriptor. The last one is the only answer that matters,
//! and it needs no privileges to fail safely.

use std::fs;

const BPF_MAP_CREATE: u64 = 0;
const BPF_MAP_TYPE_ARRAY: u32 = 2;

pub struct Probe {
    /// Set when a map could be created; that is the whole answer.
    pub usable: bool,
    /// Why not, in the words of the kernel or of `/proc`.
    pub reason: String,
}

pub fn probe() -> Probe {
    let kernel = kernel_release();
    let btf = fs::metadata("/sys/kernel/btf/vmlinux").is_ok();
    let unprivileged = fs::read_to_string("/proc/sys/kernel/unprivileged_bpf_disabled")
        .ok()
        .map(|s| s.trim().to_string());
    let (bpf_cap, admin) = caps();

    match map_create() {
        Ok(fd) => {
            unsafe { libc::close(fd) };
            Probe {
                usable: true,
                reason: format!(
                    "kernel {kernel}, BTF {}, CAP_BPF {}, CAP_SYS_ADMIN {}",
                    if btf { "present" } else { "missing" },
                    flag(bpf_cap),
                    flag(admin),
                ),
            }
        }
        Err(e) => {
            let mut reason = format!("bpf(BPF_MAP_CREATE): {e}");
            if unprivileged.as_deref() == Some("2") {
                reason.push_str(", unprivileged_bpf_disabled=2");
            }
            if !bpf_cap && !admin {
                reason.push_str(", no CAP_BPF/CAP_SYS_ADMIN");
            }
            Probe {
                usable: false,
                reason,
            }
        }
    }
}

fn flag(on: bool) -> &'static str {
    if on { "held" } else { "missing" }
}

fn kernel_release() -> String {
    let mut u: libc::utsname = unsafe { core::mem::zeroed() };
    if unsafe { libc::uname(&mut u) } != 0 {
        return "unknown".into();
    }
    let bytes: Vec<u8> = u
        .release
        .iter()
        .take_while(|&&c| c != 0)
        .map(|&c| c as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// CAP_SYS_ADMIN (21) and CAP_BPF (39) from this process's effective set.
fn caps() -> (bool, bool) {
    let Ok(status) = fs::read_to_string("/proc/self/status") else {
        return (false, false);
    };
    let Some(line) = status.lines().find(|l| l.starts_with("CapEff:")) else {
        return (false, false);
    };
    let Ok(mask) = u64::from_str_radix(line[7..].trim(), 16) else {
        return (false, false);
    };
    (mask >> 39 & 1 == 1, mask >> 21 & 1 == 1)
}

fn map_create() -> Result<i32, &'static str> {
    let mut attr = [0u8; 64];
    attr[0..4].copy_from_slice(&BPF_MAP_TYPE_ARRAY.to_ne_bytes());
    attr[4..8].copy_from_slice(&4u32.to_ne_bytes());
    attr[8..12].copy_from_slice(&4u32.to_ne_bytes());
    attr[12..16].copy_from_slice(&1u32.to_ne_bytes());
    let fd = unsafe {
        libc::syscall(
            libc::SYS_bpf,
            BPF_MAP_CREATE,
            attr.as_ptr() as *const libc::c_void,
            64u32,
        )
    };
    if fd >= 0 {
        return Ok(fd as i32);
    }
    let err = unsafe { *libc::__errno_location() };
    Err(match err {
        libc::EPERM => "EPERM (no CAP_BPF)",
        libc::EACCES => "EACCES",
        libc::ENOSYS => "ENOSYS (no bpf syscall)",
        libc::EINVAL => "EINVAL",
        libc::EMFILE => "EMFILE",
        _ => "error",
    })
}
