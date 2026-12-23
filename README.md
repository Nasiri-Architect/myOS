# MyOS

Minimalist, from-scratch 64-bit microkernel operating system written in Rust (`no_std`), booting exclusively via UEFI.

## Project Purpose & Objectives

- Minimal, fast, and deterministic microkernel design suitable for 10–15 year old x86_64 hardware.
- UEFI-only boot path with strict W^X memory protection and capability-based isolation.
- Sandboxed, self-contained WebAssembly apps (`wasm32-unknown-unknown`) where effective permissions equal `declared & user_granted` and denied capabilities are indistinguishable from nonexistent features.
- Zero-trace app uninstallation and empty default desktop showing only the OS Management panel.
- First-class Persian (RTL/ISIRI 9147/ZWNJ) and English (LTR) support.
- Architecture-specific code isolated behind `arch/` HAL seams across `boot/`, `kernel/`, `userlib/`, and `user/display/`.

## Core Features Status

### Implemented & Verified (`v0.1.0` -> `v0.6.0`)
- **Phase 1 (`v0.1.0`):** UEFI bootloader (`uefi =0.42.0`), strict ELF64 W^X loader, higher-half kernel, GOP framebuffer, COM1 serial, pure-Rust GPT+FAT32 ESP packager, Apache License 2.0.
- **Phase 2 (`v0.2.0`):** Microkernel core, GDT/TSS/IDT, 4-level W^X paging, kernel heap, ACPI MADT, xAPIC + IOAPIC, 100 Hz LAPIC preemption, `syscall`/`sysretq`, capabilities with cascading revocation and reparenting on drop, synchronous IPC, capability-controlled `PROC_KILL`.
- **Phase 3 (`v0.3.0`):** ACPI `MCFG`/ECAM `pci-bus`, MSI-X, modern-only `virtio-blk` driver, zero-journal BLAKE2b-256 `cowfs` per-app volumes (zero-trace delete, reboot persistence, `SIGKILL` recovery).
- **Phase 4 (`v0.4.0`):** FPU/SSE2 + `FXSAVE64`/`FXRSTOR64`, `display` service (SSE2 dirty-rect blit behind `arch/` HAL), `input` service (`virtio-input` + PS/2 US/Persian ISIRI 9147 + ZWNJ via `Shift+Space`/`Shift+B`), grid `compositor`, `text-engine` (`unicode-bidi`, `harfrust`, `fontdue`, `Vazirmatn-Regular.ttf` OFL-1.1).
- **Phase 5 (`v0.5.0`):** Canonical signed `.pkg` format (`MYOSPKG1`, Ed25519 via `ed25519-compact =2.6.1`), `app-sdk`, isolated per-app `wasm-host` (`wasmi =2.0.6` with fuel metering), immutable `pkgmgr`, user-mediated `portal`, built-in `os-panel`.
- **Security Hardening & P1 Completion (`v0.6.0`):**
  - **P0-1:** Private per-client / per-volume SHM buffers replacing global `SHM_FS` and `SHM_PORTAL`.
  - **P0-2:** Capability-controlled `PROC_KILL (24)`, generation-tagged `compositor`/`portal` badges, surface/buffer zeroing and revocation, reparenting in `cap::unregister_node`, leaf-locked `FRAME_QUOTAS` reclamation, `portal::LABEL_UNREGISTER_CLIENT`.
  - **P0-3:** Portal approve/deny/status/list restricted to non-delegatable `portal::BADGE_APPROVER` held solely by `os-panel`; real destination app & rename picker.
  - **P0-4:** Trusted Ed25519 verification strictly against read-only key from `pkgmgr`; immutable per-app `code_vol_id` volumes in `cowfs`; oversized `app.wasm` rejected with `ERR_TOO_LARGE` without truncation.
  - **P0-5:** `cowfs` auto-formats only verifiably blank (all-zero) partitions or explicit `LABEL_FORMAT_EXPLICIT`; corrupt/non-blank/I/O errors enter read-only safe mode (`FS_ERR_READ_ONLY = 9`).
  - **P0-6:** Compositor blocks unsolicited fullscreen and focus stealing; IPC fullscreen requires focus and fresh single-use user activation.
  - **P1-7:** Clean production `init` boots directly to an empty desktop showing only `os-panel`; demo scenario isolated behind `--demo-scenario`; CI verifies `org.myos.rogue` `denied_host_calls=6` and zero `SHOULD NOT APPEAR`.
  - **P1-8:** Dynamic 64-app registry (`pkgmgr::MAX_APPS = 64`), 256 `cowfs` volumes, read-only GPT Partition 3 (`MyOS Packages`, `MYOSPKGS`) served via `fs::BADGE_PKGSTORE`; zero `.pkg` files in `initramfs.img`.
  - **P1-9:** `os-panel` interactive controls via private `os_ctl` mailbox: install consent screen with per-permission reasons & toggles, live permission editing, grid resize, keyboard layout toggle, uninstall.
  - **P1-10:** Kernel notifications (`NOTIFY_CREATE`, `NOTIFY_SIGNAL`, `NOTIFY_WAIT`) and Weak-keyed timers (`TIMER_ARM`), eliminating busy polling (`100.0%` idle / `0.0%` busy in 1s desktop measurement).
  - **P1-11:** Chunked/offset `cowfs` read/write/size (`LABEL_VOL_WRITE_AT`, `LABEL_VOL_READ_AT`, `LABEL_VOL_FILE_SIZE`, `WRITE_FLAG_TRUNCATE`) supporting files larger than the 64 KiB SHM window, unaligned offsets, sparse zero blocks, and truncation.
  - **P1-12:** `compositor::MAX_CLIENTS = 32` with exact-size `(w * h * 4)` surfaces freed/reallocated on removal and resize, dynamic backbuffer sizing supporting resolutions above `1920x1080` (verified at `2560x1440`) without asserting, and `rights::DERIVE` fix for event-driven client notifications.
  - **P1-13:** `text-editor` persists immediately on Backspace (including empty file save), buffer grown to `4096 B`, supports `\n` and `\t` (4 spaces); compositor reserves only `Alt+Tab` for focus cycling so plain `Tab` reaches focused apps; `virtio-input` tracks `Alt` modifier.
  - **P1-14:** Replaced unmaintained `rustybuzz =0.20.1` (`RUSTSEC-2026-0206`) with `harfrust =0.16.2` (`default-features = false, features = ["libm"]`, `#![forbid(unsafe_code)]`, `wasm` shaper disabled).
  - **P1-15:** Moved raw x86_64 instructions out of `userlib/src/lib.rs` (`syscall`, `_rdtsc`) into `userlib/src/arch/x86_64.rs` and replaced `user/display/src/simd.rs` with `user/display/src/arch/{mod,x86_64}.rs` (with portable scalar fallback).

