// abi/src/lib.rs
#![no_std]

//! Shared ABI contract across bootloader, microkernel, services, and WASM host.

pub const BOOT_INFO_MAGIC: u64 = 0x4D59_4F53_424F_4F54;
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
pub const USER_STACK_PAGES: u64 = 16;

pub const CAP_NONE: u32 = u32::MAX;
pub const MAX_CAP_SLOTS: usize = 128;

pub const INITRAMFS_MAGIC: [u8; 8] = *b"MYOSINIT";
pub const INITRAMFS_NAME_LEN: usize = 32;

pub const COWFS_PART_TYPE_GUID: [u8; 16] = [
    0x53, 0x4F, 0x59, 0x4D, 0x4F, 0x43, 0x46, 0x57, 0x53, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x31,
];

pub const PKGSTORE_PART_TYPE_GUID: [u8; 16] = [
    0x53, 0x4F, 0x59, 0x4D, 0x50, 0x4B, 0x47, 0x53, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x30, 0x31,
];

pub const PKGSTORE_MAGIC: [u8; 8] = *b"MYOSPKGS";
pub const PKGSTORE_VERSION: u32 = 1;
pub const PKGSTORE_NAME_LEN: usize = 32;
pub const PKGSTORE_HEADER_SIZE: usize = 16;
pub const PKGSTORE_ENTRY_SIZE: usize = 48;
pub const PKGSTORE_MAX_ENTRIES: usize = 128;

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
    /// Caller ensures `self.validate()` returned `true` and `regions_ptr` is valid HHDM RAM.
    pub unsafe fn memory_regions(&self) -> &[MemoryRegion] {
        if self.memory_map.region_count == 0 {
            return &[];
        }
        let Ok(count) = usize::try_from(self.memory_map.region_count) else {
            return &[];
        };
        let ptr = self.memory_map.regions_ptr as *const MemoryRegion;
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
    pub const MAP_WRITE_THROUGH: u32 = 1 << 16;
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
    pub const IOPORT_READ: u64 = 22;
    pub const IOPORT_WRITE: u64 = 23;
    pub const PROC_KILL: u64 = 24;
    pub const NOTIFY_CREATE: u64 = 25;
    pub const NOTIFY_SIGNAL: u64 = 26;
    pub const NOTIFY_WAIT: u64 = 27;
    pub const TIMER_ARM: u64 = 28;
    pub const SYS_IDLE_STATS: u64 = 29;
}

pub mod notif {
    pub const EVENT: u64 = 1 << 0;
    pub const TIMER: u64 = 1 << 1;
    pub const DIRTY: u64 = 1 << 2;
    pub const OS_CTL: u64 = 1 << 3;
    pub const PORTAL: u64 = 1 << 4;
    pub const PKGMGR: u64 = 1 << 5;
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

    pub const INIT_SLOT_SELF: u32 = 0;
    pub const INIT_SLOT_MOD_BASE: u32 = 1;
    pub const INIT_SLOT_MOD_PKGMGR: u32 = 9;
    pub const INIT_SLOT_MOD_PANEL: u32 = 10;
    pub const INIT_SLOT_PUBKEY: u32 = 14;
    pub const INIT_SLOT_PCI_ROOT: u32 = 15;
    pub const INIT_SLOT_ECAM_MMIO: u32 = 16;
    pub const INIT_SLOT_FB_MMIO: u32 = 17;
    pub const INIT_SLOT_FB_INFO: u32 = 18;
    pub const INIT_SLOT_PS2_IOPORT: u32 = 19;
    pub const INIT_SLOT_PS2_IRQ_KBD: u32 = 20;
    pub const INIT_SLOT_PS2_IRQ_MOUSE: u32 = 21;
    pub const INIT_SLOT_MOD_TEST_PEER: u32 = 22;

