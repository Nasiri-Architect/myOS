// kernel/src/task.rs
//! Processes, threads (with per-thread FXSAVE/FXRSTOR SSE2 state), priority scheduler,
//! leaf-locked frame quota accounting, capability-controlled remote process termination,
//! monotonic tick counter, and RDTSC idle-cycle accounting (P1-10).

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use myos_abi::{
    CAP_NONE, PAGE_SIZE, SysError, USER_SPACE_MAX, USER_STACK_PAGES, USER_STACK_TOP, rights,
};

use crate::arch::PageFlags;
use crate::arch::target::{context, paging as arch_paging, syscall as arch_syscall};
use crate::cap::{self, CSpace, Capability, KernelObject, MemoryObject};
use crate::elf_user;
use crate::ipc::{self, IpcMessage};
use crate::kprintln;
use crate::mm::frame;
use crate::mm::paging::AddressSpace;
use crate::sync::SpinLock;

pub type Pid = u64;
pub type Tid = u64;

const KERNEL_STACK_PAGES: usize = 4;
const KERNEL_STACK_SIZE: usize = KERNEL_STACK_PAGES * (PAGE_SIZE as usize);
const DEFAULT_TIME_SLICE: u32 = 2;
const PRIORITY_LEVELS: usize = 4;
const KSTACK_WINDOW_BASE: u64 = 0xFFFF_F000_0000_0000;

static NEXT_PID: AtomicU64 = AtomicU64::new(1);
static NEXT_TID: AtomicU64 = AtomicU64::new(1);
static NEXT_KSTACK_SLOT: AtomicU64 = AtomicU64::new(0);
static PREEMPT_LOG_COUNT: AtomicU64 = AtomicU64::new(0);
static TIMER_TICKS: AtomicU64 = AtomicU64::new(0);
static BOOT_TSC: AtomicU64 = AtomicU64::new(0);
static IDLE_ENTER_TSC: AtomicU64 = AtomicU64::new(0);
static IDLE_CYCLES: AtomicU64 = AtomicU64::new(0);

#[inline]
fn read_tsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn current_ticks() -> u64 {
    TIMER_TICKS.load(Ordering::Relaxed)
}

pub fn idle_stats() -> (u64, u64, u64) {
    let ticks = TIMER_TICKS.load(Ordering::Relaxed);
    let total = read_tsc().saturating_sub(BOOT_TSC.load(Ordering::Relaxed));
    let idle = IDLE_CYCLES.load(Ordering::Relaxed);
    (ticks, idle, total)
}

#[derive(Copy, Clone)]
struct ProcessQuota {
    limit: usize,
    used: usize,
}

// Leaf lock: never acquires SCHED or CAP_REGISTRY, so MemoryObject::drop can safely
// uncharge the creator's quota from any context (including revoke_cap and reap_dead).
static FRAME_QUOTAS: SpinLock<Option<BTreeMap<Pid, ProcessQuota>>> = SpinLock::new(None);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ThreadState {
    Ready,
    Running,
    BlockedSend,
    BlockedRecv,
    BlockedReply,
    BlockedIrq,
    BlockedNotify,
    Dead,
}

#[derive(Copy, Clone)]
pub struct UserMapping {
    pub vaddr: u64,
    pub pages: u64,
    pub cap_node_id: u64,
}

pub struct Process {
    pub space: AddressSpace,
    pub cspace: CSpace,
    pub mappings: Vec<UserMapping>,
    pub private_frames: Vec<u64>,
    pub thread_count: usize,
}

impl Process {
    pub fn release_private_frames(&mut self) {
        for phys in self.private_frames.drain(..) {
            frame::free_frame(phys);
        }
    }
}

pub struct Thread {
    pub pid: Pid,
    pub priority: u8,
    pub state: ThreadState,
    pub time_slice: u32,
    pub is_idle: bool,
    pub kernel_stack_frames: Vec<u64>,
    pub kernel_stack_top: u64,
    pub saved_rsp: u64,
    pub fx_state: Box<context::FxState>,
    pub user_start: arch_syscall::UserStartInfo,
    pub ipc_out_msg: IpcMessage,
    pub ipc_out_cap: Option<Capability>,
    pub ipc_out_is_call: bool,
    pub pending_recv_cap_slot: u32,
    pub ipc_result: Result<IpcMessage, SysError>,
    pub reply_to: Option<Tid>,
}

struct Scheduler {
    processes: BTreeMap<Pid, Box<Process>>,
    threads: BTreeMap<Tid, Box<Thread>>,
    run_queues: [VecDeque<Tid>; PRIORITY_LEVELS],
    current_tid: Tid,
    idle_tid: Tid,
    reap_list: Vec<Tid>,
}

