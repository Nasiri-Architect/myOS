// boot/src/main.rs
#![no_std]
#![no_main]

mod arch;
mod elf;
mod serial;

use core::fmt::Write;
use core::mem::size_of;
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, Ordering};

use myos_abi::{
    BOOT_INFO_MAGIC, BOOT_INFO_VERSION, BootInfo, FramebufferInfo, HHDM_OFFSET,
    KERNEL_STACK_PAGES, KERNEL_STACK_TOP_VIRT, MemoryMapInfo, MemoryRegion, MemoryRegionKind,
    PAGE_SIZE, PixelFormat,
};
use uefi::boot::{self, AllocateType, MemoryType, OpenProtocolAttributes, OpenProtocolParams};
use uefi::mem::memory_map::MemoryMap;
use uefi::proto::console::gop::{GraphicsOutput, PixelFormat as UefiPixelFormat};
use uefi::proto::media::file::{File, FileAttribute, FileInfo, FileMode, FileType};
use uefi::table::cfg::ConfigTableEntry;
use uefi::{CStr16, Status, cstr16, entry};

const KERNEL_PATH_STR: &CStr16 = cstr16!("\\EFI\\myos\\kernel.elf");
const INITRAMFS_PATH_STR: &CStr16 = cstr16!("\\EFI\\myos\\initramfs.img");
const MEMORY_MAP_SLACK_ENTRIES: usize = 64;
const MIN_REGION_CAPACITY: usize = 256;
const PAGE_TABLE_POOL_MIN_PAGES: usize = 64;
const PAGE_TABLE_POOL_SLACK_PAGES: usize = 32;

/// Tracks ExitBootServices explicitly because `uefi::boot::are_boot_services_active`
/// is `pub(crate)` in `uefi 0.42.0`.
static BOOT_SERVICES_EXITED: AtomicBool = AtomicBool::new(false);

#[repr(C, align(8))]
struct AlignedInfoBuf([u8; 512]);

struct OwnedPages {
    ptr: NonNull<u8>,
    pages: usize,
}

impl OwnedPages {
    fn alloc_zeroed(pages: usize) -> Result<Self, &'static str> {
        if pages == 0 {
            return Err("Requested zero pages allocation");
        }
        let ptr = boot::allocate_pages(AllocateType::AnyPages, MemoryType::LOADER_DATA, pages)
            .map_err(|_| "UEFI AllocatePages failed")?;
        let byte_len = pages
            .checked_mul(PAGE_SIZE as usize)
            .ok_or("Allocation byte length overflow")?;
        // SAFETY: `ptr` points to `pages` freshly allocated writable 4 KiB pages.
        unsafe {
            ptr::write_bytes(ptr.as_ptr(), 0, byte_len);
        }
        Ok(Self { ptr, pages })
    }

    fn phys_addr(&self) -> u64 {
        self.ptr.as_ptr() as u64
    }

    fn leak(self) -> NonNull<u8> {
        let ptr = self.ptr;
        core::mem::forget(self);
        ptr
    }
}

impl Drop for OwnedPages {
    fn drop(&mut self) {
        if !BOOT_SERVICES_EXITED.load(Ordering::Acquire) {
            // SAFETY: Pages were allocated via `boot::allocate_pages`, boot services are
            // still active, and this instance uniquely owns them.
            let _ = unsafe { boot::free_pages(self.ptr, self.pages) };
        }
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo<'_>) -> ! {
    serial::init();
    let mut s = serial::Serial;
    let _ = writeln!(s, "\n[boot PANIC] {info}");
    arch::target::halt_forever();
}

fn log_str(msg: &str) {
    let mut s = serial::Serial;
    let _ = writeln!(s, "[boot] {msg}");
}

fn page_count_for(bytes: u64) -> Result<usize, &'static str> {
    let pages = bytes
        .checked_add(PAGE_SIZE - 1)
        .ok_or("Byte size overflow while rounding to pages")?
        / PAGE_SIZE;
    usize::try_from(pages).map_err(|_| "Page count does not fit usize")
}

