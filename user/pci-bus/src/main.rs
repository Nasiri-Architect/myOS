// user/pci-bus/src/main.rs
#![no_std]
#![no_main]

//! Pure-ECAM PCIe enumerator handing out per-device MMIO and MSI-X IRQ capabilities
//! for modern `virtio-blk` (0x1042) and `virtio-input` (0x1052) devices.

use core::ptr;

use userlib::{
    CAP_NONE, cap_drop, ipc_recv, ipc_reply, irq_alloc, mem_map, mem_unmap, mmio_create, pci,
    rights, uprintln, user_entry,
};
use virtio::{VIRTIO_DEV_BLK_MODERN, VIRTIO_DEV_INPUT_MODERN, VIRTIO_PCI_VENDOR};

const PCI_CAP_ID_VIRTIO: u8 = 0x09;
const PCI_CAP_ID_MSIX: u8 = 0x11;

#[inline]
fn ecam_addr(bus: u8, dev: u8, func: u8, reg: usize) -> usize {
    (pci::ECAM_MAP_VA as usize)
        + ((bus as usize) << 20)
        + ((dev as usize) << 15)
        + ((func as usize) << 12)
        + reg
}

#[inline]
fn cfg_r8(bus: u8, dev: u8, func: u8, reg: usize) -> u8 {
    unsafe { ptr::read_volatile(ecam_addr(bus, dev, func, reg) as *const u8) }
}

#[inline]
fn cfg_r16(bus: u8, dev: u8, func: u8, reg: usize) -> u16 {
    unsafe { ptr::read_volatile(ecam_addr(bus, dev, func, reg) as *const u16) }
}

#[inline]
fn cfg_w16(bus: u8, dev: u8, func: u8, reg: usize, val: u16) {
    unsafe { ptr::write_volatile(ecam_addr(bus, dev, func, reg) as *mut u16, val) }
}

#[inline]
fn cfg_r32(bus: u8, dev: u8, func: u8, reg: usize) -> u32 {
    unsafe { ptr::read_volatile(ecam_addr(bus, dev, func, reg) as *const u32) }
}

#[inline]
fn cfg_w32(bus: u8, dev: u8, func: u8, reg: usize, val: u32) {
    unsafe { ptr::write_volatile(ecam_addr(bus, dev, func, reg) as *mut u32, val) }
}

fn read_bar(bus: u8, dev: u8, func: u8, bar: u8) -> (u64, u64) {
    let off = 0x10 + (bar as usize) * 4;
    let cmd = cfg_r16(bus, dev, func, 0x04);
    cfg_w16(bus, dev, func, 0x04, cmd & !0x0002);

    let orig_lo = cfg_r32(bus, dev, func, off);
    let is_64 = (orig_lo & 0x6) == 0x4;
    let orig_hi = if is_64 {
        cfg_r32(bus, dev, func, off + 4)
    } else {
        0
    };

    cfg_w32(bus, dev, func, off, u32::MAX);
    let mask_lo = cfg_r32(bus, dev, func, off) & !0xF;
    let mask_hi = if is_64 {
        cfg_w32(bus, dev, func, off + 4, u32::MAX);
        cfg_r32(bus, dev, func, off + 4)
    } else {
        u32::MAX
    };

    cfg_w32(bus, dev, func, off, orig_lo);
    if is_64 {
        cfg_w32(bus, dev, func, off + 4, orig_hi);
    }
    cfg_w16(bus, dev, func, 0x04, cmd);

    let base = (u64::from(orig_hi) << 32) | u64::from(orig_lo & !0xF);
    let mask = (u64::from(mask_hi) << 32) | u64::from(mask_lo);
    let size = if mask == 0 {
        0
    } else {
        (!mask).wrapping_add(1)
    };
    (base, size)
}