### Measured `v0.6.0` Metrics
- **Host unit tests:** `cargo test --workspace` — **`18/18` passing** (`7` `cowfs-core`, `2` `myos-abi`, `1` `pkg-format`, `3` `text-engine`, `5` `xtask`).
- **Clean release image (`1280x800`, no `p0-tests`, no `demo-scenario`):**
  - `init`: `27,640 B`; `cowfs`: `200,944 B`; `pkgmgr`: `67,632 B`; `compositor`: `27,952 B`; `display`: `17,224 B`; `os-panel`: `1,270,296 B`; `wasm-host`: `2,560,360 B`; `initramfs.img`: `4,317,568 B` (12 entries, zero `.pkg` files).
  - Backbuffer: `1,000` pages (`4,000 KiB`) at `1280x800`, `2,025` pages (`8,100 KiB`) at `1920x1080`, `3,600` pages (`14,400 KiB`) at `2560x1440`.
  - Display blit (SSE2, QEMU TCG): `~141 FPS` full-screen `1280x800`, `~70 FPS` full-screen `1920x1080`, `~37 FPS` full-screen `2560x1440`.
  - Idle desktop CPU (`1s`, `1920x1080`): `100.0%` idle / `0.0%` busy (`100` ticks).
  - Sample `.pkg` sizes (on disk `pkgstore`): `music.pkg` (`124,813 B`, `wasm=1,756 B`), `editor.pkg` (`131,429 B`, `wasm=8,332 B`), `rogue.pkg` (`1,649 B`, `wasm=1,478 B`).

