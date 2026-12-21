// kernel/src/arch/x86_64/paging.rs
//! 4-level x86_64 page table manager with W^X enforcement and per-process isolation.

use alloc::vec::Vec;
use core::arch::asm;
use core::ptr;

use myos_abi::{HHDM_OFFSET, PAGE_SIZE, USER_SPACE_MAX};

use crate::arch::PageFlags;
use crate::mm::frame;
use crate::sync::SpinLock;

const ENTRIES_PER_TABLE: usize = 512;
const PHYS_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;
const PAGE_2M: u64 = 2 * 1024 * 1024;

const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_USER: u64 = 1 << 2;
const PTE_WRITE_THROUGH: u64 = 1 << 3;
const PTE_CACHE_DISABLE: u64 = 1 << 4;
const PTE_HUGE: u64 = 1 << 7;
const PTE_NO_EXECUTE: u64 = 1 << 63;

static KERNEL_PML4_PHYS: SpinLock<u64> = SpinLock::new(0);

#[repr(C, align(4096))]
struct PageTable {
    entries: [u64; ENTRIES_PER_TABLE],
}

#[inline]
pub fn read_cr3() -> u64 {
    let val: u64;
    // SAFETY: Reading CR3 in Ring 0 is always valid.
    unsafe {
        asm!("mov {}, cr3", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val & PHYS_ADDR_MASK
}

#[inline]
pub fn write_cr3(pml4_phys: u64) {
    // SAFETY: Caller supplies a valid 4 KiB-aligned PML4 containing the shared kernel
    // higher-half entries (`256..512`).
    unsafe {
        asm!("mov cr3, {}", in(reg) pml4_phys & PHYS_ADDR_MASK, options(nostack, preserves_flags));
    }
}

#[inline]
pub fn invlpg(virt: u64) {
    // SAFETY: Invalidating a TLB entry in Ring 0 never corrupts memory.
    unsafe {
        asm!("invlpg [{}]", in(reg) virt, options(nostack, preserves_flags));
    }
}

#[inline]
fn table_mut(phys: u64) -> &'static mut PageTable {
    // SAFETY: All page table frames reside in HHDM-mapped physical RAM.
    unsafe { &mut *((HHDM_OFFSET + (phys & PHYS_ADDR_MASK)) as *mut PageTable) }
}

#[inline]
fn table_ref(phys: u64) -> &'static PageTable {
    // SAFETY: All page table frames reside in HHDM-mapped physical RAM.
    unsafe { &*((HHDM_OFFSET + (phys & PHYS_ADDR_MASK)) as *const PageTable) }
}

fn flags_to_pte(flags: PageFlags) -> u64 {
    let mut pte = PTE_PRESENT;
    if flags.has(PageFlags::WRITABLE) {
        pte |= PTE_WRITABLE;
    }
    if flags.has(PageFlags::USER) {
        pte |= PTE_USER;
    }
    if !flags.has(PageFlags::EXECUTABLE) {
        pte |= PTE_NO_EXECUTE;
    }
    if flags.has(PageFlags::DEVICE) {
        pte |= PTE_CACHE_DISABLE | PTE_WRITE_THROUGH;
    } else if flags.has(PageFlags::WRITE_THROUGH) {
        pte |= PTE_WRITE_THROUGH;
    }
    pte
}

/// Adopts a clean kernel master PML4 copying only higher-half entries (`256..512`) and
/// discarding the bootloader's temporary lower-half identity map so null dereferences
/// fault immediately in both Ring 0 and Ring 3.
pub fn init_kernel_master_pml4() -> u64 {
    let old_pml4_phys = read_cr3();
    let new_pml4_phys = frame::alloc_zeroed_frame().expect("OOM allocating master PML4");

    {
        let old = table_ref(old_pml4_phys);
        let new = table_mut(new_pml4_phys);
        for i in 256..ENTRIES_PER_TABLE {
            new.entries[i] = old.entries[i] & !PTE_USER;
        }
    }

    *KERNEL_PML4_PHYS.lock() = new_pml4_phys;
    write_cr3(new_pml4_phys);
    new_pml4_phys
}

