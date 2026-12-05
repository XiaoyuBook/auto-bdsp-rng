//! B 的契约冒烟入口。自动定点回放由对应工作包接入。

use bdsp_core_gateway::{CoreSnapshot, SliceEnvelope};
use notifier::{TerminalEvent, TerminalStatus};

#[test]
fn terminal_event_can_be_observed_as_its_own_slice() {
    let stop = TerminalEvent {
        run_id: "hunt-1".into(),
        status: TerminalStatus::Stopped,
        code: "reverseGuard".into(),
        title: "保留现场".into(),
        detail: String::new(),
    };
    let snapshot = CoreSnapshot {
        terminal: SliceEnvelope {
            seq: 1,
            data: Some(stop.clone()),
        },
        ..CoreSnapshot::default()
    };
    assert_eq!(snapshot.terminal.data, Some(stop));
    assert_eq!(snapshot.run.seq, 0);
}
