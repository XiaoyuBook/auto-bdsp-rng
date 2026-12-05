//! C 的契约冒烟入口。命名准点与迟到回放由对应工作包接入。

use arbiter::{CancelToken, Clock, VirtualClock};

#[test]
fn clock_can_cross_a_deadline_and_signal_old_run_cancellation() {
    let clock = VirtualClock::default();
    let old_run = CancelToken::default();
    let callback_signal = old_run.clone();
    let next_run = CancelToken::default();
    const DEADLINE_MS: u64 = 150;
    assert!(clock.advance_to(DEADLINE_MS));
    assert_eq!(clock.now_ms(), DEADLINE_MS);
    assert!(old_run.cancel());
    assert!(clock.advance_to(DEADLINE_MS + 1));
    assert!(clock.now_ms() > DEADLINE_MS);
    assert!(callback_signal.is_cancelled());
    assert!(!next_run.is_cancelled());
}