pub fn kernel_master_pml4() -> u64 {
    *KERNEL_PML4_PHYS.lock()
}

fn ensure_next_table(table_phys: u64, index: usize, user_accessible: bool) -> Result<u64, ()> {
    let table = table_mut(table_phys);
    let entry = table.entries[index];
    if (entry & PTE_PRESENT) != 0 {
        if (entry & PTE_HUGE) != 0 {
            return Err(());
        }
        if user_accessible && (entry & PTE_USER) == 0 {
            table.entries[index] = entry | PTE_USER;
        }
        return Ok(entry & PHYS_ADDR_MASK);
    }

    let next_phys = frame::alloc_zeroed_frame().ok_or(())?;
    let mut flags = PTE_PRESENT | PTE_WRITABLE;
    if user_accessible {
        flags |= PTE_USER;
    }
    table.entries[index] = next_phys | flags;
    Ok(next_phys)
}

pub fn map_4k(pml4_phys: u64, virt: u64, phys: u64, flags: PageFlags) -> Result<(), ()> {
    if (virt & (PAGE_SIZE - 1)) != 0 || (phys & (PAGE_SIZE - 1)) != 0 {
        return Err(());
    }
    if flags.has(PageFlags::WRITABLE) && flags.has(PageFlags::EXECUTABLE) {
        return Err(());
    }
    let user = flags.has(PageFlags::USER);
    if user && (virt == 0 || virt >= USER_SPACE_MAX) {
        return Err(());
    }

    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx = ((virt >> 21) & 0x1FF) as usize;
    let pt_idx = ((virt >> 12) & 0x1FF) as usize;

    let pdpt = ensure_next_table(pml4_phys, pml4_idx, user)?;
    let pd = ensure_next_table(pdpt, pdpt_idx, user)?;
    let pt = ensure_next_table(pd, pd_idx, user)?;

    let pt_table = table_mut(pt);
    if (pt_table.entries[pt_idx] & PTE_PRESENT) != 0 {
        return Err(());
    }
    pt_table.entries[pt_idx] = (phys & PHYS_ADDR_MASK) | flags_to_pte(flags);
    if read_cr3() == (pml4_phys & PHYS_ADDR_MASK) {
        invlpg(virt);
    }
    Ok(())
}

pub fn map_kernel_4k(virt: u64, phys: u64, flags: PageFlags) -> Result<(), ()> {
    if virt < HHDM_OFFSET || flags.has(PageFlags::USER) {
        return Err(());
    }
    let master = kernel_master_pml4();
    map_4k(master, virt, phys, flags)
}

pub fn unmap_4k(pml4_phys: u64, virt: u64) -> Option<u64> {
    if (virt & (PAGE_SIZE - 1)) != 0 {
        return None;
    }
    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx = ((virt >> 21) & 0x1FF) as usize;
    let pt_idx = ((virt >> 12) & 0x1FF) as usize;

    let pml4_e = table_ref(pml4_phys).entries[pml4_idx];
    if (pml4_e & PTE_PRESENT) == 0 {
        return None;
    }
    let pdpt_e = table_ref(pml4_e).entries[pdpt_idx];
    if (pdpt_e & PTE_PRESENT) == 0 || (pdpt_e & PTE_HUGE) != 0 {
        return None;
    }
    let pd_e = table_ref(pdpt_e).entries[pd_idx];
    if (pd_e & PTE_PRESENT) == 0 || (pd_e & PTE_HUGE) != 0 {
        return None;
    }
    let pt_table = table_mut(pd_e);
    let entry = pt_table.entries[pt_idx];
    if (entry & PTE_PRESENT) == 0 {
        return None;
    }
    pt_table.entries[pt_idx] = 0;
    if read_cr3() == (pml4_phys & PHYS_ADDR_MASK) {
        invlpg(virt);
    }
    Some(entry & PHYS_ADDR_MASK)
}