### Planned (Post-`v0.6.0`)
- UI visual refinement, AOT/JIT execution engine replacing `wasmi` behind `wasm-host`, kernel `XSAVE` (AVX2), PAT Write-Combining, `virtio-gpu` backend, SMP, and AArch64 HAL backend.

## Technology Stack & Architecture

- **Languages:** Rust (`no_std` + `alloc` on nightly toolchain), `x86_64` assembly isolated in `arch/x86_64`.
- **Targets:** `x86_64-unknown-uefi` (`boot`), `x86_64-unknown-none` (`kernel`, `user/*`), `wasm32-unknown-unknown` (`apps/*`).
- **Docs:** `docs/kernel-design.md`, `docs/cowfs-format.md`, `docs/display-protocol.md`, `docs/app-abi-and-threat-model.md`.

## Project Structure

- `abi/` — Shared ABI constants, IPC labels, capability slots, and layouts.
- `boot/` — UEFI bootloader (`arch/x86_64`).
- `kernel/` — Microkernel core (`arch/x86_64`, `mm`, `cap`, `ipc`, `notify`, `task`, `syscall`, `irq`, `acpi`).
- `virtio/` — Modern virtio 1.x PCI transport (`blk`, `input`, `queue`).
- `cowfs-core/` — Zero-journal BLAKE2b-256 copy-on-write filesystem library.
- `pkg-format/` — Canonical `MYOSPKG1` archive format & Ed25519 verification.
- `text-engine/` — BiDi (`unicode-bidi`), OpenType shaping (`harfrust`), rasterization & cache (`fontdue`).
- `userlib/` — User-space syscall wrappers, runtime entry, heap, and `arch/x86_64`.
- `fslib/` — Chunked/offset client library for `cowfs`.
- `user/` — System services (`init`, `pci-bus`, `virtio-blk`, `cowfs`, `display`, `input`, `compositor`, `portal`, `pkgmgr`, `os-panel`, `wasm-host`).
- `app-sdk/`, `apps/` — Guest WASM SDK and sample apps (`music-mock`, `text-editor`, `rogue-app`).
- `xtask/` — Host build, signing, GPT+FAT32+`pkgstore` packager, and QEMU runner.

## Dependencies & Licensing

- **Project code:** Apache License 2.0 (`LICENSE`).
- **Direct external crates:**
  - `uefi =0.42.0` (`MIT OR Apache-2.0`, `boot/` only)
  - `ed25519-compact =2.6.1` (`MIT`, zero transitive deps)
  - `wasmi =2.0.6` (`MIT OR Apache-2.0`)
  - `unicode-bidi =0.3.18` (`MIT OR Apache-2.0`)
  - `harfrust =0.16.2` (`MIT`, `Unicode-3.0` data; pulls `read-fonts =0.47.0`, `font-types =0.12.7`, `once_cell =1.21.4`, `spin =0.12.3`, `stable_deref_trait =1.2.1`, `yoke =0.8.4`, `zerofrom =0.1.8`, and build-time proc-macros `bytemuck_derive`, `synstructure`, `yoke-derive`, `zerofrom-derive`)
  - `fontdue =0.9.5` (`MIT OR Apache-2.0 OR Zlib`; still pulls `ttf-parser =0.25.1`)
- **Bundled font:** `Vazirmatn-Regular.ttf` v33.003 (`SIL Open Font License 1.1`; Latin glyphs from Roboto, `Apache-2.0`).

