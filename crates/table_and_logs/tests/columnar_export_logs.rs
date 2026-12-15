use std::{
    fs,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use table_and_logs::*;

struct Columns {
    group: Vec<u8>,
    index: Vec<u32>,
}

impl ColumnStore for Columns {
    type Row = (u8, u32);
    fn len(&self) -> usize {
        self.index.len()
    }
    fn row(&self, i: usize) -> Self::Row {
        (self.group[i], self.index[i])
    }
}

#[test]
fn million_rows_sort_filter_and_repeated_pages() {
    const N: u32 = 1_000_000;
    let index = (0..N)
        .map(|i| (u64::from(i) * 524_287 % u64::from(N)) as u32)
        .collect::<Vec<_>>();
    let group = index.iter().map(|x| (x % 4) as u8).collect();
    let table = ColumnarTable::new(Columns { group, index }).unwrap();
    let start = Instant::now();
    let sorted = table.sorted(&[
        SortKey {
            direction: SortDirection::Ascending,
            compare: |c, a, b| c.group[a].cmp(&c.group[b]),
        },
        SortKey {
            direction: SortDirection::Descending,
            compare: |c, a, b| c.index[a].cmp(&c.index[b]),
        },
    ]);
    let sort_time = start.elapsed();
    assert_eq!(sorted.len(), N as usize);
    assert!(std::ptr::eq(table.columns(), sorted.columns()));
    assert_eq!(
        sorted.page(249_999, 3),
        [(0, 0), (1, 999_997), (1, 999_993)]
    );
    let filtered = sorted.filtered(|c, i| c.group[i] == 3);
    assert_eq!(filtered.len(), 250_000);
    assert_eq!(
        filtered.find_prefix(|c, i| 500_003.cmp(&c.index[i])),
        Some(124_999)
    );
    assert!(filtered.page(usize::MAX, usize::MAX).is_empty());
    let page_start = Instant::now();
    for offset in (0..249_000).step_by(53) {
        let page = filtered.page(offset, 37);
        assert_eq!(page.len(), 37);
        assert_eq!(page[0], (3, N - 1 - 4 * offset as u32));
    }
    let page_time = page_start.elapsed();
    eprintln!("{N} 行排序 {sort_time:?}，约 4700 次 37 行分页 {page_time:?}");
    // 调试构建及共享 CI 有额外开销，使用宽裕的整体回归阈值。
    let max_secs = if cfg!(debug_assertions) { 25 } else { 3 };
    assert!(start.elapsed() < Duration::from_secs(max_secs));
    assert!(page_time < Duration::from_secs(3));
}

struct TextColumn(Vec<&'static str>);
impl ColumnStore for TextColumn {
    type Row = &'static str;
    fn len(&self) -> usize {
        self.0.len()
    }
    fn row(&self, i: usize) -> Self::Row {
        self.0[i]
    }
}

#[test]
fn utf8_prefix_finds_first_row_in_both_directions() {
    let table = ColumnarTable::new(TextColumn(vec!["字乙", "字甲", "甲", "A", "字乙"])).unwrap();
    for (direction, expected) in [
        (SortDirection::Ascending, 1),
        (SortDirection::Descending, 1),
    ] {
        let view = table.sorted(&[SortKey {
            direction,
            compare: |c, a, b| c.0[a].cmp(c.0[b]),
        }]);
        assert_eq!(
            view.find_text_prefix("字", direction, |c, i| c.0[i]),
            Some(expected)
        );
        assert_eq!(view.find_text_prefix("", direction, |c, i| c.0[i]), Some(0));
        assert_eq!(view.find_text_prefix("无", direction, |c, i| c.0[i]), None);
        let first_equal = view
            .find_text_prefix("字乙", direction, |c, i| c.0[i])
            .unwrap();
        assert_eq!(view.physical_index(first_equal), Some(0));
    }
}

#[test]
fn cancellation_while_streaming_keeps_existing_destination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("旧 文件.csv");
    fs::write(&path, "原文件").unwrap();
    let job = ExportJob::default();
    let status = job.control();
    let (writing_tx, writing_rx) = mpsc::channel();
    let (continue_tx, continue_rx) = mpsc::channel();
    let writer = thread::spawn({
        let path = path.clone();
        move || {
            let mut row = 0;
            let rows = std::iter::from_fn(move || {
                row += 1;
                if row == 2 {
                    writing_tx.send(()).unwrap();
                    continue_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }
                (row <= 2).then_some(["新行"])
            });
            job.prepare(path, DelimitedFormat::Csv, &["值"], rows)
        }
    });
    writing_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(status.stage(), ExportStage::Preparing);
    assert!(status.cancel());
    assert!(!status.cancel());
    continue_tx.send(()).unwrap();
    assert!(matches!(
        writer.join().unwrap(),
        Err(ExportError::Cancelled)
    ));
    assert_eq!(status.stage(), ExportStage::Cancelled);
    assert_eq!(fs::read_to_string(path).unwrap(), "原文件");
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn export_atomically_replaces_chinese_path_and_formats_tsv_clipboard() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("会话 导出");
    fs::create_dir(&nested).unwrap();
    let dst = nested.join("结果 数据.csv");
    fs::write(&dst, "original").unwrap();
    let job = ExportJob::default();
    let stage = job.control();
    let pending = job
        .prepare(
            &dst,
            DelimitedFormat::Csv,
            &["键", "值"],
            [["上,下", "引号\"\n行"]],
        )
        .unwrap();
    assert_eq!(stage.stage(), ExportStage::Saving);
    assert_eq!(fs::read_to_string(&dst).unwrap(), "original");
    assert!(!stage.cancel());
    assert_eq!(pending.commit().unwrap().rows, 1);
    assert_eq!(stage.stage(), ExportStage::Completed);
    let mut csv = csv::Reader::from_path(&dst).unwrap();
    assert_eq!(
        csv.records().next().unwrap().unwrap(),
        vec!["上,下", "引号\"\n行"]
    );
    let clipboard = format_clipboard(
        DelimitedFormat::Tsv,
        &["键", "值"],
        [["中\t间", "两\"行\n"]],
        128,
    )
    .unwrap();
    assert_eq!(clipboard.rows, 1);
    assert_eq!(clipboard.text, "键\t值\r\n\"中\t间\"\t\"两\"\"行\n\"\r\n");
    assert!(matches!(
        format_clipboard(DelimitedFormat::Tsv, &["中"], [["文"]], 3),
        Err(ExportError::ClipboardLimit)
    ));
}

#[test]
fn saving_failure_or_unapproved_snapshot_preserves_target() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("已有文件夹");
    fs::create_dir(&target).unwrap();
    let job = ExportJob::default();
    let status = job.control();
    let pending = job
        .prepare(&target, DelimitedFormat::Tsv, &["key"], [["data"]])
        .unwrap();
    assert!(pending.commit().is_err());
    assert!(target.is_dir());
    assert_eq!(status.stage(), ExportStage::Failed);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    let job = ExportJob::default();
    let status = job.control();
    assert!(matches!(
        job.prepare_guarded(&target, DelimitedFormat::Tsv, &["key"], [["data"]], |_| {}),
        Err(ExportError::Cancelled)
    ));
    assert_eq!(status.stage(), ExportStage::Cancelled);
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}

