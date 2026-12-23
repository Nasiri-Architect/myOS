// kernel/src/notify.rs
//! Lightweight kernel notification bitmasks and Weak-keyed timers (P1-10).
//!
//! Each `Notification` object supports at most one active timer entry keyed by its
//! allocation address, preventing unbounded timer growth and auto-pruning dead objects.

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

use crate::arch::Architecture;
use crate::arch::target::Arch;
use crate::sync::SpinLock;
use crate::task::{self, Tid};

pub struct NotificationState {
    pub bits: u64,
    pub waiter: Option<Tid>,
}

impl NotificationState {
    pub const fn new() -> Self {
        Self {
            bits: 0,
            waiter: None,
        }
    }
}

struct TimerEntry {
    key: usize,
    target: Weak<SpinLock<NotificationState>>,
    bits: u64,
    deadline_tick: u64,
    period_ticks: u64,
}

static TIMERS: SpinLock<Vec<TimerEntry>> = SpinLock::new(Vec::new());

pub fn signal(arc: &Arc<SpinLock<NotificationState>>, bits: u64) {
    if bits == 0 {
        return;
    }
    let wake_tid = {
        let mut st = arc.lock();
        st.bits |= bits;
        st.waiter.take()
    };
    if let Some(tid) = wake_tid {
        task::wake_thread(tid);
    }
}

pub fn wait(arc: &Arc<SpinLock<NotificationState>>) -> u64 {
    let tid = task::current_tid();
    loop {
        let prev_irq = Arch::irq_disable_save();
        let immediate = {
            let mut st = arc.lock();
            if st.bits != 0 {
                let b = st.bits;
                st.bits = 0;
                st.waiter = None;
                Some(b)
            } else {
                st.waiter = Some(tid);
                None
            }
        };
        if let Some(bits) = immediate {
            Arch::irq_restore(prev_irq);
            return bits;
        }
        // Keep IF=0 across releasing `arc.lock()` and entering `BlockedNotify`
        // so no timer or IRQ signal can be lost in between.
        task::block_current_notify();
        Arch::irq_restore(prev_irq);
    }
}

pub fn arm_timer(
    arc: &Arc<SpinLock<NotificationState>>,
    bits: u64,
    delay_ticks: u64,
    period_ticks: u64,
) {
    let key = Arc::as_ptr(arc) as usize;
    let now = task::current_ticks();
    let mut timers = TIMERS.lock();
    timers.retain(|t| t.key != key && t.target.strong_count() > 0);
    if delay_ticks == 0 || bits == 0 {
        return;
    }
    timers.push(TimerEntry {
        key,
        target: Arc::downgrade(arc),
        bits,
        deadline_tick: now.saturating_add(delay_ticks),
        period_ticks,
    });
}

pub fn on_timer_tick(now_tick: u64) {
    let mut due: Vec<(Arc<SpinLock<NotificationState>>, u64)> = Vec::new();
    {
        let mut timers = TIMERS.lock();
        let mut i = 0usize;
        while i < timers.len() {
            let Some(arc) = timers[i].target.upgrade() else {
                timers.swap_remove(i);
                continue;
            };
            if now_tick >= timers[i].deadline_tick {
                let bits = timers[i].bits;
                if timers[i].period_ticks > 0 {
                    timers[i].deadline_tick = now_tick.saturating_add(timers[i].period_ticks);
                    i += 1;
                } else {
                    timers.swap_remove(i);
                }
                due.push((arc, bits));
            } else {
                i += 1;
            }
        }
    }
    for (arc, bits) in due {
        signal(&arc, bits);
    }
}
