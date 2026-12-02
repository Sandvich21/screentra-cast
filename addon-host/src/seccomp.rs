//! A seccomp-BPF *deny list* (no new dependency: the classic-BPF program is assembled by hand).
//!
//! This is deliberately a deny list, not an allow list: an allow list that is tight enough to mean something
//! has to be written per program (ffmpeg alone uses hundreds of syscalls across its codecs and I/O paths), and
//! one that is too tight just breaks the service in the field.  The deny list removes the kernel attack
//! surface a media/network service never needs and the calls that would undo the other layers:
//! namespace creation and `setns` (a nested user namespace would hand the process fresh capabilities over a
//! kernel surface we do not need to expose), `mount`/`pivot_root`/`chroot`, `ptrace` and cross-process memory,
//! `bpf`, `perf_event_open`, `io_uring` (its operations bypass per-syscall filters), `userfaultfd`, keyrings,
//! module loading, `kexec`, clock/hostname changes, swap, `reboot`, handle-based file opens, and the
//! `process_*`/`pidfd_getfd` family.  `clone3` is answered with ENOSYS (its flags live in user memory where
//! seccomp cannot read them; glibc then falls back to `clone`, whose flags are checked: any namespace flag is
//! refused).  A foreign syscall ABI (x32, 32-bit compat) is killed.
use std::io;

#[cfg(target_arch = "x86_64")]
const AUDIT_ARCH: u32 = 0xC000_003E;
#[cfg(target_arch = "aarch64")]
const AUDIT_ARCH: u32 = 0xC000_00B7;

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_ERRNO: u32 = 0x0005_0000;
const OFF_NR: u32 = 0;
const OFF_ARCH: u32 = 4;
const OFF_ARG0: u32 = 16;

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JMP_JEQ_K: u16 = 0x15;
const BPF_JMP_JGE_K: u16 = 0x35;
const BPF_JMP_JSET_K: u16 = 0x45;
const BPF_RET_K: u16 = 0x06;

/// Namespace-creating flags of `clone`.
const CLONE_NS_FLAGS: u32 = (libc::CLONE_NEWNS | libc::CLONE_NEWUSER | libc::CLONE_NEWNET | libc::CLONE_NEWPID
    | libc::CLONE_NEWUTS | libc::CLONE_NEWIPC | libc::CLONE_NEWCGROUP) as u32;

fn denied() -> Vec<(&'static str, i64)> {
    let mut v: Vec<(&'static str, i64)> = vec![
        ("ptrace", libc::SYS_ptrace),
        ("process_vm_readv", libc::SYS_process_vm_readv),
        ("process_vm_writev", libc::SYS_process_vm_writev),
        ("kcmp", libc::SYS_kcmp),
        ("pidfd_getfd", libc::SYS_pidfd_getfd),
        ("mount", libc::SYS_mount),
        ("umount2", libc::SYS_umount2),
        ("pivot_root", libc::SYS_pivot_root),
        ("chroot", libc::SYS_chroot),
        ("unshare", libc::SYS_unshare),
        ("setns", libc::SYS_setns),
        ("fsopen", libc::SYS_fsopen),
        ("fsconfig", libc::SYS_fsconfig),
        ("fsmount", libc::SYS_fsmount),
        ("fspick", libc::SYS_fspick),
        ("move_mount", libc::SYS_move_mount),
        ("open_tree", libc::SYS_open_tree),
        ("mount_setattr", libc::SYS_mount_setattr),
        ("bpf", libc::SYS_bpf),
        ("perf_event_open", libc::SYS_perf_event_open),
        ("userfaultfd", libc::SYS_userfaultfd),
        ("io_uring_setup", libc::SYS_io_uring_setup),
        ("io_uring_enter", libc::SYS_io_uring_enter),
        ("io_uring_register", libc::SYS_io_uring_register),
        ("add_key", libc::SYS_add_key),
        ("request_key", libc::SYS_request_key),
        ("keyctl", libc::SYS_keyctl),
        ("init_module", libc::SYS_init_module),
        ("finit_module", libc::SYS_finit_module),
        ("delete_module", libc::SYS_delete_module),
        ("kexec_load", libc::SYS_kexec_load),
        ("reboot", libc::SYS_reboot),
        ("swapon", libc::SYS_swapon),
        ("swapoff", libc::SYS_swapoff),
        ("acct", libc::SYS_acct),
        ("quotactl", libc::SYS_quotactl),
        ("settimeofday", libc::SYS_settimeofday),
        ("clock_settime", libc::SYS_clock_settime),
        ("clock_adjtime", libc::SYS_clock_adjtime),
        ("adjtimex", libc::SYS_adjtimex),
        ("sethostname", libc::SYS_sethostname),
        ("setdomainname", libc::SYS_setdomainname),
        ("open_by_handle_at", libc::SYS_open_by_handle_at),
        ("name_to_handle_at", libc::SYS_name_to_handle_at),
        ("lookup_dcookie", libc::SYS_lookup_dcookie),
        ("personality", libc::SYS_personality),
        ("vhangup", libc::SYS_vhangup),
    ];
    #[cfg(target_arch = "x86_64")]
    v.extend([("ioperm", libc::SYS_ioperm), ("iopl", libc::SYS_iopl)]);
    // Never-implemented or removed on some kernels: only list what this libc knows for the architecture.
    v.retain(|(_, nr)| *nr > 0);
    v
}