impl Scheduler {
    fn new() -> Self {
        Self {
            processes: BTreeMap::new(),
            threads: BTreeMap::new(),
            run_queues: [const { VecDeque::new() }; PRIORITY_LEVELS],
            current_tid: 0,
            idle_tid: 0,
            reap_list: Vec::new(),
        }
    }

    fn enqueue_ready(&mut self, tid: Tid) {
        if tid == self.idle_tid {
            return;
        }
        if let Some(t) = self.threads.get_mut(&tid) {
            if t.state != ThreadState::Dead {
                t.state = ThreadState::Ready;
                let p = (t.priority as usize).min(PRIORITY_LEVELS - 1);
                if !self.run_queues[p].contains(&tid) {
                    self.run_queues[p].push_back(tid);
                }
            }
        }
    }

    fn pick_next(&mut self, preferred: Option<Tid>) -> Tid {
        if let Some(pref) = preferred {
            if pref != self.idle_tid {
                if let Some(t) = self.threads.get(&pref) {
                    if t.state == ThreadState::Ready {
                        let p = (t.priority as usize).min(PRIORITY_LEVELS - 1);
                        if let Some(pos) = self.run_queues[p].iter().position(|&x| x == pref) {
                            self.run_queues[p].remove(pos);
                        }
                        return pref;
                    }
                }
            }
        }
        for q in &mut self.run_queues {
            while let Some(tid) = q.pop_front() {
                if let Some(t) = self.threads.get(&tid) {
                    if t.state == ThreadState::Ready {
                        return tid;
                    }
                }
            }
        }
        self.idle_tid
    }

    fn reap_dead(&mut self) {
        let mut to_reap = core::mem::take(&mut self.reap_list);
        for tid in to_reap.drain(..) {
            if tid == self.current_tid || tid == self.idle_tid {
                self.reap_list.push(tid);
                continue;
            }
            if let Some(mut t) = self.threads.remove(&tid) {
                ipc::cancel_thread_cap(t.ipc_out_cap.take());
                for phys in t.kernel_stack_frames.drain(..) {
                    frame::free_frame(phys);
                }
                let mut remove_pid = None;
                if let Some(p) = self.processes.get_mut(&t.pid) {
                    p.thread_count = p.thread_count.saturating_sub(1);
                    if p.thread_count == 0 {
                        remove_pid = Some(t.pid);
                    }
                }
                if let Some(pid) = remove_pid {
                    let drained_caps = if let Some(mut p) = self.processes.remove(&pid) {
                        p.release_private_frames();
                        p.cspace.drain_all()
                    } else {
                        Vec::new()
                    };
                    for (_, c) in drained_caps {
                        cap::unregister_node(c.node_id);
                    }
                    if let Some(quotas) = FRAME_QUOTAS.lock().as_mut() {
                        quotas.remove(&pid);
                    }
                }
            }
        }
    }
}

static SCHED: SpinLock<Option<Scheduler>> = SpinLock::new(None);

fn alloc_kernel_stack(entry: extern "C" fn() -> !) -> Result<(Vec<u64>, u64, u64), SysError> {
    let base_slot = NEXT_KSTACK_SLOT.fetch_add(1, Ordering::Relaxed);
    let slot_stride = (KERNEL_STACK_PAGES as u64 + 1) * PAGE_SIZE;
    let guard_va = KSTACK_WINDOW_BASE + base_slot * slot_stride;
    let stack_bottom = guard_va + PAGE_SIZE;

    let mut frames = Vec::with_capacity(KERNEL_STACK_PAGES);
    let flags = PageFlags::new(PageFlags::WRITABLE);
    for i in 0..KERNEL_STACK_PAGES {
        let phys = frame::alloc_zeroed_frame().ok_or(SysError::OutOfMemory)?;
        let va = stack_bottom + (i as u64) * PAGE_SIZE;
        if arch_paging::map_kernel_4k(va, phys, flags).is_err() {
            frame::free_frame(phys);
            for old in frames {
                frame::free_frame(old);
            }
            return Err(SysError::OutOfMemory);
        }
        frames.push(phys);
    }
    let top = stack_bottom + (KERNEL_STACK_SIZE as u64);
    let rsp = unsafe { context::prepare_initial_stack(top, entry) };
    Ok((frames, top, rsp))
}

extern "C" fn idle_thread_entry() -> ! {
    loop {
        use crate::arch::Architecture;
        crate::arch::target::Arch::idle_once();
    }
}

