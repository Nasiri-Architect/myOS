// boot/src/arch/x86_64/paging.rs
//! Minimal 4-level x86_64 page table builder for the bootloader-to-kernel transition.

use core::arch::asm;
use core::arch::x86_64::__cpuid;
use core::ptr;

use myos_abi::{
    FRAMEBUFFER_VIRT_BASE, HHDM_OFFSET, KERNEL_STACK_PAGES, KERNEL_STACK_TOP_VIRT, PAGE_SIZE,
};

use super::BootMemoryLayout;

const PAGE_2M: u64 = 2 * 1024 * 1024;
const ENTRIES_PER_TABLE: usize = 512;
const PHYS_ADDR_MASK: u64 = 0x000F_FFFF_FFFF_F000;

const PTE_PRESENT: u64 = 1 << 0;
const PTE_WRITABLE: u64 = 1 << 1;
const PTE_WRITE_THROUGH: u64 = 1 << 3;
const PTE_HUGE_PAGE: u64 = 1 << 7;
const PTE_NO_EXECUTE: u64 = 1 << 63;

const MSR_IA32_EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const CR0_WP: u64 = 1 << 16;

#[repr(C, align(4096))]
struct PageTable {
    entries: [u64; ENTRIES_PER_TABLE],
}

struct PageTablePool {
    base_phys: u64,
    total_pages: usize,
    used_pages: usize,
}

impl PageTablePool {
    fn alloc_table(&mut self) -> Result<u64, &'static str> {
        if self.used_pages >= self.total_pages {
            return Err("Bootloader page-table pool exhausted");
        }
        let phys = self
            .base_phys
            .checked_add((self.used_pages as u64) * PAGE_SIZE)
            .ok_or("Page-table pool physical address overflow")?;
        self.used_pages += 1;
        // SAFETY: Pool pages reside in identity-mapped LOADER_DATA memory and are handed
        // out at most once.
        unsafe {
            ptr::write_bytes(phys as *mut u8, 0, PAGE_SIZE as usize);
        }
        Ok(phys)
    }
}

const fn align_down(val: u64, align: u64) -> u64 {
    val & !(align - 1)
}

const fn align_up(val: u64, align: u64) -> u64 {
    val.saturating_add(align - 1) & !(align - 1)
}

fn enable_cpu_features() -> bool {
    let max_ext = __cpuid(0x8000_0000).eax;
    let nx_supported = if max_ext >= 0x8000_0001 {
        (__cpuid(0x8000_0001).edx & (1 << 20)) != 0
    } else {
        false
    };

    if nx_supported {
        let low: u32;
        let high: u32;
        // SAFETY: `IA32_EFER` is architectural on all x86_64 CPUs in Ring 0.
        unsafe {
            asm!(
                "rdmsr",
                in("ecx") MSR_IA32_EFER,
                out("eax") low,
                out("edx") high,
                options(nomem, nostack, preserves_flags),
            );
        }
        let efer = (u64::from(high) << 32) | u64::from(low) | EFER_NXE;
        // SAFETY: CPUID confirmed NXE support above.
        unsafe {
            asm!(
                "wrmsr",
                in("ecx") MSR_IA32_EFER,
                in("eax") efer as u32,
                in("edx") (efer >> 32) as u32,
                options(nomem, nostack, preserves_flags),
            );
        }
    }

    let cr0: u64;
    // SAFETY: Enabling CR0.WP enforces W^X read-only protection in Ring 0.
    unsafe {
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        asm!("mov cr0, {}", in(reg) cr0 | CR0_WP, options(nomem, nostack, preserves_flags));
    }

    nx_supported
}

fn ensure_next_table(
    pool: &mut PageTablePool,
    table_phys: u64,
    index: usize,
) -> Result<u64, &'static str> {
    // SAFETY: `table_phys` is a valid, 4 KiB aligned table in identity-mapped pool RAM.
    let table = unsafe { &mut *(table_phys as *mut PageTable) };
    let entry = table.entries[index];
    if (entry & PTE_PRESENT) != 0 {
        if (entry & PTE_HUGE_PAGE) != 0 {
            return Err("Encountered unexpected 2 MiB huge page while descending table");
        }
        return Ok(entry & PHYS_ADDR_MASK);
    }

    let next_phys = pool.alloc_table()?;
    table.entries[index] = next_phys | PTE_PRESENT | PTE_WRITABLE;
    Ok(next_phys)
}

