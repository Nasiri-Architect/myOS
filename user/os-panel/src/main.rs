// user/os-panel/src/main.rs
#![no_std]
#![no_main]

//! Built-in OS Management Panel (P0-3 + P1-9 + P1-10 + P1-12):
//! - Completely event-driven via `notify_wait` (zero polling, zero timers when idle).
//! - Handles exact-size surface replacement on `EV_RESIZE` via ping-pong slots.
//! - Install from disk pkgstore with a consent screen listing every requested
//!   permission and its manifest reason with individual ALLOW/DENY toggles.
//! - Manage installed apps: uninstall or edit permissions (takes effect immediately).
//! - Live settings: UI language (FA/EN), keyboard layout (US/FA), grid cols/rows.
//! - Exclusive `portal::BADGE_APPROVER` file-picker with destination app & rename.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use text_engine::{RgbColor, TextEngine};
use userlib::{
    CAP_NONE, UserHeap, cap_derive, cap_drop, compositor, input, ipc_call, mem_create, mem_map,
    mem_unmap, notif, notify_create, notify_signal, notify_wait, os_ctl, perm, pkgmgr, portal,
    rights, uprintln, user_entry, yield_now,
};

#[global_allocator]
static HEAP: UserHeap = UserHeap::uninit();

static VAZIRMATN_TTF: &[u8] = include_bytes!("../../../assets/fonts/Vazirmatn-Regular.ttf");

const SLOT_SELF: u32 = 0;
const SLOT_COMP_EP: u32 = 1;
const SLOT_SURF: u32 = 2;
const SLOT_HEAP: u32 = 3;
const SLOT_PKGMGR_EP: u32 = 4;
const SLOT_PORTAL_EP: u32 = 5;
const SLOT_PORTAL_APPROVER_SHM: u32 = 6;
const SLOT_OS_CTL_SHM: u32 = 7;
const SLOT_PKGMGR_META_SHM: u32 = 8;
const SLOT_INIT_NOTIFY: u32 = 9;
const SLOT_SELF_NOTIFY: u32 = 10;
const SLOT_SELF_NOTIFY_SEND: u32 = 11;
const SLOT_SURF_ALT: u32 = 12;

const HEAP_VA: u64 = 0x0000_0000_7000_0000;
const HEAP_PAGES: u64 = 1536; // 6 MiB dynamic free-list heap.
const LIST_WINDOW: usize = 8;

#[derive(Copy, Clone, PartialEq, Eq)]
enum Screen {
    Main,
    Available,
    Consent,
    Installed,
    EditPerms,
}

#[derive(Copy, Clone)]
struct PortalTarget {
    badge: u64,
    label: [u8; portal::MAX_CLIENT_LABEL_LEN],
    label_len: usize,
    is_source: bool,
}

impl PortalTarget {
    const fn empty() -> Self {
        Self {
            badge: 0,
            label: [0; portal::MAX_CLIENT_LABEL_LEN],
            label_len: 0,
            is_source: false,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.label[..self.label_len]).unwrap_or("app")
    }
}

#[derive(Copy, Clone)]
struct AvailPkg {
    name: [u8; pkgmgr::MAX_NAME_LEN],
    name_len: usize,
    size: u64,
}

impl AvailPkg {
    const fn empty() -> Self {
        Self {
            name: [0; pkgmgr::MAX_NAME_LEN],
            name_len: 0,
            size: 0,
        }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.name[..self.name_len]).unwrap_or("")
    }
}

#[derive(Copy, Clone)]
struct InstalledApp {
    slot: u32,
    granted_mask: u32,
    app_id: [u8; pkgmgr::MAX_APP_ID_LEN],
    id_len: usize,
    version: [u8; pkgmgr::MAX_VERSION_LEN],
    ver_len: usize,
}

impl InstalledApp {
    const fn empty() -> Self {
        Self {
            slot: 0,
            granted_mask: 0,
            app_id: [0; pkgmgr::MAX_APP_ID_LEN],
            id_len: 0,
            version: [0; pkgmgr::MAX_VERSION_LEN],
            ver_len: 0,
        }
    }

    fn id_str(&self) -> &str {
        core::str::from_utf8(&self.app_id[..self.id_len]).unwrap_or("")
    }
}

#[derive(Copy, Clone)]
struct PermItem {
    bit: u32,
    allowed: bool,
    reason: [u8; pkgmgr::MANIFEST_REASON_MAX],
    reason_len: usize,
}

impl PermItem {
    const fn empty() -> Self {
        Self {
            bit: 0,
            allowed: false,
            reason: [0; pkgmgr::MANIFEST_REASON_MAX],
            reason_len: 0,
        }
    }

    fn reason_str(&self) -> &str {
        core::str::from_utf8(&self.reason[..self.reason_len]).unwrap_or("")
    }
}

struct ConsentState {
    filename: [u8; pkgmgr::MAX_NAME_LEN],
    filename_len: usize,
    app_slot: u32,
    app_id: [u8; pkgmgr::MAX_APP_ID_LEN],
    id_len: usize,
    version: [u8; pkgmgr::MAX_VERSION_LEN],
    ver_len: usize,
    quota_kib: u64,
    perm_count: usize,
    perms: [PermItem; pkgmgr::MANIFEST_MAX_PERMS],
    cursor: usize,
}

impl ConsentState {
    const fn empty() -> Self {
        Self {
            filename: [0; pkgmgr::MAX_NAME_LEN],
            filename_len: 0,
            app_slot: 0,
            app_id: [0; pkgmgr::MAX_APP_ID_LEN],
            id_len: 0,
            version: [0; pkgmgr::MAX_VERSION_LEN],
            ver_len: 0,
            quota_kib: 0,
            perm_count: 0,
            perms: [PermItem::empty(); pkgmgr::MANIFEST_MAX_PERMS],
            cursor: 0,
        }
    }

    fn selected_mask(&self) -> u32 {
        let mut mask = 0u32;
        for p in self.perms.iter().take(self.perm_count) {
            if p.allowed {
                mask |= p.bit;
            }
        }
        mask
    }

    fn id_str(&self) -> &str {
        core::str::from_utf8(&self.app_id[..self.id_len]).unwrap_or("")
    }

    fn ver_str(&self) -> &str {
        core::str::from_utf8(&self.version[..self.ver_len]).unwrap_or("")
    }

    fn file_str(&self) -> &str {
        core::str::from_utf8(&self.filename[..self.filename_len]).unwrap_or("")
    }
}

