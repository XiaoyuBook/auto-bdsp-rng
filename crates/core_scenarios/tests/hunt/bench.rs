//! SPEC-03/07/09/21：用真实网关、黄金眨眼和模拟串口串行回放。计量和计时分开运行。

use super::*;
use arbiter::Clock;
use bdsp_rng::blink::{AdvAnchor, AdvanceMode, project_adv, time_to_adv_sec};

const CASES: [(&str, u64, u32); 4] = [
    ("dense", 200_000, 3),
    ("sparse", 1_000_000, 1),
    ("sync", 200_000, 1),
    ("overflow", 3_200_001, 1),
];

fn settings(kind: &str, frames: u64, rounds: u32) -> Value {
    let mut setup = config(vec![json!({})]);
    setup["range"] = json!(frames - 1);
    setup["maxWait"] = json!(frames - 1);
    setup["loop"] = json!({"kind":"count","count":rounds});
    setup["delay"] = json!({"strategy":"fixed","base":0,"nextEstimate":0,"window":5});
    setup["scripts"] = json!({"shiny":"shiny.txt","seed":"seed.txt"});
    if kind == "sync" {
        setup["syncMode"] = json!("sync");
        setup["syncNature"] = json!("固执");
        setup["target"]["groups"] = json!([{"height":[0,254]},{"height":[255,255]}]);
    } else if kind == "sparse" {
        setup["target"]["groups"] = json!([{"shiny":"either"}]);
    }
    setup
}

#[derive(Default)]
struct Sample {
    lock_us: u128,
    margin_us: u64,
    missed: u64,
    peak: isize,
    history: isize,
    residual: isize,
    block_allocations: usize,
}

fn replay_search(kind: &str, frames: u64, rounds: u32, memory: bool, live: bool) -> Sample {
    let samples = corpus();
    let setup = settings(kind, frames, rounds);
    if memory {
        allocations::begin();
    }
    let mut result = Sample::default();
    {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let (send, receive) = mpsc::channel();
        let clock = replay.clock.clone();
        replay.serial.observe_reports(move |report| {
            if report.buttons == [SwitchButton::A] {
                send.send(clock.now_us()).unwrap();
            }
        });
        let run = replay.request("hunt.start", json!({"config":setup}));
        let mut fence = 0;
        let mut locked = Vec::new();
        let base = allocations::sample().live;
        if memory {
            // SPEC-21：观察单表满块轻量键数组大小的分配。整进程还可能有其它同尺寸申请。
            type Key = (u32, bdsp_rng::generator::Lead, u32, u32);
            allocations::watch_size(16_384 * size_of::<Key>());
        }
        for round in 1..=rounds {
            replay.event("round.started", |e| e["summary"]["round"] == round);
            if round > 1 {
                replay.release_after(fence, |r| r.buttons == [SwitchButton::Zl]);
            }
            let (now, solve) = replay.capture_timed(round, &samples);
            if live {
                replay.clock.run_live();
            }
            let snapshot = replay.event("search.snapshot", |_| true);
            let lock = replay.event("target.locked", |_| true);
            result.lock_us = result.lock_us.max(solve.elapsed().as_micros());
            let raw = snapshot["snapshot"]["rawCount"].as_u64().unwrap();
            match kind {
                "sync" => assert_eq!(raw, 2 * frames),
                "sparse" => assert!(raw > 0 && raw < frames),
                _ => assert_eq!(raw, frames),
            }
            let progress = replay.event("progress", |_| true);
            let trigger = progress["progress"]["triggerAdv"].as_u64().unwrap();
            assert_eq!(lock["candidate"]["adv"], trigger);
            locked.push(lock["candidate"].clone());
            if !live && trigger > 0 {
                let eta = progress["progress"]["etaMs"].as_f64().unwrap();
                replay.clock.tick_to(now + eta.ceil() as u64);
            }
            let pressed = receive.recv_timeout(replay::WAIT).unwrap();
            let anchor = AdvAnchor {
                state: golden_seed(&samples).into(),
                advances: 0,
                measured_at_sec: replay.last_blink_ms as f64 / 1000.,
                mode: AdvanceMode::Tracking { npc: 0 },
            };
            assert_eq!(project_adv(&anchor, pressed as f64 / 1e6), Some(trigger));
            let next = time_to_adv_sec(&anchor, trigger + 1).unwrap();
            let margin = (next * 1e6).round() as u64 - pressed;
            result.margin_us = if round == 1 {
                margin
            } else {
                result.margin_us.min(margin)
            };
            // 单表每帧都命中的走表场景中，锁定 Adv 即从末眨到锁帧间错过的候选数。
            if live {
                result.missed += trigger;
            } else if kind != "sparse" {
                assert_eq!(trigger, 0);
            }
            fence = replay.release_after(replay.capture_fence, |r| r.buttons == [SwitchButton::A]);
        }
        let stop = replay.event("run.stopped", |_| true);
        assert_eq!(stop["report"]["code"], "completed", "{stop}");
        result.peak = allocations::sample().peak - base;
        result.block_allocations = allocations::sample().matching_allocations;
        for (index, candidate) in locked.iter().enumerate() {
            let page = replay.request(
                "records.candidates",
                json!({"runId":run["runId"],"round":index+1,"candidateId":candidate["id"],"offset":0,"limit":1}),
            );
            assert_eq!(&page["rows"][0], candidate, "{page}");
            if kind != "sparse" {
                assert_eq!(page["total"], 200_000);
            }
        }
        // run.stopped 可能先于工作线程释放键数组。排空后账本仍可持有历史列，此时取稳态。
        replay.shutdown();
        result.history = allocations::sample().live - base;
    }
    if memory {
        result.residual = allocations::end().live;
    }
    result
}

