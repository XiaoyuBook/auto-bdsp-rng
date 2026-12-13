//! SPEC-09、SPEC-9C：样本页与估算读取同一序列，模式独立，旧版基线可跨页参与。

use bdsp_automation::delay::{delay_samples, estimate_delay};
use bdsp_config_store::{
    configs::HuntDelay,
    delay_store::{DelayStore, DelayStrategy, MultiCandidatePolicy},
};
use bdsp_rng::delay::DelaySampleStatus::{Ambiguous, Empty, Excluded, OutsideWindow, Used};
use std::fs;

#[test]
fn skipped_rows_consume_the_same_window_as_estimation() {
    let root = std::env::temp_dir().join(format!("bdsp-delay-pages-{}", std::process::id()));
    let dir = root.join("automation");
    let file = dir.join("delay-samples-v1.json");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&dir).unwrap();
    fs::write(
        &file,
        r#"{
        "version":1,
        "legacy_baselines":{"387":{"config":{},"next_round_number":3,"samples":[
            {"round_number":1,"candidates":[68],"excluded":false},
            {"round_number":2,"candidates":[70],"excluded":false}
        ]}},
        "modes":{"387":{
            "normal":[
                {"round_number":3,"candidates":[72,72],"excluded":false},
                {"round_number":4,"candidates":[76,74],"excluded":false},
                {"round_number":5,"candidates":[80],"excluded":true},
                {"round_number":6,"candidates":[],"excluded":false}
            ],
            "starter":[{"round_number":3,"candidates":[60],"excluded":false}]
        }}
    }"#,
    )
    .unwrap();
    let store = DelayStore::open(&root).unwrap();
    fs::remove_file(file).unwrap();
    fs::remove_dir(dir).unwrap();
    fs::remove_dir(root).unwrap();

    for (starter, strategy, multi, estimate, expected) in [
        (
            false,
            DelayStrategy::Mean,
            MultiCandidatePolicy::Ignore,
            71,
            vec![Empty, Excluded, Ambiguous, Used, Used, OutsideWindow],
        ),
        (
            false,
            DelayStrategy::Mean,
            MultiCandidatePolicy::Weighted,
            74,
            vec![Empty, Excluded, Used, Used, OutsideWindow, OutsideWindow],
        ),
        (
            false,
            DelayStrategy::Last,
            MultiCandidatePolicy::Weighted,
            72,
            vec![
                Empty,
                Excluded,
                Ambiguous,
                Used,
                OutsideWindow,
                OutsideWindow,
            ],
        ),
        (
            true,
            DelayStrategy::Mean,
            MultiCandidatePolicy::Weighted,
            65,
            vec![Used, Used, OutsideWindow],
        ),
    ] {
        let policy = HuntDelay {
            strategy,
            window: 2,
            multi_candidate_policy: Some(multi),
            ..Default::default()
        };
        assert_eq!(
            estimate_delay(&store, &policy, 387, starter).unwrap(),
            estimate
        );
        // 每次翻页从同一份库重新取数，偏移在基线两侧都必须消耗已看过的有效轮次。
        for offset in 0..=expected.len() {
            for limit in 1..=expected.len() {
                let (total, rows) = delay_samples(&store, &policy, 387, starter);
                assert_eq!(total, expected.len());
                let page: Vec<_> = rows
                    .skip(offset)
                    .take(limit)
                    .map(|(s, status)| (s.round_number, status))
                    .collect();
                let wanted: Vec<_> = (offset..total)
                    .take(limit)
                    .map(|index| ((total - index) as u64, expected[index]))
                    .collect();
                assert_eq!(page, wanted, "offset={offset}, limit={limit}, {policy:?}");
            }
        }
    }
}
