// virtio/src/input.rs
//! Modern virtio-input 1.x event descriptor (8-byte Linux evdev-compatible wire format).

pub const EV_KEY: u16 = 0x01;
pub const EV_REL: u16 = 0x02;
pub const REL_X: u16 = 0x00;
pub const REL_Y: u16 = 0x01;
pub const BTN_LEFT: u16 = 0x110;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct VirtioInputEvent {
    pub ev_type: u16,
    pub code: u16,
    pub value: u32,
}
