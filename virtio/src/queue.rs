// virtio/src/queue.rs
//! Modern virtio 1.x split virtqueue ring placed within a single contiguous 4 KiB DMA page.

use core::ptr;
use core::sync::atomic::{Ordering, fence};

pub const QUEUE_SIZE: usize = 64;

pub const VRING_DESC_F_NEXT: u16 = 1;
pub const VRING_DESC_F_WRITE: u16 = 2;

// Layout inside a single 4096-byte page for QUEUE_SIZE = 64:
//   0x000..0x400: 64 * VirtqDesc (16 B = 1024 B, 16-byte aligned)
//   0x400..0x486: VirtqAvail (flags:2, idx:2, ring[64]:128, used_event:2 = 134 B, 2-byte aligned)
//   0x500..0x706: VirtqUsed  (flags:2, idx:2, ring[64]:512, avail_event:2 = 518 B, 4-byte aligned)
pub const DESC_OFFSET: usize = 0x000;
pub const AVAIL_OFFSET: usize = 0x400;
pub const USED_OFFSET: usize = 0x500;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VirtqDesc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VirtqUsedElem {
    pub id: u32,
    pub len: u32,
}

pub struct SplitVirtqueue {
    base_va: usize,
    base_phys: u64,
    free_head: u16,
    avail_idx: u16,
    last_used_idx: u16,
}

impl SplitVirtqueue {
    /// Initializes a 64-entry split ring inside a zeroed 4 KiB contiguous DMA page.
    ///
    /// # Safety
    /// `[base_va, base_va + 4096)` must be uniquely owned, zeroed, mapped RW, and backed
    /// by contiguous physical memory at `base_phys`.
    pub unsafe fn init(base_va: usize, base_phys: u64) -> Self {
        let mut vq = Self {
            base_va,
            base_phys,
            free_head: 0,
            avail_idx: 0,
            last_used_idx: 0,
        };
        for i in 0..QUEUE_SIZE {
            let desc = vq.desc_mut(i as u16);
            desc.addr = 0;
            desc.len = 0;
            desc.flags = 0;
            desc.next = if i + 1 < QUEUE_SIZE {
                (i + 1) as u16
            } else {
                0xFFFF
            };
        }
        vq
    }

    pub const fn desc_phys(&self) -> u64 {
        self.base_phys + DESC_OFFSET as u64
    }

    pub const fn avail_phys(&self) -> u64 {
        self.base_phys + AVAIL_OFFSET as u64
    }

    pub const fn used_phys(&self) -> u64 {
        self.base_phys + USED_OFFSET as u64
    }

    #[inline]
    fn desc_mut(&mut self, idx: u16) -> &mut VirtqDesc {
        let off = DESC_OFFSET + (idx as usize) * core::mem::size_of::<VirtqDesc>();
        // SAFETY: `idx < QUEUE_SIZE` stays inside `[0x000, 0x400)`.
        unsafe { &mut *((self.base_va + off) as *mut VirtqDesc) }
    }

    pub fn alloc_desc(&mut self) -> Option<u16> {
        let idx = self.free_head;
        if idx == 0xFFFF {
            return None;
        }
        self.free_head = self.desc_mut(idx).next;
        Some(idx)
    }

    pub fn free_chain(&mut self, head: u16) {
        let mut cur = head;
        loop {
            let flags = self.desc_mut(cur).flags;
            let next = self.desc_mut(cur).next;
            let old_head = self.free_head;
            let d = self.desc_mut(cur);
            d.addr = 0;
            d.len = 0;
            d.flags = 0;
            d.next = old_head;
            self.free_head = cur;
            if (flags & VRING_DESC_F_NEXT) == 0 {
                break;
            }
            cur = next;
        }
    }

    pub fn set_desc(&mut self, idx: u16, addr: u64, len: u32, flags: u16, next: u16) {
        let d = self.desc_mut(idx);
        d.addr = addr;
        d.len = len;
        d.flags = flags;
        d.next = next;
    }

    pub fn submit(&mut self, head: u16) {
        let ring_slot = (self.avail_idx as usize) % QUEUE_SIZE;
        let ring_off = AVAIL_OFFSET + 4 + ring_slot * 2;
        // SAFETY: Offset stays inside the avail ring inside our 4 KiB DMA page.
        unsafe {
            ptr::write_volatile((self.base_va + ring_off) as *mut u16, head);
        }
        // Ensure descriptor and avail ring writes are visible before publishing avail.idx.
        fence(Ordering::Release);
        self.avail_idx = self.avail_idx.wrapping_add(1);
        unsafe {
            ptr::write_volatile((self.base_va + AVAIL_OFFSET + 2) as *mut u16, self.avail_idx);
        }
        fence(Ordering::SeqCst);
    }

    pub fn pop_used(&mut self) -> Option<(u16, u32)> {
        let used_idx = unsafe { ptr::read_volatile((self.base_va + USED_OFFSET + 2) as *const u16) };
        if used_idx == self.last_used_idx {
            return None;
        }
        fence(Ordering::Acquire);
        let slot = (self.last_used_idx as usize) % QUEUE_SIZE;
        let elem_off = USED_OFFSET + 4 + slot * core::mem::size_of::<VirtqUsedElem>();
        let elem = unsafe { ptr::read_volatile((self.base_va + elem_off) as *const VirtqUsedElem) };
        self.last_used_idx = self.last_used_idx.wrapping_add(1);
        Some((elem.id as u16, elem.len))
    }
}
