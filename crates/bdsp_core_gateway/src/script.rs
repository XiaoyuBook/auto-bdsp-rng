//! 脚本编辑、交互执行与手柄输入录制。

use std::{
    io,
    sync::{Mutex, mpsc},
    time::Duration,
};

use arbiter::{CancelToken, InteractivePermit};
use bdsp_actions::script_bridge::{LeaseGamepadSink, VisionLabelEvaluator};
use controller_port::{ControllerLease, HatDir, ManualInputChange, ManualTap, SwitchButton};
use ecs_assets::{ScriptRepository, TextDocument};
use ecs_runtime::{
    RuntimeClock, ScriptBundle, ScriptInput, ScriptProgress, ScriptRecorder, ScriptRunState,
    ScriptRuntime, ScriptStatus, StickSide, compile_bundle,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::{CoreGateway, GatewayError, decode};

#[derive(Default)]
pub(crate) struct ScriptState(Mutex<ScriptSession>);

#[derive(Default)]
struct ScriptSession {
    runtime: ScriptRunState,
    active: Option<ScriptWorker>,
    recording: Recording,
    pad_generation: u64,
    pad_open: bool,
}

struct ScriptWorker {
    cancel: CancelToken,
    commands: mpsc::Sender<Control>,
}

enum Control {
    Pause,
    Resume(String, mpsc::SyncSender<Value>),
}

#[derive(Default)]
enum Recording {
    #[default]
    Off,
    On(Tape),
    Paused,
}

struct Tape {
    recorder: ScriptRecorder,
    started_ms: u64,
    last_ms: u64,
    hat: HatDir,
    generation: u64,
}

#[derive(Deserialize)]
struct PathRequest {
    path: String,
}

#[derive(Deserialize)]
struct TextRequest {
    text: String,
}

#[derive(Deserialize)]
struct EditRequest {
    path: String,
    text: String,
}

#[derive(Deserialize)]
struct RecordRequest {
    action: String,
}

struct ScriptClock<'a>(&'a dyn arbiter::Clock);

impl RuntimeClock for ScriptClock<'_> {
    fn now_ms(&self) -> u64 {
        self.0.now_ms()
    }
}

impl CoreGateway {
    pub(crate) fn request_script(
        &self,
        command: &str,
        payload: Value,
    ) -> Result<Value, GatewayError> {
        match command {
            "scripts.list" => {
                let repository = self.script_repository();
                let builtin = ScriptRepository::new(&self.scripts_dir, &self.scripts_dir);
                let paths = repository.list().map_err(GatewayError::from_error)?;
                let mut list = Vec::with_capacity(paths.len());
                for path in paths {
                    let doc = repository.read(&path).map_err(GatewayError::from_error)?;
                    let params = doc
                        .parameters()
                        .into_iter()
                        .map(|parameter| {
                            let value = parameter
                                .value
                                .parse::<i64>()
                                .ok()
                                .filter(|number| number.unsigned_abs() <= 9_007_199_254_740_991)
                                .map_or_else(|| json!(parameter.value), |number| json!(number));
                            (parameter.name, value)
                        })
                        .collect::<Map<String, Value>>();
                    let name = path.rsplit('/').next().unwrap_or(&path);
                    list.push(json!({"path":path,"name":name,"category":script_category(&path),"params":params,"builtin":builtin.read(&path).is_ok()}));
                }
                return Ok(json!(list));
            }
            "scripts.read" => {
                let request: PathRequest = decode(payload)?;
                let doc = self
                    .script_repository()
                    .read(&request.path)
                    .map_err(GatewayError::from_error)?;
                return Ok(json!({"text":doc.text()}));
            }
            "scripts.save" => {
                let request: EditRequest = decode(payload)?;
                let repository = self.script_repository();
                let doc = match repository.read(&request.path) {
                    Ok(mut doc) => {
                        doc.replace_text(&request.text);
                        doc
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        TextDocument::new(request.text)
                    }
                    Err(error) => return Err(GatewayError::from_error(error)),
                };
                repository
                    .save(&request.path, &doc)
                    .map_err(GatewayError::from_error)?;
            }
            "scripts.run" => self.start_editor_script(decode(payload)?)?,
            "scripts.pause" => {
                let mut session = self.script.0.lock().unwrap();
                if session.runtime.status == ScriptStatus::Running
                    && let Some(active) = &session.active
                {
                    active
                        .commands
                        .send(Control::Pause)
                        .map_err(GatewayError::from_error)?;
                    session.runtime.status = ScriptStatus::Pausing;
                    self.emit(session.event());
                }
            }
            "scripts.resume" => {
                let request: TextRequest = decode(payload)?;
                let (reply, received) = mpsc::sync_channel(1);
                {
                    let session = self.script.0.lock().unwrap();
                    let Some(active) = session
                        .active
                        .as_ref()
                        .filter(|_| session.runtime.status == ScriptStatus::Paused)
                    else {
                        return Ok(resume_failure("脚本尚未暂停。"));
                    };
                    if active
                        .commands
                        .send(Control::Resume(request.text, reply))
                        .is_err()
                    {
                        return Ok(resume_failure("脚本已停止。"));
                    }
                }
                return Ok(received
                    .recv()
                    .unwrap_or_else(|_| resume_failure("脚本已停止。")));
            }
            "scripts.stop" => {
                let mut session = self.script.0.lock().unwrap();
                if let Some(active) = &session.active
                    && active.cancel.cancel()
                {
                    session.runtime.status = ScriptStatus::Stopping;
                    self.emit(session.event());
                }
            }
            "scripts.record" => {
                let request: RecordRequest = decode(payload)?;
                self.set_recording(&request.action)?;
            }
            _ => return Err(GatewayError::new("未知的脚本命令。")),
        }
        Ok(Value::Null)
    }

