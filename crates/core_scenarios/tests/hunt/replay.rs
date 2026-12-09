use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use arbiter::{Clock, VirtualClock};
use bdsp_core_gateway::{CoreGateway, GatewayEventEnvelope, GatewayOptions};
use bdsp_rng::SeedPair64;
use controller_port::{MockEasyConTransport, SwitchButton, SwitchReport};
use serde_json::{Value, json};
use video_hub::{
    CaptureSource, FrameHub, PixelFormat, PlaneLayout, RawFrame,
    synthetic::{Encoding, Fault, Recording, SyntheticSource},
};
use vision_ops::{
    ocr::{MockOcrEngine, OcrPath},
    pixel::RgbaImage,
};

pub const WAIT: Duration = Duration::from_secs(5);
const SIZE: u32 = 64;
const SEED_CONFIG: &str = "config_hunt_replay.json";
const SLOTS: [(&str, &str); 4] = [
    ("seed", "ZL 100\n"),
    ("shiny", "A 100\n"),
    ("reverse", "X 100\n"),
    ("escape", "B 100\n"),
];
const REGIONS: [&str; 9] = [
    "shinyDialog",
    "nature",
    "characteristic",
    "hp",
    "atk",
    "def",
    "spa",
    "spd",
    "spe",
];

struct TestDir(PathBuf);
impl TestDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "bdsp-m2-hunt-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("scripts")).unwrap();
        Self(path)
    }
}
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// 观察工作线程的时钟读取，确保它经过帧游标轮询后再替换 latest，避免固定的墙钟睡眠。
#[derive(Default)]
pub struct PlaybackClock {
    clock: VirtualClock,
    live_since: OnceLock<Instant>,
    sampled: (Mutex<u64>, Condvar),
}
impl PlaybackClock {
    // 眨眼素材按帧送入，结束后让同一个单调原点连续走表。
    pub fn run_live(&self) {
        self.live_since.set(Instant::now()).unwrap();
    }

    fn elapsed_live(&self) -> Duration {
        self.live_since
            .get()
            .map(Instant::elapsed)
            .unwrap_or_default()
    }

    pub fn tick_to(&self, ms: u64) {
        assert!(
            self.clock.advance_to(ms),
            "虚拟时钟回拨 {ms} < {}",
            self.now_ms()
        );
    }
    pub fn observed_reads(&self, count: u64) {
        let (lock, ready) = &self.sampled;
        let start = lock.lock().unwrap();
        let until = *start + count;
        let (guard, _) = ready
            .wait_timeout_while(start, WAIT, |read| *read < until)
            .unwrap();
        assert!(
            *guard >= until,
            "工作线程未越过时钟轮询，虚拟时刻 {}ms",
            self.clock.now_ms()
        );
    }
}
impl Clock for PlaybackClock {
    fn now_ms(&self) -> u64 {
        let now = self.now_us() / 1_000;
        if matches!(
            thread::current().name(),
            Some("automation-run" | "定点判闪")
        ) {
            *self.sampled.0.lock().unwrap() += 1;
            self.sampled.1.notify_all();
        }
        now
    }
    fn now_us(&self) -> u64 {
        self.clock.now_us() + self.elapsed_live().as_micros() as u64
    }
    fn now_instant(&self) -> Instant {
        self.clock.now_instant() + self.elapsed_live()
    }
}

pub fn corpus() -> Value {
    serde_json::from_str(include_str!("../../../test_corpus/rng/blink_40_seed.json")).unwrap()
}

pub fn golden_seed(corpus: &Value) -> SeedPair64 {
    let words: [u32; 4] = std::array::from_fn(|i| {
        u32::from_str_radix(corpus["recoveredState"][i].as_str().unwrap(), 16).unwrap()
    });
    SeedPair64(
        (u64::from(words[0]) << 32) | u64::from(words[1]),
        (u64::from(words[2]) << 32) | u64::from(words[3]),
    )
}

