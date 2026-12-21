# MyOS

Minimalist, from-scratch 64-bit microkernel operating system written in Rust (`no_std`), booting exclusively via UEFI.

## Core Features Status

### Implemented & Verified (Phases 1–3, `v0.1.0` -> `v0.3.0`)
- **Phase 1 (`v0.1.0`, verified):** UEFI bootloader (`myos-boot`), strict ELF64 W^X loader, higher-half kernel, GOP framebuffer renderer (RGB/BGR, CC0-1.0 8x8 ASCII font), COM1 serial, pure-Rust GPT+FAT32 ESP packager (`xtask`), Apache License 2.0.
- **Phase 2 (`v0.2.0`, verified):** GDT/TSS/IDT, bitmap frame allocator, 4-level W^X paging, 4 MiB kernel heap, ACPI MADT, xAPIC + IOAPIC, 100 Hz LAPIC preemption, `syscall`/`sysretq`, capability derivation/revocation tree, synchronous IPC (`avg=39967 cycles/call` standalone release QEMU TCG), `MYOSINIT` initramfs, `userlib`, and demos (`init`, `server`, `client`, `rogue`, `crasher`).
- **Phase 3 (`v0.3.0`, verified in `--release --headless` on QEMU `q35` + OVMF + modern `virtio-blk-pci`):**
  - **Footprint (release):** 100 KiB kernel virtual span (`0xffffffff80000000..0xffffffff80019000`); `initramfs.img` holding all 9 Ring-3 services totals 329,528 bytes.
  - ACPI `MCFG` parser and syscalls `DMA_ALLOC (19)`, `MMIO_CREATE (20)`, `IRQ_ALLOC (21)` + `Mmio` mapping in `MEM_MAP`.
  - Pure-ECAM `pci-bus` service using MSI-X (verified `00:03.0 BAR4=0xc000000000, MSI-X=true`, zero legacy `0xCF8`/`0xCFC` ports, zero AML).
  - Reusable modern-only `virtio` 1.x `no_std` crate (split virtqueue ring, feature negotiation) and user-space `virtio-blk` driver (verified `114688 sectors (56 MiB), flush=true`).
  - `cowfs-core` (`no_std`, zero heap allocation): BLAKE2b-256 content-addressed CoW filesystem, dual ping-pong superblocks, two flush barriers, hard per-volume quotas, snapshot/rollback, secure-zero volume deletion, and tombstone-free backward-shift hash index.
  - User-space `cowfs` service (GPT LBA `79872`, `4096` blocks), native `fslib` client library, and `fs-test`:
    - Write/read verify, hard quota rejection (`9000 B` rejected on `8192 B` quota), cross-volume/path-escape/forged-admin isolation, snapshot & rollback: **PASS**.
    - Zero-trace volume deletion: exact match `vols=1, alloc_blks=15, hash_entries=1` before create and after delete: **PASS**.
    - Reboot persistence (`run-existing`): mounted `gen=9, vols=1, used_blks=15`, verified surviving `vol1` data and absence of deleted `vol2`: **PASS**.
    - Real `SIGKILL` power-loss loop (5 consecutive abrupt kills): every recovery mounted cleanly (`gen=5, vols=2, used_blks=18`) with zero corruption and surviving `vol1` data verified (`PASS`).
  - Phase 2 regression tests all passing alongside storage stack (`avg=47305..51821 cycles/call`, `rogue` 6/6 rejected, `crasher` `#PF` isolated).
  - Unit tests: `cargo test --workspace` passing `11/11` (`4/4` `cowfs-core`, `3/3` `myos-abi`, `4/4` `xtask`).
  - On-disk format spec: `docs/cowfs-format.md`.

### Planned
- User-space `virtio-input` / `virtio-gpu`, `wasmi` sandboxed app runtime, Persian/English BiDi + OpenType text shaping, modular grid desktop, SMP, IPC single-lock fastpath, and AArch64 HAL backend.

## Technology Stack

