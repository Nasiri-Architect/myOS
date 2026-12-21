// kernel/src/arch/x86_64/idt.rs
//! 256-entry x86_64 IDT, readable CPU exception diagnostics, timer preemption, and IRQs.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::arch::x86_64::{apic, gdt};
use crate::{irq, kprintln, task};

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

#[repr(C, packed)]
#[derive(Copy, Clone)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}

impl IdtEntry {
    const fn empty() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            zero: 0,
        }
    }

    fn set_handler(&mut self, handler: u64, ist_index: u8) {
        self.offset_low = handler as u16;
        self.selector = gdt::KERNEL_CS;
        self.ist = ist_index & 0x7;
        self.type_attr = 0x8E; // Present, DPL 0, 64-bit interrupt gate.
        self.offset_mid = (handler >> 16) as u16;
        self.offset_high = (handler >> 32) as u32;
        self.zero = 0;
    }
}

#[repr(C, align(16))]
struct IdtTable([IdtEntry; 256]);

#[repr(C, packed)]
struct Idtr {
    limit: u16,
    base: u64,
}

struct IdtCell(UnsafeCell<IdtTable>);
// SAFETY: Populated once during single-core boot before `lidt` and enabling interrupts.
unsafe impl Sync for IdtCell {}

static IDT: IdtCell = IdtCell(UnsafeCell::new(IdtTable([IdtEntry::empty(); 256])));
static TIMER_TICKS: AtomicU64 = AtomicU64::new(0);

pub fn timer_ticks() -> u64 {
    TIMER_TICKS.load(Ordering::Relaxed)
}

fn read_cr2() -> u64 {
    let val: u64;
    // SAFETY: Reading CR2 in Ring 0 retrieves the faulting virtual address after #PF.
    unsafe {
        asm!("mov {}, cr2", out(reg) val, options(nomem, nostack, preserves_flags));
    }
    val
}

fn exception_name(vec: u64) -> &'static str {
    match vec {
        0 => "#DE Divide Error",
        1 => "#DB Debug",
        2 => "NMI",
        3 => "#BP Breakpoint",
        4 => "#OF Overflow",
        5 => "#BR Bound Range",
        6 => "#UD Invalid Opcode",
        7 => "#NM Device Not Available",
        8 => "#DF Double Fault",
        10 => "#TS Invalid TSS",
        11 => "#NP Segment Not Present",
        12 => "#SS Stack-Segment Fault",
        13 => "#GP General Protection",
        14 => "#PF Page Fault",
        16 => "#MF x87 FP Exception",
        17 => "#AC Alignment Check",
        18 => "#MC Machine Check",
        19 => "#XM SIMD FP Exception",
        20 => "#VE Virtualization",
        _ => "CPU Exception",
    }
}

global_asm!(
    r#"
    .macro ISR_NOERR vec
    .global isr_stub_\vec
    isr_stub_\vec:
        push 0
        push \vec
        jmp isr_common
    .endm

    .macro ISR_ERR vec
    .global isr_stub_\vec
    isr_stub_\vec:
        push \vec
        jmp isr_common
    .endm

    ISR_NOERR 0
    ISR_NOERR 1
    ISR_NOERR 2
    ISR_NOERR 3
    ISR_NOERR 4
    ISR_NOERR 5
    ISR_NOERR 6
    ISR_NOERR 7
    ISR_ERR   8
    ISR_NOERR 9
    ISR_ERR   10
    ISR_ERR   11
    ISR_ERR   12
    ISR_ERR   13
    ISR_ERR   14
    ISR_NOERR 15
    ISR_NOERR 16
    ISR_ERR   17
    ISR_NOERR 18
    ISR_NOERR 19
    ISR_NOERR 20
    ISR_NOERR 21

    // Timer (32) + external IOAPIC IRQ lines (33..=47)
    ISR_NOERR 32
    ISR_NOERR 33
    ISR_NOERR 34
    ISR_NOERR 35
    ISR_NOERR 36
    ISR_NOERR 37
    ISR_NOERR 38
    ISR_NOERR 39
    ISR_NOERR 40
    ISR_NOERR 41
    ISR_NOERR 42
    ISR_NOERR 43
    ISR_NOERR 44
    ISR_NOERR 45
    ISR_NOERR 46
    ISR_NOERR 47

    // LAPIC spurious interrupt (255)
    ISR_NOERR 255

    isr_common:
        push rax
        push rbx
        push rcx
        push rdx
        push rsi
        push rdi
        push rbp
        push r8
        push r9
        push r10
        push r11
        push r12
        push r13
        push r14
        push r15

        // Swap GS only when interrupting Ring 3 (`cs & 3 != 0`).
        test qword ptr [rsp + 144], 3
        jz 1f
        swapgs
    1:
        mov rdi, rsp
        call isr_dispatch

        test qword ptr [rsp + 144], 3
        jz 2f
        swapgs
    2:
        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rbp
        pop rdi
        pop rsi
        pop rdx
        pop rcx
        pop rbx
        pop rax
        add rsp, 16
        iretq
    "#
);

