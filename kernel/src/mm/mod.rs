// kernel/src/mm/mod.rs
//! Kernel memory management facade (frame allocator, heap, address spaces).

pub mod frame;
pub mod heap;
pub mod paging;

use myos_abi::BootInfo;

use crate::kprintln;

pub fn init(info: &BootInfo) {
    // SAFETY: `info.validate()` succeeded in `kmain`.
    let regions = unsafe { info.memory_regions() };
    let stats = frame::init(regions, info.initramfs_phys, info.initramfs_size);
    kprintln!(
        "[mm] Frame allocator ready: {} free frames ({} MiB usable)",
        stats.free_frames,
        (stats.free_frames * 4096) / (1024 * 1024)
    );

    let master_pml4 = crate::arch::target::paging::init_kernel_master_pml4();
    kprintln!(
        "[mm] Adopted kernel master PML4 at phys={:#x} (lower identity map dropped)",
        master_pml4
    );

    let heap_bytes = heap::init();
    kprintln!("[mm] Kernel heap ready: {} KiB mapped", heap_bytes / 1024);
}