## Known Limitations

- Single-core (`-smp 1`) in QEMU PoC; SMP and AArch64 HAL backends are planned.
- `pkgmgr` and `wasm-host` keep the `app.wasm <= 65,472 B` single-module limit validated by P0-4.
- `fontdue =0.9.5` still uses `ttf-parser` internally for glyph rasterization.

## Build, Test & Run

```bash
rustup target add --toolchain nightly wasm32-unknown-unknown
cargo test --workspace
cargo xtask package --release --p0-tests --demo-scenario
cargo xtask run-existing --release --headless --1080p
cargo xtask run-existing --release --headless --1440p
cargo xtask format-disk --release
cargo xtask run-existing --release
```

---

# سیستم‌عامل MyOS

سیستم‌عامل مینیمال، ریزکرنل و ۶۴ بیتی نوشته‌شده از صفر با زبان Rust (`no_std`) با بوت انحصاری UEFI.

## هدف و اصول طراحی

- طراحی سبک، سریع و قطعی مناسب برای سخت‌افزارهای ۱۰ تا ۱۵ ساله `x86_64`.
- بوت انحصاری UEFI با حفاظت سخت‌گیرانه W^X و جداسازی مبتنی بر capability.
- برنامه‌های WebAssembly خودکفا و ایزوله (`wasm32-unknown-unknown`)؛ دسترسی مؤثر برابر با `declared & user_granted` است و قابلیت‌های ردشده از قابلیت‌های ناموجود غیرقابل‌تشخیص هستند.
- حذف بدون ردپا (Zero-trace) و دسکتاپ پیش‌فرض خالی فقط با پنل مدیریت سیستم‌عامل (`os-panel`).
- پشتیبانی درجه یک از زبان فارسی (RTL، ISIRI 9147، نیم‌فاصله ZWNJ) و انگلیسی (LTR).
- جداسازی کامل کدهای وابسته به معماری در ماژول‌های `arch/` در `boot/`، `kernel/`، `userlib/` و `user/display/`.

## وضعیت قابلیت‌ها

