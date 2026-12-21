// kernel/src/mm/frame.rs
//! Bitmap physical frame allocator built from `BootInfo::memory_regions`.

use core::ptr;

use myos_abi::{HHDM_OFFSET, MemoryRegion, MemoryRegionKind, PAGE_SIZE};

use crate::sync::SpinLock;

pub struct FrameStats {
    pub free_frames: u64,
}

struct FrameAllocatorState {
    bitmap_virt: *mut u8,
    bitmap_bytes: usize,
    total_frames: usize,
    free_frames: usize,
    next_hint: usize,
}

// SAFETY: Synchronized exclusively by `FRAME_ALLOC: SpinLock<FrameAllocatorState>`.
unsafe impl Send for FrameAllocatorState {}

static FRAME_ALLOC: SpinLock<FrameAllocatorState> = SpinLock::new(FrameAllocatorState {
    bitmap_virt: ptr::null_mut(),
    bitmap_bytes: 0,
    total_frames: 0,
    free_frames: 0,
    next_hint: 0,
});

impl FrameAllocatorState {
    #[inline]
    fn is_used(&self, frame_idx: usize) -> bool {
        let byte = self.bitmap_bytes.min(frame_idx / 8);
        // SAFETY: Caller checks `frame_idx < self.total_frames`.
        let val = unsafe { *self.bitmap_virt.add(byte) };
        (val & (1 << (frame_idx % 8))) != 0
    }

    #[inline]
    fn set_used(&mut self, frame_idx: usize) {
        if frame_idx >= self.total_frames {
            return;
        }
        unsafe {
            let p = self.bitmap_virt.add(frame_idx / 8);
            *p |= 1 << (frame_idx % 8);
        }
    }

    #[inline]
    fn set_free(&mut self, frame_idx: usize) {
        if frame_idx >= self.total_frames {
            return;
        }
        unsafe {
            let p = self.bitmap_virt.add(frame_idx / 8);
            *p &= !(1 << (frame_idx % 8));
        }
    }

    fn alloc_one(&mut self) -> Option<u64> {
        if self.free_frames == 0 || self.bitmap_virt.is_null() {
            return None;
        }
        for pass in 0..2 {
            let start = if pass == 0 { self.next_hint } else { 1 };
            let end = if pass == 0 { self.total_frames } else { self.next_hint };
            for idx in start..end {
                if !self.is_used(idx) {
                    self.set_used(idx);
                    self.free_frames -= 1;
                    self.next_hint = idx + 1;
                    return Some((idx as u64) * PAGE_SIZE);
                }
            }
        }
        None
    }

    fn alloc_contiguous(&mut self, count: usize) -> Option<u64> {
        if count == 0 || self.free_frames < count || self.bitmap_virt.is_null() {
            return None;
        }
        let mut run_start = 1usize;
        let mut run_len = 0usize;
        for idx in 1..self.total_frames {
            if !self.is_used(idx) {
                if run_len == 0 {
                    run_start = idx;
                }
                run_len += 1;
                if run_len == count {
                    for k in run_start..run_start + count {
                        self.set_used(k);
                    }
                    self.free_frames -= count;
                    return Some((run_start as u64) * PAGE_SIZE);
                }
            } else {
                run_len = 0;
            }
        }
        None
    }

    fn free_one(&mut self, phys: u64) {
        if phys == 0 || (phys & (PAGE_SIZE - 1)) != 0 {
            return;
        }
        let idx = (phys / PAGE_SIZE) as usize;
        if idx >= self.total_frames || !self.is_used(idx) {
            return;
        }
        self.set_free(idx);
        self.free_frames += 1;
        if idx < self.next_hint {
            self.next_hint = idx;
        }
    }
}

pub fn init(regions: &[MemoryRegion], initramfs_phys: u64, initramfs_size: u64) -> FrameStats {
    let mut max_usable_end = 0u64;
    for r in regions {
        if r.kind == MemoryRegionKind::Usable {
            max_usable_end = max_usable_end.max(r.phys_end());
        }
    }
    let total_frames = (max_usable_end / PAGE_SIZE) as usize;
    let bitmap_bytes = total_frames.div_ceil(8);
    let bitmap_pages = bitmap_bytes.div_ceil(PAGE_SIZE as usize) as u64;
    let bitmap_span = bitmap_pages * PAGE_SIZE;

    let mut bitmap_phys = 0u64;
    for r in regions {
        if r.kind != MemoryRegionKind::Usable {
            continue;
        }
        let cand_start = r.phys_start.max(0x10_0000);
        if cand_start < r.phys_end() && r.phys_end() - cand_start >= bitmap_span {
            bitmap_phys = cand_start;
            break;
        }
    }
    assert!(bitmap_phys != 0, "No usable RAM region large enough for frame bitmap");

    let bitmap_virt = (HHDM_OFFSET + bitmap_phys) as *mut u8;
    // SAFETY: `bitmap_phys` resides in HHDM-mapped usable RAM.
    unsafe {
        ptr::write_bytes(bitmap_virt, 0xFF, bitmap_bytes);
    }

    let mut state = FRAME_ALLOC.lock();
    state.bitmap_virt = bitmap_virt;
    state.bitmap_bytes = bitmap_bytes;
    state.total_frames = total_frames;
    state.free_frames = 0;
    state.next_hint = 1;

    for r in regions {
        if r.kind != MemoryRegionKind::Usable {
            continue;
        }
        let first = (r.phys_start / PAGE_SIZE) as usize;
        let last = (r.phys_end() / PAGE_SIZE) as usize;
        for idx in first.max(1)..last.min(total_frames) {
            if state.is_used(idx) {
                state.set_free(idx);
                state.free_frames += 1;
            }
        }
    }

    let bm_first = (bitmap_phys / PAGE_SIZE) as usize;
    let bm_last = ((bitmap_phys + bitmap_span) / PAGE_SIZE) as usize;
    for idx in bm_first..bm_last.min(total_frames) {
        if !state.is_used(idx) {
            state.set_used(idx);
            state.free_frames -= 1;
        }
    }

    if initramfs_phys != 0 && initramfs_size > 0 {
        let ir_first = (initramfs_phys / PAGE_SIZE) as usize;
        let ir_last = (initramfs_phys + initramfs_size).div_ceil(PAGE_SIZE) as usize;
        for idx in ir_first..ir_last.min(total_frames) {
            if !state.is_used(idx) {
                state.set_used(idx);
                state.free_frames -= 1;
            }
        }
    }

    FrameStats {
        free_frames: state.free_frames as u64,
    }
}

pub fn alloc_frame() -> Option<u64> {
    FRAME_ALLOC.lock().alloc_one()
}

pub fn alloc_zeroed_frame() -> Option<u64> {
    let phys = alloc_frame()?;
    crate::arch::target::paging::zero_frame_hhdm(phys);
    Some(phys)
}

pub fn alloc_contiguous_zeroed(count: usize) -> Option<u64> {
    let base = FRAME_ALLOC.lock().alloc_contiguous(count)?;
    for i in 0..count {
        crate::arch::target::paging::zero_frame_hhdm(base + (i as u64) * PAGE_SIZE);
    }
    Some(base)
}

pub fn free_frame(phys: u64) {
    FRAME_ALLOC.lock().free_one(phys);
}
