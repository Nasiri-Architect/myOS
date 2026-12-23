// userlib/src/arch/x86_64.rs
//! x86_64 user-space HAL implementation (`syscall` ABI and `RDTSC` counter).

use core::arch::asm;

use crate::SyscallRet;

#[inline]
pub fn raw_syscall(num: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> SyscallRet {
    let status: i64;
    let r0: u64;
    let r1: u64;
    let r2: u64;
    let r3: u64;
    let r4: u64;
    let r5: u64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num as i64 => status,
            inlateout("rdi") a0 => r0,
            inlateout("rsi") a1 => r1,
            inlateout("rdx") a2 => r2,
            inlateout("r10") a3 => r3,
            inlateout("r8")  a4 => r4,
            inlateout("r9")  a5 => r5,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    SyscallRet {
        status,
        r0,
        r1,
        r2,
        r3,
        r4,
        r5,
    }
}

#[inline]
pub fn read_monotonic_counter() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}
