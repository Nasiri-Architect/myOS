# MyOS Microkernel Design (Phase 2 — v0.2.0)

## 1. Virtual Address Space Layout (x86_64)

| Range | Purpose | Access |
|-------|---------|--------|
| `0x0000_0000_0000_0000 .. 0x0000_0000_0000_1000` | Unmapped null guard page | Fault (`#PF`) |
| `0x0000_0000_0040_0000 ..` | User ELF segments (`R E`, `R`, `RW` W^X) | Ring 3 |
| `0x0000_0000_4000_0000 ..` | Shared memory / IPC-mapped objects | Ring 3 (per-cap) |
| `0x0000_0000_7FFF_7000 .. 0x0000_0000_7FFF_F000` | User main stack (32 KiB, unmapped guard below) | Ring 3 RW+NX |
| `0xFFFF_8000_0000_0000 ..` | HHDM direct map (`PML4[256]`, skips `Reserved`/`MMIO`) | Ring 0 RW+NX |
| `0xFFFF_C000_0000_0000 ..` | Linear GOP framebuffer (`PML4[384]`, write-through) | Ring 0 RW+NX |
| `0xFFFF_D000_0000_0000 ..` | Kernel heap (`PML4[416]`, 4 MiB mapped) | Ring 0 RW+NX |
| `0xFFFF_E000_0000_0000 ..` | Kernel MMIO (`PML4[448]`: LAPIC + IOAPIC, uncached) | Ring 0 RW+NX |
| `0xFFFF_F000_0000_0000 ..` | Per-thread kernel stacks (`PML4[480]`, guard below each) | Ring 0 RW+NX |
| `0xFFFF_FFFF_8000_0000 ..` | Kernel ELF image (strict 4 KiB W^X segments) | Ring 0 |

The bootloader's temporary lower-half identity map is discarded immediately when the kernel installs its master `PML4`.

## 2. Object Model & Capability System

Every process owns an isolated 64-slot capability space (`CSpace`) indexed strictly by small integers (`0..64`). There are no global object IDs, PID enumeration syscalls, or ambient discovery mechanisms.

### Kernel Objects
- **Endpoint**: Synchronous rendezvous IPC channel holding `send_queue` and `recv_queue`.
- **Memory**: Reference-counted (`Arc`) list of 4 KiB physical frames backed by the frame allocator.
- **Irq**: Hardware GSI line with pending flag and waiter queue; masked on delivery until `IRQ_ACK`.
- **IoPort / Mmio**: Architectural permission tokens prepared for Phase 3 user-space drivers.
- **Process / Thread**: Handles to address spaces and execution contexts.

### Rights Bitmask
`READ (0)`, `WRITE (1)`, `EXECUTE (2)`, `SEND (3)`, `RECV (4)`, `MAP (5)`, `GRANT (6)`, `DERIVE (7)`, `REVOKE (8)`, `IRQ_WAIT (9)`, `IRQ_ACK (10)`, `MANAGE (11)`.

### Derivation, Badges & Revocation
- `CAP_DERIVE` and `CAP_GRANT` enforce strict subset narrowing (`(new_rights & !src.rights) == 0`).
- Once a capability carries a non-zero `badge`, derived children preserve that badge immutably so servers can authenticate callers without trusting payload bytes.
- Every derived or IPC-transferred capability records its `parent_id` in `CAP_REGISTRY`.
- `CAP_REVOKE` performs a breadth-first traversal of the derivation tree, clears every descendant slot across all owning processes, and unmaps any memory mappings bound to revoked capability node IDs.

## 3. Synchronous Rendezvous IPC Semantics

- Small messages fit purely in CPU registers: `label`, `w0`, `w1`, `w2`, plus an optional capability slot transfer (`send_cap` / `recv_cap`, with `CAP_NONE = u32::MAX`).
- `IPC_SEND`: rendezvous immediately if a receiver is waiting (with direct handoff); otherwise blocks sender on `send_queue`.
- `IPC_RECV`: consumes a queued sender or blocks on `recv_queue`. Receives sender's unforgeable endpoint `badge` and optional transferred capability.
- `IPC_CALL`: atomic send + block in `BlockedReply`. Records a one-shot implicit `reply_to` target on the server thread (unforgeable, cleared on reply or exit).
- `IPC_REPLY`: delivers response registers and optional capability directly to `reply_to` with immediate handoff back to the caller.
- If a server exits or faults while holding `reply_to`, the kernel wakes the waiting caller with `SysError::PeerExited`.

