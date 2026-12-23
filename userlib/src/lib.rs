// userlib/src/lib.rs
#![no_std]

//! Minimal `no_std` user-space syscall wrapper library, runtime entry, and 16-byte-aligned heap.

use core::alloc::{GlobalAlloc, Layout};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt::{self, Write};
#[cfg(not(test))]
use core::panic::PanicInfo;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

pub use myos_abi::{
    CAP_NONE, SysError, blk, compositor, demo, display, fs, input, pack_cap_pair, pci, perm,
    pkgmgr, portal, rights, syscall as nr, wasm_host,
};

#[derive(Copy, Clone, Debug)]
pub struct SyscallRet {
    pub status: i64,
    pub r0: u64,
    pub r1: u64,
    pub r2: u64,
    pub r3: u64,
    pub r4: u64,
    pub r5: u64,
}

#[derive(Copy, Clone, Debug, Default)]
pub struct IpcMsg {
    pub label: u64,
    pub w0: u64,
    pub w1: u64,
    pub w2: u64,
    pub badge: u64,
    pub cap_transferred: bool,
}

#[repr(C, align(16))]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

struct HeapInner {
    head: *mut FreeNode,
    initialized: bool,
}

/// Zero-ELF-footprint 16-byte-aligned coalescing free-list heap for Ring-3 clients.
pub struct UserHeap {
    locked: AtomicBool,
    inner: UnsafeCell<HeapInner>,
}

// SAFETY: Access to `inner` is serialized by `locked`.
unsafe impl Sync for UserHeap {}

fn heap_align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

impl UserHeap {
    pub const fn uninit() -> Self {
        Self {
            locked: AtomicBool::new(false),
            inner: UnsafeCell::new(HeapInner {
                head: ptr::null_mut(),
                initialized: false,
            }),
        }
    }

    fn lock(&self) {
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    fn unlock(&self) {
        self.locked.store(false, Ordering::Release);
    }

    /// # Safety
    /// `[base, base + size)` must be mapped writable, aligned to at least 16 bytes,
    /// and uniquely owned by this allocator for the remainder of the process lifetime.
    pub unsafe fn init(&self, base: usize, size: usize) {
        let min_node = core::mem::size_of::<FreeNode>();
        if size < min_node {
            return;
        }
        self.lock();
        let node = base as *mut FreeNode;
        unsafe {
            (*node).size = size;
            (*node).next = ptr::null_mut();
            let inner = &mut *self.inner.get();
            inner.head = node;
            inner.initialized = true;
        }
        self.unlock();
    }
}

unsafe impl GlobalAlloc for UserHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return ptr::null_mut();
        }
        self.lock();
        let mut result = ptr::null_mut();
        unsafe {
            let inner = &mut *self.inner.get();
            if inner.initialized {
                let min_node = core::mem::size_of::<FreeNode>();
                let align = layout.align().max(core::mem::align_of::<FreeNode>());
                let req_size =
                    heap_align_up(layout.size().max(min_node), core::mem::align_of::<FreeNode>());

                let mut prev: *mut FreeNode = ptr::null_mut();
                let mut cur = inner.head;
                while !cur.is_null() {
                    let cur_addr = cur as usize;
                    let cur_size = (*cur).size;
                    let cur_next = (*cur).next;
                    let aligned_addr = heap_align_up(cur_addr, align);
                    let front_pad = aligned_addr - cur_addr;
                    let usable_front = front_pad == 0 || front_pad >= min_node;

                    if usable_front && cur_size >= front_pad.saturating_add(req_size) {
                        let tail_offset = front_pad + req_size;
                        let tail_size = cur_size - tail_offset;
                        let tail_ptr = if tail_size >= min_node {
                            let t = (cur_addr + tail_offset) as *mut FreeNode;
                            (*t).size = tail_size;
                            (*t).next = cur_next;
                            t
                        } else {
                            cur_next
                        };

                        if front_pad >= min_node {
                            (*cur).size = front_pad;
                            (*cur).next = tail_ptr;
                        } else if prev.is_null() {
                            inner.head = tail_ptr;
                        } else {
                            (*prev).next = tail_ptr;
                        }
                        result = aligned_addr as *mut u8;
                        break;
                    }
                    prev = cur;
                    cur = cur_next;
                }
            }
        }
        self.unlock();
        result
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() || layout.size() == 0 {
            return;
        }
        self.lock();
        unsafe {
            let inner = &mut *self.inner.get();
            if inner.initialized {
                let min_node = core::mem::size_of::<FreeNode>();
                let freed_size =
                    heap_align_up(layout.size().max(min_node), core::mem::align_of::<FreeNode>());
                let node_addr = ptr as usize;
                let node = node_addr as *mut FreeNode;

                let mut prev: *mut FreeNode = ptr::null_mut();
                let mut cur = inner.head;
                while !cur.is_null() && (cur as usize) < node_addr {
                    prev = cur;
                    cur = (*cur).next;
                }

                (*node).size = freed_size;
                (*node).next = cur;
                if !cur.is_null() && node_addr + freed_size == (cur as usize) {
                    (*node).size += (*cur).size;
                    (*node).next = (*cur).next;
                }
                if prev.is_null() {
                    inner.head = node;
                } else if (prev as usize) + (*prev).size == node_addr {
                    (*prev).size += (*node).size;
                    (*prev).next = (*node).next;
                } else {
                    (*prev).next = node;
                }
            }
        }
        self.unlock();
    }
}