    pub(crate) fn script_runtime_state(&self) -> ScriptRunState {
        self.script.0.lock().unwrap().runtime.clone()
    }

    pub(crate) fn script_snapshot_event(&self) -> Value {
        self.script.0.lock().unwrap().event()
    }

    pub(crate) fn script_repository(&self) -> ScriptRepository {
        ScriptRepository::new(&self.scripts_dir, self.config_dir.join("script-overrides"))
    }

    fn start_editor_script(&self, request: EditRequest) -> Result<(), GatewayError> {
        let bundle = {
            let _labels = self.labels.lock_files();
            self.script_repository()
                .bundle_document(&request.path, TextDocument::new(request.text))
                .map_err(GatewayError::from_error)?
        };
        let program = compile_bundle(&bundle).map_err(GatewayError::from_error)?;
        let permit = self
            .arbiter
            .interactive_tools()
            .try_acquire()
            .map_err(crate::capture::interactive_admission_error)?;
        if self.controller.output().baud_rate.is_none() {
            return Err(GatewayError::new("请先连接伊机控。"));
        }
        self.takeover()?;
        let lease = self
            .controller
            .acquire()
            .map_err(GatewayError::from_error)?;
        let cancel = permit.cancel_token();
        let generation = self.frames.generation();
        let (commands, receiver) = mpsc::channel();
        let gateway = self.clone();
        let mut session = self.script.0.lock().unwrap();
        self.spawn("editor-script", move || {
            // 入口先发布初始运行态，再允许第一条指令写手柄。
            drop(gateway.script.0.lock().unwrap());
            gateway.run_editor_script(permit, lease, bundle, program, generation, receiver)
        })?;
        session.runtime = ScriptRunState {
            status: ScriptStatus::Running,
            ..ScriptRunState::default()
        };
        session.active = Some(ScriptWorker { cancel, commands });
        self.emit(session.event());
        drop(session);
        self.sync_activity();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_editor_script(
        &self,
        permit: InteractivePermit,
        lease: ControllerLease,
        mut bundle: ScriptBundle,
        program: ecs_runtime::ScriptProgram,
        video_generation: u64,
        commands: mpsc::Receiver<Control>,
    ) {
        let cancel = permit.cancel_token();
        let controller_generation = lease.token().connection_generation;
        let labels = std::mem::take(&mut bundle.labels);
        let mut evaluator =
            VisionLabelEvaluator::new(self.frames.as_ref(), video_generation, &labels);
        if let Some(ocr) = &self.ocr {
            evaluator = evaluator.with_ocr(ocr.as_ref());
        }
        let mut sink = LeaseGamepadSink::new(lease);
        let mut output = |alert, message: &str, location: &ecs_runtime::ScriptLocation| {
            self.publish_script_output(alert, message, location, None);
            Ok(())
        };
        let mut runtime = ScriptRuntime::new(
            "editor",
            program,
            ScriptClock(self.clock.as_ref()),
            &mut sink,
            &mut evaluator,
        )
        .with_output(&mut output);
        let mut pending = None;
        loop {
            if cancel.is_cancelled()
                || self.controller.output().connection_generation != controller_generation
            {
                let _ = runtime.stop();
                break;
            }
            if let Some(command) = pending.take().or_else(|| commands.try_recv().ok()) {
                match command {
                    Control::Pause => {
                        let _ = runtime.pause();
                    }
                    Control::Resume(text, reply) => {
                        // 热改沿用启动时冻结的依赖、标签和租约。解释器拒绝已执行语句的变化。
                        let previous = bundle.main.clone();
                        bundle.main.replace_text(&text);
                        let result =
                            compile_bundle(&bundle).and_then(|program| runtime.live_edit(program));
                        let result = match result {
                            Ok(()) if !cancel.is_cancelled() => runtime.resume(),
                            Ok(()) => {
                                let _ = reply.send(resume_failure("脚本已停止。"));
                                continue;
                            }
                            Err(error) => {
                                bundle.main = previous;
                                Err(error)
                            }
                        };
                        self.publish_script_state(runtime.state());
                        let wire = result.map_or_else(
                            |error| resume_failure(error.to_string()),
                            |_| json!({"ok":true}),
                        );
                        let _ = reply.send(wire);
                    }
                }
            }
            let progress = runtime.poll(1);
            self.publish_script_state(runtime.state());
            let delay = match progress {
                Ok(ScriptProgress::Runnable) => continue,
                Ok(ScriptProgress::Waiting(ms)) => u64::from(ms.clamp(1, 25)),
                Ok(ScriptProgress::Paused) => 25,
                Ok(ScriptProgress::Finished) | Err(_) => break,
            };
            pending = commands.recv_timeout(Duration::from_millis(delay)).ok();
        }
        let state = runtime.state();
        drop(runtime);
        let mut session = self.script.0.lock().unwrap();
        session.active = None;
        session.runtime = state;
        self.emit(session.event());
        permit.complete();
        drop(session);
        self.sync_activity();
    }

    fn publish_script_state(&self, state: ScriptRunState) {
        let mut session = self.script.0.lock().unwrap();
        if session.runtime == state
            || matches!(session.runtime.status, ScriptStatus::Stopping)
            || (session.runtime.status == ScriptStatus::Pausing
                && state.status == ScriptStatus::Running)
        {
            return;
        }
        session.runtime = state;
        self.emit(session.event());
    }

    /// 外部手动通道关闭时完成录制，并为仍按住的输入补齐释放动作。
    pub(crate) fn publish_script_output(
        &self,
        alert: bool,
        text: &str,
        location: &ecs_runtime::ScriptLocation,
        round: Option<&bdsp_ledger::RoundKey>,
    ) {
        use table_and_logs::{LogLevel, LogMessage};
        let level = if alert {
            LogLevel::Warn
        } else {
            LogLevel::Info
        };
        let mut entry = LogMessage::new(crate::wall_ms(), level, "script", text);
        entry.context.insert(
            "command".into(),
            json!(if alert { "ALERT" } else { "PRINT" }),
        );
        entry.context.insert("location".into(), json!(location));
        if let Some(round) = round {
            entry = entry.with_round(round);
        }
        self.logs.publish(entry);
        self.sync_logs();
    }

    pub(crate) fn cancel_editor_script(&self) {
        if let Some(active) = &self.script.0.lock().unwrap().active {
            active.cancel.cancel();
        }
    }

    pub(crate) fn stop_recording(&self) {
        let _ = self.set_recording("stop");
    }

    /// 登记浮窗会话。重开时同步结束旧窗口录制，随后迟到的旧关闭不再改变录制。
    pub fn gamepad_opened(&self, generation: u64) {
        let mut session = self.script.0.lock().unwrap();
        if generation <= session.pad_generation {
            return;
        }
        if session.pad_open {
            let _ = self.update_recording(&mut session, "stop");
        }
        session.pad_generation = generation;
        session.pad_open = true;
    }

    pub(crate) fn close_recording_pad(&self, generation: u64) {
        let mut session = self.script.0.lock().unwrap();
        if session.pad_open && session.pad_generation == generation {
            session.pad_open = false;
            let _ = self.update_recording(&mut session, "stop");
        }
    }

    fn set_recording(&self, action: &str) -> Result<(), GatewayError> {
        self.update_recording(&mut self.script.0.lock().unwrap(), action)
    }

    fn update_recording(
        &self,
        session: &mut ScriptSession,
        action: &str,
    ) -> Result<(), GatewayError> {
        let now = self.clock.now_ms();
        match action {
            "start" | "resume" => {
                let required = if action == "start" {
                    matches!(session.recording, Recording::Off)
                } else {
                    matches!(session.recording, Recording::Paused)
                };
                if !required {
                    return Ok(());
                }
                let output = self.controller.output();
                if output.baud_rate.is_none() || session.active.is_some() || output.lease_active {
                    return Err(GatewayError::new("请连接伊机控并结束自动脚本后再录制。"));
                }
                session.recording = Recording::On(Tape {
                    recorder: ScriptRecorder::new(now),
                    started_ms: now,
                    last_ms: now,
                    hat: HatDir::Center,
                    generation: output.connection_generation,
                });
            }
            "pause" | "stop" => {
                if matches!(session.recording, Recording::Off)
                    || (action == "pause" && matches!(session.recording, Recording::Paused))
                {
                    return Ok(());
                }
                let next = if action == "pause" {
                    Recording::Paused
                } else {
                    Recording::Off
                };
                if let Recording::On(tape) = std::mem::replace(&mut session.recording, next) {
                    let written = tape.recorder.lines().len();
                    let text = tape
                        .recorder
                        .finish(now.max(tape.last_ms))
                        .map_err(GatewayError::new)?;
                    self.emit_recorded(text.lines().skip(written).map(str::to_owned).collect());
                }
            }
            _ => return Err(GatewayError::new("未知的录制操作。")),
        }
        self.emit(session.event());
        Ok(())
    }

    /// 只消费串口已成功写出的手动边沿。过期连接或录制开始前的排队输入不属于本段。
    pub(crate) fn on_manual_tap(&self, tap: ManualTap) {
        let mut session = self.script.0.lock().unwrap();
        let Recording::On(tape) = &mut session.recording else {
            return;
        };
        let edge = tap.edge;
        if edge.connection_generation != tape.generation || edge.observed_at_ms < tape.started_ms {
            return;
        }
        // 录制沿串口成功写入顺序。排队中的原生边沿可能晚于页内按键送出，
        // 保留该边沿并将其等待时间钳到同一时刻，避免负等待或吞键。
        tape.last_ms = tape.last_ms.max(edge.observed_at_ms);
        let inputs = match edge.change {
            ManualInputChange::Button { button, pressed } => {
                vec![button_input(button_key(button), pressed)]
            }
            ManualInputChange::LeftStick(pos) => vec![ScriptInput::Stick {
                side: StickSide::Left,
                x: pos.x,
                y: pos.y,
            }],
            ManualInputChange::RightStick(pos) => vec![ScriptInput::Stick {
                side: StickSide::Right,
                x: pos.x,
                y: pos.y,
            }],
            ManualInputChange::Hat(hat) => {
                let old = std::mem::replace(&mut tape.hat, hat);
                if old == hat {
                    return;
                }
                hat_key(old)
                    .map(|key| button_input(key, false))
                    .into_iter()
                    .chain(hat_key(hat).map(|key| button_input(key, true)))
                    .collect()
            }
        };
        let mut lines = Vec::new();
        for input in inputs {
            if let Ok(written) = tape.recorder.record(tape.last_ms, &input) {
                lines.extend_from_slice(written);
            }
        }
        self.emit_recorded(lines);
    }

    fn emit_recorded(&self, lines: Vec<String>) {
        if !lines.is_empty() {
            self.emit(json!({"type":"script.recorded","lines":lines}));
        }
    }
}

impl ScriptSession {
    fn event(&self) -> Value {
        let mut state = json!({"status":self.runtime.status,"canPause":true,"recording":match self.recording {
            Recording::Off => "off",
            Recording::On(_) => "on",
            Recording::Paused => "paused",
        }});
        let (file, line) = self
            .runtime
            .position
            .as_ref()
            .map_or(("", 0), |position| (position.file.as_str(), position.line));
        if self.runtime.position.is_some() {
            state["line"] = json!(line);
            state["file"] = json!(file);
            state["source"] = json!(file);
        }
        if let Some(wait) = self.runtime.wait_left_ms {
            state["waitLeftMs"] = json!(wait);
        }
        if let Some(error) = &self.runtime.error {
            state["error"] = json!({"line":line,"file":file,"message":error});
        }
        json!({"type":"script.state","state":state})
    }
}

fn script_category(path: &str) -> &'static str {
    for (word, category) in [
        ("测种", "seed"),
        ("过帧", "advance"),
        ("过场", "transition"),
        ("取名", "naming"),
        ("反查", "reverse"),
        ("逃跑", "escape"),
        ("录屏", "record"),
    ] {
        if path.contains(word) {
            return category;
        }
    }
    match path {
        "阿尔宙斯.txt"
        | "达克莱伊.txt"
        | "冥王龙.txt"
        | "玫瑰公园.txt"
        | "红圣菇.txt"
        | "美梦神.txt"
        | "谢米.txt"
        | "御三家撞帧.txt" => "shiny",
        _ => "misc",
    }
}

