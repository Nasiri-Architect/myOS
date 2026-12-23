// user/compositor/src/main.rs
#![no_std]
#![no_main]

//! Grid-based desktop compositor (P0-2 + P0-6 + P1-10 + P1-12 + P1-13):
//! - Supports `compositor::MAX_CLIENTS` (32) simultaneous clients with generation-tagged badges.
//! - Allocates each client's shared surface at its exact needed `(w * h * 4)` page size instead
//!   of full screen, reallocates cleanly on resize/fullscreen toggle, and zeroes+frees on removal.
//! - Works at resolutions above 1920x1080 without asserting.
//! - Uses `Alt+Tab` for focus cycling so plain `Tab` reaches the focused client.
//! - Enforces user-action gating for fullscreen/focus and event-driven notifications.

mod grid;

use core::ptr;

use grid::{GridLayout, PixelRect, union_rect};
use userlib::{
    CAP_NONE, cap_derive, cap_drop, cap_revoke, compositor, display, input, ipc_call, ipc_recv,
    ipc_reply, mem_create, mem_map, mem_unmap, notif, notify_signal, rights, uprintln, user_entry,
};

const MAX_CLIENTS: usize = compositor::MAX_CLIENTS;
const EV_QUEUE_CAP: usize = 16;
// Placed at 4 GiB with 64 MiB stride (fits up to 4K fullscreen per client) so 32 clients
// stay completely clear of user heap (0x7000_0000) and stack (0x7FFF_F000).
const CLIENT_MAP_BASE: u64 = 0x0000_0001_0000_0000;
const CLIENT_MAP_STRIDE: u64 = 0x0000_0000_0400_0000;
const CRASH_TIMEOUT_TICKS: u64 = 240;
const USER_ACTIVATION_WINDOW_TICKS: u64 = 120;

#[inline]
fn surface_pages_for(w: u32, h: u32) -> u64 {
    let bytes = (w as u64).saturating_mul(h as u64).saturating_mul(4);
    bytes.div_ceil(4096).max(1)
}

#[derive(Copy, Clone)]
struct QueuedEv {
    kind: u64,
    w0: u64,
    w1: u64,
    w2: u64,
}

impl QueuedEv {
    const fn none() -> Self {
        Self {
            kind: compositor::EV_NONE,
            w0: 0,
            w1: 0,
            w2: 0,
        }
    }
}

struct ClientSlot {
    active: bool,
    generation: u64,
    surface_sent: bool,
    surface_pages: u64,
    surface_w: u32,
    surface_h: u32,
    has_notify: bool,
    notify_slot: u32,
    col: u16,
    row: u16,
    span_w: u16,
    span_h: u16,
    fullscreen: bool,
    user_activation_pending: bool,
    user_activation_tick: u64,
    rect: PixelRect,
    surface_va: u64,
    surface_slot: u32,
    ep_parent_slot: u32,
    seen_poll: bool,
    last_poll_tick: u64,
    queue: [QueuedEv; EV_QUEUE_CAP],
    q_head: usize,
    q_tail: usize,
    q_len: usize,
}

impl ClientSlot {
    const fn empty(idx: usize) -> Self {
        Self {
            active: false,
            generation: 0,
            surface_sent: false,
            surface_pages: 0,
            surface_w: 0,
            surface_h: 0,
            has_notify: false,
            notify_slot: compositor::SLOT_CLIENT_NOTIFY_BASE + idx as u32,
            col: 0,
            row: 0,
            span_w: 1,
            span_h: 1,
            fullscreen: false,
            user_activation_pending: false,
            user_activation_tick: 0,
            rect: PixelRect { x: 0, y: 0, w: 0, h: 0 },
            surface_va: CLIENT_MAP_BASE + (idx as u64) * CLIENT_MAP_STRIDE,
            surface_slot: compositor::SLOT_SURFACE_BASE + idx as u32,
            ep_parent_slot: compositor::SLOT_CLIENT_EP_PARENT_BASE + idx as u32,
            seen_poll: false,
            last_poll_tick: 0,
            queue: [QueuedEv::none(); EV_QUEUE_CAP],
            q_head: 0,
            q_tail: 0,
            q_len: 0,
        }
    }