fn perm_name(bit: u32) -> &'static str {
    match bit {
        perm::STORAGE => "STORAGE",
        perm::PORTAL => "PORTAL",
        perm::TEXT => "TEXT",
        perm::INPUT => "INPUT",
        perm::TIME => "TIME",
        perm::LOG => "LOG",
        _ => "PERM",
    }
}

fn fill_rect(buf: &mut [u32], sw: u32, sh: u32, x: u32, y: u32, w: u32, h: u32, c: u32) {
    let x1 = (x + w).min(sw);
    let y1 = (y + h).min(sh);
    for py in y.min(sh)..y1 {
        let off = (py as usize) * (sw as usize);
        for px in x.min(sw)..x1 {
            buf[off + px as usize] = c;
        }
    }
}

fn fmt_u64(mut n: u64, out: &mut [u8; 20]) -> &str {
    if n == 0 {
        out[0] = b'0';
        return core::str::from_utf8(&out[..1]).unwrap_or("0");
    }
    let mut tmp = [0u8; 20];
    let mut i = 0usize;
    while n > 0 && i < 20 {
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        i += 1;
    }
    for j in 0..i {
        out[j] = tmp[i - 1 - j];
    }
    core::str::from_utf8(&out[..i]).unwrap_or("0")
}

fn os_ctl_call(cmd: u32, arg0: u64, arg1: u64) -> (u64, u64, u64) {
    let mb = os_ctl::PANEL_SHM_VA as *mut os_ctl::Mailbox;
    unsafe {
        let state = &*(core::ptr::addr_of!((*mb).state) as *const AtomicU32);
        while state.load(Ordering::Acquire) != os_ctl::STATE_IDLE {
            yield_now();
        }
        (*mb).cmd = cmd;
        (*mb).arg0 = arg0;
        (*mb).arg1 = arg1;
        (*mb).status = 0;
        (*mb).res0 = 0;
        (*mb).res1 = 0;
        state.store(os_ctl::STATE_PENDING, Ordering::Release);
        let _ = notify_signal(SLOT_INIT_NOTIFY, notif::OS_CTL);
        while state.load(Ordering::Acquire) != os_ctl::STATE_DONE {
            yield_now();
        }
        let res = ((*mb).status, (*mb).res0, (*mb).res1);
        state.store(os_ctl::STATE_IDLE, Ordering::Release);
        res
    }
}

fn stage_meta_name(name: &str) -> u64 {
    let n = name.len().min(pkgmgr::MAX_NAME_LEN);
    unsafe {
        ptr::write_bytes(pkgmgr::META_SHM_VA as *mut u8, 0, pkgmgr::MAX_NAME_LEN);
        ptr::copy_nonoverlapping(name.as_ptr(), pkgmgr::META_SHM_VA as *mut u8, n);
    }
    n as u64
}

fn load_available(out: &mut Vec<AvailPkg>) {
    out.clear();
    let Ok(r) = ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_LIST_AVAILABLE, 0, 0, 0, CAP_NONE, CAP_NONE) else {
        return;
    };
    if r.label != pkgmgr::OK {
        return;
    }
    let count = (r.w0 as usize).min(pkgmgr::META_SHM_BYTES / pkgmgr::AVAIL_ENTRY_SIZE);
    let base = pkgmgr::META_SHM_VA as *const u8;
    for i in 0..count {
        let off = i * pkgmgr::AVAIL_ENTRY_SIZE;
        let mut item = AvailPkg::empty();
        let mut sz_b = [0u8; 8];
        unsafe {
            ptr::copy_nonoverlapping(base.add(off), item.name.as_mut_ptr(), pkgmgr::MAX_NAME_LEN);
            ptr::copy_nonoverlapping(base.add(off + 32), sz_b.as_mut_ptr(), 8);
        }
        item.name_len = item
            .name
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(pkgmgr::MAX_NAME_LEN);
        item.size = u64::from_le_bytes(sz_b);
        out.push(item);
    }
}

fn load_installed(out: &mut Vec<InstalledApp>) {
    out.clear();
    let Ok(r) = ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_LIST_APPS, 0, 0, 0, CAP_NONE, CAP_NONE) else {
        return;
    };
    if r.label != pkgmgr::OK {
        return;
    }
    let count = (r.w0 as usize).min(pkgmgr::MAX_APPS);
    let base = pkgmgr::META_SHM_VA as *const u8;
    for i in 0..count {
        let off = i * pkgmgr::APP_ENTRY_SIZE;
        let mut item = InstalledApp::empty();
        let mut u_b = [0u8; 4];
        unsafe {
            let p = base.add(off);
            ptr::copy_nonoverlapping(p, u_b.as_mut_ptr(), 4);
            item.slot = u32::from_le_bytes(u_b);
            ptr::copy_nonoverlapping(p.add(24), u_b.as_mut_ptr(), 4);
            item.granted_mask = u32::from_le_bytes(u_b);
            ptr::copy_nonoverlapping(p.add(40), u_b.as_mut_ptr(), 4);
            item.id_len = (u32::from_le_bytes(u_b) as usize).min(pkgmgr::MAX_APP_ID_LEN);
            ptr::copy_nonoverlapping(p.add(44), u_b.as_mut_ptr(), 4);
            item.ver_len = (u32::from_le_bytes(u_b) as usize).min(pkgmgr::MAX_VERSION_LEN);
            ptr::copy_nonoverlapping(p.add(48), item.app_id.as_mut_ptr(), item.id_len);
            ptr::copy_nonoverlapping(p.add(80), item.version.as_mut_ptr(), item.ver_len);
        }
        out.push(item);
    }
}

