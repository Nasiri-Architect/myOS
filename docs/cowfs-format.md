# `cowfs` v1 On-Disk Format and Consistency Design

## 1. Overview

`cowfs` is a minimalist, zero-journal, copy-on-write (CoW), content-addressed filesystem whose primary abstraction is an isolated **per-app volume** with a hard byte quota.

- **Block size:** `4096` bytes (`BLOCK_SIZE = 4096`, 8 × 512-byte sectors).
- **Content hash:** **BLAKE2b-256** (RFC 7693), selected for native 64-bit word throughput on x86_64 and AArch64, zero lookup tables, and strong collision resistance in ~90 lines of pure `no_std` Rust.
- **Byte order:** Little-endian for all integer fields.
- **Partition discovery:** GPT Partition Type GUID `4D594F53-434F-5746-5330-303030303031` (`MyOS Data`).

## 2. Physical Layout

| Block(s) | Purpose |
|----------|---------|
| `0` | Superblock Slot A (even `generation` numbers) |
| `1` | Superblock Slot B (odd `generation` numbers) |
| `2 .. total_blocks` | Unified CoW pool for data blocks, volume roots, file maps, volume table, hash index, and allocation bitmap |

## 3. Superblock (4096 bytes)

| Offset | Size | Field |
|--------|------|-------|
| `0` | 8 | `magic = "MYOSCFS1"` |
| `8` | 4 | `version = 1` |
| `12` | 4 | `block_size = 4096` |
| `16` | 8 | `generation` (monotonic commit counter) |
| `24` | 8 | `total_blocks` (`16 ..= 32768`) |
| `32` | 8 | `alloc_bitmap_block` |
| `40` | 8 | `vol_table_block` |
| `48` | 8 | `next_vol_id` |
| `56` | 8 | `next_token` (base for unforgeable volume capability badges) |
| `64` | 64 | `hash_index_blocks[8]` (8 × `u64`, 680 entries total) |
| `4064` | 32 | `checksum` = `BLAKE2b-256(superblock[0..4064])` |

On mount, both slots `0` and `1` are read and verified; the valid slot with the highest `generation` wins.

## 4. Metadata Blocks

- **Allocation Bitmap (`1` block):** 1 bit per block (`1` = allocated, `0` = free). Blocks `0` and `1` are permanently `1`. Supports up to 32,768 blocks (128 MiB) in a single 4 KiB page.
- **Volume Table (`1` block, 64 entries × 64 bytes):**
  `vol_id (u64)`, `quota_bytes (u64)`, `used_bytes (u64)`, `active_root_block (u64)`, `snapshot_root_block (u64)`, `token (u64)`, `reserved ([u64; 2])`.
  An unused or deleted slot is strictly 64 zero bytes.
- **Content-Address Hash Index (`8` blocks, 85 entries × 48 bytes per block = 680 entries):**
  `hash ([u8; 32])`, `block_id (u64)`, `refcount (u32)`, `flags (u32: 0=empty, 1=occupied)`.
- **Volume Root (`1` block):**
  Header (64 B): `magic = "CVOLROOT"`, `vol_id (u64)`, `file_count (u32)`.
  Followed by 63 × 64-byte `FileEntry` records: `name ([u8; 32])`, `size (u64)`, `map_block (u64)`, `block_count (u32)`, `pad (u32)`.
- **File Block Map (`1` block):** up to `512` × `u64` content-addressed block IDs (max 2 MiB per file in PoC).

## 5. Atomic Commit Protocol (Zero Journal)

1. All new data blocks and mutated CoW metadata (`VolumeRoot`, `map_block`, `vol_table`, `hash_index[0..8]`, `alloc_bitmap`) are written only into blocks that are `0` in **both** `alloc_bitmap` and `prev_live_bitmap`.
2. **Flush Barrier 1** (`VIRTIO_BLK_T_FLUSH`): guarantees every referenced block is durable before updating the root.
3. Write the inactive superblock slot (`generation & 1`) with its BLAKE2b-256 checksum.
4. **Flush Barrier 2** (`VIRTIO_BLK_T_FLUSH`): guarantees the new superblock is durable.
5. Promote `prev_live_bitmap = alloc_bitmap` in RAM so blocks freed in this transaction may safely be reused in the next commit.

If power fails at any point before step 4 completes, the previous superblock remains intact with a valid checksum and zero overwritten referenced blocks.

## 6. Per-App Isolation, Zero-Trace Delete & Deterministic Long-Term GC

- **Namespace Isolation:** `cowfs` multiplexes admin and volume calls on one endpoint. Admin holds `badge == 0`; `open_volume` derives an unforgeable capability badged with the volume's non-zero `token`. Flat filenames forbid `/`, `\`, `.`, `..`, and control bytes, making cross-volume traversal impossible.
- **Snapshots & Rollback:** `snapshot` clones the volume root and file map blocks and increments data block refcounts. `rollback` frees the active tree (decrementing data refcounts) and promotes `snapshot_root_block`.
- **Zero-Trace Volume Deletion:** `delete_volume` traverses both `active_root_block` and `snapshot_root_block`, decrements content-addressed refcounts, **overwrites exclusively owned data blocks, map blocks, and root blocks with zeroes**, clears the `VolumeEntry` to 64 zero bytes, and commits atomically.
- **Bounded Performance Over Years:**
  - **Zero tombstones:** hash-index deletions use **backward-shift deletion**, so linear-probe chains never accumulate dead markers or degrade over years of churn.
  - **Fixed RAM & metadata footprint:** zero journal growth, zero unbounded caches, constant per-commit flush count (exactly 2 barriers).
  - **Deferred reuse without compaction stalls:** freed blocks become immediately eligible after the commit's second flush barrier, eliminating background GC storms.

## 7. Power-Loss Test Procedure

1. Run a fresh build and start looping writes in QEMU, killing QEMU randomly with `SIGKILL` (`kill -9`):
   ```bash
   cargo xtask format-disk --release
   for i in $(seq 1 5); do
     timeout -s KILL "$(( (RANDOM % 3) + 1 ))s" cargo xtask run-existing --release --headless || true
     timeout 25s cargo xtask run-existing --release --headless | grep -E "Mounted|PASS|Corrupt"
   done
   ```
2. Automated unit-level simulation is also included in `cowfs-core`: `power_loss_mid_commit_mounts_previous_consistent_state` cuts off writes mid-transaction and asserts clean recovery of the previously committed generation.
