//! 无 GUI 的 BDSP 业务入口、权威状态快照与前端契约导出。

mod automation;
mod capture;
mod data;
mod devices;
mod events;
mod frlg;
mod gateway;
mod labels;
mod notifications;
mod ocr;
mod script;
mod seed;
mod synthetic;

pub use events::{
    GatewayCursors, GatewayEventEnvelope, GatewaySlice, GatewaySnapshotBundle, GatewayStream,
    GatewayWatermarks,
};
pub use gateway::{
    CoreGateway, GatewayError, GatewayHostPorts, GatewayOptions, HeadlessHostPorts, PREVIEW_ORIGIN,
    TemplateDrafts, next_manual_edge,
};
pub(crate) use gateway::{decode, encode, wall_ms};
pub use synthetic::{
    SYNTHETIC_VIDEO_ID, SYNTHETIC_VIDEO_NAME, SyntheticOptions, VIRTUAL_EASYCON_PORT,
};

use arbiter::RunSlotState;
use controller_port::{ManualChannelState, SwitchReport};
use ecs_runtime::ScriptRunState;
use notifier::TerminalEvent;
use serde::{Deserialize, Serialize};
use video_hub::PixelFormat;

/// 单个切片的水位线。`seq` 仅在同一进程会话的同一切片内可比较。
/// 重读同一状态沿用序号。订阅方丢弃不大于快照水位线的同切片事件。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
pub struct SliceEnvelope<T> {
    /// Rust 端为 `u64`，JSON 使用十进制字符串以保留完整精度。前端用 `BigInt` 比较大小。
    #[serde(with = "decimal_u64")]
    #[cfg_attr(feature = "specta", specta(type = String))]
    pub seq: u64,
    pub data: T,
}

mod decimal_u64 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(n: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(n)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        let digits = String::deserialize(deserializer)?;
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(D::Error::custom("expected unsigned decimal u64"));
        }
        digits.parse().map_err(D::Error::custom)
    }
}

/// 原始视频源状态。没有首帧时尺寸数据由上游决定是否发布。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct VideoSnapshot {
    /// 每次打开或重连时变更，即使设备未变更。
    pub source_id: String,
    pub source_width: u32,
    pub source_height: u32,
    pub pixel_format: PixelFormat,
}

/// 手动通道与最新的手柄输出镜像。断开时 `output` 为 `None`。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ControllerSnapshot {
    pub manual_channel: ManualChannelState,
    pub output: Option<SwitchReport>,
}

/// 首批 Rust 快照切片。窗口应先订阅并暂存增量，再读取快照并按切片应用较新的事件。
/// 宿主进程重启后重新同步。不同切片的序号互相独立。
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct CoreSnapshot {
    pub video: SliceEnvelope<Option<VideoSnapshot>>,
    pub controller: SliceEnvelope<ControllerSnapshot>,
    pub run: SliceEnvelope<RunSlotState>,
    pub script: SliceEnvelope<ScriptRunState>,
    pub terminal: SliceEnvelope<Option<TerminalEvent>>,
}

/// 以真实 JSON 字段名和枚举形状导出首批快照及通用模块的前端契约。
#[cfg(feature = "specta")]
pub fn export_typescript() -> Result<String, specta_typescript::Error> {
    let types = specta::Types::default()
        .register::<CoreSnapshot>()
        .register::<video_hub::RectPx>()
        .register::<vision_ops::LabelScore>()
        .register::<table_and_logs::LogLevel>()
        .register::<arbiter::ReadinessItem>()
        .register::<arbiter::DrainReport>();
    let source = specta_typescript::Typescript::default().export(&types, specta_serde::Format)?;
    // 导出器会在带注释的联合成员前留下尾部空格，统一清理生成文件的行尾。
    let mut source = source
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n");
    source.push('\n');
    Ok(source)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_watermark_is_lossless_in_json() {
        let mut snapshot = CoreSnapshot::default();
        snapshot.run.seq = u64::MAX;
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["run"]["seq"], "18446744073709551615");
        assert_eq!(json["run"]["data"], "idle");
        assert_eq!(json["controller"]["data"]["manualChannel"], "closed");
        assert_eq!(
            serde_json::from_value::<CoreSnapshot>(json).unwrap(),
            snapshot
        );
    }

    #[cfg(feature = "specta")]
    #[test]
    fn checked_in_contract_matches_current_export() {
        let generated = export_typescript().unwrap();
        let committed = include_str!("../../../frontend/src/contract/generated/core-contract.ts");
        assert_eq!(generated, committed.replace("\r\n", "\n"));
    }
}
