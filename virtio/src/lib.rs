// virtio/src/lib.rs
#![no_std]

//! Reusable modern virtio 1.x PCI transport crate (`no_std`, zero dependencies).
//! Legacy and transitional virtio interfaces are deliberately excluded.

pub mod blk;
pub mod queue;

use core::ptr;

pub const VIRTIO_PCI_VENDOR: u16 = 0x1AF4;
pub const VIRTIO_DEV_BLK_MODERN: u16 = 0x1042;

// Common configuration MMIO offsets (Virtio Spec 1.2, Section 4.1.4.3).
pub const COMMON_DEVICE_FEATURE_SELECT: usize = 0x00;
pub const COMMON_DEVICE_FEATURE: usize = 0x04;
pub const COMMON_DRIVER_FEATURE_SELECT: usize = 0x08;
pub const COMMON_DRIVER_FEATURE: usize = 0x0C;
pub const COMMON_MSIX_CONFIG: usize = 0x10;
pub const COMMON_NUM_QUEUES: usize = 0x12;
pub const COMMON_DEVICE_STATUS: usize = 0x14;
pub const COMMON_QUEUE_SELECT: usize = 0x16;
pub const COMMON_QUEUE_SIZE: usize = 0x18;
pub const COMMON_QUEUE_MSIX_VECTOR: usize = 0x1A;
pub const COMMON_QUEUE_ENABLE: usize = 0x1C;
pub const COMMON_QUEUE_NOTIFY_OFF: usize = 0x1E;
pub const COMMON_QUEUE_DESC: usize = 0x20;
pub const COMMON_QUEUE_DRIVER: usize = 0x28;
pub const COMMON_QUEUE_DEVICE: usize = 0x30;

// Device status flags.
pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FEATURES_OK: u8 = 8;

pub const VIRTIO_F_VERSION_1: u64 = 1 << 32;
pub const VIRTIO_NO_MSIX_VECTOR: u16 = 0xFFFF;

#[derive(Copy, Clone, Debug)]
pub struct ModernTransport {
    pub common_va: usize,
    pub notify_va: usize,
    pub isr_va: usize,
    pub device_va: usize,
    pub notify_off_multiplier: u32,
}

impl ModernTransport {
    #[inline]
    pub fn read_u8(&self, off: usize) -> u8 {
        // SAFETY: Caller maps the virtio MMIO BAR uncached RW at `common_va`.
        unsafe { ptr::read_volatile((self.common_va + off) as *const u8) }
    }

    #[inline]
    pub fn write_u8(&self, off: usize, val: u8) {
        unsafe { ptr::write_volatile((self.common_va + off) as *mut u8, val) }
    }

    #[inline]
    pub fn read_u16(&self, off: usize) -> u16 {
        unsafe { ptr::read_volatile((self.common_va + off) as *const u16) }
    }

    #[inline]
    pub fn write_u16(&self, off: usize, val: u16) {
        unsafe { ptr::write_volatile((self.common_va + off) as *mut u16, val) }
    }

    #[inline]
    pub fn read_u32(&self, off: usize) -> u32 {
        unsafe { ptr::read_volatile((self.common_va + off) as *const u32) }
    }

    #[inline]
    pub fn write_u32(&self, off: usize, val: u32) {
        unsafe { ptr::write_volatile((self.common_va + off) as *mut u32, val) }
    }

    #[inline]
    pub fn write_u64(&self, off: usize, val: u64) {
        // Split into two 32-bit writes for maximum compatibility with MMIO bridges.
        self.write_u32(off, val as u32);
        self.write_u32(off + 4, (val >> 32) as u32);
    }

    #[inline]
    pub fn clear_isr(&self) -> u8 {
        unsafe { ptr::read_volatile(self.isr_va as *const u8) }
    }

    pub fn reset(&self) {
        self.write_u8(COMMON_DEVICE_STATUS, 0);
        while self.read_u8(COMMON_DEVICE_STATUS) != 0 {
            core::hint::spin_loop();
        }
    }