#[inline]
pub fn raw_syscall(num: u64, a0: u64, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> SyscallRet {
    let status: i64;
    let r0: u64;
    let r1: u64;
    let r2: u64;
    let r3: u64;
    let r4: u64;
    let r5: u64;
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") num as i64 => status,
            inlateout("rdi") a0 => r0,
            inlateout("rsi") a1 => r1,
            inlateout("rdx") a2 => r2,
            inlateout("r10") a3 => r3,
            inlateout("r8")  a4 => r4,
            inlateout("r9")  a5 => r5,
            out("rcx") _,
            out("r11") _,
            options(nostack),
        );
    }
    SyscallRet {
        status,
        r0,
        r1,
        r2,
        r3,
        r4,
        r5,
    }
}

pub fn debug_log(msg: &str) {
    let _ = raw_syscall(nr::DEBUG_LOG, msg.as_ptr() as u64, msg.len() as u64, 0, 0, 0, 0);
}

struct LogBuf {
    buf: [u8; 220],
    len: usize,
}

impl LogBuf {
    const fn new() -> Self {
        Self {
            buf: [0; 220],
            len: 0,
        }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl Write for LogBuf {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let bytes = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.len);
        let copy_len = bytes.len().min(avail);
        self.buf[self.len..self.len + copy_len].copy_from_slice(&bytes[..copy_len]);
        self.len += copy_len;
        Ok(())
    }
}

pub fn log_fmt(args: fmt::Arguments<'_>) {
    let mut b = LogBuf::new();
    let _ = b.write_fmt(args);
    debug_log(b.as_str());
}

#[macro_export]
macro_rules! uprintln {
    ($($arg:tt)*) => {
        $crate::log_fmt(format_args!($($arg)*))
    };
}

pub fn yield_now() {
    let _ = raw_syscall(nr::YIELD, 0, 0, 0, 0, 0, 0);
}

pub fn exit(code: i64) -> ! {
    let _ = raw_syscall(nr::THREAD_EXIT, code as u64, 0, 0, 0, 0, 0);
    loop {
        core::hint::spin_loop();
    }
}

pub fn ep_create(dst_slot: u32) -> i64 {
    raw_syscall(nr::EP_CREATE, dst_slot as u64, 0, 0, 0, 0, 0).status
}

pub fn mem_create(pages: u64, dst_slot: u32) -> i64 {
    raw_syscall(nr::MEM_CREATE, pages, dst_slot as u64, 0, 0, 0, 0).status
}

pub fn dma_alloc(pages: u64, dst_slot: u32) -> Result<u64, i64> {
    let r = raw_syscall(nr::DMA_ALLOC, pages, dst_slot as u64, 0, 0, 0, 0);
    if r.status == 0 {
        Ok(r.r0)
    } else {
        Err(r.status)
    }
}

pub fn mmio_create(pci_root_slot: u32, phys_base: u64, pages: u64, dst_slot: u32) -> i64 {
    raw_syscall(
        nr::MMIO_CREATE,
        pci_root_slot as u64,
        phys_base,
        pages,
        dst_slot as u64,
        0,
        0,
    )
    .status
}

pub fn irq_alloc(pci_root_slot: u32, dst_slot: u32) -> Result<(u32, u32), i64> {
    let r = raw_syscall(nr::IRQ_ALLOC, pci_root_slot as u64, dst_slot as u64, 0, 0, 0, 0);
    if r.status == 0 {
        Ok((r.r0 as u32, r.r1 as u32))
    } else {
        Err(r.status)
    }
}

pub fn ioport_read_u8(slot: u32, port: u16) -> Result<u8, i64> {
    let r = raw_syscall(nr::IOPORT_READ, slot as u64, port as u64, 0, 0, 0, 0);
    if r.status == 0 {
        Ok(r.r0 as u8)
    } else {
        Err(r.status)
    }
}

pub fn ioport_write_u8(slot: u32, port: u16, val: u8) -> i64 {
    raw_syscall(nr::IOPORT_WRITE, slot as u64, port as u64, val as u64, 0, 0, 0).status
}

pub fn irq_wait(irq_slot: u32) -> i64 {
    raw_syscall(nr::IRQ_WAIT, irq_slot as u64, 0, 0, 0, 0, 0).status
}

pub fn irq_ack(irq_slot: u32) -> i64 {
    raw_syscall(nr::IRQ_ACK, irq_slot as u64, 0, 0, 0, 0, 0).status
}

