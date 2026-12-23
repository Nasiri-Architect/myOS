# MyOS

Minimalist, from-scratch 64-bit microkernel operating system written in Rust (`no_std`), booting exclusively via UEFI.

## Core Features Status

### Implemented & Verified (Phases 1–5, `v0.1.0` -> `v0.5.0`)
- **Phase 1 (`v0.1.0`, verified):** UEFI bootloader, strict ELF64 W^X loader, higher-half kernel, GOP framebuffer, COM1 serial, pure-Rust GPT+FAT32 ESP packager, Apache License 2.0.
- **Phase 2 (`v0.2.0`, verified):** 96 KiB kernel, GDT/TSS/IDT, 4-level W^X paging, kernel heap, ACPI MADT, xAPIC + IOAPIC, 100 Hz LAPIC preemption, `syscall`/`sysretq`, capabilities with cascading revoke, synchronous IPC (`avg=39967 cycles/call` release QEMU TCG).
- **Phase 3 (`v0.3.0`, verified):** ACPI `MCFG`/ECAM `pci-bus`, MSI-X, modern-only `virtio-blk` driver, zero-journal BLAKE2b-256 `cowfs` per-app volumes (zero-trace delete, reboot persistence, 5x `SIGKILL` recovery).
- **Phase 4 (`v0.4.0`, verified at `1280x800` & `1920x1080`):** FPU/SSE2 + `FXSAVE64`/`FXRSTOR64`, `display` service (`~57–61.5 FPS` full-screen `1920x1080`, `~132 FPS` `1280x800`, `8.5–26 µs` dirty-rect cursor), `input` service (`virtio-input` + PS/2 US/Persian ISIRI 9147 + ZWNJ via `Shift+Space`/`Shift+B`), configurable grid `compositor`, `text-engine` (`unicode-bidi`, `rustybuzz`, `fontdue`, `Vazirmatn-Regular.ttf` OFL-1.1).
- **Phase 5 (`v0.5.0`, verified host tests + reboot persistence boot on QEMU `q35` + OVMF):**
  - Canonical binary `.pkg` format (`MYOSPKG1`) with local user **Ed25519** signing/verification (`ed25519-compact =2.6.1`, zero transitive deps).
  - Guest SDK (`app-sdk`, `wasm32-unknown-unknown`, `no_std`) and isolated per-app **`wasm-host`** process powered by **`wasmi =2.0.6`** (`no_std` + `alloc`, bytecode validation, fuel metering). Ungranted capabilities return `ERR_UNSUPPORTED (-1)` identically to nonexistent features.
  - Immutable **`pkgmgr`** service (`53,776 B`): Ed25519 verification, `declared & granted` clamping, `cowfs` per-app volumes, persistent registry in `vol 1`, zero-residue uninstall.
  - User-mediated **`portal`** service (`85,080 B`) and lightweight built-in **`os-panel`** (`893,392 B`, rendered `400x528`, `lang=FA`).
  - Sample Rust -> WASM apps (`apps/`): `music.pkg` (`124,813 B`), `editor.pkg` (`127,186 B`, `wasm=4,089 B`, `asset=122,752 B`), `rogue.pkg` (`1,649 B`), `user.pub` (`32 B`).
  - **Measured `v0.5.0` metrics (`run-existing`, `tsc_khz=3,413,370`, `1280x800`):**
    - `myos-kernel`: 100 KiB (`0xffffffff80000000..0xffffffff80019000`, zero warnings in kernel code); `initramfs.img`: `3,782,512 B` (15 entries).
    - `org.myos.editor` startup: `1,151,150,284` cycles (~`337 ms`, dominated by `wasmi` validation and `fontdue` TTF parsing).
    - `org.myos.editor` first frame: `257,493` cycles (~`75.4 µs`); steady-state over `200,880` frames: `avg=11,828` cycles/frame (~`3.46 µs`).
    - `wasm-host` heap reservation: `10,240 KiB`; `display` full-screen blit `~140 FPS` (`1280x800`), dirty-rect cursor `8–18 µs`.
    - Reboot persistence verified: `cowfs` mounted `gen=20, vols=2, used_blks=20, hash_entries=3`; `installed_mask=0x2` (`text-editor` only, `note.txt` loaded from own volume); **`PHASE 5 REBOOT PERSISTENCE: PASS`**.
  - Host unit tests: `cargo test --workspace` passing `12/12` (`4` `cowfs-core`, `2` `myos-abi`, `1` `pkg-format`, `1` `text-engine`, `4` `xtask`).
  - Docs: `docs/kernel-design.md`, `docs/cowfs-format.md`, `docs/display-protocol.md`, `docs/app-abi-and-threat-model.md`.

