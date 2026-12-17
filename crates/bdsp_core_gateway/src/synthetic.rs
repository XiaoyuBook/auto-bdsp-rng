//! 无硬件源只注入 L0 采集和串口。业务仍使用正式帧、RNG、NCC 和手柄协议。

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use arbiter::Clock;
use bdsp_rng::{SeedPair64, Xorshift128, blink::PLAYER_PERIOD_SEC};
use controller_port::{MockEasyConTransport, SerialTransport};
use serde::Deserialize;
use table_and_logs::{LogHub, LogLevel, LogMessage};
use video_hub::{
    CaptureCancellation, CaptureSource, FrameWake, PixelFormat, PlaneLayout, RawFrame, VideoError,
    synthetic::{Encoding, Fault, Recording, SyntheticSource},
};

use crate::{GatewayError, wall_ms};

pub const SYNTHETIC_VIDEO_ID: &str = "synthetic:live-blink";
pub const SYNTHETIC_VIDEO_NAME: &str = "测试彩条 · 实时眨眼模拟 (Synthetic)";
pub const VIRTUAL_EASYCON_PORT: &str = "VIRTUAL-EASYCON";

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const FPS: u32 = 30;
const SEED: SeedPair64 = SeedPair64(0x1234_5678_9ABC_DEF0, 0x1234_FEDC_BA98_7654);

/// 无硬件设备的显式开关。只有发现和打开设备时使用这些设置。
#[derive(Clone, Debug, Default)]
pub struct SyntheticOptions {
    pub enabled: bool,
    /// `tid_punctual` / `blink64` 使用小卡比兽调度。其余名称使用主角调度。
    pub scenario: Option<String>,
    /// 指向包含相对帧路径与毫秒时间戳的 JSON 清单，优先于合成彩条。
    pub replay_manifest: Option<PathBuf>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayManifest {
    #[serde(default = "default_fps")]
    fps: u32,
    #[serde(default = "default_looping")]
    looping: bool,
    frames: Vec<ReplayFrame>,
}

fn default_fps() -> u32 {
    FPS
}
fn default_looping() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayFrame {
    path: PathBuf,
    at_ms: Option<u64>,
    #[serde(default)]
    raw: Option<ReplayRaw>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReplayRaw {
    width: u32,
    height: u32,
    pixel_format: PixelFormat,
    planes: Vec<ReplayPlane>,
}

#[derive(Deserialize)]
struct ReplayPlane {
    offset: usize,
    stride: usize,
}

pub(crate) fn open_synthetic(
    options: &SyntheticOptions,
    generation: u64,
    clock: Arc<dyn Clock>,
) -> Result<Box<dyn CaptureSource>, GatewayError> {
    let source_id = generation.to_string();
    if let Some(path) = &options.replay_manifest {
        return open_recording(path, &source_id, generation)
            .map(|source| Box::new(source) as Box<dyn CaptureSource>);
    }
    let tid = matches!(
        options.scenario.as_deref(),
        Some("blink64" | "tid_punctual")
    );
    let cadence = SyntheticSource::color_bars(
        source_id.clone(),
        generation,
        WIDTH,
        HEIGHT,
        FPS,
        Fault::None,
    )
    .map_err(GatewayError::from_error)?;
    let virtual_frame = RawFrame {
        source_id: source_id.clone(),
        frame_id: 0,
        frame_seq: 0,
        video_generation: generation,
        captured_at_ms: 0,
        width: WIDTH,
        height: HEIGHT,
        pixel_format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: WIDTH as usize * 4,
        }],
        bytes: Arc::new(Vec::new()),
    };
    let frames = fixture_pixels();
    let start = clock.now_ms();
    Ok(Box::new(BlinkVideo {
        cadence,
        source_id,
        generation,
        clock,
        start,
        frames,
        blink: BlinkSchedule::new(tid),
        virtual_seq: virtual_frame.frame_seq,
        virtual_last_ms: None,
        virtual_frame: Arc::new(virtual_frame),
    }))
}

