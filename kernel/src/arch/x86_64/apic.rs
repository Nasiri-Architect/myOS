// kernel/src/arch/x86_64/apic.rs
//! Local APIC (xAPIC MMIO) + IOAPIC setup, 8259 PIC masking, and PIT-ch2 timer calibration.
//!
//! Uses xAPIC MMIO rather than x2APIC so both QEMU `qemu64` and 10-15 year old real
//! x86_64 hardware work uniformly.

use core::arch::asm;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use myos_abi::{KERNEL_MMIO_VIRT_BASE, PAGE_SIZE};

use crate::acpi::MadtInfo;
use crate::arch::PageFlags;
use crate::arch::x86_64::paging;

pub const TIMER_VECTOR: u8 = 0x20;
pub const SPURIOUS_VECTOR: u8 = 0xFF;
pub const IRQ_VECTOR_BASE: u8 = 0x20;

const LAPIC_VIRT: u64 = KERNEL_MMIO_VIRT_BASE;
const IOAPIC_VIRT: u64 = KERNEL_MMIO_VIRT_BASE + PAGE_SIZE;

const LAPIC_ID: u32 = 0x020;
const LAPIC_EOI: u32 = 0x0B0;
const LAPIC_SVR: u32 = 0x0F0;
const LAPIC_LVT_TIMER: u32 = 0x320;
const LAPIC_TIMER_INIT: u32 = 0x380;
const LAPIC_TIMER_CURR: u32 = 0x390;
const LAPIC_TIMER_DIV: u32 = 0x3E0;

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

const PIT_FREQ_HZ: u64 = 1_193_182;
const CALIBRATION_MS: u64 = 10;

static TSC_KHZ: AtomicU64 = AtomicU64::new(0);
static LAPIC_TICKS_PER_MS: AtomicU64 = AtomicU64::new(0);
static IOAPIC_BASE_VIRT: AtomicU64 = AtomicU64::new(0);
static IOAPIC_GSI_BASE: AtomicU64 = AtomicU64::new(0);