pub fn init() {
    *FRAME_QUOTAS.lock() = Some(BTreeMap::new());
    let mut sched = Scheduler::new();
    let (frames, top, rsp) =
        alloc_kernel_stack(idle_thread_entry).expect("OOM creating idle kernel stack");
    let idle_tid = NEXT_TID.fetch_add(1, Ordering::Relaxed);
    sched.idle_tid = idle_tid;
    sched.current_tid = idle_tid;
    sched.threads.insert(
        idle_tid,
        Box::new(Thread {
            pid: 0,
            priority: (PRIORITY_LEVELS - 1) as u8,
            state: ThreadState::Running,
            time_slice: DEFAULT_TIME_SLICE,
            is_idle: true,
            kernel_stack_frames: frames,
            kernel_stack_top: top,
            saved_rsp: rsp,
            fx_state: Box::new(context::FxState::default_user()),
            user_start: arch_syscall::UserStartInfo {
                entry_va: 0,
                user_stack_top: 0,
                arg0: 0,
            },
            ipc_out_msg: IpcMessage::default(),
            ipc_out_cap: None,
            ipc_out_is_call: false,
            pending_recv_cap_slot: CAP_NONE,
            ipc_result: Ok(IpcMessage::default()),
            reply_to: None,
        }),
    );
    *SCHED.lock() = Some(sched);
}

pub fn start_scheduling() -> ! {
    let now = read_tsc();
    BOOT_TSC.store(now, Ordering::Relaxed);
    IDLE_ENTER_TSC.store(now, Ordering::Relaxed);
    IDLE_CYCLES.store(0, Ordering::Relaxed);

    let (next_rsp, next_top, next_tid, next_cr3, next_fx) = {
        let mut guard = SCHED.lock();
        let sched = guard.as_mut().unwrap();
        let next = sched.pick_next(None);
        sched.current_tid = next;
        let t = sched.threads.get_mut(&next).unwrap();
        t.state = ThreadState::Running;
        t.time_slice = DEFAULT_TIME_SLICE;
        let cr3 = sched
            .processes
            .get(&t.pid)
            .map(|p| p.space.root_phys())
            .unwrap_or_else(arch_paging::kernel_master_pml4);
        let fx_ptr: *const context::FxState = &*t.fx_state;
        (t.saved_rsp, t.kernel_stack_top, next, cr3, fx_ptr)
    };

    context::set_current_kernel_stack(next_top, next_tid);
    arch_paging::write_cr3(next_cr3);
    unsafe { (*next_fx).restore() };

    let mut discarded_boot_rsp = 0u64;
    unsafe {
        context::switch_context(&mut discarded_boot_rsp, next_rsp);
    }
    unreachable!("Scheduler boot handoff returned");
}

pub fn create_user_process(elf_bytes: &[u8], frame_quota: usize) -> Result<(Pid, u64, u64), SysError> {
    let space = AddressSpace::new_user().ok_or(SysError::OutOfMemory)?;
    let loaded =
        elf_user::load_into_address_space(elf_bytes, &space).map_err(|_| SysError::InvalidElf)?;

    let mut stack_frames = Vec::with_capacity(USER_STACK_PAGES as usize);
    let stack_bottom = USER_STACK_TOP - USER_STACK_PAGES * PAGE_SIZE;
    let stack_flags = PageFlags::new(PageFlags::USER | PageFlags::WRITABLE);
    for i in 0..USER_STACK_PAGES {
        let phys = frame::alloc_zeroed_frame().ok_or(SysError::OutOfMemory)?;
        if space
            .map_4k(stack_bottom + i * PAGE_SIZE, phys, stack_flags)
            .is_err()
        {
            frame::free_frame(phys);
            for f in stack_frames {
                frame::free_frame(f);
            }
            for f in loaded.private_frames {
                frame::free_frame(f);
            }
            return Err(SysError::OutOfMemory);
        }
        stack_frames.push(phys);
    }
    let mut all_frames = loaded.private_frames;
    all_frames.extend(stack_frames);

    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let mut proc_obj = Box::new(Process {
        space,
        cspace: CSpace::new(),
        mappings: Vec::new(),
        private_frames: all_frames,
        thread_count: 0,
    });

    let self_cap = Capability::new_root(KernelObject::Process(pid), rights::ALL);
    let self_node = self_cap.node_id;
    let _ = proc_obj.cspace.insert(0, self_cap);
    cap::register_node(self_node, None, pid, 0);

    if let Some(quotas) = FRAME_QUOTAS.lock().as_mut() {
        quotas.insert(
            pid,
            ProcessQuota {
                limit: frame_quota,
                used: 0,
            },
        );
    }
    SCHED
        .lock()
        .as_mut()
        .unwrap()
        .processes
        .insert(pid, proc_obj);
    Ok((pid, loaded.entry_va, USER_STACK_TOP))
}

