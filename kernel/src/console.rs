// kernel/src/console.rs
//! Kernel console accessors with IRQ-safe serial output and lock-free panic recovery.

use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::sync::atomic::{AtomicBool, Ordering};

use myos_abi::FramebufferInfo;

use crate::arch::target::serial::Com1;
use crate::framebuffer::Framebuffer;
use crate::sync::SpinLock;

struct PanicFbCell(UnsafeCell<Option<FramebufferInfo>>);
// SAFETY: Written once during early boot before `PANIC_FB_READY` becomes true.
unsafe impl Sync for PanicFbCell {}

static PANIC_FB: PanicFbCell = PanicFbCell(UnsafeCell::new(None));
static PANIC_FB_READY: AtomicBool = AtomicBool::new(false);
static SERIAL_LOCK: SpinLock<()> = SpinLock::new(());

pub fn with_serial<F: FnOnce(&mut Com1)>(f: F) {
    let _guard = SERIAL_LOCK.lock();
    let mut port = Com1;
    f(&mut port);
}

pub fn log_fmt(args: fmt::Arguments<'_>) {
    with_serial(|port| {
        let _ = port.write_fmt(args);
    });
}

#[macro_export]
macro_rules! kprintln {
    () => {
        $crate::console::log_fmt(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::console::log_fmt(format_args!("{}\n", format_args!($($arg)*)))
    };
}

pub fn register_framebuffer(info: &FramebufferInfo) {
    unsafe {
        *PANIC_FB.0.get() = Some(*info);
    }
    PANIC_FB_READY.store(true, Ordering::Release);
}

pub fn panic_framebuffer() -> Option<Framebuffer> {
    if !PANIC_FB_READY.load(Ordering::Acquire) {
        return None;
    }
    let info = unsafe { (*PANIC_FB.0.get())? };
    Framebuffer::from_info(&info)
}