/// Names of the syscalls refused (for the status report and tests).
#[allow(dead_code)]
pub fn denied_names() -> Vec<&'static str> {
    let mut n: Vec<&'static str> = denied().into_iter().map(|(n, _)| n).collect();
    n.push("clone(namespace flags)");
    n.push("clone3");
    n
}

fn stmt(code: u16, k: u32) -> libc::sock_filter {
    libc::sock_filter { code, jt: 0, jf: 0, k }
}

fn jump(code: u16, k: u32, jt: u8, jf: u8) -> libc::sock_filter {
    libc::sock_filter { code, jt, jf, k }
}

fn program() -> Vec<libc::sock_filter> {
    let list = denied();
    let mut p: Vec<libc::sock_filter> = Vec::new();
    // arch must be ours, otherwise kill
    p.push(stmt(BPF_LD_W_ABS, OFF_ARCH));
    p.push(jump(BPF_JMP_JEQ_K, AUDIT_ARCH, 1, 0));
    p.push(stmt(BPF_RET_K, RET_KILL_PROCESS));
    p.push(stmt(BPF_LD_W_ABS, OFF_NR));
    // x32 ABI marker (x86_64 only): nr >= 0x4000_0000 → kill
    #[cfg(target_arch = "x86_64")]
    {
        p.push(jump(BPF_JMP_JGE_K, 0x4000_0000, 0, 1));
        p.push(stmt(BPF_RET_K, RET_KILL_PROCESS));
    }
    // layout: [JEQ per denied → jt to DENY] [JEQ clone3 → ENOSYS] [JEQ clone → check flags] ALLOW, clone-check, DENY, ENOSYS
    let n = list.len();
    // positions after the list: idx_clone3 = base+n, idx_clone = base+n+1, idx_allow = base+n+2,
    // idx_clonecheck(load) = base+n+3 .. (3 insns: LD arg0, JSET, RET ALLOW) idx_deny = base+n+6, idx_enosys = base+n+7
    for (i, (_, nr)) in list.iter().enumerate() {
        let to_deny = (n - i) + 5; // distance from next instruction to idx_deny
        p.push(jump(BPF_JMP_JEQ_K, *nr as u32, to_deny as u8, 0));
    }
    // clone3 → ENOSYS (deny is +5 from the list end; enosys is +6)
    p.push(jump(BPF_JMP_JEQ_K, libc::SYS_clone3 as u32, 6, 0)); // → ENOSYS
    p.push(jump(BPF_JMP_JEQ_K, libc::SYS_clone as u32, 1, 0)); // → clone check at base+n+3
    p.push(stmt(BPF_RET_K, RET_ALLOW)); // idx_allow
    // clone check
    p.push(stmt(BPF_LD_W_ABS, OFF_ARG0)); // base+n+3
    p.push(jump(BPF_JMP_JSET_K, CLONE_NS_FLAGS, 1, 0)); // → idx_deny (skip the next ALLOW)
    p.push(stmt(BPF_RET_K, RET_ALLOW));
    p.push(stmt(BPF_RET_K, RET_ERRNO | libc::EPERM as u32)); // idx_deny
    p.push(stmt(BPF_RET_K, RET_ERRNO | libc::ENOSYS as u32)); // idx_enosys
    p
}

/// Install the filter on the calling thread (and its future children).  Needs `no_new_privs`, which the
/// caller sets first.
pub fn apply() -> io::Result<()> {
    let prog = program();
    let fprog = libc::sock_fprog { len: prog.len() as u16, filter: prog.as_ptr() as *mut libc::sock_filter };
    let rc = unsafe { libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER as libc::c_ulong, &fprog as *const _ as libc::c_ulong, 0, 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether the calling process has a seccomp filter (from `/proc/self/status`: `Seccomp: 2`).
#[allow(dead_code)]
pub fn active() -> bool {
    std::fs::read_to_string("/proc/self/status")
        .map(|s| s.lines().any(|l| l.trim_start_matches("Seccomp:").trim() == "2" && l.starts_with("Seccomp:")))
        .unwrap_or(false)
}
