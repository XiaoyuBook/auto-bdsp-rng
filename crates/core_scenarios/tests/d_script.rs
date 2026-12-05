//! D 的契约冒烟入口。脚本解释与热改回放由对应工作包接入。

use bdsp_core_gateway::{CoreSnapshot, SliceEnvelope};
use ecs_assets::ScriptLocation;
use ecs_runtime::{ScriptRunState, ScriptStatus};

#[test]
fn paused_state_can_expose_source_line_and_frozen_wait() {
    let snapshot = CoreSnapshot {
        script: SliceEnvelope {
            seq: 1,
            data: ScriptRunState {
                status: ScriptStatus::Paused,
                position: Some(ScriptLocation {
                    file: "main.ecs".into(),
                    line: 2,
                }),
                wait_left_ms: Some(250),
                error: None,
            },
        },
        ..CoreSnapshot::default()
    };
    assert_eq!(snapshot.script.data.status, ScriptStatus::Paused);
    assert_eq!(snapshot.script.data.position.unwrap().line, 2);
    assert_eq!(snapshot.script.data.wait_left_ms, Some(250));
}