#[test]
fn query_sequence_gap_and_persist_complete_utf8_diagnostics() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("会话 日志.jsonl");
    let hub = LogHub::open_session(3, &path).unwrap();
    let round = RoundKey::new("r", 2);
    for i in 0..5 {
        let mut msg = LogMessage::new(
            99 - i,
            if i % 2 == 0 {
                LogLevel::Warn
            } else {
                LogLevel::Debug
            },
            "video",
            "中文日志",
        );
        msg.context.insert("测量".into(), json!({"score": i}));
        msg.raw_details = Some(json!(["DéTAIL", i]));
        if i != 3 {
            msg = msg.with_round(&round);
        }
        let result = hub.publish(msg);
        assert_eq!(result.entry.log_seq, i + 1);
        assert!(result.persistence_error.is_none());
    }
    let page = hub.query(LogQuery {
        since_seq: Some(1),
        run_id: Some("r"),
        round: Some(2),
        keyword: Some("détail"),
        level: Some(LogLevel::Warn),
        min_level: Some(LogLevel::Info),
        sources: Some(&["video"]),
    });
    assert_eq!(
        (page.oldest_seq, page.latest_seq, page.gap),
        (Some(3), 5, Some(LogGap::Evicted))
    );
    assert_eq!(
        page.entries.iter().map(|e| e.log_seq).collect::<Vec<_>>(),
        [3, 5]
    );
    let page = hub.query(LogQuery {
        since_seq: Some(2),
        ..LogQuery::default()
    });
    assert_eq!(page.gap, None);
    let page = hub.query(LogQuery {
        since_seq: Some(10),
        ..LogQuery::default()
    });
    assert_eq!(page.gap, Some(LogGap::Ahead));
    assert_eq!(page.entries.len(), 3);
    let page = hub.query(LogQuery {
        since_seq: Some(4),
        ..LogQuery::default()
    });
    assert_eq!(page.entries[0].log_seq, 5);
    hub.flush().unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let all = text
        .lines()
        .map(|line| serde_json::from_str::<LogEntry>(line).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(all.len(), 5);
    assert_eq!(all[0].message.context["测量"]["score"], 0);
    assert_eq!(all[4].message.summary, "中文日志");
    assert!(LogHub::open_session(3, &path).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), text);
}

