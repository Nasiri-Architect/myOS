# Changelog

## MyOS v0.6.0 — 2026-12-23

- **Product Name:** MyOS
- **New Version:** 0.6.0
- **Previous Version:** 0.5.0
- **Release Date:** 2026-12-23
- **Release Category:** MINOR (security hardening, architectural cleanup, and requirement-compliance fixes across P0-1..P0-6 and P1-7..P1-15)

### New Features
- **P1-8 (`abi`, `cowfs-core`, `cowfs`, `pkgmgr`, `xtask`):** Dynamic 64-app registry (`pkgmgr::MAX_APPS = 64`), 256-volume `cowfs` v2 capacity, and read-only GPT Partition 3 (`MyOS Packages`, `MYOSPKGS`) served via `fs::BADGE_PKGSTORE`; removed all `.pkg` files from `initramfs.img`.
- **P1-9 (`abi`, `pkgmgr`, `os-panel`, `init`):** Interactive `os-panel` controls over private `os_ctl` mailbox: install consent screen listing every requested permission and reason with per-permission ALLOW/DENY toggles, live permission editing, grid resize, keyboard layout toggle, and zero-residue uninstall.
- **P1-10 (`kernel`, `abi`, `userlib`, `compositor`, `portal`, `pkgmgr`, `os-panel`, `wasm-host`, `init`):** Lightweight kernel notifications (`NOTIFY_CREATE`, `NOTIFY_SIGNAL`, `NOTIFY_WAIT`) and Weak-keyed timers (`TIMER_ARM`) replacing busy-polling loops (`100.0%` idle / `0.0%` busy in 1s desktop measurement).
- **P1-11 (`abi`, `cowfs-core`, `cowfs`, `fslib`, `init`):** Added chunked/offset filesystem operations (`LABEL_VOL_WRITE_AT`, `LABEL_VOL_READ_AT`, `LABEL_VOL_FILE_SIZE`, `WRITE_FLAG_TRUNCATE`), `cowfs-core::{file_size, read_file_at, write_file_at}`, and transparent multi-chunk `fslib::{read_file, write_file, read_file_at, write_file_at, file_size}` for files larger than the 64 KiB SHM window, unaligned offsets, sparse zero blocks, and truncation.
- **P1-12 (`abi`, `kernel`, `userlib`, `display`, `compositor`, `os-panel`, `wasm-host`, `init`, `xtask`):** Raised `compositor::MAX_CLIENTS` from `6` to `32`, allocated exact-size `(w * h * 4)` client surfaces freed/reallocated on removal and resize (with ping-pong slot swap in `os-panel`/`wasm-host`), added dynamic backbuffer allocation and viewport clamping for resolutions above `1920x1080` without asserting (verified at `2560x1440`), raised `sys_mem_create` limit to `16_384` pages, and added `--1440p` in `xtask`.

### Bug Fixes & Security Hardening
- **P0-1 (`cowfs`, `portal`, `fslib`, `pkgmgr`, `wasm-host`):** Replaced shared global `SHM_FS` and `SHM_PORTAL` buffers with private per-client/per-volume shared-memory objects bound strictly to each badged endpoint.
- **P0-2 (`kernel`, `abi`, `compositor`, `portal`, `cowfs`, `init`):** Added capability-controlled `PROC_KILL` syscall (`24`), generation-tagged `compositor`/`portal` badges, surface/buffer zeroing and revocation, reparenting in `cap::unregister_node`, leaf-locked `FRAME_QUOTAS` reclamation on `MemoryObject::drop`, and `portal::LABEL_UNREGISTER_CLIENT`.
- **P0-3 (`abi`, `portal`, `os-panel`, `init`):** Restricted portal approval/deny/status/list operations exclusively to a non-delegatable `portal::BADGE_APPROVER` capability held solely by `os-panel`; removed auto-approval and added destination app/filename picker.
- **P0-4 (`abi`, `kernel`, `pkgmgr`, `wasm-host`, `init`, `xtask`):** Removed self-signed key extraction from `wasm-host`; verified strictly against the read-only trusted Ed25519 key from `pkgmgr`; stored verified installed images in immutable per-app `code_vol_id` volumes on `cowfs`; rejected oversized `app.wasm` with `ERR_TOO_LARGE` without truncation.
- **P0-5 (`abi`, `cowfs-core`, `cowfs`, `pkgmgr`, `init`, `xtask`):** Stopped `cowfs` from auto-formatting on mount errors; formats automatically only on verifiably blank (all-zero) partitions or explicit `LABEL_FORMAT_EXPLICIT`; corrupt/non-blank/I/O mount errors enter read-only safe mode (`FS_ERR_READ_ONLY = 9`).
- **P0-6 (`abi`, `compositor`, `init`):** Blocked unsolicited fullscreen and focus stealing; IPC fullscreen entry requires focus and a fresh single-use user activation token set by trusted clicks or keystrokes.
- **P1-7 (`user/init`, `user/wasm-host`, `xtask`, `.github/workflows/ci-release.yml`):** Removed hard-coded demo script from production `init` (boots to empty desktop with `os-panel` only); moved demo scenario behind `demo-scenario` feature; added `denied_host_calls` summary logging and CI assertions ensuring `org.myos.rogue` has all 6 probes blocked (`denied_host_calls=6`) and never emits `SHOULD NOT APPEAR`.
- **P1-12 notification fix (`init`, `os-panel`, `wasm-host`):** Added `rights::DERIVE` when passing badged send-only notification capabilities so `compositor`/`portal`/`pkgmgr` succeed in deriving child slots, fixing false client crash timeouts (`crashed; revoked & freed!`).
- **P1-13 (`apps/text-editor`, `user/compositor`, `user/input`):** Saved `note.txt` immediately after Backspace (and treated `existing >= 0` in `app_init` so deleting the entire file stays empty on reboot), enlarged editor buffer from `256 B` to `4096 B`, added `\n` and `\t` (4 spaces) handling, mapped scancode `0x0F` to `'\t'`, reserved `Alt+Tab` for focus cycling so plain `Tab` reaches focused apps, and tracked `Alt` in `virtio-input`.
- **P1-14 (`text-engine`):** Replaced unmaintained `rustybuzz =0.20.1` (`RUSTSEC-2026-0206`) with `harfrust =0.16.2` (`default-features = false, features = ["libm"]`, `#![forbid(unsafe_code)]`, `wasm` shaper disabled) to safely shape untrusted font bytes; added unit tests for Persian/ZWNJ/English shaping and malformed font rejection.