fn read_manifest_from_meta_shm(cs: &mut ConsentState, initial_granted: u32) {
    let base = pkgmgr::META_SHM_VA as *const u8;
    let mut u_b = [0u8; 4];
    let mut q_b = [0u8; 8];
    unsafe {
        ptr::copy_nonoverlapping(base, u_b.as_mut_ptr(), 4);
        cs.id_len = (u32::from_le_bytes(u_b) as usize).min(pkgmgr::MAX_APP_ID_LEN);
        ptr::copy_nonoverlapping(base.add(4), u_b.as_mut_ptr(), 4);
        cs.ver_len = (u32::from_le_bytes(u_b) as usize).min(pkgmgr::MAX_VERSION_LEN);
        ptr::copy_nonoverlapping(base.add(8), u_b.as_mut_ptr(), 4);
        cs.perm_count = (u32::from_le_bytes(u_b) as usize).min(pkgmgr::MANIFEST_MAX_PERMS);
        ptr::copy_nonoverlapping(base.add(16), q_b.as_mut_ptr(), 8);
        cs.quota_kib = u64::from_le_bytes(q_b) / 1024;
        cs.app_id.fill(0);
        cs.version.fill(0);
        ptr::copy_nonoverlapping(base.add(24), cs.app_id.as_mut_ptr(), cs.id_len);
        ptr::copy_nonoverlapping(base.add(56), cs.version.as_mut_ptr(), cs.ver_len);
        for i in 0..cs.perm_count {
            let e = base.add(pkgmgr::MANIFEST_HDR_SIZE + i * pkgmgr::MANIFEST_PERM_ENTRY_SIZE);
            let mut item = PermItem::empty();
            ptr::copy_nonoverlapping(e, u_b.as_mut_ptr(), 4);
            item.bit = u32::from_le_bytes(u_b);
            item.allowed = (initial_granted & item.bit) != 0;
            ptr::copy_nonoverlapping(e.add(4), u_b.as_mut_ptr(), 4);
            item.reason_len = (u32::from_le_bytes(u_b) as usize).min(pkgmgr::MANIFEST_REASON_MAX);
            ptr::copy_nonoverlapping(e.add(8), item.reason.as_mut_ptr(), item.reason_len);
            cs.perms[i] = item;
        }
    }
    cs.cursor = 0;
}

fn push_bytes(buf: &mut [u8], pos: &mut usize, s: &[u8]) {
    let n = s.len().min(buf.len().saturating_sub(*pos));
    buf[*pos..*pos + n].copy_from_slice(&s[..n]);
    *pos += n;
}

