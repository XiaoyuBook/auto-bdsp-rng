//! SPEC-9C：复制候选库的参照与受限追加的文件、回执、重试和展开对照。

use super::*;
use std::{
    fs,
    panic::{AssertUnwindSafe, catch_unwind},
};

impl DelayStore {
    fn append_reference<T>(
        &mut self,
        species: u32,
        mode: &str,
        candidates: Vec<u32>,
        observed_at: Option<String>,
        excluded: bool,
        check: impl FnOnce(&Self, &DelaySample) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        validate_species(species)?;
        validate_mode(species, mode)?;
        self.refresh()?;
        let first = self
            .legacy_baseline(species)
            .map_or(1, |baseline| baseline.next_round_number);
        let round_number = first
            .checked_add(self.mode_samples(species, mode).len() as u64)
            .ok_or_else(|| invalid("Delay 校准轮号已超出可表示范围。"))?;
        let mut sample = DelaySample {
            candidates,
            observed_at,
            excluded,
            round_number,
            extra: Default::default(),
        };
        sample.normalize()?;
        let mut next = self.document.clone();
        next.modes
            .entry(species)
            .or_default()
            .entry(mode.to_owned())
            .or_default()
            .push(sample.clone());
        let pending = Self {
            path: self.path.clone(),
            stamp: self.stamp.clone(),
            document: next,
            revision: self.revision,
        };
        let result = check(&pending, &sample)?;
        self.commit_reference(pending.document)?;
        Ok(result)
    }

    fn commit_reference(&mut self, next: Document) -> Result<(), StoreError> {
        // SPEC-9C：计算回执期间原件可能损坏。戳记变化时只复核原件，
        // 保持回执与候选库一致，校验或发布失败时保留旧缓存和修订号。
        if Self::stamp(&self.path)? != self.stamp {
            Self::load(self.path.clone())?;
        }
        atomic::write_json(&self.path, &next, false)?;
        // 替换已经完成，无法获取元数据时只标记下次重读，不把成功报告成失败。
        self.stamp = Self::stamp(&self.path).ok().flatten();
        self.document = next;
        self.advance_revision();
        Ok(())
    }
}

fn fixture() -> (tempfile::TempDir, DelayStore) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("automation/delay-samples-v1.json");
    fs::create_dir(path.parent().unwrap()).unwrap();
    // SPEC-9C：旧样本轮号允许有间隔。已有的空物种、空模式也是应当保留的磁盘内容。
    let document = serde_json::json!({
        "version": 1,
        "extension": {"empty": [], "values": [1, null, "样本"]},
        "legacy_baselines": {
            "387": {
                "config": {"ewma_alpha": 0.125, "note": "只读"},
                "samples": [{"candidates":[8,7,7], "excluded":false,"round_number":3}],
                "next_round_number": 8,
                "origin": "旧版"
            }
        },
        "modes": {
            "387": {
                "normal": [{"round_number":8,"excluded":true,"candidates":[72],"x":17}],
                "empty": []
            },
            "390": {}
        }
    });
    fs::write(path, serde_json::to_vec(&document).unwrap()).unwrap();
    let mut store = DelayStore::open(dir.path()).unwrap();
    store.note_strategy_commit();
    (dir, store)
}

fn receipt(
    pending: &DelayStore,
    sample: &DelaySample,
) -> Result<(u64, DelaySample, Vec<u8>), StoreError> {
    Ok((
        pending.revision(),
        sample.clone(),
        serde_json::to_vec_pretty(&pending.document)?,
    ))
}

#[test]
fn spec9c_append_matches_snapshot_receipt_revision_and_bytes() {
    let (_baseline, mut reference) = fixture();
    let (dir, mut store) = fixture();
    let mut seed = 0x495d_3217_u32;
    for i in 0..32 {
        let species = [387, 390, 493, 387][i % 4];
        let mode = ["normal", "event", "empty"][i % 3];
        let values: Vec<_> = (0..i % 7)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                seed % 5
            })
            .collect();
        let at = (i % 2 == 0).then(|| " 2026-12-13T02:00:03.125+08:00 ".to_owned());
        let excluded = i % 3 == 0;
        let expected = reference
            .append_reference(species, mode, values.clone(), at.clone(), excluded, receipt)
            .unwrap();
        let actual = store
            .append_checked(species, mode, values, at, excluded, receipt)
            .unwrap();
        assert_eq!(expected, actual, "i={i} seed={seed}");
        assert_eq!(store.revision(), reference.revision());
        assert_eq!(store.revision(), actual.0 + 1);
        let bytes = fs::read(&store.path).unwrap();
        assert_eq!(bytes, fs::read(&reference.path).unwrap());
        assert_eq!(bytes.last(), Some(&b'\n'));
        assert_eq!(&bytes[..bytes.len() - 1], &actual.2);
        let reopened = DelayStore::open(dir.path()).unwrap();
        assert_eq!(
            serde_json::to_vec_pretty(&reopened.document).unwrap(),
            actual.2
        );
    }
}