## 4. Syscall ABI (`x86_64` `syscall`/`sysretq`)

- `rax`: syscall number on entry; `0` (success) or negative `SysError` on return.
- Arguments: `rdi` (arg0), `rsi` (arg1), `rdx` (arg2), `r10` (arg3), `r8` (arg4), `r9` (arg5).
- Return values: `rdi` (r0), `rsi` (r1), `rdx` (r2), `r10` (r3), `r8` (r4), `r9` (r5).
- `rcx` and `r11` are clobbered by `syscall`. `FMASK = 0x47700` masks `IF, TF, DF, IOPL, NT, AC` on entry. Kernel enforces `user_rip < USER_SPACE_MAX` and forces `IF=1, IOPL=0` before `sysretq`.
- Future AArch64 mapping: `x8` = syscall number, `x0..x5` = arguments and return values, `svc #0`.

| Num | Name | Inputs | Outputs |
|-----|------|--------|---------|
| 0 | `DEBUG_LOG` | `ptr, len` | status |
| 1 | `YIELD` | - | status |
| 2 | `THREAD_EXIT` | `code` | does not return |
| 3 | `THREAD_CREATE` | `proc_slot, entry, stack_top, arg0, prio` | `r0=tid` |
| 4 | `IPC_SEND` | `ep, label, w0, w1, w2, pack(send_cap, _)` | status |
| 5 | `IPC_RECV` | `ep, recv_cap` | `label, w0, w1, w2, badge, xferred` |
| 6 | `IPC_CALL` | `ep, label, w0, w1, w2, pack(send_cap, recv_cap)` | `label, w0, w1, w2, badge, xferred` |
| 7 | `IPC_REPLY` | `label, w0, w1, w2, 0, send_cap` | status |
| 8 | `CAP_DERIVE` | `src, new_rights, badge, dst` | status |
| 9 | `CAP_GRANT` | `proc_slot, src, dst, rights, badge` | status |
| 10 | `CAP_REVOKE` | `slot` | status |
| 11 | `CAP_DROP` | `slot` | status |
| 12 | `MEM_CREATE` | `pages, dst` | status |
| 13 | `MEM_MAP` | `proc_slot, mem_slot, vaddr, rights` | status |
| 14 | `MEM_UNMAP` | `proc_slot, vaddr` | status |
| 15 | `IRQ_WAIT` | `irq_slot` | status |
| 16 | `IRQ_ACK` | `irq_slot` | status |
| 17 | `PROC_SPAWN` | `self_slot, elf_mem_slot, quota, dst_proc, child_self_rights` | `r0=entry, r1=stack_top` |
| 18 | `EP_CREATE` | `dst` | status |

## 5. Initramfs Format (`MYOSINIT`)

Fixed little-endian header (16 bytes): `magic: [u8; 8] = "MYOSINIT"`, `entry_count: u32`, `_reserved: u32`.
Followed by `entry_count` entries (48 bytes each): `name: [u8; 32]` (NUL-padded UTF-8), `offset: u64`, `size: u64`.
Payloads follow at 8-byte-aligned offsets.

## 6. Architecture HAL Seam

- `kernel/src/arch/mod.rs` defines `Architecture`, `SerialPort`, and `PageFlags`.
- `kernel/src/arch/x86_64/` isolates `gdt.rs`, `idt.rs`, `paging.rs`, `apic.rs`, `syscall.rs`, `context.rs`, and `serial.rs`.
- AArch64 will implement the same module interface using `TTBR0/TTBR1`, `VBAR_EL1`, `GICv2/v3`, `SVC`/`ERET`, `TPIDR_EL1`, and `CNTVCT_EL0`.
