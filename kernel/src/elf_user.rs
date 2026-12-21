// kernel/src/elf_user.rs
//! Strict W^X ELF64 loader for user-space binaries mapped strictly below `USER_SPACE_MAX`.

use alloc::vec::Vec;
use core::ptr;

use myos_abi::{HHDM_OFFSET, PAGE_SIZE, USER_SPACE_MAX};

use crate::arch::PageFlags;
use crate::mm::frame;
use crate::mm::paging::AddressSpace;

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELF_CLASS_64: u8 = 2;
const ELF_DATA_LE: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;
const PF_X: u32 = 1;
const PF_W: u32 = 2;

fn read_u16(data: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(off..off + 2)?.try_into().ok()?))
}

fn read_u32(data: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(off..off + 4)?.try_into().ok()?))
}

fn read_u64(data: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(off..off + 8)?.try_into().ok()?))
}

pub struct LoadedUserElf {
    pub entry_va: u64,
    pub private_frames: Vec<u64>,
}

/// Loads a static ELF64 executable into `space`, tracking allocated physical frames so
/// terminating the process returns every byte of its private memory to the allocator.
pub fn load_into_address_space(elf_bytes: &[u8], space: &AddressSpace) -> Result<LoadedUserElf, ()> {
    if elf_bytes.len() < 64 || elf_bytes[0..4] != ELF_MAGIC {
        return Err(());
    }
    if elf_bytes[4] != ELF_CLASS_64 || elf_bytes[5] != ELF_DATA_LE {
        return Err(());
    }
    let e_type = read_u16(elf_bytes, 16).ok_or(())?;
    let e_machine = read_u16(elf_bytes, 18).ok_or(())?;
    let e_entry = read_u64(elf_bytes, 24).ok_or(())?;
    let e_phoff = read_u64(elf_bytes, 32).ok_or(())?;
    let e_phentsize = read_u16(elf_bytes, 54).ok_or(())?;
    let e_phnum = read_u16(elf_bytes, 56).ok_or(())?;

    if e_type != ET_EXEC || e_machine != EM_X86_64 || e_phentsize < 56 || e_phnum == 0 {
        return Err(());
    }
    if e_entry == 0 || e_entry >= USER_SPACE_MAX {
        return Err(());
    }

    let mut private_frames = Vec::new();
    let mut loaded_any = false;
    let mut entry_valid = false;

    for i in 0..usize::from(e_phnum) {
        let ph_off = usize::try_from(e_phoff).map_err(|_| ())? + i * usize::from(e_phentsize);
        let p_type = read_u32(elf_bytes, ph_off).ok_or(())?;
        if p_type != PT_LOAD {
            continue;
        }
        let p_flags = read_u32(elf_bytes, ph_off + 4).ok_or(())?;
        let p_offset = read_u64(elf_bytes, ph_off + 8).ok_or(())?;
        let p_vaddr = read_u64(elf_bytes, ph_off + 16).ok_or(())?;
        let p_filesz = read_u64(elf_bytes, ph_off + 32).ok_or(())?;
        let p_memsz = read_u64(elf_bytes, ph_off + 40).ok_or(())?;

        if p_memsz == 0 {
            continue;
        }
        if p_filesz > p_memsz {
            return Err(());
        }
        if (p_flags & PF_W) != 0 && (p_flags & PF_X) != 0 {
            return Err(());
        }
        let seg_end = p_vaddr.checked_add(p_memsz).ok_or(())?;
        if p_vaddr == 0 || seg_end > USER_SPACE_MAX {
            return Err(());
        }
        let file_end = p_offset.checked_add(p_filesz).ok_or(())?;
        if file_end > elf_bytes.len() as u64 {
            return Err(());
        }

        if (p_flags & PF_X) != 0 && e_entry >= p_vaddr && e_entry < seg_end {
            entry_valid = true;
        }

        let mut pf = PageFlags::USER;
        if (p_flags & PF_W) != 0 {
            pf |= PageFlags::WRITABLE;
        }
        if (p_flags & PF_X) != 0 {
            pf |= PageFlags::EXECUTABLE;
        }

        let page_start = p_vaddr & !(PAGE_SIZE - 1);
        let page_end = (seg_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let file_data_end = p_vaddr + p_filesz;

        let mut va = page_start;
        while va < page_end {
            let phys = frame::alloc_zeroed_frame().ok_or(())?;
            if space.map_4k(va, phys, PageFlags::new(pf)).is_err() {
                frame::free_frame(phys);
                return Err(());
            }
            private_frames.push(phys);

            let copy_start = va.max(p_vaddr);
            let copy_end = (va + PAGE_SIZE).min(file_data_end);
            if copy_start < copy_end {
                let len = (copy_end - copy_start) as usize;
                let src_off = (p_offset + (copy_start - p_vaddr)) as usize;
                let dst_off = (copy_start - va) as usize;
                // SAFETY: `phys` is a freshly allocated HHDM-mapped 4 KiB frame and
                // `src_off + len <= elf_bytes.len()` is bounded by `file_end`.
                unsafe {
                    ptr::copy_nonoverlapping(
                        elf_bytes.as_ptr().add(src_off),
                        (HHDM_OFFSET + phys + dst_off as u64) as *mut u8,
                        len,
                    );
                }
            }
            va += PAGE_SIZE;
        }
        loaded_any = true;
    }

    if !loaded_any || !entry_valid {
        for phys in private_frames {
            frame::free_frame(phys);
        }
        return Err(());
    }

    Ok(LoadedUserElf {
        entry_va: e_entry,
        private_frames,
    })
}