/// Reads a regular file from the boot ESP via standard UEFI `SimpleFileSystem` to stay
/// compatible with firmware image loading and future Secure Boot signing.
fn read_esp_file(path: &CStr16, label: &str) -> Result<(OwnedPages, usize), &'static str> {
    let sfs_handle = boot::image_handle();
    let mut sfs = boot::get_image_file_system(sfs_handle)
        .map_err(|_| "Failed to open SimpleFileSystem for boot volume")?;
    let mut root = sfs
        .open_volume()
        .map_err(|_| "Failed to open ESP root volume")?;
    let file_handle = match root.open(path, FileMode::Read, FileAttribute::empty()) {
        Ok(h) => h,
        Err(err) => {
            let mut s = serial::Serial;
            let _ = writeln!(s, "[boot ERROR] Open failed for {label}: {:?}", err.status());
            return Err("Failed to open file on ESP");
        }
    };

    let mut file = match file_handle
        .into_type()
        .map_err(|_| "Failed to inspect ESP file type")?
    {
        FileType::Regular(f) => f,
        FileType::Dir(_) => return Err("Expected regular file on ESP, got directory"),
    };

    let mut info_buf = AlignedInfoBuf([0u8; 512]);
    let info = file
        .get_info::<FileInfo>(&mut info_buf.0)
        .map_err(|_| "Failed to read ESP FileInfo")?;
    let file_size_u64 = info.file_size();
    if file_size_u64 == 0 {
        return Err("ESP file is empty");
    }
    let file_size = usize::try_from(file_size_u64).map_err(|_| "ESP file size exceeds usize")?;
    let file_pages = page_count_for(file_size_u64)?;
    let buf_pages = OwnedPages::alloc_zeroed(file_pages)?;

    // SAFETY: `buf_pages` owns `file_pages * 4096 >= file_size` writable bytes.
    let buf = unsafe { core::slice::from_raw_parts_mut(buf_pages.ptr.as_ptr(), file_size) };
    let mut offset = 0usize;
    while offset < file_size {
        let read = file
            .read(&mut buf[offset..])
            .map_err(|_| "Failed reading ESP file")?;
        if read == 0 {
            return Err("Unexpected EOF reading ESP file");
        }
        offset += read;
    }

    Ok((buf_pages, file_size))
}

fn query_framebuffer() -> Result<FramebufferInfo, &'static str> {
    let handle = boot::get_handle_for_protocol::<GraphicsOutput>()
        .map_err(|_| "UEFI GOP handle not found")?;
    // SAFETY: `handle` comes directly from `get_handle_for_protocol`; non-exclusive
    // `GetProtocol` avoids disconnecting firmware console drivers, and `gop` drops
    // before ExitBootServices.
    let mut gop = unsafe {
        boot::open_protocol::<GraphicsOutput>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
        .map_err(|_| "Failed to open GOP protocol")?
    };

    let mode = gop.current_mode_info();
    let (width, height) = mode.resolution();
    let stride = mode.stride();
    let pixel_format = match mode.pixel_format() {
        UefiPixelFormat::Rgb => PixelFormat::Rgb,
        UefiPixelFormat::Bgr => PixelFormat::Bgr,
        UefiPixelFormat::Bitmask => PixelFormat::Bitmask,
        UefiPixelFormat::BltOnly => PixelFormat::BltOnly,
    };

    let mut fb = gop.frame_buffer();
    Ok(FramebufferInfo {
        phys_base: fb.as_mut_ptr() as u64,
        virt_base: 0,
        size: fb.size() as u64,
        width: u32::try_from(width).map_err(|_| "GOP width overflows u32")?,
        height: u32::try_from(height).map_err(|_| "GOP height overflows u32")?,
        stride: u32::try_from(stride).map_err(|_| "GOP stride overflows u32")?,
        pixel_format,
    })
}

