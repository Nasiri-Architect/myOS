// kernel/src/main.rs
#![no_std]
#![no_main]

extern crate alloc;

mod acpi;
mod arch;
mod cap;
mod console;
mod elf_user;
mod font;
mod framebuffer;
mod initramfs;
mod ipc;
mod irq;
mod mm;
mod sync;
mod syscall;
mod task;

use core::fmt::Write;
use core::mem::align_of;
use core::panic::PanicInfo;

use arch::Architecture;
use cap::{Capability, KernelObject, MemoryObject};
use framebuffer::{Color, Framebuffer, ScreenConsole};
use myos_abi::{BootInfo, MemoryRegionKind, PAGE_SIZE, demo, rights};

const BG_COLOR: Color = Color::rgb(15, 23, 42);
const FG_PRIMARY: Color = Color::rgb(248, 250, 252);
const FG_MUTED: Color = Color::rgb(148, 163, 184);
const ACCENT_COLOR: Color = Color::rgb(56, 189, 248);
const PANIC_BG: Color = Color::rgb(127, 29, 29);
const PANIC_FG: Color = Color::rgb(254, 242, 242);

#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    arch::target::Arch::panic_serial_write("\n[KERNEL PANIC] ");
    let mut serial = arch::target::Arch::panic_serial();
    let _ = writeln!(serial, "{info}");

    if let Some(mut fb) = console::panic_framebuffer() {
        fb.clear(PANIC_BG);
        let mut screen = ScreenConsole::new(&mut fb, 16, 16, PANIC_FG, PANIC_BG, 2);
        let _ = writeln!(screen, "KERNEL PANIC");
        let _ = writeln!(screen, "{info}");
    }

    arch::target::Arch::halt_forever();
}

fn log_memory_summary(info: &BootInfo) {
    // SAFETY: `info.validate()` succeeded in `kmain`.
    let regions = unsafe { info.memory_regions() };
    let mut usable = 0u64;
    let mut reclaim = 0u64;
    for r in regions {
        match r.kind {
            MemoryRegionKind::Usable => usable = usable.saturating_add(r.byte_len()),
            MemoryRegionKind::BootloaderReclaimable => reclaim = reclaim.saturating_add(r.byte_len()),
            _ => {}
        }
    }
    let mib = 1024u64 * 1024;
    kprintln!(
        "[kernel] Memory: {} regions, usable={} MiB, boot-reclaim={} MiB, page={} B",
        regions.len(),
        usable / mib,
        reclaim / mib,
        PAGE_SIZE
    );
}

fn draw_banner(fb: &mut Framebuffer) {
    fb.clear(BG_COLOR);
    let title = "MyOS v0.3.0";
    let scale: u32 = if fb.width() >= 640 { 3 } else { 2 };
    let tw = (title.len() as u32) * font::GLYPH_WIDTH * scale;
    let th = font::GLYPH_HEIGHT * scale;
    let tx = fb.width().saturating_sub(tw) / 2;
    let ty = fb.height().saturating_sub(th) / 2;

    fb.fill_rect(tx, ty.saturating_sub(14), tw, 4, ACCENT_COLOR);
    fb.draw_str(tx, ty, title, FG_PRIMARY, BG_COLOR, scale);

    let mut screen = ScreenConsole::new(fb, 24, ty + th + 24, FG_MUTED, BG_COLOR, 2);
    let _ = writeln!(screen, "Microkernel | virtio-blk | cowfs");
    let _ = writeln!(
        screen,
        "FB {}x{} fmt={} (see COM1 serial)",
        screen.fb_width(),
        screen.fb_height(),
        screen.fb_format().as_str()
    );
}