// SyntheticSource 负责文件解码。帧号和帧时间由回放驱动统一写入网关的真实视频总线。
fn recorded_frames(root: &Path) -> Vec<Arc<RawFrame>> {
    let entries = (0..7)
        .map(|kind| {
            let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];
            for y in 0..SIZE {
                for x in 0..SIZE {
                    let pixel = if x < 16 && y < 16 {
                        let a = (x.wrapping_mul(13) ^ y.wrapping_mul(23)) as u8;
                        let b = (x.wrapping_mul(79).wrapping_add(y.wrapping_mul(71))
                            ^ y.wrapping_mul(13)) as u8;
                        let gray = if matches!(kind, 1 | 6) {
                            (((u16::from(a) + u16::from(b) * 2) / 3) as u8)
                                .saturating_add(u8::from(kind == 6))
                        } else {
                            a
                        };
                        [gray, gray, gray, 255]
                    } else {
                        match kind {
                            2 => [220, 25, 25, 255],
                            3 => [29, 73, 127, 255],
                            4 => [140, 80, 33, 255],
                            5 => [127, 73, 29, 255],
                            _ => [86, 86, 86, 255],
                        }
                    };
                    let i = ((y * SIZE + x) * 4) as usize;
                    pixels[i..i + 4].copy_from_slice(&pixel);
                }
            }
            let path = root.join(format!("screen-{kind}.rgba"));
            fs::write(&path, pixels).unwrap();
            Recording {
                path,
                at_ms: Some(kind),
                encoding: Encoding::Raw {
                    width: SIZE,
                    height: SIZE,
                    format: PixelFormat::Rgba8,
                    planes: vec![PlaneLayout {
                        offset: 0,
                        stride: (SIZE * 4) as usize,
                    }],
                },
            }
        })
        .collect::<Vec<_>>();
    let mut source =
        SyntheticSource::recordings("hunt-replay", 1, &entries, 1000, false, Fault::None).unwrap();
    (0..entries.len())
        .map(|_| source.next_frame(1000).unwrap())
        .collect()
}

