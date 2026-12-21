// user/virtio-blk/src/main.rs
#![no_std]
#![no_main]

//! User-space modern virtio-blk 1.x driver exposing shared-memory block IPC.

use core::ptr;

use userlib::{
    CAP_NONE, blk, dma_alloc, ipc_recv, ipc_reply, irq_ack, irq_wait, mem_map, rights, uprintln,
    user_entry,
};
use virtio::ModernTransport;
use virtio::blk::{
    VIRTIO_BLK_F_FLUSH, VIRTIO_BLK_S_OK, VIRTIO_BLK_T_FLUSH, VIRTIO_BLK_T_IN, VIRTIO_BLK_T_OUT,
    VirtioBlkReqHeader,
};
use virtio::queue::{SplitVirtqueue, VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

struct BlkDriver {
    transport: ModernTransport,
    vq: SplitVirtqueue,
    notify_addr: usize,
    hdr_phys: u64,
    data_phys: u64,
    capacity_sectors: u64,
}

impl BlkDriver {
    fn execute(&mut self, req_type: u32, sector: u64, byte_len: usize) -> Result<(), ()> {
        let hdr = VirtioBlkReqHeader {
            req_type,
            reserved: 0,
            sector,
        };
        let status_off = 64usize;
        // SAFETY: `DMA_HDR_VA` maps the dedicated contiguous header/status DMA page.
        unsafe {
            ptr::write_volatile(blk::DMA_HDR_VA as *mut VirtioBlkReqHeader, hdr);
            ptr::write_volatile((blk::DMA_HDR_VA as usize + status_off) as *mut u8, 0xFF);
        }

        let d0 = self.vq.alloc_desc().ok_or(())?;
        let d_status = self.vq.alloc_desc().ok_or(())?;

        if req_type == VIRTIO_BLK_T_FLUSH {
            self.vq.set_desc(
                d0,
                self.hdr_phys,
                core::mem::size_of::<VirtioBlkReqHeader>() as u32,
                VRING_DESC_F_NEXT,
                d_status,
            );
            self.vq.set_desc(
                d_status,
                self.hdr_phys + status_off as u64,
                1,
                VRING_DESC_F_WRITE,
                0,
            );
        } else {
            let d_data = self.vq.alloc_desc().ok_or(())?;
            let data_flags = if req_type == VIRTIO_BLK_T_IN {
                VRING_DESC_F_WRITE | VRING_DESC_F_NEXT
            } else {
                VRING_DESC_F_NEXT
            };
            self.vq.set_desc(
                d0,
                self.hdr_phys,
                core::mem::size_of::<VirtioBlkReqHeader>() as u32,
                VRING_DESC_F_NEXT,
                d_data,
            );
            self.vq
                .set_desc(d_data, self.data_phys, byte_len as u32, data_flags, d_status);
            self.vq.set_desc(
                d_status,
                self.hdr_phys + status_off as u64,
                1,
                VRING_DESC_F_WRITE,
                0,
            );
        }

        self.vq.submit(d0);
        self.transport.notify_queue(self.notify_addr, 0);

        loop {
            if self.vq.pop_used().is_some() {
                break;
            }
            let _ = irq_wait(blk::SLOT_IRQ);
            let _ = irq_ack(blk::SLOT_IRQ);
        }
        self.vq.free_chain(d0);

        // SAFETY: Device completed the chain and wrote status byte into `DMA_HDR_VA + 64`.
        let status = unsafe { ptr::read_volatile((blk::DMA_HDR_VA as usize + status_off) as *const u8) };
        if status == VIRTIO_BLK_S_OK {
            Ok(())
        } else {
            Err(())
        }
    }
}

fn blk_main(packed_offsets_a: u64) -> i64 {
    // Remaining offsets passed via initial IPC handshake message on `SLOT_EP` from `init`.
    let _ = packed_offsets_a;
    let Ok(cfg_msg) = ipc_recv(blk::SLOT_EP, CAP_NONE) else {
        return -1;
    };
    let common_off = (cfg_msg.w0 & 0xFFFF_FFFF) as usize;
    let notify_off = (cfg_msg.w0 >> 32) as usize;
    let isr_off = (cfg_msg.w1 & 0xFFFF_FFFF) as usize;
    let device_off = (cfg_msg.w1 >> 32) as usize;
    let notify_mult = (cfg_msg.w2 & 0xFFFF_FFFF) as u32;
    let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);

    if mem_map(blk::SLOT_SELF, blk::SLOT_MMIO, blk::MMIO_VA, rights::READ | rights::WRITE) != 0 {
        uprintln!("[virtio-blk] ERROR: failed mapping MMIO");
        return -1;
    }
    if mem_map(blk::SLOT_SELF, blk::SLOT_SHM, blk::SHM_VA, rights::READ | rights::WRITE) != 0 {
        uprintln!("[virtio-blk] ERROR: failed mapping SHM");
        return -1;
    }

    let vq_phys = dma_alloc(1, blk::SLOT_DMA_VQ).expect("dma_alloc vq");
    let hdr_phys = dma_alloc(1, blk::SLOT_DMA_HDR).expect("dma_alloc hdr");
    let data_phys = dma_alloc(blk::SHM_PAGES, blk::SLOT_DMA_DATA).expect("dma_alloc data");

    assert_eq!(
        mem_map(blk::SLOT_SELF, blk::SLOT_DMA_VQ, blk::DMA_VQ_VA, rights::READ | rights::WRITE),
        0
    );
    assert_eq!(
        mem_map(blk::SLOT_SELF, blk::SLOT_DMA_HDR, blk::DMA_HDR_VA, rights::READ | rights::WRITE),
        0
    );
    assert_eq!(
        mem_map(blk::SLOT_SELF, blk::SLOT_DMA_DATA, blk::DMA_DATA_VA, rights::READ | rights::WRITE),
        0
    );

    let transport = ModernTransport {
        common_va: (blk::MMIO_VA as usize) + common_off,
        notify_va: (blk::MMIO_VA as usize) + notify_off,
        isr_va: (blk::MMIO_VA as usize) + isr_off,
        device_va: (blk::MMIO_VA as usize) + device_off,
        notify_off_multiplier: notify_mult,
    };

    let accepted = match transport.negotiate_features(VIRTIO_BLK_F_FLUSH) {
        Ok(f) => f,
        Err(e) => {
            uprintln!("[virtio-blk] ERROR: {e}");
            return -1;
        }
    };
    let flush_supported = (accepted & VIRTIO_BLK_F_FLUSH) != 0;

    // SAFETY: `DMA_VQ_VA` maps one zeroed contiguous 4 KiB DMA page at `vq_phys`.
    let vq = unsafe { SplitVirtqueue::init(blk::DMA_VQ_VA as usize, vq_phys) };
    let notify_addr = match transport.setup_queue(
        0,
        virtio::queue::QUEUE_SIZE as u16,
        vq.desc_phys(),
        vq.avail_phys(),
        vq.used_phys(),
        0, // MSI-X vector entry 0 programmed by pci-bus.
    ) {
        Ok(a) => a,
        Err(e) => {
            uprintln!("[virtio-blk] ERROR: {e}");
            return -1;
        }
    };
    transport.set_driver_ok();

    let capacity_sectors = transport.blk_capacity_sectors();
    uprintln!(
        "[virtio-blk] Online: {} sectors ({} MiB), flush={flush_supported}",
        capacity_sectors,
        (capacity_sectors * 512) / (1024 * 1024)
    );

    let mut drv = BlkDriver {
        transport,
        vq,
        notify_addr,
        hdr_phys,
        data_phys,
        capacity_sectors,
    };

    loop {
        let Ok(msg) = ipc_recv(blk::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            blk::LABEL_BLK_INFO => {
                let _ = ipc_reply(0, drv.capacity_sectors, blk::SHM_BYTES, 0, CAP_NONE);
            }
            blk::LABEL_BLK_READ => {
                let lba = msg.w0;
                let sectors = msg.w1;
                let bytes = (sectors.saturating_mul(blk::SECTOR_SIZE)) as usize;
                if bytes == 0 || (bytes as u64) > blk::SHM_BYTES || lba + sectors > drv.capacity_sectors {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                }
                if drv.execute(VIRTIO_BLK_T_IN, lba, bytes).is_err() {
                    let _ = ipc_reply(2, 0, 0, 0, CAP_NONE);
                    continue;
                }
                // SAFETY: Copy DMA read buffer into client shared-memory window.
                unsafe {
                    ptr::copy_nonoverlapping(blk::DMA_DATA_VA as *const u8, blk::SHM_VA as *mut u8, bytes);
                }
                let _ = ipc_reply(0, bytes as u64, 0, 0, CAP_NONE);
            }
            blk::LABEL_BLK_WRITE => {
                let lba = msg.w0;
                let sectors = msg.w1;
                let bytes = (sectors.saturating_mul(blk::SECTOR_SIZE)) as usize;
                if bytes == 0 || (bytes as u64) > blk::SHM_BYTES || lba + sectors > drv.capacity_sectors {
                    let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
                    continue;
                }
                // SAFETY: Copy client shared-memory window into contiguous DMA bounce buffer.
                unsafe {
                    ptr::copy_nonoverlapping(blk::SHM_VA as *const u8, blk::DMA_DATA_VA as *mut u8, bytes);
                }
                let status = if drv.execute(VIRTIO_BLK_T_OUT, lba, bytes).is_ok() {
                    0
                } else {
                    2
                };
                let _ = ipc_reply(status, bytes as u64, 0, 0, CAP_NONE);
            }
            blk::LABEL_BLK_FLUSH => {
                let status = if !flush_supported || drv.execute(VIRTIO_BLK_T_FLUSH, 0, 0).is_ok() {
                    0
                } else {
                    2
                };
                let _ = ipc_reply(status, 0, 0, 0, CAP_NONE);
            }
            blk::LABEL_BLK_SHUTDOWN => {
                let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);
                return 0;
            }
            _ => {
                let _ = ipc_reply(1, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(blk_main);
