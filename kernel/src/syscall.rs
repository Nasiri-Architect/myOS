// kernel/src/syscall.rs
//! Architecture-independent syscall dispatcher enforcing capability and pointer invariants.

use alloc::sync::Arc;
use core::str;

use myos_abi::{CAP_NONE, PAGE_SIZE, SysError, rights, syscall as nr, unpack_cap_pair};

use crate::arch::PageFlags;
use crate::arch::target::syscall::SyscallFrame;
use crate::cap::{Capability, KernelObject, MemoryObject};
use crate::ipc::{self, EndpointState, IpcMessage};
use crate::notify::{self, NotificationState};
use crate::sync::SpinLock;
use crate::task;
use crate::{irq, kprintln};

const MAX_LOG_LEN: usize = 256;

fn err_ret(f: &mut SyscallFrame, err: SysError) {
    f.rax = err.code() as u64;
}

fn ok_ret(f: &mut SyscallFrame) {
    f.rax = 0;
}

fn sys_debug_log(f: &mut SyscallFrame) {
    let ptr = f.rdi;
    let len = f.rsi as usize;
    if len == 0 {
        return ok_ret(f);
    }
    if len > MAX_LOG_LEN {
        return err_ret(f, SysError::InvalidArg);
    }
    if !task::current_process_validate_user(ptr, len, false) {
        return err_ret(f, SysError::Fault);
    }
    let bytes = unsafe { core::slice::from_raw_parts(ptr as *const u8, len) };
    let msg = str::from_utf8(bytes).unwrap_or("<non-utf8>");
    let (pid, tid) = task::current_ids();
    kprintln!("[pid:{pid}/t:{tid}] {msg}");
    ok_ret(f);
}

