// boot/src/arch/x86_64/mod.rs
//! x86_64 bootloader architecture backend (page tables, GDT, handoff).

mod handoff;
mod paging;

use core::arch::asm;

use myos_abi::{FramebufferInfo, MemoryRegion, MemoryRegionKind};

use crate::elf::ParsedElf;

pub use handoff::jump_to_kernel;

pub struct BootMemoryLayout<'a> {
    pub kernel_phys_base: u64,
    pub stack_phys_base: u64,
    pub boot_info_phys: u64,
    pub gdt_phys: u64,
    pub regions_phys: u64,
    pub regions_size: u64,
    pub initramfs_phys: u64,
    pub initramfs_size: u64,
    pub pt_pool_phys: u64,
    pub pt_pool_pages: usize,
    pub acpi_rsdp_phys: u64,
    pub efi_runtime_services_phys: u64,
    pub fb: &'a mut FramebufferInfo,
    pub elf: &'a ParsedElf,
    pub regions: &'a [MemoryRegion],
    pub direct_map_filter: fn(MemoryRegionKind) -> bool,
}

pub struct HandoffState {
    pub pml4_phys: u64,
    pub gdtr_virt: u64,
}

pub fn prepare_handoff(layout: BootMemoryLayout<'_>) -> Result<HandoffState, &'static str> {
    let gdt_phys = layout.gdt_phys;
    let jump_fn_addr = jump_to_kernel as *const () as u64;
    let pml4_phys = paging::build_boot_page_tables(layout, jump_fn_addr)?;

    // SAFETY: `gdt_phys` points to a uniquely owned, zeroed 4 KiB LOADER_DATA page
    // allocated specifically for the bootstrap GDT and GDTR, and it is mapped in HHDM.
    let gdtr_virt = unsafe { handoff::write_boot_gdt(gdt_phys) };
    Ok(HandoffState {
        pml4_phys,
        gdtr_virt,
    })
}

pub fn halt_forever() -> ! {
    loop {
        // SAFETY: Halting the CPU with interrupts disabled on fatal boot error.
        unsafe {
            asm!("cli; hlt", options(nomem, nostack));
        }
    }
}
