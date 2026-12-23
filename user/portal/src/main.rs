// user/portal/src/main.rs
#![no_std]
#![no_main]

//! File-picker portal service (P0-3 + P1-10):
//! - Private per-client SHM buffers bound to generation-tagged client badges.
//! - Approval, denial, status, and destination listing are restricted exclusively to
//!   the separate `portal::BADGE_APPROVER` capability held only by the OS Management panel.
//! - Signals the approver notification capability on export/deny so `os-panel` never polls.

use core::cell::UnsafeCell;
use core::ptr;

use userlib::{
    CAP_NONE, cap_derive, cap_drop, cap_revoke, ipc_recv, ipc_reply, mem_create, mem_map,
    mem_unmap, notif, notify_signal, portal, rights, uprintln, user_entry,
};

struct BufCell(UnsafeCell<[u8; portal::MAX_DATA_LEN]>);
unsafe impl Sync for BufCell {}

static STAGED_DATA: BufCell = BufCell(UnsafeCell::new([0; portal::MAX_DATA_LEN]));

#[derive(Copy, Clone)]
struct PortalClient {
    active: bool,
    generation: u64,
    shm_cap_slot: u32,
    ep_parent_slot: u32,
    va: u64,
    label: [u8; portal::MAX_CLIENT_LABEL_LEN],
    label_len: usize,
}

impl PortalClient {
    const fn empty(idx: usize) -> Self {
        Self {
            active: false,
            generation: 0,
            shm_cap_slot: portal::SLOT_CLIENT_SHM_BASE + idx as u32,
            ep_parent_slot: portal::SLOT_CLIENT_EP_PARENT_BASE + idx as u32,
            va: portal::CLIENT_SHM_BASE + (idx as u64) * portal::CLIENT_SHM_STRIDE,
            label: [0; portal::MAX_CLIENT_LABEL_LEN],
            label_len: 0,
        }
    }

    fn destroy(&mut self) {
        if self.active {
            let _ = cap_revoke(self.ep_parent_slot);
            let _ = cap_drop(self.ep_parent_slot);
            unsafe {
                ptr::write_bytes(self.va as *mut u8, 0, portal::SHM_PAGES as usize * 4096);
            }
            let _ = cap_revoke(self.shm_cap_slot);
            let _ = mem_unmap(portal::SLOT_SELF, self.va);
            let _ = cap_drop(self.shm_cap_slot);
        }
        self.active = false;
        self.generation = 0;
        self.label.fill(0);
        self.label_len = 0;
    }
}

fn is_valid_filename(bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > portal::MAX_NAME_LEN {
        return false;
    }
    if bytes == b"." || bytes == b".." {
        return false;
    }
    for &b in bytes {
        if b == 0 || b == b'/' || b == b'\\' || b < 0x20 || b == 0x7F {
            return false;
        }
    }
    core::str::from_utf8(bytes).is_ok()
}

fn find_active_client<'a>(
    clients: &'a [PortalClient; portal::MAX_CLIENTS],
    badge: u64,
) -> Option<&'a PortalClient> {
    if badge == 0 || badge == portal::BADGE_APPROVER {
        return None;
    }
    let (idx, generation) = portal::unpack_client_badge(badge);
    if idx >= portal::MAX_CLIENTS || generation == 0 {
        return None;
    }
    let c = &clients[idx];
    if c.active && c.generation == generation {
        Some(c)
    } else {
        None
    }
}

fn clear_pending(
    staged: &mut [u8; portal::MAX_DATA_LEN],
    has_pending: &mut bool,
    approved: &mut bool,
    pending_from_badge: &mut u64,
    target_client_badge: &mut u64,
    src_name_buf: &mut [u8; portal::MAX_NAME_LEN],
    src_name_len: &mut usize,
    dst_name_buf: &mut [u8; portal::MAX_NAME_LEN],
    dst_name_len: &mut usize,
    data_len: &mut usize,
) {
    if *data_len > 0 {
        staged[..*data_len].fill(0);
    }
    src_name_buf.fill(0);
    dst_name_buf.fill(0);
    *src_name_len = 0;
    *dst_name_len = 0;
    *data_len = 0;
    *pending_from_badge = 0;
    *target_client_badge = 0;
    *has_pending = false;
    *approved = false;
}