fn find_acpi_rsdp() -> u64 {
    uefi::system::with_config_table(|entries| {
        if let Some(entry) = entries
            .iter()
            .find(|e| e.guid == ConfigTableEntry::ACPI2_GUID)
        {
            return entry.address as u64;
        }
        if let Some(entry) = entries
            .iter()
            .find(|e| e.guid == ConfigTableEntry::ACPI_GUID)
        {
            return entry.address as u64;
        }
        0
    })
}

fn find_runtime_services_phys() -> u64 {
    let Some(st) = uefi::table::system_table_raw() else {
        return 0;
    };
    // SAFETY: Called before `ExitBootServices`, so the global System Table pointer is
    // valid and aligned; only the raw pointer address is copied.
    unsafe { st.as_ref().runtime_services as u64 }
}

fn convert_memory_type(ty: MemoryType) -> MemoryRegionKind {
    match ty {
        MemoryType::CONVENTIONAL => MemoryRegionKind::Usable,
        MemoryType::LOADER_CODE
        | MemoryType::LOADER_DATA
        | MemoryType::BOOT_SERVICES_CODE
        | MemoryType::BOOT_SERVICES_DATA => MemoryRegionKind::BootloaderReclaimable,
        MemoryType::ACPI_RECLAIM => MemoryRegionKind::AcpiReclaimable,
        MemoryType::ACPI_NON_VOLATILE => MemoryRegionKind::AcpiNvs,
        MemoryType::RUNTIME_SERVICES_CODE => MemoryRegionKind::RuntimeServicesCode,
        MemoryType::RUNTIME_SERVICES_DATA => MemoryRegionKind::RuntimeServicesData,
        MemoryType::MMIO => MemoryRegionKind::Mmio,
        MemoryType::MMIO_PORT_SPACE => MemoryRegionKind::MmioPortSpace,
        MemoryType::PERSISTENT_MEMORY => MemoryRegionKind::Persistent,
        MemoryType::UNUSABLE => MemoryRegionKind::Unusable,
        _ => MemoryRegionKind::Reserved,
    }
}

/// Skip Reserved/MMIO/Unusable holes to keep page-table memory tiny on real hardware
/// and QEMU q35 (which exposes a 12 GiB Reserved block at 0x00fd_0000_0000).
fn should_direct_map(kind: MemoryRegionKind) -> bool {
    !matches!(
        kind,
        MemoryRegionKind::Mmio
            | MemoryRegionKind::MmioPortSpace
            | MemoryRegionKind::Reserved
            | MemoryRegionKind::Unusable
    )
}

fn estimate_pt_pool_pages(
    mmap_entry_count: usize,
    fb_size: u64,
    kernel_span_size: u64,
) -> usize {
    let fb_pts = usize::try_from((fb_size.div_ceil(PAGE_SIZE)).div_ceil(512)).unwrap_or(16);
    let kernel_pts =
        usize::try_from((kernel_span_size.div_ceil(PAGE_SIZE)).div_ceil(512)).unwrap_or(16);
    let ram_pds = mmap_entry_count.saturating_mul(2);
    let estimated = ram_pds
        .saturating_add(fb_pts)
        .saturating_add(kernel_pts)
        .saturating_add(PAGE_TABLE_POOL_SLACK_PAGES);
    estimated.max(PAGE_TABLE_POOL_MIN_PAGES)
}