fn open_recording(
    path: &Path,
    source_id: &str,
    generation: u64,
) -> Result<SyntheticSource, GatewayError> {
    let bytes = fs::read(path).map_err(GatewayError::from_error)?;
    let manifest: ReplayManifest =
        serde_json::from_slice(&bytes).map_err(GatewayError::from_error)?;
    let root = path.parent().unwrap_or_else(|| Path::new("."));
    let frames: Vec<_> = manifest
        .frames
        .into_iter()
        .map(|frame| Recording {
            path: root.join(frame.path),
            at_ms: frame.at_ms,
            encoding: frame.raw.map_or(Encoding::Image, |raw| Encoding::Raw {
                width: raw.width,
                height: raw.height,
                format: raw.pixel_format,
                planes: raw
                    .planes
                    .into_iter()
                    .map(|plane| PlaneLayout {
                        offset: plane.offset,
                        stride: plane.stride,
                    })
                    .collect(),
            }),
        })
        .collect();
    SyntheticSource::recordings(
        source_id,
        generation,
        &frames,
        manifest.fps,
        manifest.looping,
        Fault::None,
    )
    .map_err(GatewayError::from_error)
}

struct BlinkVideo {
    cadence: SyntheticSource,
    source_id: String,
    generation: u64,
    clock: Arc<dyn Clock>,
    start: u64,
    frames: [Arc<Vec<u8>>; 4],
    blink: BlinkSchedule,
    virtual_seq: u64,
    virtual_last_ms: Option<u64>,
    virtual_frame: Arc<RawFrame>,
}

impl CaptureSource for BlinkVideo {
    fn cancellation(&self) -> Option<CaptureCancellation> {
        self.cadence.cancellation()
    }

    fn is_virtual(&self) -> bool {
        self.clock.is_virtual()
    }

    fn wait_for_advance(&self, wake: &FrameWake, version: u64) -> bool {
        let (Some((now, advanced)), Some(cancel)) =
            (self.clock.advance_signal(), self.cancellation())
        else {
            return false;
        };
        // SPEC-06：每毫秒只生成一帧。若空读后已经换刻就立即重读，否则同时监听时钟与换代。
        if self.virtual_last_ms == Some(now) {
            wake.wait_for_change(version, &cancel, advanced.cancelled());
        }
        true
    }

    fn next_frame(&mut self, timeout_ms: u64) -> Result<Arc<RawFrame>, VideoError> {
        if self.clock.is_virtual() {
            if self
                .cadence
                .cancellation()
                .is_some_and(|cancel| cancel.is_cancelled())
            {
                return Err(VideoError::SourceLost);
            }
            let captured_at_ms = self.clock.now_ms();
            if self.virtual_last_ms == Some(captured_at_ms) {
                return Err(VideoError::NoFrames);
            }
            self.virtual_last_ms = Some(captured_at_ms);
            self.virtual_seq = self
                .virtual_seq
                .checked_add(1)
                .ok_or(VideoError::InvalidFrame)?;
            let index = self
                .blink
                .frame_index(captured_at_ms.saturating_sub(self.start));
            let mut frame = (*self.virtual_frame).clone();
            frame.source_id.clone_from(&self.source_id);
            frame.frame_id = self.virtual_seq;
            frame.frame_seq = self.virtual_seq;
            frame.video_generation = self.generation;
            frame.captured_at_ms = captured_at_ms;
            frame.bytes = self.frames[index].clone();
            return Ok(Arc::new(frame));
        }
        let mut frame = Arc::unwrap_or_clone(self.cadence.next_frame(timeout_ms)?);
        frame.captured_at_ms = self.clock.now_ms();
        let index = self
            .blink
            .frame_index(frame.captured_at_ms.saturating_sub(self.start));
        frame.bytes = self.frames[index].clone();
        Ok(Arc::new(frame))
    }

    fn stop(&mut self, timeout_ms: u64) -> Result<(), VideoError> {
        self.cadence.stop(timeout_ms)
    }
}

struct BlinkSchedule {
    rng: Xorshift128,
    tid: bool,
    next_ms: f64,
    blink_start: f64,
    closed_until: f64,
}

impl BlinkSchedule {
    fn new(tid: bool) -> Self {
        Self {
            rng: Xorshift128::new(SEED),
            tid,
            next_ms: 2_500.0,
            blink_start: f64::NEG_INFINITY,
            closed_until: 0.0,
        }
    }

