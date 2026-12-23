// kernel/src/cap.rs
//! Capability object model, derivation tree with reparenting on drop, strict narrowing,
//! cascading revocation, and creator-accounted MemoryObject lifetime tracking.

use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use myos_abi::{HHDM_OFFSET, MAX_CAP_SLOTS, PAGE_SIZE};

use crate::ipc::EndpointState;
use crate::mm::frame;
use crate::notify::NotificationState;
use crate::sync::SpinLock;
use crate::task::Pid;

static NEXT_NODE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
pub fn alloc_node_id() -> u64 {
    NEXT_NODE_ID.fetch_add(1, Ordering::Relaxed)
}

pub struct MemoryObject {
    pub frames: Vec<u64>,
    pub owns_frames: bool,
    pub owner_pid: Pid,
}

impl MemoryObject {
    pub fn alloc_zeroed_for(pages: usize, owner_pid: Pid) -> Option<Arc<Self>> {
        let mut frames = Vec::with_capacity(pages);
        for _ in 0..pages {
            match frame::alloc_zeroed_frame() {
                Some(f) => frames.push(f),
                None => {
                    for old in frames {
                        frame::free_frame(old);
                    }
                    return None;
                }
            }
        }
        Some(Arc::new(Self {
            frames,
            owns_frames: true,
            owner_pid,
        }))
    }

    pub fn alloc_contiguous_zeroed_for(pages: usize, owner_pid: Pid) -> Option<Arc<Self>> {
        let base = frame::alloc_contiguous_zeroed(pages)?;
        let mut frames = Vec::with_capacity(pages);
        for i in 0..pages {
            frames.push(base + (i as u64) * PAGE_SIZE);
        }
        Some(Arc::new(Self {
            frames,
            owns_frames: true,
            owner_pid,
        }))
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Arc<Self>> {
        let obj = Self::alloc_zeroed_for(bytes.len().div_ceil(PAGE_SIZE as usize).max(1), 0)?;
        let mut remaining = bytes.len();
        let mut src_off = 0usize;
        for &phys in &obj.frames {
            if remaining == 0 {
                break;
            }
            let chunk = remaining.min(PAGE_SIZE as usize);
            unsafe {
                ptr::copy_nonoverlapping(
                    bytes.as_ptr().add(src_off),
                    (HHDM_OFFSET + phys) as *mut u8,
                    chunk,
                );
            }
            src_off += chunk;
            remaining -= chunk;
        }
        Some(obj)
    }

    pub fn phys_base(&self) -> u64 {
        self.frames.first().copied().unwrap_or(0)
    }

    pub fn byte_len(&self) -> usize {
        self.frames.len() * (PAGE_SIZE as usize)
    }

    pub fn read_all(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.byte_len());
        for &phys in &self.frames {
            let slice = unsafe {
                core::slice::from_raw_parts((HHDM_OFFSET + phys) as *const u8, PAGE_SIZE as usize)
            };
            out.extend_from_slice(slice);
        }
        out
    }
}

impl Drop for MemoryObject {
    fn drop(&mut self) {
        if self.owns_frames {
            let count = self.frames.len();
            for &phys in &self.frames {
                frame::free_frame(phys);
            }
            if self.owner_pid != 0 {
                crate::task::uncharge_process_frames(self.owner_pid, count);
            }
        }
    }
}

#[derive(Clone)]
pub enum KernelObject {
    Endpoint(Arc<SpinLock<EndpointState>>),
    Notification(Arc<SpinLock<NotificationState>>),
    Memory(Arc<MemoryObject>),
    Irq(u32),
    IoPort { base: u16, count: u16 },
    Mmio { phys_base: u64, page_count: u64 },
    PciRoot,
    Process(Pid),
}

#[derive(Clone)]
pub struct Capability {
    pub node_id: u64,
    pub parent_id: Option<u64>,
    pub object: KernelObject,
    pub rights: u32,
    pub badge: u64,
}