    fn push_ev(&mut self, ev: QueuedEv) {
        if self.q_len == EV_QUEUE_CAP {
            self.q_head = (self.q_head + 1) % EV_QUEUE_CAP;
            self.q_len -= 1;
        }
        self.queue[self.q_tail] = ev;
        self.q_tail = (self.q_tail + 1) % EV_QUEUE_CAP;
        self.q_len += 1;
        if self.has_notify {
            let _ = notify_signal(self.notify_slot, notif::EVENT);
        }
    }

    fn pop_ev(&mut self) -> QueuedEv {
        if self.q_len == 0 {
            return QueuedEv::none();
        }
        let ev = self.queue[self.q_head];
        self.q_head = (self.q_head + 1) % EV_QUEUE_CAP;
        self.q_len -= 1;
        ev
    }

    fn release_surface(&mut self) {
        if self.surface_pages > 0 {
            unsafe {
                ptr::write_bytes(
                    self.surface_va as *mut u8,
                    0,
                    (self.surface_pages * 4096) as usize,
                );
            }
            let _ = cap_revoke(self.surface_slot);
            let _ = mem_unmap(compositor::SLOT_SELF, self.surface_va);
            let _ = cap_drop(self.surface_slot);
            self.surface_pages = 0;
            self.surface_w = 0;
            self.surface_h = 0;
        }
    }

    fn resize_surface(&mut self, new_rect: PixelRect, is_focused: bool) -> bool {
        let new_pages = surface_pages_for(new_rect.w, new_rect.h);
        self.rect = new_rect;

        if new_pages == self.surface_pages && self.surface_pages > 0 {
            self.surface_w = new_rect.w;
            self.surface_h = new_rect.h;
            unsafe {
                ptr::write_bytes(
                    self.surface_va as *mut u8,
                    0,
                    (self.surface_pages * 4096) as usize,
                );
            }
            self.push_ev(QueuedEv {
                kind: compositor::EV_RESIZE,
                w0: u64::from(new_rect.w),
                w1: u64::from(new_rect.h),
                w2: u64::from(is_focused),
            });
            return true;
        }

        // Release old surface so shrinking immediately frees pages and growing never overflows.
        self.release_surface();

        if mem_create(new_pages, self.surface_slot) != 0 {
            return false;
        }
        if mem_map(
            compositor::SLOT_SELF,
            self.surface_slot,
            self.surface_va,
            rights::READ | rights::WRITE,
        ) != 0
        {
            let _ = cap_drop(self.surface_slot);
            return false;
        }
        unsafe {
            ptr::write_bytes(self.surface_va as *mut u8, 0, (new_pages * 4096) as usize);
        }
        self.surface_pages = new_pages;
        self.surface_w = new_rect.w;
        self.surface_h = new_rect.h;
        self.surface_sent = false;
        if self.has_notify {
            let _ = notify_signal(self.notify_slot, notif::EVENT);
        }
        true
    }

    fn destroy(&mut self) -> PixelRect {
        let old_rect = self.rect;
        if self.active {
            let _ = cap_revoke(self.ep_parent_slot);
            let _ = cap_drop(self.ep_parent_slot);
            if self.has_notify {
                let _ = cap_drop(self.notify_slot);
                self.has_notify = false;
            }
            self.release_surface();
        }
        self.active = false;
        self.generation = 0;
        self.surface_sent = false;
        self.has_notify = false;
        self.seen_poll = false;
        self.fullscreen = false;
        self.user_activation_pending = false;
        self.user_activation_tick = 0;
        self.q_head = 0;
        self.q_tail = 0;
        self.q_len = 0;
        old_rect
    }
}