fn resume_failure(reason: impl std::fmt::Display) -> Value {
    json!({"ok":false,"reason":reason.to_string()})
}

fn button_input(key: &str, pressed: bool) -> ScriptInput {
    ScriptInput::Button {
        key: key.to_owned(),
        pressed,
    }
}

fn button_key(button: SwitchButton) -> &'static str {
    match button {
        SwitchButton::A => "A",
        SwitchButton::B => "B",
        SwitchButton::X => "X",
        SwitchButton::Y => "Y",
        SwitchButton::L => "L",
        SwitchButton::R => "R",
        SwitchButton::Zl => "ZL",
        SwitchButton::Zr => "ZR",
        SwitchButton::Minus => "MINUS",
        SwitchButton::Plus => "PLUS",
        SwitchButton::LStick => "LCLICK",
        SwitchButton::RStick => "RCLICK",
        SwitchButton::Home => "HOME",
        SwitchButton::Capture => "CAPTURE",
    }
}

fn hat_key(hat: HatDir) -> Option<&'static str> {
    Some(match hat {
        HatDir::Up => "UP",
        HatDir::UpRight => "UPRIGHT",
        HatDir::Right => "RIGHT",
        HatDir::DownRight => "DOWNRIGHT",
        HatDir::Down => "DOWN",
        HatDir::DownLeft => "DOWNLEFT",
        HatDir::Left => "LEFT",
        HatDir::UpLeft => "UPLEFT",
        HatDir::Center => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direction_changes_record_compilable_keys() {
        let mut recorder = ScriptRecorder::new(10);
        for (at, hat, pressed) in [
            (20, HatDir::UpRight, true),
            (30, HatDir::UpRight, false),
            (30, HatDir::DownLeft, true),
        ] {
            recorder
                .record(at, &button_input(hat_key(hat).unwrap(), pressed))
                .unwrap();
        }
        let text = recorder.finish(40).unwrap();
        assert!(text.contains("UPRIGHT DOWN\nWAIT 10\nUPRIGHT UP\nDOWNLEFT DOWN"));
        assert!(text.ends_with("DOWNLEFT UP"));
        assert!(compile_bundle(&ScriptBundle::standalone("recorded.txt", text)).is_ok());
    }
}
