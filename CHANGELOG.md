# Changelog

## MyOS v0.4.0 — 2026-12-23

- **Product Name:** MyOS
- **New Version:** 0.4.0
- **Previous Version:** 0.3.0
- **Release Date:** 2026-12-23
- **Release Category:** MINOR (user-space compositor, configurable grid, input, and Persian/English text stack)

### New Features
- Enabled FPU/SSE2 in the kernel with per-thread 512-byte `FXSAVE64`/`FXRSTOR64` context switching, added `MAP_WRITE_THROUGH` for linear framebuffer mappings, and added capability-checked `IOPORT_READ (22)` / `IOPORT_WRITE (23)` syscalls for PS/2 fallback.
- Extended `virtio` crate with `virtio/src/input.rs` and updated `pci-bus` to enumerate modern `virtio-input` (`0x1AF4:0x1052`) alongside `virtio-blk`.
- Added user-space `display` service with double buffering, dirty-rectangle blitting, inline-assembly 128-bit SSE2 SIMD (AVX2 runtime-gated behind `OSXSAVE`/`XGETBV`), and serial frame profiling.
- Added user-space `input` service supporting modern `virtio-input` and i8042 PS/2 fallback with US QWERTY and Persian (ISIRI 9147) layouts, `Ctrl+Space` switching, and ZWNJ (`U+200C`) via `Shift+Space` or `Shift+B`.
- Added grid-based `compositor` (default `16x9`, live toggle to `4x3` via `Ctrl+G` or IPC), equal leftover margins, isolated `W x H` client SHM surfaces, focus borders, full-screen z-order (`F11`), capability-isolated input routing, and crash slot reclamation.
- Added `text-engine` (`no_std` + `alloc`): `unicode-bidi =0.3.18` (UAX #9), `rustybuzz =0.20.1` (isolated shaping seam for future `harfrust` swap), and `fontdue =0.9.5` (`features = ["hashbrown"]`, bounded 512-entry glyph cache).
- Added native demo clients: `demo-color` (`2x3` teal, `4x4` emerald), `demo-text` (`8x6` Vazirmatn OFL-1.1 bilingual Persian/English + live typing box), and `demo-crash` (intentional `#PF` proving compositor survival).
- Added zero-ELF-footprint `UserHeap` (coalescing free-list allocator backed by `mem_create`/`mem_map`) in `userlib`.
- Updated `xtask` (`-m 512M`, `-Z build-std=core,alloc,compiler_builtins` for user services, `--1080p` and `--virtio-input` flags) and `.github/workflows/ci-release.yml`.
- Added `docs/display-protocol.md`.

### Bug Fixes
- Replaced `#[target_feature(enable = "avx2")]` and `_mm_*` intrinsics in `user/display/src/simd.rs` with inline-assembly 128-bit SSE2 `movdqu` (saving/restoring `xmm0`) to avoid `x86_softfloat_sse` errors on `x86_64-unknown-none`.
- Fixed borrow conflict (`E0502`) in `user/compositor/src/main.rs` mouse-click hit testing by copying `c.rect` before mutating `clients[focus_idx]`.
- Fixed `private_interfaces` warning on `PositionedGlyph` in `text-engine/src/lib.rs` and unused `mut` warning in `user/input/src/main.rs`.
- Enabled `features = ["hashbrown"]` on `fontdue =0.9.5` in `text-engine/Cargo.toml` so `fontdue` activates `#![no_std]` (`E0463` fix).
- Replaced bump-only `StaticArena` (which ran out of heap during `fontdue`/`rustybuzz` parsing and inflated `demo-text` ELF to 5.08 MiB) with dynamic `UserHeap`, shrinking `demo-text` to `889,192` bytes (5.7x smaller) and `initramfs.img` to `1,028,368` bytes.
- Added `#[repr(C, align(16))]` to `FreeNode` in both `kernel/src/mm/heap.rs` and `userlib/src/lib.rs` so heap splits never leave 8-byte slivers that reject 16-byte-aligned allocations (`Box<FxState>` panic fix).
- Raised `sys_proc_spawn` `quota_pages` cap from `4096` to `16,384` (64 MiB) so `1920x1080` compositor can allocate four `2025`-page client surfaces (`-8` `QuotaExceeded` fix).

### Improvements
- Increased kernel heap to 8 MiB, `USER_STACK_PAGES` to 16 (64 KiB), `MAX_CAP_SLOTS` to 96, `sys_mem_create`/`sys_mmio_create` cap to 4096 pages, and `init` frame quota to 16,384 pages.
- Updated `boot/src/main.rs` version log string to `v0.4.0`.

### Dependency Notes
- Added strictly under `text-engine` (`default-features = false`):
  - `unicode-bidi = "=0.3.18"` (`hardcoded-data`, `MIT OR Apache-2.0`)
  - `rustybuzz = "=0.20.1"` (`MIT`; note `RUSTSEC-2026-0206` unmaintained notice)
  - `fontdue = "=0.9.5"` (`hashbrown`, `MIT OR Apache-2.0 OR Zlib`)
- Locked transitive crates: `allocator-api2 v0.2.22`, `bytemuck v1.25.2`, `core_maths v0.1.1`, `equivalent v1.0.3`, `foldhash v0.1.5`, `hashbrown v0.15.5`, `libm v0.2.16`, `smallvec v1.16.7`, `ttf-parser v0.25.1`, `unicode-bidi-mirroring v0.4.0`, `unicode-ccc v0.4.0`, `unicode-properties v0.1.5`, `unicode-script v0.5.9`.

### Verification Status
- Passed: `cargo test --workspace` (`11/11`: 4 `cowfs-core`, 2 `myos-abi`, 1 `text-engine`, 4 `xtask`).
- Passed: `cargo xtask run --release` (`1280x800`):
  - `demo-text` rendered `640x528` (`cached_glyphs=140`), live `Ctrl+G` (`16x9 <-> 4x3`), `F11` fullscreen (`1280x800`), `Ctrl+Space` (`US <-> FA`), mouse tracking, `demo-crash` `#PF` reclamation, 1,200+ frames, full-screen SSE2 blit `~132 FPS` (`25.9M` cycles @ `3.415 GHz`).
- Passed: `cargo xtask run --release --1080p` (`1920x1080`, `cell=120x120 margin=(0,0)`):
  - `demo-text` rendered `960x720` (`cached_glyphs=140`), live grid switch `16x9 <-> 4x3`, `Ctrl+Space` (`FA`), `demo-crash` reclamation, 1,080+ frames.
  - Full-screen `1920x1080` SSE2 blit: `55.2M–59.7M` cycles (`16.3–17.6 ms`, ~57–61.5 FPS @ `3.396 GHz`); dirty-rect mouse updates: `29k–89k` cycles (`8.5–26 µs`).
- Pending: GitHub Actions CI/Release run on tag `v0.4.0` and user visual sign-off on Persian glyph shaping / ZWNJ appearance.

### Known Limitations
- AVX2 blitting stays runtime-gated off until kernel migrates from `FXSAVE` to `XSAVE`.
- Linear VRAM uses `WRITE_THROUGH` (PAT Write-Combining deferred).
- `demo-text` currently commits its full surface on each keystroke rather than only the input-box dirty rect.
- `myos-kernel` emits 8 harmless `dead_code` warnings for forward-declared diagnostic/HAL helpers.

---

## MyOS v0.3.0 — 2026-12-21
- Verified pure-ECAM `pci-bus` + MSI-X, modern `virtio-blk`, `cowfs` per-app volume filesystem (zero-trace delete, reboot persistence, 5x `SIGKILL` recovery), and 11/11 unit tests.

## MyOS v0.2.0 — 2026-12-21
- Verified microkernel core (`96 KiB` release kernel), GDT/TSS/IDT, 4-level W^X paging, xAPIC+IOAPIC preemption, `syscall`/`sysretq`, capabilities, IPC (`avg=39967 cycles/call`), `rogue`, and `crasher`.

## MyOS v0.1.0 — 2026-12-21
- Verified UEFI-only bootloader (`uefi v0.42.0`), higher-half 20 KiB W^X kernel, GOP RGB/BGR `Hello World`, GPT+FAT32 ESP builder, and Apache License 2.0.
