// user/input/src/main.rs
#![no_std]
#![no_main]

//! Unified input service: modern `virtio-input` (1.x) when present, i8042 PS/2 fallback.
//! Converts scancodes to layout-aware US / Persian (ISIRI 9147) key events with `Ctrl+Space` toggle.

mod keymap;

use core::ptr;

use userlib::{
    CAP_NONE, dma_alloc, input, ioport_read_u8, ioport_write_u8, ipc_recv, ipc_reply, mem_map,
    rights, uprintln, user_entry,
};
use virtio::ModernTransport;
use virtio::input::{BTN_LEFT, EV_KEY, EV_REL, REL_X, REL_Y, VirtioInputEvent};
use virtio::queue::{QUEUE_SIZE, SplitVirtqueue, VRING_DESC_F_WRITE};

const PS2_DATA: u16 = 0x60;
const PS2_STATUS: u16 = 0x64;
const PS2_CMD: u16 = 0x64;

struct Ps2State {
    mouse_cycle: u8,
    mouse_pkt: [u8; 3],
}

impl Ps2State {
    const fn new() -> Self {
        Self {
            mouse_cycle: 0,
            mouse_pkt: [0; 3],
        }
    }

    fn wait_write(&self) {
        for _ in 0..10_000 {
            if let Ok(st) = ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_STATUS) {
                if (st & 0x02) == 0 {
                    return;
                }
            }
        }
    }

    fn wait_read(&self) -> Option<u8> {
        for _ in 0..10_000 {
            if let Ok(st) = ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_STATUS) {
                if (st & 0x01) != 0 {
                    return ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_DATA).ok();
                }
            }
        }
        None
    }

    fn init(&self) {
        for _ in 0..32 {
            let Ok(st) = ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_STATUS) else {
                return;
            };
            if (st & 0x01) == 0 {
                break;
            }
            let _ = ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_DATA);
        }
        self.wait_write();
        let _ = ioport_write_u8(input::SLOT_PS2_IOPORT, PS2_CMD, 0xA8);

        self.wait_write();
        let _ = ioport_write_u8(input::SLOT_PS2_IOPORT, PS2_CMD, 0x20);
        if let Some(mut cfg) = self.wait_read() {
            cfg |= 0x03;
            cfg &= !0x30;
            self.wait_write();
            let _ = ioport_write_u8(input::SLOT_PS2_IOPORT, PS2_CMD, 0x60);
            self.wait_write();
            let _ = ioport_write_u8(input::SLOT_PS2_IOPORT, PS2_DATA, cfg);
        }

        self.wait_write();
        let _ = ioport_write_u8(input::SLOT_PS2_IOPORT, PS2_CMD, 0xD4);
        self.wait_write();
        let _ = ioport_write_u8(input::SLOT_PS2_IOPORT, PS2_DATA, 0xF4);
        let _ = self.wait_read();
    }

    fn poll_raw(&mut self) -> Option<(bool, u8)> {
        let st = ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_STATUS).ok()?;
        if (st & 0x01) == 0 {
            return None;
        }
        let is_mouse = (st & 0x20) != 0;
        let data = ioport_read_u8(input::SLOT_PS2_IOPORT, PS2_DATA).ok()?;
        Some((is_mouse, data))
    }
}

struct VirtioInputState {
    transport: ModernTransport,
    vq: SplitVirtqueue,
    notify_addr: usize,
    ev_phys: u64,
}

impl VirtioInputState {
    fn repost(&mut self, desc_idx: u16) {
        let off = (desc_idx as usize) * core::mem::size_of::<VirtioInputEvent>();
        self.vq.set_desc(
            desc_idx,
            self.ev_phys + off as u64,
            core::mem::size_of::<VirtioInputEvent>() as u32,
            VRING_DESC_F_WRITE,
            0,
        );
        self.vq.submit(desc_idx);
        self.transport.notify_queue(self.notify_addr, 0);
    }

    fn poll_event(&mut self) -> Option<VirtioInputEvent> {
        let (id, _len) = self.vq.pop_used()?;
        let off = (id as usize) * core::mem::size_of::<VirtioInputEvent>();
        let ev = unsafe { ptr::read_volatile((input::DMA_EV_VA as usize + off) as *const VirtioInputEvent) };
        self.repost(id);
        Some(ev)
    }
}

