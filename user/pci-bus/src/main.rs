// user/pci-bus/src/main.rs
#![no_std]
#![no_main]

//! Pure-ECAM PCIe enumerator handing out per-device MMIO and MSI-X IRQ capabilities.

use core::ptr;

use userlib::{
    CAP_NONE, cap_drop, ipc_recv, ipc_reply, irq_alloc, mem_map, mem_unmap, mmio_create, pci,
    rights, uprintln, user_entry,
};
use virtio::{VIRTIO_DEV_BLK_MODERN, VIRTIO_PCI_VENDOR};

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
    // SAFETY: Caller maps the ECAM window at `ECAM_MAP_VA`.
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
    cfg_w16(bus, dev, func, 0x04, cmd & !0x0002); // Disable MEM decode while sizing BAR.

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
struct VirtioBlkPciInfo {
    found: bool,
    bar_phys: u64,
    bar_pages: u64,
    common_off: u32,
    notify_off: u32,
    isr_off: u32,
    device_off: u32,
    notify_mult: u32,
    irq_allocated: bool,
}

fn find_and_configure_virtio_blk(bus_count: u8) -> Result<VirtioBlkPciInfo, &'static str> {
    for bus in 0..bus_count {
        for dev in 0..32u8 {
            for func in 0..8u8 {
                let vendor = cfg_r16(bus, dev, func, 0x00);
                if vendor == 0xFFFF {
                    if func == 0 {
                        break;
                    }
                    continue;
                }
                let device = cfg_r16(bus, dev, func, 0x02);
                if vendor != VIRTIO_PCI_VENDOR || device != VIRTIO_DEV_BLK_MODERN {
                    continue;
                }

                // Enable memory space, bus mastering (DMA), and disable legacy INTx.
                let cmd = cfg_r16(bus, dev, func, 0x04);
                cfg_w16(bus, dev, func, 0x04, cmd | (1 << 1) | (1 << 2) | (1 << 10));

                let mut info = VirtioBlkPciInfo::default();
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
                    return Err("Invalid virtio-blk BAR");
                }
                let bar_pages = bar_size.div_ceil(4096).max(1);
                info.bar_phys = bar_phys;
                info.bar_pages = bar_pages;
                info.found = true;

                // Allocate MSI-X IRQ capability and program table entry 0.
                if msix_cap_off != 0 {
                    let (vector, msi_addr_lo) =
                        irq_alloc(pci::SLOT_PCI_ROOT, pci::SLOT_TMP_IRQ)
                            .map_err(|_| "irq_alloc failed")?;
                    let (msix_phys, msix_size) = read_bar(bus, dev, func, msix_bar);
                    let msix_pages = msix_size.div_ceil(4096).max(1);
                    if mmio_create(pci::SLOT_PCI_ROOT, msix_phys, msix_pages, pci::SLOT_MSIX_MMIO)
                        != 0
                    {
                        return Err("mmio_create msix failed");
                    }
                    if mem_map(
                        pci::SLOT_SELF,
                        pci::SLOT_MSIX_MMIO,
                        pci::BAR_TMP_MAP_VA,
                        rights::READ | rights::WRITE,
                    ) != 0
                    {
                        return Err("mem_map msix failed");
                    }
                    let entry_va = (pci::BAR_TMP_MAP_VA as usize) + msix_table_off;
                    // SAFETY: MSI-X table entry 0 is inside the mapped BAR window.
                    unsafe {
                        ptr::write_volatile(entry_va as *mut u32, msi_addr_lo);
                        ptr::write_volatile((entry_va + 4) as *mut u32, 0);
                        ptr::write_volatile((entry_va + 8) as *mut u32, vector);
                        ptr::write_volatile((entry_va + 12) as *mut u32, 0); // Unmasked.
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

                if mmio_create(pci::SLOT_PCI_ROOT, bar_phys, bar_pages, pci::SLOT_TMP_MMIO) != 0 {
                    return Err("mmio_create virtio BAR failed");
                }

                uprintln!(
                    "[pci-bus] Modern virtio-blk at {:02x}:{:02x}.{} BAR{virtio_bar}={bar_phys:#x} ({bar_pages} pg) MSI-X={}",
                    bus,
                    dev,
                    func,
                    info.irq_allocated
                );
                return Ok(info);
            }
        }
    }
    Err("No modern virtio-blk (0x1AF4:0x1042) device found on ECAM")
}

fn pci_main(bus_count: u64) -> i64 {
    if bus_count == 0 {
        uprintln!("[pci-bus] ERROR: zero ECAM buses passed");
        return -1;
    }
    if mem_map(
        pci::SLOT_SELF,
        pci::SLOT_ECAM_MMIO,
        pci::ECAM_MAP_VA,
        rights::READ | rights::WRITE,
    ) != 0
    {
        uprintln!("[pci-bus] ERROR: failed mapping ECAM");
        return -1;
    }

    let blk_info = match find_and_configure_virtio_blk(bus_count as u8) {
        Ok(i) => i,
        Err(e) => {
            uprintln!("[pci-bus] ERROR: {e}");
            return -1;
        }
    };

    loop {
        let Ok(msg) = ipc_recv(pci::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            pci::LABEL_FIND_VIRTIO_BLK => {
                // Pack common/notify/isr/device/mult into 3 words + transfer BAR MMIO cap.
                let w0 = u64::from(blk_info.common_off) | (u64::from(blk_info.notify_off) << 32);
                let w1 = u64::from(blk_info.isr_off) | (u64::from(blk_info.device_off) << 32);
                let w2 = u64::from(blk_info.notify_mult) | (blk_info.bar_pages << 32);
                let _ = ipc_reply(pci::LABEL_FIND_VIRTIO_BLK, w0, w1, w2, pci::SLOT_TMP_MMIO);
            }
            pci::LABEL_GET_BLK_IRQ => {
                let send = if blk_info.irq_allocated {
                    pci::SLOT_TMP_IRQ
                } else {
                    CAP_NONE
                };
                let _ = ipc_reply(pci::LABEL_GET_BLK_IRQ, u64::from(blk_info.irq_allocated), 0, 0, send);
            }
            pci::LABEL_SHUTDOWN => {
                let _ = ipc_reply(pci::LABEL_SHUTDOWN, 0, 0, 0, CAP_NONE);
                return 0;
            }
            _ => {
                let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(pci_main);