fn stats<T: Ord + Copy>(samples: &[Sample; 5], get: impl Fn(&Sample) -> T) -> (T, T) {
    let mut values: [_; 5] = std::array::from_fn(|i| get(&samples[i]));
    values.sort_unstable();
    (values[2], values[4])
}

#[test]
#[ignore = "Release 分列搜索临时堆峰值、累计历史和关闭残留"]
fn bench_search_memory() {
    for (kind, frames, rounds) in CASES {
        replay_search(kind, frames, rounds, false, false);
        let samples = std::array::from_fn(|_| replay_search(kind, frames, rounds, true, false));
        println!(
            "search_memory {kind} frames={frames} rounds={rounds} n=5 B(median,max) peak={:?} history={:?} temporary={:?} residual={:?} block_size_allocations={:?}",
            stats(&samples, |s| s.peak),
            stats(&samples, |s| s.history),
            stats(&samples, |s| s.peak - s.history),
            stats(&samples, |s| s.residual),
            stats(&samples, |s| s.block_allocations),
        );
    }
}

#[test]
#[ignore = "Release 末眨到锁帧、串口首键余量及搜索取消响应"]
fn bench_last_blink_to_input() {
    for (kind, frames, rounds) in CASES {
        let live = kind == "overflow";
        let samples = std::array::from_fn(|_| replay_search(kind, frames, rounds, false, live));
        println!(
            "last_blink_to_input {kind} live={live} frames={frames} rounds={rounds} n=5 (median,max) lock_us={:?} margin_us={:?} missed={:?}",
            stats(&samples, |s| s.lock_us),
            stats(&samples, |s| s.margin_us),
            stats(&samples, |s| s.missed),
        );
    }
    let mut times = [Duration::ZERO; 5];
    for time in &mut times {
        let mut replay = Replay::new(|_, _, _| String::new(), |_| {});
        let config = settings("overflow", 3_200_001, 1);
        replay.request("hunt.start", json!({"config":config}));
        replay.capture(1, &corpus());
        replay.event("phase", |e| e["phase"] == "search");
        let start = Instant::now();
        replay.core.emergency_stop();
        let stop = replay.event("run.stopped", |_| true);
        *time = start.elapsed();
        assert_eq!(stop["report"]["inputsStopped"], true);
        assert!(
            replay.reports()[replay.capture_fence..]
                .iter()
                .all(|r| r.buttons.is_empty())
        );
        replay.shutdown();
    }
    times.sort_unstable();
    println!("cancel_search n=5 median={:?} max={:?}", times[2], times[4]);
}
