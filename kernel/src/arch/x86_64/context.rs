// kernel/src/arch/x86_64/context.rs
//! Per-CPU kernel data (`GS`-based, SMP-ready), callee-saved context switch, and FXSAVE.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;

use super::gdt;

const MSR_IA32_GS_BASE: u32 = 0xC000_0101;
const MSR_IA32_KERNEL_GS_BASE: u32 = 0xC000_0102;

#[repr(C, align(16))]
pub struct FxState(pub [u8; 512]);

impl FxState {
    pub fn default_user() -> Self {
        let mut bytes = [0u8; 512];
        // Default x87 FCW = 0x037F (double precision, exceptions masked).
        bytes[0] = 0x7F;
        bytes[1] = 0x03;
        // Default SSE MXCSR = 0x1F80 (all SIMD exceptions masked).
        bytes[24..28].copy_from_slice(&0x1F80u32.to_le_bytes());
        Self(bytes)
    }

    #[inline]
    pub fn save(&mut self) {
        // SAFETY: `self.0` is 16-byte aligned and 512 bytes long; `OSFXSR` enabled at boot.
        unsafe {
            asm!(
                "fxsave64 [{}]",
                in(reg) self.0.as_mut_ptr(),
                options(nostack, preserves_flags),
            );
        }
    }

    #[inline]
    pub fn restore(&self) {
        // SAFETY: `self.0` holds a valid 16-byte-aligned FXSAVE image.
        unsafe {
            asm!(
                "fxrstor64 [{}]",
                in(reg) self.0.as_ptr(),
                options(nostack, preserves_flags),
            );
        }
    }
}

#[repr(C)]
pub struct PerCpu {
    pub kernel_rsp: u64,
    pub user_rsp_scratch: u64,
    pub cpu_id: u32,
    pub _pad: u32,
    pub current_tid: u64,
}

struct PerCpuCell(UnsafeCell<PerCpu>);
// SAFETY: Owned exclusively by the BSP core in Phase 4 (one per AP in future SMP).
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
    unsafe {
        (*ptr).kernel_rsp = initial_kernel_rsp;
        (*ptr).user_rsp_scratch = 0;
        (*ptr).cpu_id = 0;
        (*ptr).current_tid = 0;
    }
    wrmsr(MSR_IA32_GS_BASE, ptr as u64);
    wrmsr(MSR_IA32_KERNEL_GS_BASE, 0);
}

#[inline]
pub fn set_current_kernel_stack(rsp0: u64, tid: u64) {
    unsafe {
        let p = BSP_PER_CPU.0.get();
        (*p).kernel_rsp = rsp0;
        (*p).current_tid = tid;
    }
    gdt::set_kernel_stack_top(rsp0);
}

#[inline]
pub fn current_tid() -> u64 {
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
    pub fn switch_context(old_rsp: *mut u64, new_rsp: u64);
}

/// # Safety
/// `stack_top` must be 16-byte aligned and backed by at least 64 writable bytes.
pub unsafe fn prepare_initial_stack(stack_top: u64, entry: extern "C" fn() -> !) -> u64 {
    let sp = stack_top & !0xF;
    let frame = (sp - 64) as *mut u64;
    unsafe {
        frame.add(0).write(0);
        frame.add(1).write(0);
        frame.add(2).write(0);
        frame.add(3).write(0);
        frame.add(4).write(0);
        frame.add(5).write(0);
        frame.add(6).write(entry as *const () as u64);
        frame.add(7).write(0);
    }
    frame as u64
}
