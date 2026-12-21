// kernel/src/mm/paging.rs
//! Architecture-independent address space handle wrapping the paging HAL.

use crate::arch::PageFlags;
use crate::arch::target::paging as arch_paging;

pub struct AddressSpace {
    pml4_phys: u64,
    is_kernel: bool,
}

impl AddressSpace {
    pub fn new_user() -> Option<Self> {
        let pml4_phys = arch_paging::create_user_pml4()?;
        Some(Self {
            pml4_phys,
            is_kernel: false,
        })
    }

    pub fn kernel_ref() -> Self {
        Self {
            pml4_phys: arch_paging::kernel_master_pml4(),
            is_kernel: true,
        }
    }

    #[inline]
    pub fn root_phys(&self) -> u64 {
        self.pml4_phys
    }

    pub fn activate(&self) {
        if arch_paging::read_cr3() != self.pml4_phys {
            arch_paging::write_cr3(self.pml4_phys);
        }
    }

    pub fn map_4k(&self, virt: u64, phys: u64, flags: PageFlags) -> Result<(), ()> {
        arch_paging::map_4k(self.pml4_phys, virt, phys, flags)
    }

    pub fn unmap_4k(&self, virt: u64) -> Option<u64> {
        arch_paging::unmap_4k(self.pml4_phys, virt)
    }

    pub fn validate_user_range(&self, user_va: u64, len: usize, require_write: bool) -> bool {
        arch_paging::validate_user_range(self.pml4_phys, user_va, len, require_write)
    }
}

impl Drop for AddressSpace {
    fn drop(&mut self) {
        if !self.is_kernel && self.pml4_phys != 0 {
            if arch_paging::read_cr3() == self.pml4_phys {
                arch_paging::write_cr3(arch_paging::kernel_master_pml4());
            }
            arch_paging::free_user_page_tables(self.pml4_phys);
        }
    }
}