pub fn set_self_cap_rights(pid: Pid, new_rights: u32) {
    if let Some(sched) = SCHED.lock().as_mut() {
        if let Some(p) = sched.processes.get_mut(&pid) {
            if let Some(cap) = p.cspace.take(0) {
                cap::unregister_node(cap.node_id);
            }
            let narrowed = Capability::new_root(KernelObject::Process(pid), new_rights);
            let node = narrowed.node_id;
            let _ = p.cspace.insert(0, narrowed);
            cap::register_node(node, None, pid, 0);
        }
    }
}

pub fn spawn_user_thread(
    pid: Pid,
    entry_va: u64,
    user_stack_top: u64,
    arg0: u64,
    priority: u8,
) -> Result<Tid, SysError> {
    if entry_va == 0
        || entry_va >= USER_SPACE_MAX
        || user_stack_top == 0
        || user_stack_top >= USER_SPACE_MAX
    {
        return Err(SysError::InvalidAddress);
    }
    let (frames, top, rsp) = alloc_kernel_stack(arch_syscall::user_thread_trampoline)?;
    let tid = NEXT_TID.fetch_add(1, Ordering::Relaxed);

    let mut guard = SCHED.lock();
    let sched = guard.as_mut().unwrap();
    let p = sched.processes.get_mut(&pid).ok_or(SysError::NotFound)?;
    p.thread_count += 1;

    sched.threads.insert(
        tid,
        Box::new(Thread {
            pid,
            priority: priority.min(2),
            state: ThreadState::Ready,
            time_slice: DEFAULT_TIME_SLICE,
            is_idle: false,
            kernel_stack_frames: frames,
            kernel_stack_top: top,
            saved_rsp: rsp,
            fx_state: Box::new(context::FxState::default_user()),
            user_start: arch_syscall::UserStartInfo {
                entry_va,
                user_stack_top,
                arg0,
            },
            ipc_out_msg: IpcMessage::default(),
            ipc_out_cap: None,
            ipc_out_is_call: false,
            pending_recv_cap_slot: CAP_NONE,
            ipc_result: Ok(IpcMessage::default()),
            reply_to: None,
        }),
    );
    sched.enqueue_ready(tid);
    Ok(tid)
}

pub fn current_ids() -> (Pid, Tid) {
    let tid = context::current_tid();
    let guard = SCHED.lock();
    let Some(sched) = guard.as_ref() else {
        return (0, 0);
    };
    let pid = sched.threads.get(&tid).map(|t| t.pid).unwrap_or(0);
    (pid, tid)
}

pub fn current_tid() -> Tid {
    context::current_tid()
}

pub fn current_user_start_info() -> arch_syscall::UserStartInfo {
    let tid = context::current_tid();
    SCHED
        .lock()
        .as_ref()
        .and_then(|s| s.threads.get(&tid))
        .map(|t| t.user_start)
        .unwrap_or(arch_syscall::UserStartInfo {
            entry_va: 0,
            user_stack_top: 0,
            arg0: 0,
        })
}

pub fn current_process_validate_user(user_va: u64, len: usize, require_write: bool) -> bool {
    let (pid, _) = current_ids();
    SCHED
        .lock()
        .as_ref()
        .and_then(|s| s.processes.get(&pid))
        .map(|p| p.space.validate_user_range(user_va, len, require_write))
        .unwrap_or(false)
}

pub fn get_cap(pid: Pid, slot: u32) -> Option<Capability> {
    SCHED
        .lock()
        .as_ref()?
        .processes
        .get(&pid)?
        .cspace
        .get(slot)
        .cloned()
}

pub fn insert_cap(pid: Pid, slot: u32, cap: Capability) -> Result<(), SysError> {
    let node_id = cap.node_id;
    let parent_id = cap.parent_id;
    {
        let mut guard = SCHED.lock();
        let sched = guard.as_mut().ok_or(SysError::InvalidState)?;
        let proc_obj = sched.processes.get_mut(&pid).ok_or(SysError::NotFound)?;
        if !proc_obj.cspace.is_empty(slot) {
            return Err(SysError::SlotOccupied);
        }
        proc_obj
            .cspace
            .insert(slot, cap)
            .map_err(|_| SysError::InvalidArg)?;
    }
    cap::register_node(node_id, parent_id, pid, slot);
    Ok(())
}

pub fn drop_cap(pid: Pid, slot: u32) -> Result<(), SysError> {
    let cap_opt = {
        let mut guard = SCHED.lock();
        let sched = guard.as_mut().ok_or(SysError::InvalidState)?;
        let proc_obj = sched.processes.get_mut(&pid).ok_or(SysError::NotFound)?;
        let removed = proc_obj.cspace.take(slot).ok_or(SysError::InvalidCapability)?;
        unmap_by_cap_node_locked(proc_obj, removed.node_id);
        removed
    };
    cap::unregister_node(cap_opt.node_id);
    Ok(())
}

