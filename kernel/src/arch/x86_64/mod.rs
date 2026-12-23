// kernel/src/arch/x86_64/mod.rs
//! x86_64 kernel HAL implementation including FPU/SSE2 enabling and `FXSAVE`/`FXRSTOR`.

pub mod apic;
pub mod context;
pub mod gdt;
pub mod idt;
pub mod paging;
pub mod serial;
pub mod syscall;

use core::arch::asm;

use super::{Architecture, SerialPort};

pub struct Arch;

/// Enables hardware FPU/SSE2 for Ring-3 SIMD blitting and float math without forcing
/// SSE codegen inside the kernel itself.
pub fn enable_fpu_sse() {
    let mut cr0: u64;
    let mut cr4: u64;
    // SAFETY: Executed once in Ring 0 on x86_64 (SSE2 is mandatory on the architecture).
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 &= !(1 << 2); // Clear EM (emulation).
        cr0 &= !(1 << 3); // Clear TS (task switched).
        cr0 |= 1 << 1;    // Set MP (monitor coprocessor).
        asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));

        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 |= 1 << 9;    // Set OSFXSR.
        cr4 |= 1 << 10;   // Set OSXMMEXCPT.
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
    }
}

#[inline]
pub fn port_read_u8(port: u16) -> u8 {
    let val: u8;
    // SAFETY: Syscall dispatcher validates caller holds an `IoPort` capability for `port`.
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") val,
            options(nomem, nostack, preserves_flags),
        );
    }
    val
}

#[inline]
pub fn port_write_u8(port: u16, val: u8) {
    // SAFETY: Syscall dispatcher validates caller holds an `IoPort` capability for `port`.
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") val,
            options(nomem, nostack, preserves_flags),
        );
    }
}

impl Architecture for Arch {
    type Console = serial::Com1;

    fn arch_name() -> &'static str {
        "x86_64"
    }

    fn init_early() {
        let mut port = serial::Com1;
        port.init();
    }

    #[inline]
    fn irq_disable_save() -> bool {
        let rflags: u64;
        unsafe {
            asm!(
                "pushfq",
                "pop {}",
                "cli",
                out(reg) rflags,
                options(preserves_flags),
            );
        }
        (rflags & (1 << 9)) != 0
    }

    #[inline]
    fn irq_restore(enabled: bool) {
        if enabled {
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }

    #[inline]
    fn read_timestamp() -> u64 {
        unsafe { core::arch::x86_64::_rdtsc() }
    }

    fn panic_serial() -> Self::Console {
        serial::Com1
    }

    fn panic_serial_write(msg: &str) {
        let mut port = serial::Com1;
        let _ = core::fmt::Write::write_str(&mut port, msg);
    }

    fn halt_forever() -> ! {
        loop {
            unsafe {
                asm!("cli; hlt", options(nomem, nostack));
            }
        }
    }

    #[inline]
    fn idle_once() {
        unsafe {
            asm!("sti; hlt", options(nomem, nostack));
        }
    }
}
