// boot/src/elf.rs
//! Strict, zero-dependency, safe ELF64 loader parser for static higher-half kernels.

use myos_abi::{KERNEL_VIRT_BASE, PAGE_SIZE};

const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELF_CLASS_64: u8 = 2;
const ELF_DATA_LE: u8 = 1;
const ELF_VERSION_CURRENT: u8 = 1;
const ET_EXEC: u16 = 2;
const EM_X86_64: u16 = 62;
const PT_LOAD: u32 = 1;

pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;

pub const MAX_LOAD_SEGMENTS: usize = 16;

#[derive(Copy, Clone, Debug)]
pub struct LoadSegment {
    pub file_offset: u64,
    pub vaddr: u64,
    pub file_size: u64,
    pub mem_size: u64,
    pub flags: u32,
}

impl LoadSegment {
    pub const fn page_start(&self) -> u64 {
        align_down(self.vaddr, PAGE_SIZE)
    }

    pub const fn page_end(&self) -> u64 {
        align_up(self.vaddr.saturating_add(self.mem_size), PAGE_SIZE)
    }

    pub const fn is_writable(&self) -> bool {
        (self.flags & PF_W) != 0
    }

    pub const fn is_executable(&self) -> bool {
        (self.flags & PF_X) != 0
    }
}

pub struct ParsedElf {
    pub entry: u64,
    pub min_page: u64,
    pub max_page: u64,
    pub segments: [LoadSegment; MAX_LOAD_SEGMENTS],
    pub segment_count: usize,
}

const fn align_down(val: u64, align: u64) -> u64 {
    val & !(align - 1)
}

const fn align_up(val: u64, align: u64) -> u64 {
    val.saturating_add(align - 1) & !(align - 1)
}

fn read_u16(data: &[u8], offset: usize) -> Result<u16, &'static str> {
    let end = offset.checked_add(2).ok_or("ELF offset overflow")?;
    let bytes: [u8; 2] = data
        .get(offset..end)
        .ok_or("ELF truncated reading u16")?
        .try_into()
        .map_err(|_| "ELF slice conversion error")?;
    Ok(u16::from_le_bytes(bytes))
}

fn read_u32(data: &[u8], offset: usize) -> Result<u32, &'static str> {
    let end = offset.checked_add(4).ok_or("ELF offset overflow")?;
    let bytes: [u8; 4] = data
        .get(offset..end)
        .ok_or("ELF truncated reading u32")?
        .try_into()
        .map_err(|_| "ELF slice conversion error")?;
    Ok(u32::from_le_bytes(bytes))
}

fn read_u64(data: &[u8], offset: usize) -> Result<u64, &'static str> {
    let end = offset.checked_add(8).ok_or("ELF offset overflow")?;
    let bytes: [u8; 8] = data
        .get(offset..end)
        .ok_or("ELF truncated reading u64")?
        .try_into()
        .map_err(|_| "ELF slice conversion error")?;
    Ok(u64::from_le_bytes(bytes))
}

impl ParsedElf {
    pub fn parse(data: &[u8]) -> Result<Self, &'static str> {
        if data.len() < 64 {
            return Err("ELF header smaller than 64 bytes");
        }
        if data[0..4] != ELF_MAGIC {
            return Err("Invalid ELF magic");
        }
        if data[4] != ELF_CLASS_64 {
            return Err("Kernel ELF is not ELF64");
        }
        if data[5] != ELF_DATA_LE {
            return Err("Kernel ELF is not little-endian");
        }
        if data[6] != ELF_VERSION_CURRENT {
            return Err("Unsupported ELF ident version");
        }

        let e_type = read_u16(data, 16)?;
        let e_machine = read_u16(data, 18)?;
        let e_version = read_u32(data, 20)?;
        let e_entry = read_u64(data, 24)?;
        let e_phoff = read_u64(data, 32)?;
        let e_ehsize = read_u16(data, 52)?;
        let e_phentsize = read_u16(data, 54)?;
        let e_phnum = read_u16(data, 56)?;

        if e_type != ET_EXEC {
            return Err("Kernel ELF must be ET_EXEC");
        }
        if e_machine != EM_X86_64 {
            return Err("Kernel ELF machine is not x86_64");
        }
        if e_version != 1 {
            return Err("Unsupported ELF header version");
        }
        if e_ehsize < 64 || e_phentsize < 56 || e_phnum == 0 {
            return Err("Invalid ELF program header dimensions");
        }

        let empty_seg = LoadSegment {
            file_offset: 0,
            vaddr: 0,
            file_size: 0,
            mem_size: 0,
            flags: 0,
        };
        let mut segments = [empty_seg; MAX_LOAD_SEGMENTS];
        let mut segment_count = 0usize;
        let mut min_page = u64::MAX;
        let mut max_page = 0u64;
        let mut entry_in_exec = false;