struct NumericColumn(Vec<u64>);
impl ColumnStore for NumericColumn {
    type Row = u64;
    fn len(&self) -> usize {
        self.0.len()
    }
    fn row(&self, i: usize) -> Self::Row {
        self.0[i]
    }
}

#[test]
fn unsigned_prefix_uses_numeric_order_across_decimal_lengths() {
    let table =
        ColumnarTable::new(NumericColumn(vec![0, 1, 15, 21, 100, 181, 201, u64::MAX])).unwrap();
    for (direction, expected) in [
        (SortDirection::Ascending, 1),
        (SortDirection::Descending, 0),
    ] {
        let view = table.sorted(&[SortKey {
            direction,
            compare: |c, a, b| c.0[a].cmp(&c.0[b]),
        }]);
        assert_eq!(
            view.find_unsigned_prefix("1", direction, |c, i| c.0[i]),
            Some(expected)
        );
        let max = view
            .find_unsigned_prefix("18446744073709551615", direction, |c, i| c.0[i])
            .unwrap();
        assert_eq!(view.row(max), Some(u64::MAX));
        assert_eq!(
            view.find_unsigned_prefix("18446744073709551616", direction, |c, i| c.0[i]),
            None
        );
        assert_eq!(
            view.find_unsigned_prefix("01", direction, |c, i| c.0[i]),
            None
        );
    }
}

#[test]
#[ignore = "Release 日志发布吞吐基准"]
fn bench_log_hub_publish() {
    const BATCH: usize = 10_000;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    let key = RoundKey::new("bench-hunt", 1);
    let message = LogMessage::new(
        1_700_000_000_000,
        LogLevel::Info,
        "hunt",
        "校正成功，准备按触发帧锁定下一候选",
    )
    .with_round(&key);
    // 网关使用一万条内存环。另测 LogHub 自带写端，消息构造和最终同步均在批次外。
    for (name, hub) in [
        ("memory", LogHub::new(BATCH)),
        ("jsonl", LogHub::open_session(BATCH, &path).unwrap()),
    ] {
        let batch = || {
            let messages = vec![message.clone(); BATCH];
            let start = Instant::now();
            for message in messages {
                assert!(hub.publish(message).persistence_error.is_none());
            }
            start.elapsed()
        };
        batch();
        let mut times = [Duration::ZERO; 9];
        for time in &mut times {
            *time = batch();
        }
        hub.flush().unwrap();
        let page = hub.query(LogQuery::default());
        assert_eq!(page.latest_seq, (BATCH * (times.len() + 1)) as u64);
        assert_eq!(page.entries.len(), BATCH);
        times.sort_unstable();
        let median = times[times.len() / 2];
        println!(
            "LogHub::publish {name} batch={BATCH} median={median:?} max={:?} n={} rows/s={:.0}",
            times.last().unwrap(),
            times.len(),
            BATCH as f64 / median.as_secs_f64()
        );
    }
}
