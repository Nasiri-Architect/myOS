// kernel/src/irq.rs
//! IRQ-to-thread delivery supporting both IOAPIC lines and dynamically allocated MSI-X vectors.

use alloc::collections::VecDeque;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::arch::target::apic;
use crate::sync::SpinLock;
use crate::task::{self, Tid};

const MAX_IRQS: usize = 16; // Vectors 33..=47 -> IRQ indices 1..=15.
const MSI_FIRST_IRQ: u32 = 8; // Allocate MSI-X lines from indices 8..=15 (vectors 40..=47).

struct IrqSlot {
    pending: bool,
    is_msi: bool,
    waiters: VecDeque<Tid>,
}

struct IrqTable([IrqSlot; MAX_IRQS]);

static NEXT_MSI_IRQ: AtomicU32 = AtomicU32::new(MSI_FIRST_IRQ);
static IRQS: SpinLock<IrqTable> = SpinLock::new(IrqTable(
    [const {
        IrqSlot {
            pending: false,
            is_msi: false,
            waiters: VecDeque::new(),
        }
    }; MAX_IRQS],
));

/// Reserves an exclusive MSI-X IRQ line returning `(irq_num, apic_vector, msi_addr_lo)`.
pub fn allocate_msi_irq() -> Option<(u32, u8, u32)> {
    let irq_num = NEXT_MSI_IRQ.fetch_add(1, Ordering::Relaxed);
    if (irq_num as usize) >= MAX_IRQS {
        return None;
    }
    {
        let mut table = IRQS.lock();
        table.0[irq_num as usize].is_msi = true;
        table.0[irq_num as usize].pending = false;
    }
    let vector = apic::IRQ_VECTOR_BASE.saturating_add(irq_num as u8);
    // Standard x86_64 MSI message address targeting BSP LAPIC ID in physical mode.
    let msi_addr_lo = 0xFEE0_0000u32 | (apic::lapic_id() << 12);
    Some((irq_num, vector, msi_addr_lo))
}

pub fn handle_hardware_irq(irq_num: u32) -> Option<Tid> {
    let idx = irq_num as usize;
    if idx >= MAX_IRQS {
        return None;
    }
    let wake_tid = {
        let mut table = IRQS.lock();
        let slot = &mut table.0[idx];
        if !slot.is_msi {
            apic::mask_irq(irq_num);
        }
        if let Some(tid) = slot.waiters.pop_front() {
            Some(tid)
        } else {
            slot.pending = true;
            None
        }
    };
    if let Some(tid) = wake_tid {
        task::wake_thread(tid);
    }
    wake_tid
}

pub fn wait_irq(irq_num: u32) -> Result<(), ()> {
    let idx = irq_num as usize;
    if idx >= MAX_IRQS {
        return Err(());
    }
    let tid = task::current_tid();
    let should_block = {
        let mut table = IRQS.lock();
        let slot = &mut table.0[idx];
        if slot.pending {
            slot.pending = false;
            false
        } else {
            slot.waiters.push_back(tid);
            true
        }
    };
    if should_block {
        task::block_current_irq();
    }
    Ok(())
}

pub fn ack_irq(irq_num: u32) -> Result<(), ()> {
    let idx = irq_num as usize;
    if idx >= MAX_IRQS {
        return Err(());
    }
    let is_msi = IRQS.lock().0[idx].is_msi;
    if !is_msi {
        let vector = apic::IRQ_VECTOR_BASE.saturating_add(irq_num as u8);
        apic::unmask_irq(irq_num, vector, false, false);
    }
    Ok(())
}
