// abi/src/lib.rs
#![no_std]

//! Shared ABI contract between bootloader, microkernel, drivers, and user services.

pub const BOOT_INFO_MAGIC: u64 = 0x4D59_4F53_424F_4F54; // "MYOSBOOT"
pub const BOOT_INFO_VERSION: u32 = 2;

pub const PAGE_SIZE: u64 = 4096;

pub const KERNEL_VIRT_BASE: u64 = 0xFFFF_FFFF_8000_0000;
pub const KERNEL_STACK_TOP_VIRT: u64 = 0xFFFF_FFFF_C010_0000;
pub const KERNEL_STACK_PAGES: u64 = 16;
pub const HHDM_OFFSET: u64 = 0xFFFF_8000_0000_0000;
pub const FRAMEBUFFER_VIRT_BASE: u64 = 0xFFFF_C000_0000_0000;
pub const KERNEL_HEAP_VIRT_BASE: u64 = 0xFFFF_D000_0000_0000;
pub const KERNEL_MMIO_VIRT_BASE: u64 = 0xFFFF_E000_0000_0000;
pub const USER_SPACE_MAX: u64 = 0x0000_8000_0000_0000;
pub const USER_STACK_TOP: u64 = 0x0000_0000_7FFF_F000;
pub const USER_STACK_PAGES: u64 = 8;

pub const CAP_NONE: u32 = u32::MAX;
pub const MAX_CAP_SLOTS: usize = 64;

pub const INITRAMFS_MAGIC: [u8; 8] = *b"MYOSINIT";
pub const INITRAMFS_NAME_LEN: usize = 32;

/// Deterministic GPT partition type GUID for the `cowfs` user-data partition:
/// `4D594F53-434F-5746-5330-303030303031` in UEFI mixed-endian byte order.
pub const COWFS_PART_TYPE_GUID: [u8; 16] = [
    0x53, 0x4F, 0x59, 0x4D, 0x4F, 0x43, 0x46, 0x57, 0x53, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x31,
];

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct InitramfsHeader {
    pub magic: [u8; 8],
    pub entry_count: u32,
    pub _reserved: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct InitramfsEntry {
    pub name: [u8; INITRAMFS_NAME_LEN],
    pub offset: u64,
    pub size: u64,
}

#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    Rgb = 0,
    Bgr = 1,
    Bitmask = 2,
    BltOnly = 3,
}

impl PixelFormat {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rgb => "RGB",
            Self::Bgr => "BGR",
            Self::Bitmask => "Bitmask",
            Self::BltOnly => "BltOnly",
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FramebufferInfo {
    pub phys_base: u64,
    pub virt_base: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub pixel_format: PixelFormat,
}

#[repr(u32)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MemoryRegionKind {
    Usable = 0,
    BootloaderReclaimable = 1,
    AcpiReclaimable = 2,
    AcpiNvs = 3,
    RuntimeServicesCode = 4,
    RuntimeServicesData = 5,
    Mmio = 6,
    MmioPortSpace = 7,
    Reserved = 8,
    Persistent = 9,
    Unusable = 10,
}

impl MemoryRegionKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Usable => "Usable",
            Self::BootloaderReclaimable => "BootloaderReclaimable",
            Self::AcpiReclaimable => "AcpiReclaimable",
            Self::AcpiNvs => "AcpiNvs",
            Self::RuntimeServicesCode => "RuntimeServicesCode",
            Self::RuntimeServicesData => "RuntimeServicesData",
            Self::Mmio => "Mmio",
            Self::MmioPortSpace => "MmioPortSpace",
            Self::Reserved => "Reserved",
            Self::Persistent => "Persistent",
            Self::Unusable => "Unusable",
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MemoryRegion {
    pub phys_start: u64,
    pub page_count: u64,
    pub kind: MemoryRegionKind,
    pub _reserved: u32,
}

impl MemoryRegion {
    pub const fn byte_len(&self) -> u64 {
        self.page_count.saturating_mul(PAGE_SIZE)
    }

