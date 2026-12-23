# Changelog

## MyOS v0.5.0 — 2026-12-23

- **Product Name:** MyOS
- **New Version:** 0.5.0
- **Previous Version:** 0.4.0
- **Release Date:** 2026-12-23
- **Release Category:** MINOR (WASM app sandbox, signed `.pkg` format, immutable package manager, portal, and OS Management panel)

### New Features
- Added `pkg-format` (`no_std` + `alloc`): canonical binary `.pkg` archive (`MYOSPKG1`), manifest schema, and Ed25519 signing/verification via `ed25519-compact =2.6.1` (zero transitive deps) using user-owned local keys.
- Added `app-sdk` (`wasm32-unknown-unknown`, `no_std`) wrapping surface, events, text rendering, volume storage, file-picker portal, time, and logging APIs with indistinguishable `ERR_UNSUPPORTED (-1)` denial.
- Added standalone `apps/` WASM workspace with `music-mock` (`2x3`), `text-editor` (`6x6`/fullscreen, Persian/English + `portal`), and `rogue-app` (zero permissions, 6 unauthorized probes).
- Added per-app sandboxed `user/wasm-host` process powered by `wasmi =2.0.6` (`validate`, `prefer-btree-collections`, `portable-dispatch`, fuel metering, 10 MiB `UserHeap`, startup/frame `rdtsc` profiling).
- Added user-mediated `user/portal`, immutable `user/pkgmgr` (persistent registry in `cowfs` volume 1, zero-residue uninstall), and lightweight `user/os-panel` (`FA`/`EN` management UI).
- Updated `user/compositor` (`LABEL_REMOVE_CLIENT`, `MAX_CLIENTS = 6`), `kernel/src/main.rs`, `user/init/src/main.rs`, `xtask` (local Ed25519 keygen, `wasm32` build, `.pkg` signing, 768 MiB RAM), and `.github/workflows/ci-release.yml`.
- Added `docs/app-abi-and-threat-model.md`.

### Bug Fixes
- Fixed `xtask` OOM kill (`Killed`) caused by `fs::read("/dev/urandom")` reading indefinitely; replaced with `File::open` + `read_exact(&mut seed)` for exactly 32 bytes.
- Re-exported `perm`, `pkgmgr`, `portal`, and `wasm_host` from `userlib/src/lib.rs` (`E0432` fix).
- Replaced `static mut` references in `apps/text-editor/src/lib.rs` with an `UnsafeCell` wrapper to satisfy Rust 2024 `static_mut_refs`.
- Pruned all 8 `dead_code` warnings across `myos-kernel` (`arch/mod.rs`, `arch/x86_64/mod.rs`, `apic.rs`, `idt.rs`, `console.rs`, `framebuffer.rs`, `mm/paging.rs`, `sync.rs`).

### Improvements
- Reduced `wasm-host` steady-state serial log frequency from every 120 frames to frames `1`, `1000`, and multiples of `50_000` to avoid COM1 spam during fast idle loops.

### Dependency Notes
- `ed25519-compact = "=2.6.1"` (`default-features = false`, `opt_size`, `MIT`, zero transitive deps).
- `wasmi = "=2.0.6"` (`default-features = false`, `validate`, `prefer-btree-collections`, `portable-dispatch`, `MIT OR Apache-2.0`; transitive: `spin v0.9.9`, `wasmi_collections v2.0.6`, `wasmi_core v2.0.6`, `wasmi_ir v2.0.6`, `wasmparser v0.228.0`).

### Verification Status
- Passed: `cargo test --workspace` (`12/12`: 4 `cowfs-core`, 2 `myos-abi`, 1 `pkg-format`, 1 `text-engine`, 4 `xtask`).
- Passed: `cargo xtask run-existing --release` (reboot persistence on QEMU `q35` + OVMF + 768 MiB RAM, `1280x800` BGR, `tsc_khz=3,413,370`):
  - `initramfs.img`: `3,782,512 B` (15 entries). Signed packages: `music.pkg` `124,813 B`, `editor.pkg` `127,186 B` (`wasm=4,089 B`, `asset=122,752 B`), `rogue.pkg` `1,649 B`, `user.pub` `32 B`.
  - Release service sizes: `init` `23,456 B`, `pci-bus` `16,512 B`, `virtio-blk` `17,840 B`, `cowfs` `175,096 B`, `display` `17,128 B`, `input` `21,056 B`, `compositor` `27,112 B`, `portal` `85,080 B`, `wasm-host` `2,197,632 B`, `pkgmgr` `53,776 B`, `os-panel` `893,392 B`.
  - `cowfs` mounted `gen=20, vols=2, used_blks=20, hash_entries=3`; `pkgmgr` reported `installed_mask=0x2` (only `text-editor` persisted; uninstalled apps absent): **`PHASE 5 REBOOT PERSISTENCE: PASS`**.
  - `os-panel` rendered `400x528` (`lang=FA`); `org.myos.editor` loaded saved `note.txt` from its own volume.
  - `org.myos.editor` metrics: `startup_cycles=1,151,150,284` (~`337 ms`), frame 1 `257,493` cycles (~`75.4 µs`), steady-state avg over `200,880` frames `11,828` cycles/frame (~`3.46 µs`).
- Note: First-boot serial log lines (`music-mock` denied storage, `rogue-app`, `portal`, `ZERO-RESIDUE stats`) were not pasted in full, though Boot 2 confirms `cowfs` `gen=20`, `vols=2`, and `installed_mask=0x2` persisted cleanly from Boot 1. GitHub Actions CI run on tag `v0.5.0` remains to be executed after push.

### Known Limitations
- `boot/` still logs `v0.4.0` cosmetically.
- `wasmi` startup (~`337 ms`) is dominated by interpreter validation and `fontdue` TTF parsing; AOT/JIT replacement design is documented in `docs/app-abi-and-threat-model.md`.
- Local `.pkg` packages are bundled read-only into `initramfs` for PoC installation.
- Upstream `rustc 1.103.0-nightly` emits a `future-incompat` notice for `core v0.0.0` during `-Z build-std`.

---

## MyOS v0.4.0 — 2026-12-23
- Verified grid compositor, SSE2 display (`1920x1080` ~57–61.5 FPS, `1280x800` ~132 FPS, dirty-rect cursor `8.5–26 µs`), PS/2 + `virtio-input` US/Persian ISIRI 9147 + ZWNJ (`Shift+Space` / `Shift+B`), `text-engine` (`demo-text` `889,192 B`, `cached_glyphs=140`), and crash reclamation.

## MyOS v0.3.0 — 2026-12-21
- Verified pure-ECAM `pci-bus` + MSI-X, modern `virtio-blk`, `cowfs` per-app volumes (zero-trace delete, reboot persistence, 5x `SIGKILL` recovery), and 11/11 unit tests.

## MyOS v0.2.0 — 2026-12-21
- Verified microkernel core (`96 KiB` release kernel), GDT/TSS/IDT, 4-level W^X paging, xAPIC+IOAPIC preemption, `syscall`/`sysretq`, capabilities, IPC (`avg=39967 cycles/call`), `rogue`, and `crasher`.

## MyOS v0.1.0 — 2026-12-21
- Verified UEFI-only bootloader (`uefi v0.42.0`), higher-half 20 KiB W^X kernel, GOP RGB/BGR `Hello World`, GPT+FAT32 ESP builder, and Apache License 2.0.