### پیاده‌سازی و تأییدشده (`v0.1.0` تا `v0.6.0`)
- **فازهای ۱ تا ۵ (`v0.1.0` تا `v0.5.0`):** بوت‌لودر UEFI، ریزکرنل با IPC همگام و capability، درایور `virtio-blk`، فایل‌سیستم `cowfs` مبتنی بر BLAKE2b-256، دسکتاپ شبکه‌ای با SSE2، تایپ فارسی/انگلیسی، قالب بسته امضاشده `.pkg` (`MYOSPKG1` با Ed25519)، میزبان WASM (`wasmi =2.0.6`)، `pkgmgr`، `portal` و `os-panel`.
- **تکمیل امنیتی P0 و اصلاحات P1 (`v0.6.0`):**
  - **P0-1 تا P0-6:** بافرهای SHM خصوصی به‌ازای هر کلاینت/volume، `PROC_KILL (24)` و badgeهای generation-tagged، جداسازی کامل `portal::BADGE_APPROVER`، تأیید انحصاری کلید عمومی `pkgmgr` و ذخیره کپی نصب‌شده در `code_vol_id`، عدم فرمت خودکار پارتیشن خراب در `cowfs` (حالت امن فقط‌خواندنی)، و مسدودسازی fullscreen/focus-steal بدون کنش کاربر.
  - **P1-7:** دسکتاپ تولیدی خالی فقط با `os-panel`، جداسازی سناریوی دمو پشت feature `--demo-scenario` و بررسی `denied_host_calls=6` در CI برای `org.myos.rogue`.
  - **P1-8 و P1-9:** رجیستری پویای ۶۴ برنامه، ۲۵۶ volume در `cowfs`، پارتیشن فقط‌خواندنی `pkgstore` (حذف کامل `.pkg` از `initramfs`)، صفحه رضایت مجوزها با دلیل هر مجوز، ویرایش زنده مجوزها، تغییر شبکه و چیدمان کیبورد از `os-panel`.
  - **P1-10:** نوتیفیکیشن‌ها و تایمرهای کرنل با حذف polling (`100.0%` idle / `0.0%` busy در تست ۱ ثانیه‌ای دسکتاپ).
  - **P1-11:** خواندن/نوشتن chunked و مبتنی بر offset در `cowfs` و `fslib` (`WRITE_AT`/`READ_AT`/`FILE_SIZE` و `truncate`) برای فایل‌های بزرگ‌تر از ۶۴ KiB.
  - **P1-12:** افزایش `MAX_CLIENTS` به **۳۲**، سطوح دقیقاً به‌اندازه نیاز با آزادسازی هنگام حذف/تغییر اندازه، تخصیص پویای backbuffer برای رزولوشن‌های بالای `1920x1080` (تأییدشده در `2560x1440`) بدون `assert`، و اصلاح `rights::DERIVE` برای نوتیفیکیشن کلاینت‌ها.
  - **P1-13:** ذخیره فوری `text-editor` پس از `Backspace` (حتی فایل خالی)، افزایش بافر به `4096 B`، پشتیبانی از `\n` و `\t`، تغییر سوئیچ فوکوس compositor به `Alt+Tab` تا `Tab` ساده به برنامه‌ها برسد و ردیابی `Alt` در `virtio-input`.
  - **P1-14:** جایگزینی `rustybuzz =0.20.1` (`RUSTSEC-2026-0206`) با **`harfrust =0.16.2`** (`#![forbid(unsafe_code)]` و ویژگی `wasm` خاموش برای امنیت در برابر فونت‌های غیرقابل‌اعتماد).
  - **P1-15:** انتقال کدهای خام `x86_64` از `userlib/src/lib.rs` و `user/display/src/simd.rs` به ماژول‌های `arch/x86_64.rs` (همراه با fallback پرتابل `scalar` در `display`).

### اعداد اندازه‌گیری‌شده در `v0.6.0`
- تست‌های واحد هاست: **`18/18` پاس شده**.
- ایمیج تولیدی تمیز (`1280x800`): `init` `27,640 B`، `initramfs.img` `4,317,568 B` (۱۲ ورودی، بدون `.pkg`)، backbuffer `1,000` صفحه (`4,000 KiB`)، نرخ blit تمام‌صفحه SSE2 روی QEMU TCG حدود `141 FPS` در `1280x800`، `70 FPS` در `1920x1080` و `37 FPS` در `2560x1440`.
- مصرف CPU دسکتاپ بیکار (`1s`, `1920x1080`): **`0.0%` مشغول (`100.0%` بیکار)**.

### برنامه‌ریزی‌شده (پس از `v0.6.0`)
- بازطراحی ظاهری UI، جایگزینی `wasmi` با موتور AOT/JIT، پشتیبانی `XSAVE` (AVX2) و PAT Write-Combining در کرنل، درایور `virtio-gpu`، SMP و بک‌اند `AArch64`.

## مجوزها و محدودیت‌های شناخته‌شده

- کد پروژه: Apache License 2.0 (`LICENSE`).
- فونت همراه‌شده: `Vazirmatn-Regular.ttf` v33.003 (`SIL OFL 1.1`).
- محدودیت‌های فعلی: اجرای تک‌هسته‌ای (`-smp 1`)، سقف `app.wasm <= 65,472 B` در `pkgmgr`/`wasm-host` (تست‌شده در P0-4) و وابستگی داخلی `fontdue` به `ttf-parser`.

## ساخت، تست و اجرا

```bash
rustup target add --toolchain nightly wasm32-unknown-unknown
cargo test --workspace
cargo xtask package --release --p0-tests --demo-scenario
cargo xtask run-existing --release --headless --1080p
cargo xtask run-existing --release --headless --1440p
cargo xtask format-disk --release
cargo xtask run-existing --release
```