#[allow(clippy::too_many_arguments)]
fn render_panel(
    engine: &mut TextEngine<'_>,
    surf: &mut [u32],
    w: u32,
    h: u32,
    screen: Screen,
    lang_fa: bool,
    kbd_layout: u64,
    grid_cols: u16,
    grid_rows: u16,
    installed_count: u64,
    alloc_blks: u64,
    status_msg: &str,
    avail: &[AvailPkg],
    avail_cursor: usize,
    installed: &[InstalledApp],
    inst_cursor: usize,
    consent: &ConsentState,
    portal_pending: bool,
    src_name: &str,
    dst_name: &str,
    portal_bytes: u64,
    targets: &[PortalTarget; portal::MAX_CLIENTS],
    target_count: usize,
    selected_idx: usize,
    rename_mode: bool,
) {
    fill_rect(surf, w, h, 0, 0, w, h, 0x000F172A);
    fill_rect(surf, w, h, 0, 0, w, 34.min(h), 0x001D4ED8);
    let pad = 14u32;
    let uw = w.saturating_sub(pad * 2);

    let title = if lang_fa {
        "مدیریت سیستم‌عامل MyOS v0.6.0"
    } else {
        "MyOS Management Panel v0.6.0"
    };
    engine.draw_text(surf, w, h, pad, 5, uw, 17.0, 22.0, RgbColor::new(248, 250, 252), title, Some(lang_fa), true);

    let mut row_y = 44u32;
    let mut num_a = [0u8; 20];
    let mut num_b = [0u8; 20];

    match screen {
        Screen::Main => {
            let l1 = if lang_fa { "L: زبان فارسی | K: کیبورد " } else { "L: Lang EN | K: Kbd " };
            let mut lb = [0u8; 80];
            let mut lp = 0usize;
            push_bytes(&mut lb, &mut lp, l1.as_bytes());
            push_bytes(&mut lb, &mut lp, if kbd_layout == input::LAYOUT_FA { b"FA" } else { b"US" });
            let l1s = core::str::from_utf8(&lb[..lp]).unwrap_or("");
            engine.draw_text(surf, w, h, pad, row_y, uw, 14.0, 20.0, RgbColor::new(148, 163, 184), l1s, Some(lang_fa), true);
            row_y += 22;

            let mut gb = [0u8; 80];
            let mut gp = 0usize;
            push_bytes(&mut gb, &mut gp, b"Grid: ");
            push_bytes(&mut gb, &mut gp, fmt_u64(u64::from(grid_cols), &mut num_a).as_bytes());
            push_bytes(&mut gb, &mut gp, b"x");
            push_bytes(&mut gb, &mut gp, fmt_u64(u64::from(grid_rows), &mut num_b).as_bytes());
            push_bytes(&mut gb, &mut gp, b"  ([/] cols, -/= rows)");
            let gs = core::str::from_utf8(&gb[..gp]).unwrap_or("");
            engine.draw_text(surf, w, h, pad, row_y, uw, 14.0, 20.0, RgbColor::new(148, 163, 184), gs, Some(false), true);
            row_y += 26;

            let mut cb = [0u8; 64];
            let mut cp = 0usize;
            push_bytes(&mut cb, &mut cp, b"Apps: ");
            push_bytes(&mut cb, &mut cp, fmt_u64(installed_count, &mut num_a).as_bytes());
            push_bytes(&mut cb, &mut cp, b" / 64   (I: install, M: manage)");
            let cs = core::str::from_utf8(&cb[..cp]).unwrap_or("");
            engine.draw_text(surf, w, h, pad, row_y, uw, 14.0, 20.0, RgbColor::new(56, 189, 248), cs, Some(false), true);
            row_y += 26;

            if portal_pending {
                engine.draw_text(
                    surf, w, h, pad, row_y, uw, 14.0, 20.0, RgbColor::new(250, 204, 21),
                    "Portal Picker: pending transfer", Some(false), true,
                );
                row_y += 20;

                let mut sb = [0u8; 96];
                let mut sp = 0usize;
                push_bytes(&mut sb, &mut sp, b"Src: ");
                push_bytes(&mut sb, &mut sp, src_name.as_bytes());
                push_bytes(&mut sb, &mut sp, b" (");
                push_bytes(&mut sb, &mut sp, fmt_u64(portal_bytes, &mut num_a).as_bytes());
                push_bytes(&mut sb, &mut sp, b" B)");
                let sline = core::str::from_utf8(&sb[..sp]).unwrap_or("");
                engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(226, 232, 240), sline, Some(false), true);
                row_y += 18;

                let mut db = [0u8; 96];
                let mut dp = 0usize;
                push_bytes(&mut db, &mut dp, if rename_mode { b"Dest* (Enter): " } else { b"Dest (R edit): " });
                push_bytes(&mut db, &mut dp, dst_name.as_bytes());
                let dline = core::str::from_utf8(&db[..dp]).unwrap_or("");
                engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(147, 197, 253), dline, Some(false), true);
                row_y += 20;

                for (i, t) in targets.iter().take(target_count.min(4)).enumerate() {
                    let mut tb = [0u8; 64];
                    let mut tp = 0usize;
                    push_bytes(&mut tb, &mut tp, if i == selected_idx { b"[>] " } else { b"[ ] " });
                    push_bytes(&mut tb, &mut tp, t.as_str().as_bytes());
                    if t.is_source {
                        push_bytes(&mut tb, &mut tp, b" (src)");
                    }
                    let tline = core::str::from_utf8(&tb[..tp]).unwrap_or("");
                    let col = if i == selected_idx { RgbColor::new(74, 222, 128) } else { RgbColor::new(203, 213, 225) };
                    engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, col, tline, Some(false), true);
                    row_y += 18;
                }
                engine.draw_text(
                    surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(250, 204, 21),
                    "N:next  R:rename  P/A:send  X:deny", Some(false), true,
                );
                row_y += 22;
            } else {
                engine.draw_text(
                    surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(250, 204, 21),
                    "Portal: idle (no pending file)", Some(false), true,
                );
                row_y += 22;
            }

            let mut nb = [0u8; 48];
            let mut np = 0usize;
            push_bytes(&mut nb, &mut np, b"cowfs used blocks: ");
            push_bytes(&mut nb, &mut np, fmt_u64(alloc_blks, &mut num_a).as_bytes());
            let stats = core::str::from_utf8(&nb[..np]).unwrap_or("");
            engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(148, 163, 184), stats, Some(false), true);
        }
        Screen::Available => {
            engine.draw_text(surf, w, h, pad, row_y, uw, 15.0, 20.0, RgbColor::new(56, 189, 248), "Install from disk (pkgstore):", Some(false), true);
            row_y += 24;
            if avail.is_empty() {
                engine.draw_text(surf, w, h, pad, row_y, uw, 14.0, 20.0, RgbColor::new(203, 213, 225), "(no .pkg files found)", Some(false), true);
            } else {
                let start = avail_cursor.saturating_sub(LIST_WINDOW - 1);
                for (offset, p) in avail.iter().skip(start).take(LIST_WINDOW).enumerate() {
                    let i = start + offset;
                    let mut lb = [0u8; 72];
                    let mut lp = 0usize;
                    push_bytes(&mut lb, &mut lp, if i == avail_cursor { b"[>] " } else { b"[ ] " });
                    push_bytes(&mut lb, &mut lp, p.as_str().as_bytes());
                    push_bytes(&mut lb, &mut lp, b" (");
                    push_bytes(&mut lb, &mut lp, fmt_u64(p.size / 1024, &mut num_a).as_bytes());
                    push_bytes(&mut lb, &mut lp, b" KiB)");
                    let s = core::str::from_utf8(&lb[..lp]).unwrap_or("");
                    let col = if i == avail_cursor { RgbColor::new(74, 222, 128) } else { RgbColor::new(226, 232, 240) };
                    engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, col, s, Some(false), true);
                    row_y += 20;
                }
            }
            engine.draw_text(surf, w, h, pad, h.saturating_sub(54), uw, 13.0, 18.0, RgbColor::new(250, 204, 21), "J/N:down  K/W:up  Enter:inspect  B:back", Some(false), true);
        }
        Screen::Consent | Screen::EditPerms => {
            let hdr = if screen == Screen::Consent {
                "Install Consent (default DENY):"
            } else {
                "Edit Permissions (immediate):"
            };
            engine.draw_text(surf, w, h, pad, row_y, uw, 15.0, 20.0, RgbColor::new(250, 204, 21), hdr, Some(false), true);
            row_y += 22;

            let mut ib = [0u8; 80];
            let mut ip = 0usize;
            push_bytes(&mut ib, &mut ip, consent.id_str().as_bytes());
            push_bytes(&mut ib, &mut ip, b" v");
            push_bytes(&mut ib, &mut ip, consent.ver_str().as_bytes());
            push_bytes(&mut ib, &mut ip, b"  q=");
            push_bytes(&mut ib, &mut ip, fmt_u64(consent.quota_kib, &mut num_a).as_bytes());
            push_bytes(&mut ib, &mut ip, b"KiB");
            let is = core::str::from_utf8(&ib[..ip]).unwrap_or("");
            engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(56, 189, 248), is, Some(false), true);
            row_y += 22;

            if consent.perm_count == 0 {
                engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, RgbColor::new(203, 213, 225), "(No permissions requested)", Some(false), true);
            } else {
                for (i, p) in consent.perms.iter().take(consent.perm_count).enumerate() {
                    let mut pb = [0u8; 112];
                    let mut pp = 0usize;
                    push_bytes(&mut pb, &mut pp, if i == consent.cursor { b">" } else { b" " });
                    push_bytes(&mut pb, &mut pp, if p.allowed { b"[ALLOW] " } else { b"[DENY]  " });
                    push_bytes(&mut pb, &mut pp, perm_name(p.bit).as_bytes());
                    let pline = core::str::from_utf8(&pb[..pp]).unwrap_or("");
                    let col = if p.allowed { RgbColor::new(74, 222, 128) } else { RgbColor::new(248, 113, 113) };
                    engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 16.0, col, pline, Some(false), true);
                    row_y += 16;
                    engine.draw_text(surf, w, h, pad + 12, row_y, uw.saturating_sub(12), 12.0, 15.0, RgbColor::new(203, 213, 225), p.reason_str(), Some(false), true);
                    row_y += 18;
                }
            }
            let hint = if screen == Screen::Consent {
                "J/W:sel  Space:toggle  Enter/Y:install  B:cancel"
            } else {
                "J/W:sel  Space:toggle  Enter/S:apply  B:cancel"
            };
            engine.draw_text(surf, w, h, pad, h.saturating_sub(54), uw, 12.0, 16.0, RgbColor::new(250, 204, 21), hint, Some(false), true);
        }
        Screen::Installed => {
            engine.draw_text(surf, w, h, pad, row_y, uw, 15.0, 20.0, RgbColor::new(56, 189, 248), "Installed Apps (manage):", Some(false), true);
            row_y += 24;
            if installed.is_empty() {
                engine.draw_text(surf, w, h, pad, row_y, uw, 14.0, 20.0, RgbColor::new(203, 213, 225), "(none installed)", Some(false), true);
            } else {
                let start = inst_cursor.saturating_sub(LIST_WINDOW - 1);
                for (offset, a) in installed.iter().skip(start).take(LIST_WINDOW).enumerate() {
                    let i = start + offset;
                    let mut lb = [0u8; 80];
                    let mut lp = 0usize;
                    push_bytes(&mut lb, &mut lp, if i == inst_cursor { b"[>] " } else { b"[ ] " });
                    push_bytes(&mut lb, &mut lp, a.id_str().as_bytes());
                    push_bytes(&mut lb, &mut lp, b" p=");
                    push_bytes(&mut lb, &mut lp, fmt_u64(u64::from(a.granted_mask), &mut num_a).as_bytes());
                    let s = core::str::from_utf8(&lb[..lp]).unwrap_or("");
                    let col = if i == inst_cursor { RgbColor::new(74, 222, 128) } else { RgbColor::new(226, 232, 240) };
                    engine.draw_text(surf, w, h, pad, row_y, uw, 13.0, 18.0, col, s, Some(false), true);
                    row_y += 20;
                }
            }
            engine.draw_text(surf, w, h, pad, h.saturating_sub(54), uw, 12.0, 16.0, RgbColor::new(250, 204, 21), "J/W:sel  E/Enter:perms  U/D:uninstall  B:back", Some(false), true);
        }
    }

    if !status_msg.is_empty() {
        engine.draw_text(surf, w, h, pad, h.saturating_sub(30), uw, 13.0, 18.0, RgbColor::new(147, 197, 253), status_msg, Some(false), true);
    }
}

