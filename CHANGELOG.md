# Changelog

## MyOS v0.3.0 — 2026-12-21

- **Product Name:** MyOS
- **New Version:** 0.3.0
- **Previous Version:** 0.2.0
- **Release Date:** 2026-12-21
- **Release Category:** MINOR (persistent user-space storage stack: PCI ECAM, modern virtio-blk, cowfs)

### New Features
- Added ACPI `MCFG` parser in `kernel/src/acpi.rs` and new syscalls `DMA_ALLOC (19)`, `MMIO_CREATE (20)`, and `IRQ_ALLOC (21)` plus `Mmio` mapping support in `MEM_MAP`.
- Added contiguous physical frame allocation (`alloc_contiguous_zeroed`) and MSI-X IRQ vector allocation (`kernel/src/irq.rs`).
- Added reusable zero-dependency `virtio` `no_std` crate implementing modern virtio 1.x PCI transport, feature negotiation, split virtqueue rings, and virtio-blk protocol.
- Added user-space `pci-bus` service (pure ECAM discovery, BAR sizing, MSI-X entry programming, strict per-device capability delegation).
- Added user-space `virtio-blk` driver service exposing shared-memory `read`/`write`/`flush` IPC backed by contiguous DMA buffers and MSI-X interrupts.
- Added `cowfs-core` (`no_std`, zero heap allocation): BLAKE2b-256 content-addressed CoW filesystem, dual ping-pong superblocks with two flush barriers, per-app volumes with hard quotas, snapshots/rollback, secure-zero volume deletion, and tombstone-free backward-shift hash index.
- Added user-space `cowfs` service (with GPT partition discovery), native `fslib` client library, and `fs-test` verification service (including reboot persistence check and mid-setup power-loss recovery handling).
- Updated `xtask` to produce a dual-partition GPT image (38 MiB FAT32 ESP + 16 MiB `cowfs`) attached via `virtio-blk-pci,disable-legacy=on,disable-modern=off`, and added `run-existing` and `format-disk` commands.
- Added `docs/cowfs-format.md` documenting the on-disk format, commit protocol, bounded GC design, and power-loss test procedure.
- Added zero new external crate dependencies.

### Bug Fixes
- Resolved borrow conflict (`E0502`) in `cowfs-core` `write_file` by introducing `put_data_block_from_scratch_b(&mut self, dev)`.
- Eliminated `cowfs` Ring-3 stack overflow (`#PF` at `cr2=0x7fff6fc0`) without enlarging the 32 KiB user stack by resetting `CowFs` and `hash_table` strictly in place (`.fill(...)`), moving `ZERO_BLOCK` to `.rodata`, adding `encode_superblock_into` / `decode_vol_table_into` / `decode_vol_root_into`, and storing `files_scratch` inside `CowFs`.
- Added missing `rights::GRANT` flag when `cowfs` derives the badged per-volume endpoint capability in `LABEL_OPEN_VOL`, and added error logging/fallback reply if `ipc_reply` fails so clients cannot hang silently in `BlockedReply`.
- Updated `user/fs-test/src/main.rs` to recover cleanly if power is lost between `create_volume(1)` and writing `persist.txt`.

### Improvements
- Kept `cowfs` bounded in static `.bss` with zero unbounded caches or journals.
- Preserved all Phase 2 regression tests (`server`, `client`, `rogue`, `crasher`) in `init`.
- Updated `.github/workflows/ci-release.yml` to verify both initial boot tests and reboot persistence on the same disk image.

### Verification Status
- Passed: `cargo test --workspace` (`11/11` unit tests: 4 `cowfs-core` including RFC 7693 BLAKE2b-256 & mid-commit power loss, 3 `myos-abi`, 4 `xtask`).
- Passed: `cargo xtask run --release --headless` (fresh disk, QEMU `q35` + OVMF + modern `virtio-blk-pci`):
  - Release kernel virtual span: 100 KiB (`0xffffffff80000000..0xffffffff80019000`); `initramfs.img`: 329,528 bytes across 9 services.
  - `pci-bus`: `00:03.0 BAR4=0xc000000000 (4 pg) MSI-X=true`.
  - `virtio-blk`: `114688 sectors (56 MiB), flush=true`.
  - `cowfs`: mounted GPT `LBA=79872` (`4096` blocks, `gen=1, vols=0, used_blks=12`).
  - `fs-test`: write/read, quota enforcement (`9000 B` rejected on `8192 B` quota), cross-volume/path-escape/forged-admin isolation, snapshot/rollback, and zero-trace volume deletion (`vols=1, alloc_blks=15, hash_entries=1` exact match) — all **PASS**.
  - Phase 2 regressions all **PASS** (`avg=50226 cycles/call`, `rogue` 6/6 rejected, `crasher` `#PF` isolated).
- Passed: `cargo xtask run-existing --release --headless` (reboot persistence on same image):
  - `cowfs` mounted `gen=9, vols=1, used_blks=15`.
  - Surviving volume 1 verified and deleted volume 2 absent: **`PERSISTENCE TEST (REBOOT): PASS`**.
- Passed: 5x abrupt `SIGKILL` power-loss recovery loop — every recovery mounted cleanly (`gen=5, vols=2, used_blks=18`, zero `Corrupt` errors) and verified surviving `vol1` data (`PASS`).

### Known Limitations
- Single-core BSP execution, single snapshot per volume, flat filename namespace per volume.
- `boot/` still logs `v0.2.0` cosmetically (bootloader required no functional change for Phase 3).
- `myos-kernel` emits 9 harmless `dead_code` warnings for forward-declared diagnostic/HAL helpers.
- The strict `fs-test` reboot assertion checks that `vol2` is absent, which intentionally flags a mismatch if a prior `SIGKILL` interrupted the test after `create_volume(2)` and before `delete_volume(2)`.

---

## MyOS v0.2.0 — 2026-12-21
- Verified microkernel core (`96 KiB` release kernel, `84,336 B` initramfs), GDT/TSS/IDT, 4-level W^X paging, 4 MiB heap, xAPIC+IOAPIC preemption, `syscall`/`sysretq`, capability derivation/revocation, synchronous IPC (`avg=39967 cycles/call` release QEMU TCG), negative capability checks (`rogue`), and `#PF` isolation (`crasher`).

## MyOS v0.1.0 — 2026-12-21
- Verified UEFI-only bootloader (`uefi v0.42.0`, `default-features = false`), higher-half 20 KiB W^X kernel, GOP RGB/BGR `Hello World`, COM1 serial memory map, GPT+FAT32 ESP builder, and Apache License 2.0.
