// user/wasm-host/src/main.rs
#![no_std]
#![no_main]

//! Per-app sandboxed WebAssembly host process (`wasmi =2.0.6`, `no_std` + `alloc`).
//! Requests its own private `cowfs` and `portal` SHM buffers over its badged endpoints.

extern crate alloc;

use alloc::string::String;
use core::ptr;

use myos_abi::{compositor, fs, perm, portal, wasm_host};
use pkg_format::verify_and_parse;
use text_engine::{RgbColor, TextEngine};
use userlib::{
    CAP_NONE, UserHeap, ipc_call, mem_create, mem_map, rdtsc, rights, uprintln, user_entry,
    yield_now,
};
use wasmi::{Caller, Config, Engine, Linker, Module, Store};

const ERR_OK: i32 = 0;
const ERR_UNSUPPORTED: i32 = -1;
const ERR_NOT_FOUND: i32 = -2;
const ERR_QUOTA: i32 = -3;
const ERR_INVALID: i32 = -4;
const FUEL_PER_CALL: u64 = 5_000_000;

#[global_allocator]
static HEAP: UserHeap = UserHeap::uninit();

struct HostState {
    granted: u32,
    has_vol: bool,
    has_portal: bool,
    surf_w: u32,
    surf_h: u32,
    text_engine: Option<TextEngine<'static>>,
    app_id: String,
}

fn read_wasm_bytes(
    caller: &mut Caller<'_, HostState>,
    ptr: i32,
    len: i32,
) -> Option<alloc::vec::Vec<u8>> {
    if ptr < 0 || len < 0 || len > 65_536 {
        return None;
    }
    let mem = caller.get_export("memory")?.into_memory()?;
    let mut out = alloc::vec![0u8; len as usize];
    mem.read(&caller, ptr as usize, &mut out).ok()?;
    Some(out)
}

fn write_wasm_bytes(caller: &mut Caller<'_, HostState>, ptr: i32, data: &[u8]) -> Result<(), ()> {
    if ptr < 0 {
        return Err(());
    }
    let mem = caller
        .get_export("memory")
        .and_then(|e| e.into_memory())
        .ok_or(())?;
    mem.write(caller, ptr as usize, data).map_err(|_| ())
}

fn fill_surf_rect(w: u32, h: u32, x: i32, y: i32, rw: i32, rh: i32, rgb: u32) {
    let x0 = x.max(0) as u32;
    let y0 = y.max(0) as u32;
    let x1 = x.saturating_add(rw).max(0).min(w as i32) as u32;
    let y1 = y.saturating_add(rh).max(0).min(h as i32) as u32;
    let bgr = rgb & 0x00FF_FFFF;
    let surf = compositor::CLIENT_SURFACE_VA as *mut u32;
    for py in y0..y1 {
        let off = (py as usize) * (w as usize);
        for px in x0..x1 {
            unsafe { surf.add(off + px as usize).write(bgr) };
        }
    }
}