    pub const SVC_SLOT_SELF: u32 = 0;
    pub const SVC_SLOT_EP: u32 = 1;
    pub const SVC_SLOT_SHM: u32 = 2;
    pub const SVC_SLOT_XFER: u32 = 3;
    pub const SVC_SLOT_RECV_TMP: u32 = 4;
}

pub mod pci {
    pub const LABEL_FIND_VIRTIO_BLK: u64 = 0x4001;
    pub const LABEL_GET_BLK_IRQ: u64 = 0x4002;
    pub const LABEL_FIND_VIRTIO_INPUT: u64 = 0x4003;
    pub const LABEL_GET_INPUT_IRQ: u64 = 0x4004;
    pub const LABEL_SHUTDOWN: u64 = 0x4FFF;

    pub const ECAM_MAP_VA: u64 = 0x0000_0000_3000_0000;
    pub const BAR_TMP_MAP_VA: u64 = 0x0000_0000_3800_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_PCI_ROOT: u32 = 2;
    pub const SLOT_ECAM_MMIO: u32 = 3;
    pub const SLOT_BLK_MMIO: u32 = 10;
    pub const SLOT_BLK_IRQ: u32 = 11;
    pub const SLOT_INPUT_MMIO: u32 = 12;
    pub const SLOT_INPUT_IRQ: u32 = 13;
    pub const SLOT_MSIX_MMIO: u32 = 14;
}

pub mod blk {
    pub const LABEL_BLK_INFO: u64 = 0x5001;
    pub const LABEL_BLK_READ: u64 = 0x5002;
    pub const LABEL_BLK_WRITE: u64 = 0x5003;
    pub const LABEL_BLK_FLUSH: u64 = 0x5004;
    pub const LABEL_BLK_SHUTDOWN: u64 = 0x5FFF;

    pub const SECTOR_SIZE: u64 = 512;
    pub const SHM_PAGES: u64 = 16;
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

pub mod fs {
    pub const LABEL_CREATE_VOL: u64 = 0x6001;
    pub const LABEL_OPEN_VOL: u64 = 0x6002;
    pub const LABEL_DELETE_VOL: u64 = 0x6003;
    pub const LABEL_SCAN_STATS: u64 = 0x6004;
    pub const LABEL_FORMAT_EXPLICIT: u64 = 0x6005;
    pub const LABEL_MOUNT_STATUS: u64 = 0x6006;
    pub const LABEL_SHUTDOWN: u64 = 0x6FFF;

    pub const FORMAT_CONFIRM_MAGIC: u64 = 0x4652_4D54_434F_5731; // "FRMTCOW1"

    pub const MOUNT_RW: u64 = 0;
    pub const MOUNT_RO_CORRUPT: u64 = 1;
    pub const MOUNT_RO_IO: u64 = 2;

    pub const LABEL_VOL_WRITE: u64 = 0x6101;
    pub const LABEL_VOL_READ: u64 = 0x6102;
    pub const LABEL_VOL_DELETE_FILE: u64 = 0x6103;
    pub const LABEL_VOL_SNAPSHOT: u64 = 0x6104;
    pub const LABEL_VOL_ROLLBACK: u64 = 0x6105;
    pub const LABEL_VOL_USAGE: u64 = 0x6106;
    pub const LABEL_VOL_GET_SHM: u64 = 0x6107;
    pub const LABEL_VOL_CLOSE: u64 = 0x6108;
    pub const LABEL_VOL_WRITE_AT: u64 = 0x6109;
    pub const LABEL_VOL_READ_AT: u64 = 0x610A;
    pub const LABEL_VOL_FILE_SIZE: u64 = 0x610B;

    pub const WRITE_FLAG_TRUNCATE: u64 = 1 << 0;

