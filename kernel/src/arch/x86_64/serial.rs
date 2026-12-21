// kernel/src/arch/x86_64/serial.rs
//! COM1 (16550 UART) driver for x86_64 early serial output.

use core::arch::asm;
use core::fmt;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::SerialPort;

const COM1_BASE: u16 = 0x3F8;
const MAX_WAIT_SPINS: usize = 100_000;

static UART_PRESENT: AtomicBool = AtomicBool::new(false);

#[inline]
fn outb(port: u16, value: u8) {
    // SAFETY: Module restricts calls to standard COM1 registers (0x3F8..=0x3FF).
    unsafe {
        asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags),
        );
    }
}

#[inline]
fn inb(port: u16) -> u8 {
    let value: u8;
    // SAFETY: Module restricts calls to standard COM1 registers (0x3F8..=0x3FF).
    unsafe {
        asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    value
}

pub struct Com1;

impl SerialPort for Com1 {
    fn init(&mut self) {
        outb(COM1_BASE + 1, 0x00); // Disable interrupts.
        outb(COM1_BASE + 3, 0x80); // Enable DLAB.
        outb(COM1_BASE + 0, 0x01); // 115200 baud divisor (low).
        outb(COM1_BASE + 1, 0x00); // 115200 baud divisor (high).
        outb(COM1_BASE + 3, 0x03); // 8 data bits, no parity, 1 stop bit.
        outb(COM1_BASE + 2, 0xC7); // Enable & clear FIFOs, 14-byte threshold.
        outb(COM1_BASE + 4, 0x0B); // IRQs enabled (chip), RTS/DSR set.

        // Loopback self-test avoids spinning on absent UART hardware.
        outb(COM1_BASE + 4, 0x1E);
        outb(COM1_BASE + 0, 0xAE);
        let ok = inb(COM1_BASE + 0) == 0xAE;
        outb(COM1_BASE + 4, 0x0B);
        UART_PRESENT.store(ok, Ordering::Relaxed);
    }

    fn write_byte(&mut self, byte: u8) {
        if !UART_PRESENT.load(Ordering::Relaxed) {
            return;
        }
        for _ in 0..MAX_WAIT_SPINS {
            if (inb(COM1_BASE + 5) & 0x20) != 0 {
                outb(COM1_BASE, byte);
                return;
            }
        }
    }
}

impl fmt::Write for Com1 {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if b == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(b);
        }
        Ok(())
    }
}