impl Capability {
    pub fn new_root(object: KernelObject, rights: u32) -> Self {
        Self {
            node_id: alloc_node_id(),
            parent_id: None,
            object,
            rights,
            badge: 0,
        }
    }

    pub fn derive(&self, requested_rights: u32, badge: u64) -> Option<Self> {
        if (requested_rights & !self.rights) != 0 {
            return None;
        }
        let final_badge = if self.badge != 0 { self.badge } else { badge };
        Some(Self {
            node_id: alloc_node_id(),
            parent_id: Some(self.node_id),
            object: self.object.clone(),
            rights: requested_rights,
            badge: final_badge,
        })
    }
}

pub struct CSpace {
    slots: Vec<Option<Capability>>,
}

impl CSpace {
    pub fn new() -> Self {
        let mut slots = Vec::with_capacity(MAX_CAP_SLOTS);
        slots.resize_with(MAX_CAP_SLOTS, || None);
        Self { slots }
    }

    pub fn get(&self, slot: u32) -> Option<&Capability> {
        self.slots.get(slot as usize)?.as_ref()
    }

    pub fn is_empty(&self, slot: u32) -> bool {
        matches!(self.slots.get(slot as usize), Some(None))
    }

    pub fn insert(&mut self, slot: u32, cap: Capability) -> Result<(), ()> {
        let target = self.slots.get_mut(slot as usize).ok_or(())?;
        if target.is_some() {
            return Err(());
        }
        *target = Some(cap);
        Ok(())
    }

    pub fn take(&mut self, slot: u32) -> Option<Capability> {
        self.slots.get_mut(slot as usize)?.take()
    }

    pub fn drain_all(&mut self) -> Vec<(u32, Capability)> {
        let mut out = Vec::new();
        for (idx, s) in self.slots.iter_mut().enumerate() {
            if let Some(c) = s.take() {
                out.push((idx as u32, c));
            }
        }
        out
    }
}

#[derive(Copy, Clone)]
pub struct CapNodeRecord {
    pub parent_id: Option<u64>,
    pub owner_pid: Pid,
    pub slot: u32,
}

static CAP_REGISTRY: SpinLock<Option<BTreeMap<u64, CapNodeRecord>>> = SpinLock::new(None);

pub fn init_registry() {
    *CAP_REGISTRY.lock() = Some(BTreeMap::new());
}

pub fn register_node(node_id: u64, parent_id: Option<u64>, owner_pid: Pid, slot: u32) {
    if let Some(reg) = CAP_REGISTRY.lock().as_mut() {
        reg.insert(
            node_id,
            CapNodeRecord {
                parent_id,
                owner_pid,
                slot,
            },
        );
    }
}

/// Removes `node_id` from the derivation registry and reparents all direct children
/// to `node_id`'s parent so dropping intermediate capabilities never breaks revocation.
pub fn unregister_node(node_id: u64) {
    if let Some(reg) = CAP_REGISTRY.lock().as_mut() {
        if let Some(removed) = reg.remove(&node_id) {
            for rec in reg.values_mut() {
                if rec.parent_id == Some(node_id) {
                    rec.parent_id = removed.parent_id;
                }
            }
        }
    }
}

pub fn pop_descendants(root_node_id: u64) -> Vec<(u64, Pid, u32)> {
    let mut guard = CAP_REGISTRY.lock();
    let Some(reg) = guard.as_mut() else {
        return Vec::new();
    };
    let mut queue = VecDeque::new();
    queue.push_back(root_node_id);
    let mut revoked = Vec::new();
    while let Some(parent) = queue.pop_front() {
        let children: Vec<u64> = reg
            .iter()
            .filter_map(|(&id, rec)| (rec.parent_id == Some(parent)).then_some(id))
            .collect();
        for child_id in children {
            if let Some(rec) = reg.remove(&child_id) {
                revoked.push((child_id, rec.owner_pid, rec.slot));
                queue.push_back(child_id);
            }
        }
    }
    revoked
}
