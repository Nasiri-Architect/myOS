// boot/src/arch/x86_64/handoff.rs
//! Minimal 64-bit GDT setup and architectural handoff from bootloader to kernel.

use core::arch::asm;
use core::mem::size_of;
use core::ptr;

use myos_abi::HHDM_OFFSET;

/// Minimal 64-bit long-mode GDT (null, kernel code 0x08, kernel data 0x10).
/// Legacy 32-bit segments and TSS are omitted until Phase 2 needs interrupts/Ring 3.
const BOOT_GDT: [u64; 3] = [
    0x0000_0000_0000_0000, // 0x00: Null descriptor
    0x00AF_9A00_0000_FFFF, // 0x08: 64-bit Ring 0 code (L=1, D=0, P=1, E=1, RW=1)
    0x00CF_9200_0000_FFFF, // 0x10: Ring 0 data (P=1, E=0, RW=1)
];

#[repr(C, packed)]
struct Gdtr {
    limit: u16,
    base: u64,
}

#[repr(C)]
struct GdtPageLayout {
    entries: [u64; 3],
    gdtr: Gdtr,
}

/// Writes our owned 64-bit GDT and GDTR into `gdt_phys` and returns the HHDM virtual
/// address of the GDTR for `lgdt` after CR3 is switched.
///
/// # Safety
/// `gdt_phys` must point to a writable, identity-mapped, uniquely owned 4 KiB page
/// that also remains mapped at `HHDM_OFFSET + gdt_phys` in the new page tables.
pub unsafe fn write_boot_gdt(gdt_phys: u64) -> u64 {
    let gdt_virt = HHDM_OFFSET + gdt_phys;
    let layout = GdtPageLayout {
        entries: BOOT_GDT,
        gdtr: Gdtr {
            limit: (size_of::<[u64; 3]>() - 1) as u16,
            base: gdt_virt,
        },
    };
    // SAFETY: Caller guarantees `gdt_phys` points to a valid 4 KiB page; `GdtPageLayout`
    // is far smaller than 4096 bytes.
    unsafe {
        ptr::write(gdt_phys as *mut GdtPageLayout, layout);
    }
    gdt_virt + core::mem::offset_of!(GdtPageLayout, gdtr) as u64
}

/// Switches CR3, loads our 64-bit GDT, pivots onto the higher-half kernel stack, and
/// transfers control to `kmain(boot_info_virt)` using the System V AMD64 ABI.
///
/// # Safety
/// - `pml4_phys` must identity-map the instructions of this function so execution does
///   not fault immediately after `mov cr3`.
/// - `gdtr_virt` must point to a valid 64-bit GDTR whose entries reside in mapped memory.
/// - `stack_top_virt` must point to the top of a valid mapped read/write stack.
/// - `entry_virt` must point to the kernel entry function `extern "C" fn(*const BootInfo) -> !`.
/// - `boot_info_virt` must point to an initialized `BootInfo` mapped read-only in HHDM.
pub unsafe fn jump_to_kernel(
    pml4_phys: u64,
    gdtr_virt: u64,
    stack_top_virt: u64,
    entry_virt: u64,
    boot_info_virt: u64,
) -> ! {
    // SAFETY: Caller guarantees every mapping and ABI invariant above.
    // Explicit registers r12..r15 are used because `options(noreturn)` forbids `out(...)`,
    // leaving `rax` free as scratch for the far-return trampoline and segment reloads.
    unsafe {
        asm!(
            "cli",
            "mov cr3, r12",
            "lgdt [r13]",
            "push 0x08",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            "mov ax, 0x10",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "xor eax, eax",
            "mov fs, ax",
            "mov gs, ax",
            "mov rsp, r14",
            "and rsp, -16",
            // Push a zero dummy return address so `kmain` enters with `RSP % 16 == 8`
            // (matching System V AMD64 `call` semantics) and GDB backtraces stop cleanly.
            "push 0",
            "jmp r15",
            in("r12") pml4_phys,
            in("r13") gdtr_virt,
            in("r14") stack_top_virt,
            in("r15") entry_virt,
            in("rdi") boot_info_virt,
            options(noreturn),
        );
    }
}
