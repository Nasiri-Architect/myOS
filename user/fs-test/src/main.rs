// user/fs-test/src/main.rs
#![no_std]
#![no_main]

//! Phase 3 end-to-end verification service for `cowfs` over `virtio-blk`.

use fslib::{
    create_volume, delete_volume, open_volume, read_file, rollback, scan_stats, snapshot, usage,
    write_file,
};
use userlib::{CAP_NONE, cap_drop, fs, ipc_call, mem_map, rights, uprintln, user_entry};

const SLOT_SELF: u32 = 0;
const SLOT_ADMIN: u32 = 1;
const SLOT_SHM: u32 = 2;
const SLOT_VOL1: u32 = 3;
const SLOT_VOL2: u32 = 4;

const PERSIST_MSG: &[u8] = b"MyOS-CoWFS-Persisted-OK";

fn fs_test_main(_arg0: u64) -> i64 {
    assert_eq!(
        mem_map(SLOT_SELF, SLOT_SHM, fs::FS_SHM_VA, rights::READ | rights::WRITE),
        0
    );

    let mut read_buf = [0u8; 4096];

    // Check if volume 1 already exists from a previous boot (reboot or power-loss recovery).
    let need_write_persist = if open_volume(SLOT_ADMIN, 1, SLOT_VOL1).is_ok() {
        match read_file(SLOT_VOL1, fs::FS_SHM_VA, "persist.txt", &mut read_buf) {
            Ok(got) => {
                if &read_buf[..got] == PERSIST_MSG {
                    uprintln!("[fs-test] Surviving volume 1 data verified across reboot: PASS");
                } else {
                    uprintln!("[fs-test] FAIL: unexpected data in persist.txt");
                    return -1;
                }
                assert_eq!(
                    open_volume(SLOT_ADMIN, 2, SLOT_VOL2),
                    Err(fs::FS_ERR_NOT_FOUND)
                );
                let stats = scan_stats(SLOT_ADMIN).expect("scan_stats");
                uprintln!(
                    "[fs-test] Post-reboot stats: vols={}, alloc_blks={}, hash_entries={}",
                    stats.volume_count,
                    stats.allocated_blocks,
                    stats.hash_entries
                );
                uprintln!("[fs-test] PERSISTENCE TEST (REBOOT): PASS");
                return 0;
            }
            Err(fs::FS_ERR_NOT_FOUND) => {
                // Power was cut cleanly between `create_volume(1)` and `write_file("persist.txt")`.
                uprintln!(
                    "[fs-test] Power-loss recovery: vol1 intact without persist.txt; resuming tests"
                );
                true
            }
            Err(e) => {
                uprintln!("[fs-test] FAIL: unexpected read error after reboot: {e}");
                return -1;
            }
        }
    } else {
        let v1 = create_volume(SLOT_ADMIN, 32 * 1024).expect("create vol1");
        assert_eq!(v1, 1);
        open_volume(SLOT_ADMIN, v1, SLOT_VOL1).expect("open vol1");
        true
    };

    if need_write_persist {
        write_file(SLOT_VOL1, fs::FS_SHM_VA, "persist.txt", PERSIST_MSG)
            .expect("write persist.txt");
    }

    // Remove leftover temporary volume if a prior killed run stopped before deleting it.
    let _ = delete_volume(SLOT_ADMIN, 2);

    let baseline = scan_stats(SLOT_ADMIN).expect("baseline stats");
    uprintln!(
        "[fs-test] Baseline after vol1: vols={}, alloc_blks={}, hash_entries={}",
        baseline.volume_count,
        baseline.allocated_blocks,
        baseline.hash_entries
    );

    // 1. Create second volume with tight 8 KiB quota and write/read verify.
    let v2 = create_volume(SLOT_ADMIN, 8 * 1024).expect("create vol2");
    open_volume(SLOT_ADMIN, v2, SLOT_VOL2).expect("open vol2");
    write_file(SLOT_VOL2, fs::FS_SHM_VA, "secret.txt", b"app2-v1-secret").expect("write v2");
    let n = read_file(SLOT_VOL2, fs::FS_SHM_VA, "secret.txt", &mut read_buf).expect("read v2");
    assert_eq!(&read_buf[..n], b"app2-v1-secret");
    uprintln!("[fs-test] Write/read verify: PASS");

    // 2. Enforce hard byte quota cleanly (> 8 KiB rejected).
    let oversized = [0x5Au8; 9000];
    let q_err = write_file(SLOT_VOL2, fs::FS_SHM_VA, "too_big.bin", &oversized);
    assert_eq!(q_err, Err(fs::FS_ERR_QUOTA));
    let u = usage(SLOT_VOL2).expect("usage");
    uprintln!(
        "[fs-test] Quota enforcement (used={}/{} B, rejected 9000 B): PASS",
        u.used_bytes,
        u.quota_bytes
    );

    // 3. Cross-volume access and path-escape isolation.
    assert_eq!(
        read_file(SLOT_VOL1, fs::FS_SHM_VA, "secret.txt", &mut read_buf),
        Err(fs::FS_ERR_NOT_FOUND)
    );
    assert_eq!(
        read_file(SLOT_VOL1, fs::FS_SHM_VA, "../secret.txt", &mut read_buf),
        Err(fs::FS_ERR_INVALID_PATH)
    );
    let forged = ipc_call(SLOT_VOL1, fs::LABEL_DELETE_VOL, 1, 0, 0, CAP_NONE, CAP_NONE)
        .expect("forged ipc reply");
    assert_ne!(forged.label, fs::FS_OK);
    uprintln!("[fs-test] Cross-volume, path-escape, and forged-admin isolation: PASS");

    // 4. Snapshot + overwrite + rollback verification.
    snapshot(SLOT_VOL2).expect("snapshot v2");
    write_file(SLOT_VOL2, fs::FS_SHM_VA, "secret.txt", b"app2-v2-mutated").expect("overwrite v2");
    let n2 = read_file(SLOT_VOL2, fs::FS_SHM_VA, "secret.txt", &mut read_buf).expect("read v2-2");
    assert_eq!(&read_buf[..n2], b"app2-v2-mutated");
    rollback(SLOT_VOL2).expect("rollback v2");
    let n3 = read_file(SLOT_VOL2, fs::FS_SHM_VA, "secret.txt", &mut read_buf).expect("read rolled");
    assert_eq!(&read_buf[..n3], b"app2-v1-secret");
    uprintln!("[fs-test] Snapshot and rollback: PASS");

    // 5. Delete volume 2 and prove exact zero leaked blocks/hash entries/volume metadata.
    let _ = cap_drop(SLOT_VOL2);
    delete_volume(SLOT_ADMIN, v2).expect("delete vol2");
    assert_eq!(open_volume(SLOT_ADMIN, v2, SLOT_VOL2), Err(fs::FS_ERR_NOT_FOUND));
    let after = scan_stats(SLOT_ADMIN).expect("after stats");
    uprintln!(
        "[fs-test] After delete vol2: vols={}, alloc_blks={}, hash_entries={}",
        after.volume_count,
        after.allocated_blocks,
        after.hash_entries
    );
    assert_eq!(after.volume_count, baseline.volume_count);
    assert_eq!(after.allocated_blocks, baseline.allocated_blocks);
    assert_eq!(after.hash_entries, baseline.hash_entries);
    uprintln!("[fs-test] Zero-trace volume delete (exact block/hash match): PASS");

    let n4 = read_file(SLOT_VOL1, fs::FS_SHM_VA, "persist.txt", &mut read_buf).expect("read v1");
    assert_eq!(&read_buf[..n4], PERSIST_MSG);
    uprintln!("[fs-test] ALL PHASE 3 TESTS: PASS");
    0
}

user_entry!(fs_test_main);