    fn frame_index(&mut self, elapsed_ms: u64) -> usize {
        let elapsed = elapsed_ms as f64;
        while self.next_ms <= elapsed {
            let next = self.next_ms;
            if self.tid {
                // 64 眨求解会把每个观测间隔加回 48 ms，以恢复小卡比兽的真实调用时间。
                self.blink_start = next;
                self.closed_until = next + 125.0;
                self.next_ms += self.rng.rangefloat(100.0, 370.0) / 30.0 * 1_000.0 - 48.0;
            } else {
                match self.rng.next_u32() & 0x0f {
                    0 => {
                        self.blink_start = next;
                        self.closed_until = next + 120.0;
                    }
                    // 闭眼持续低于 0.7 秒冷却窗口，超过 0.3 秒时真实追踪器识别为双眨。
                    1 => {
                        self.blink_start = next;
                        self.closed_until = next + 470.0;
                    }
                    _ => {}
                }
                self.next_ms += PLAYER_PERIOD_SEC * 1_000.0;
            }
        }
        let since_blink = elapsed - self.blink_start;
        // 真实探针忽略重复 ROI。冷却后发布有细微变化的睁眼图，双眨也要发布第二张闭眼图。
        if elapsed < self.closed_until {
            2 + usize::from(since_blink >= 330.0)
        } else {
            usize::from((730.0..950.0).contains(&since_blink))
        }
    }
}

fn fixture_pixels() -> [Arc<Vec<u8>>; 4] {
    let mut frames: [Vec<u8>; 4] =
        std::array::from_fn(|_| Vec::with_capacity((WIDTH * HEIGHT * 4) as usize));
    let bars = [
        [208, 208, 208],
        [36, 200, 220],
        [200, 200, 36],
        [45, 180, 44],
        [180, 45, 175],
        [40, 44, 185],
        [180, 38, 45],
        [42, 42, 42],
    ];
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let [b, g, r] = bars[(x * 8 / WIDTH) as usize];
            if (875..1045).contains(&x) && (455..585).contains(&y) {
                // 两张纹理的归一化相关系数约 0.60。闭眼可穿过 Player/TID 的有效分数区间，
                // 仍有纹理可用于截图质检。背景绘制只执行一次，实际帧共享像素缓冲区。
                let a = hash_pixel(x, y, 0xA321_7856);
                let b = hash_pixel(x, y, 0xDE42_C601);
                let light = 128 + a;
                let dark = 128 + (a * 3 + b * 4) / 5;
                let light = light as u8;
                let dark = dark as u8;
                for (frame, value) in frames.iter_mut().zip([light, light + 3, dark, dark + 3]) {
                    frame.extend_from_slice(&[value, value, value, 255]);
                }
            } else {
                let bg = [b, g, r, 255];
                for frame in &mut frames {
                    frame.extend_from_slice(&bg);
                }
            }
        }
    }
    frames.map(Arc::new)
}

fn hash_pixel(x: u32, y: u32, salt: u32) -> i32 {
    let mut hash = x.wrapping_mul(0x9E37_79B1) ^ y.wrapping_mul(0x85EB_CA77) ^ salt;
    hash ^= hash >> 16;
    hash = hash.wrapping_mul(0x045D_9F3B);
    hash ^= hash >> 16;
    ((hash >> 24) as i32 - 128) / 2
}

pub(crate) struct LoggingMock {
    transport: MockEasyConTransport,
    logs: Arc<LogHub>,
    ledger: Arc<bdsp_ledger::RunLedger>,
}

impl LoggingMock {
    pub(crate) fn new(logs: Arc<LogHub>, ledger: Arc<bdsp_ledger::RunLedger>) -> Self {
        Self {
            transport: MockEasyConTransport::new(),
            logs,
            ledger,
        }
    }
}