fn portal_main(_arg0: u64) -> i64 {
    assert_eq!(mem_create(portal::APPROVER_SHM_PAGES, portal::SLOT_APPROVER_SHM), 0);
    assert_eq!(
        mem_map(
            portal::SLOT_SELF,
            portal::SLOT_APPROVER_SHM,
            portal::APPROVER_SHM_VA,
            rights::READ | rights::WRITE
        ),
        0
    );
    let approver_shm = portal::APPROVER_SHM_VA as *mut u8;
    unsafe {
        ptr::write_bytes(approver_shm, 0, portal::APPROVER_SHM_PAGES as usize * 4096);
    }

    let mut clients = [const { PortalClient::empty(0) }; portal::MAX_CLIENTS];
    for (i, c) in clients.iter_mut().enumerate() {
        *c = PortalClient::empty(i);
    }

    let mut next_generation: u64 = 1;
    let mut has_pending = false;
    let mut approved = false;
    let mut has_approver_notify = false;
    let mut pending_from_badge: u64 = 0;
    let mut target_client_badge: u64 = 0;
    let mut src_name_buf = [0u8; portal::MAX_NAME_LEN];
    let mut src_name_len = 0usize;
    let mut dst_name_buf = [0u8; portal::MAX_NAME_LEN];
    let mut dst_name_len = 0usize;
    let mut data_len = 0usize;
    let staged = unsafe { &mut *STAGED_DATA.0.get() };

    uprintln!("[portal] File-picker portal online [approver-cap + destination picker + notify]");

    loop {
        let _ = cap_drop(portal::SLOT_DERIVE_TMP);
        let Ok(msg) = ipc_recv(portal::SLOT_EP, portal::SLOT_DERIVE_TMP) else {
            return -1;
        };

        if msg.label == portal::LABEL_REGISTER_CLIENT || msg.label == portal::LABEL_UNREGISTER_CLIENT {
            if msg.badge != 0 {
                let _ = ipc_reply(portal::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                continue;
            }
            if msg.label == portal::LABEL_REGISTER_CLIENT {
                let Some(idx) = clients.iter().position(|c| !c.active) else {
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let generation = next_generation;
                next_generation = next_generation.saturating_add(1).max(1);
                let badge = portal::make_client_badge(idx, generation);

                let c = &mut clients[idx];
                if mem_create(portal::SHM_PAGES, c.shm_cap_slot) != 0 {
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                }
                if mem_map(portal::SLOT_SELF, c.shm_cap_slot, c.va, rights::READ | rights::WRITE) != 0 {
                    let _ = cap_drop(c.shm_cap_slot);
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                }
                unsafe {
                    ptr::write_bytes(c.va as *mut u8, 0, portal::SHM_PAGES as usize * 4096);
                }

                let _ = cap_drop(c.ep_parent_slot);
                if cap_derive(
                    portal::SLOT_CLIENT_EP,
                    rights::SEND | rights::DERIVE | rights::GRANT | rights::REVOKE,
                    badge,
                    c.ep_parent_slot,
                ) != 0
                {
                    let _ = mem_unmap(portal::SLOT_SELF, c.va);
                    let _ = cap_drop(c.shm_cap_slot);
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                }

                let _ = cap_drop(portal::SLOT_DERIVE_TMP);
                if cap_derive(
                    c.ep_parent_slot,
                    rights::SEND | rights::DERIVE | rights::GRANT,
                    badge,
                    portal::SLOT_DERIVE_TMP,
                ) != 0
                {
                    let _ = cap_drop(c.ep_parent_slot);
                    let _ = mem_unmap(portal::SLOT_SELF, c.va);
                    let _ = cap_drop(c.shm_cap_slot);
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                }

                c.label_len = portal::unpack_app_id(msg.w0, msg.w1, msg.w2, &mut c.label);
                c.active = true;
                c.generation = generation;
                let _ = ipc_reply(portal::ERR_OK, badge, 0, 0, portal::SLOT_DERIVE_TMP);
                let _ = cap_drop(portal::SLOT_DERIVE_TMP);
            } else {
                let (idx, generation) = portal::unpack_client_badge(msg.w0);
                if idx < portal::MAX_CLIENTS
                    && generation != 0
                    && clients[idx].active
                    && clients[idx].generation == generation
                {
                    if has_pending && (pending_from_badge == msg.w0 || target_client_badge == msg.w0) {
                        clear_pending(
                            staged,
                            &mut has_pending,
                            &mut approved,
                            &mut pending_from_badge,
                            &mut target_client_badge,
                            &mut src_name_buf,
                            &mut src_name_len,
                            &mut dst_name_buf,
                            &mut dst_name_len,
                            &mut data_len,
                        );
                        if has_approver_notify {
                            let _ = notify_signal(portal::SLOT_APPROVER_NOTIFY, notif::PORTAL);
                        }
                    }
                    clients[idx].destroy();
                    let _ = ipc_reply(portal::ERR_OK, 0, 0, 0, CAP_NONE);
                } else {
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                }
            }
            continue;
        }

        if matches!(
            msg.label,
            portal::LABEL_APPROVE
                | portal::LABEL_DENY
                | portal::LABEL_STATUS
                | portal::LABEL_LIST_CLIENTS
                | portal::LABEL_GET_APPROVER_SHM
                | portal::LABEL_SET_APPROVER_NOTIFY
        ) {
            if msg.badge != portal::BADGE_APPROVER {
                let _ = ipc_reply(portal::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                continue;
            }
            match msg.label {
                portal::LABEL_SET_APPROVER_NOTIFY => {
                    if msg.cap_transferred {
                        let _ = cap_drop(portal::SLOT_APPROVER_NOTIFY);
                        let rc = cap_derive(
                            portal::SLOT_DERIVE_TMP,
                            rights::SEND,
                            notif::PORTAL,
                            portal::SLOT_APPROVER_NOTIFY,
                        );
                        has_approver_notify = rc == 0;
                        let _ = ipc_reply(if rc == 0 { portal::ERR_OK } else { portal::ERR_INVALID }, 0, 0, 0, CAP_NONE);
                    } else {
                        let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    }
                }
                portal::LABEL_GET_APPROVER_SHM => {
                    let _ = ipc_reply(
                        portal::ERR_OK,
                        portal::APPROVER_SHM_PAGES * 4096,
                        0,
                        0,
                        portal::SLOT_APPROVER_SHM,
                    );
                }
                portal::LABEL_STATUS => {
                    unsafe {
                        ptr::write_bytes(approver_shm.add(portal::APPROVER_SRC_NAME_OFF), 0, portal::MAX_NAME_LEN);
                        if has_pending && src_name_len > 0 {
                            ptr::copy_nonoverlapping(
                                src_name_buf.as_ptr(),
                                approver_shm.add(portal::APPROVER_SRC_NAME_OFF),
                                src_name_len,
                            );
                        }
                        let len_u32 = if has_pending { src_name_len as u32 } else { 0 };
                        ptr::copy_nonoverlapping(
                            len_u32.to_le_bytes().as_ptr(),
                            approver_shm.add(portal::APPROVER_SRC_NAME_LEN_OFF),
                            4,
                        );
                    }
                    let flags = u64::from(has_pending) | (u64::from(approved) << 1);
                    let _ = ipc_reply(portal::ERR_OK, flags, pending_from_badge, data_len as u64, CAP_NONE);
                }
                portal::LABEL_LIST_CLIENTS => {
                    let mut count = 0usize;
                    for c in &clients {
                        if !c.active {
                            continue;
                        }
                        let badge = portal::make_client_badge(
                            clients.iter().position(|x| x.active && x.generation == c.generation).unwrap_or(0),
                            c.generation,
                        );
                        let off = portal::APPROVER_CLIENTS_OFF + count * portal::CLIENT_ENTRY_SIZE;
                        unsafe {
                            let dst = approver_shm.add(off);
                            ptr::write_bytes(dst, 0, portal::CLIENT_ENTRY_SIZE);
                            ptr::copy_nonoverlapping(badge.to_le_bytes().as_ptr(), dst, 8);
                            ptr::copy_nonoverlapping((c.label_len as u32).to_le_bytes().as_ptr(), dst.add(8), 4);
                            let is_src = u32::from(has_pending && badge == pending_from_badge);
                            ptr::copy_nonoverlapping(is_src.to_le_bytes().as_ptr(), dst.add(12), 4);
                            ptr::copy_nonoverlapping(c.label.as_ptr(), dst.add(16), c.label_len);
                        }
                        count += 1;
                    }
                    let _ = ipc_reply(portal::ERR_OK, count as u64, 0, 0, CAP_NONE);
                }
                portal::LABEL_APPROVE => {
                    let target = msg.w0;
                    let req_dst_len = msg.w1 as usize;
                    if !has_pending || find_active_client(&clients, target).is_none() {
                        let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    if req_dst_len == 0 {
                        dst_name_buf[..src_name_len].copy_from_slice(&src_name_buf[..src_name_len]);
                        dst_name_len = src_name_len;
                    } else if req_dst_len <= portal::MAX_NAME_LEN {
                        let raw = unsafe {
                            core::slice::from_raw_parts(
                                approver_shm.add(portal::APPROVER_DST_NAME_OFF),
                                req_dst_len,
                            )
                        };
                        if !is_valid_filename(raw) {
                            let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                            continue;
                        }
                        dst_name_buf.fill(0);
                        dst_name_buf[..req_dst_len].copy_from_slice(raw);
                        dst_name_len = req_dst_len;
                    } else {
                        let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    target_client_badge = target;
                    approved = true;
                    let dname = core::str::from_utf8(&dst_name_buf[..dst_name_len]).unwrap_or("?");
                    uprintln!(
                        "[portal] Approved transfer of {data_len} B -> client {target:#x} as '{dname}'"
                    );
                    let _ = ipc_reply(portal::ERR_OK, 1, 0, 0, CAP_NONE);
                }
                portal::LABEL_DENY => {
                    if has_pending {
                        uprintln!("[portal] Denied & wiped pending transfer of {data_len} B");
                        clear_pending(
                            staged,
                            &mut has_pending,
                            &mut approved,
                            &mut pending_from_badge,
                            &mut target_client_badge,
                            &mut src_name_buf,
                            &mut src_name_len,
                            &mut dst_name_buf,
                            &mut dst_name_len,
                            &mut data_len,
                        );
                        let _ = ipc_reply(portal::ERR_OK, 1, 0, 0, CAP_NONE);
                    } else {
                        let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    }
                }
                _ => {
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                }
            }
            continue;
        }

        match msg.label {
            portal::LABEL_GET_SHM => {
                let Some(c) = find_active_client(&clients, msg.badge) else {
                    let _ = ipc_reply(portal::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let _ = ipc_reply(portal::ERR_OK, portal::SHM_PAGES * 4096, 0, 0, c.shm_cap_slot);
            }
            portal::LABEL_EXPORT => {
                let Some(c) = find_active_client(&clients, msg.badge) else {
                    let _ = ipc_reply(portal::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                    continue;
                };
                let nl = msg.w0 as usize;
                let dl = (msg.w1 as usize).min(portal::MAX_DATA_LEN);
                if nl == 0 || nl > portal::MAX_NAME_LEN {
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let raw_name = unsafe {
                    core::slice::from_raw_parts((c.va as *const u8).add(portal::NAME_OFF), nl)
                };
                if !is_valid_filename(raw_name) {
                    let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    continue;
                }
                clear_pending(
                    staged,
                    &mut has_pending,
                    &mut approved,
                    &mut pending_from_badge,
                    &mut target_client_badge,
                    &mut src_name_buf,
                    &mut src_name_len,
                    &mut dst_name_buf,
                    &mut dst_name_len,
                    &mut data_len,
                );
                src_name_buf[..nl].copy_from_slice(raw_name);
                src_name_len = nl;
                unsafe {
                    ptr::copy_nonoverlapping(
                        (c.va as *const u8).add(portal::DATA_OFF),
                        staged.as_mut_ptr(),
                        dl,
                    );
                }
                data_len = dl;
                has_pending = true;
                approved = false;
                pending_from_badge = msg.badge;
                if has_approver_notify {
                    let _ = notify_signal(portal::SLOT_APPROVER_NOTIFY, notif::PORTAL);
                }
                let nstr = core::str::from_utf8(&src_name_buf[..src_name_len]).unwrap_or("?");
                uprintln!("[portal] Export queued from client {:#x}: '{nstr}' ({data_len} B)", msg.badge);
                let _ = ipc_reply(portal::ERR_OK, 0, 0, 0, CAP_NONE);
            }
            portal::LABEL_IMPORT => {
                let Some(c) = find_active_client(&clients, msg.badge) else {
                    let _ = ipc_reply(portal::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                    continue;
                };
                if !has_pending || !approved || msg.badge != target_client_badge {
                    let _ = ipc_reply(portal::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                    continue;
                }
                let max_dl = (msg.w0 as usize).min(data_len);
                let out_nl = dst_name_len;
                unsafe {
                    ptr::copy_nonoverlapping(
                        dst_name_buf.as_ptr(),
                        (c.va as *mut u8).add(portal::NAME_OFF),
                        out_nl,
                    );
                    ptr::copy_nonoverlapping(
                        staged.as_ptr(),
                        (c.va as *mut u8).add(portal::DATA_OFF),
                        max_dl,
                    );
                }
                clear_pending(
                    staged,
                    &mut has_pending,
                    &mut approved,
                    &mut pending_from_badge,
                    &mut target_client_badge,
                    &mut src_name_buf,
                    &mut src_name_len,
                    &mut dst_name_buf,
                    &mut dst_name_len,
                    &mut data_len,
                );
                if has_approver_notify {
                    let _ = notify_signal(portal::SLOT_APPROVER_NOTIFY, notif::PORTAL);
                }
                let _ = ipc_reply(portal::ERR_OK, out_nl as u64, max_dl as u64, 0, CAP_NONE);
            }
            _ => {
                let _ = ipc_reply(portal::ERR_INVALID, 0, 0, 0, CAP_NONE);
            }
        }
    }
}

user_entry!(portal_main);