fn map_2m(
    pool: &mut PageTablePool,
    pml4_phys: u64,
    virt: u64,
    phys: u64,
    flags: u64,
) -> Result<(), &'static str> {
    if (virt & (PAGE_2M - 1)) != 0 || (phys & (PAGE_2M - 1)) != 0 {
        return Err("Unaligned 2 MiB page mapping");
    }

    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx = ((virt >> 21) & 0x1FF) as usize;

    let pdpt_phys = ensure_next_table(pool, pml4_phys, pml4_idx)?;
    let pd_phys = ensure_next_table(pool, pdpt_phys, pdpt_idx)?;

    // SAFETY: `pd_phys` points to a valid Page Directory in identity-mapped pool RAM.
    let pd = unsafe { &mut *(pd_phys as *mut PageTable) };
    if (pd.entries[pd_idx] & PTE_PRESENT) != 0 {
        let existing_phys = pd.entries[pd_idx] & PHYS_ADDR_MASK;
        if (pd.entries[pd_idx] & PTE_HUGE_PAGE) != 0 && existing_phys == phys {
            return Ok(());
        }
        return Err("Conflicting existing 2 MiB page directory entry");
    }

    pd.entries[pd_idx] = (phys & PHYS_ADDR_MASK) | flags | PTE_PRESENT | PTE_HUGE_PAGE;
    Ok(())
}

fn map_4k(
    pool: &mut PageTablePool,
    pml4_phys: u64,
    virt: u64,
    phys: u64,
    flags: u64,
) -> Result<(), &'static str> {
    if (virt & (PAGE_SIZE - 1)) != 0 || (phys & (PAGE_SIZE - 1)) != 0 {
        return Err("Unaligned 4 KiB page mapping");
    }

    let pml4_idx = ((virt >> 39) & 0x1FF) as usize;
    let pdpt_idx = ((virt >> 30) & 0x1FF) as usize;
    let pd_idx = ((virt >> 21) & 0x1FF) as usize;
    let pt_idx = ((virt >> 12) & 0x1FF) as usize;

    let pdpt_phys = ensure_next_table(pool, pml4_phys, pml4_idx)?;
    let pd_phys = ensure_next_table(pool, pdpt_phys, pdpt_idx)?;
    let pt_phys = ensure_next_table(pool, pd_phys, pd_idx)?;

    // SAFETY: `pt_phys` points to a valid Page Table in identity-mapped pool RAM.
    let pt = unsafe { &mut *(pt_phys as *mut PageTable) };
    if (pt.entries[pt_idx] & PTE_PRESENT) != 0 {
        return Err("Duplicate 4 KiB virtual page mapping");
    }

    pt.entries[pt_idx] = (phys & PHYS_ADDR_MASK) | flags | PTE_PRESENT;
    Ok(())
}

fn map_range_2m_both(
    pool: &mut PageTablePool,
    pml4_phys: u64,
    start_phys: u64,
    end_phys: u64,
    nx_flag: u64,
) -> Result<(), &'static str> {
    let aligned_start = align_down(start_phys, PAGE_2M);
    let aligned_end = align_up(end_phys, PAGE_2M);
    let mut phys = aligned_start;
    while phys < aligned_end {
        map_2m(pool, pml4_phys, phys, phys, PTE_WRITABLE)?;
        map_2m(
            pool,
            pml4_phys,
            HHDM_OFFSET.checked_add(phys).ok_or("HHDM overflow")?,
            phys,
            PTE_WRITABLE | nx_flag,
        )?;
        phys = phys.checked_add(PAGE_2M).ok_or("Physical range overflow")?;
    }
    Ok(())
}

