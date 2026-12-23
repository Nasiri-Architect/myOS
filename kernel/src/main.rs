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
use framebuffer::{Framebuffer, ScreenConsole};
use myos_abi::{BootInfo, FramebufferInfo, PAGE_SIZE, demo, rights};

const PANIC_BG: framebuffer::Color = framebuffer::Color::rgb(127, 29, 29);
const PANIC_FG: framebuffer::Color = framebuffer::Color::rgb(254, 242, 242);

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

fn fb_info_bytes(fb: &FramebufferInfo) -> [u8; core::mem::size_of::<FramebufferInfo>()] {
    // SAFETY: `FramebufferInfo` is `#[repr(C)]` plain data with zero padding.
    unsafe { core::mem::transmute_copy(fb) }
}

fn bootstrap_init_process(info: &BootInfo, mcfg: Option<acpi::McfgInfo>) {
    // SAFETY: Bootloader mapped `[initramfs_phys, initramfs_phys + initramfs_size)` in HHDM.
    let archive =
        unsafe { initramfs::Initramfs::from_phys(info.initramfs_phys, info.initramfs_size) }
            .expect("Invalid or missing initramfs archive");

    kprintln!("[initramfs] Found {} modules", archive.len());
    for i in 0..archive.len() {
        if let Some(entry) = archive.get(i) {
            kprintln!("  [mod {i}] {} ({} bytes)", entry.name, entry.bytes.len());
        }
    }

    let init_elf = archive
        .find("init")
        .expect("init binary missing from initramfs");
    let (init_pid, init_entry, init_stack) =
        task::create_user_process(init_elf, 16_384).expect("Failed spawning init");

    let mod_names = [
        "pci-bus",
        "display",
        "input",
        "compositor",
        "demo-color",
        "demo-text",
        "demo-crash",
    ];
    for (idx, name) in mod_names.iter().enumerate() {
        let bytes = archive
            .find(name)
            .expect("Required Phase 4 module missing from initramfs");
        let mem = MemoryObject::from_bytes(bytes).expect("OOM copying initramfs module");
        let cap = Capability::new_root(
            KernelObject::Memory(mem),
            rights::READ | rights::MAP | rights::DERIVE | rights::REVOKE,
        );
        task::insert_cap(init_pid, demo::INIT_SLOT_MOD_BASE + idx as u32, cap)
            .expect("Failed inserting module cap into init");
    }

    // Grant PCI root + ECAM MMIO strictly to `init` (transferred only to `pci-bus`).
    let mut ecam_bus_count = 0u64;
    if let Some(cfg) = mcfg {
        let pci_root = Capability::new_root(
            KernelObject::PciRoot,
            rights::MANAGE | rights::GRANT | rights::DERIVE | rights::REVOKE,
        );
        task::insert_cap(init_pid, demo::INIT_SLOT_PCI_ROOT, pci_root).unwrap();

        let ecam_pages = u64::from(cfg.bus_count) * 256;
        let ecam_mmio = Capability::new_root(
            KernelObject::Mmio {
                phys_base: cfg.ecam_phys_base,
                page_count: ecam_pages,
            },
            rights::READ | rights::WRITE | rights::MAP | rights::GRANT | rights::DERIVE | rights::REVOKE,
        );
        task::insert_cap(init_pid, demo::INIT_SLOT_ECAM_MMIO, ecam_mmio).unwrap();
        ecam_bus_count = u64::from(cfg.bus_count);
    }

    // Grant GOP linear framebuffer capability strictly to `init` -> `display`.
    let fb_phys_aligned = info.framebuffer.phys_base & !(PAGE_SIZE - 1);
    let fb_offset = info.framebuffer.phys_base - fb_phys_aligned;
    let fb_pages = (info.framebuffer.size + fb_offset).div_ceil(PAGE_SIZE).max(1);
    let fb_mmio = Capability::new_root(
        KernelObject::Mmio {
            phys_base: fb_phys_aligned,
            page_count: fb_pages,
        },
        rights::READ | rights::WRITE | rights::MAP | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    task::insert_cap(init_pid, demo::INIT_SLOT_FB_MMIO, fb_mmio).unwrap();

    let fb_bytes = fb_info_bytes(&info.framebuffer);
    let fb_info_mem = MemoryObject::from_bytes(&fb_bytes).expect("OOM fb info page");
    let fb_info_cap = Capability::new_root(
        KernelObject::Memory(fb_info_mem),
        rights::READ | rights::MAP | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    task::insert_cap(init_pid, demo::INIT_SLOT_FB_INFO, fb_info_cap).unwrap();

    // PS/2 fallback capabilities (ports 0x60..=0x64 + IRQ1 keyboard + IRQ12 mouse).
    let ps2_io = Capability::new_root(
        KernelObject::IoPort {
            base: 0x60,
            count: 5,
        },
        rights::READ | rights::WRITE | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    task::insert_cap(init_pid, demo::INIT_SLOT_PS2_IOPORT, ps2_io).unwrap();
    let irq_kbd = Capability::new_root(
        KernelObject::Irq(1),
        rights::IRQ_WAIT | rights::IRQ_ACK | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    task::insert_cap(init_pid, demo::INIT_SLOT_PS2_IRQ_KBD, irq_kbd).unwrap();
    let irq_mouse = Capability::new_root(
        KernelObject::Irq(12),
        rights::IRQ_WAIT | rights::IRQ_ACK | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    task::insert_cap(init_pid, demo::INIT_SLOT_PS2_IRQ_MOUSE, irq_mouse).unwrap();

    task::spawn_user_thread(init_pid, init_entry, init_stack, ecam_bus_count, 1)
        .expect("Failed creating init main thread");
    kprintln!(
        "[kernel] Spawned init pid={init_pid} fb={}x{} fmt={} tsc_khz={}",
        info.framebuffer.width,
        info.framebuffer.height,
        info.framebuffer.pixel_format.as_str(),
        arch::target::apic::tsc_khz()
    );
}

#[unsafe(no_mangle)]
pub extern "C" fn kmain(boot_info: *const BootInfo) -> ! {
    arch::target::Arch::init_early();

    if boot_info.is_null() || !(boot_info as usize).is_multiple_of(align_of::<BootInfo>()) {
        panic!("Invalid BootInfo pointer");
    }
    let info = unsafe { &*boot_info };
    if !info.validate() {
        panic!("BootInfo magic/version mismatch");
    }

    kprintln!(
        "[kernel] MyOS v0.4.0 ({}) microkernel starting",
        arch::target::Arch::arch_name()
    );
    if Framebuffer::from_info(&info.framebuffer).is_some() {
        console::register_framebuffer(&info.framebuffer);
    }

    arch::target::enable_fpu_sse();
    arch::target::gdt::init(info.kernel_stack_top_virt);
    arch::target::context::init_per_cpu(info.kernel_stack_top_virt);
    arch::target::idt::init();
    mm::init(info);
    cap::init_registry();
    task::init();

    let madt = acpi::parse_madt(info.acpi_rsdp_phys);
    let mcfg = acpi::parse_mcfg(info.acpi_rsdp_phys);
    arch::target::apic::init(&madt);
    arch::target::syscall::init();

    bootstrap_init_process(info, mcfg);
    task::start_scheduling();
}