    /// Read-only badge exclusively for reading GPT Partition 3 (`MyOS Packages`).
    pub const BADGE_PKGSTORE: u64 = 0xFFFF_0000_0000_0001;
    pub const LABEL_PKGSTORE_GET_SHM: u64 = 0x6201;
    pub const LABEL_PKGSTORE_LIST: u64 = 0x6202;
    pub const LABEL_PKGSTORE_READ: u64 = 0x6203;
    pub const PKGSTORE_SHM_VA: u64 = 0x0000_0000_4400_0000;
    pub const PKGSTORE_LIST_ENTRY_SIZE: usize = 48;

    pub const SHM_PAGES: u64 = 16;
    pub const SHM_BYTES: u64 = SHM_PAGES * 4096;
    pub const NAME_OFF: usize = 0;
    pub const MAX_NAME_LEN: usize = 32;
    pub const DATA_OFF: usize = 64;
    pub const MAX_DATA_LEN: usize = (SHM_BYTES as usize) - DATA_OFF;

    pub const BLK_SHM_VA: u64 = 0x0000_0000_4000_0000;
    pub const FS_SHM_VA: u64 = 0x0000_0000_4100_0000;

    pub const MAX_OPEN_VOLS: usize = 16;
    pub const CLIENT_SHM_BASE: u64 = 0x0000_0000_4200_0000;
    pub const CLIENT_SHM_STRIDE: u64 = 0x0000_0000_0010_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_ADMIN_EP: u32 = 1;
    pub const SLOT_BLK_EP: u32 = 2;
    pub const SLOT_BLK_SHM: u32 = 3;
    pub const SLOT_VOL_EP: u32 = 5;
    pub const SLOT_VOL_DERIVE_TMP: u32 = 6;
    pub const SLOT_VOL_SHM_BASE: u32 = 16;
    pub const SLOT_PKGSTORE_SHM: u32 = 32;

    pub const FS_OK: u64 = 0;
    pub const FS_ERR_NOT_FOUND: u64 = 1;
    pub const FS_ERR_QUOTA: u64 = 2;
    pub const FS_ERR_INVALID_PATH: u64 = 3;
    pub const FS_ERR_NO_SPACE: u64 = 4;
    pub const FS_ERR_NO_SNAPSHOT: u64 = 5;
    pub const FS_ERR_CORRUPT: u64 = 6;
    pub const FS_ERR_IO: u64 = 7;
    pub const FS_ERR_FULL: u64 = 8;
    pub const FS_ERR_READ_ONLY: u64 = 9;
}

pub mod display {
    pub const LABEL_INFO: u64 = 0x7001;
    pub const LABEL_PRESENT_RECT: u64 = 0x7002;
    pub const LABEL_PRESENT_FULL: u64 = 0x7003;

    pub const FB_MMIO_VA: u64 = 0x0000_0000_5000_0000;
    pub const FB_INFO_VA: u64 = 0x0000_0000_5100_0000;
    pub const BACKBUF_VA: u64 = 0x0000_0000_5200_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_FB_MMIO: u32 = 2;
    pub const SLOT_FB_INFO: u32 = 3;
    pub const SLOT_BACKBUF: u32 = 4;

    #[repr(C)]
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
    pub struct DirtyRect {
        pub x: u32,
        pub y: u32,
        pub w: u32,
        pub h: u32,
    }
}

pub mod input {
    pub const LABEL_POLL: u64 = 0x7101;
    pub const LABEL_SET_LAYOUT: u64 = 0x7102;
    pub const LABEL_VIRTIO_HANDSHAKE: u64 = 0x7103;

    pub const KIND_NONE: u64 = 0;
    pub const KIND_KEY_DOWN: u64 = 1;
    pub const KIND_KEY_UP: u64 = 2;
    pub const KIND_MOUSE_MOVE: u64 = 3;
    pub const KIND_MOUSE_BTN: u64 = 4;
    pub const KIND_LAYOUT_CHANGED: u64 = 5;

    pub const LAYOUT_US: u64 = 0;
    pub const LAYOUT_FA: u64 = 1;

