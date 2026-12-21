// user/client/src/main.rs
#![no_std]
#![no_main]

use userlib::{CAP_NONE, demo, ipc_call, rdtsc, uprintln, user_entry};

const BENCH_ITERS: u64 = 1000;

fn client_main(_arg0: u64) -> i64 {
    let payload = b"hello-shm-ipc";
    // SAFETY: `init` mapped the shared-memory page RW at `SHM_VIRT_ADDR`.
    unsafe {
        let shm = core::slice::from_raw_parts_mut(demo::SHM_VIRT_ADDR as *mut u8, payload.len());
        shm.copy_from_slice(payload);
    }

    let expected_sum: u64 = payload.iter().map(|&b| u64::from(b)).sum();
    let reply = ipc_call(
        demo::SVC_SLOT_EP,
        demo::LABEL_ECHO,
        0xCAFE,
        payload.len() as u64,
        0,
        CAP_NONE,
        CAP_NONE,
    )
    .expect("echo ipc_call failed");
    assert_eq!(reply.label, demo::LABEL_ECHO_REPLY);
    assert_eq!(reply.w0, 0xCAFE ^ 0xFFFF);
    assert_eq!(reply.w2, expected_sum);
    uprintln!("[client] IPC echo OK (w0={:#x}, shm_sum={})", reply.w0, reply.w2);

    // Capability transfer test over synchronous IPC.
    // SAFETY: `init` mapped `XFER_VIRT_ADDR` writable for `client`.
    unsafe {
        core::ptr::write_volatile(demo::XFER_VIRT_ADDR as *mut u64, demo::XFER_MAGIC);
    }
    let xfer_reply = ipc_call(
        demo::SVC_SLOT_EP,
        demo::LABEL_XFER_MEM,
        0,
        0,
        0,
        demo::SVC_SLOT_XFER,
        CAP_NONE,
    )
    .expect("xfer ipc_call failed");
    assert_eq!(xfer_reply.w0, demo::XFER_MAGIC);
    uprintln!("[client] IPC capability transfer OK (magic={:#x})", xfer_reply.w0);

    // Synchronous IPC round-trip latency measurement via RDTSC.
    let start = rdtsc();
    for i in 0..BENCH_ITERS {
        let r = ipc_call(demo::SVC_SLOT_EP, demo::LABEL_BENCH, i, 0, 0, CAP_NONE, CAP_NONE)
            .expect("bench ipc_call failed");
        assert_eq!(r.w0, i + 1);
    }
    let end = rdtsc();
    let total = end.saturating_sub(start);
    let avg = total / BENCH_ITERS;
    uprintln!(
        "[client] IPC round-trip: {BENCH_ITERS} calls, total={total} cycles, avg={avg} cycles/call"
    );

    let _ = ipc_call(demo::SVC_SLOT_EP, demo::LABEL_SHUTDOWN, 0, 0, 0, CAP_NONE, CAP_NONE);
    0
}

user_entry!(client_main);
