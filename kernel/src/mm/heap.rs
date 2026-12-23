// kernel/src/mm/heap.rs
//! Minimal 16-byte-aligned coalescing free-list kernel heap allocator (8 MiB mapped RW+NX).

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use myos_abi::{KERNEL_HEAP_VIRT_BASE, PAGE_SIZE};

use crate::arch::PageFlags;
use crate::arch::target::paging;
use crate::mm::frame;
use crate::sync::SpinLock;

const HEAP_PAGES: u64 = 2048; // 8 MiB mapped RW+NX at boot.
const HEAP_SIZE: usize = (HEAP_PAGES * PAGE_SIZE) as usize;

/// Force 16-byte alignment so splits never leave an unaligned 8-byte sliver that would
/// cause 16-byte-aligned allocations (such as `FxState`) to skip the free list.
#[repr(C, align(16))]
struct FreeNode {
    size: usize,
    next: *mut FreeNode,
}

struct HeapState {
    head: *mut FreeNode,
    initialized: bool,
}

// SAFETY: Synchronized exclusively by `HEAP: SpinLock<HeapState>`.
unsafe impl Send for HeapState {}

static HEAP: SpinLock<HeapState> = SpinLock::new(HeapState {
    head: ptr::null_mut(),
    initialized: false,
});

pub struct KernelAllocator;

#[global_allocator]
static GLOBAL_ALLOC: KernelAllocator = KernelAllocator;

fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

impl HeapState {
    fn alloc(&mut self, layout: Layout) -> *mut u8 {
        if !self.initialized || layout.size() == 0 {
            return ptr::null_mut();
        }
        let min_node = core::mem::size_of::<FreeNode>();
        let align = layout.align().max(core::mem::align_of::<FreeNode>());
        let req_size = align_up(layout.size().max(min_node), core::mem::align_of::<FreeNode>());

        let mut prev: *mut FreeNode = ptr::null_mut();
        let mut cur = self.head;

        while !cur.is_null() {
            let cur_addr = cur as usize;
            let cur_size = unsafe { (*cur).size };
            let cur_next = unsafe { (*cur).next };
            let aligned_addr = align_up(cur_addr, align);
            let front_pad = aligned_addr - cur_addr;
            let usable_front = front_pad == 0 || front_pad >= min_node;

            if usable_front && cur_size >= front_pad.saturating_add(req_size) {
                let tail_offset = front_pad + req_size;
                let tail_size = cur_size - tail_offset;
                let tail_ptr = if tail_size >= min_node {
                    let t = (cur_addr + tail_offset) as *mut FreeNode;
                    unsafe {
                        (*t).size = tail_size;
                        (*t).next = cur_next;
                    }
                    t
                } else {
                    cur_next
                };

                if front_pad >= min_node {
                    unsafe {
                        (*cur).size = front_pad;
                        (*cur).next = tail_ptr;
                    }
                } else if prev.is_null() {
                    self.head = tail_ptr;
                } else {
                    unsafe {
                        (*prev).next = tail_ptr;
                    }
                }
                return aligned_addr as *mut u8;
            }
            prev = cur;
            cur = cur_next;
        }
        ptr::null_mut()
    }

    fn dealloc(&mut self, ptr: *mut u8, layout: Layout) {
        if ptr.is_null() || layout.size() == 0 {
            return;
        }
        let min_node = core::mem::size_of::<FreeNode>();
        let freed_size = align_up(layout.size().max(min_node), core::mem::align_of::<FreeNode>());
        let node_addr = ptr as usize;
        let node = node_addr as *mut FreeNode;

        let mut prev: *mut FreeNode = ptr::null_mut();
        let mut cur = self.head;
        while !cur.is_null() && (cur as usize) < node_addr {
            prev = cur;
            cur = unsafe { (*cur).next };
        }

        unsafe {
            (*node).size = freed_size;
            (*node).next = cur;
        }
        if !cur.is_null() && node_addr + freed_size == (cur as usize) {
            unsafe {
                (*node).size += (*cur).size;
                (*node).next = (*cur).next;
            }
        }
        if prev.is_null() {
            self.head = node;
        } else {
            unsafe {
                if (prev as usize) + (*prev).size == node_addr {
                    (*prev).size += (*node).size;
                    (*prev).next = (*node).next;
                } else {
                    (*prev).next = node;
                }
            }
        }
    }
}

unsafe impl GlobalAlloc for KernelAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        HEAP.lock().alloc(layout)
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        HEAP.lock().dealloc(ptr, layout)
    }
}

pub fn init() -> usize {
    let flags = PageFlags::new(PageFlags::WRITABLE);
    for i in 0..HEAP_PAGES {
        let phys = frame::alloc_zeroed_frame().expect("OOM mapping kernel heap");
        let virt = KERNEL_HEAP_VIRT_BASE + i * PAGE_SIZE;
        paging::map_kernel_4k(virt, phys, flags).expect("Failed mapping kernel heap page");
    }

    let mut state = HEAP.lock();
    let root = KERNEL_HEAP_VIRT_BASE as *mut FreeNode;
    unsafe {
        (*root).size = HEAP_SIZE;
        (*root).next = ptr::null_mut();
    }
    state.head = root;
    state.initialized = true;
    HEAP_SIZE
}