fn bootstrap_init_process(info: &BootInfo, mcfg: Option<acpi::McfgInfo>) {
    // SAFETY: Bootloader mapped `[initramfs_phys, initramfs_phys + initramfs_size)` in HHDM.
    let archive = unsafe { initramfs::Initramfs::from_phys(info.initramfs_phys, info.initramfs_size) }
        .expect("Invalid or missing initramfs archive");

    kprintln!("[initramfs] Found {} modules", archive.len());
    for i in 0..archive.len() {
        if let Some(entry) = archive.get(i) {
            kprintln!("  [mod {i}] {} ({} bytes)", entry.name, entry.bytes.len());
        }
    }

    let init_elf = archive.find("init").expect("init binary missing from initramfs");
    let (init_pid, init_entry, init_stack) =
        task::create_user_process(init_elf, 512).expect("Failed spawning init");

    let mod_names = [
        "server",
        "client",
        "rogue",
        "crasher",
        "pci-bus",
        "virtio-blk",
        "cowfs",
        "fs-test",
    ];
    for (idx, name) in mod_names.iter().enumerate() {
        let bytes = archive.find(name).expect("Required service missing from initramfs");
        let mem = MemoryObject::from_bytes(bytes).expect("OOM copying initramfs module");
        let cap = Capability::new_root(
            KernelObject::Memory(mem),
            rights::READ | rights::MAP | rights::DERIVE | rights::REVOKE,
        );
        task::insert_cap(init_pid, demo::INIT_SLOT_MOD_BASE + idx as u32, cap)
            .expect("Failed inserting module cap into init");
    }

    // Grant PCI root + ECAM MMIO strictly to `init` (which transfers them only to `pci-bus`).
    let mut ecam_bus_count = 0u64;
    if let Some(cfg) = mcfg {
        let pci_root = Capability::new_root(
            KernelObject::PciRoot,
            rights::MANAGE | rights::GRANT | rights::DERIVE | rights::REVOKE,
        );
        task::insert_cap(init_pid, demo::INIT_SLOT_PCI_ROOT, pci_root)
            .expect("Failed inserting PciRoot cap into init");

        let ecam_pages = (u64::from(cfg.bus_count)) * 256; // 32 devs * 8 funcs * 4 KiB per bus.
        let ecam_mmio = Capability::new_root(
            KernelObject::Mmio {
                phys_base: cfg.ecam_phys_base,
                page_count: ecam_pages,
            },
            rights::READ | rights::WRITE | rights::MAP | rights::GRANT | rights::DERIVE | rights::REVOKE,
        );
        task::insert_cap(init_pid, demo::INIT_SLOT_ECAM_MMIO, ecam_mmio)
            .expect("Failed inserting ECAM MMIO cap into init");
        ecam_bus_count = u64::from(cfg.bus_count);
    }

    task::spawn_user_thread(init_pid, init_entry, init_stack, ecam_bus_count, 1)
        .expect("Failed creating init main thread");
    kprintln!("[kernel] Spawned init pid={init_pid} entry={init_entry:#x} ecam_buses={ecam_bus_count}");
}

#[unsafe(no_mangle)]
pub extern "C" fn kmain(boot_info: *const BootInfo) -> ! {
    arch::target::Arch::init_early();

    if boot_info.is_null() || !(boot_info as usize).is_multiple_of(align_of::<BootInfo>()) {
        panic!("Invalid BootInfo pointer");
    }
    // SAFETY: Validated non-null aligned HHDM pointer initialized by bootloader.
    let info = unsafe { &*boot_info };
    if !info.validate() {
        panic!("BootInfo magic/version mismatch");
    }

    kprintln!("[kernel] MyOS v0.3.0 ({}) microkernel starting", arch::target::Arch::arch_name());
    log_memory_summary(info);

    if let Some(mut fb) = Framebuffer::from_info(&info.framebuffer) {
        console::register_framebuffer(&info.framebuffer);
        draw_banner(&mut fb);
    }

    arch::target::gdt::init(info.kernel_stack_top_virt);
    arch::target::context::init_per_cpu(info.kernel_stack_top_virt);
    arch::target::idt::init();
    mm::init(info);
    cap::init_registry();
    task::init();

    let madt = acpi::parse_madt(info.acpi_rsdp_phys);
    let mcfg = acpi::parse_mcfg(info.acpi_rsdp_phys);
    kprintln!(
        "[acpi] MADT lapic={:#x} ioapic={:#x}; MCFG={:?}",
        madt.lapic_phys,
        madt.ioapic_phys,
        mcfg
    );

    arch::target::apic::init(&madt);
    arch::target::syscall::init();
    bootstrap_init_process(info, mcfg);
    task::start_scheduling();
}
