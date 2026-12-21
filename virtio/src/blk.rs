// virtio/src/blk.rs
//! Modern virtio-blk request headers, status codes, and config accessors.

use core::ptr;

use crate::ModernTransport;

pub const VIRTIO_BLK_F_FLUSH: u64 = 1 << 9;

pub const VIRTIO_BLK_T_IN: u32 = 0;
pub const VIRTIO_BLK_T_OUT: u32 = 1;
pub const VIRTIO_BLK_T_FLUSH: u32 = 4;

pub const VIRTIO_BLK_S_OK: u8 = 0;
pub const VIRTIO_BLK_S_IOERR: u8 = 1;
pub const VIRTIO_BLK_S_UNSUPP: u8 = 2;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VirtioBlkReqHeader {
    pub req_type: u32,
    pub reserved: u32,
    pub sector: u64,
}

impl ModernTransport {
    /// Reads block device capacity in 512-byte sectors from `virtio_blk_config`.
    pub fn blk_capacity_sectors(&self) -> u64 {
        // SAFETY: `device_va` maps `virtio_blk_config` where offset 0 holds `u64 capacity`.
        let lo = unsafe { ptr::read_volatile(self.device_va as *const u32) } as u64;
        let hi = unsafe { ptr::read_volatile((self.device_va + 4) as *const u32) } as u64;
        lo | (hi << 32)
    }
}