pub struct Replay {
    pub core: CoreGateway,
    pub clock: Arc<PlaybackClock>,
    pub serial: MockEasyConTransport,
    pub last_blink_ms: u64,
    events: mpsc::Receiver<GatewayEventEnvelope>,
    frames: Vec<Arc<RawFrame>>,
    seq: u64,
    _dir: TestDir,
}
impl Replay {
    pub fn new(
        ocr: impl Fn(&RgbaImage, OcrPath, &MockEasyConTransport) -> String + Send + Sync + 'static,
        configure: impl FnOnce(&mut GatewayOptions),
    ) -> Self {
        let dir = TestDir::new();
        let frames = recorded_frames(&dir.0);
        for (slot, text) in SLOTS {
            fs::write(dir.0.join("scripts").join(format!("{slot}.txt")), text).unwrap();
        }
        let clock = Arc::new(PlaybackClock::default());
        let serial = MockEasyConTransport::new();
        let ocr_serial = serial.clone();
        let mut options = GatewayOptions::new(&dir.0, dir.0.join("scripts"));
        options.clock = Some(clock.clone());
        options.ocr = Some(Arc::new(MockOcrEngine::new(move |image, path| {
            Ok((ocr(image, path, &ocr_serial), 0.99))
        })));
        configure(&mut options);
        let core = CoreGateway::new(options).unwrap();
        core.controller_port()
            .connect_with("VIRTUAL-EASYCON", Box::new(serial.clone()))
            .unwrap();
        let events = core.subscribe_events();
        let mut replay = Self {
            core,
            clock,
            serial,
            last_blink_ms: 0,
            events,
            frames,
            seq: 0,
            _dir: dir,
        };
        replay.frame(1, 0);
        let snapshot = replay.request("devices.captureSnapshot", json!({}));
        let rect = json!({"x":0,"y":0,"w":16,"h":16});
        let draft = replay.request("config.captureTemplate", json!({"configId":SEED_CONFIG,"rect":rect,"frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"]}));
        replay.request("config.saveSeed", json!({"mode":"create","templateDraftId":draft["draftId"],"config":{"id":SEED_CONFIG,"kind":"normal","roi":rect,"threshold":0.9,"npc":0}}));
        for (i, name) in REGIONS.into_iter().enumerate() {
            replay.request("ocr.setRegion", json!({"id":name,"rect":{"x":26,"y":(i * 4) as u32,"w":(10 + i) as u32,"h":4},"frameId":snapshot["frameId"],"sourceId":snapshot["sourceId"]}));
        }
        replay.request("devices.releaseSnapshot", json!({}));
        replay
    }

    #[track_caller]
    pub fn request(&self, name: &str, args: Value) -> Value {
        self.core
            .request(name, args)
            .unwrap_or_else(|err| panic!("{name}: {err:?}"))
    }

    #[track_caller]
    pub fn event(&self, expected: &str, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + WAIT;
        let mut recent = Vec::new();
        loop {
            let event = self
                .events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|_| panic!("等待 {expected} 超时，已收到 {recent:?}"))
                .event;
            if event["type"] == expected && predicate(&event) {
                return event;
            }
            if recent.len() >= 12 {
                recent.remove(0);
            }
            recent.push(event);
        }
    }

    pub fn frame(&mut self, ms: u64, kind: usize) {
        let hub = self.core.frame_hub();
        self.seq += 1;
        let mut frame = self.frames[kind].as_ref().clone();
        frame.frame_id = self.seq;
        frame.frame_seq = self.seq;
        frame.captured_at_ms = ms;
        frame.video_generation = hub.generation();
        hub.publish(Arc::new(frame)).unwrap();
        self.clock.tick_to(ms);
    }

    pub fn capture(&mut self, round: u32, corpus: &Value) -> u64 {
        self.clock.observed_reads(3);
        let start = self.clock.now_ms() + 20;
        let progress = corpus["progress"].as_array().unwrap();
        let as_ms = |seconds: &Value| (seconds.as_f64().unwrap() * 1000.0).round() as u64;
        let mut done = 0;
        for sample in corpus["frameScores"].as_array().unwrap() {
            let offset = as_ms(&sample[0]);
            let at = start + offset;
            let next_blink = progress
                .get(done)
                .is_some_and(|item| offset == as_ms(&item[0]));
            let before = self.reports().len();
            let closed = sample[1].as_f64().unwrap() < 0.9;
            // 第二段闭眼保持相同匹配分数，亮度偏移使 ROI 去重不吞双眨。
            self.frame(
                at,
                if !closed {
                    0
                } else if next_blink {
                    1
                } else {
                    6
                },
            );
            if done == 40 && !closed {
                return at;
            }
            if next_blink {
                done += 1;
                self.last_blink_ms = at;
                self.event("capture.progress", |event| {
                    event["round"] == round && event["done"] == done && event["mode"] == "seed"
                });
                if done < 40 && done % 10 == 0 {
                    self.release_after(before, |r| r.buttons == [SwitchButton::L]);
                } else {
                    self.clock.observed_reads(2);
                }
            } else {
                self.clock.observed_reads(3);
            }
        }
        panic!("黄金语料缺少末次眨眼");
    }

    pub fn confirm_zoom_and_recover(
        &mut self,
        from: usize,
        reads: &std::sync::atomic::AtomicUsize,
    ) -> usize {
        // 先等每次 OCR 取走对应的帧，再送下一帧；用虚拟时钟跨过按键等待。
        let observe = |wanted| {
            let deadline = Instant::now() + WAIT;
            while reads.load(Ordering::Relaxed) < wanted {
                assert!(Instant::now() < deadline, "缩放探针没有读取第 {wanted} 帧");
                thread::yield_now();
            }
        };
        observe(1);
        self.frame(self.clock.now_ms() + 100, 2);
        observe(2);
        self.clock.observed_reads(3);
        self.clock.tick_to(self.clock.now_ms() + 2_000);
        let first = self.release_after(from, |report| report.buttons == [SwitchButton::Home]);
        self.clock.observed_reads(3);
        self.clock.tick_to(self.clock.now_ms() + 50);
        let second = self.release_after(first, |report| report.buttons == [SwitchButton::Home]);
        self.clock.observed_reads(3);
        let ready = self.clock.now_ms() + 1_000;
        self.clock.tick_to(ready);
        self.clock.observed_reads(3);
        self.frame(ready + 110, 0);
        observe(3);
        self.frame(ready + 220, 2);
        observe(4);
        second
    }

    pub fn reports(&self) -> Vec<SwitchReport> {
        self.serial.reports()
    }

    #[track_caller]
    pub fn pressed_index(
        &self,
        before: usize,
        is_expected: impl Fn(&SwitchReport) -> bool,
    ) -> usize {
        let deadline = Instant::now() + WAIT;
        for index in before.. {
            assert!(
                self.serial.wait_for_reports(index + 1, deadline),
                "没有发出按键，报文：{:?}",
                self.reports()
            );
            let reports = self.reports();
            if reports[index] != SwitchReport::NEUTRAL {
                assert!(
                    is_expected(&reports[index]),
                    "意外串口报告 {:?}",
                    reports[index]
                );
                return index;
            }
        }
        unreachable!()
    }

    #[track_caller]
    pub fn release_after(
        &self,
        before: usize,
        is_expected: impl Fn(&SwitchReport) -> bool,
    ) -> usize {
        let pressed = self.pressed_index(before, is_expected);
        // 按下成功后，等待脚本建立租期，再推进虚拟时钟直至松开。
        for _ in 0..3 {
            if self.reports().len() > pressed + 1 {
                break;
            }
            self.clock.observed_reads(3);
            self.clock.tick_to(self.clock.now_ms() + 110);
            if self
                .serial
                .wait_for_reports(pressed + 2, Instant::now() + Duration::from_millis(30))
            {
                break;
            }
        }
        assert_eq!(self.reports()[pressed + 1], SwitchReport::NEUTRAL);
        pressed + 2
    }

    pub fn shutdown(&self) {
        self.core.shutdown_drain().unwrap();
    }
}
