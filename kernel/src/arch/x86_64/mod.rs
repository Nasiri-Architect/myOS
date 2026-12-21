// kernel/src/arch/x86_64/mod.rs
//! x86_64 kernel HAL implementation.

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
        // SAFETY: Reading RFLAGS and clearing IF in Ring 0 is always valid.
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
            // SAFETY: Caller saved IF=1 prior to disabling interrupts.
            unsafe {
                asm!("sti", options(nomem, nostack));
            }
        }
    }

    #[inline]
    fn read_timestamp() -> u64 {
        // SAFETY: RDTSC is supported on all x86_64 CPUs.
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
            // SAFETY: Fatal halt with interrupts masked.
            unsafe {
                asm!("cli; hlt", options(nomem, nostack));
            }
        }
    }

    #[inline]
    fn idle_once() {
        // SAFETY: Executed only inside the kernel idle thread with Ring 0 privileges.
        // `sti; hlt` atomically enables interrupts for the immediately following halt.
        unsafe {
            asm!("sti; hlt", options(nomem, nostack));
        }
    }
}