impl SerialTransport for LoggingMock {
    fn open(&mut self, port: &str, baud_rate: u32, deadline: Instant) -> io::Result<()> {
        self.transport.open(port, baud_rate, deadline)
    }
    fn write_all(&mut self, bytes: &[u8], deadline: Instant) -> io::Result<()> {
        self.transport.write_all(bytes, deadline)?;
        if bytes.len() == 8 {
            let hex = bytes
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect::<Vec<_>>()
                .join(" ");
            let mut message = LogMessage::new(
                wall_ms(),
                LogLevel::Debug,
                "easycon",
                format!("{VIRTUAL_EASYCON_PORT}: {hex}"),
            );
            // 记录写入时的轮次。握手、手动输入和轮次结束后的清理没有轮次归属。
            if let Some(round) = self.ledger.snapshot().active() {
                message = message.with_round(&round.summary.key);
            }
            self.logs.publish(message);
        }
        Ok(())
    }
    fn read(&mut self, buffer: &mut [u8], deadline: Instant) -> io::Result<usize> {
        self.transport.read(buffer, deadline)
    }
    fn clear_input(&mut self, deadline: Instant) -> io::Result<()> {
        self.transport.clear_input(deadline)
    }
    fn close(&mut self) {
        self.transport.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdsp_rng::{
        blink::{BlinkMode, BlinkTracker, recover_player_seed},
        munchlax::recover_munchlax_seed,
    };

    #[test]
    fn virtual_source_parks_once_per_tick_and_stops_without_a_tick() {
        use arbiter::{CancelToken, VirtualClock};
        use std::{
            num::NonZeroUsize,
            sync::{
                atomic::{AtomicUsize, Ordering},
                mpsc,
            },
            time::Duration,
        };
        use video_hub::{FrameHub, VideoCapture};

        struct Driven {
            time: VirtualClock,
            reads: AtomicUsize,
            waiting: mpsc::Sender<(u64, usize)>,
        }
        impl Clock for Driven {
            fn is_virtual(&self) -> bool {
                true
            }
            fn now_ms(&self) -> u64 {
                self.reads.fetch_add(1, Ordering::Relaxed);
                self.time.now_ms()
            }
            fn advance_signal(&self) -> Option<(u64, CancelToken)> {
                let pair = self.time.advance_signal().unwrap();
                self.waiting
                    .send((pair.0, self.reads.load(Ordering::Relaxed)))
                    .unwrap();
                Some(pair)
            }
        }

        for direct_cancel in [true, false] {
            let (waiting, parked) = mpsc::channel();
            let clock = Arc::new(Driven {
                time: VirtualClock::default(),
                reads: AtomicUsize::new(0),
                waiting,
            });
            let mut capture = VideoCapture::new(NonZeroUsize::MIN, 30, 80).unwrap();
            let hub = capture.hub();
            let source = open_synthetic(&SyntheticOptions::default(), 1, clock.clone()).unwrap();
            let cancel = source.cancellation().unwrap();
            let limit = Duration::from_secs(5);
            capture.start(source, 3000).unwrap();
            let (_, mut reads) = parked.recv_timeout(limit).unwrap();
            for at in [1, 2, 820, 50_000] {
                assert!(clock.time.advance_to(at));
                // 每次推进只读一帧和一次同刻空帧，下一次读取必须等到推进。
                reads += 2;
                assert_eq!(parked.recv_timeout(limit).unwrap(), (at, reads));
                assert_eq!(hub.latest(1).unwrap().captured_at_ms, at);
            }
            if direct_cancel {
                // SPEC-06：源单独取消时没有停机换代，仍须唤醒采集线程并交付故障。
                let wake = hub.frame_wake().unwrap();
                let version = wake.version();
                cancel.cancel();
                assert!(
                    wake.wait(version, limit, std::future::pending()),
                    "冻结时钟下源取消未唤醒采集"
                );
                assert_eq!(hub.latest(1).unwrap_err(), VideoError::SourceLost);
            }
            capture.stop(3000).unwrap();
            assert_eq!(hub.latest(1).unwrap_err(), VideoError::FrameExpired);
        }
    }

    #[test]
    fn projected_schedule_recovers_both_fixture_seeds() {
        for (tid, mode, count) in [
            (false, BlinkMode::Player, 40),
            (true, BlinkMode::Pokemon, 64),
        ] {
            let mut tracker = BlinkTracker::new(mode, 0.9, count, 0.0, None);
            let mut schedule = BlinkSchedule::new(tid);
            for frame in 0..60_000 {
                let ms = frame * 1_000 / u64::from(FPS);
                tracker.push(
                    ms as f64 / 1_000.0,
                    if schedule.frame_index(ms) >= 2 {
                        0.60
                    } else {
                        1.0
                    },
                );
                if tracker.is_finished() {
                    break;
                }
            }
            assert_eq!(tracker.done(), count);
            if tid {
                // 末次眨眼发布时已预读下一次间隔。观测只能恢复预读前的状态。
                let mut observed_state = schedule.rng;
                observed_state.previous_u32();
                assert_eq!(
                    recover_munchlax_seed(&tracker.pokemon_observation().unwrap()).unwrap(),
                    observed_state.state()
                );
            } else {
                let recovered =
                    recover_player_seed(&tracker.player_observation().unwrap(), 0).unwrap();
                let mut rng = Xorshift128::new(recovered);
                rng.next_u32();
                assert_eq!(rng.state(), schedule.rng.state());
            }
        }
    }
}