- **Language:** Rust (nightly, verified on `1.103.0-nightly`, `edition = "2024"`, `no_std`)
- **External Dependencies:** `uefi = "0.42.0"` (`default-features = false`) in `boot/` only. Zero external crates in all other crates.

## Build, Test & Run

```bash
cargo test --workspace
cargo xtask run --release
cargo xtask run-existing --release
timeout 25s cargo xtask run --release --headless
timeout 25s cargo xtask run-existing --release --headless
```

## Licensing

Licensed under the Apache License, Version 2.0 (`LICENSE`). Embedded 8x8 ASCII font in `kernel/src/font.rs` is CC0-1.0.

## Known Limitations

- Single-core execution (BSP only), single snapshot per volume, flat filename namespace per volume.
- `boot/` still logs `v0.2.0` cosmetically (bootloader required no functional change for Phase 3).
- `myos-kernel` emits 9 harmless `dead_code` warnings for forward-declared diagnostic/HAL helpers.
- The strict `fs-test` reboot assertion expects `vol2` to be absent, so it intentionally reports a mismatch if a prior `SIGKILL` interrupted the test before deleting `vol2`.

---

# سیستم‌عامل MyOS

سیستم‌عامل مینیمال، ریزکرنل و ۶۴ بیتی نوشته‌شده از صفر با زبان Rust (`no_std`) با بوت انحصاری UEFI.

## وضعیت قابلیت‌ها

### پیاده‌سازی‌شده و تأییدشده (فازهای ۱ تا ۳ — `v0.1.0` تا `v0.3.0`)
- **فاز ۱ (`v0.1.0`):** بوت‌لودر UEFI، کرنل Higher-Half، فریم‌بافر GOP، سریال COM1، دیسک GPT+FAT32 خالص و مجوز Apache-2.0.
- **فاز ۲ (`v0.2.0`):** GDT/TSS/IDT، مدیریت حافظه، ACPI MADT، xAPIC/IOAPIC، تایمر Preemptive، `syscall`/`sysretq`، مدل Capability، IPC هم‌زمان و سرویس‌های تست.
- **فاز ۳ (`v0.3.0` — تأییدشده در `--release --headless` روی QEMU `q35` + OVMF + `virtio-blk-pci` مدرن):**
  - **حجم نهایی (Release):** کرنل ۱۰۰ کیلوبایت؛ مجموع ۹ سرویس فضای کاربر (`initramfs.img`) فقط ۳۲۹,۵۲۸ بایت.
  - پارسر ACPI `MCFG` و سرویس `pci-bus` مبتنی بر ECAM و MSI-X (`00:03.0 BAR4=0xc000000000, MSI-X=true`).
  - crate مستقل `virtio` (`no_std`، صرفاً virtio 1.x مدرن) و درایور فضای کاربر `virtio-blk` (`114688 sectors, 56 MiB, flush=true`).
  - فایل‌سیستم `cowfs-core` (بدون `alloc`، CoW، Content-Addressed با BLAKE2b-256، دو Superblock، سهمیه سخت، Snapshot/Rollback، حذف بدون ردپا، و جدول هش بدون Tombstone).
  - تمام تست‌های `fs-test` (**PASS**)، حذف بدون ردپا با تطابق دقیق `vols=1, alloc_blks=15, hash_entries=1` (**PASS**)، ماندگاری پس از ریبوت `gen=9` (**PASS**)، بازیابی سالم پس از ۵ قطع برق ناگهانی `SIGKILL` (`gen=5`, بدون هیچ خطای `Corrupt`) و تمام تست‌های فاز ۲ (**PASS**).
  - تست‌های واحد: `cargo test --workspace` (**۱۱ از ۱۱** پاس شده).
  - مستند قالب دیسک: `docs/cowfs-format.md`.

## ساخت و اجرا

```bash
cargo test --workspace
cargo xtask run --release
cargo xtask run-existing --release
```

## مجوز

تحت مجوز **Apache License 2.0** (`LICENSE`) منتشر می‌شود.