pub fn revoke_cap(pid: Pid, slot: u32) -> Result<(), SysError> {
    let root_node = {
        let guard = SCHED.lock();
        let sched = guard.as_ref().ok_or(SysError::InvalidState)?;
        let p = sched.processes.get(&pid).ok_or(SysError::NotFound)?;
        let c = p.cspace.get(slot).ok_or(SysError::InvalidCapability)?;
        if (c.rights & rights::REVOKE) == 0 {
            return Err(SysError::MissingRights);
        }
        c.node_id
    };
    let descendants = cap::pop_descendants(root_node);
    let mut dropped_caps = Vec::with_capacity(descendants.len());
    {
        let mut guard = SCHED.lock();
        if let Some(sched) = guard.as_mut() {
            for (node_id, owner_pid, child_slot) in descendants {
                if let Some(p) = sched.processes.get_mut(&owner_pid) {
                    if let Some(existing) = p.cspace.get(child_slot) {
                        if existing.node_id == node_id {
                            if let Some(taken) = p.cspace.take(child_slot) {
                                dropped_caps.push(taken);
                            }
                        }
                    }
                    unmap_by_cap_node_locked(p, node_id);
                }
            }
        }
    }
    drop(dropped_caps);
    Ok(())
}

fn unmap_by_cap_node_locked(proc_obj: &mut Process, cap_node_id: u64) {
    let mut i = 0usize;
    while i < proc_obj.mappings.len() {
        if proc_obj.mappings[i].cap_node_id == cap_node_id {
            let m = proc_obj.mappings.swap_remove(i);
            for page in 0..m.pages {
                let _ = proc_obj.space.unmap_4k(m.vaddr + page * PAGE_SIZE);
            }
        } else {
            i += 1;
        }
    }
}

pub fn charge_process_frames(pid: Pid, pages: usize) -> Result<(), SysError> {
    let mut guard = FRAME_QUOTAS.lock();
    let quotas = guard.as_mut().ok_or(SysError::InvalidState)?;
    let q = quotas.get_mut(&pid).ok_or(SysError::NotFound)?;
    if q.used.saturating_add(pages) > q.limit {
        return Err(SysError::QuotaExceeded);
    }
    q.used += pages;
    Ok(())
}

pub fn uncharge_process_frames(pid: Pid, pages: usize) {
    if let Some(quotas) = FRAME_QUOTAS.lock().as_mut() {
        if let Some(q) = quotas.get_mut(&pid) {
            q.used = q.used.saturating_sub(pages);
        }
    }
}

pub fn map_memory_into_process(
    target_pid: Pid,
    mem_obj: &Arc<MemoryObject>,
    cap_node_id: u64,
    vaddr: u64,
    page_flags: PageFlags,
) -> Result<(), SysError> {
    let pages = mem_obj.frames.len() as u64;
    if vaddr == 0 || (vaddr & (PAGE_SIZE - 1)) != 0 {
        return Err(SysError::InvalidAddress);
    }
    let end = vaddr
        .checked_add(pages * PAGE_SIZE)
        .ok_or(SysError::InvalidAddress)?;
    if end > USER_SPACE_MAX {
        return Err(SysError::InvalidAddress);
    }
    let mut guard = SCHED.lock();
    let sched = guard.as_mut().ok_or(SysError::InvalidState)?;
    let p = sched.processes.get_mut(&target_pid).ok_or(SysError::NotFound)?;

    for (i, &phys) in mem_obj.frames.iter().enumerate() {
        let va = vaddr + (i as u64) * PAGE_SIZE;
        if p.space.map_4k(va, phys, page_flags).is_err() {
            for j in 0..i {
                let _ = p.space.unmap_4k(vaddr + (j as u64) * PAGE_SIZE);
            }
            return Err(SysError::InvalidAddress);
        }
    }
    p.mappings.push(UserMapping {
        vaddr,
        pages,
        cap_node_id,
    });
    Ok(())
}