fn input_main(has_virtio_input: u64) -> i64 {
    let mut ps2 = Ps2State::new();
    let mut vinput: Option<VirtioInputState> = None;

    if has_virtio_input != 0 {
        if let Ok(cfg) = ipc_recv(input::SLOT_EP, CAP_NONE) {
            let common_off = (cfg.w0 & 0xFFFF_FFFF) as usize;
            let notify_off = (cfg.w0 >> 32) as usize;
            let isr_off = (cfg.w1 & 0xFFFF_FFFF) as usize;
            let device_off = (cfg.w1 >> 32) as usize;
            let notify_mult = (cfg.w2 & 0xFFFF_FFFF) as u32;
            let _ = ipc_reply(0, 0, 0, 0, CAP_NONE);

            if mem_map(
                input::SLOT_SELF,
                input::SLOT_VIRTIO_MMIO,
                input::MMIO_VA,
                rights::READ | rights::WRITE,
            ) == 0
            {
                if let (Ok(vq_phys), Ok(ev_phys)) = (
                    dma_alloc(1, input::SLOT_DMA_VQ),
                    dma_alloc(1, input::SLOT_DMA_EV),
                ) {
                    let _ = mem_map(
                        input::SLOT_SELF,
                        input::SLOT_DMA_VQ,
                        input::DMA_VQ_VA,
                        rights::READ | rights::WRITE,
                    );
                    let _ = mem_map(
                        input::SLOT_SELF,
                        input::SLOT_DMA_EV,
                        input::DMA_EV_VA,
                        rights::READ | rights::WRITE,
                    );
                    let transport = ModernTransport {
                        common_va: (input::MMIO_VA as usize) + common_off,
                        notify_va: (input::MMIO_VA as usize) + notify_off,
                        isr_va: (input::MMIO_VA as usize) + isr_off,
                        device_va: (input::MMIO_VA as usize) + device_off,
                        notify_off_multiplier: notify_mult,
                    };
                    if transport.negotiate_features(0).is_ok() {
                        let vq = unsafe { SplitVirtqueue::init(input::DMA_VQ_VA as usize, vq_phys) };
                        if let Ok(notify_addr) = transport.setup_queue(
                            0,
                            QUEUE_SIZE as u16,
                            vq.desc_phys(),
                            vq.avail_phys(),
                            vq.used_phys(),
                            0,
                        ) {
                            let mut st = VirtioInputState {
                                transport,
                                vq,
                                notify_addr,
                                ev_phys,
                            };
                            for _ in 0..16 {
                                if let Some(d) = st.vq.alloc_desc() {
                                    st.repost(d);
                                }
                            }
                            st.transport.set_driver_ok();
                            uprintln!("[input] Modern virtio-input online");
                            vinput = Some(st);
                        }
                    }
                }
            }
        }
    }

    if vinput.is_none() {
        ps2.init();
        uprintln!("[input] PS/2 fallback online (US + Persian ISIRI 9147; Ctrl+Space toggles layout)");
    }

    let mut mods: u32 = 0;
    let mut layout: u64 = input::LAYOUT_US;

    loop {
        let Ok(msg) = ipc_recv(input::SLOT_EP, CAP_NONE) else {
            return -1;
        };
        match msg.label {
            input::LABEL_SET_LAYOUT => {
                layout = if msg.w0 == input::LAYOUT_FA {
                    input::LAYOUT_FA
                } else {
                    input::LAYOUT_US
                };
                uprintln!("[input] Layout switched -> {}", if layout == input::LAYOUT_FA { "FA (ISIRI 9147)" } else { "US" });
                let _ = ipc_reply(input::KIND_LAYOUT_CHANGED, layout, 0, 0, CAP_NONE);
            }
            input::LABEL_POLL => {
                if let Some(vi) = vinput.as_mut() {
                    if let Some(ev) = vi.poll_event() {
                        match ev.ev_type {
                            EV_REL => {
                                let (dx, dy) = if ev.code == REL_X {
                                    (ev.value as i32, 0i32)
                                } else if ev.code == REL_Y {
                                    (0i32, ev.value as i32)
                                } else {
                                    (0, 0)
                                };
                                let packed = ((dx as u32) as u64) | (((dy as u32) as u64) << 32);
                                let _ = ipc_reply(input::KIND_MOUSE_MOVE, packed, 0, layout, CAP_NONE);
                                continue;
                            }
                            EV_KEY if ev.code == BTN_LEFT => {
                                let _ = ipc_reply(input::KIND_MOUSE_BTN, ev.value as u64, 0, layout, CAP_NONE);
                                continue;
                            }
                            EV_KEY => {
                                let sc = ev.code as u8;
                                let pressed = ev.value != 0;
                                if sc == 42 || sc == 54 {
                                    if pressed { mods |= input::MOD_SHIFT; } else { mods &= !input::MOD_SHIFT; }
                                } else if sc == 29 || sc == 97 {
                                    if pressed { mods |= input::MOD_CTRL; } else { mods &= !input::MOD_CTRL; }
                                } else if sc == 56 || sc == 100 {
                                    if pressed { mods |= input::MOD_ALT; } else { mods &= !input::MOD_ALT; }
                                } else if pressed && sc == 57 && (mods & input::MOD_CTRL) != 0 {
                                    layout ^= 1;
                                    let _ = ipc_reply(input::KIND_LAYOUT_CHANGED, layout, 0, 0, CAP_NONE);
                                    continue;
                                } else {
                                    let ch = keymap::map_scancode(sc, mods, layout).unwrap_or('\0');
                                    let kind = if pressed { input::KIND_KEY_DOWN } else { input::KIND_KEY_UP };
                                    let w0 = u64::from(sc) | (u64::from(mods) << 32);
                                    let _ = ipc_reply(kind, w0, u64::from(ch as u32), layout, CAP_NONE);
                                    continue;
                                }
                            }
                            _ => {}
                        }
                    }
                    let _ = ipc_reply(input::KIND_NONE, 0, 0, layout, CAP_NONE);
                    continue;
                }

                if let Some((is_mouse, byte)) = ps2.poll_raw() {
                    if is_mouse {
                        if ps2.mouse_cycle == 0 && (byte & 0x08) == 0 {
                            let _ = ipc_reply(input::KIND_NONE, 0, 0, layout, CAP_NONE);
                            continue;
                        }
                        ps2.mouse_pkt[ps2.mouse_cycle as usize] = byte;
                        ps2.mouse_cycle += 1;
                        if ps2.mouse_cycle == 3 {
                            ps2.mouse_cycle = 0;
                            let dx = ps2.mouse_pkt[1] as i8 as i32;
                            let dy = -(ps2.mouse_pkt[2] as i8 as i32);
                            let buttons = u64::from(ps2.mouse_pkt[0] & 0x07);
                            let packed = ((dx as u32) as u64) | (((dy as u32) as u64) << 32);
                            if dx != 0 || dy != 0 {
                                let _ = ipc_reply(input::KIND_MOUSE_MOVE, packed, buttons, layout, CAP_NONE);
                            } else {
                                let _ = ipc_reply(input::KIND_MOUSE_BTN, buttons, 0, layout, CAP_NONE);
                            }
                            continue;
                        }
                    } else {
                        let release = (byte & 0x80) != 0;
                        let sc = byte & 0x7F;
                        match sc {
                            0x2A | 0x36 => {
                                if release { mods &= !input::MOD_SHIFT; } else { mods |= input::MOD_SHIFT; }
                            }
                            0x1D => {
                                if release { mods &= !input::MOD_CTRL; } else { mods |= input::MOD_CTRL; }
                            }
                            0x38 => {
                                if release { mods &= !input::MOD_ALT; } else { mods |= input::MOD_ALT; }
                            }
                            _ => {
                                if !release && sc == input::KEY_SPACE as u8 && (mods & input::MOD_CTRL) != 0 {
                                    layout ^= 1;
                                    uprintln!("[input] Layout switched -> {}", if layout == input::LAYOUT_FA { "FA" } else { "US" });
                                    let _ = ipc_reply(input::KIND_LAYOUT_CHANGED, layout, 0, 0, CAP_NONE);
                                    continue;
                                }
                                let ch = keymap::map_scancode(sc, mods, layout).unwrap_or('\0');
                                let kind = if release { input::KIND_KEY_UP } else { input::KIND_KEY_DOWN };
                                let w0 = u64::from(sc) | (u64::from(mods) << 32);
                                let _ = ipc_reply(kind, w0, u64::from(ch as u32), layout, CAP_NONE);
                                continue;
                            }
                        }
                    }
                }
                let _ = ipc_reply(input::KIND_NONE, 0, 0, layout, CAP_NONE);
            }
            _ => {
                let _ = ipc_reply(input::KIND_NONE, 0, 0, layout, CAP_NONE);
            }
        }
    }
}

user_entry!(input_main);