    pub const KEY_TAB: u32 = 0x0F;
    pub const KEY_F11: u32 = 0x57;
    pub const KEY_BACKSPACE: u32 = 0x0E;
    pub const KEY_ENTER: u32 = 0x1C;
    pub const KEY_SPACE: u32 = 0x39;
    pub const KEY_G: u32 = 0x22;

    pub const MOD_SHIFT: u32 = 1 << 0;
    pub const MOD_CTRL: u32 = 1 << 1;
    pub const MOD_ALT: u32 = 1 << 2;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_PS2_IOPORT: u32 = 2;
    pub const SLOT_IRQ_KBD: u32 = 3;
    pub const SLOT_IRQ_MOUSE: u32 = 4;
    pub const SLOT_VIRTIO_MMIO: u32 = 5;
    pub const SLOT_VIRTIO_IRQ: u32 = 6;
    pub const SLOT_DMA_VQ: u32 = 7;
    pub const SLOT_DMA_EV: u32 = 8;

    pub const MMIO_VA: u64 = 0x0000_0000_3600_0000;
    pub const DMA_VQ_VA: u64 = 0x0000_0000_3700_0000;
    pub const DMA_EV_VA: u64 = 0x0000_0000_3701_0000;
}

pub mod compositor {
    pub const LABEL_REGISTER_CLIENT: u64 = 0x7201;
    pub const LABEL_SET_GRID: u64 = 0x7202;
    pub const LABEL_TICK: u64 = 0x7203;
    pub const LABEL_REMOVE_CLIENT: u64 = 0x7204;
    pub const LABEL_SET_NOTIFY: u64 = 0x7205;

    pub const LABEL_CLIENT_POLL: u64 = 0x7301;
    pub const LABEL_CLIENT_COMMIT: u64 = 0x7302;
    pub const LABEL_CLIENT_SET_FULLSCREEN: u64 = 0x7303;
    pub const LABEL_CLIENT_SET_NOTIFY: u64 = 0x7304;

    pub const ERR_OK: u64 = 0;
    pub const ERR_FORBIDDEN: u64 = 1;
    pub const ERR_INVALID: u64 = 2;

    pub const EV_NONE: u64 = 0;
    pub const EV_RESIZE: u64 = 1;
    pub const EV_KEY_DOWN: u64 = 2;
    pub const EV_MOUSE_BTN: u64 = 3;
    pub const EV_FOCUS: u64 = 4;

    pub const MAX_CLIENTS: usize = 32;
    pub const CLIENT_SURFACE_VA: u64 = 0x0000_0000_6000_0000;
    pub const CLIENT_SURFACE_MAX_PAGES: u64 = 2048;
    pub const BACKBUF_MAX_PAGES: u64 = 16_384; // Up to 64 MiB (covers 4K 3840x2160x4).

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_CLIENT_EP: u32 = 2;
    pub const SLOT_DISPLAY_EP: u32 = 3;
    pub const SLOT_INPUT_EP: u32 = 4;
    pub const SLOT_BACKBUF: u32 = 5;
    pub const SLOT_INIT_NOTIFY: u32 = 6;
    pub const SLOT_DERIVE_TMP: u32 = 7;
    pub const SLOT_SURF_XFER_TMP: u32 = 8;
    pub const SLOT_RECV_TMP: u32 = 9;
    pub const SLOT_SURFACE_BASE: u32 = 16; // 16..48
    pub const SLOT_CLIENT_EP_PARENT_BASE: u32 = 48; // 48..80
    pub const SLOT_CLIENT_NOTIFY_BASE: u32 = 80; // 80..112

    #[inline]
    pub const fn make_client_badge(slot_idx: usize, generation: u64) -> u64 {
        ((slot_idx as u64) + 1) | (generation << 16)
    }

    #[inline]
    pub const fn unpack_client_badge(badge: u64) -> (usize, u64) {
        let slot = ((badge & 0xFFFF) as usize).saturating_sub(1);
        let generation = badge >> 16;
        (slot, generation)
    }