    pub fn read_device_features(&self) -> u64 {
        self.write_u32(COMMON_DEVICE_FEATURE_SELECT, 0);
        let lo = self.read_u32(COMMON_DEVICE_FEATURE) as u64;
        self.write_u32(COMMON_DEVICE_FEATURE_SELECT, 1);
        let hi = self.read_u32(COMMON_DEVICE_FEATURE) as u64;
        lo | (hi << 32)
    }

    pub fn write_driver_features(&self, features: u64) {
        self.write_u32(COMMON_DRIVER_FEATURE_SELECT, 0);
        self.write_u32(COMMON_DRIVER_FEATURE, features as u32);
        self.write_u32(COMMON_DRIVER_FEATURE_SELECT, 1);
        self.write_u32(COMMON_DRIVER_FEATURE, (features >> 32) as u32);
    }

    /// Performs modern Virtio 1.x initialization and feature negotiation.
    /// Rejects any device that does not advertise `VIRTIO_F_VERSION_1`.
    pub fn negotiate_features(&self, desired: u64) -> Result<u64, &'static str> {
        self.reset();
        self.write_u8(COMMON_DEVICE_STATUS, STATUS_ACKNOWLEDGE);
        self.write_u8(COMMON_DEVICE_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

        let offered = self.read_device_features();
        if (offered & VIRTIO_F_VERSION_1) == 0 {
            return Err("Device does not advertise modern VIRTIO_F_VERSION_1");
        }
        let accepted = (offered & desired) | VIRTIO_F_VERSION_1;
        self.write_driver_features(accepted);

        self.write_u8(
            COMMON_DEVICE_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
        );
        if (self.read_u8(COMMON_DEVICE_STATUS) & STATUS_FEATURES_OK) == 0 {
            return Err("Device rejected negotiated virtio features");
        }
        Ok(accepted)
    }

    pub fn setup_queue(
        &self,
        queue_idx: u16,
        queue_size: u16,
        desc_phys: u64,
        avail_phys: u64,
        used_phys: u64,
        msix_vector: u16,
    ) -> Result<usize, &'static str> {
        let num_queues = self.read_u16(COMMON_NUM_QUEUES);
        if queue_idx >= num_queues {
            return Err("Queue index exceeds device num_queues");
        }
        self.write_u16(COMMON_MSIX_CONFIG, VIRTIO_NO_MSIX_VECTOR);
        self.write_u16(COMMON_QUEUE_SELECT, queue_idx);
        let max_size = self.read_u16(COMMON_QUEUE_SIZE);
        if max_size < queue_size || max_size == 0 {
            return Err("Device queue size smaller than requested");
        }
        self.write_u16(COMMON_QUEUE_SIZE, queue_size);
        self.write_u64(COMMON_QUEUE_DESC, desc_phys);
        self.write_u64(COMMON_QUEUE_DRIVER, avail_phys);
        self.write_u64(COMMON_QUEUE_DEVICE, used_phys);
        self.write_u16(COMMON_QUEUE_MSIX_VECTOR, msix_vector);
        if self.read_u16(COMMON_QUEUE_MSIX_VECTOR) != msix_vector {
            return Err("Device rejected queue MSI-X vector");
        }
        let notify_off = self.read_u16(COMMON_QUEUE_NOTIFY_OFF) as usize;
        self.write_u16(COMMON_QUEUE_ENABLE, 1);

        Ok(self.notify_va + notify_off * (self.notify_off_multiplier as usize))
    }

    pub fn set_driver_ok(&self) {
        let cur = self.read_u8(COMMON_DEVICE_STATUS);
        self.write_u8(COMMON_DEVICE_STATUS, cur | STATUS_DRIVER_OK);
    }

    #[inline]
    pub fn notify_queue(&self, notify_addr: usize, queue_idx: u16) {
        // SAFETY: `notify_addr` lies within the mapped virtio NOTIFY capability region.
        unsafe { ptr::write_volatile(notify_addr as *mut u16, queue_idx) }
    }
}
