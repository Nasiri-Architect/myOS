// kernel/src/acpi.rs
//! Minimal ACPI table parser for MADT (APIC/IOAPIC) and MCFG (PCIe ECAM).
//! Deliberately excludes AML interpretation.

use core::ptr;

use myos_abi::HHDM_OFFSET;

#[derive(Copy, Clone, Debug)]
pub struct MadtInfo {
    pub lapic_phys: u64,
    pub ioapic_phys: u64,
    pub ioapic_gsi_base: u32,
}

impl MadtInfo {
    pub const fn fallback() -> Self {
        Self {
            lapic_phys: 0xFEE0_0000,
            ioapic_phys: 0xFEC0_0000,
            ioapic_gsi_base: 0,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct McfgInfo {
    pub ecam_phys_base: u64,
    pub bus_count: u8,
}

#[inline]
unsafe fn read_unaligned<T: Copy>(phys: u64) -> T {
    // SAFETY: Caller ensures `phys` lies inside HHDM-mapped ACPI table memory.
    unsafe { ptr::read_unaligned((HHDM_OFFSET + phys) as *const T) }
}

fn read_bytes(phys: u64, out: &mut [u8]) {
    // SAFETY: Caller ensures ACPI table bounds stay inside HHDM.
    unsafe {
        ptr::copy_nonoverlapping((HHDM_OFFSET + phys) as *const u8, out.as_mut_ptr(), out.len());
    }
}

fn find_table_phys(rsdp_phys: u64, target_sig: &[u8; 4]) -> Option<u64> {
    if rsdp_phys == 0 {
        return None;
    }
    let mut sig = [0u8; 8];
    read_bytes(rsdp_phys, &mut sig);
    if &sig != b"RSD PTR " {
        return None;
    }

    let revision: u8 = unsafe { read_unaligned(rsdp_phys + 15) };
    let (sdt_phys, entry_size) = if revision >= 2 {
        let xsdt: u64 = unsafe { read_unaligned(rsdp_phys + 24) };
        if xsdt != 0 {
            (xsdt, 8u64)
        } else {
            (u64::from(unsafe { read_unaligned::<u32>(rsdp_phys + 16) }), 4u64)
        }
    } else {
        (u64::from(unsafe { read_unaligned::<u32>(rsdp_phys + 16) }), 4u64)
    };

    if sdt_phys == 0 {
        return None;
    }
    let length: u32 = unsafe { read_unaligned(sdt_phys + 4) };
    if length < 36 {
        return None;
    }
    let count = ((length - 36) as u64) / entry_size;
    for i in 0..count {
        let table_phys = if entry_size == 8 {
            unsafe { read_unaligned::<u64>(sdt_phys + 36 + i * 8) }
        } else {
            u64::from(unsafe { read_unaligned::<u32>(sdt_phys + 36 + i * 4) })
        };
        if table_phys == 0 {
            continue;
        }
        let mut tsig = [0u8; 4];
        read_bytes(table_phys, &mut tsig);
        if &tsig == target_sig {
            return Some(table_phys);
        }
    }
    None
}

pub fn parse_madt(rsdp_phys: u64) -> MadtInfo {
    let mut info = MadtInfo::fallback();
    let Some(madt_phys) = find_table_phys(rsdp_phys, b"APIC") else {
        return info;
    };
    let length: u32 = unsafe { read_unaligned(madt_phys + 4) };
    if length < 44 {
        return info;
    }
    info.lapic_phys = u64::from(unsafe { read_unaligned::<u32>(madt_phys + 36) });

    let mut offset = 44u32;
    while offset + 2 <= length {
        let entry_phys = madt_phys + u64::from(offset);
        let entry_type: u8 = unsafe { read_unaligned(entry_phys) };
        let entry_len: u8 = unsafe { read_unaligned(entry_phys + 1) };
        if entry_len < 2 || offset + u32::from(entry_len) > length {
            break;
        }
        match entry_type {
            1 if entry_len >= 12 => {
                let ioapic32: u32 = unsafe { read_unaligned(entry_phys + 4) };
                let gsi_base: u32 = unsafe { read_unaligned(entry_phys + 8) };
                if info.ioapic_phys == 0xFEC0_0000 || info.ioapic_gsi_base == 0 {
                    info.ioapic_phys = u64::from(ioapic32);
                    info.ioapic_gsi_base = gsi_base;
                }
            }
            5 if entry_len >= 12 => {
                let lapic64: u64 = unsafe { read_unaligned(entry_phys + 4) };
                if lapic64 != 0 {
                    info.lapic_phys = lapic64;
                }
            }
            _ => {}
        }
        offset += u32::from(entry_len);
    }
    info
}

pub fn parse_mcfg(rsdp_phys: u64) -> Option<McfgInfo> {
    let mcfg_phys = find_table_phys(rsdp_phys, b"MCFG")?;
    let length: u32 = unsafe { read_unaligned(mcfg_phys + 4) };
    if length < 44 + 16 {
        return None;
    }
    let count = ((length - 44) as u64) / 16;
    for i in 0..count {
        let e = mcfg_phys + 44 + i * 16;
        let segment: u16 = unsafe { read_unaligned(e + 8) };
        if segment == 0 {
            let base: u64 = unsafe { read_unaligned(e) };
            let start_bus: u8 = unsafe { read_unaligned(e + 10) };
            let end_bus: u8 = unsafe { read_unaligned(e + 11) };
            if base != 0 && start_bus == 0 {
                // Limit ECAM window to 2 buses (512 * 4 KiB = 2 MiB) for lean PoC mapping.
                let span = end_bus.saturating_sub(start_bus).saturating_add(1).min(2);
                return Some(McfgInfo {
                    ecam_phys_base: base,
                    bus_count: span,
                });
            }
        }
    }
    None
}
