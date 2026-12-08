use std::collections::BTreeSet;

use crate::{ScriptInput, StickSide, compile::button_key};

/// 将手动输入边沿实时转换为 EasyCon 脚本。相同按下态和摇杆位置会被折叠。
/// 输入时间使用同一单调时钟的毫秒值。录制从中立状态开始。
#[derive(Clone, Debug)]
pub struct ScriptRecorder {
    buttons: BTreeSet<String>,
    sticks: [(u8, u8); 2],
    last_seen: u64,
    last_written: u64,
    lines: Vec<String>,
}

impl ScriptRecorder {
    /// 以单调毫秒 `started_at_ms` 创建中立录制器；首个有效边沿是输出脚本的起点。
    pub fn new(started_at_ms: u64) -> Self {
        Self {
            buttons: BTreeSet::new(),
            sticks: [(128, 128); 2],
            last_seen: started_at_ms,
            last_written: started_at_ms,
            lines: Vec::new(),
        }
    }

    /// 记录一条带时间戳的输入。返回本次新增的脚本行，可能为空。
    /// 时间戳倒退或按键名无效时返回错误，当前录制保持原样。
    pub fn record(&mut self, at_ms: u64, input: &ScriptInput) -> Result<&[String], String> {
        if at_ms < self.last_seen {
            return Err("录制时间戳倒退".into());
        }
        let start = self.lines.len();
        let line = match input {
            ScriptInput::Button { key, pressed } => {
                let key = key.to_ascii_uppercase();
                let key = button_key(&key).ok_or_else(|| format!("未知按键 {key}"))?;
                let changed = if *pressed {
                    self.buttons.insert(key.into())
                } else {
                    self.buttons.remove(key)
                };
                changed.then(|| format!("{key} {}", if *pressed { "DOWN" } else { "UP" }))
            }
            ScriptInput::Stick { side, x, y } => {
                let (index, name) = match side {
                    StickSide::Left => (0, "LS"),
                    StickSide::Right => (1, "RS"),
                };
                let previous = self.sticks[index];
                self.sticks[index] = (*x, *y);
                (previous != (*x, *y)).then(|| {
                    if (*x, *y) == (128, 128) {
                        format!("{name} RESET")
                    } else {
                        format!("{name} ({x},{y})")
                    }
                })
            }
        };
        self.last_seen = at_ms;
        if let Some(line) = line {
            // SPEC-30: 第一条有效操作前没有手柄动作，实时追加时也不写起首空等。
            if !self.lines.is_empty() {
                self.write_wait(at_ms - self.last_written);
            }
            self.lines.push(line);
            self.last_written = at_ms;
        }
        Ok(&self.lines[start..])
    }

    /// 返回目前已录制的行。每行不含分隔换行符。
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// 消费并结束本段录制。调用方应先排空已写出的输入边沿，并负责在设备上归中。
    /// `ended_at_ms` 为同一单调时钟的毫秒值，早于最后一条边沿则报错。输出正文使用 LF。
    pub fn finish(mut self, ended_at_ms: u64) -> Result<String, String> {
        if ended_at_ms < self.last_seen {
            return Err("结束时间早于最后录制时间".into());
        }
        // SPEC-29: 暂停或停止时补写所有未松控件的释放，保留截至此刻的真实持有时长。
        // SPEC-30: 已全部释放或从未操作时，最后一段是空闲，不向录制文本追加 WAIT。
        if !self.buttons.is_empty() || self.sticks.iter().any(|&pos| pos != (128, 128)) {
            self.write_wait(ended_at_ms - self.last_written);
        }
        self.lines
            .extend(self.buttons.into_iter().map(|key| format!("{key} UP")));
        for (index, name) in ["LS", "RS"].into_iter().enumerate() {
            if self.sticks[index] != (128, 128) {
                self.lines.push(format!("{name} RESET"));
            }
        }
        Ok(self.lines.join("\n"))
    }

    fn write_wait(&mut self, mut millis: u64) {
        while millis > 0 {
            let piece = millis.min(i32::MAX as u64);
            self.lines.push(format!("WAIT {piece}"));
            millis -= piece;
        }
    }
}
