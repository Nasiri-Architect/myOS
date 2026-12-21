// boot/src/serial.rs
//! Minimal COM1 (16550) serial logger usable both before and after ExitBootServices.

use core::arch::asm;
use core::fmt;

const COM1_BASE: u16 = 0x3F8;
const MAX_WAIT_SPINS: usize = 100_000;

#[inline]
fn outb(port: u16, value: u8) {
    // SAFETY: Caller only targets standard COM1 I/O ports (0x3F8..=0x3FF).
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
    // SAFETY: Caller only targets standard COM1 I/O ports (0x3F8..=0x3FF).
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

pub fn init() {
    outb(COM1_BASE + 1, 0x00); // Disable UART interrupts.
    outb(COM1_BASE + 3, 0x80); // Enable DLAB to set baud rate divisor.
    outb(COM1_BASE + 0, 0x01); // Divisor low byte: 115200 baud.
    outb(COM1_BASE + 1, 0x00); // Divisor high byte.
    outb(COM1_BASE + 3, 0x03); // 8N1.
    outb(COM1_BASE + 2, 0xC7); // Enable and clear FIFO, 14-byte threshold.
    outb(COM1_BASE + 4, 0x0B); // DTR, RTS, OUT2.
}

pub fn write_byte(byte: u8) {
    for _ in 0..MAX_WAIT_SPINS {
        if (inb(COM1_BASE + 5) & 0x20) != 0 {
            outb(COM1_BASE, byte);
            return;
        }
    }
}

pub struct Serial;

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for &b in s.as_bytes() {
            if b == b'\n' {
                write_byte(b'\r');
            }
            write_byte(b);
        }
        Ok(())
    }
}