fn boot_main() -> Result<(), &'static str> {
    serial::init();
    log_str("MyOS UEFI bootloader v0.2.0 starting");

    let _ = boot::set_watchdog_timer(0, 0x10000, None);

    let (kernel_file_pages, kernel_file_len) =
        read_esp_file(KERNEL_PATH_STR, "\\EFI\\myos\\kernel.elf")?;
    // SAFETY: `kernel_file_pages` holds `kernel_file_len` initialized bytes read from ESP.
    let kernel_file_bytes =
        unsafe { core::slice::from_raw_parts(kernel_file_pages.ptr.as_ptr(), kernel_file_len) };

    let parsed_elf = elf::ParsedElf::parse(kernel_file_bytes)?;
    {
        let mut s = serial::Serial;
        let _ = writeln!(
            s,
            "[boot] ELF64 OK: entry={:#x}, span={:#x}..{:#x}, segments={}",
            parsed_elf.entry, parsed_elf.min_page, parsed_elf.max_page, parsed_elf.segment_count
        );
    }

    let kernel_span_size = parsed_elf
        .max_page
        .checked_sub(parsed_elf.min_page)
        .ok_or("Kernel span underflow")?;
    let kernel_pages_count = page_count_for(kernel_span_size)?;
    let kernel_mem = OwnedPages::alloc_zeroed(kernel_pages_count)?;
    // SAFETY: `kernel_mem` owns `kernel_span_size` zeroed writable bytes.
    let kernel_dest = unsafe {
        core::slice::from_raw_parts_mut(kernel_mem.ptr.as_ptr(), kernel_span_size as usize)
    };
    parsed_elf.load_into(kernel_file_bytes, kernel_dest)?;
    drop(kernel_file_pages);

    let (initramfs_pages, initramfs_len) =
        read_esp_file(INITRAMFS_PATH_STR, "\\EFI\\myos\\initramfs.img")?;
    {
        let mut s = serial::Serial;
        let _ = writeln!(
            s,
            "[boot] initramfs loaded: phys={:#x}, size={} bytes",
            initramfs_pages.phys_addr(),
            initramfs_len
        );
    }

    let stack_pages = OwnedPages::alloc_zeroed(KERNEL_STACK_PAGES as usize)?;
    let boot_info_pages = OwnedPages::alloc_zeroed(1)?;
    let gdt_pages = OwnedPages::alloc_zeroed(1)?;

    let mut fb_info = query_framebuffer()?;
    {
        let mut s = serial::Serial;
        let _ = writeln!(
            s,
            "[boot] GOP: phys={:#x} size={:#x} {}x{} stride={} fmt={}",
            fb_info.phys_base,
            fb_info.size,
            fb_info.width,
            fb_info.height,
            fb_info.stride,
            fb_info.pixel_format.as_str()
        );
    }

    let acpi_rsdp_phys = find_acpi_rsdp();
    let efi_runtime_services_phys = find_runtime_services_phys();

    let pre_map = boot::memory_map(MemoryType::LOADER_DATA)
        .map_err(|_| "Failed to query initial UEFI memory map")?;
    let pre_count = pre_map.entries().count();
    let region_capacity = pre_count
        .saturating_add(MEMORY_MAP_SLACK_ENTRIES)
        .max(MIN_REGION_CAPACITY);
    let region_bytes = region_capacity
        .checked_mul(size_of::<MemoryRegion>())
        .ok_or("MemoryRegion array byte size overflow")?;
    let region_pages_count = page_count_for(region_bytes as u64)?;
    let pt_pool_pages_count = estimate_pt_pool_pages(pre_count, fb_info.size, kernel_span_size);
    drop(pre_map);

    let regions_mem = OwnedPages::alloc_zeroed(region_pages_count)?;
    let pt_pool_mem = OwnedPages::alloc_zeroed(pt_pool_pages_count)?;

    let kernel_phys_base = kernel_mem.phys_addr();
    let initramfs_phys = initramfs_pages.phys_addr();
    let initramfs_size = initramfs_len as u64;
    let stack_phys_base = stack_pages.phys_addr();
    let boot_info_phys = boot_info_pages.phys_addr();
    let gdt_phys = gdt_pages.phys_addr();
    let regions_phys = regions_mem.phys_addr();
    let pt_pool_phys = pt_pool_mem.phys_addr();

    let _ = kernel_mem.leak();
    let _ = initramfs_pages.leak();
    let _ = stack_pages.leak();
    let _ = boot_info_pages.leak();
    let _ = gdt_pages.leak();
    let _ = regions_mem.leak();
    let _ = pt_pool_mem.leak();

    log_str("Exiting UEFI Boot Services...");
    BOOT_SERVICES_EXITED.store(true, Ordering::Release);

    // SAFETY: All UEFI protocol handles and memory-map buffers were dropped above;
    // no UEFI boot service or stdout API is called past this point.
    let final_map = unsafe { boot::exit_boot_services(Some(MemoryType::LOADER_DATA)) };

    // SAFETY: `regions_phys` owns `region_pages_count` zeroed 4 KiB pages surviving exit.
    let regions_slice = unsafe {
        core::slice::from_raw_parts_mut(regions_phys as *mut MemoryRegion, region_capacity)
    };

    let mut region_count = 0usize;
    for desc in final_map.entries() {
        if region_count >= region_capacity {
            panic!("MemoryRegion capacity exceeded after ExitBootServices");
        }
        regions_slice[region_count] = MemoryRegion {
            phys_start: desc.phys_start,
            page_count: desc.page_count,
            kind: convert_memory_type(desc.ty),
            _reserved: 0,
        };
        region_count += 1;
    }

    core::mem::forget(final_map);

    let regions = &regions_slice[..region_count];
    let pt_layout = arch::target::BootMemoryLayout {
        kernel_phys_base,
        stack_phys_base,
        boot_info_phys,
        gdt_phys,
        regions_phys,
        regions_size: (region_pages_count as u64) * PAGE_SIZE,
        initramfs_phys,
        initramfs_size,
        pt_pool_phys,
        pt_pool_pages: pt_pool_pages_count,
        acpi_rsdp_phys,
        efi_runtime_services_phys,
        fb: &mut fb_info,
        elf: &parsed_elf,
        regions,
        direct_map_filter: should_direct_map,
    };

    let handoff = arch::target::prepare_handoff(pt_layout)?;

    let boot_info = BootInfo {
        magic: BOOT_INFO_MAGIC,
        version: BOOT_INFO_VERSION,
        _reserved: 0,
        framebuffer: fb_info,
        memory_map: MemoryMapInfo {
            regions_ptr: HHDM_OFFSET + regions_phys,
            region_count: region_count as u64,
            region_capacity: region_capacity as u64,
        },
        acpi_rsdp_phys,
        efi_runtime_services_phys,
        hhdm_offset: HHDM_OFFSET,
        kernel_phys_base,
        kernel_virt_base: parsed_elf.min_page,
        kernel_size: kernel_span_size,
        kernel_stack_top_virt: KERNEL_STACK_TOP_VIRT,
        initramfs_phys,
        initramfs_size,
    };

    // SAFETY: `boot_info_phys` points to a uniquely owned, page-aligned 4 KiB page.
    unsafe {
        ptr::write(boot_info_phys as *mut BootInfo, boot_info);
    }

    {
        let mut s = serial::Serial;
        let _ = writeln!(
            s,
            "[boot] Jumping to kernel at {:#x} (boot_info={:#x}, pml4={:#x}, regions={})",
            parsed_elf.entry,
            HHDM_OFFSET + boot_info_phys,
            handoff.pml4_phys,
            region_count
        );
    }

    // SAFETY: `prepare_handoff` mapped trampoline, HHDM, W^X kernel, guarded stack,
    // initramfs, and GOP framebuffer.
    unsafe {
        arch::target::jump_to_kernel(
            handoff.pml4_phys,
            handoff.gdtr_virt,
            KERNEL_STACK_TOP_VIRT,
            parsed_elf.entry,
            HHDM_OFFSET + boot_info_phys,
        );
    }
}

#[entry]
fn main() -> Status {
    match boot_main() {
        Ok(()) => Status::SUCCESS,
        Err(msg) => {
            serial::init();
            let mut s = serial::Serial;
            let _ = writeln!(s, "[boot ERROR] {msg}");
            if !BOOT_SERVICES_EXITED.load(Ordering::Acquire) {
                Status::LOAD_ERROR
            } else {
                arch::target::halt_forever()
            }
        }
    }
}
