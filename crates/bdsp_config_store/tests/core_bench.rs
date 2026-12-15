//! 轮前配置复核与反查后落盘的基准。只在独立临时目录使用合成数据。

#[path = "../../bdsp_automation/tests/support/allocations.rs"]
pub mod allocations;

use bdsp_config_store::{
    configs::{ConfigStore, HuntConfig, HuntDelay},
    delay_store::{DelaySample, DelayStore},
};
use std::{
    fs,
    time::{Duration, Instant},
};

fn report(name: &str, times: &mut [Duration]) {
    times.sort_unstable();
    println!(
        "{name} median={:?} max={:?} n={}",
        times[times.len() / 2],
        times.last().unwrap(),
        times.len()
    );
}

#[test]
#[ignore = "Release 每轮读取定点配置基准"]
fn bench_config_store_hunt() {
    for count in [0, 32] {
        let dir = tempfile::tempdir().unwrap();
        let mut store = ConfigStore::new(dir.path());
        let updates = (1..=count).map(|id| (id, HuntDelay::default())).collect();
        let expected = store
            .save_hunt_with_delay_updates(HuntConfig::default(), &Default::default(), &updates)
            .unwrap();
        let bytes = fs::metadata(dir.path().join("automation/hunt.json"))
            .unwrap()
            .len();
        // SPEC-9C：从已经落盘的现行格式读取，包含每次读盘、重名检查、校验和规范化。
        assert_eq!(store.hunt().unwrap(), expected);
        let mut times = [Duration::ZERO; 101];
        for time in &mut times {
            let start = Instant::now();
            let config = store.hunt().unwrap();
            *time = start.elapsed();
            assert_eq!(config, expected);
        }
        report(&format!("ConfigStore::hunt bytes={bytes}"), &mut times);
    }
}

#[test]
#[ignore = "Release 反查样本追加基准，含同步与原子替换"]
fn bench_delay_store_append() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("automation");
    fs::create_dir(&folder).unwrap();
    let path = folder.join("delay-samples-v1.json");
    let at = "2026-12-13T00:00:00Z";
    for count in [1_000, 10_000, 50_000] {
        let samples: Vec<_> = (1..=count)
            .map(|round_number| DelaySample {
                candidates: vec![72],
                round_number,
                observed_at: Some(at.into()),
                excluded: false,
                extra: Default::default(),
            })
            .collect();
        let input = serde_json::to_vec_pretty(&serde_json::json!({
            "version": 1, "legacy_baselines": {}, "modes": {"387": {"normal": samples}}
        }))
        .unwrap();

        // 每次从相同轮数和字节起步。预热时比较旧样本的非空候选缓冲区地址，量出实际换址数。
        let open = || {
            fs::write(&path, &input).unwrap();
            DelayStore::open(dir.path()).unwrap()
        };
        let mut store = open();
        let addresses: Vec<_> = store
            .mode_samples(387, "normal")
            .iter()
            .map(|sample| sample.candidates.as_ptr())
            .collect();
        let append = |store: &mut DelayStore| {
            store
                .append(387, "normal", vec![73], Some(at.into()), false)
                .unwrap()
        };
        let (expected, stats) = allocations::measured(|| append(&mut store));
        assert_eq!(expected.round_number, count + 1);
        let moved = store
            .mode_samples(387, "normal")
            .iter()
            .zip(addresses)
            .filter(|(sample, address)| sample.candidates.as_ptr() != *address)
            .count();
        let mut times = [Duration::ZERO; 9];
        for time in &mut times {
            let mut store = open();
            let start = Instant::now();
            let added = append(&mut store);
            *time = start.elapsed();
            assert_eq!(added, expected);
        }
        let persisted = DelayStore::open(dir.path()).unwrap();
        assert_eq!(
            persisted.mode_samples(387, "normal"),
            store.mode_samples(387, "normal")
        );
        let bytes = fs::metadata(&path).unwrap().len();
        report(
            &format!("DelayStore::append rows={count} moved={moved} bytes={bytes} {stats:?}"),
            &mut times,
        );
    }
}