fn register_host_api(linker: &mut Linker<HostState>) {
    linker
        .func_wrap("myos", "surface_width", |caller: Caller<'_, HostState>| -> i32 {
            caller.data().surf_w as i32
        })
        .unwrap();
    linker
        .func_wrap("myos", "surface_height", |caller: Caller<'_, HostState>| -> i32 {
            caller.data().surf_h as i32
        })
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "surface_fill_rect",
            |caller: Caller<'_, HostState>, x: i32, y: i32, rw: i32, rh: i32, rgb: i32| -> i32 {
                let d = caller.data();
                fill_surf_rect(d.surf_w, d.surf_h, x, y, rw, rh, rgb as u32);
                ERR_OK
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "surface_commit",
            |_caller: Caller<'_, HostState>, x: i32, y: i32, rw: i32, rh: i32| -> i32 {
                let _ = ipc_call(
                    wasm_host::SLOT_COMP_EP,
                    compositor::LABEL_CLIENT_COMMIT,
                    compositor::pack_u32_pair(x.max(0) as u32, y.max(0) as u32),
                    compositor::pack_u32_pair(rw.max(0) as u32, rh.max(0) as u32),
                    0,
                    CAP_NONE,
                    CAP_NONE,
                );
                ERR_OK
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "poll_event",
            |mut caller: Caller<'_, HostState>, out_ptr: i32| -> i32 {
                let allow_input = (caller.data().granted & perm::INPUT) != 0;
                let mut raw = [0i32; 4];
                if let Ok(ev) = ipc_call(
                    wasm_host::SLOT_COMP_EP,
                    compositor::LABEL_CLIENT_POLL,
                    0,
                    0,
                    0,
                    CAP_NONE,
                    CAP_NONE,
                ) {
                    let is_input =
                        ev.label == compositor::EV_KEY_DOWN || ev.label == compositor::EV_MOUSE_BTN;
                    if is_input && !allow_input {
                        raw[0] = compositor::EV_NONE as i32;
                    } else {
                        if ev.label == compositor::EV_RESIZE {
                            let d = caller.data_mut();
                            d.surf_w = ev.w0 as u32;
                            d.surf_h = ev.w1 as u32;
                        }
                        raw = [ev.label as i32, ev.w0 as i32, ev.w1 as i32, ev.w2 as i32];
                    }
                }
                let bytes: [u8; 16] = unsafe { core::mem::transmute(raw) };
                if write_wasm_bytes(&mut caller, out_ptr, &bytes).is_ok() {
                    ERR_OK
                } else {
                    ERR_INVALID
                }
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "text_draw",
            |mut caller: Caller<'_, HostState>,
             x: i32,
             y: i32,
             bw: i32,
             px: i32,
             rgb: i32,
             rtl: i32,
             ptr: i32,
             len: i32|
             -> i32 {
                if (caller.data().granted & perm::TEXT) == 0 {
                    return ERR_UNSUPPORTED;
                }
                let Some(text_bytes) = read_wasm_bytes(&mut caller, ptr, len) else {
                    return ERR_INVALID;
                };
                let Ok(text) = core::str::from_utf8(&text_bytes) else {
                    return ERR_INVALID;
                };
                let d = caller.data_mut();
                let Some(engine) = d.text_engine.as_mut() else {
                    return ERR_UNSUPPORTED;
                };
                let surf = unsafe {
                    core::slice::from_raw_parts_mut(
                        compositor::CLIENT_SURFACE_VA as *mut u32,
                        (d.surf_w as usize) * (d.surf_h as usize),
                    )
                };
                let color = RgbColor::new(
                    ((rgb >> 16) & 0xFF) as u8,
                    ((rgb >> 8) & 0xFF) as u8,
                    (rgb & 0xFF) as u8,
                );
                engine.draw_text(
                    surf,
                    d.surf_w,
                    d.surf_h,
                    x.max(0) as u32,
                    y.max(0) as u32,
                    bw.max(1) as u32,
                    px.max(8) as f32,
                    (px.max(8) as f32) * 1.35,
                    color,
                    text,
                    Some(rtl != 0),
                    true,
                );
                ERR_OK
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "fs_write",
            |mut caller: Caller<'_, HostState>, np: i32, nl: i32, dp: i32, dl: i32| -> i32 {
                if (caller.data().granted & perm::STORAGE) == 0 || !caller.data().has_vol {
                    return ERR_UNSUPPORTED;
                }
                let (Some(nb), Some(db)) = (
                    read_wasm_bytes(&mut caller, np, nl),
                    read_wasm_bytes(&mut caller, dp, dl),
                ) else {
                    return ERR_INVALID;
                };
                if nb.len() > fs::MAX_NAME_LEN || db.len() > fs::MAX_DATA_LEN {
                    return ERR_QUOTA;
                }
                unsafe {
                    let base = fs::FS_SHM_VA as *mut u8;
                    ptr::copy_nonoverlapping(nb.as_ptr(), base.add(fs::NAME_OFF), nb.len());
                    ptr::copy_nonoverlapping(db.as_ptr(), base.add(fs::DATA_OFF), db.len());
                }
                match ipc_call(
                    wasm_host::SLOT_VOL_EP,
                    fs::LABEL_VOL_WRITE,
                    nb.len() as u64,
                    db.len() as u64,
                    0,
                    CAP_NONE,
                    CAP_NONE,
                ) {
                    Ok(r) if r.label == fs::FS_OK => ERR_OK,
                    Ok(r) if r.label == fs::FS_ERR_QUOTA => ERR_QUOTA,
                    _ => ERR_INVALID,
                }
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "fs_read",
            |mut caller: Caller<'_, HostState>, np: i32, nl: i32, op: i32, max: i32| -> i32 {
                if (caller.data().granted & perm::STORAGE) == 0 || !caller.data().has_vol {
                    return ERR_UNSUPPORTED;
                }
                let Some(nb) = read_wasm_bytes(&mut caller, np, nl) else {
                    return ERR_INVALID;
                };
                if nb.len() > fs::MAX_NAME_LEN || max < 0 {
                    return ERR_INVALID;
                }
                let cap_len = (max as usize).min(fs::MAX_DATA_LEN);
                unsafe {
                    ptr::copy_nonoverlapping(
                        nb.as_ptr(),
                        (fs::FS_SHM_VA as *mut u8).add(fs::NAME_OFF),
                        nb.len(),
                    );
                }
                match ipc_call(
                    wasm_host::SLOT_VOL_EP,
                    fs::LABEL_VOL_READ,
                    nb.len() as u64,
                    cap_len as u64,
                    0,
                    CAP_NONE,
                    CAP_NONE,
                ) {
                    Ok(r) if r.label == fs::FS_OK => {
                        let got = (r.w0 as usize).min(cap_len);
                        let mut tmp = alloc::vec![0u8; got];
                        unsafe {
                            ptr::copy_nonoverlapping(
                                (fs::FS_SHM_VA as *const u8).add(fs::DATA_OFF),
                                tmp.as_mut_ptr(),
                                got,
                            );
                        }
                        if write_wasm_bytes(&mut caller, op, &tmp).is_ok() {
                            got as i32
                        } else {
                            ERR_INVALID
                        }
                    }
                    Ok(r) if r.label == fs::FS_ERR_NOT_FOUND => ERR_NOT_FOUND,
                    _ => ERR_INVALID,
                }
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "portal_export",
            |mut caller: Caller<'_, HostState>, np: i32, nl: i32, dp: i32, dl: i32| -> i32 {
                if (caller.data().granted & perm::PORTAL) == 0 || !caller.data().has_portal {
                    return ERR_UNSUPPORTED;
                }
                let (Some(nb), Some(db)) = (
                    read_wasm_bytes(&mut caller, np, nl),
                    read_wasm_bytes(&mut caller, dp, dl),
                ) else {
                    return ERR_INVALID;
                };
                if nb.len() > portal::MAX_NAME_LEN || db.len() > portal::MAX_DATA_LEN {
                    return ERR_INVALID;
                }
                unsafe {
                    let base = portal::SHM_VA as *mut u8;
                    ptr::copy_nonoverlapping(nb.as_ptr(), base.add(portal::NAME_OFF), nb.len());
                    ptr::copy_nonoverlapping(db.as_ptr(), base.add(portal::DATA_OFF), db.len());
                }
                match ipc_call(
                    wasm_host::SLOT_PORTAL_EP,
                    portal::LABEL_EXPORT,
                    nb.len() as u64,
                    db.len() as u64,
                    0,
                    CAP_NONE,
                    CAP_NONE,
                ) {
                    Ok(r) if r.label == 0 => ERR_OK,
                    _ => ERR_INVALID,
                }
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "portal_import",
            |mut caller: Caller<'_, HostState>, np: i32, nmax: i32, dp: i32, dmax: i32| -> i32 {
                if (caller.data().granted & perm::PORTAL) == 0 || !caller.data().has_portal {
                    return ERR_UNSUPPORTED;
                }
                match ipc_call(
                    wasm_host::SLOT_PORTAL_EP,
                    portal::LABEL_IMPORT,
                    dmax.max(0) as u64,
                    0,
                    0,
                    CAP_NONE,
                    CAP_NONE,
                ) {
                    Ok(r) if r.label == 0 => {
                        let nl = (r.w0 as usize).min(nmax.max(0) as usize);
                        let dl = (r.w1 as usize).min(dmax.max(0) as usize);
                        let mut nb = alloc::vec![0u8; nl];
                        let mut db = alloc::vec![0u8; dl];
                        unsafe {
                            let base = portal::SHM_VA as *const u8;
                            ptr::copy_nonoverlapping(base.add(portal::NAME_OFF), nb.as_mut_ptr(), nl);
                            ptr::copy_nonoverlapping(base.add(portal::DATA_OFF), db.as_mut_ptr(), dl);
                        }
                        if write_wasm_bytes(&mut caller, np, &nb).is_ok()
                            && write_wasm_bytes(&mut caller, dp, &db).is_ok()
                        {
                            dl as i32
                        } else {
                            ERR_INVALID
                        }
                    }
                    _ => ERR_NOT_FOUND,
                }
            },
        )
        .unwrap();
    linker
        .func_wrap("myos", "time_ticks", |caller: Caller<'_, HostState>| -> i64 {
            if (caller.data().granted & perm::TIME) == 0 {
                return ERR_UNSUPPORTED as i64;
            }
            rdtsc() as i64
        })
        .unwrap();
    linker
        .func_wrap(
            "myos",
            "log_write",
            |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> i32 {
                if (caller.data().granted & perm::LOG) == 0 {
                    return ERR_UNSUPPORTED;
                }
                let Some(bytes) = read_wasm_bytes(&mut caller, ptr, len) else {
                    return ERR_INVALID;
                };
                if let Ok(s) = core::str::from_utf8(&bytes) {
                    uprintln!("{}", s);
                }
                ERR_OK
            },
        )
        .unwrap();
}