fn sys_thread_create(f: &mut SyscallFrame) {
    let proc_slot = f.rdi as u32;
    let entry_va = f.rsi;
    let user_stack_top = f.rdx;
    let arg0 = f.r10;
    let priority = (f.r8 as u8).min(2);
    let (caller_pid, _) = task::current_ids();
    let Some(proc_cap) = task::get_cap(caller_pid, proc_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (proc_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Process(target_pid) = proc_cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    match task::spawn_user_thread(target_pid, entry_va, user_stack_top, arg0, priority) {
        Ok(tid) => {
            f.rdi = tid;
            ok_ret(f);
        }
        Err(e) => err_ret(f, e),
    }
}

fn sys_ipc_send(f: &mut SyscallFrame) {
    let ep_slot = f.rdi as u32;
    let (send_cap, _) = unpack_cap_pair(f.r9);
    let msg = IpcMessage {
        label: f.rsi,
        w0: f.rdx,
        w1: f.r10,
        w2: f.r8,
        badge: 0,
        cap_transferred: false,
    };
    match ipc::ipc_send(ep_slot, msg, send_cap, false, CAP_NONE) {
        Ok(_) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_ipc_recv(f: &mut SyscallFrame) {
    let ep_slot = f.rdi as u32;
    let recv_cap = f.rsi as u32;
    match ipc::ipc_recv(ep_slot, recv_cap) {
        Ok(msg) => {
            f.rdi = msg.label;
            f.rsi = msg.w0;
            f.rdx = msg.w1;
            f.r10 = msg.w2;
            f.r8 = msg.badge;
            f.r9 = u64::from(msg.cap_transferred);
            ok_ret(f);
        }
        Err(e) => err_ret(f, e),
    }
}

fn sys_ipc_call(f: &mut SyscallFrame) {
    let ep_slot = f.rdi as u32;
    let (send_cap, recv_cap) = unpack_cap_pair(f.r9);
    let msg = IpcMessage {
        label: f.rsi,
        w0: f.rdx,
        w1: f.r10,
        w2: f.r8,
        badge: 0,
        cap_transferred: false,
    };
    match ipc::ipc_send(ep_slot, msg, send_cap, true, recv_cap) {
        Ok(reply) => {
            f.rdi = reply.label;
            f.rsi = reply.w0;
            f.rdx = reply.w1;
            f.r10 = reply.w2;
            f.r8 = reply.badge;
            f.r9 = u64::from(reply.cap_transferred);
            ok_ret(f);
        }
        Err(e) => err_ret(f, e),
    }
}

fn sys_ipc_reply(f: &mut SyscallFrame) {
    let send_cap = f.r9 as u32;
    let msg = IpcMessage {
        label: f.rdi,
        w0: f.rsi,
        w1: f.rdx,
        w2: f.r10,
        badge: 0,
        cap_transferred: false,
    };
    match ipc::ipc_reply(msg, send_cap) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_cap_derive(f: &mut SyscallFrame) {
    let src_slot = f.rdi as u32;
    let new_rights = f.rsi as u32;
    let badge = f.rdx;
    let dst_slot = f.r10 as u32;
    let (pid, _) = task::current_ids();
    let Some(src) = task::get_cap(pid, src_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (src.rights & rights::DERIVE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let Some(derived) = src.derive(new_rights, badge) else {
        return err_ret(f, SysError::MissingRights);
    };
    match task::insert_cap(pid, dst_slot, derived) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_cap_grant(f: &mut SyscallFrame) {
    let target_proc_slot = f.rdi as u32;
    let src_slot = f.rsi as u32;
    let dst_slot = f.rdx as u32;
    let rights_mask = f.r10 as u32;
    let badge = f.r8;
    let (caller_pid, _) = task::current_ids();

    let Some(proc_cap) = task::get_cap(caller_pid, target_proc_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (proc_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Process(target_pid) = proc_cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    let Some(src) = task::get_cap(caller_pid, src_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (src.rights & rights::GRANT) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let Some(child) = src.derive(rights_mask, badge) else {
        return err_ret(f, SysError::MissingRights);
    };
    match task::insert_cap(target_pid, dst_slot, child) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_cap_revoke(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    match task::revoke_cap(pid, slot) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_cap_drop(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    match task::drop_cap(pid, slot) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_mem_create(f: &mut SyscallFrame) {
    let pages = f.rdi as usize;
    let dst_slot = f.rsi as u32;
    if pages == 0 || pages > 16_384 {
        return err_ret(f, SysError::InvalidArg);
    }
    let (pid, _) = task::current_ids();
    if let Err(e) = task::charge_process_frames(pid, pages) {
        return err_ret(f, e);
    }
    let Some(mem) = MemoryObject::alloc_zeroed_for(pages, pid) else {
        task::uncharge_process_frames(pid, pages);
        return err_ret(f, SysError::OutOfMemory);
    };
    let cap = Capability::new_root(KernelObject::Memory(mem), rights::ALL);
    match task::insert_cap(pid, dst_slot, cap) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_dma_alloc(f: &mut SyscallFrame) {
    let pages = f.rdi as usize;
    let dst_slot = f.rsi as u32;
    if pages == 0 || pages > 64 {
        return err_ret(f, SysError::InvalidArg);
    }
    let (pid, _) = task::current_ids();
    if let Err(e) = task::charge_process_frames(pid, pages) {
        return err_ret(f, e);
    }
    let Some(mem) = MemoryObject::alloc_contiguous_zeroed_for(pages, pid) else {
        task::uncharge_process_frames(pid, pages);
        return err_ret(f, SysError::OutOfMemory);
    };
    let phys_base = mem.phys_base();
    let cap = Capability::new_root(KernelObject::Memory(mem), rights::ALL);
    match task::insert_cap(pid, dst_slot, cap) {
        Ok(()) => {
            f.rdi = phys_base;
            ok_ret(f);
        }
        Err(e) => err_ret(f, e),
    }
}

fn sys_mmio_create(f: &mut SyscallFrame) {
    let pci_root_slot = f.rdi as u32;
    let phys_base = f.rsi;
    let page_count = f.rdx;
    let dst_slot = f.r10 as u32;
    if page_count == 0 || page_count > 4096 || (phys_base & (PAGE_SIZE - 1)) != 0 {
        return err_ret(f, SysError::InvalidArg);
    }
    let (pid, _) = task::current_ids();
    let Some(root_cap) = task::get_cap(pid, pci_root_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (root_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    if !matches!(root_cap.object, KernelObject::PciRoot) {
        return err_ret(f, SysError::WrongObjectType);
    }
    let cap = Capability::new_root(
        KernelObject::Mmio {
            phys_base,
            page_count,
        },
        rights::READ | rights::WRITE | rights::MAP | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    match task::insert_cap(pid, dst_slot, cap) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_irq_alloc(f: &mut SyscallFrame) {
    let pci_root_slot = f.rdi as u32;
    let dst_slot = f.rsi as u32;
    let (pid, _) = task::current_ids();
    let Some(root_cap) = task::get_cap(pid, pci_root_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (root_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    if !matches!(root_cap.object, KernelObject::PciRoot) {
        return err_ret(f, SysError::WrongObjectType);
    }
    let Some((irq_num, vector, msi_addr_lo)) = irq::allocate_msi_irq() else {
        return err_ret(f, SysError::OutOfMemory);
    };
    let cap = Capability::new_root(
        KernelObject::Irq(irq_num),
        rights::IRQ_WAIT | rights::IRQ_ACK | rights::GRANT | rights::DERIVE | rights::REVOKE,
    );
    match task::insert_cap(pid, dst_slot, cap) {
        Ok(()) => {
            f.rdi = u64::from(vector);
            f.rsi = u64::from(msi_addr_lo);
            ok_ret(f);
        }
        Err(e) => err_ret(f, e),
    }
}

fn sys_ioport_read(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let port = f.rsi as u16;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::READ) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::IoPort { base, count } = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    if port < base || port >= base.saturating_add(count) {
        return err_ret(f, SysError::InvalidArg);
    }
    f.rdi = u64::from(crate::arch::target::port_read_u8(port));
    ok_ret(f);
}

fn sys_ioport_write(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let port = f.rsi as u16;
    let val = f.rdx as u8;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::WRITE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::IoPort { base, count } = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    if port < base || port >= base.saturating_add(count) {
        return err_ret(f, SysError::InvalidArg);
    }
    crate::arch::target::port_write_u8(port, val);
    ok_ret(f);
}

fn sys_mem_map(f: &mut SyscallFrame) {
    let proc_slot = f.rdi as u32;
    let mem_slot = f.rsi as u32;
    let vaddr = f.rdx;
    let raw_flags = f.r10 as u32;
    let req_rights = raw_flags & !rights::MAP_WRITE_THROUGH;
    let write_through = (raw_flags & rights::MAP_WRITE_THROUGH) != 0;
    let (caller_pid, _) = task::current_ids();

    let Some(proc_cap) = task::get_cap(caller_pid, proc_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    let KernelObject::Process(target_pid) = proc_cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    if target_pid != caller_pid && (proc_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let Some(mem_cap) = task::get_cap(caller_pid, mem_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (mem_cap.rights & rights::MAP) == 0 || (req_rights & !mem_cap.rights) != 0 {
        return err_ret(f, SysError::MissingRights);
    }
    if (req_rights & rights::WRITE) != 0 && (req_rights & rights::EXECUTE) != 0 {
        return err_ret(f, SysError::InvalidArg);
    }

    match mem_cap.object {
        KernelObject::Memory(mem_obj) => {
            let mut pf = PageFlags::USER;
            if (req_rights & rights::WRITE) != 0 {
                pf |= PageFlags::WRITABLE;
            }
            if (req_rights & rights::EXECUTE) != 0 {
                pf |= PageFlags::EXECUTABLE;
            }
            match task::map_memory_into_process(
                target_pid,
                &mem_obj,
                mem_cap.node_id,
                vaddr,
                PageFlags::new(pf),
            ) {
                Ok(()) => ok_ret(f),
                Err(e) => err_ret(f, e),
            }
        }
        KernelObject::Mmio {
            phys_base,
            page_count,
        } => {
            if (req_rights & rights::EXECUTE) != 0 {
                return err_ret(f, SysError::InvalidArg);
            }
            match task::map_mmio_into_process(
                target_pid,
                phys_base,
                page_count,
                mem_cap.node_id,
                vaddr,
                (req_rights & rights::WRITE) != 0,
                write_through,
            ) {
                Ok(()) => ok_ret(f),
                Err(e) => err_ret(f, e),
            }
        }
        _ => err_ret(f, SysError::WrongObjectType),
    }
}

fn sys_mem_unmap(f: &mut SyscallFrame) {
    let proc_slot = f.rdi as u32;
    let vaddr = f.rsi;
    let (caller_pid, _) = task::current_ids();
    let Some(proc_cap) = task::get_cap(caller_pid, proc_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    let KernelObject::Process(target_pid) = proc_cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    if target_pid != caller_pid && (proc_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    match task::unmap_from_process(target_pid, vaddr) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_irq_wait(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::IRQ_WAIT) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Irq(irq_num) = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    match irq::wait_irq(irq_num) {
        Ok(()) => ok_ret(f),
        Err(()) => err_ret(f, SysError::InvalidArg),
    }
}

fn sys_irq_ack(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::IRQ_ACK) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Irq(irq_num) = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    match irq::ack_irq(irq_num) {
        Ok(()) => ok_ret(f),
        Err(()) => err_ret(f, SysError::InvalidArg),
    }
}

fn sys_proc_spawn(f: &mut SyscallFrame) {
    let self_slot = f.rdi as u32;
    let elf_mem_slot = f.rsi as u32;
    let quota_pages = f.rdx as usize;
    let dst_proc_slot = f.r10 as u32;
    let self_rights = f.r8 as u32;

    let (caller_pid, _) = task::current_ids();
    let Some(self_cap) = task::get_cap(caller_pid, self_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (self_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let Some(elf_cap) = task::get_cap(caller_pid, elf_mem_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (elf_cap.rights & rights::READ) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Memory(mem_obj) = elf_cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };

    let elf_bytes = mem_obj.read_all();
    let (new_pid, entry_va, stack_top) =
        match task::create_user_process(&elf_bytes, quota_pages.min(32_768)) {
            Ok(res) => res,
            Err(e) => return err_ret(f, e),
        };
    task::set_self_cap_rights(new_pid, self_rights);

    let proc_cap = Capability::new_root(KernelObject::Process(new_pid), rights::ALL);
    if let Err(e) = task::insert_cap(caller_pid, dst_proc_slot, proc_cap) {
        return err_ret(f, e);
    }
    f.rdi = entry_va;
    f.rsi = stack_top;
    ok_ret(f);
}

fn sys_proc_kill(f: &mut SyscallFrame) {
    let proc_slot = f.rdi as u32;
    let exit_code = f.rsi as i64;
    let (caller_pid, _) = task::current_ids();
    let Some(proc_cap) = task::get_cap(caller_pid, proc_slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (proc_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Process(target_pid) = proc_cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    match task::kill_process(target_pid, exit_code) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_ep_create(f: &mut SyscallFrame) {
    let dst_slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    let Some(self_cap) = task::get_cap(pid, 0) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (self_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let ep = Arc::new(SpinLock::new(EndpointState::new()));
    let cap = Capability::new_root(KernelObject::Endpoint(ep), rights::ALL);
    match task::insert_cap(pid, dst_slot, cap) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_notify_create(f: &mut SyscallFrame) {
    let dst_slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    let n = Arc::new(SpinLock::new(NotificationState::new()));
    let cap = Capability::new_root(KernelObject::Notification(n), rights::ALL);
    match task::insert_cap(pid, dst_slot, cap) {
        Ok(()) => ok_ret(f),
        Err(e) => err_ret(f, e),
    }
}

fn sys_notify_signal(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let bits = f.rsi;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::SEND) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Notification(n) = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    let effective_bits = if cap.badge != 0 { cap.badge } else { bits };
    notify::signal(&n, effective_bits);
    ok_ret(f);
}

fn sys_notify_wait(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::RECV) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Notification(n) = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    let bits = notify::wait(&n);
    f.rdi = bits;
    ok_ret(f);
}

fn sys_timer_arm(f: &mut SyscallFrame) {
    let slot = f.rdi as u32;
    let bits = f.rsi;
    let delay_ticks = f.rdx;
    let period_ticks = f.r10;
    let (pid, _) = task::current_ids();
    let Some(cap) = task::get_cap(pid, slot) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (cap.rights & rights::SEND) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let KernelObject::Notification(n) = cap.object else {
        return err_ret(f, SysError::WrongObjectType);
    };
    let effective_bits = if cap.badge != 0 { cap.badge } else { bits };
    notify::arm_timer(&n, effective_bits, delay_ticks, period_ticks);
    ok_ret(f);
}

fn sys_idle_stats(f: &mut SyscallFrame) {
    let (pid, _) = task::current_ids();
    let Some(self_cap) = task::get_cap(pid, 0) else {
        return err_ret(f, SysError::InvalidCapability);
    };
    if (self_cap.rights & rights::MANAGE) == 0 {
        return err_ret(f, SysError::MissingRights);
    }
    let (ticks, idle, total) = task::idle_stats();
    f.rdi = ticks;
    f.rsi = idle;
    f.rdx = total;
    ok_ret(f);
}

pub fn dispatch(f: &mut SyscallFrame) {
    match f.rax {
        nr::DEBUG_LOG => sys_debug_log(f),
        nr::YIELD => {
            task::yield_current();
            ok_ret(f);
        }
        nr::THREAD_EXIT => task::exit_current_thread(f.rdi as i64),
        nr::THREAD_CREATE => sys_thread_create(f),
        nr::IPC_SEND => sys_ipc_send(f),
        nr::IPC_RECV => sys_ipc_recv(f),
        nr::IPC_CALL => sys_ipc_call(f),
        nr::IPC_REPLY => sys_ipc_reply(f),
        nr::CAP_DERIVE => sys_cap_derive(f),
        nr::CAP_GRANT => sys_cap_grant(f),
        nr::CAP_REVOKE => sys_cap_revoke(f),
        nr::CAP_DROP => sys_cap_drop(f),
        nr::MEM_CREATE => sys_mem_create(f),
        nr::MEM_MAP => sys_mem_map(f),
        nr::MEM_UNMAP => sys_mem_unmap(f),
        nr::IRQ_WAIT => sys_irq_wait(f),
        nr::IRQ_ACK => sys_irq_ack(f),
        nr::PROC_SPAWN => sys_proc_spawn(f),
        nr::EP_CREATE => sys_ep_create(f),
        nr::DMA_ALLOC => sys_dma_alloc(f),
        nr::MMIO_CREATE => sys_mmio_create(f),
        nr::IRQ_ALLOC => sys_irq_alloc(f),
        nr::IOPORT_READ => sys_ioport_read(f),
        nr::IOPORT_WRITE => sys_ioport_write(f),
        nr::PROC_KILL => sys_proc_kill(f),
        nr::NOTIFY_CREATE => sys_notify_create(f),
        nr::NOTIFY_SIGNAL => sys_notify_signal(f),
        nr::NOTIFY_WAIT => sys_notify_wait(f),
        nr::TIMER_ARM => sys_timer_arm(f),
        nr::SYS_IDLE_STATS => sys_idle_stats(f),
        _ => err_ret(f, SysError::InvalidSyscall),
    }
}
