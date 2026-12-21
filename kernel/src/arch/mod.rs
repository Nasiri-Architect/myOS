// kernel/src/arch/mod.rs
//! Architecture HAL seam for the kernel.
//!
//! All CPU-specific primitives (GDT/TSS/IDT, paging, LAPIC/IOAPIC, syscall entry,
//! context switch, timekeeping) sit behind this seam so AArch64 can be added without
//! rewriting core microkernel code.

use core::fmt;

#[cfg(target_arch = "x86_64")]
pub mod x86_64;
#[cfg(target_arch = "x86_64")]
pub use self::x86_64 as target;

#[cfg(target_arch = "aarch64")]
compile_error!("AArch64 kernel HAL backend is not implemented yet.");

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PageFlags(pub u32);

impl PageFlags {
    pub const WRITABLE: u32 = 1 << 0;
    pub const EXECUTABLE: u32 = 1 << 1;
    pub const USER: u32 = 1 << 2;
    pub const DEVICE: u32 = 1 << 3;
    pub const WRITE_THROUGH: u32 = 1 << 4;

    pub const fn new(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn has(self, bit: u32) -> bool {
        (self.0 & bit) != 0
    }
}

pub trait SerialPort: fmt::Write {
    fn init(&mut self);
    fn write_byte(&mut self, byte: u8);
}

pub trait Architecture {
    type Console: SerialPort;

    fn arch_name() -> &'static str;
    fn init_early();
    fn irq_disable_save() -> bool;
    fn irq_restore(enabled: bool);
    fn read_timestamp() -> u64;
    fn panic_serial() -> Self::Console;
    fn panic_serial_write(msg: &str);
    fn halt_forever() -> !;
    fn idle_once();
}