    #[inline]
    pub const fn pack_rect_u16(a: u16, b: u16, c: u16, d: u16) -> u64 {
        (a as u64) | ((b as u64) << 16) | ((c as u64) << 32) | ((d as u64) << 48)
    }

    #[inline]
    pub const fn unpack_rect_u16(v: u64) -> (u16, u16, u16, u16) {
        (v as u16, (v >> 16) as u16, (v >> 32) as u16, (v >> 48) as u16)
    }

    #[inline]
    pub const fn pack_u32_pair(a: u32, b: u32) -> u64 {
        (a as u64) | ((b as u64) << 32)
    }

    #[inline]
    pub const fn unpack_u32_pair(v: u64) -> (u32, u32) {
        (v as u32, (v >> 32) as u32)
    }
}

pub mod perm {
    pub const STORAGE: u32 = 1 << 0;
    pub const PORTAL: u32 = 1 << 1;
    pub const TEXT: u32 = 1 << 2;
    pub const INPUT: u32 = 1 << 3;
    pub const TIME: u32 = 1 << 4;
    pub const LOG: u32 = 1 << 5;
}

pub mod portal {
    pub const BADGE_APPROVER: u64 = 0xFFFF_0000_0000_0000;

    pub const LABEL_EXPORT: u64 = 0x7401;
    pub const LABEL_APPROVE: u64 = 0x7402;
    pub const LABEL_IMPORT: u64 = 0x7403;
    pub const LABEL_STATUS: u64 = 0x7404;
    pub const LABEL_REGISTER_CLIENT: u64 = 0x7405;
    pub const LABEL_GET_SHM: u64 = 0x7406;
    pub const LABEL_UNREGISTER_CLIENT: u64 = 0x7407;
    pub const LABEL_DENY: u64 = 0x7408;
    pub const LABEL_LIST_CLIENTS: u64 = 0x7409;
    pub const LABEL_GET_APPROVER_SHM: u64 = 0x740A;
    pub const LABEL_SET_APPROVER_NOTIFY: u64 = 0x740B;

    pub const ERR_OK: u64 = 0;
    pub const ERR_INVALID: u64 = 1;
    pub const ERR_FORBIDDEN: u64 = 2;

    pub const SHM_VA: u64 = 0x0000_0000_4300_0000;
    pub const SHM_PAGES: u64 = 16;
    pub const NAME_OFF: usize = 0;
    pub const MAX_NAME_LEN: usize = 32;
    pub const DATA_OFF: usize = 64;
    pub const MAX_DATA_LEN: usize = (SHM_PAGES as usize * 4096) - DATA_OFF;

    pub const APPROVER_SHM_VA: u64 = 0x0000_0000_4310_0000;
    pub const APPROVER_SHM_PAGES: u64 = 1;
    pub const APPROVER_SRC_NAME_OFF: usize = 0;
    pub const APPROVER_SRC_NAME_LEN_OFF: usize = 32;
    pub const APPROVER_DST_NAME_OFF: usize = 64;
    pub const APPROVER_DST_NAME_LEN_OFF: usize = 96;
    pub const APPROVER_CLIENTS_OFF: usize = 128;
    pub const CLIENT_ENTRY_SIZE: usize = 48;
    pub const MAX_CLIENT_LABEL_LEN: usize = 32;

    pub const MAX_CLIENTS: usize = 16;
    pub const CLIENT_SHM_BASE: u64 = 0x0000_0000_4400_0000;
    pub const CLIENT_SHM_STRIDE: u64 = 0x0000_0000_0010_0000;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_CLIENT_EP: u32 = 2;
    pub const SLOT_DERIVE_TMP: u32 = 6;
    pub const SLOT_APPROVER_NOTIFY: u32 = 7;
    pub const SLOT_APPROVER_SHM: u32 = 15;
    pub const SLOT_CLIENT_SHM_BASE: u32 = 16;
    pub const SLOT_CLIENT_EP_PARENT_BASE: u32 = 32;