pub fn map_mmio_into_process(
    target_pid: Pid,
    phys_base: u64,
    pages: u64,
    cap_node_id: u64,
    vaddr: u64,
    writable: bool,
    write_through: bool,
) -> Result<(), SysError> {
    if vaddr == 0 || (vaddr & (PAGE_SIZE - 1)) != 0 || (phys_base & (PAGE_SIZE - 1)) != 0 {
        return Err(SysError::InvalidAddress);
    }
    let end = vaddr
        .checked_add(pages.checked_mul(PAGE_SIZE).ok_or(SysError::InvalidAddress)?)
        .ok_or(SysError::InvalidAddress)?;
    if end > USER_SPACE_MAX {
        return Err(SysError::InvalidAddress);
    }
    let mut pf = PageFlags::USER
        | if write_through {
            PageFlags::WRITE_THROUGH
        } else {
            PageFlags::DEVICE
        };
    if writable {
        pf |= PageFlags::WRITABLE;
    }
    let page_flags = PageFlags::new(pf);

    let mut guard = SCHED.lock();
    let sched = guard.as_mut().ok_or(SysError::InvalidState)?;
    let p = sched.processes.get_mut(&target_pid).ok_or(SysError::NotFound)?;
    for i in 0..pages {
        let va = vaddr + i * PAGE_SIZE;
        let phys = phys_base + i * PAGE_SIZE;
        if p.space.map_4k(va, phys, page_flags).is_err() {
            for j in 0..i {
                let _ = p.space.unmap_4k(vaddr + j * PAGE_SIZE);
            }
            return Err(SysError::InvalidAddress);
        }
    }
    p.mappings.push(UserMapping {
        vaddr,
        pages,
        cap_node_id,
    });
    Ok(())
}

pub fn unmap_from_process(target_pid: Pid, vaddr: u64) -> Result<(), SysError> {
    let mut guard = SCHED.lock();
    let sched = guard.as_mut().ok_or(SysError::InvalidState)?;
    let p = sched.processes.get_mut(&target_pid).ok_or(SysError::NotFound)?;
    let pos = p
        .mappings
        .iter()
        .position(|m| m.vaddr == vaddr)
        .ok_or(SysError::InvalidAddress)?;
    let m = p.mappings.swap_remove(pos);
    for i in 0..m.pages {
        let _ = p.space.unmap_4k(m.vaddr + i * PAGE_SIZE);
    }
    Ok(())
}

pub fn thread_exists_and_state(tid: Tid, expected: ThreadState) -> bool {
    SCHED
        .lock()
        .as_ref()
        .and_then(|s| s.threads.get(&tid))
        .map(|t| t.state == expected)
        .unwrap_or(false)
}

pub fn thread_pid(tid: Tid) -> Option<Pid> {
    SCHED.lock().as_ref()?.threads.get(&tid).map(|t| t.pid)
}

pub fn set_thread_state(tid: Tid, state: ThreadState) {
    if let Some(t) = SCHED.lock().as_mut().and_then(|s| s.threads.get_mut(&tid)) {
        t.state = state;
    }
}

pub fn set_pending_recv_cap_slot(tid: Tid, slot: u32) {
    if let Some(t) = SCHED.lock().as_mut().and_then(|s| s.threads.get_mut(&tid)) {
        t.pending_recv_cap_slot = slot;
    }
}

pub fn take_pending_recv_cap_slot(tid: Tid) -> u32 {
    SCHED
        .lock()
        .as_mut()
        .and_then(|s| s.threads.get_mut(&tid))
        .map(|t| {
            let s = t.pending_recv_cap_slot;
            t.pending_recv_cap_slot = CAP_NONE;
            s
        })
        .unwrap_or(CAP_NONE)
}

pub fn store_outgoing_ipc(tid: Tid, msg: IpcMessage, cap_opt: Option<Capability>, is_call: bool) {
    if let Some(t) = SCHED.lock().as_mut().and_then(|s| s.threads.get_mut(&tid)) {
        t.ipc_out_msg = msg;
        t.ipc_out_cap = cap_opt;
        t.ipc_out_is_call = is_call;
    }
}

pub fn take_outgoing_ipc(tid: Tid) -> Result<(IpcMessage, Option<Capability>, bool), SysError> {
    let mut guard = SCHED.lock();
    let t = guard
        .as_mut()
        .and_then(|s| s.threads.get_mut(&tid))
        .ok_or(SysError::PeerExited)?;
    Ok((t.ipc_out_msg, t.ipc_out_cap.take(), t.ipc_out_is_call))
}

pub fn set_reply_target(server_tid: Tid, caller_tid: Tid) {
    if let Some(t) = SCHED.lock().as_mut().and_then(|s| s.threads.get_mut(&server_tid)) {
        t.reply_to = Some(caller_tid);
    }
}

pub fn take_reply_target(server_tid: Tid) -> Option<Tid> {
    SCHED
        .lock()
        .as_mut()
        .and_then(|s| s.threads.get_mut(&server_tid))
        .and_then(|t| t.reply_to.take())
}

pub fn deliver_to_receiver(recv_tid: Tid, msg: IpcMessage, reply_to: Option<Tid>) {
    let mut guard = SCHED.lock();
    if let Some(sched) = guard.as_mut() {
        if let Some(t) = sched.threads.get_mut(&recv_tid) {
            t.ipc_result = Ok(msg);
            if let Some(caller) = reply_to {
                t.reply_to = Some(caller);
            }
        }
        sched.enqueue_ready(recv_tid);
    }
}

