// kernel/src/arch/x86_64/gdt.rs
//! 64-bit GDT and TSS with dedicated IST1 stack for double-fault isolation.
//!
//! Selector ordering matches x86_64 `STAR` MSR rules for `syscall`/`sysretq`:
//!   0x00: null
//!   0x08: kernel code (DPL 0)
//!   0x10: kernel data (DPL 0)
//!   0x18: user data   (DPL 3, selector 0x1B)
//!   0x20: user code   (DPL 3, selector 0x23)
//!   0x28: 64-bit TSS  (16 bytes, occupies entries 5 and 6)

use core::arch::asm;
use core::cell::UnsafeCell;
use core::mem::size_of;

pub const KERNEL_CS: u16 = 0x08;
pub const KERNEL_DS: u16 = 0x10;
pub const USER_DS: u16 = 0x1B;
pub const USER_CS: u16 = 0x23;
pub const TSS_SEL: u16 = 0x28;

const IST_STACK_SIZE: usize = 16 * 1024;

#[repr(C, align(16))]
struct IstStack([u8; IST_STACK_SIZE]);

#[repr(C, packed)]
struct TaskStateSegment {
    _reserved0: u32,
    rsp: [u64; 3],
    _reserved1: u64,
    ist: [u64; 7],
    _reserved2: u64,
    _reserved3: u16,
    iomap_base: u16,
}

impl TaskStateSegment {
    const fn new() -> Self {
        Self {
            _reserved0: 0,
            rsp: [0; 3],
            _reserved1: 0,
            ist: [0; 7],
            _reserved2: 0,
            _reserved3: 0,
            // Denies direct Ring 3 port I/O by default (size exceeds limit).
            iomap_base: size_of::<Self>() as u16,
        }
    }
}

#[repr(C, align(16))]
struct GdtTable {
    entries: [u64; 7],
}

#[repr(C, packed)]
struct DescriptorTablePtr {
    limit: u16,
    base: u64,
}

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: Initialized once during single-core boot; TSS.rsp[0] is updated only with
// interrupts masked during context switch.
unsafe impl<T> Sync for SyncCell<T> {}

static TSS: SyncCell<TaskStateSegment> = SyncCell(UnsafeCell::new(TaskStateSegment::new()));
static GDT: SyncCell<GdtTable> = SyncCell(UnsafeCell::new(GdtTable { entries: [0; 7] }));
static DF_STACK: SyncCell<IstStack> = SyncCell(UnsafeCell::new(IstStack([0; IST_STACK_SIZE])));

fn encode_tss_descriptor(base: u64, limit: u32) -> (u64, u64) {
    let mut low = 0u64;
    low |= u64::from(limit & 0xFFFF);
    low |= (base & 0x00FF_FFFF) << 16;
    low |= 0x89u64 << 40; // Present, DPL 0, 64-bit available TSS (type 0x9).
    low |= u64::from((limit >> 16) & 0xF) << 48;
    low |= ((base >> 24) & 0xFF) << 56;
    let high = base >> 32;
    (low, high)
}

pub fn init(initial_kernel_rsp: u64) {
    // SAFETY: Single-core early boot before interrupts or user mode start.
    unsafe {
        let df_top = (DF_STACK.0.get() as u64) + (IST_STACK_SIZE as u64);
        let tss = &mut *TSS.0.get();
        tss.rsp[0] = initial_kernel_rsp;
        tss.ist[0] = df_top;

        let tss_base = tss as *const TaskStateSegment as u64;
        let tss_limit = (size_of::<TaskStateSegment>() - 1) as u32;
        let (tss_lo, tss_hi) = encode_tss_descriptor(tss_base, tss_limit);

        let gdt = &mut *GDT.0.get();
        gdt.entries = [
            0x0000_0000_0000_0000, // 0x00 Null
            0x00AF_9A00_0000_FFFF, // 0x08 Kernel code 64-bit
            0x00CF_9200_0000_FFFF, // 0x10 Kernel data 64-bit
            0x00CF_F200_0000_FFFF, // 0x18 User data 64-bit (RPL 3 -> 0x1B)
            0x00AF_FA00_0000_FFFF, // 0x20 User code 64-bit (RPL 3 -> 0x23)
            tss_lo,                // 0x28 TSS low
            tss_hi,                // 0x30 TSS high
        ];

        let gdtr = DescriptorTablePtr {
            limit: (size_of::<GdtTable>() - 1) as u16,
            base: gdt as *const GdtTable as u64,
        };

        asm!(
            "lgdt [{gdtr}]",
            "push {kcs}",
            "lea rax, [rip + 2f]",
            "push rax",
            "retfq",
            "2:",
            "mov ax, {kds}",
            "mov ds, ax",
            "mov es, ax",
            "mov ss, ax",
            "xor eax, eax",
            "mov fs, ax",
            "mov gs, ax",
            "mov ax, {tss}",
            "ltr ax",
            gdtr = in(reg) &gdtr,
            kcs = const KERNEL_CS as u64,
            kds = const KERNEL_DS,
            tss = const TSS_SEL,
            out("rax") _,
        );
    }
}

/// Updates Ring-0 stack pointer used when transitioning from Ring 3 via interrupt/exception.
#[inline]
pub fn set_kernel_stack_top(rsp0: u64) {
    // SAFETY: Called only with interrupts disabled during single-core scheduling.
    unsafe {
        (*TSS.0.get()).rsp[0] = rsp0;
    }
}