#[inline]
fn outb(port: u16, value: u8) {
    // SAFETY: Used strictly for masking the 8259 PIC and calibrating via PIT channel 2.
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
    let val: u8;
    // SAFETY: Used strictly for PIT channel 2 gate polling during early boot calibration.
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
fn lapic_read(reg: u32) -> u32 {
    // SAFETY: LAPIC MMIO page is mapped uncached RW at `LAPIC_VIRT`.
    unsafe { ptr::read_volatile((LAPIC_VIRT + u64::from(reg)) as *const u32) }
}

#[inline]
fn lapic_write(reg: u32, val: u32) {
    // SAFETY: LAPIC MMIO page is mapped uncached RW at `LAPIC_VIRT`.
    unsafe { ptr::write_volatile((LAPIC_VIRT + u64::from(reg)) as *mut u32, val) }
}

fn ioapic_write(reg: u32, val: u32) {
    let base = IOAPIC_BASE_VIRT.load(Ordering::Relaxed);
    if base == 0 {
        return;
    }
    // SAFETY: IOAPIC MMIO page is mapped uncached RW at `base`.
    unsafe {
        ptr::write_volatile(base as *mut u32, reg);
        ptr::write_volatile((base + 0x10) as *mut u32, val);
    }
}

fn ioapic_read(reg: u32) -> u32 {
    let base = IOAPIC_BASE_VIRT.load(Ordering::Relaxed);
    if base == 0 {
        return 0;
    }
    // SAFETY: IOAPIC MMIO page is mapped uncached RW at `base`.
    unsafe {
        ptr::write_volatile(base as *mut u32, reg);
        ptr::read_volatile((base + 0x10) as *const u32)
    }
}

/// Remaps and masks the legacy dual 8259 PIC so IOAPIC owns all external IRQs without
/// legacy vectors colliding with CPU exceptions (0x08..=0x0F).
fn disable_legacy_pic() {
    outb(PIC1_CMD, 0x11);
    outb(PIC2_CMD, 0x11);
    outb(PIC1_DATA, 0x20);
    outb(PIC2_DATA, 0x28);
    outb(PIC1_DATA, 0x04);
    outb(PIC2_DATA, 0x02);
    outb(PIC1_DATA, 0x01);
    outb(PIC2_DATA, 0x01);
    outb(PIC1_DATA, 0xFF);
    outb(PIC2_DATA, 0xFF);
}

fn calibrate_timers_10ms() -> (u64, u64) {
    let divisor = (PIT_FREQ_HZ * CALIBRATION_MS / 1000) as u16;

    // Disable speaker output and pulse gate low -> high after loading counter.
    let gate_off = inb(0x61) & 0xFC;
    outb(0x61, gate_off);
    outb(0x43, 0xB0); // Channel 2, lobyte/hibyte, mode 0 (one-shot), binary.
    outb(0x42, (divisor & 0xFF) as u8);
    outb(0x42, (divisor >> 8) as u8);

    lapic_write(LAPIC_TIMER_DIV, 0x3); // Divide by 16.
    lapic_write(LAPIC_LVT_TIMER, (1 << 16) | u32::from(TIMER_VECTOR)); // Masked during calibration.
    lapic_write(LAPIC_TIMER_INIT, u32::MAX);

    let tsc_start = unsafe { core::arch::x86_64::_rdtsc() };
    outb(0x61, gate_off | 0x01); // Start PIT channel 2 countdown.

    let mut spins = 0u64;
    while (inb(0x61) & 0x20) == 0 {
        spins += 1;
        if spins > 50_000_000 {
            break;
        }
    }

    let tsc_end = unsafe { core::arch::x86_64::_rdtsc() };
    let lapic_rem = lapic_read(LAPIC_TIMER_CURR);
    lapic_write(LAPIC_TIMER_INIT, 0);

    let tsc_delta = tsc_end.saturating_sub(tsc_start);
    let lapic_elapsed = u64::from(u32::MAX.saturating_sub(lapic_rem));

    let tsc_khz = (tsc_delta / CALIBRATION_MS).max(1_000);
    let lapic_per_ms = (lapic_elapsed / CALIBRATION_MS).max(10_000);
    (tsc_khz, lapic_per_ms)
}

pub fn init(madt: &MadtInfo) {
    disable_legacy_pic();

    let device_flags = PageFlags::new(PageFlags::WRITABLE | PageFlags::DEVICE);
    let lapic_phys = madt.lapic_phys & !(PAGE_SIZE - 1);
    paging::map_kernel_4k(LAPIC_VIRT, lapic_phys, device_flags)
        .expect("Failed to map LAPIC MMIO page");

    // Enable LAPIC and configure spurious interrupt vector.
    lapic_write(LAPIC_SVR, (1 << 8) | u32::from(SPURIOUS_VECTOR));

    if madt.ioapic_phys != 0 {
        let ioapic_phys = madt.ioapic_phys & !(PAGE_SIZE - 1);
        paging::map_kernel_4k(IOAPIC_VIRT, ioapic_phys, device_flags)
            .expect("Failed to map IOAPIC MMIO page");
        IOAPIC_BASE_VIRT.store(IOAPIC_VIRT, Ordering::Relaxed);
        IOAPIC_GSI_BASE.store(u64::from(madt.ioapic_gsi_base), Ordering::Relaxed);

        let max_redir = ((ioapic_read(0x01) >> 16) & 0xFF) + 1;
        // Mask every IOAPIC redirection entry until a user service explicitly claims an IRQ.
        for gsi in 0..max_redir {
            let reg = 0x10 + gsi * 2;
            ioapic_write(reg, 1 << 16);
            ioapic_write(reg + 1, 0);
        }
    }

    let (tsc_khz, lapic_per_ms) = calibrate_timers_10ms();
    TSC_KHZ.store(tsc_khz, Ordering::Relaxed);
    LAPIC_TICKS_PER_MS.store(lapic_per_ms, Ordering::Relaxed);

    // Start periodic timer at 100 Hz (10 ms slice quantum).
    let init_count = (lapic_per_ms.saturating_mul(10)).min(u32::MAX as u64) as u32;
    lapic_write(LAPIC_TIMER_DIV, 0x3);
    lapic_write(LAPIC_LVT_TIMER, (1 << 17) | u32::from(TIMER_VECTOR)); // Periodic mode.
    lapic_write(LAPIC_TIMER_INIT, init_count);
}

#[inline]
pub fn eoi() {
    lapic_write(LAPIC_EOI, 0);
}

pub fn lapic_id() -> u32 {
    lapic_read(LAPIC_ID) >> 24
}

pub fn tsc_khz() -> u64 {
    TSC_KHZ.load(Ordering::Relaxed)
}

pub fn lapic_ticks_per_ms() -> u64 {
    LAPIC_TICKS_PER_MS.load(Ordering::Relaxed)
}

/// Routes a GSI line through the IOAPIC to this BSP LAPIC.
pub fn unmask_irq(gsi: u32, vector: u8, active_low: bool, level_triggered: bool) {
    let base = IOAPIC_GSI_BASE.load(Ordering::Relaxed) as u32;
    if gsi < base {
        return;
    }
    let idx = gsi - base;
    let reg = 0x10 + idx * 2;
    let mut low = u32::from(vector);
    if active_low {
        low |= 1 << 13;
    }
    if level_triggered {
        low |= 1 << 15;
    }
    let high = lapic_id() << 24;
    ioapic_write(reg + 1, high);
    ioapic_write(reg, low);
}

pub fn mask_irq(gsi: u32) {
    let base = IOAPIC_GSI_BASE.load(Ordering::Relaxed) as u32;
    if gsi < base {
        return;
    }
    let idx = gsi - base;
    let reg = 0x10 + idx * 2;
    let cur = ioapic_read(reg);
    ioapic_write(reg, cur | (1 << 16));
}