        let file_len = data.len() as u64;

        for idx in 0..usize::from(e_phnum) {
            let ph_off_u64 = e_phoff
                .checked_add((idx as u64).checked_mul(u64::from(e_phentsize)).ok_or("phoff overflow")?)
                .ok_or("phoff overflow")?;
            let ph_off = usize::try_from(ph_off_u64).map_err(|_| "phoff exceeds usize")?;

            let p_type = read_u32(data, ph_off)?;
            if p_type != PT_LOAD {
                continue;
            }

            if segment_count >= MAX_LOAD_SEGMENTS {
                return Err("Too many PT_LOAD segments in kernel ELF");
            }

            let p_flags = read_u32(data, ph_off + 4)?;
            let p_offset = read_u64(data, ph_off + 8)?;
            let p_vaddr = read_u64(data, ph_off + 16)?;
            let p_filesz = read_u64(data, ph_off + 32)?;
            let p_memsz = read_u64(data, ph_off + 40)?;

            if p_memsz == 0 {
                continue;
            }
            if p_filesz > p_memsz {
                return Err("ELF segment has p_filesz > p_memsz");
            }
            let file_end = p_offset
                .checked_add(p_filesz)
                .ok_or("ELF segment file offset overflow")?;
            if file_end > file_len {
                return Err("ELF segment extends past end of file");
            }
            if p_vaddr < KERNEL_VIRT_BASE {
                return Err("Kernel PT_LOAD segment must reside in higher half");
            }
            let mem_end = p_vaddr
                .checked_add(p_memsz)
                .ok_or("ELF segment virtual address overflow")?;
            let seg_page_start = align_down(p_vaddr, PAGE_SIZE);
            let seg_page_end = mem_end
                .checked_add(PAGE_SIZE - 1)
                .ok_or("ELF segment page alignment overflow")?
                & !(PAGE_SIZE - 1);

            if (p_flags & PF_W) != 0 && (p_flags & PF_X) != 0 {
                return Err("Kernel ELF violates W^X (segment is both writable and executable)");
            }

            let seg = LoadSegment {
                file_offset: p_offset,
                vaddr: p_vaddr,
                file_size: p_filesz,
                mem_size: p_memsz,
                flags: p_flags,
            };

            // Reject page overlaps between PT_LOAD segments so every 4 KiB page has
            // unambiguous W^X attributes.
            for existing in &segments[..segment_count] {
                if seg_page_start < existing.page_end() && seg_page_end > existing.page_start() {
                    return Err("Overlapping page range between kernel PT_LOAD segments");
                }
            }

            if (p_flags & PF_X) != 0 && e_entry >= p_vaddr && e_entry < mem_end {
                entry_in_exec = true;
            }

            min_page = min_page.min(seg_page_start);
            max_page = max_page.max(seg_page_end);
            segments[segment_count] = seg;
            segment_count += 1;
        }

        if segment_count == 0 {
            return Err("Kernel ELF contains no loadable PT_LOAD segments");
        }
        if !entry_in_exec {
            return Err("Kernel entry point does not lie inside an executable PT_LOAD segment");
        }

        Ok(Self {
            entry: e_entry,
            min_page,
            max_page,
            segments,
            segment_count,
        })
    }

    pub fn active_segments(&self) -> &[LoadSegment] {
        &self.segments[..self.segment_count]
    }

    /// Copies all `PT_LOAD` segments into a zeroed destination buffer representing
    /// `[self.min_page, self.max_page)`.
    pub fn load_into(&self, file_data: &[u8], dest: &mut [u8]) -> Result<(), &'static str> {
        let span = self
            .max_page
            .checked_sub(self.min_page)
            .ok_or("Kernel span underflow")?;
        if (dest.len() as u64) < span {
            return Err("Destination buffer smaller than kernel virtual span");
        }

        for seg in self.active_segments() {
            if seg.file_size == 0 {
                continue;
            }
            let src_start = usize::try_from(seg.file_offset).map_err(|_| "src offset overflow")?;
            let src_len = usize::try_from(seg.file_size).map_err(|_| "src len overflow")?;
            let src_end = src_start.checked_add(src_len).ok_or("src end overflow")?;
            let dst_start = usize::try_from(seg.vaddr - self.min_page)
                .map_err(|_| "dst offset overflow")?;
            let dst_end = dst_start.checked_add(src_len).ok_or("dst end overflow")?;

            let src = file_data.get(src_start..src_end).ok_or("ELF source out of bounds")?;
            let dst = dest.get_mut(dst_start..dst_end).ok_or("Kernel dest out of bounds")?;
            dst.copy_from_slice(src);
        }

        Ok(())
    }
}
