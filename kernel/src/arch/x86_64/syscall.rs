// kernel/src/arch/x86_64/syscall.rs
//! `syscall`/`sysretq` entry trampoline and first-time Ring-3 `iretq` trampoline.

use core::arch::{asm, global_asm};

use myos_abi::USER_SPACE_MAX;

use crate::arch::x86_64::gdt;
use crate::syscall;
use crate::task;

const MSR_IA32_EFER: u32 = 0xC000_0080;
const MSR_IA32_STAR: u32 = 0xC000_0081;
const MSR_IA32_LSTAR: u32 = 0xC000_0082;
const MSR_IA32_FMASK: u32 = 0xC000_0084;

const EFER_SCE: u64 = 1 << 0;
// Clear IF, TF, DF, IOPL, NT, AC upon syscall entry so user flags cannot weaken kernel entry.
const FMASK_VALUE: u64 = 0x0004_7700;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SyscallFrame {
    pub rax: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub user_rip: u64,
    pub user_rflags: u64,
    pub user_rsp: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct UserStartInfo {
    pub entry_va: u64,
    pub user_stack_top: u64,
    pub arg0: u64,
}

#[inline]
fn rdmsr(msr: u32) -> u64 {
    let low: u32;
    let high: u32;
    // SAFETY: Caller supplies valid architectural MSRs in Ring 0.
    unsafe {
        asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    (u64::from(high) << 32) | u64::from(low)
}

#[inline]
fn wrmsr(msr: u32, value: u64) {
    // SAFETY: Caller supplies valid architectural MSRs in Ring 0.
    unsafe {
        asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") value as u32,
            in("edx") (value >> 32) as u32,
            options(nomem, nostack, preserves_flags),
        );
    }
}

global_asm!(
    r#"
    .global syscall_entry
    syscall_entry:
        swapgs
        mov gs:[8], rsp
        mov rsp, gs:[0]

        push qword ptr gs:[8]   // user_rsp (offset 120)
        push r11                 // user_rflags (offset 112)
        push rcx                 // user_rip (offset 104)
        push r15
        push r14
        push r13
        push r12
        push rbp
        push rbx
        push r9
        push r8
        push r10
        push rdx
        push rsi
        push rdi
        push rax

        mov rdi, rsp
        call syscall_dispatch

        cli
        pop rax
        pop rdi
        pop rsi
        pop rdx
        pop r10
        pop r8
        pop r9
        pop rbx
        pop rbp
        pop r12
        pop r13
        pop r14
        pop r15
        pop rcx
        pop r11
        mov rsp, [rsp]
        swapgs
        sysretq
    "#
);

unsafe extern "C" {
    fn syscall_entry();
}

#[unsafe(no_mangle)]
extern "C" fn syscall_dispatch(frame: *mut SyscallFrame) {
    // SAFETY: Assembly trampoline constructs a valid 16-byte-aligned `SyscallFrame`.
    let f = unsafe { &mut *frame };
    syscall::dispatch(f);

    // Prevent non-canonical `sysretq` #GP in Ring 0 and keep Ring 3 interrupts enabled
    // with IOPL=0 so user code cannot disable preemption.
    if f.user_rip >= USER_SPACE_MAX {
        task::kill_current_process(-13);
    }
    f.user_rflags = (f.user_rflags | 0x200) & !0x3000;
}

pub fn init() {
    let efer = rdmsr(MSR_IA32_EFER) | EFER_SCE;
    wrmsr(MSR_IA32_EFER, efer);

    // STAR[47:32] = 0x0008 -> CS=0x08, SS=0x10 on SYSCALL.
    // STAR[63:48] = 0x0013 -> SS=0x1B, CS=0x23 on SYSRETQ.
    let star = (u64::from(gdt::KERNEL_CS) << 32) | (0x0013u64 << 48);
    wrmsr(MSR_IA32_STAR, star);
    wrmsr(MSR_IA32_LSTAR, syscall_entry as *const () as u64);
    wrmsr(MSR_IA32_FMASK, FMASK_VALUE);
}

/// First-time entry point for every newly scheduled user-mode thread.
pub extern "C" fn user_thread_trampoline() -> ! {
    let start = task::current_user_start_info();
    // SAFETY: Thread runs in Ring 0 with IF=0 and GS pointing to `PerCpu`; swapping GS
    // exposes user GS=0 before `iretq` transfers control to Ring 3 with IF=1 and all
    // scratch registers zeroed to prevent kernel pointer leakage.
    unsafe {
        asm!(
            "swapgs",
            "push {uds}",
            "push {ursp}",
            "push 0x202",
            "push {ucs}",
            "push {urip}",
            "xor eax, eax",
            "xor ebx, ebx",
            "xor ecx, ecx",
            "xor edx, edx",
            "xor esi, esi",
            "xor ebp, ebp",
            "xor r8d, r8d",
            "xor r9d, r9d",
            "xor r10d, r10d",
            "xor r11d, r11d",
            "xor r12d, r12d",
            "xor r13d, r13d",
            "xor r14d, r14d",
            "xor r15d, r15d",
            "iretq",
            uds = const gdt::USER_DS as u64,
            ucs = const gdt::USER_CS as u64,
            ursp = in(reg) start.user_stack_top,
            urip = in(reg) start.entry_va,
            in("rdi") start.arg0,
            options(noreturn),
        );
    }
}
