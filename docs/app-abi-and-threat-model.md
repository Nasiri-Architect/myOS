# MyOS App ABI, `.pkg` Manifest Schema & Threat Model (Phase 5 — v0.5.0)

## 1. Signed `.pkg` Binary Format (`MYOSPKG1`)

A compact canonical binary format is chosen over TOML so the `no_std` package manager
needs zero text parser or `serde` dependencies and verifies the exact canonical bytes
covered by the Ed25519 signature (`ed25519-compact =2.6.1`, zero transitive deps).

| Offset | Size | Field |
|--------|------|-------|
| `0` | 8 | `magic = "MYOSPKG1"` |
| `8` | 4 | `version = 1` (`u32`, LE) |
| `12` | 4 | `payload_len` (`u32`, LE) |
| `16` | 32 | `signer_pubkey` (user's own Ed25519 public key; no central CA) |
| `48` | 64 | `ed25519_sig` over `archive[112..112 + payload_len]` |
| `112` | `payload_len` | Manifest header + strings + permission table + WASM bytes + bundled asset/font bytes |

### Manifest Schema
- `id`: unique UTF-8 app identifier (e.g. `org.myos.editor`).
- `version`: SemVer string.
- `entry`: exported initialization symbol (e.g. `app_init`).
- `quota_bytes`: hard per-app `cowfs` volume quota enforced by the filesystem.
- `min_cols/min_rows`, `max_cols/max_rows`, `pref_cols/pref_rows`: grid placement hints (apps themselves never see grid coordinates or margins).
- `allow_fullscreen`: boolean flag.
- `permissions[]`: up to 8 entries of `(bit: u32, reason: UTF-8 string)` where bits are:
  `STORAGE (0)`, `PORTAL (1)`, `TEXT (2)`, `INPUT (3)`, `TIME (4)`, `LOG (5)`.

## 2. WASM App ABI (`myos` import module)

Every app runs in its **own Ring-3 `wasm-host` process** powered by `wasmi =2.0.6`
(`no_std` + `alloc`, bytecode validation enabled, deterministic **fuel metering**).

| Host Function | Required Permission | Behavior when Absent/Denied |
|---------------|---------------------|-----------------------------|
| `surface_width()`, `surface_height()` | (surface cap) | Returns `0` |
| `surface_fill_rect(x, y, w, h, rgb)` | (surface cap) | Clamps strictly to app `W x H` |
| `surface_commit(x, y, w, h)` | (surface cap) | Notifies compositor |
| `poll_event(out_ptr)` | `INPUT` (for keys/mouse) | Resize delivered; input events suppressed invisibly |
| `text_draw(x, y, w, px, rgb, rtl, ptr, len)` | `TEXT` | Returns `ERR_UNSUPPORTED (-1)` |
| `fs_write(name, data)` / `fs_read(name, out)` | `STORAGE` | Returns `ERR_UNSUPPORTED (-1)` |
| `portal_export` / `portal_import` | `PORTAL` | Returns `ERR_UNSUPPORTED (-1)` |
| `time_ticks()` | `TIME` | Returns `ERR_UNSUPPORTED (-1)` |
| `log_write(ptr, len)` | `LOG` | Returns `ERR_UNSUPPORTED (-1)` |

**Indistinguishable Denial Invariant:** The runtime never emits `"Permission denied"`.
An ungranted capability produces the exact same `ERR_UNSUPPORTED (-1)` code as an
unimplemented or nonexistent feature, and the underlying IPC/SHM kernel capabilities are
**not even inserted** into the `wasm-host` process's `CSpace`.

## 3. Threat Model & Enforcement Boundaries

| Threat | Mitigation |
|--------|------------|
| Malicious / tampered `.pkg` | Ed25519 signature over canonical payload verified against user's local public key before unpacking or execution |
| Over-privileged app | Effective permissions = `declared_in_manifest & user_granted`; user may deny any permission at install or runtime |
| Cross-volume data theft | `wasm-host` receives at most its own badged `cowfs` volume endpoint; flat filenames forbid `/`, `\`, `..`; no global filesystem namespace |
| Global input snooping | Compositor delivers keystrokes/clicks only to the focused client's capability |
| Infinite loop / CPU DoS | Kernel preemptive timer + `wasmi` per-tick fuel cap halts runaway WASM bytecode |
| App crash / trap | WASM trap or `wasm-host` fault terminates only that single process; compositor reclaims its grid slot |
| Inter-app exfiltration | File transfer occurs only through the user-mediated `portal` service after explicit approval |
| Uninstall residue | `pkgmgr` terminates process, deletes app entry from registry volume (`vol 1`), calls `cowfs::delete_volume` (zeroing exclusive blocks), and prints `scan_stats` diff proving zero residue |

## 4. AOT/JIT Replacement Seam (Design Only)

All `wasmi` calls live inside `user/wasm-host/src/main.rs`. Replacing the interpreter later
with an AOT compiler (e.g., Cranelift/Wasmtime-style ahead-of-time native `.elf`/`.code`
module signed at install time) keeps `.pkg`, `app-sdk`, `pkgmgr`, `portal`, `cowfs`, and
`compositor` unchanged; only `wasm-host` swaps its execution engine behind the same
host-function table and per-process capability boundary.