pub fn complete_ipc_ok(tid: Tid, msg: IpcMessage) {
    let mut guard = SCHED.lock();
    if let Some(sched) = guard.as_mut() {
        if let Some(t) = sched.threads.get_mut(&tid) {
            t.ipc_result = Ok(msg);
        }
        sched.enqueue_ready(tid);
    }
}

pub fn take_ipc_result(tid: Tid) -> Result<IpcMessage, SysError> {
    let mut guard = SCHED.lock();
    let t = guard
        .as_mut()
        .and_then(|s| s.threads.get_mut(&tid))
        .ok_or(SysError::PeerExited)?;
    let res = t.ipc_result;
    t.ipc_result = Ok(IpcMessage::default());
    res
}

pub fn wake_thread(tid: Tid) {
    if let Some(sched) = SCHED.lock().as_mut() {
        sched.enqueue_ready(tid);
    }
}

/// Immediately preempts the current thread if `tid` has strictly higher priority
/// (lower numeric value) or if the CPU is currently running the idle thread.
pub fn preempt_if_higher_priority(tid: Tid) {
    let should_preempt = {
        let guard = SCHED.lock();
        let Some(sched) = guard.as_ref() else {
            return;
        };
        let Some(target) = sched.threads.get(&tid) else {
            return;
        };
        let Some(cur) = sched.threads.get(&sched.current_tid) else {
            return;
        };
        target.state == ThreadState::Ready && (cur.is_idle || target.priority < cur.priority)
    };
    if should_preempt {
        reschedule(Some(ThreadState::Ready), Some(tid), false);
    }
}

fn reschedule(new_state_for_current: Option<ThreadState>, preferred: Option<Tid>, from_timer: bool) {
    let switch_plan = {
        let mut guard = SCHED.lock();
        let Some(sched) = guard.as_mut() else {
            return;
        };
        sched.reap_dead();

        let cur = sched.current_tid;
        if let Some(new_state) = new_state_for_current {
            if let Some(t) = sched.threads.get_mut(&cur) {
                t.state = new_state;
                if new_state == ThreadState::Ready && !t.is_idle {
                    let p = (t.priority as usize).min(PRIORITY_LEVELS - 1);
                    if !sched.run_queues[p].contains(&cur) {
                        sched.run_queues[p].push_back(cur);
                    }
                }
            }
        }

        let next = sched.pick_next(preferred);
        if next == cur {
            if let Some(t) = sched.threads.get_mut(&cur) {
                t.state = ThreadState::Running;
                t.time_slice = DEFAULT_TIME_SLICE;
            }
            return;
        }

        let now = read_tsc();
        if cur == sched.idle_tid {
            let enter = IDLE_ENTER_TSC.load(Ordering::Relaxed);
            IDLE_CYCLES.fetch_add(now.saturating_sub(enter), Ordering::Relaxed);
        }
        if next == sched.idle_tid {
            IDLE_ENTER_TSC.store(now, Ordering::Relaxed);
        }

        let (cur_rsp_ptr, cur_fx_ptr): (*mut u64, *mut context::FxState) = {
            let ct = sched.threads.get_mut(&cur).unwrap();
            (&mut ct.saved_rsp, &mut *ct.fx_state)
        };
        sched.current_tid = next;
        let next_t = sched.threads.get_mut(&next).unwrap();
        next_t.state = ThreadState::Running;
        next_t.time_slice = DEFAULT_TIME_SLICE;
        let next_rsp = next_t.saved_rsp;
        let next_top = next_t.kernel_stack_top;
        let next_fx_ptr: *const context::FxState = &*next_t.fx_state;
        let next_cr3 = sched
            .processes
            .get(&next_t.pid)
            .map(|p| p.space.root_phys())
            .unwrap_or_else(arch_paging::kernel_master_pml4);

        Some((
            cur,
            next,
            cur_rsp_ptr,
            next_rsp,
            next_top,
            next_cr3,
            cur_fx_ptr,
            next_fx_ptr,
        ))
    };

    if let Some((cur, next, cur_rsp_ptr, next_rsp, next_top, next_cr3, cur_fx_ptr, next_fx_ptr)) =
        switch_plan
    {
        if from_timer && PREEMPT_LOG_COUNT.load(Ordering::Relaxed) < 3 {
            let n = PREEMPT_LOG_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            kprintln!("[sched] timer preempt #{n}: tid={cur} -> tid={next}");
        }
        unsafe {
            (*cur_fx_ptr).save();
            (*next_fx_ptr).restore();
        }
        context::set_current_kernel_stack(next_top, next);
        if arch_paging::read_cr3() != next_cr3 {
            arch_paging::write_cr3(next_cr3);
        }
        unsafe {
            context::switch_context(cur_rsp_ptr, next_rsp);
        }
    }
}

