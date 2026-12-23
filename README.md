# MyOS

Minimalist, from-scratch 64-bit microkernel operating system written in Rust (`no_std`), booting exclusively via UEFI.

## Core Features Status

### Implemented & Verified (Phases 1–4, `v0.1.0` -> `v0.4.0`)
- **Phase 1 (`v0.1.0`, verified):** UEFI bootloader (`myos-boot`), strict ELF64 W^X loader, higher-half kernel, GOP framebuffer, COM1 serial, pure-Rust GPT+FAT32 ESP packager, Apache License 2.0.
- **Phase 2 (`v0.2.0`, verified):** 96 KiB kernel, GDT/TSS/IDT, 4-level W^X paging, kernel heap, ACPI MADT, xAPIC + IOAPIC, 100 Hz LAPIC preemption, `syscall`/`sysretq`, capabilities with cascading revoke, synchronous IPC (`avg=39967 cycles/call` release QEMU TCG).
- **Phase 3 (`v0.3.0`, verified):** ACPI `MCFG`/ECAM `pci-bus`, MSI-X, modern-only `virtio-blk` driver, zero-journal BLAKE2b-256 `cowfs` per-app volume filesystem (hard quotas, snapshot/rollback, zero-trace delete, reboot persistence, 5x `SIGKILL` recovery).
- **Phase 4 (`v0.4.0`, verified at both `1280x800` and `1920x1080` on QEMU `q35` + OVMF):**
  - Kernel FPU/SSE2 activation + per-thread `FXSAVE64`/`FXRSTOR64`, `WRITE_THROUGH` framebuffer mapping, capability-gated `IoPort` syscalls (`22`/`23`), 16-byte-aligned 8 MiB kernel heap, 64 KiB user stacks, `sys_proc_spawn` quota cap `16,384` pages (64 MiB).
  - `display` service: double buffering, dirty-rectangle blits, 128-bit SSE2 inline-asm SIMD (AVX2 runtime-gated behind `OSXSAVE`/`XGETBV` until kernel `XSAVE`):
    - `1920x1080` full-screen blit (`tsc_khz=3,396,464`): `55.2M–59.7M` cycles (`16.3–17.6 ms`, **~57–61.5 FPS**).
    - `1280x800` full-screen blit (`tsc_khz=3,415,152`): `25.9M` cycles (`7.57 ms`, **~132 FPS**).
    - Dirty-rect mouse updates: `29k–89k` cycles (`8.5–26 µs`).
  - `input` service: modern `virtio-input` (`0x1AF4:0x1052`) + PS/2 i8042 fallback, US QWERTY + Persian (`ISIRI 9147`) layouts, `Ctrl+Space` switch, ZWNJ (`U+200C`) via `Shift+Space` or `Shift+B`.
  - `compositor`: configurable grid (`16x9` default, live `4x3` toggle via `Ctrl+G` or IPC; `cell=120x120 margin=(0,0)` on `1920x1080`), isolated `W x H` SHM client surfaces, focus borders, full-screen z-order (`F11`), capability-isolated input routing, and crash reclamation (verified over 1,080–1,200+ frames).
  - `text-engine` (`no_std` + `alloc`): `unicode-bidi =0.3.18` (UAX #9), `rustybuzz =0.20.1` (isolated shaping seam for future `harfrust`), `fontdue =0.9.5` (`features = ["hashbrown"]`, bounded 512-entry glyph cache), bundling `Vazirmatn-Regular.ttf` (`OFL-1.1`).
  - Release sizes: kernel `100 KiB`; `init` `22.5 KiB`, `pci-bus` `16.5 KiB`, `display` `17.1 KiB`, `input` `21.1 KiB`, `compositor` `27.1 KiB`, `demo-color` `17.1 KiB`, `demo-crash` `17.4 KiB`, `demo-text` `889,192 B` (~`868 KiB`, incl. ~`123 KiB` font); total `initramfs.img` `1,028,368 B`.
  - Unit tests: `cargo test --workspace` passing `11/11` (`4/4` `cowfs-core`, `2/2` `myos-abi`, `1/1` `text-engine`, `4/4` `xtask`).
  - Protocol specification: `docs/display-protocol.md`.

### Planned
- Kernel `XSAVE`/`XRSTOR` (unlock AVX2 blitting), PAT Write-Combining (`WC`) for VRAM, `virtio-gpu` backend implementing `abi::display`, `harfrust` migration replacing `rustybuzz` (`RUSTSEC-2026-0206`), partial input-box commits in `demo-text`, WASM (`wasmi`) sandboxed apps, package manager, SMP, and AArch64 HAL backend.

## Build, Test & Run

```bash
mkdir -p assets/fonts
curl -L -o assets/fonts/Vazirmatn-Regular.ttf \
  https://github.com/rastikerdar/vazirmatn/raw/v33.003/fonts/ttf/Vazirmatn-Regular.ttf
curl -L -o assets/fonts/OFL-Vazirmatn.txt \
  https://github.com/rastikerdar/vazirmatn/raw/v33.003/OFL.txt

cargo test --workspace
cargo xtask run --release
cargo xtask run --release --1080p
cargo xtask run --release --1080p --virtio-input
```

### Hotkeys
- `Ctrl + Space`: switch keyboard layout (`US` <-> `Persian ISIRI 9147`)
- `Shift + Space` or `Shift + B` (Persian layout): insert ZWNJ (`U+200C`)
- `Ctrl + G`: toggle grid (`16x9` <-> `4x3`)
- `Tab`: cycle window focus
- `F11`: toggle full-screen on focused client

## Licensing

Project code: Apache License 2.0 (`LICENSE`).
External crates (only in `text-engine`): `unicode-bidi` (`MIT OR Apache-2.0`), `rustybuzz` (`MIT`, `RUSTSEC-2026-0206` unmaintained notice), `fontdue` (`MIT OR Apache-2.0 OR Zlib`), plus transitive `no_std` crates (`ttf-parser`, `hashbrown`, `allocator-api2`, `equivalent`, `foldhash`, `libm`, `core_maths`, `smallvec`, `bytemuck`, `unicode-*`, `bitflags`, `log`).
Bundled font: `Vazirmatn-Regular.ttf` v33.003 (`SIL Open Font License 1.1`; Latin glyphs from Roboto, `Apache-2.0`).

---

# سیستم‌عامل MyOS

سیستم‌عامل مینیمال، ریزکرنل و ۶۴ بیتی نوشته‌شده از صفر با زبان Rust (`no_std`) با بوت انحصاری UEFI.

## وضعیت قابلیت‌ها

- **فازهای ۱ تا ۳ (`v0.1.0` تا `v0.3.0`):** کاملاً تأییدشده (UEFI، ریزکرنل ۶۴ بیتی، IPC، Capability، `pci-bus`، `virtio-blk` و `cowfs` با بازیابی قطع برق).
- **فاز ۴ (`v0.4.0` — تأییدشده در `1280x800` و `1920x1080` روی QEMU `q35` + OVMF):**
  - فعال‌سازی FPU/SSE2 و `FXSAVE64`/`FXRSTOR64`، `IoPort` امن برای PS/2، فریم‌بافر `WRITE_THROUGH`، هیپ ۱۶-بایت تراز‌شده ۸ مگابایتی کرنل و پشته ۶۴ کیلوبایتی کاربر.
  - سرویس `display` با SIMD واقعی SSE2 (double buffering + dirty rects):
    - تمام‌صفحه **`1920x1080`**: `55.2M–59.7M` سیکل (**~۵۷ تا ۶۱.۵ FPS** در `3.40 GHz` TSC).
    - تمام‌صفحه **`1280x800`**: `25.9M` سیکل (**~۱۳۲ FPS**).
    - آپدیت ماوس با Dirty-Rect: `29k–89k` سیکل (**۸.۵ تا ۲۶ میکروثانیه**).
  - سرویس `input` (`virtio-input` + PS/2، چیدمان US و فارسی ISIRI 9147، تغییر با `Ctrl+Space`، نیم‌فاصله با `Shift+Space` یا `Shift+B`).
  - `compositor` شبکه‌ای (`16x9` با سلول `120x120` و margin `(0,0)` در `1920x1080`؛ تغییر زنده به `4x3` با `Ctrl+G` یا IPC؛ `F11` تمام‌صفحه؛ بازیابی خودکار از کرش کلاینت).
  - کتابخانه `text-engine` (`unicode-bidi =0.3.18`، `rustybuzz =0.20.1`، `fontdue =0.9.5` با `hashbrown`) و فونت `Vazirmatn-Regular.ttf` (`OFL-1.1`). حجم `demo-text` در Release: **`889,192` بایت**؛ کل `initramfs.img`: **`1,028,368` بایت**.
  - تست‌های واحد: **`11/11`** پاس شده.
  - مستند پروتکل: `docs/display-protocol.md`.

## کلیدهای میانبر
- `Ctrl + Space`: تغییر زبان `US <-> فارسی`
- `Shift + Space` یا `Shift + B` (در حالت فارسی): نیم‌فاصله (`U+200C`)
- `Ctrl + G`: تغییر زنده شبکه `16x9 <-> 4x3`
- `Tab`: جابه‌جایی فوکوس
- `F11`: تمام‌صفحه

## ساخت و اجرا

```bash
cargo test --workspace
cargo xtask run --release
cargo xtask run --release --1080p
cargo xtask run --release --1080p --virtio-input
```