fn bind_private_portal_shm() -> bool {
    let Ok(r) = ipc_call(
        wasm_host::SLOT_PORTAL_EP,
        portal::LABEL_GET_SHM,
        0,
        0,
        0,
        CAP_NONE,
        wasm_host::SLOT_PORTAL_SHM,
    ) else {
        return false;
    };
    if r.label != 0 || !r.cap_transferred {
        return false;
    }
    mem_map(
        wasm_host::SLOT_SELF,
        wasm_host::SLOT_PORTAL_SHM,
        portal::SHM_VA,
        rights::READ | rights::WRITE,
    ) == 0
}

fn bind_private_vol_shm() -> bool {
    let Ok(r) = ipc_call(
        wasm_host::SLOT_VOL_EP,
        fs::LABEL_VOL_GET_SHM,
        0,
        0,
        0,
        CAP_NONE,
        wasm_host::SLOT_FS_SHM,
    ) else {
        return false;
    };
    if r.label != fs::FS_OK || !r.cap_transferred {
        return false;
    }
    mem_map(
        wasm_host::SLOT_SELF,
        wasm_host::SLOT_FS_SHM,
        fs::FS_SHM_VA,
        rights::READ | rights::WRITE,
    ) == 0
}

fn wasm_host_main(arg0: u64) -> i64 {
    let t_start = rdtsc();
    let granted_mask = (arg0 & 0xFFFF_FFFF) as u32;
    let pkg_len = (arg0 >> 32) as usize;

    assert_eq!(mem_create(wasm_host::HEAP_PAGES, wasm_host::SLOT_HEAP), 0);
    assert_eq!(
        mem_map(
            wasm_host::SLOT_SELF,
            wasm_host::SLOT_HEAP,
            wasm_host::HEAP_VA,
            rights::READ | rights::WRITE
        ),
        0
    );
    unsafe {
        HEAP.init(
            wasm_host::HEAP_VA as usize,
            (wasm_host::HEAP_PAGES * 4096) as usize,
        );
    }

    assert_eq!(
        mem_map(wasm_host::SLOT_SELF, wasm_host::SLOT_PKG_MEM, wasm_host::PKG_VA, rights::READ),
        0
    );
    let pkg_bytes = unsafe { core::slice::from_raw_parts(wasm_host::PKG_VA as *const u8, pkg_len) };

    if pkg_bytes.len() < 48 {
        return -1;
    }
    let mut pk = [0u8; 32];
    pk.copy_from_slice(&pkg_bytes[16..48]);
    let verified = match verify_and_parse(pkg_bytes, &pk) {
        Ok(v) => v,
        Err(e) => {
            uprintln!("[wasm-host] ERROR parsing package: {e:?}");
            return -1;
        }
    };

    // Fetch private per-client SHM buffers directly over the badged endpoints (P0-1).
    let has_vol = (granted_mask & perm::STORAGE) != 0 && bind_private_vol_shm();
    let has_portal = (granted_mask & perm::PORTAL) != 0 && bind_private_portal_shm();

    let first = ipc_call(
        wasm_host::SLOT_COMP_EP,
        compositor::LABEL_CLIENT_POLL,
        0,
        0,
        0,
        CAP_NONE,
        wasm_host::SLOT_SURF,
    )
    .expect("wasm-host compositor poll");
    assert!(first.cap_transferred);
    assert_eq!(
        mem_map(
            wasm_host::SLOT_SELF,
            wasm_host::SLOT_SURF,
            compositor::CLIENT_SURFACE_VA,
            rights::READ | rights::WRITE
        ),
        0
    );

    let text_engine = if (granted_mask & perm::TEXT) != 0 && !verified.asset.is_empty() {
        let static_font: &'static [u8] =
            unsafe { core::slice::from_raw_parts(verified.asset.as_ptr(), verified.asset.len()) };
        TextEngine::from_font_bytes(static_font).ok()
    } else {
        None
    };

    let mut cfg = Config::default();
    cfg.consume_fuel(true);
    let engine = Engine::new(&cfg);
    let module = match Module::new(&engine, verified.wasm) {
        Ok(m) => m,
        Err(e) => {
            uprintln!("[wasm-host] Invalid WASM in '{}': {e}", verified.manifest.id);
            return -1;
        }
    };

    let mut linker = Linker::new(&engine);
    register_host_api(&mut linker);

    let state = HostState {
        granted: granted_mask,
        has_vol,
        has_portal,
        surf_w: first.w0 as u32,
        surf_h: first.w1 as u32,
        text_engine,
        app_id: verified.manifest.id.clone(),
    };
    let mut store = Store::new(&engine, state);
    let _ = store.set_fuel(FUEL_PER_CALL);

    let instance = match linker.instantiate_and_start(&mut store, &module) {
        Ok(i) => i,
        Err(e) => {
            uprintln!("[wasm-host] Instantiation trap in '{}': {e}", store.data().app_id);
            return -1;
        }
    };

    if let Ok(init_fn) = instance.get_typed_func::<(), ()>(&store, "app_init") {
        let _ = store.set_fuel(FUEL_PER_CALL);
        if let Err(e) = init_fn.call(&mut store, ()) {
            uprintln!("[wasm-host] app_init trap in '{}': {e}", store.data().app_id);
            return -1;
        }
    }

    let startup_cycles = rdtsc().saturating_sub(t_start);
    uprintln!(
        "[wasm-host] Started '{}' granted={:#x} wasm={} B asset={} B heap={} KiB startup_cycles={startup_cycles}",
        store.data().app_id,
        granted_mask,
        verified.wasm.len(),
        verified.asset.len(),
        wasm_host::HEAP_PAGES * 4
    );

    let event_fn = instance
        .get_typed_func::<(i32, i32, i32, i32), ()>(&store, "app_event")
        .ok();
    let frame_fn = instance.get_typed_func::<(), ()>(&store, "app_frame").ok();

    let mut frames = 0u64;
    let mut frame_cycles_sum = 0u64;
    loop {
        if let Ok(ev) = ipc_call(
            wasm_host::SLOT_COMP_EP,
            compositor::LABEL_CLIENT_POLL,
            0,
            0,
            0,
            CAP_NONE,
            CAP_NONE,
        ) {
            if ev.label != compositor::EV_NONE {
                let is_input =
                    ev.label == compositor::EV_KEY_DOWN || ev.label == compositor::EV_MOUSE_BTN;
                if !is_input || (store.data().granted & perm::INPUT) != 0 {
                    if ev.label == compositor::EV_RESIZE {
                        store.data_mut().surf_w = ev.w0 as u32;
                        store.data_mut().surf_h = ev.w1 as u32;
                    }
                    if let Some(ref f) = event_fn {
                        let _ = store.set_fuel(FUEL_PER_CALL);
                        if let Err(e) = f.call(
                            &mut store,
                            (ev.label as i32, ev.w0 as i32, ev.w1 as i32, ev.w2 as i32),
                        ) {
                            uprintln!("[wasm-host] app_event trap in '{}': {e}", store.data().app_id);
                            return -1;
                        }
                    }
                }
            }
        }
        if let Some(ref f) = frame_fn {
            let _ = store.set_fuel(FUEL_PER_CALL);
            let t0 = rdtsc();
            if let Err(e) = f.call(&mut store, ()) {
                uprintln!("[wasm-host] app_frame trap in '{}': {e}", store.data().app_id);
                return -1;
            }
            frame_cycles_sum = frame_cycles_sum.saturating_add(rdtsc().saturating_sub(t0));
            frames += 1;
            if frames == 1 || frames == 1000 || frames.is_multiple_of(50_000) {
                uprintln!(
                    "[wasm-host] '{}' frames={frames} avg_frame_cycles={}",
                    store.data().app_id,
                    frame_cycles_sum / frames
                );
            }
        }
        yield_now();
    }
}

user_entry!(wasm_host_main);