pub fn build_boot_page_tables(
    layout: BootMemoryLayout<'_>,
    jump_fn_addr: u64,
) -> Result<u64, &'static str> {
    let nx_supported = enable_cpu_features();
    let nx_flag = if nx_supported { PTE_NO_EXECUTE } else { 0 };

    let mut pool = PageTablePool {
        base_phys: layout.pt_pool_phys,
        total_pages: layout.pt_pool_pages,
        used_pages: 0,
    };
    let pml4_phys = pool.alloc_table()?;

    // Direct-map and identity-map RAM, loader, ACPI, and runtime regions only;
    // skip huge firmware Reserved/MMIO holes (e.g., QEMU q35's 12 GiB Reserved block).
    for region in layout.regions {
        if (layout.direct_map_filter)(region.kind) && region.page_count > 0 {
            map_range_2m_both(
                &mut pool,
                pml4_phys,
                region.phys_start,
                region.phys_end(),
                nx_flag,
            )?;
        }
    }

    let kernel_span = layout
        .elf
        .max_page
        .checked_sub(layout.elf.min_page)
        .ok_or("Kernel span underflow")?;
    let explicit_ranges = [
        (layout.kernel_phys_base, layout.kernel_phys_base + kernel_span),
        (
            layout.stack_phys_base,
            layout.stack_phys_base + KERNEL_STACK_PAGES * PAGE_SIZE,
        ),
        (layout.boot_info_phys, layout.boot_info_phys + PAGE_SIZE),
        (layout.gdt_phys, layout.gdt_phys + PAGE_SIZE),
        (layout.regions_phys, layout.regions_phys + layout.regions_size),
        (
            layout.pt_pool_phys,
            layout.pt_pool_phys + (layout.pt_pool_pages as u64) * PAGE_SIZE,
        ),
        (jump_fn_addr, jump_fn_addr + PAGE_SIZE),
    ];
    for (start, end) in explicit_ranges {
        map_range_2m_both(&mut pool, pml4_phys, start, end, nx_flag)?;
    }

    if layout.initramfs_phys != 0 && layout.initramfs_size > 0 {
        map_range_2m_both(
            &mut pool,
            pml4_phys,
            layout.initramfs_phys,
            layout.initramfs_phys + layout.initramfs_size,
            nx_flag,
        )?;
    }
    if layout.acpi_rsdp_phys != 0 {
        map_range_2m_both(
            &mut pool,
            pml4_phys,
            layout.acpi_rsdp_phys,
            layout.acpi_rsdp_phys + PAGE_SIZE,
            nx_flag,
        )?;
    }
    if layout.efi_runtime_services_phys != 0 {
        map_range_2m_both(
            &mut pool,
            pml4_phys,
            layout.efi_runtime_services_phys,
            layout.efi_runtime_services_phys + PAGE_SIZE,
            nx_flag,
        )?;
    }

    // Kernel PT_LOAD segments with strict W^X on 4 KiB pages.
    for seg in layout.elf.active_segments() {
        let mut flags = 0u64;
        if seg.is_writable() {
            flags |= PTE_WRITABLE;
        }
        if !seg.is_executable() {
            flags |= nx_flag;
        }

        let mut virt = seg.page_start();
        let end_virt = seg.page_end();
        while virt < end_virt {
            let offset = virt - layout.elf.min_page;
            let phys = layout
                .kernel_phys_base
                .checked_add(offset)
                .ok_or("Kernel phys mapping overflow")?;
            map_4k(&mut pool, pml4_phys, virt, phys, flags)?;
            virt = virt.checked_add(PAGE_SIZE).ok_or("Kernel virt overflow")?;
        }
    }

    // Initial kernel stack with an unmapped guard page directly beneath it.
    let stack_bottom_virt = KERNEL_STACK_TOP_VIRT - KERNEL_STACK_PAGES * PAGE_SIZE;
    for i in 0..KERNEL_STACK_PAGES {
        let virt = stack_bottom_virt + i * PAGE_SIZE;
        let phys = layout.stack_phys_base + i * PAGE_SIZE;
        map_4k(&mut pool, pml4_phys, virt, phys, PTE_WRITABLE | nx_flag)?;
    }

    if layout.fb.phys_base != 0 && layout.fb.size > 0 {
        let fb_phys_start = align_down(layout.fb.phys_base, PAGE_SIZE);
        let fb_page_offset = layout.fb.phys_base - fb_phys_start;
        let fb_map_size = align_up(
            layout
                .fb
                .size
                .checked_add(fb_page_offset)
                .ok_or("Framebuffer size overflow")?,
            PAGE_SIZE,
        );
        let mut offset = 0u64;
        while offset < fb_map_size {
            map_4k(
                &mut pool,
                pml4_phys,
                FRAMEBUFFER_VIRT_BASE + offset,
                fb_phys_start + offset,
                PTE_WRITABLE | PTE_WRITE_THROUGH | nx_flag,
            )?;
            offset += PAGE_SIZE;
        }
        layout.fb.virt_base = FRAMEBUFFER_VIRT_BASE + fb_page_offset;
    }

    Ok(pml4_phys)
}