### Improvements & Architectural Changes
- **P1-15 (`userlib`, `user/display`):** Moved raw x86_64 `syscall` and `_rdtsc` instructions from `userlib/src/lib.rs` into `userlib/src/arch/{mod,x86_64}.rs` and replaced `user/display/src/simd.rs` with `user/display/src/arch/{mod,x86_64}.rs` (with portable scalar fallback).

### Compatibility Changes
- `compositor::MAX_CLIENTS` increased from `6` to `32` and internal `compositor::SLOT_*` offsets rearranged cleanly within `MAX_CAP_SLOTS = 128`.
- Window focus cycling hotkey changed from plain `Tab` to `Alt+Tab` so focused apps receive plain `Tab`.
- `cowfs` IPC adds `LABEL_VOL_WRITE_AT`, `LABEL_VOL_READ_AT`, and `LABEL_VOL_FILE_SIZE` while preserving backward compatibility for `LABEL_VOL_WRITE` and `LABEL_VOL_READ`.
- Dependency update: replaced `rustybuzz =0.20.1` (and `unicode-bidi-mirroring`, `unicode-ccc`, `unicode-properties`, `unicode-script`) with `harfrust =0.16.2` (pulls `read-fonts =0.47.0`, `font-types =0.12.7`, `once_cell =1.21.4`, `spin =0.12.3`, `stable_deref_trait =1.2.1`, `yoke =0.8.4`, `zerofrom =0.1.8`, and build-time proc-macros `bytemuck_derive`, `synstructure`, `yoke-derive`, `zerofrom-derive`).

### Verification Status
- Host unit tests: `cargo test --workspace` — **`18/18` PASS** (`7` `cowfs-core`, `2` `myos-abi`, `1` `pkg-format`, `3` `text-engine`, `5` `xtask`).
- QEMU `1920x1080` (`--p0-tests --demo-scenario`): **PASS** (`p0-1`..`p0-4`, `p0-6`, `p1-8`..`p1-12`, `denied_host_calls=6`, zero false crashes, `PHASE 5 FIRST BOOT COMPLETE`).
- QEMU `2560x1440` (`--1440p`): **PASS** (`3600` backbuffer pages, `os-panel` `800x960`, `editor` `1440x960`, `PHASE 5 REBOOT PERSISTENCE: PASS`).
- Clean production release image (`format-disk`, `1280x800`): **PASS** (`0` apps installed, `os-panel` `400x528` only, zero `.pkg` in `initramfs.img`, zero `[test:` output).
- Automated CI (`.github/workflows/ci-release.yml`) also verifies `p0-5` corrupt/blank disk handling and publishes tagged releases (`v0.6.0`).

### Known Limitations
- Single-core (`-smp 1`) in QEMU PoC.
- `pkgmgr` and `wasm-host` retain the `app.wasm <= 65,472 B` single-module limit tested by P0-4.
- `fontdue =0.9.5` still depends on `ttf-parser =0.25.1` internally.

---

## MyOS v0.5.0 — 2026-12-23
- Verified signed `.pkg` format (`MYOSPKG1`), `ed25519-compact =2.6.1`, `app-sdk`, `wasm-host` (`wasmi =2.0.6`), `pkgmgr`, `portal`, `os-panel`, and reboot persistence.

## MyOS v0.4.0 — 2026-12-23
- Verified grid compositor, SSE2 display (`1920x1080` ~57–61.5 FPS, `1280x800` ~132 FPS, dirty-rect cursor `8.5–26 µs`), PS/2 + `virtio-input` US/Persian ISIRI 9147 + ZWNJ (`Shift+Space` / `Shift+B`), `text-engine`, and crash reclamation.

## MyOS v0.3.0 — 2026-12-21
- Verified pure-ECAM `pci-bus` + MSI-X, modern `virtio-blk`, `cowfs` per-app volumes (zero-trace delete, reboot persistence, 5x `SIGKILL` recovery), and 11/11 unit tests.

## MyOS v0.2.0 — 2026-12-21
- Verified microkernel core (`96 KiB` release kernel), GDT/TSS/IDT, 4-level W^X paging, xAPIC+IOAPIC preemption, `syscall`/`sysretq`, capabilities, IPC (`avg=39967 cycles/call`), `rogue`, and `crasher`.

## MyOS v0.1.0 — 2026-12-21
- Verified UEFI-only bootloader (`uefi v0.42.0`), higher-half 20 KiB W^X kernel, GOP RGB/BGR `Hello World`, GPT+FAT32 ESP builder, and Apache License 2.0.