fn verify_retry(species: u32, mode: &str, fail: impl FnOnce(&mut DelayStore)) {
    let (_baseline, mut reference) = fixture();
    let (_dir, mut store) = fixture();
    let bytes = fs::read(&store.path).unwrap();
    let document = serde_json::to_vec(&store.document).unwrap();
    let stamp = store.stamp.clone();
    let revision = store.revision();
    fail(&mut store);
    assert_eq!(fs::read(&store.path).unwrap(), bytes);
    assert_eq!(serde_json::to_vec(&store.document).unwrap(), document);
    assert!(store.stamp == stamp);
    assert_eq!(store.revision(), revision);

    // SPEC-9C：失败后追加同一条记录，轮号、回执、完整文件和从未失败的对照库一致。
    let expected = reference
        .append_reference(species, mode, vec![9, 4, 9], None, true, receipt)
        .unwrap();
    let actual = store
        .append_checked(species, mode, vec![9, 4, 9], None, true, receipt)
        .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(store.revision(), reference.revision());
    assert_eq!(
        fs::read(&store.path).unwrap(),
        fs::read(&reference.path).unwrap()
    );
}

const BUCKETS: [(u32, &str); 5] = [
    (387, "normal"),
    (387, "empty"),
    (387, "starter"),
    (390, "normal"),
    (493, "normal"),
];

#[test]
fn spec9c_receipt_error_and_unwind_restore_exact_bucket_shape() {
    for (species, mode) in BUCKETS {
        verify_retry(species, mode, |store| {
            let error = store
                .append_checked(species, mode, vec![8], None, false, |pending, sample| {
                    assert_eq!(pending.mode_samples(species, mode).last(), Some(sample));
                    Err::<(), _>(invalid("测试回执失败"))
                })
                .unwrap_err();
            assert!(error.to_string().contains("测试回执失败"));
        });
        verify_retry(species, mode, |store| {
            let panic = catch_unwind(AssertUnwindSafe(|| {
                store.append_checked(
                    species,
                    mode,
                    vec![8],
                    None,
                    false,
                    |_, _| -> Result<(), StoreError> { panic!("测试回执展开") },
                )
            }))
            .unwrap_err();
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"测试回执展开"));
        });
    }
}

#[test]
fn spec9c_revalidation_failure_restores_buckets_and_retries_byte_for_byte() {
    for (species, mode) in BUCKETS {
        for damaged in [
            "{",
            r#"{"version":1,"legacy_baselines":{},"modes":{},"modes":{}}"#,
            r#"{"version":2,"legacy_baselines":{},"modes":{}}"#,
        ] {
            verify_retry(species, mode, |store| {
                let original = fs::read(&store.path).unwrap();
                let error = store
                    .append_checked(species, mode, vec![8], None, false, |pending, sample| {
                        assert_eq!(pending.mode_samples(species, mode).last(), Some(sample));
                        // SPEC-9C：回执已看到本轮时损坏原件，提交前的复核必须拒绝覆盖。
                        fs::write(&pending.path, damaged)?;
                        Ok(())
                    })
                    .unwrap_err();
                assert!(error.to_string().contains("备份原文件"), "{error}");
                assert_eq!(fs::read(&store.path).unwrap(), damaged.as_bytes());
                // 模拟用户恢复备份。复用同一个仓库检查回滚形状，再与无失败参照逐字节比较。
                fs::write(&store.path, original).unwrap();
            });
        }
    }
}

#[cfg(windows)]
#[test]
fn spec9c_refused_atomic_replace_rolls_back_and_retries_byte_for_byte() {
    use std::os::windows::fs::OpenOptionsExt;

    for (species, mode) in BUCKETS {
        verify_retry(species, mode, |store| {
            // 原件可读但不共享删除权，完整写出临时文件后 Windows 拒绝原子替换。
            let _lock = fs::File::options()
                .read(true)
                .share_mode(1)
                .open(&store.path)
                .unwrap();
            let error = store
                .append(species, mode, vec![8], None, false)
                .unwrap_err();
            assert!(matches!(error, StoreError::Io(_)), "{error}");
            assert_eq!(
                fs::read_dir(store.path.parent().unwrap()).unwrap().count(),
                1
            );
        });
    }
}