fn read_approver_src_name(approver_shm: *const u8, out: &mut [u8; portal::MAX_NAME_LEN]) -> usize {
    let mut len_bytes = [0u8; 4];
    unsafe {
        ptr::copy_nonoverlapping(approver_shm.add(portal::APPROVER_SRC_NAME_LEN_OFF), len_bytes.as_mut_ptr(), 4);
    }
    let len = (u32::from_le_bytes(len_bytes) as usize).min(portal::MAX_NAME_LEN);
    out.fill(0);
    if len > 0 {
        unsafe {
            ptr::copy_nonoverlapping(approver_shm.add(portal::APPROVER_SRC_NAME_OFF), out.as_mut_ptr(), len);
        }
    }
    len
}

fn refresh_portal_targets(
    approver_shm: *const u8,
    targets: &mut [PortalTarget; portal::MAX_CLIENTS],
) -> usize {
    let Ok(r) = ipc_call(SLOT_PORTAL_EP, portal::LABEL_LIST_CLIENTS, 0, 0, 0, CAP_NONE, CAP_NONE) else {
        return 0;
    };
    if r.label != portal::ERR_OK {
        return 0;
    }
    let count = (r.w0 as usize).min(portal::MAX_CLIENTS);
    for (i, t) in targets.iter_mut().take(count).enumerate() {
        let off = portal::APPROVER_CLIENTS_OFF + i * portal::CLIENT_ENTRY_SIZE;
        let mut badge_b = [0u8; 8];
        let mut len_b = [0u8; 4];
        let mut src_b = [0u8; 4];
        unsafe {
            let p = approver_shm.add(off);
            ptr::copy_nonoverlapping(p, badge_b.as_mut_ptr(), 8);
            ptr::copy_nonoverlapping(p.add(8), len_b.as_mut_ptr(), 4);
            ptr::copy_nonoverlapping(p.add(12), src_b.as_mut_ptr(), 4);
            let l = (u32::from_le_bytes(len_b) as usize).min(portal::MAX_CLIENT_LABEL_LEN);
            t.badge = u64::from_le_bytes(badge_b);
            t.label_len = l;
            t.is_source = u32::from_le_bytes(src_b) != 0;
            t.label.fill(0);
            ptr::copy_nonoverlapping(p.add(16), t.label.as_mut_ptr(), l);
        }
    }
    count
}