    #[inline]
    pub const fn make_client_badge(slot_idx: usize, generation: u64) -> u64 {
        ((slot_idx as u64) + 1) | (generation << 16)
    }

    #[inline]
    pub const fn unpack_client_badge(badge: u64) -> (usize, u64) {
        let slot = ((badge & 0xFFFF) as usize).saturating_sub(1);
        let generation = badge >> 16;
        (slot, generation)
    }

    pub fn pack_app_id(id: &str) -> (u64, u64, u64) {
        let mut buf = [0u8; 24];
        let n = id.len().min(24);
        buf[..n].copy_from_slice(&id.as_bytes()[..n]);
        let w0 = u64::from_le_bytes([buf[0], buf[1], buf[2], buf[3], buf[4], buf[5], buf[6], buf[7]]);
        let w1 = u64::from_le_bytes([buf[8], buf[9], buf[10], buf[11], buf[12], buf[13], buf[14], buf[15]]);
        let w2 = u64::from_le_bytes([buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23]]);
        (w0, w1, w2)
    }

    pub fn unpack_app_id(w0: u64, w1: u64, w2: u64, out: &mut [u8; MAX_CLIENT_LABEL_LEN]) -> usize {
        let mut raw = [0u8; 24];
        raw[0..8].copy_from_slice(&w0.to_le_bytes());
        raw[8..16].copy_from_slice(&w1.to_le_bytes());
        raw[16..24].copy_from_slice(&w2.to_le_bytes());
        let len = raw.iter().position(|&b| b == 0).unwrap_or(24);
        out.fill(0);
        out[..len].copy_from_slice(&raw[..len]);
        len
    }
}

/// Private command mailbox shared solely between `os-panel` and `init` (P1-9).
pub mod os_ctl {
    pub const SHM_PAGES: u64 = 1;
    pub const INIT_SHM_VA: u64 = 0x0000_0000_4610_0000;
    pub const PANEL_SHM_VA: u64 = 0x0000_0000_4610_0000;

    pub const STATE_IDLE: u32 = 0;
    pub const STATE_PENDING: u32 = 1;
    pub const STATE_DONE: u32 = 2;

    pub const CMD_APP_LAUNCH: u32 = 1;
    pub const CMD_APP_UNINSTALL: u32 = 2;
    pub const CMD_APP_APPLY_PERMS: u32 = 3;
    pub const CMD_SET_GRID: u32 = 4;
    pub const CMD_SET_KBD_LAYOUT: u32 = 5;
    pub const CMD_APP_STATUS: u32 = 6;

    pub const OK: u64 = 0;
    pub const ERR_FAILED: u64 = 1;
    pub const ERR_FULL: u64 = 2;

    #[repr(C)]
    pub struct Mailbox {
        pub state: u32,
        pub cmd: u32,
        pub arg0: u64,
        pub arg1: u64,
        pub status: u64,
        pub res0: u64,
        pub res1: u64,
    }
}

pub mod pkgmgr {
    pub const LABEL_VERIFY_PKG: u64 = 0x7501;
    pub const LABEL_INSTALL_PKG: u64 = 0x7502;
    pub const LABEL_UNINSTALL_PKG: u64 = 0x7503;
    pub const LABEL_LIST_COUNT: u64 = 0x7504;
    pub const LABEL_UPDATE_PERMS: u64 = 0x7505;
    pub const LABEL_GET_LAUNCH_INFO: u64 = 0x7506;
    pub const LABEL_GET_PKG_BLOB: u64 = 0x7507;
    pub const LABEL_GET_PUBKEY: u64 = 0x7508;
    pub const LABEL_GET_META_SHM: u64 = 0x7509;
    pub const LABEL_LIST_AVAILABLE: u64 = 0x750A;
    pub const LABEL_LIST_APPS: u64 = 0x750B;
    pub const LABEL_FIND_APP: u64 = 0x750C;
    pub const LABEL_GET_MANIFEST: u64 = 0x750D;
    pub const LABEL_SET_PANEL_NOTIFY: u64 = 0x750E;