### Planned (Post-PoC)
- AOT/JIT execution engine replacing `wasmi` behind `wasm-host` (design in `docs/app-abi-and-threat-model.md`), kernel `XSAVE` (AVX2), PAT Write-Combining, `harfrust` migration replacing `rustybuzz` (`RUSTSEC-2026-0206`), `virtio-gpu` backend, SMP, and AArch64 HAL backend.

## Build, Test & Run

```bash
rustup target add --toolchain nightly wasm32-unknown-unknown
cargo test --workspace
cargo xtask run --release
cargo xtask run-existing --release
cargo xtask run --release --1080p
```

## Licensing

Project code: Apache License 2.0 (`LICENSE`).
External crates: `uefi =0.42.0` (`MIT OR Apache-2.0`, `boot/` only), `ed25519-compact =2.6.1` (`MIT`), `wasmi =2.0.6` (`MIT OR Apache-2.0`), `unicode-bidi =0.3.18` (`MIT OR Apache-2.0`), `rustybuzz =0.20.1` (`MIT`, `RUSTSEC-2026-0206`), `fontdue =0.9.5` (`MIT OR Apache-2.0 OR Zlib`).
Bundled font: `Vazirmatn-Regular.ttf` v33.003 (`SIL Open Font License 1.1`; Latin glyphs from Roboto, `Apache-2.0`).

---

# سیستم‌عامل MyOS

سیستم‌عامل مینیمال، ریزکرنل و ۶۴ بیتی نوشته‌شده از صفر با زبان Rust (`no_std`) با بوت انحصاری UEFI.

## وضعیت قابلیت‌ها

- **فازهای ۱ تا ۴ (`v0.1.0` تا `v0.4.0`):** کاملاً تأییدشده (UEFI، ریزکرنل، IPC، `cowfs`، دسکتاپ شبکه‌ای `1920x1080` ~60 FPS با SSE2 و تایپ فارسی/انگلیسی).
- **فاز ۵ (`v0.5.0` — تست‌های واحد و ماندگاری پس از ریبوت تأییدشده):**
  - قالب بسته دودویی امضاشده `.pkg` (`MYOSPKG1`) با **Ed25519** (`ed25519-compact =2.6.1` با کلید اختصاصی کاربر).
  - کتابخانه `app-sdk` (`wasm32-unknown-unknown`) و سرویس مجزای **`wasm-host`** با **`wasmi =2.0.6`** (Fuel Metering و رد نامحسوس `ERR_UNSUPPORTED`).
  - سرویس غیرقابل‌حذف **`pkgmgr`** (`53.8 KiB`)، سرویس **`portal`** (`85.1 KiB`)، و پنل سبک **`os-panel`** (`400x528`, `lang=FA`).
  - سه برنامه نمونه WASM: `music.pkg` (`124.8 KiB`)، `editor.pkg` (`127.2 KiB`, `wasm=4,089 B`, `asset=122,752 B`) و `rogue.pkg` (`1,649 B`).
  - اعداد واقعی بوت دوم (`run-existing` در `3.413 GHz` TSC):
    - Startup برنامه `org.myos.editor`: `1,151,150,284` سیکل (~`337 ms`)؛ فریم اول: `257,493` سیکل (~`75.4 µs`)؛ میانگین `200,880` فریم پایدار: **`11,828` سیکل (~`3.46 µs`)**.
    - ماندگاری پس از ریبوت: `cowfs` روی `gen=20, vols=2, used_blks=20, hash_entries=3`، `installed_mask=0x2` (فقط `text-editor`)، **`PHASE 5 REBOOT PERSISTENCE: PASS`**.
  - تست‌های واحد: **`12/12`** پاس شده.
  - مستند: `docs/app-abi-and-threat-model.md`.

## ساخت و اجرا

```bash
cargo test --workspace
cargo xtask run --release
cargo xtask run-existing --release
cargo xtask run --release --1080p
```