fn os_panel_main(_arg0: u64) -> i64 {
    assert_eq!(mem_create(HEAP_PAGES, SLOT_HEAP), 0);
    assert_eq!(mem_map(SLOT_SELF, SLOT_HEAP, HEAP_VA, rights::READ | rights::WRITE), 0);
    unsafe {
        HEAP.init(HEAP_VA as usize, (HEAP_PAGES * 4096) as usize);
    }

    assert_eq!(
        mem_map(SLOT_SELF, SLOT_OS_CTL_SHM, os_ctl::PANEL_SHM_VA, rights::READ | rights::WRITE),
        0,
        "panel os_ctl SHM map"
    );

    let meta_rep = ipc_call(
        SLOT_PKGMGR_EP,
        pkgmgr::LABEL_GET_META_SHM,
        0,
        0,
        0,
        CAP_NONE,
        SLOT_PKGMGR_META_SHM,
    )
    .expect("panel pkgmgr meta SHM");
    assert!(meta_rep.label == pkgmgr::OK && meta_rep.cap_transferred);
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_PKGMGR_META_SHM, pkgmgr::META_SHM_VA, rights::READ | rights::WRITE),
        0
    );

    let shm_rep = ipc_call(
        SLOT_PORTAL_EP,
        portal::LABEL_GET_APPROVER_SHM,
        0,
        0,
        0,
        CAP_NONE,
        SLOT_PORTAL_APPROVER_SHM,
    )
    .expect("panel portal approver SHM");
    assert!(shm_rep.label == portal::ERR_OK && shm_rep.cap_transferred);
    assert_eq!(
        mem_map(
            SLOT_SELF,
            SLOT_PORTAL_APPROVER_SHM,
            portal::APPROVER_SHM_VA,
            rights::READ | rights::WRITE
        ),
        0
    );
    let approver_shm = portal::APPROVER_SHM_VA as *mut u8;

    let mut engine = TextEngine::from_font_bytes(VAZIRMATN_TTF).expect("panel font init");
    let mut active_surf_slot = SLOT_SURF;
    let mut spare_surf_slot = SLOT_SURF_ALT;
    let first = ipc_call(
        SLOT_COMP_EP,
        compositor::LABEL_CLIENT_POLL,
        0,
        0,
        0,
        CAP_NONE,
        active_surf_slot,
    )
    .expect("panel initial poll");
    assert!(first.cap_transferred);
    assert_eq!(
        mem_map(
            SLOT_SELF,
            active_surf_slot,
            compositor::CLIENT_SURFACE_VA,
            rights::READ | rights::WRITE
        ),
        0
    );

    // Event-driven notification capability: zero polling, zero idle timers.
    // Include `rights::DERIVE` so servers can derive their own badged send-only child slot.
    assert_eq!(notify_create(SLOT_SELF_NOTIFY), 0);
    for (ep, label, bit) in [
        (SLOT_COMP_EP, compositor::LABEL_CLIENT_SET_NOTIFY, notif::EVENT),
        (SLOT_PORTAL_EP, portal::LABEL_SET_APPROVER_NOTIFY, notif::PORTAL),
        (SLOT_PKGMGR_EP, pkgmgr::LABEL_SET_PANEL_NOTIFY, notif::PKGMGR),
    ] {
        if cap_derive(
            SLOT_SELF_NOTIFY,
            rights::SEND | rights::GRANT | rights::DERIVE,
            bit,
            SLOT_SELF_NOTIFY_SEND,
        ) == 0
        {
            let _ = ipc_call(ep, label, 0, 0, 0, SLOT_SELF_NOTIFY_SEND, CAP_NONE);
            let _ = cap_drop(SLOT_SELF_NOTIFY_SEND);
        }
    }

    let mut w = first.w0 as u32;
    let mut h = first.w1 as u32;
    let mut lang_fa = true;
    let mut kbd_layout = input::LAYOUT_US;
    let mut grid_cols: u16 = 16;
    let mut grid_rows: u16 = 9;
    let mut screen = Screen::Main;
    let mut status_msg: &'static str = "";

    let mut avail: Vec<AvailPkg> = vec![];
    let mut avail_cursor = 0usize;
    let mut installed: Vec<InstalledApp> = vec![];
    let mut inst_cursor = 0usize;
    let mut consent = alloc::boxed::Box::new(ConsentState::empty());

    let surf_slice = |w: u32, h: u32| unsafe {
        core::slice::from_raw_parts_mut(compositor::CLIENT_SURFACE_VA as *mut u32, (w as usize) * (h as usize))
    };

    let mut last_count = 0u64;
    let mut last_blks = 0u64;
    let mut last_portal = false;
    let mut last_portal_bytes = 0u64;
    let mut last_from_badge = 0u64;
    let mut src_name = [0u8; portal::MAX_NAME_LEN];
    let mut src_name_len = 0usize;
    let mut dst_name = [0u8; portal::MAX_NAME_LEN];
    let mut dst_name_len = 0usize;
    let mut targets = [PortalTarget::empty(); portal::MAX_CLIENTS];
    let mut target_count = 0usize;
    let mut selected_idx = 0usize;
    let mut rename_mode = false;
    let mut pending_bits = notif::PKGMGR | notif::PORTAL;
    let mut first_render = true;

    loop {
        let mut redraw = first_render;

        if (pending_bits & notif::PKGMGR) != 0 {
            if let Ok(r) = ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_LIST_COUNT, 0, 0, 0, CAP_NONE, CAP_NONE) {
                if r.label == pkgmgr::OK && (r.w0 != last_count || r.w1 != last_blks) {
                    last_count = r.w0;
                    last_blks = r.w1;
                    redraw = true;
                }
            }
        }

        if (pending_bits & notif::PORTAL) != 0 {
            let (pend, from_badge, p_bytes) =
                match ipc_call(SLOT_PORTAL_EP, portal::LABEL_STATUS, 0, 0, 0, CAP_NONE, CAP_NONE) {
                    Ok(r) if r.label == portal::ERR_OK => {
                        let has_p = (r.w0 & 1) != 0;
                        let is_app = (r.w0 & 2) != 0;
                        (has_p && !is_app, r.w1, r.w2)
                    }
                    _ => (false, 0, 0),
                };
            if pend && (!last_portal || from_badge != last_from_badge || p_bytes != last_portal_bytes) {
                src_name_len = read_approver_src_name(approver_shm, &mut src_name);
                if !rename_mode {
                    dst_name = src_name;
                    dst_name_len = src_name_len;
                }
                target_count = refresh_portal_targets(approver_shm, &mut targets);
                selected_idx = targets
                    .iter()
                    .take(target_count)
                    .position(|t| !t.is_source)
                    .unwrap_or(0);
                redraw = true;
            } else if !pend && last_portal {
                rename_mode = false;
                target_count = 0;
                selected_idx = 0;
                redraw = true;
            }
            if pend != last_portal || from_badge != last_from_badge || p_bytes != last_portal_bytes {
                last_portal = pend;
                last_from_badge = from_badge;
                last_portal_bytes = p_bytes;
                redraw = true;
            }
        }

        if (pending_bits & notif::EVENT) != 0 {
            loop {
                let _ = cap_drop(spare_surf_slot);
                let Ok(ev) = ipc_call(
                    SLOT_COMP_EP,
                    compositor::LABEL_CLIENT_POLL,
                    0,
                    0,
                    0,
                    CAP_NONE,
                    spare_surf_slot,
                ) else {
                    break;
                };
                if ev.label == compositor::EV_NONE {
                    break;
                }
                match ev.label {
                    compositor::EV_RESIZE => {
                        if ev.cap_transferred {
                            let _ = mem_unmap(SLOT_SELF, compositor::CLIENT_SURFACE_VA);
                            if mem_map(
                                SLOT_SELF,
                                spare_surf_slot,
                                compositor::CLIENT_SURFACE_VA,
                                rights::READ | rights::WRITE,
                            ) == 0
                            {
                                let _ = cap_drop(active_surf_slot);
                                core::mem::swap(&mut active_surf_slot, &mut spare_surf_slot);
                                w = ev.w0 as u32;
                                h = ev.w1 as u32;
                                redraw = true;
                            } else {
                                let _ = cap_drop(spare_surf_slot);
                            }
                        } else {
                            w = ev.w0 as u32;
                            h = ev.w1 as u32;
                            redraw = true;
                        }
                    }
                    compositor::EV_KEY_DOWN => {
                        kbd_layout = ev.w2;
                        let ch = char::from_u32(ev.w1 as u32).unwrap_or('\0');
                        if rename_mode && last_portal && screen == Screen::Main {
                            if ch == '\n' {
                                rename_mode = false;
                                redraw = true;
                            } else if ch == '\x08' {
                                if dst_name_len > 0 {
                                    dst_name_len -= 1;
                                    while dst_name_len > 0 && (dst_name[dst_name_len] & 0xC0) == 0x80 {
                                        dst_name_len -= 1;
                                    }
                                    redraw = true;
                                }
                            } else if ch.is_ascii()
                                && ch >= ' '
                                && ch != '\x7f'
                                && ch != '/'
                                && ch != '\\'
                                && dst_name_len < portal::MAX_NAME_LEN
                            {
                                dst_name[dst_name_len] = ch as u8;
                                dst_name_len += 1;
                                redraw = true;
                            }
                        } else {
                            match screen {
                                Screen::Main => {
                                    if ch == 'l' || ch == 'L' || ch == 'م' {
                                        lang_fa = !lang_fa;
                                        status_msg = "Language updated";
                                        redraw = true;
                                    } else if ch == 'k' || ch == 'K' || ch == 'ن' {
                                        let next = if kbd_layout == input::LAYOUT_FA {
                                            input::LAYOUT_US
                                        } else {
                                            input::LAYOUT_FA
                                        };
                                        let (st, applied, _) = os_ctl_call(os_ctl::CMD_SET_KBD_LAYOUT, next, 0);
                                        if st == os_ctl::OK {
                                            kbd_layout = applied;
                                            status_msg = if next == input::LAYOUT_FA {
                                                "Keyboard: FA (ISIRI 9147)"
                                            } else {
                                                "Keyboard: US QWERTY"
                                            };
                                        }
                                        redraw = true;
                                    } else if ch == '[' || ch == 'ج' {
                                        grid_cols = grid_cols.saturating_sub(1).max(2);
                                        let _ = os_ctl_call(os_ctl::CMD_SET_GRID, u64::from(grid_cols), u64::from(grid_rows));
                                        status_msg = "Grid columns decreased";
                                        redraw = true;
                                    } else if ch == ']' || ch == 'چ' {
                                        grid_cols = (grid_cols + 1).min(32);
                                        let _ = os_ctl_call(os_ctl::CMD_SET_GRID, u64::from(grid_cols), u64::from(grid_rows));
                                        status_msg = "Grid columns increased";
                                        redraw = true;
                                    } else if ch == '-' {
                                        grid_rows = grid_rows.saturating_sub(1).max(2);
                                        let _ = os_ctl_call(os_ctl::CMD_SET_GRID, u64::from(grid_cols), u64::from(grid_rows));
                                        status_msg = "Grid rows decreased";
                                        redraw = true;
                                    } else if ch == '=' || ch == '+' {
                                        grid_rows = (grid_rows + 1).min(24);
                                        let _ = os_ctl_call(os_ctl::CMD_SET_GRID, u64::from(grid_cols), u64::from(grid_rows));
                                        status_msg = "Grid rows increased";
                                        redraw = true;
                                    } else if ch == 'i' || ch == 'I' || ch == 'ه' {
                                        load_available(&mut avail);
                                        avail_cursor = 0;
                                        screen = Screen::Available;
                                        status_msg = "";
                                        redraw = true;
                                    } else if ch == 'm' || ch == 'M' || ch == 'ئ' {
                                        load_installed(&mut installed);
                                        inst_cursor = 0;
                                        screen = Screen::Installed;
                                        status_msg = "";
                                        redraw = true;
                                    } else if (ch == 'n' || ch == 'N' || ch == 'د') && last_portal && target_count > 0 {
                                        selected_idx = (selected_idx + 1) % target_count;
                                        redraw = true;
                                    } else if (ch == 'r' || ch == 'R' || ch == 'ق') && last_portal {
                                        rename_mode = true;
                                        redraw = true;
                                    } else if (ch == 'x' || ch == 'X' || ch == 'ط') && last_portal {
                                        let _ = ipc_call(SLOT_PORTAL_EP, portal::LABEL_DENY, 0, 0, 0, CAP_NONE, CAP_NONE);
                                        last_portal = false;
                                        rename_mode = false;
                                        status_msg = "Portal transfer denied";
                                        redraw = true;
                                    } else if (ch == 'p' || ch == 'P' || ch == 'ح' || ch == 'a' || ch == 'A' || ch == 'ش')
                                        && last_portal
                                        && target_count > 0
                                    {
                                        let target_badge = targets[selected_idx].badge;
                                        unsafe {
                                            ptr::write_bytes(approver_shm.add(portal::APPROVER_DST_NAME_OFF), 0, portal::MAX_NAME_LEN);
                                            if dst_name_len > 0 {
                                                ptr::copy_nonoverlapping(
                                                    dst_name.as_ptr(),
                                                    approver_shm.add(portal::APPROVER_DST_NAME_OFF),
                                                    dst_name_len,
                                                );
                                            }
                                        }
                                        let rep = ipc_call(
                                            SLOT_PORTAL_EP,
                                            portal::LABEL_APPROVE,
                                            target_badge,
                                            dst_name_len as u64,
                                            0,
                                            CAP_NONE,
                                            CAP_NONE,
                                        );
                                        if matches!(rep, Ok(r) if r.label == portal::ERR_OK) {
                                            last_portal = false;
                                            rename_mode = false;
                                            status_msg = "Portal transfer approved";
                                        }
                                        redraw = true;
                                    }
                                }
                                Screen::Available => {
                                    if ch == 'b' || ch == 'B' || ch == 'ذ' {
                                        screen = Screen::Main;
                                        status_msg = "";
                                        redraw = true;
                                    } else if (ch == 'j' || ch == 'J' || ch == 'n' || ch == 'N') && !avail.is_empty() {
                                        avail_cursor = (avail_cursor + 1) % avail.len();
                                        redraw = true;
                                    } else if (ch == 'k' || ch == 'K' || ch == 'w' || ch == 'W') && !avail.is_empty() {
                                        avail_cursor = (avail_cursor + avail.len() - 1) % avail.len();
                                        redraw = true;
                                    } else if ch == '\n' && !avail.is_empty() {
                                        let pkg = avail[avail_cursor];
                                        let nlen = stage_meta_name(pkg.as_str());
                                        match ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_VERIFY_PKG, nlen, 0, 0, CAP_NONE, CAP_NONE) {
                                            Ok(r) if r.label == pkgmgr::OK => {
                                                *consent = ConsentState::empty();
                                                consent.filename = pkg.name;
                                                consent.filename_len = pkg.name_len;
                                                read_manifest_from_meta_shm(&mut consent, 0);
                                                screen = Screen::Consent;
                                                status_msg = "Review permissions";
                                            }
                                            _ => {
                                                status_msg = "Package rejected (invalid sig)";
                                            }
                                        }
                                        redraw = true;
                                    }
                                }
                                Screen::Consent => {
                                    if ch == 'b' || ch == 'B' || ch == 'x' || ch == 'X' {
                                        screen = Screen::Available;
                                        status_msg = "Install cancelled";
                                        redraw = true;
                                    } else if (ch == 'j' || ch == 'J' || ch == 'n' || ch == 'N') && consent.perm_count > 0 {
                                        consent.cursor = (consent.cursor + 1) % consent.perm_count;
                                        redraw = true;
                                    } else if (ch == 'w' || ch == 'W' || ch == 'k' || ch == 'K') && consent.perm_count > 0 {
                                        consent.cursor = (consent.cursor + consent.perm_count - 1) % consent.perm_count;
                                        redraw = true;
                                    } else if ch == ' ' && consent.perm_count > 0 {
                                        let c = consent.cursor;
                                        consent.perms[c].allowed = !consent.perms[c].allowed;
                                        redraw = true;
                                    } else if ch == '\n' || ch == 'y' || ch == 'Y' {
                                        let mask = consent.selected_mask();
                                        let nlen = stage_meta_name(consent.file_str());
                                        match ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_INSTALL_PKG, nlen, u64::from(mask), 0, CAP_NONE, CAP_NONE) {
                                            Ok(r) if r.label == pkgmgr::OK => {
                                                let app_slot = r.w0;
                                                let _ = os_ctl_call(os_ctl::CMD_APP_LAUNCH, app_slot, 0);
                                                status_msg = "Installed & launched";
                                                screen = Screen::Main;
                                            }
                                            Ok(r) if r.label == pkgmgr::ERR_TOO_LARGE => {
                                                status_msg = "Rejected: package too large";
                                            }
                                            Ok(r) if r.label == pkgmgr::ERR_REGISTRY_FULL => {
                                                status_msg = "Rejected: registry full (64)";
                                            }
                                            _ => {
                                                status_msg = "Install failed";
                                            }
                                        }
                                        redraw = true;
                                    }
                                }
                                Screen::Installed => {
                                    if ch == 'b' || ch == 'B' || ch == 'ذ' {
                                        screen = Screen::Main;
                                        status_msg = "";
                                        redraw = true;
                                    } else if (ch == 'j' || ch == 'J' || ch == 'n' || ch == 'N') && !installed.is_empty() {
                                        inst_cursor = (inst_cursor + 1) % installed.len();
                                        redraw = true;
                                    } else if (ch == 'k' || ch == 'K' || ch == 'w' || ch == 'W') && !installed.is_empty() {
                                        inst_cursor = (inst_cursor + installed.len() - 1) % installed.len();
                                        redraw = true;
                                    } else if (ch == 'u' || ch == 'U' || ch == 'd' || ch == 'D') && !installed.is_empty() {
                                        let app_slot = installed[inst_cursor].slot as u64;
                                        let (st, _, _) = os_ctl_call(os_ctl::CMD_APP_UNINSTALL, app_slot, 0);
                                        status_msg = if st == os_ctl::OK {
                                            "Uninstalled (zero residue)"
                                        } else {
                                            "Uninstall failed"
                                        };
                                        load_installed(&mut installed);
                                        inst_cursor = inst_cursor.min(installed.len().saturating_sub(1));
                                        redraw = true;
                                    } else if (ch == 'e' || ch == 'E' || ch == '\n') && !installed.is_empty() {
                                        let app = installed[inst_cursor];
                                        match ipc_call(SLOT_PKGMGR_EP, pkgmgr::LABEL_GET_MANIFEST, app.slot as u64, 0, 0, CAP_NONE, CAP_NONE) {
                                            Ok(r) if r.label == pkgmgr::OK => {
                                                *consent = ConsentState::empty();
                                                consent.app_slot = app.slot;
                                                read_manifest_from_meta_shm(&mut consent, r.w1 as u32);
                                                screen = Screen::EditPerms;
                                                status_msg = "Toggle perms, Enter to apply";
                                            }
                                            _ => {
                                                status_msg = "Failed reading app manifest";
                                            }
                                        }
                                        redraw = true;
                                    }
                                }
                                Screen::EditPerms => {
                                    if ch == 'b' || ch == 'B' || ch == 'x' || ch == 'X' {
                                        screen = Screen::Installed;
                                        status_msg = "No changes applied";
                                        redraw = true;
                                    } else if (ch == 'j' || ch == 'J' || ch == 'n' || ch == 'N') && consent.perm_count > 0 {
                                        consent.cursor = (consent.cursor + 1) % consent.perm_count;
                                        redraw = true;
                                    } else if (ch == 'w' || ch == 'W' || ch == 'k' || ch == 'K') && consent.perm_count > 0 {
                                        consent.cursor = (consent.cursor + consent.perm_count - 1) % consent.perm_count;
                                        redraw = true;
                                    } else if ch == ' ' && consent.perm_count > 0 {
                                        let c = consent.cursor;
                                        consent.perms[c].allowed = !consent.perms[c].allowed;
                                        redraw = true;
                                    } else if ch == '\n' || ch == 's' || ch == 'S' {
                                        let new_mask = consent.selected_mask();
                                        let (st, _, _) = os_ctl_call(
                                            os_ctl::CMD_APP_APPLY_PERMS,
                                            consent.app_slot as u64,
                                            u64::from(new_mask),
                                        );
                                        status_msg = if st == os_ctl::OK {
                                            "Permissions applied immediately"
                                        } else {
                                            "Failed updating permissions"
                                        };
                                        load_installed(&mut installed);
                                        screen = Screen::Installed;
                                        redraw = true;
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        if redraw {
            let src_str = core::str::from_utf8(&src_name[..src_name_len]).unwrap_or("");
            let dst_str = core::str::from_utf8(&dst_name[..dst_name_len]).unwrap_or("");
            render_panel(
                &mut engine,
                surf_slice(w, h),
                w,
                h,
                screen,
                lang_fa,
                kbd_layout,
                grid_cols,
                grid_rows,
                last_count,
                last_blks,
                status_msg,
                &avail,
                avail_cursor,
                &installed,
                inst_cursor,
                &consent,
                last_portal,
                src_str,
                dst_str,
                last_portal_bytes,
                &targets,
                target_count,
                selected_idx,
                rename_mode,
            );
            let _ = ipc_call(SLOT_COMP_EP, compositor::LABEL_CLIENT_COMMIT, 0, compositor::pack_u32_pair(w, h), 0, CAP_NONE, CAP_NONE);
            if first_render {
                uprintln!("[os-panel] Rendered OS Management panel {}x{} (lang=FA)", w, h);
                first_render = false;
            }
        }

        pending_bits = match notify_wait(SLOT_SELF_NOTIFY) {
            Ok(b) => b,
            Err(_) => return -1,
        };
    }
}

user_entry!(os_panel_main);