    pub const fn phys_end(&self) -> u64 {
        self.phys_start.saturating_add(self.byte_len())
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MemoryMapInfo {
    pub regions_ptr: u64,
    pub region_count: u64,
    pub region_capacity: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BootInfo {
    pub magic: u64,
    pub version: u32,
    pub _reserved: u32,
    pub framebuffer: FramebufferInfo,
    pub memory_map: MemoryMapInfo,
    pub acpi_rsdp_phys: u64,
    pub efi_runtime_services_phys: u64,
    pub hhdm_offset: u64,
    pub kernel_phys_base: u64,
    pub kernel_virt_base: u64,
    pub kernel_size: u64,
    pub kernel_stack_top_virt: u64,
    pub initramfs_phys: u64,
    pub initramfs_size: u64,
}

impl BootInfo {
    pub const fn validate(&self) -> bool {
        if self.magic != BOOT_INFO_MAGIC || self.version != BOOT_INFO_VERSION {
            return false;
        }
        if self.hhdm_offset == 0 || self.kernel_virt_base == 0 {
            return false;
        }
        if self.memory_map.region_count > self.memory_map.region_capacity {
            return false;
        }
        if self.memory_map.region_count > 0 && self.memory_map.regions_ptr == 0 {
            return false;
        }
        if self.initramfs_size > 0 && self.initramfs_phys == 0 {
            return false;
        }
        true
    }

    /// # Safety
    /// Caller must ensure `self.validate()` returned `true` and that `regions_ptr`
    /// points to a valid immutable HHDM-mapped slice of `region_count` entries.
    pub unsafe fn memory_regions(&self) -> &[MemoryRegion] {
        if self.memory_map.region_count == 0 {
            return &[];
        }
        let Ok(count) = usize::try_from(self.memory_map.region_count) else {
            return &[];
        };
        let ptr = self.memory_map.regions_ptr as *const MemoryRegion;
        // SAFETY: Caller guarantees mapping, alignment, initialization, and non-aliasing.
        unsafe { core::slice::from_raw_parts(ptr, count) }
    }
}

pub type KernelEntry = extern "C" fn(boot_info: *const BootInfo) -> !;

pub mod rights {
    pub const READ: u32 = 1 << 0;
    pub const WRITE: u32 = 1 << 1;
    pub const EXECUTE: u32 = 1 << 2;
    pub const SEND: u32 = 1 << 3;
    pub const RECV: u32 = 1 << 4;
    pub const MAP: u32 = 1 << 5;
    pub const GRANT: u32 = 1 << 6;
    pub const DERIVE: u32 = 1 << 7;
    pub const REVOKE: u32 = 1 << 8;
    pub const IRQ_WAIT: u32 = 1 << 9;
    pub const IRQ_ACK: u32 = 1 << 10;
    pub const MANAGE: u32 = 1 << 11;
    pub const ALL: u32 = (1 << 12) - 1;
}

pub mod syscall {
    pub const DEBUG_LOG: u64 = 0;
    pub const YIELD: u64 = 1;
    pub const THREAD_EXIT: u64 = 2;
    pub const THREAD_CREATE: u64 = 3;
    pub const IPC_SEND: u64 = 4;
    pub const IPC_RECV: u64 = 5;
    pub const IPC_CALL: u64 = 6;
    pub const IPC_REPLY: u64 = 7;
    pub const CAP_DERIVE: u64 = 8;
    pub const CAP_GRANT: u64 = 9;
    pub const CAP_REVOKE: u64 = 10;
    pub const CAP_DROP: u64 = 11;
    pub const MEM_CREATE: u64 = 12;
    pub const MEM_MAP: u64 = 13;
    pub const MEM_UNMAP: u64 = 14;
    pub const IRQ_WAIT: u64 = 15;
    pub const IRQ_ACK: u64 = 16;
    pub const PROC_SPAWN: u64 = 17;
    pub const EP_CREATE: u64 = 18;
    pub const DMA_ALLOC: u64 = 19;
    pub const MMIO_CREATE: u64 = 20;
    pub const IRQ_ALLOC: u64 = 21;
}

#[repr(i64)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SysError {
    InvalidSyscall = -1,
    InvalidArg = -2,
    InvalidCapability = -3,
    MissingRights = -4,
    WrongObjectType = -5,
    SlotOccupied = -6,
    OutOfMemory = -7,
    QuotaExceeded = -8,
    InvalidAddress = -9,
    InvalidElf = -10,
    InvalidState = -11,
    PeerExited = -12,
    Fault = -13,
    NotFound = -14,
}

impl SysError {
    pub const fn code(self) -> i64 {
        self as i64
    }
}

#[inline]
pub const fn pack_cap_pair(send_cap: u32, recv_cap: u32) -> u64 {
    (send_cap as u64) | ((recv_cap as u64) << 32)
}

#[inline]
pub const fn unpack_cap_pair(packed: u64) -> (u32, u32) {
    (packed as u32, (packed >> 32) as u32)
}

pub mod demo {
    pub const SHM_VIRT_ADDR: u64 = 0x0000_0000_4000_0000;
    pub const XFER_VIRT_ADDR: u64 = 0x0000_0000_4100_0000;
    pub const XFER_MAGIC: u64 = 0xABCD_1234_5678_90EF;

    pub const LABEL_ECHO: u64 = 0x1001;
    pub const LABEL_ECHO_REPLY: u64 = 0x1002;
    pub const LABEL_BENCH: u64 = 0x2001;
    pub const LABEL_XFER_MEM: u64 = 0x3001;
    pub const LABEL_SHUTDOWN: u64 = 0xFFFF;

    // Initial capabilities handed to `init` by the kernel.
    pub const INIT_SLOT_SELF: u32 = 0;
    pub const INIT_SLOT_MOD_BASE: u32 = 1; // slots 1..=8 (8 initramfs modules)
    pub const INIT_SLOT_PCI_ROOT: u32 = 9;
    pub const INIT_SLOT_ECAM_MMIO: u32 = 10;

    pub const SVC_SLOT_SELF: u32 = 0;
    pub const SVC_SLOT_EP: u32 = 1;
    pub const SVC_SLOT_SHM: u32 = 2;
    pub const SVC_SLOT_XFER: u32 = 3;
    pub const SVC_SLOT_RECV_TMP: u32 = 4;
}

/// PCI bus manager IPC protocol (`pci-bus`).
pub mod pci {
    pub const LABEL_FIND_VIRTIO_BLK: u64 = 0x4001;
    pub const LABEL_GET_BLK_IRQ: u64 = 0x4002;
    pub const LABEL_SHUTDOWN: u64 = 0x4FFF;

    pub const ECAM_MAP_VA: u64 = 0x0000_0000_3000_0000;
    pub const BAR_TMP_MAP_VA: u64 = 0x0000_0000_3800_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_PCI_ROOT: u32 = 2;
    pub const SLOT_ECAM_MMIO: u32 = 3;
    pub const SLOT_TMP_MMIO: u32 = 10;
    pub const SLOT_TMP_IRQ: u32 = 11;
    pub const SLOT_MSIX_MMIO: u32 = 12;
}

/// Block device IPC protocol (`virtio-blk`).
pub mod blk {
    pub const LABEL_BLK_INFO: u64 = 0x5001;
    pub const LABEL_BLK_READ: u64 = 0x5002;
    pub const LABEL_BLK_WRITE: u64 = 0x5003;
    pub const LABEL_BLK_FLUSH: u64 = 0x5004;
    pub const LABEL_BLK_SHUTDOWN: u64 = 0x5FFF;

    pub const SECTOR_SIZE: u64 = 512;
    pub const SHM_PAGES: u64 = 16; // 64 KiB bulk I/O shared buffer.
    pub const SHM_BYTES: u64 = SHM_PAGES * 4096;

    pub const MMIO_VA: u64 = 0x0000_0000_3400_0000;
    pub const DMA_VQ_VA: u64 = 0x0000_0000_3500_0000;
    pub const DMA_HDR_VA: u64 = 0x0000_0000_3501_0000;
    pub const DMA_DATA_VA: u64 = 0x0000_0000_3502_0000;
    pub const SHM_VA: u64 = 0x0000_0000_4000_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_MMIO: u32 = 2;
    pub const SLOT_IRQ: u32 = 3;
    pub const SLOT_SHM: u32 = 4;
    pub const SLOT_DMA_VQ: u32 = 5;
    pub const SLOT_DMA_HDR: u32 = 6;
    pub const SLOT_DMA_DATA: u32 = 7;
}

/// `cowfs` admin and per-volume badged endpoint IPC protocol.
pub mod fs {
    // Admin endpoint opcodes (restricted to init / package manager / fs-test harness).
    pub const LABEL_CREATE_VOL: u64 = 0x6001;
    pub const LABEL_OPEN_VOL: u64 = 0x6002;
    pub const LABEL_DELETE_VOL: u64 = 0x6003;
    pub const LABEL_SCAN_STATS: u64 = 0x6004;
    pub const LABEL_SHUTDOWN: u64 = 0x6FFF;

    // Per-volume badged endpoint opcodes (volume bound unforgeably by kernel badge).
    pub const LABEL_VOL_WRITE: u64 = 0x6101;
    pub const LABEL_VOL_READ: u64 = 0x6102;
    pub const LABEL_VOL_DELETE_FILE: u64 = 0x6103;
    pub const LABEL_VOL_SNAPSHOT: u64 = 0x6104;
    pub const LABEL_VOL_ROLLBACK: u64 = 0x6105;
    pub const LABEL_VOL_USAGE: u64 = 0x6106;

    pub const SHM_PAGES: u64 = 16; // 64 KiB shared transfer window between cowfs and clients.
    pub const SHM_BYTES: u64 = SHM_PAGES * 4096;
    pub const NAME_OFF: usize = 0;
    pub const MAX_NAME_LEN: usize = 32;
    pub const DATA_OFF: usize = 64;
    pub const MAX_DATA_LEN: usize = (SHM_BYTES as usize) - DATA_OFF;

    pub const BLK_SHM_VA: u64 = 0x0000_0000_4000_0000;
    pub const FS_SHM_VA: u64 = 0x0000_0000_4100_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_ADMIN_EP: u32 = 1;
    pub const SLOT_BLK_EP: u32 = 2;
    pub const SLOT_BLK_SHM: u32 = 3;
    pub const SLOT_FS_SHM: u32 = 4;
    pub const SLOT_VOL_EP: u32 = 5;
    pub const SLOT_VOL_DERIVE_TMP: u32 = 6;

    // Error codes returned in `label` (or negative status).
    pub const FS_OK: u64 = 0;
    pub const FS_ERR_NOT_FOUND: u64 = 1;
    pub const FS_ERR_QUOTA: u64 = 2;
    pub const FS_ERR_INVALID_PATH: u64 = 3;
    pub const FS_ERR_NO_SPACE: u64 = 4;
    pub const FS_ERR_NO_SNAPSHOT: u64 = 5;
    pub const FS_ERR_CORRUPT: u64 = 6;
    pub const FS_ERR_IO: u64 = 7;
    pub const FS_ERR_FULL: u64 = 8;
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn abi_layout_has_no_unexpected_padding() {
        assert_eq!(size_of::<InitramfsHeader>(), 16);
        assert_eq!(size_of::<InitramfsEntry>(), 48);
        assert_eq!(size_of::<PixelFormat>(), 4);
        assert_eq!(size_of::<FramebufferInfo>(), 40);
        assert_eq!(align_of::<FramebufferInfo>(), 8);
        assert_eq!(size_of::<MemoryRegionKind>(), 4);
        assert_eq!(size_of::<MemoryRegion>(), 24);
        assert_eq!(align_of::<MemoryRegion>(), 8);
        assert_eq!(size_of::<MemoryMapInfo>(), 24);
        assert_eq!(size_of::<BootInfo>(), 152);
        assert_eq!(align_of::<BootInfo>(), 8);
    }

    #[test]
    fn cap_pair_round_trip() {
        let p = pack_cap_pair(7, CAP_NONE);
        assert_eq!(unpack_cap_pair(p), (7, CAP_NONE));
    }

    #[test]
    fn boot_info_validation() {
        let mut info = BootInfo {
            magic: BOOT_INFO_MAGIC,
            version: BOOT_INFO_VERSION,
            _reserved: 0,
            framebuffer: FramebufferInfo {
                phys_base: 0,
                virt_base: 0,
                size: 0,
                width: 0,
                height: 0,
                stride: 0,
                pixel_format: PixelFormat::Bgr,
            },
            memory_map: MemoryMapInfo {
                regions_ptr: 0,
                region_count: 0,
                region_capacity: 16,
            },
            acpi_rsdp_phys: 0,
            efi_runtime_services_phys: 0,
            hhdm_offset: HHDM_OFFSET,
            kernel_phys_base: 0x100000,
            kernel_virt_base: KERNEL_VIRT_BASE,
            kernel_size: 4096,
            kernel_stack_top_virt: KERNEL_STACK_TOP_VIRT,
            initramfs_phys: 0,
            initramfs_size: 0,
        };
        assert!(info.validate());
        info.initramfs_size = 4096;
        assert!(!info.validate());
        info.initramfs_phys = 0x200000;
        assert!(info.validate());
    }
}