unsafe extern "C" {
    fn isr_stub_0();
    fn isr_stub_1();
    fn isr_stub_2();
    fn isr_stub_3();
    fn isr_stub_4();
    fn isr_stub_5();
    fn isr_stub_6();
    fn isr_stub_7();
    fn isr_stub_8();
    fn isr_stub_9();
    fn isr_stub_10();
    fn isr_stub_11();
    fn isr_stub_12();
    fn isr_stub_13();
    fn isr_stub_14();
    fn isr_stub_15();
    fn isr_stub_16();
    fn isr_stub_17();
    fn isr_stub_18();
    fn isr_stub_19();
    fn isr_stub_20();
    fn isr_stub_21();
    fn isr_stub_32();
    fn isr_stub_33();
    fn isr_stub_34();
    fn isr_stub_35();
    fn isr_stub_36();
    fn isr_stub_37();
    fn isr_stub_38();
    fn isr_stub_39();
    fn isr_stub_40();
    fn isr_stub_41();
    fn isr_stub_42();
    fn isr_stub_43();
    fn isr_stub_44();
    fn isr_stub_45();
    fn isr_stub_46();
    fn isr_stub_47();
    fn isr_stub_255();
}

#[unsafe(no_mangle)]
extern "C" fn isr_dispatch(frame: *mut InterruptFrame) {
    // SAFETY: Assembly stub builds a valid `InterruptFrame` aligned on the kernel stack.
    let f = unsafe { &*frame };
    let vec = f.vector;

    if vec == u64::from(apic::SPURIOUS_VECTOR) {
        return;
    }

    if vec == u64::from(apic::TIMER_VECTOR) {
        let ticks = TIMER_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        // Send EOI before context switching so the next thread still receives timer IRQs.
        apic::eoi();
        task::on_timer_tick(ticks);
        return;
    }

    if (33..=47).contains(&vec) {
        let irq_num = (vec as u32) - u32::from(apic::IRQ_VECTOR_BASE);
        irq::handle_hardware_irq(irq_num);
        apic::eoi();
        return;
    }

    // CPU exception.
    let from_user = (f.cs & 3) == 3;
    let cr2 = if vec == 14 { read_cr2() } else { 0 };
    if from_user {
        let (pid, tid) = task::current_ids();
        kprintln!(
            "[exception] {} in user pid={} tid={} rip={:#x} rsp={:#x} err={:#x} cr2={:#x} -> killing process",
            exception_name(vec),
            pid,
            tid,
            f.rip,
            f.rsp,
            f.error_code,
            cr2
        );
        task::kill_current_process(-128 - (vec as i64));
    }

    panic!(
        "Kernel exception {} (vec={}) at rip={:#x} rsp={:#x} err={:#x} cr2={:#x}",
        exception_name(vec),
        vec,
        f.rip,
        f.rsp,
        f.error_code,
        cr2
    );
}

pub fn init() {
    let exc_stubs: [(usize, unsafe extern "C" fn(), u8); 22] = [
        (0, isr_stub_0, 0),
        (1, isr_stub_1, 0),
        (2, isr_stub_2, 0),
        (3, isr_stub_3, 0),
        (4, isr_stub_4, 0),
        (5, isr_stub_5, 0),
        (6, isr_stub_6, 0),
        (7, isr_stub_7, 0),
        (8, isr_stub_8, 1), // IST1 dedicated stack for #DF.
        (9, isr_stub_9, 0),
        (10, isr_stub_10, 0),
        (11, isr_stub_11, 0),
        (12, isr_stub_12, 0),
        (13, isr_stub_13, 0),
        (14, isr_stub_14, 0),
        (15, isr_stub_15, 0),
        (16, isr_stub_16, 0),
        (17, isr_stub_17, 0),
        (18, isr_stub_18, 0),
        (19, isr_stub_19, 0),
        (20, isr_stub_20, 0),
        (21, isr_stub_21, 0),
    ];

    let irq_stubs: [(usize, unsafe extern "C" fn()); 17] = [
        (32, isr_stub_32),
        (33, isr_stub_33),
        (34, isr_stub_34),
        (35, isr_stub_35),
        (36, isr_stub_36),
        (37, isr_stub_37),
        (38, isr_stub_38),
        (39, isr_stub_39),
        (40, isr_stub_40),
        (41, isr_stub_41),
        (42, isr_stub_42),
        (43, isr_stub_43),
        (44, isr_stub_44),
        (45, isr_stub_45),
        (46, isr_stub_46),
        (47, isr_stub_47),
        (255, isr_stub_255),
    ];

    // SAFETY: Single-core early boot before interrupts are enabled.
    unsafe {
        let idt = &mut *IDT.0.get();
        for (vec, stub, ist) in exc_stubs {
            idt.0[vec].set_handler(stub as *const () as u64, ist);
        }
        for (vec, stub) in irq_stubs {
            idt.0[vec].set_handler(stub as *const () as u64, 0);
        }
        let idtr = Idtr {
            limit: (size_of::<IdtTable>() - 1) as u16,
            base: idt as *const IdtTable as u64,
        };
        asm!("lidt [{}]", in(reg) &idtr, options(nostack, preserves_flags));
    }
}