pub fn translate(pml4_phys: u64, virt: u64) -> Option<(u64, u64)> {
    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx = ((virt >> 21) & 0x1FF) as usize;
    let pt_idx = ((virt >> 12) & 0x1FF) as usize;

    let pml4_e = table_ref(pml4_phys).entries[pml4_idx];
    if (pml4_e & PTE_PRESENT) == 0 {
        return None;
    }
    let pdpt_e = table_ref(pml4_e).entries[pdpt_idx];
    if (pdpt_e & PTE_PRESENT) == 0 {
        return None;
    }
    if (pdpt_e & PTE_HUGE) != 0 {
        return Some(((pdpt_e & 0x000F_FFFF_C000_0000) | (virt & 0x3FFF_FFFF), pdpt_e));
    }
    let pd_e = table_ref(pdpt_e).entries[pd_idx];
    if (pd_e & PTE_PRESENT) == 0 {
        return None;
    }
    if (pd_e & PTE_HUGE) != 0 {
        return Some(((pd_e & PHYS_ADDR_MASK) | (virt & (PAGE_2M - 1)), pd_e));
    }
    let pt_e = table_ref(pd_e).entries[pt_idx];
    if (pt_e & PTE_PRESENT) == 0 {
        return None;
    }
    Some(((pt_e & PHYS_ADDR_MASK) | (virt & (PAGE_SIZE - 1)), pt_e))
}

pub fn validate_user_range(pml4_phys: u64, user_va: u64, len: usize, require_write: bool) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = user_va.checked_add(len as u64) else {
        return false;
    };
    if user_va == 0 || end > USER_SPACE_MAX {
        return false;
    }
    let mut page = user_va & !(PAGE_SIZE - 1);
    while page < end {
        let Some((_, pte)) = translate(pml4_phys, page) else {
            return false;
        };
        if (pte & PTE_USER) == 0 {
            return false;
        }
        if require_write && (pte & PTE_WRITABLE) == 0 {
            return false;
        }
        page = page.saturating_add(PAGE_SIZE);
    }
    true
}

pub fn create_user_pml4() -> Option<u64> {
    let master_phys = kernel_master_pml4();
    let pml4_phys = frame::alloc_zeroed_frame()?;
    let master = table_ref(master_phys);
    let user = table_mut(pml4_phys);
    for i in 256..ENTRIES_PER_TABLE {
        user.entries[i] = master.entries[i];
    }
    Some(pml4_phys)
}

/// Frees all user-half page-table structures (`PML4[0..256]`) without freeing kernel
/// tables or shared physical frames. Uses heap storage to keep kernel stack usage tiny.
pub fn free_user_page_tables(pml4_phys: u64) {
    if pml4_phys == 0 || pml4_phys == kernel_master_pml4() {
        return;
    }
    let mut pdpts = Vec::new();
    {
        let pml4 = table_ref(pml4_phys);
        for i in 0..256 {
            let e = pml4.entries[i];
            if (e & PTE_PRESENT) != 0 {
                pdpts.push(e & PHYS_ADDR_MASK);
            }
        }
    }
    for pdpt_phys in pdpts {
        let pdpt = table_ref(pdpt_phys);
        for i in 0..ENTRIES_PER_TABLE {
            let pdpt_e = pdpt.entries[i];
            if (pdpt_e & PTE_PRESENT) == 0 || (pdpt_e & PTE_HUGE) != 0 {
                continue;
            }
            let pd_phys = pdpt_e & PHYS_ADDR_MASK;
            let pd = table_ref(pd_phys);
            for j in 0..ENTRIES_PER_TABLE {
                let pd_e = pd.entries[j];
                if (pd_e & PTE_PRESENT) == 0 || (pd_e & PTE_HUGE) != 0 {
                    continue;
                }
                let pt_phys = pd_e & PHYS_ADDR_MASK;
                frame::free_frame(pt_phys);
            }
            frame::free_frame(pd_phys);
        }
        frame::free_frame(pdpt_phys);
    }
    frame::free_frame(pml4_phys);
}

pub fn zero_frame_hhdm(phys: u64) {
    // SAFETY: Physical frame is valid and mapped inside HHDM.
    unsafe {
        ptr::write_bytes((HHDM_OFFSET + phys) as *mut u8, 0, PAGE_SIZE as usize);
    }
}