    pub const MAX_APPS: usize = 64;
    pub const MAX_APP_ID_LEN: usize = 32;
    pub const MAX_VERSION_LEN: usize = 16;
    pub const MAX_NAME_LEN: usize = 32;

    pub const MANIFEST_HDR_SIZE: usize = 72;
    pub const MANIFEST_PERM_ENTRY_SIZE: usize = 80;
    pub const MANIFEST_MAX_PERMS: usize = 8;
    pub const MANIFEST_REASON_MAX: usize = 72;

    pub const META_SHM_PAGES: u64 = 2; // 8 KiB
    pub const META_SHM_BYTES: usize = (META_SHM_PAGES as usize) * 4096;
    pub const META_SHM_VA: u64 = 0x0000_0000_4800_0000;
    pub const AVAIL_ENTRY_SIZE: usize = 48; // name[32], size(u64), _pad(u64)
    pub const APP_ENTRY_SIZE: usize = 96;

    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_EP: u32 = 1;
    pub const SLOT_FS_ADMIN_EP: u32 = 2;
    pub const SLOT_FS_PKGSTORE_EP: u32 = 3;
    pub const SLOT_PUBKEY_MEM: u32 = 4;
    pub const SLOT_PKGSTORE_SHM: u32 = 5;
    pub const SLOT_META_SHM: u32 = 6;
    pub const SLOT_PANEL_NOTIFY: u32 = 8;
    pub const SLOT_SYS_VOL: u32 = 15;
    pub const SLOT_APP_VOL_TMP: u32 = 16;
    pub const SLOT_XFER_TMP: u32 = 17;
    pub const SLOT_XFER_IMG: u32 = 18;
    pub const SLOT_SYS_VOL_SHM: u32 = 20;
    pub const SLOT_APP_VOL_SHM: u32 = 21;
    pub const SLOT_PUBKEY_XFER_TMP: u32 = 22;
    pub const SLOT_EXT_PKG_TMP: u32 = 23;
    pub const SLOT_META_XFER_TMP: u32 = 24;
    pub const SLOT_HEAP: u32 = 30;

    pub const PUBKEY_VA: u64 = 0x0000_0000_4300_0000;
    pub const IMG_BUILD_VA: u64 = 0x0000_0000_4600_0000;
    pub const EXT_PKG_VA: u64 = 0x0000_0000_4700_0000;
    pub const APP_SHM_VA: u64 = 0x0000_0000_4110_0000;

    pub const OK: u64 = 0;
    pub const ERR_INVALID_SIG: u64 = 1;
    pub const ERR_INVALID_PKG: u64 = 2;
    pub const ERR_NOT_INSTALLED: u64 = 3;
    pub const ERR_FS: u64 = 4;
    pub const ERR_TOO_LARGE: u64 = 5;
    pub const ERR_REGISTRY_FULL: u64 = 6;
    pub const ERR_NOT_FOUND: u64 = 7;
}

pub mod wasm_host {
    pub const SLOT_SELF: u32 = 0;
    pub const SLOT_COMP_EP: u32 = 1;
    pub const SLOT_PKG_MEM: u32 = 2;
    pub const SLOT_VOL_EP: u32 = 3;
    pub const SLOT_FS_SHM: u32 = 4;
    pub const SLOT_PORTAL_EP: u32 = 5;
    pub const SLOT_PORTAL_SHM: u32 = 6;
    pub const SLOT_SURF: u32 = 7;
    pub const SLOT_HEAP: u32 = 8;
    pub const SLOT_PUBKEY_MEM: u32 = 9;
    pub const SLOT_NOTIFY: u32 = 10;
    pub const SLOT_NOTIFY_SEND: u32 = 11;
    pub const SLOT_SURF_ALT: u32 = 12;