pub fn yield_current() {
    reschedule(Some(ThreadState::Ready), None, false);
}

pub fn yield_to(target_tid: Tid) {
    reschedule(Some(ThreadState::Ready), Some(target_tid), false);
}

pub fn block_current_irq() {
    reschedule(Some(ThreadState::BlockedIrq), None, false);
}

pub fn block_current_notify() {
    reschedule(Some(ThreadState::BlockedNotify), None, false);
}

pub fn block_and_switch_to(state: ThreadState, preferred: Option<Tid>) {
    reschedule(Some(state), preferred, false);
}

pub fn on_timer_tick(_ticks: u64) {
    let now_tick = TIMER_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    crate::notify::on_timer_tick(now_tick);

    let should_preempt = {
        let mut guard = SCHED.lock();
        let Some(sched) = guard.as_mut() else {
            return;
        };
        let cur = sched.current_tid;
        let Some(t) = sched.threads.get_mut(&cur) else {
            return;
        };
        if t.is_idle {
            sched.run_queues.iter().any(|q| !q.is_empty())
        } else if t.time_slice > 1 {
            t.time_slice -= 1;
            false
        } else {
            true
        }
    };
    if should_preempt {
        reschedule(Some(ThreadState::Ready), None, true);
    }
}

/// Immediately terminates every thread of `target_pid`, wakes any IPC callers awaiting
/// a reply from it with `PeerExited`, and synchronously reaps its resources if remote.
pub fn kill_process(target_pid: Pid, code: i64) -> Result<(), SysError> {
    if target_pid == 0 {
        return Err(SysError::InvalidArg);
    }
    let (cur_pid, _) = current_ids();
    if target_pid == cur_pid {
        kprintln!("[task] process killed (self): pid={target_pid} code={code}");
        exit_current_thread(code);
    }

    let killed_threads = {
        let mut guard = SCHED.lock();
        let Some(sched) = guard.as_mut() else {
            return Err(SysError::InvalidState);
        };
        if !sched.processes.contains_key(&target_pid) {
            return Err(SysError::NotFound);
        }

        let target_tids: Vec<Tid> = sched
            .threads
            .iter()
            .filter_map(|(&tid, t)| {
                (t.pid == target_pid && !t.is_idle && t.state != ThreadState::Dead).then_some(tid)
            })
            .collect();

        let mut orphan_callers = Vec::new();
        for &tid in &target_tids {
            if let Some(t) = sched.threads.get_mut(&tid) {
                t.state = ThreadState::Dead;
                if let Some(caller) = t.reply_to.take() {
                    orphan_callers.push(caller);
                }
                if !sched.reap_list.contains(&tid) {
                    sched.reap_list.push(tid);
                }
            }
        }
        for caller_tid in orphan_callers {
            if let Some(caller) = sched.threads.get_mut(&caller_tid) {
                if caller.state == ThreadState::BlockedReply {
                    caller.ipc_result = Err(SysError::PeerExited);
                    sched.enqueue_ready(caller_tid);
                }
            }
        }
        // Reap synchronously so kernel stacks, page tables, and CSpace caps are freed now.
        sched.reap_dead();
        target_tids.len()
    };

    kprintln!("[task] process killed: pid={target_pid} threads={killed_threads} code={code}");
    Ok(())
}

pub fn exit_current_thread(code: i64) -> ! {
    let (pid, tid, orphan_caller) = {
        let mut guard = SCHED.lock();
        let sched = guard.as_mut().unwrap();
        let cur = sched.current_tid;
        let t = sched.threads.get_mut(&cur).unwrap();
        let pid = t.pid;
        let orphan = t.reply_to.take();
        t.state = ThreadState::Dead;
        sched.reap_list.push(cur);
        (pid, cur, orphan)
    };

    if let Some(caller_tid) = orphan_caller {
        let mut guard = SCHED.lock();
        if let Some(sched) = guard.as_mut() {
            if let Some(caller) = sched.threads.get_mut(&caller_tid) {
                if caller.state == ThreadState::BlockedReply {
                    caller.ipc_result = Err(SysError::PeerExited);
                    sched.enqueue_ready(caller_tid);
                }
            }
        }
    }

    kprintln!("[task] thread exit: pid={pid} tid={tid} code={code}");
    reschedule(Some(ThreadState::Dead), None, false);
    unreachable!("Dead thread resumed");
}

pub fn kill_current_process(code: i64) -> ! {
    exit_current_thread(code)
}
