//! bootstrap 专用彩条源，用真实视频协议复验播放和定格。

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use video_hub::{
    FrameHub, PinnedFrames,
    synthetic::{Fault, SyntheticSource},
};

use super::{protocol::ProtocolState, windows::error};

pub(crate) struct Enabled;

pub(crate) fn request(app: &AppHandle, command: &str) -> Result<Value, String> {
    if app.try_state::<Enabled>().is_none() {
        return Err("未启用彩条测试。".into());
    }
    let state = app.state::<ProtocolState>();
    let mut capture = state.capture().lock().unwrap();
    let hub = capture.hub();
    let generation = hub.generation();
    match command {
        "demo.start" => {
            let source = SyntheticSource::color_bars(
                "bootstrap-bars",
                generation,
                640,
                360,
                30,
                Fault::None,
            )
            .map_err(error)?;
            Ok(json!({"generation": capture.start(source, 500).map_err(error)?.to_string()}))
        }
        "demo.generation" => Ok(json!({"generation": generation.to_string()})),
        "demo.freeze" => {
            let frame = hub.latest(generation).map_err(error)?;
            let key = hub.pin(frame).map_err(error)?;
            Ok(
                json!({"url": format!("http://bdsp-preview.localhost/pinned/{}/{}", key.video_generation, key.frame_id)}),
            )
        }
        "demo.stop" => {
            capture.stop(1_000).map_err(error)?;
            Ok(Value::Null)
        }
        _ => Err("未知彩条命令。".into()),
    }
}