    pub const PKG_VA: u64 = 0x0000_0000_4800_0000;
    pub const PUBKEY_VA: u64 = 0x0000_0000_4880_0000;
    pub const HEAP_VA: u64 = 0x0000_0000_7000_0000;
    pub const HEAP_PAGES: u64 = 2560;
    pub const MAX_PKG_BYTES: usize = 1024 * 1024;
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn abi_layout_has_no_unexpected_padding() {
        assert_eq!(size_of::<InitramfsHeader>(), 16);
        assert_eq!(size_of::<InitramfsEntry>(), 48);
        assert_eq!(size_of::<FramebufferInfo>(), 40);
        assert_eq!(size_of::<MemoryRegion>(), 24);
        assert_eq!(size_of::<BootInfo>(), 152);
        assert_eq!(align_of::<BootInfo>(), 8);
        assert_eq!(size_of::<display::DirtyRect>(), 16);
        assert_ne!(COWFS_PART_TYPE_GUID, PKGSTORE_PART_TYPE_GUID);
        assert_ne!(fs::BADGE_PKGSTORE, 0);
        assert_ne!(fs::BADGE_PKGSTORE, portal::BADGE_APPROVER);
        assert!(compositor::MAX_CLIENTS >= 32);
        assert!(
            compositor::SLOT_SURFACE_BASE + compositor::MAX_CLIENTS as u32
                <= compositor::SLOT_CLIENT_EP_PARENT_BASE
        );
        assert!(
            compositor::SLOT_CLIENT_EP_PARENT_BASE + compositor::MAX_CLIENTS as u32
                <= compositor::SLOT_CLIENT_NOTIFY_BASE
        );
        assert!(
            compositor::SLOT_CLIENT_NOTIFY_BASE + compositor::MAX_CLIENTS as u32
                <= MAX_CAP_SLOTS as u32
        );
        assert!(pkgmgr::MAX_APPS >= 64);
        assert!(pkgmgr::MAX_APPS * pkgmgr::APP_ENTRY_SIZE <= pkgmgr::META_SHM_BYTES);
        assert!(PKGSTORE_MAX_ENTRIES * pkgmgr::AVAIL_ENTRY_SIZE <= pkgmgr::META_SHM_BYTES);
        assert!(
            pkgmgr::MANIFEST_HDR_SIZE
                + pkgmgr::MANIFEST_MAX_PERMS * pkgmgr::MANIFEST_PERM_ENTRY_SIZE
                <= pkgmgr::META_SHM_BYTES
        );
        assert!(size_of::<os_ctl::Mailbox>() <= PAGE_SIZE as usize);
    }

    #[test]
    fn pack_helpers_round_trip() {
        assert_eq!(unpack_cap_pair(pack_cap_pair(7, CAP_NONE)), (7, CAP_NONE));
        assert_eq!(
            compositor::unpack_rect_u16(compositor::pack_rect_u16(1, 2, 3, 4)),
            (1, 2, 3, 4)
        );
        assert_eq!(
            compositor::unpack_u32_pair(compositor::pack_u32_pair(1280, 800)),
            (1280, 800)
        );
        let b = compositor::make_client_badge(31, 42);
        assert_eq!(compositor::unpack_client_badge(b), (31, 42));
        let pb = portal::make_client_badge(11, 77);
        assert_eq!(portal::unpack_client_badge(pb), (11, 77));
        let (w0, w1, w2) = portal::pack_app_id("org.myos.editor");
        let mut out = [0u8; portal::MAX_CLIENT_LABEL_LEN];
        let len = portal::unpack_app_id(w0, w1, w2, &mut out);
        assert_eq!(&out[..len], b"org.myos.editor");
        assert_ne!(portal::BADGE_APPROVER, 0);
        assert_eq!(portal::BADGE_APPROVER & 0xFFFF, 0);
    }
}