#[derive(Copy, Clone, Default)]
struct VirtioDevInfo {
    found: bool,
    bar_pages: u64,
    common_off: u32,
    notify_off: u32,
    isr_off: u32,
    device_off: u32,
    notify_mult: u32,
    irq_allocated: bool,
}

fn configure_virtio_dev(
    bus: u8,
    dev: u8,
    func: u8,
    mmio_slot: u32,
    irq_slot: u32,
    label: &str,
) -> Option<VirtioDevInfo> {
    let cmd = cfg_r16(bus, dev, func, 0x04);
    cfg_w16(bus, dev, func, 0x04, cmd | (1 << 1) | (1 << 2) | (1 << 10));

    let mut info = VirtioDevInfo::default();
    let mut virtio_bar: u8 = 0;
    let mut msix_cap_off: usize = 0;
    let mut msix_bar: u8 = 0;
    let mut msix_table_off: usize = 0;

    let mut ptr_off = cfg_r8(bus, dev, func, 0x34) as usize;
    let mut guard = 0usize;
    while ptr_off >= 0x40 && guard < 48 {
        guard += 1;
        let cap_id = cfg_r8(bus, dev, func, ptr_off);
        let next = cfg_r8(bus, dev, func, ptr_off + 1) as usize;
        if cap_id == PCI_CAP_ID_VIRTIO {
            let cfg_type = cfg_r8(bus, dev, func, ptr_off + 3);
            let bar = cfg_r8(bus, dev, func, ptr_off + 4);
            let offset = cfg_r32(bus, dev, func, ptr_off + 8);
            match cfg_type {
                1 => {
                    virtio_bar = bar;
                    info.common_off = offset;
                }
                2 => {
                    info.notify_off = offset;
                    info.notify_mult = cfg_r32(bus, dev, func, ptr_off + 16);
                }
                3 => info.isr_off = offset,
                4 => info.device_off = offset,
                _ => {}
            }
        } else if cap_id == PCI_CAP_ID_MSIX {
            msix_cap_off = ptr_off;
            let tb = cfg_r32(bus, dev, func, ptr_off + 4);
            msix_bar = (tb & 0x7) as u8;
            msix_table_off = (tb & !0x7) as usize;
        }
        ptr_off = next;
    }

    let (bar_phys, bar_size) = read_bar(bus, dev, func, virtio_bar);
    if bar_phys == 0 || bar_size == 0 {
        return None;
    }
    let bar_pages = bar_size.div_ceil(4096).max(1);
    info.bar_pages = bar_pages;
    info.found = true;

    if msix_cap_off != 0 {
        if let Ok((vector, msi_addr_lo)) = irq_alloc(pci::SLOT_PCI_ROOT, irq_slot) {
            let (msix_phys, msix_size) = read_bar(bus, dev, func, msix_bar);
            let msix_pages = msix_size.div_ceil(4096).max(1);
            if mmio_create(pci::SLOT_PCI_ROOT, msix_phys, msix_pages, pci::SLOT_MSIX_MMIO) == 0
                && mem_map(
                    pci::SLOT_SELF,
                    pci::SLOT_MSIX_MMIO,
                    pci::BAR_TMP_MAP_VA,
                    rights::READ | rights::WRITE,
                ) == 0
            {
                let entry_va = (pci::BAR_TMP_MAP_VA as usize) + msix_table_off;
                unsafe {
                    ptr::write_volatile(entry_va as *mut u32, msi_addr_lo);
                    ptr::write_volatile((entry_va + 4) as *mut u32, 0);
                    ptr::write_volatile((entry_va + 8) as *mut u32, vector);
                    ptr::write_volatile((entry_va + 12) as *mut u32, 0);
                }
                let _ = mem_unmap(pci::SLOT_SELF, pci::BAR_TMP_MAP_VA);
                let _ = cap_drop(pci::SLOT_MSIX_MMIO);
                let ctrl = cfg_r16(bus, dev, func, msix_cap_off + 2);
                cfg_w16(
                    bus,
                    dev,
                    func,
                    msix_cap_off + 2,
                    (ctrl | (1 << 15)) & !(1 << 14),
                );
                info.irq_allocated = true;
            }
        }
    }

    if mmio_create(pci::SLOT_PCI_ROOT, bar_phys, bar_pages, mmio_slot) != 0 {
        return None;
    }

    uprintln!(
        "[pci-bus] {label} at {bus:02x}:{dev:02x}.{func} BAR{virtio_bar}={bar_phys:#x} MSI-X={}",
        info.irq_allocated
    );
    Some(info)
}

