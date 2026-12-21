// kernel/src/arch/x86_64/context.rs
//! Per-CPU kernel data (`GS`-based, SMP-ready) and callee-saved context switching.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;

use super::gdt;

const MSR_IA32_GS_BASE: u32 = 0xC000_0101;
const MSR_IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;

/// Layout accessed directly from `syscall_entry` assembly:
///   offset  0: `kernel_rsp`
///   offset  8: `user_rsp_scratch`
///   offset 16: `cpu_id`
///   offset 24: `current_tid`
#[repr(C)]
pub struct PerCpu {
    pub kernel_rsp: u64,
    pub user_rsp_scratch: u64,
    pub cpu_id: u32,
    pub _pad: u32,
    pub current_tid: u64,
}

struct PerCpuCell(UnsafeCell<PerCpu>);
// SAFETY: One `PerCpu` belongs exclusively to the BSP core in Phase 2; SMP will allocate
// one `PerCpu` per AP and install its pointer into that core's `IA32_GS_BASE`.
unsafe impl Sync for PerCpuCell {}

static BSP_PER_CPU: PerCpuCell = PerCpuCell(UnsafeCell::new(PerCpu {
    kernel_rsp: 0,
    user_rsp_scratch: 0,
    cpu_id: 0,
    _pad: 0,
    current_tid: 0,
}));

#[inline]
fn wrmsr(msr: u32, value: u64) {
    // SAFETY: Caller passes valid architectural MSRs in Ring 0.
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

pub fn init_per_cpu(initial_kernel_rsp: u64) {
    let ptr = BSP_PER_CPU.0.get();
    // SAFETY: Single-core early boot before interrupts or `syscall`.
    unsafe {
        (*ptr).kernel_rsp = initial_kernel_rsp;
        (*ptr).user_rsp_scratch = 0;
        (*ptr).cpu_id = 0;
        (*ptr).current_tid = 0;
    }
    // In Ring 0 `GS_BASE` points to `PerCpu`; `KERNEL_GS_BASE` holds user GS (0).
    wrmsr(MSR_IA32_GS_BASE, ptr as u64);
    wrmsr(MSR_IA32_KERNEL_GS_BASE, 0);
}

#[inline]
pub fn set_current_kernel_stack(rsp0: u64, tid: u64) {
    // SAFETY: Executed with interrupts masked on the owning core.
    unsafe {
        let p = BSP_PER_CPU.0.get();
        (*p).kernel_rsp = rsp0;
        (*p).current_tid = tid;
    }
    gdt::set_kernel_stack_top(rsp0);
}

#[inline]
pub fn current_tid() -> u64 {
    // SAFETY: `PerCpu` belongs to this core.
    unsafe { (*BSP_PER_CPU.0.get()).current_tid }
}

global_asm!(
    r#"
    .global switch_context
    switch_context:
        push rbp
        push rbx
        push r12
        push r13
        push r14
        push r15
        mov [rdi], rsp
        mov rsp, rsi
        pop r15
        pop r14
        pop r13
        pop r12
        pop rbx
        pop rbp
        ret
    "#
);

unsafe extern "C" {
    /// Saves callee-saved registers onto the current kernel stack, stores `rsp` into
    /// `*old_rsp`, loads `new_rsp`, restores registers, and resumes the target thread.
    pub fn switch_context(old_rsp: *mut u64, new_rsp: u64);
}

/// Crafts an initial kernel stack frame that returns into `entry` with SysV ABI
/// alignment (`rsp % 16 == 8` upon entry to `entry`).
///
/// # Safety
/// `stack_top` must be 16-byte aligned and backed by at least 64 writable bytes.
pub unsafe fn prepare_initial_stack(stack_top: u64, entry: extern "C" fn() -> !) -> u64 {
    let sp = stack_top & !0xF;
    let frame = (sp - 64) as *mut u64;
    // SAFETY: Caller guarantees writable mapped memory below `stack_top`.
    unsafe {
        frame.add(0).write(0); // r15
        frame.add(1).write(0); // r14
        frame.add(2).write(0); // r13
        frame.add(3).write(0); // r12
        frame.add(4).write(0); // rbx
        frame.add(5).write(0); // rbp
        frame.add(6).write(entry as *const () as u64); // return address popped by `ret`
        frame.add(7).write(0); // dummy return address so `entry` enters with rsp % 16 == 8
    }
    frame as u64
}