pub fn mem_map(proc_slot: u32, mem_slot: u32, vaddr: u64, req_rights: u32) -> i64 {
    raw_syscall(
        nr::MEM_MAP,
        proc_slot as u64,
        mem_slot as u64,
        vaddr,
        req_rights as u64,
        0,
        0,
    )
    .status
}

pub fn mem_unmap(proc_slot: u32, vaddr: u64) -> i64 {
    raw_syscall(nr::MEM_UNMAP, proc_slot as u64, vaddr, 0, 0, 0, 0).status
}

pub fn cap_derive(src_slot: u32, new_rights: u32, badge: u64, dst_slot: u32) -> i64 {
    raw_syscall(
        nr::CAP_DERIVE,
        src_slot as u64,
        new_rights as u64,
        badge,
        dst_slot as u64,
        0,
        0,
    )
    .status
}

pub fn cap_grant(proc_slot: u32, src_slot: u32, dst_slot: u32, mask: u32, badge: u64) -> i64 {
    raw_syscall(
        nr::CAP_GRANT,
        proc_slot as u64,
        src_slot as u64,
        dst_slot as u64,
        mask as u64,
        badge,
        0,
    )
    .status
}

pub fn cap_revoke(slot: u32) -> i64 {
    raw_syscall(nr::CAP_REVOKE, slot as u64, 0, 0, 0, 0, 0).status
}

pub fn cap_drop(slot: u32) -> i64 {
    raw_syscall(nr::CAP_DROP, slot as u64, 0, 0, 0, 0, 0).status
}

pub fn proc_spawn(
    self_slot: u32,
    elf_mem_slot: u32,
    quota_pages: u64,
    dst_proc_slot: u32,
    child_self_rights: u32,
) -> Result<(u64, u64), i64> {
    let r = raw_syscall(
        nr::PROC_SPAWN,
        self_slot as u64,
        elf_mem_slot as u64,
        quota_pages,
        dst_proc_slot as u64,
        child_self_rights as u64,
        0,
    );
    if r.status == 0 {
        Ok((r.r0, r.r1))
    } else {
        Err(r.status)
    }
}

pub fn thread_create(
    proc_slot: u32,
    entry: u64,
    stack_top: u64,
    arg0: u64,
    priority: u64,
) -> Result<u64, i64> {
    let r = raw_syscall(
        nr::THREAD_CREATE,
        proc_slot as u64,
        entry,
        stack_top,
        arg0,
        priority,
        0,
    );
    if r.status == 0 {
        Ok(r.r0)
    } else {
        Err(r.status)
    }
}

pub fn ipc_send(ep_slot: u32, label: u64, w0: u64, w1: u64, w2: u64, send_cap: u32) -> i64 {
    raw_syscall(
        nr::IPC_SEND,
        ep_slot as u64,
        label,
        w0,
        w1,
        w2,
        pack_cap_pair(send_cap, CAP_NONE),
    )
    .status
}

pub fn ipc_recv(ep_slot: u32, recv_cap: u32) -> Result<IpcMsg, i64> {
    let r = raw_syscall(nr::IPC_RECV, ep_slot as u64, recv_cap as u64, 0, 0, 0, 0);
    if r.status == 0 {
        Ok(IpcMsg {
            label: r.r0,
            w0: r.r1,
            w1: r.r2,
            w2: r.r3,
            badge: r.r4,
            cap_transferred: r.r5 != 0,
        })
    } else {
        Err(r.status)
    }
}

pub fn ipc_call(
    ep_slot: u32,
    label: u64,
    w0: u64,
    w1: u64,
    w2: u64,
    send_cap: u32,
    recv_cap: u32,
) -> Result<IpcMsg, i64> {
    let r = raw_syscall(
        nr::IPC_CALL,
        ep_slot as u64,
        label,
        w0,
        w1,
        w2,
        pack_cap_pair(send_cap, recv_cap),
    );
    if r.status == 0 {
        Ok(IpcMsg {
            label: r.r0,
            w0: r.r1,
            w1: r.r2,
            w2: r.r3,
            badge: r.r4,
            cap_transferred: r.r5 != 0,
        })
    } else {
        Err(r.status)
    }
}

pub fn ipc_reply(label: u64, w0: u64, w1: u64, w2: u64, send_cap: u32) -> i64 {
    raw_syscall(nr::IPC_REPLY, label, w0, w1, w2, 0, send_cap as u64).status
}

#[inline]
pub fn rdtsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

#[cfg(not(test))]
#[panic_handler]
fn panic(info: &PanicInfo<'_>) -> ! {
    uprintln!("[user PANIC] {info}");
    exit(-1);
}

#[macro_export]
macro_rules! user_entry {
    ($main_fn:path) => {
        #[unsafe(link_section = ".text._start")]
        #[unsafe(no_mangle)]
        pub extern "C" fn _start(arg0: u64) -> ! {
            let entry: fn(u64) -> i64 = $main_fn;
            let code = entry(arg0);
            $crate::exit(code);
        }
    };
}