fn reply_dev(label: u64, info: VirtioDevInfo, mmio_slot: u32) {
    if !info.found {
        let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
        return;
    }
    let w0 = u64::from(info.common_off) | (u64::from(info.notify_off) << 32);
    let w1 = u64::from(info.isr_off) | (u64::from(info.device_off) << 32);
    let w2 = u64::from(info.notify_mult) | (info.bar_pages << 32);
    let _ = ipc_reply(label, w0, w1, w2, mmio_slot);
}

fn pci_main(bus_count: u64) -> i64 {
    if bus_count == 0 {
        return -1;
    }
    if mem_map(
        pci::SLOT_SELF,
        pci::SLOT_ECAM_MMIO,
        pci::ECAM_MAP_VA,
        rights::READ | rights::WRITE,
    ) != 0
    {
        return -1;
    }

    let mut blk_info = VirtioDevInfo::default();
    let mut input_info = VirtioDevInfo::default();

    for bus in 0..(bus_count as u8) {
        for dev in 0..32u8 {
            for func in 0..8u8 {
                let vendor = cfg_r16(bus, dev, func, 0x00);
                if vendor == 0xFFFF {
                    if func == 0 {
                        break;
                    }
                    continue;
                }
                if vendor != VIRTIO_PCI_VENDOR {
                    continue;
                }
                let device = cfg_r16(bus, dev, func, 0x02);
                if device == VIRTIO_DEV_BLK_MODERN && !blk_info.found {
                    if let Some(info) = configure_virtio_dev(
                        bus,
                        dev,
                        func,
                        pci::SLOT_BLK_MMIO,
                        pci::SLOT_BLK_IRQ,
                        "virtio-blk",
                    ) {
                        blk_info = info;
                    }
                } else if device == VIRTIO_DEV_INPUT_MODERN && !input_info.found {
                    if let Some(info) = configure_virtio_dev(
                        bus,
                        dev,
                        func,
                        pci::SLOT_INPUT_MMIO,
                        pci::SLOT_INPUT_IRQ,
                        "virtio-input",
                    ) {
                        input_info = info;
                    }
                }
            }
        }
    }

    loop {
        let Ok(msg) = ipc_recv(pci::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            pci::LABEL_FIND_VIRTIO_BLK => reply_dev(msg.label, blk_info, pci::SLOT_BLK_MMIO),
            pci::LABEL_GET_BLK_IRQ => {
                let send = if blk_info.irq_allocated {
                    pci::SLOT_BLK_IRQ
                } else {
                    CAP_NONE
                };
                let _ = ipc_reply(msg.label, u64::from(blk_info.irq_allocated), 0, 0, send);
            }
            pci::LABEL_FIND_VIRTIO_INPUT => reply_dev(msg.label, input_info, pci::SLOT_INPUT_MMIO),
            pci::LABEL_GET_INPUT_IRQ => {
                let send = if input_info.irq_allocated {
                    pci::SLOT_INPUT_IRQ
                } else {
                    CAP_NONE
                };
                let _ = ipc_reply(msg.label, u64::from(input_info.irq_allocated), 0, 0, send);
            }
            pci::LABEL_SHUTDOWN => {
                let _ = ipc_reply(msg.label, 0, 0, 0, CAP_NONE);
                return 0;
            }
            _ => {
                let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(pci_main);
