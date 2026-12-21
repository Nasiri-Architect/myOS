// kernel/src/ipc.rs
//! Synchronous L4/seL4-style rendezvous IPC with register payloads and capability transfer.

use alloc::collections::VecDeque;

use myos_abi::{CAP_NONE, SysError, rights};

use crate::cap::{self, Capability, KernelObject};
use crate::task::{self, ThreadState, Tid};

#[derive(Copy, Clone, Default)]
pub struct IpcMessage {
    pub label: u64,
    pub w0: u64,
    pub w1: u64,
    pub w2: u64,
    pub badge: u64,
    pub cap_transferred: bool,
}

pub struct EndpointState {
    pub send_queue: VecDeque<Tid>,
    pub recv_queue: VecDeque<Tid>,
}

impl EndpointState {
    pub const fn new() -> Self {
        Self {
            send_queue: VecDeque::new(),
            recv_queue: VecDeque::new(),
        }
    }
}

fn prepare_transfer_cap(
    sender_pid: task::Pid,
    send_cap_slot: u32,
) -> Result<Option<Capability>, SysError> {
    if send_cap_slot == CAP_NONE {
        return Ok(None);
    }
    let cap = task::get_cap(sender_pid, send_cap_slot).ok_or(SysError::InvalidCapability)?;
    if (cap.rights & rights::GRANT) == 0 {
        return Err(SysError::MissingRights);
    }
    // Derive a child node so the sender (if holding REVOKE) retains revocation control.
    let child = cap.derive(cap.rights, cap.badge).ok_or(SysError::MissingRights)?;
    Ok(Some(child))
}

fn install_transferred_cap(
    receiver_pid: task::Pid,
    recv_cap_slot: u32,
    cap_opt: Option<Capability>,
) -> Result<bool, SysError> {
    let Some(cap) = cap_opt else {
        return Ok(false);
    };
    if recv_cap_slot == CAP_NONE {
        return Ok(false);
    }
    task::insert_cap(receiver_pid, recv_cap_slot, cap)?;
    Ok(true)
}

pub fn ipc_send(
    ep_slot: u32,
    msg: IpcMessage,
    send_cap_slot: u32,
    is_call: bool,
    caller_recv_cap_slot: u32,
) -> Result<IpcMessage, SysError> {
    let (sender_pid, sender_tid) = task::current_ids();
    let ep_cap = task::get_cap(sender_pid, ep_slot).ok_or(SysError::InvalidCapability)?;
    if (ep_cap.rights & rights::SEND) == 0 {
        return Err(SysError::MissingRights);
    }
    let KernelObject::Endpoint(ep_arc) = ep_cap.object.clone() else {
        return Err(SysError::WrongObjectType);
    };
    let badge = ep_cap.badge;
    let xfer_cap = prepare_transfer_cap(sender_pid, send_cap_slot)?;

    let matched_receiver = {
        let mut ep = ep_arc.lock();
        let mut found = None;
        while let Some(rtid) = ep.recv_queue.pop_front() {
            if task::thread_exists_and_state(rtid, ThreadState::BlockedRecv) {
                found = Some(rtid);
                break;
            }
        }
        if found.is_none() {
            ep.send_queue.push_back(sender_tid);
        }
        found
    };

    if let Some(recv_tid) = matched_receiver {
        let recv_pid = task::thread_pid(recv_tid).ok_or(SysError::PeerExited)?;
        let recv_slot = task::take_pending_recv_cap_slot(recv_tid);
        let transferred = install_transferred_cap(recv_pid, recv_slot, xfer_cap)?;
        let delivered = IpcMessage {
            badge,
            cap_transferred: transferred,
            ..msg
        };
        task::deliver_to_receiver(recv_tid, delivered, is_call.then_some(sender_tid));

        if is_call {
            // Fast direct handoff to server, then block waiting for one-shot reply.
            task::set_pending_recv_cap_slot(sender_tid, caller_recv_cap_slot);
            task::block_and_switch_to(ThreadState::BlockedReply, Some(recv_tid));
            return task::take_ipc_result(sender_tid);
        }

        // Plain send: hand CPU directly to receiver for low rendezvous latency.
        task::yield_to(recv_tid);
        return Ok(IpcMessage::default());
    }

    // No waiting receiver: park message inside sender TCB and block until paired.
    task::store_outgoing_ipc(sender_tid, IpcMessage { badge, ..msg }, xfer_cap, is_call);
    if is_call {
        task::set_pending_recv_cap_slot(sender_tid, caller_recv_cap_slot);
    }
    task::block_and_switch_to(ThreadState::BlockedSend, None);
    task::take_ipc_result(sender_tid)
}

pub fn ipc_recv(ep_slot: u32, recv_cap_slot: u32) -> Result<IpcMessage, SysError> {
    let (recv_pid, recv_tid) = task::current_ids();
    let ep_cap = task::get_cap(recv_pid, ep_slot).ok_or(SysError::InvalidCapability)?;
    if (ep_cap.rights & rights::RECV) == 0 {
        return Err(SysError::MissingRights);
    }
    let KernelObject::Endpoint(ep_arc) = ep_cap.object.clone() else {
        return Err(SysError::WrongObjectType);
    };

    let matched_sender = {
        let mut ep = ep_arc.lock();
        let mut found = None;
        while let Some(stid) = ep.send_queue.pop_front() {
            if task::thread_exists_and_state(stid, ThreadState::BlockedSend) {
                found = Some(stid);
                break;
            }
        }
        if found.is_none() {
            ep.recv_queue.push_back(recv_tid);
        }
        found
    };

    if let Some(sender_tid) = matched_sender {
        let (mut msg, cap_opt, is_call) = task::take_outgoing_ipc(sender_tid)?;
        let transferred = install_transferred_cap(recv_pid, recv_cap_slot, cap_opt)?;
        msg.cap_transferred = transferred;

        if is_call {
            task::set_reply_target(recv_tid, sender_tid);
            task::set_thread_state(sender_tid, ThreadState::BlockedReply);
        } else {
            task::complete_ipc_ok(sender_tid, IpcMessage::default());
        }
        return Ok(msg);
    }

    task::set_pending_recv_cap_slot(recv_tid, recv_cap_slot);
    task::block_and_switch_to(ThreadState::BlockedRecv, None);
    task::take_ipc_result(recv_tid)
}

pub fn ipc_reply(msg: IpcMessage, send_cap_slot: u32) -> Result<(), SysError> {
    let (server_pid, server_tid) = task::current_ids();
    let caller_tid = task::take_reply_target(server_tid).ok_or(SysError::InvalidState)?;
    let caller_pid = task::thread_pid(caller_tid).ok_or(SysError::PeerExited)?;

    let xfer_cap = prepare_transfer_cap(server_pid, send_cap_slot)?;
    let recv_slot = task::take_pending_recv_cap_slot(caller_tid);
    let transferred = install_transferred_cap(caller_pid, recv_slot, xfer_cap)?;
    let reply = IpcMessage {
        badge: 0,
        cap_transferred: transferred,
        ..msg
    };

    task::complete_ipc_ok(caller_tid, reply);
    // Direct handoff back to caller avoids waiting for the next timer quantum.
    task::yield_to(caller_tid);
    Ok(())
}

/// Drops any pending IPC capability cleanly when a blocked thread is terminated.
pub fn cancel_thread_cap(cap_opt: Option<Capability>) {
    if let Some(c) = cap_opt {
        cap::unregister_node(c.node_id);
    }
}