#[inline]
fn enc(r: u8, g: u8, b: u8, is_bgr: bool) -> u32 {
    if is_bgr {
        (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
    } else {
        (u32::from(b) << 16) | (u32::from(g) << 8) | u32::from(r)
    }
}

fn fill_backbuf_rect(back: *mut u32, stride: usize, sw: u32, sh: u32, r: PixelRect, color: u32) {
    let x1 = (r.x + r.w).min(sw);
    let y1 = (r.y + r.h).min(sh);
    for py in r.y.min(sh)..y1 {
        let off = (py as usize) * stride;
        for px in r.x.min(sw)..x1 {
            unsafe { back.add(off + px as usize).write(color) };
        }
    }
}

fn draw_border(back: *mut u32, stride: usize, sw: u32, sh: u32, r: PixelRect, color: u32, t: u32) {
    if r.w < t * 2 || r.h < t * 2 {
        return;
    }
    fill_backbuf_rect(back, stride, sw, sh, PixelRect { x: r.x, y: r.y, w: r.w, h: t }, color);
    fill_backbuf_rect(back, stride, sw, sh, PixelRect { x: r.x, y: r.y + r.h - t, w: r.w, h: t }, color);
    fill_backbuf_rect(back, stride, sw, sh, PixelRect { x: r.x, y: r.y, w: t, h: r.h }, color);
    fill_backbuf_rect(back, stride, sw, sh, PixelRect { x: r.x + r.w - t, y: r.y, w: t, h: r.h }, color);
}

const CURSOR_W: usize = 10;
const CURSOR_H: usize = 14;
const CURSOR_MASK: [&[u8; 10]; 14] = [
    b"X.........",
    b"XX........",
    b"XOX.......",
    b"XOOX......",
    b"XOOOX.....",
    b"XOOOOX....",
    b"XOOOOOX...",
    b"XOOOOOOX..",
    b"XOOOOOOOX.",
    b"XOOOOXXXXX",
    b"XOOXOOX...",
    b"XOX.XOOX..",
    b"XX...XOOX.",
    b"X.....XX..",
];

fn draw_cursor(back: *mut u32, stride: usize, sw: u32, sh: u32, cx: u32, cy: u32, is_bgr: bool) {
    let white = enc(255, 255, 255, is_bgr);
    let dark = enc(15, 23, 42, is_bgr);
    for (ry, row) in CURSOR_MASK.iter().enumerate() {
        let py = cy + ry as u32;
        if py >= sh {
            break;
        }
        let off = (py as usize) * stride;
        for (rx, &ch) in row.iter().enumerate() {
            let px = cx + rx as u32;
            if px >= sw || ch == b'.' {
                continue;
            }
            let c = if ch == b'X' { dark } else { white };
            unsafe { back.add(off + px as usize).write(c) };
        }
    }
}

fn compositor_main(_arg0: u64) -> i64 {
    let info = ipc_call(compositor::SLOT_DISPLAY_EP, display::LABEL_INFO, 0, 0, 0, CAP_NONE, CAP_NONE)
        .expect("display INFO failed");
    let sw = info.w0 as u32;
    let sh = info.w1 as u32;
    let stride = (info.w2 & 0xFFFF_FFFF) as usize;
    let is_bgr = (info.w2 >> 32) == 1;

    assert_eq!(
        mem_map(
            compositor::SLOT_SELF,
            compositor::SLOT_BACKBUF,
            display::BACKBUF_VA,
            rights::READ | rights::WRITE
        ),
        0
    );
    let back = display::BACKBUF_VA as *mut u32;

    let mut grid = GridLayout::new(sw, sh, 16, 9);
    let mut clients = [const { ClientSlot::empty(0) }; MAX_CLIENTS];
    for (i, c) in clients.iter_mut().enumerate() {
        *c = ClientSlot::empty(i);
    }
    let mut next_generation: u64 = 1;
    let mut focus_idx: usize = 0;
    let mut cur_x: u32 = sw / 2;
    let mut cur_y: u32 = sh / 2;
    let mut prev_cur = PixelRect { x: cur_x, y: cur_y, w: CURSOR_W as u32, h: CURSOR_H as u32 };
    let mut dirty: Option<PixelRect> = Some(PixelRect { x: 0, y: 0, w: sw, h: sh });
    let mut tick_count: u64 = 0;
    let mut has_init_notify = false;

    uprintln!(
        "[compositor] Ready: screen={}x{} grid={}x{} cell={}x{} margin=({},{}) max_clients={} [exact-size surfaces + gen-badges + notify]",
        sw, sh, grid.cols, grid.rows, grid.cell_w, grid.cell_h, grid.margin_x, grid.margin_y, MAX_CLIENTS
    );

    let bg_color = enc(15, 23, 42, is_bgr);
    let grid_line = enc(30, 41, 59, is_bgr);
    let border_focused = enc(56, 189, 248, is_bgr);
    let border_unfocused = enc(71, 85, 105, is_bgr);

    let relayout = |grid: &GridLayout, clients: &mut [ClientSlot; MAX_CLIENTS], focus: usize, dirty: &mut Option<PixelRect>| {
        for (idx, c) in clients.iter_mut().enumerate() {
            if !c.active {
                continue;
            }
            let new_rect = grid.client_rect(c.col, c.row, c.span_w, c.span_h, c.fullscreen);
            let _ = c.resize_surface(new_rect, idx == focus);
        }
        *dirty = Some(PixelRect { x: 0, y: 0, w: grid.screen_w, h: grid.screen_h });
    };

    loop {
        let _ = cap_drop(compositor::SLOT_RECV_TMP);
        let Ok(msg) = ipc_recv(compositor::SLOT_EP, compositor::SLOT_RECV_TMP) else {
            return -1;
        };

        if msg.badge == 0 {
            match msg.label {
                compositor::LABEL_SET_NOTIFY => {
                    if msg.cap_transferred {
                        let _ = cap_drop(compositor::SLOT_INIT_NOTIFY);
                        let rc = cap_derive(
                            compositor::SLOT_RECV_TMP,
                            rights::SEND,
                            0,
                            compositor::SLOT_INIT_NOTIFY,
                        );
                        has_init_notify = rc == 0;
                        let _ = ipc_reply(if rc == 0 { compositor::ERR_OK } else { compositor::ERR_INVALID }, 0, 0, 0, CAP_NONE);
                    } else {
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    }
                }
                compositor::LABEL_REGISTER_CLIENT => {
                    let has_active_client = clients.iter().any(|c| c.active);
                    let Some(idx) = clients.iter().position(|c| !c.active) else {
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    };
                    let (col, row, span_w, span_h) = compositor::unpack_rect_u16(msg.w0);
                    let fullscreen = false;
                    let rect = grid.client_rect(col, row, span_w, span_h, fullscreen);
                    let surf_pages = surface_pages_for(rect.w, rect.h);
                    let generation = next_generation;
                    next_generation = next_generation.saturating_add(1).max(1);
                    let client_badge = compositor::make_client_badge(idx, generation);

                    let c = &mut clients[idx];
                    if mem_create(surf_pages, c.surface_slot) != 0 {
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    if mem_map(
                        compositor::SLOT_SELF,
                        c.surface_slot,
                        c.surface_va,
                        rights::READ | rights::WRITE,
                    ) != 0
                    {
                        let _ = cap_drop(c.surface_slot);
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    unsafe {
                        ptr::write_bytes(c.surface_va as *mut u8, 0, (surf_pages * 4096) as usize);
                    }

                    let _ = cap_drop(c.ep_parent_slot);
                    if cap_derive(
                        compositor::SLOT_CLIENT_EP,
                        rights::SEND | rights::DERIVE | rights::GRANT | rights::REVOKE,
                        client_badge,
                        c.ep_parent_slot,
                    ) != 0
                    {
                        let _ = mem_unmap(compositor::SLOT_SELF, c.surface_va);
                        let _ = cap_drop(c.surface_slot);
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    }
                    let _ = cap_drop(compositor::SLOT_DERIVE_TMP);
                    if cap_derive(
                        c.ep_parent_slot,
                        rights::SEND | rights::DERIVE | rights::GRANT,
                        client_badge,
                        compositor::SLOT_DERIVE_TMP,
                    ) != 0
                    {
                        let _ = cap_drop(c.ep_parent_slot);
                        let _ = mem_unmap(compositor::SLOT_SELF, c.surface_va);
                        let _ = cap_drop(c.surface_slot);
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                        continue;
                    }

                    c.active = true;
                    c.generation = generation;
                    c.surface_sent = false;
                    c.surface_pages = surf_pages;
                    c.surface_w = rect.w;
                    c.surface_h = rect.h;
                    c.has_notify = false;
                    c.seen_poll = false;
                    c.last_poll_tick = tick_count;
                    c.col = col;
                    c.row = row;
                    c.span_w = span_w;
                    c.span_h = span_h;
                    c.fullscreen = fullscreen;
                    c.user_activation_pending = false;
                    c.user_activation_tick = 0;
                    c.rect = rect;
                    c.q_head = 0;
                    c.q_tail = 0;
                    c.q_len = 0;
                    if !has_active_client {
                        focus_idx = idx;
                    }
                    dirty = Some(union_rect(dirty, c.rect));
                    let _ = ipc_reply(
                        compositor::ERR_OK,
                        client_badge,
                        u64::from(c.rect.w),
                        u64::from(c.rect.h),
                        compositor::SLOT_DERIVE_TMP,
                    );
                    let _ = cap_drop(compositor::SLOT_DERIVE_TMP);
                }
                compositor::LABEL_REMOVE_CLIENT => {
                    let (idx, generation) = compositor::unpack_client_badge(msg.w0);
                    if idx < MAX_CLIENTS
                        && clients[idx].active
                        && clients[idx].generation == generation
                        && generation != 0
                    {
                        let old_r = clients[idx].destroy();
                        if focus_idx == idx {
                            for j in 0..MAX_CLIENTS {
                                if clients[j].active {
                                    focus_idx = j;
                                    break;
                                }
                            }
                        }
                        dirty = Some(union_rect(dirty, old_r));
                        if has_init_notify {
                            let _ = notify_signal(compositor::SLOT_INIT_NOTIFY, notif::DIRTY);
                        }
                        uprintln!(
                            "[compositor] Removed & revoked client slot={} gen={generation}",
                            idx + 1
                        );
                    }
                    let _ = ipc_reply(compositor::ERR_OK, 0, 0, 0, CAP_NONE);
                }
                compositor::LABEL_SET_GRID => {
                    let cols = (msg.w0 as u16).max(1);
                    let rows = (msg.w1 as u16).max(1);
                    grid = GridLayout::new(sw, sh, cols, rows);
                    uprintln!(
                        "[compositor] Grid reconfigured -> {}x{} cell={}x{} margin=({},{})",
                        grid.cols, grid.rows, grid.cell_w, grid.cell_h, grid.margin_x, grid.margin_y
                    );
                    relayout(&grid, &mut clients, focus_idx, &mut dirty);
                    if has_init_notify {
                        let _ = notify_signal(compositor::SLOT_INIT_NOTIFY, notif::DIRTY);
                    }
                    let _ = ipc_reply(compositor::ERR_OK, 0, 0, 0, CAP_NONE);
                }
                compositor::LABEL_TICK => {
                    tick_count += 1;

                    for _ in 0..8 {
                        let Ok(ev) = ipc_call(compositor::SLOT_INPUT_EP, input::LABEL_POLL, 0, 0, 0, CAP_NONE, CAP_NONE) else {
                            break;
                        };
                        if ev.label == input::KIND_NONE {
                            break;
                        }
                        match ev.label {
                            input::KIND_MOUSE_MOVE => {
                                let dx = (ev.w0 & 0xFFFF_FFFF) as u32 as i32;
                                let dy = (ev.w0 >> 32) as u32 as i32;
                                cur_x = (cur_x as i32 + dx).clamp(0, sw as i32 - 1) as u32;
                                cur_y = (cur_y as i32 + dy).clamp(0, sh as i32 - 1) as u32;
                                let next_cur = PixelRect { x: cur_x, y: cur_y, w: CURSOR_W as u32, h: CURSOR_H as u32 };
                                dirty = Some(union_rect(Some(union_rect(dirty, prev_cur)), next_cur));
                            }
                            input::KIND_MOUSE_BTN if (ev.w0 & 1) != 0 => {
                                let mut hit: Option<(usize, PixelRect)> = None;
                                for i in (0..MAX_CLIENTS).rev() {
                                    let c = &clients[i];
                                    if c.active
                                        && cur_x >= c.rect.x
                                        && cur_x < c.rect.x + c.rect.w
                                        && cur_y >= c.rect.y
                                        && cur_y < c.rect.y + c.rect.h
                                    {
                                        hit = Some((i, c.rect));
                                        break;
                                    }
                                }
                                if let Some((i, rect)) = hit {
                                    if focus_idx != i {
                                        clients[focus_idx].user_activation_pending = false;
                                        clients[focus_idx].push_ev(QueuedEv { kind: compositor::EV_FOCUS, w0: 0, w1: 0, w2: 0 });
                                        focus_idx = i;
                                        clients[focus_idx].push_ev(QueuedEv { kind: compositor::EV_FOCUS, w0: 1, w1: 0, w2: 0 });
                                        dirty = Some(PixelRect { x: 0, y: 0, w: sw, h: sh });
                                    }
                                    clients[focus_idx].user_activation_pending = true;
                                    clients[focus_idx].user_activation_tick = tick_count;
                                    clients[focus_idx].push_ev(QueuedEv {
                                        kind: compositor::EV_MOUSE_BTN,
                                        w0: compositor::pack_u32_pair(cur_x - rect.x, cur_y - rect.y),
                                        w1: ev.w0,
                                        w2: 0,
                                    });
                                }
                            }
                            input::KIND_KEY_DOWN => {
                                let sc = (ev.w0 & 0xFFFF_FFFF) as u32;
                                let mods = (ev.w0 >> 32) as u32;
                                // Reserve only Alt+Tab for focus cycling so plain Tab reaches focused apps.
                                if sc == input::KEY_TAB && (mods & input::MOD_ALT) != 0 {
                                    for step in 1..=MAX_CLIENTS {
                                        let cand = (focus_idx + step) % MAX_CLIENTS;
                                        if clients[cand].active {
                                            clients[focus_idx].user_activation_pending = false;
                                            clients[focus_idx].push_ev(QueuedEv { kind: compositor::EV_FOCUS, w0: 0, w1: 0, w2: 0 });
                                            focus_idx = cand;
                                            clients[focus_idx].push_ev(QueuedEv { kind: compositor::EV_FOCUS, w0: 1, w1: 0, w2: 0 });
                                            dirty = Some(PixelRect { x: 0, y: 0, w: sw, h: sh });
                                            break;
                                        }
                                    }
                                } else if sc == input::KEY_G && (mods & input::MOD_CTRL) != 0 {
                                    let (nc, nr) = if grid.cols == 16 { (4, 3) } else { (16, 9) };
                                    grid = GridLayout::new(sw, sh, nc, nr);
                                    uprintln!("[compositor] Hotkey Ctrl+G -> grid {}x{}", grid.cols, grid.rows);
                                    relayout(&grid, &mut clients, focus_idx, &mut dirty);
                                } else if sc == input::KEY_F11 && clients[focus_idx].active {
                                    let next_fs = !clients[focus_idx].fullscreen;
                                    clients[focus_idx].fullscreen = next_fs;
                                    clients[focus_idx].user_activation_pending = false;
                                    let r = grid.client_rect(
                                        clients[focus_idx].col,
                                        clients[focus_idx].row,
                                        clients[focus_idx].span_w,
                                        clients[focus_idx].span_h,
                                        next_fs,
                                    );
                                    let _ = clients[focus_idx].resize_surface(r, true);
                                    dirty = Some(PixelRect { x: 0, y: 0, w: sw, h: sh });
                                } else if clients[focus_idx].active {
                                    clients[focus_idx].user_activation_pending = true;
                                    clients[focus_idx].user_activation_tick = tick_count;
                                    clients[focus_idx].push_ev(QueuedEv {
                                        kind: compositor::EV_KEY_DOWN,
                                        w0: ev.w0,
                                        w1: ev.w1,
                                        w2: ev.w2,
                                    });
                                }
                            }
                            _ => {}
                        }
                    }

                    // Only apply poll-inactivity timeout to legacy polling clients that did not
                    // register a notification capability.
                    for idx in 0..MAX_CLIENTS {
                        if clients[idx].active
                            && !clients[idx].has_notify
                            && clients[idx].seen_poll
                            && tick_count.saturating_sub(clients[idx].last_poll_tick) > CRASH_TIMEOUT_TICKS
                        {
                            let generation = clients[idx].generation;
                            let old_r = clients[idx].destroy();
                            uprintln!(
                                "[compositor] Client slot={} gen={generation} crashed; revoked & freed!",
                                idx + 1
                            );
                            dirty = Some(union_rect(dirty, old_r));
                        }
                    }

                    if let Some(dr) = dirty.take() {
                        fill_backbuf_rect(back, stride, sw, sh, dr, bg_color);
                        for col in 0..=grid.cols {
                            let gx = grid.margin_x + u32::from(col) * grid.cell_w;
                            if gx >= dr.x && gx < dr.x + dr.w && gx < sw {
                                fill_backbuf_rect(back, stride, sw, sh, PixelRect { x: gx, y: dr.y, w: 1, h: dr.h }, grid_line);
                            }
                        }
                        for row in 0..=grid.rows {
                            let gy = grid.margin_y + u32::from(row) * grid.cell_h;
                            if gy >= dr.y && gy < dr.y + dr.h && gy < sh {
                                fill_backbuf_rect(back, stride, sw, sh, PixelRect { x: dr.x, y: gy, w: dr.w, h: 1 }, grid_line);
                            }
                        }

                        for pass in 0..2 {
                            for (idx, c) in clients.iter().enumerate() {
                                if !c.active || c.surface_pages == 0 {
                                    continue;
                                }
                                if (pass == 0 && c.fullscreen) || (pass == 1 && !c.fullscreen) {
                                    continue;
                                }
                                let r = c.rect;
                                let copy_w = r.w.min(c.surface_w);
                                let copy_h = r.h.min(c.surface_h);
                                let src = c.surface_va as *const u32;
                                let ix0 = r.x.max(dr.x);
                                let iy0 = r.y.max(dr.y);
                                let ix1 = (r.x + copy_w).min(dr.x + dr.w).min(sw);
                                let iy1 = (r.y + copy_h).min(dr.y + dr.h).min(sh);
                                if ix0 < ix1 && iy0 < iy1 {
                                    for py in iy0..iy1 {
                                        let dst_row = (py as usize) * stride;
                                        let src_row = ((py - r.y) as usize) * (c.surface_w as usize);
                                        unsafe {
                                            core::ptr::copy_nonoverlapping(
                                                src.add(src_row + (ix0 - r.x) as usize),
                                                back.add(dst_row + ix0 as usize),
                                                (ix1 - ix0) as usize,
                                            );
                                        }
                                    }
                                }
                                let bc = if idx == focus_idx { border_focused } else { border_unfocused };
                                draw_border(back, stride, sw, sh, r, bc, 3);
                            }
                        }

                        draw_cursor(back, stride, sw, sh, cur_x, cur_y, is_bgr);
                        prev_cur = PixelRect { x: cur_x, y: cur_y, w: CURSOR_W as u32, h: CURSOR_H as u32 };

                        let _ = ipc_call(
                            compositor::SLOT_DISPLAY_EP,
                            display::LABEL_PRESENT_RECT,
                            compositor::pack_u32_pair(dr.x, dr.y),
                            compositor::pack_u32_pair(dr.w, dr.h),
                            0,
                            CAP_NONE,
                            CAP_NONE,
                        );
                    }
                    let _ = ipc_reply(compositor::ERR_OK, tick_count, 0, 0, CAP_NONE);
                }
                _ => {
                    let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                }
            }
        } else {
            let (idx, generation) = compositor::unpack_client_badge(msg.badge);
            if idx >= MAX_CLIENTS
                || generation == 0
                || !clients[idx].active
                || clients[idx].generation != generation
            {
                let _ = ipc_reply(
                    if msg.label == compositor::LABEL_CLIENT_POLL {
                        compositor::EV_NONE
                    } else {
                        u64::MAX
                    },
                    0,
                    0,
                    0,
                    CAP_NONE,
                );
                continue;
            }
            match msg.label {
                compositor::LABEL_CLIENT_SET_NOTIFY => {
                    if msg.cap_transferred {
                        let c = &mut clients[idx];
                        let _ = cap_drop(c.notify_slot);
                        let rc = cap_derive(
                            compositor::SLOT_RECV_TMP,
                            rights::SEND,
                            notif::EVENT,
                            c.notify_slot,
                        );
                        c.has_notify = rc == 0;
                        let _ = ipc_reply(if rc == 0 { compositor::ERR_OK } else { compositor::ERR_INVALID }, 0, 0, 0, CAP_NONE);
                    } else {
                        let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                    }
                }
                compositor::LABEL_CLIENT_POLL => {
                    let c = &mut clients[idx];
                    c.seen_poll = true;
                    c.last_poll_tick = tick_count;
                    if !c.surface_sent {
                        c.surface_sent = true;
                        let r = c.rect;
                        let _ = cap_drop(compositor::SLOT_SURF_XFER_TMP);
                        let send = if c.surface_pages > 0
                            && cap_derive(
                                c.surface_slot,
                                rights::READ | rights::WRITE | rights::MAP | rights::GRANT,
                                0,
                                compositor::SLOT_SURF_XFER_TMP,
                            ) == 0
                        {
                            compositor::SLOT_SURF_XFER_TMP
                        } else {
                            CAP_NONE
                        };
                        let _ = ipc_reply(
                            compositor::EV_RESIZE,
                            u64::from(r.w),
                            u64::from(r.h),
                            u64::from(idx == focus_idx),
                            send,
                        );
                        let _ = cap_drop(compositor::SLOT_SURF_XFER_TMP);
                    } else {
                        let ev = c.pop_ev();
                        let _ = ipc_reply(ev.kind, ev.w0, ev.w1, ev.w2, CAP_NONE);
                    }
                }
                compositor::LABEL_CLIENT_COMMIT => {
                    let c = &mut clients[idx];
                    c.seen_poll = true;
                    c.last_poll_tick = tick_count;
                    let (lx, ly) = compositor::unpack_u32_pair(msg.w0);
                    let (lw, lh) = compositor::unpack_u32_pair(msg.w1);
                    let global = PixelRect {
                        x: (c.rect.x + lx).min(sw),
                        y: (c.rect.y + ly).min(sh),
                        w: lw.min(c.rect.w),
                        h: lh.min(c.rect.h),
                    };
                    dirty = Some(union_rect(dirty, global));
                    if has_init_notify {
                        let _ = notify_signal(compositor::SLOT_INIT_NOTIFY, notif::DIRTY);
                    }
                    let _ = ipc_reply(compositor::ERR_OK, 0, 0, 0, CAP_NONE);
                }
                compositor::LABEL_CLIENT_SET_FULLSCREEN => {
                    if msg.w0 == 0 {
                        if clients[idx].fullscreen {
                            clients[idx].fullscreen = false;
                            let r = grid.client_rect(
                                clients[idx].col,
                                clients[idx].row,
                                clients[idx].span_w,
                                clients[idx].span_h,
                                false,
                            );
                            let _ = clients[idx].resize_surface(r, idx == focus_idx);
                            dirty = Some(PixelRect { x: 0, y: 0, w: sw, h: sh });
                        }
                        let _ = ipc_reply(compositor::ERR_OK, 0, 0, 0, CAP_NONE);
                    } else {
                        let is_focused = idx == focus_idx;
                        let fresh_activation = clients[idx].user_activation_pending
                            && tick_count.saturating_sub(clients[idx].user_activation_tick)
                                <= USER_ACTIVATION_WINDOW_TICKS;
                        if !is_focused || !fresh_activation {
                            uprintln!(
                                "[compositor] Denied unsolicited fullscreen request from slot={} (focused={is_focused}, user_act={fresh_activation})",
                                idx + 1
                            );
                            let _ = ipc_reply(compositor::ERR_FORBIDDEN, 0, 0, 0, CAP_NONE);
                        } else {
                            clients[idx].user_activation_pending = false;
                            clients[idx].fullscreen = true;
                            let r = grid.client_rect(
                                clients[idx].col,
                                clients[idx].row,
                                clients[idx].span_w,
                                clients[idx].span_h,
                                true,
                            );
                            let _ = clients[idx].resize_surface(r, true);
                            dirty = Some(PixelRect { x: 0, y: 0, w: sw, h: sh });
                            let _ = ipc_reply(compositor::ERR_OK, 0, 0, 0, CAP_NONE);
                        }
                    }
                }
                _ => {
                    let _ = ipc_reply(compositor::ERR_INVALID, 0, 0, 0, CAP_NONE);
                }
            }
        }
    }
}

user_entry!(compositor_main);
