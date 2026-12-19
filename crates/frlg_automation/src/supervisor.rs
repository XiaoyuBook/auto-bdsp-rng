//! 阶段标记监督（原版“标签故障保护”，见 frlg-auto-rng `tools/patches/easycon164a-label-supervision*.patch`）。
//!
//! 2.0 脚本在识图等待前后输出 `FRLG_STAGE|BEGIN|…|!`、`END`、`PROGRESS`、`THRESHOLD`、`FAIL` 标记。
//! 开启监督时，阶段超出预算仍未结束或推进、或脚本主动报告失败，运行立即停止。
//! 原版另在停止时保存故障截图并监视采集卡是否停帧，这里只给出原因，截图与采集状态由宿主负责。

use std::collections::HashMap;

const PREFIX: &str = "FRLG_STAGE|";
const TERMINATOR: &str = "|!";
/// 原版对预算的上限：24 小时。
const MAX_TIMEOUT_MS: i64 = 24 * 60 * 60 * 1000;

/// 一次阶段登记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageMarker {
    pub stage_id: String,
    pub retry_group: String,
    /// 0 表示只登记不计时。
    pub timeout_ms: u64,
    pub description: String,
}

/// 从脚本输出解析出的一个标记。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Marker {
    Begin(StageMarker),
    End(String),
    Progress(String),
    Threshold(String, i64),
    Fail(String, Option<String>),
}

/// 解析一条 `PRINT` 文字中的所有完整标记。格式无效的 `BEGIN` 与原版一样忽略。
pub fn parse_markers(line: &str) -> Vec<Marker> {
    let mut markers = Vec::new();
    let mut rest = line;
    while let Some(start) = rest.find(PREFIX) {
        let body = &rest[start + PREFIX.len()..];
        let Some(end) = body.find(TERMINATOR) else {
            break;
        };
        if let Some(marker) = parse_marker(&body[..end]) {
            markers.push(marker);
        }
        rest = &body[end + TERMINATOR.len()..];
    }
    markers
}

fn parse_marker(text: &str) -> Option<Marker> {
    let parts: Vec<&str> = text.split('|').collect();
    if parts.len() < 2 {
        return None;
    }
    match parts[0] {
        "END" => Some(Marker::End(parts[1].to_owned())),
        "PROGRESS" => Some(Marker::Progress(parts[1].to_owned())),
        "THRESHOLD" if parts.len() >= 3 => parts[2]
            .trim()
            .parse()
            .ok()
            .map(|value| Marker::Threshold(parts[1].to_owned(), value)),
        "FAIL" => Some(Marker::Fail(
            parts[1].to_owned(),
            parts.get(2).map(|reason| (*reason).to_owned()),
        )),
        "BEGIN" if parts.len() >= 9 => {
            let timeout: i64 = parts[3].trim().parse().ok()?;
            let labels = parts[8]
                .split_once(';')
                .filter(|(op, _)| matches!(*op, "OR" | "AND"))
                .map_or(parts[8], |(_, labels)| labels);
            if !(0..=MAX_TIMEOUT_MS).contains(&timeout)
                || !labels.split(',').any(|label| !label.is_empty())
            {
                return None;
            }
            Some(Marker::Begin(StageMarker {
                stage_id: parts[1].to_owned(),
                retry_group: parts[2].to_owned(),
                timeout_ms: timeout as u64,
                description: parts[5].to_owned(),
            }))
        }
        _ => None,
    }
}

#[derive(Debug)]
struct Active {
    marker: StageMarker,
    last_progress_ms: u64,
}

/// 运行中的监督状态。时间为宿主的单调毫秒。
#[derive(Debug, Default)]
pub struct StageSupervisor {
    enabled: bool,
    active: Option<Active>,
    group_starts: HashMap<String, u64>,
    fault: Option<String>,
    /// 故障来自脚本的 `FAIL` 标记（而非宿主计时）。
    failed: bool,
}

impl StageSupervisor {
    /// `enabled` 为假时只解析标记，不会停止运行（原版默认关闭）。
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    /// 当前登记的阶段说明，供界面显示进度。
    pub fn current_stage(&self) -> Option<&StageMarker> {
        self.active.as_ref().map(|a| &a.marker)
    }

    /// 处理一条脚本输出。`now_ms` 是输出时刻，即上一步识图或等待完成之后。
    ///
    /// 先按此刻结算当前阶段的期限，再让标记改变状态（FR-17）：已经超出预算的阶段不会被迟到的
    /// `END`、`PROGRESS` 或新的 `BEGIN` 清除。登记故障后不再处理后续标记。
    pub fn observe(&mut self, line: &str, now_ms: u64) {
        if self.fault(now_ms).is_some() || self.fault.is_some() {
            return;
        }
        for marker in parse_markers(line) {
            match marker {
                Marker::Begin(marker) => {
                    // 换到另一组时，未 END 的旧组不再计时，否则它的起点会一直留到下次同组 BEGIN（FR-40）。
                    if let Some(previous) = self.active.take()
                        && previous.marker.retry_group != marker.retry_group
                    {
                        self.group_starts.remove(&previous.marker.retry_group);
                    }
                    let start = *self
                        .group_starts
                        .entry(marker.retry_group.clone())
                        .or_insert(now_ms);
                    self.active = Some(Active {
                        marker,
                        last_progress_ms: start,
                    });
                    // 同组重试沿用的起点可能已经超出预算：立即结算，同行后续标记不能清除它。
                    if self.fault(now_ms).is_some() {
                        break;
                    }
                }
                Marker::End(id) => {
                    if self
                        .active
                        .as_ref()
                        .is_some_and(|a| a.marker.stage_id == id)
                    {
                        let active = self.active.take().expect("已确认存在");
                        self.group_starts.remove(&active.marker.retry_group);
                    }
                }
                Marker::Progress(group) => {
                    self.group_starts.insert(group.clone(), now_ms);
                    if let Some(active) = &mut self.active
                        && active.marker.retry_group == group
                    {
                        active.last_progress_ms = now_ms;
                    }
                }
                // 阈值只影响原版故障报告中的标签判定，这里无须记录。
                Marker::Threshold(..) => {}
                Marker::Fail(id, reason) => {
                    if self.enabled
                        && self
                            .active
                            .as_ref()
                            .is_some_and(|a| a.marker.stage_id == id)
                    {
                        self.fault =
                            Some(reason.unwrap_or_else(|| format!("阶段 {id} 达到脚本内失败出口")));
                        self.failed = true;
                        // 登记故障后同行后续标记不再处理（FR-40）。
                        break;
                    }
                }
            }
        }
    }

    /// 脚本已主动报告失败（`FAIL`），区别于宿主计时登记的超时。
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// 已登记任何故障（`FAIL` 或超时）。输出回调据此在输出点立即中断本批指令。
    pub fn faulted(&self) -> bool {
        self.fault.is_some()
    }

    /// 返回已登记的故障原因；阶段超出预算时在此登记。结果幂等，由调用方在收尾时报告一次。
    pub fn fault(&mut self, now_ms: u64) -> Option<&str> {
        if !self.enabled {
            return None;
        }
        if self.fault.is_none()
            && let Some(active) = &self.active
            && active.marker.timeout_ms > 0
            && now_ms.saturating_sub(active.last_progress_ms) >= active.marker.timeout_ms
        {
            self.fault = Some(format!(
                "阶段 {}（{}）超过 {} ms 未推进",
                active.marker.stage_id, active.marker.description, active.marker.timeout_ms
            ));
        }
        self.fault.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEGIN: &str = "FRLG_STAGE|BEGIN|settings.shortcut|settings.shortcut|20000|NS火叶全自动一键乱数2.0.ecs|检查并校正快捷登记|main.settings.shortcut|manual_prepare_then_restart|OR;快捷第一位.IL:>=:95,快捷第二位.IL:>=:95|!";

    #[test]
    fn markers_are_parsed_like_the_original_supervisor() {
        assert_eq!(
            parse_markers(BEGIN),
            vec![Marker::Begin(StageMarker {
                stage_id: "settings.shortcut".into(),
                retry_group: "settings.shortcut".into(),
                timeout_ms: 20000,
                description: "检查并校正快捷登记".into(),
            })]
        );
        assert_eq!(
            parse_markers("x FRLG_STAGE|END|a|! FRLG_STAGE|FAIL|a|原因|!"),
            vec![
                Marker::End("a".into()),
                Marker::Fail("a".into(), Some("原因".into()))
            ]
        );
        // 预算为负、缺少标签或未结束的标记都不登记。
        assert!(parse_markers("FRLG_STAGE|BEGIN|a|a|-1|f|d|p|q|OR;x.IL:>=:1|!").is_empty());
        assert!(parse_markers("FRLG_STAGE|BEGIN|a|a|10|f|d|p|q|OR;|!").is_empty());
        assert!(parse_markers("FRLG_STAGE|END|a").is_empty());
    }

    /// FR-40：同一行里 FAIL 之后的标记不再改变状态；第二个 FAIL 不覆盖原因。
    #[test]
    fn fail_stops_processing_the_rest_of_the_line() {
        const B: &str = "FRLG_STAGE|BEGIN|s|g|1000|f|d|p|q|OR;x.IL:>:1|!";
        for tail in [
            " FRLG_STAGE|END|s|!",
            " FRLG_STAGE|FAIL|s|第二个|!",
            " FRLG_STAGE|BEGIN|t|h|1000|f|e|p|q|OR;y.IL:>:1|!",
            " FRLG_STAGE|PROGRESS|g|!",
        ] {
            let mut supervisor = StageSupervisor::new(true);
            supervisor.observe(B, 0);
            supervisor.observe(&format!("FRLG_STAGE|FAIL|s|第一个|!{tail}"), 10);
            assert_eq!(supervisor.fault(10), Some("第一个"), "{tail}");
            assert_eq!(
                supervisor.current_stage().map(|s| s.stage_id.as_str()),
                Some("s"),
                "{tail}"
            );
        }
    }

    /// FR-40：同组重试的 BEGIN 沿用已超出预算的起点时立即登记超时，同行的 END/PROGRESS 不能清除；
    /// 换组时未 END 的旧组起点被丢弃，之后再进入该组重新计时。
    #[test]
    fn begin_settles_an_expired_group_and_switching_groups_drops_the_old_start() {
        const B1: &str = "FRLG_STAGE|BEGIN|s1|g|1000|f|d|p|q|OR;x.IL:>:1|!";
        const B2: &str = "FRLG_STAGE|BEGIN|s2|g|1000|f|d|p|q|OR;x.IL:>:1|!";
        const OTHER: &str = "FRLG_STAGE|BEGIN|o|h|1000|f|d|p|q|OR;x.IL:>:1|!";
        for tail in ["", " FRLG_STAGE|END|s2|!", " FRLG_STAGE|PROGRESS|g|!"] {
            // 组 g 在 0 时刻有过进度但没有阶段在计时；1500 ms 时进入 g 的阶段沿用 0 时刻的起点。
            let mut supervisor = StageSupervisor::new(true);
            supervisor.observe("FRLG_STAGE|PROGRESS|g|!", 0);
            supervisor.observe(&format!("{B2}{tail}"), 1500);
            assert!(supervisor.faulted(), "{tail}");
            assert!(supervisor.fault(1500).unwrap().contains("s2"), "{tail}");
            // 未超出时照常：同行的 END 结束本阶段。
            let mut early = StageSupervisor::new(true);
            early.observe("FRLG_STAGE|PROGRESS|g|!", 0);
            early.observe(&format!("{B2}{tail}"), 999);
            assert_eq!(early.fault(999), None, "{tail}");
        }
        // 换组：旧组 g 未 END，切到 h 后丢弃 g 的起点；之后回到 g 从新时刻计时。
        let mut supervisor = StageSupervisor::new(true);
        supervisor.observe(B1, 0);
        supervisor.observe(OTHER, 900);
        supervisor.observe("FRLG_STAGE|END|o|!", 950);
        assert!(!supervisor.group_starts.contains_key("g"));
        supervisor.observe(B1, 5000);
        assert_eq!(supervisor.fault(5999), None);
        assert!(supervisor.fault(6000).is_some());
    }

    #[test]
    fn timeout_counts_from_the_last_progress_of_the_retry_group() {
        let mut supervisor = StageSupervisor::new(true);
        supervisor.observe(BEGIN, 1000);
        assert_eq!(supervisor.fault(20_999), None);
        supervisor.observe("FRLG_STAGE|PROGRESS|settings.shortcut|!", 15_000);
        assert_eq!(supervisor.fault(34_999), None);
        let reason = supervisor.fault(35_000).unwrap().to_owned();
        assert!(reason.contains("settings.shortcut"), "{reason}");
        // 登记后结果不变，由收尾统一报告一次；超时登记不算脚本主动失败。
        assert_eq!(supervisor.fault(40_000), Some(reason.as_str()));
        assert!(!supervisor.failed());
    }

    #[test]
    fn ending_the_stage_clears_its_budget_and_fail_stops_only_the_active_stage() {
        let mut supervisor = StageSupervisor::new(true);
        supervisor.observe(BEGIN, 0);
        supervisor.observe("FRLG_STAGE|END|settings.shortcut|!", 100);
        assert_eq!(supervisor.fault(100_000), None);
        supervisor.observe("FRLG_STAGE|FAIL|settings.shortcut|快捷登记失败|!", 100_001);
        assert_eq!(supervisor.fault(100_002), None);
        assert!(!supervisor.failed());
        supervisor.observe(BEGIN, 200_000);
        supervisor.observe("FRLG_STAGE|FAIL|settings.shortcut|快捷登记失败|!", 200_001);
        assert!(supervisor.failed());
        assert_eq!(supervisor.fault(200_002), Some("快捷登记失败"));
    }

    /// FR-17 属性：同一条输出里迟到的 `END`、`PROGRESS` 或新的 `BEGIN`，不能清除输出时刻已经超出预算的阶段。
    /// 预算前 1 ms 不登记、等于预算与超出 1 ms 都登记（原版 `ElapsedMs >= TimeoutMs`）；零预算只登记不计时。
    #[test]
    fn late_markers_cannot_clear_an_expired_stage() {
        const BUDGET: &str = "FRLG_STAGE|BEGIN|s|g|15000|f|d|p|q|OR;x.IL:>:95|!";
        const NEXT: &str = "FRLG_STAGE|BEGIN|t|h|15000|f|e|p|q|OR;y.IL:>:95|!";
        const ZERO: &str = "FRLG_STAGE|BEGIN|z|z|0|f|零|p|q|OR;y.IL:>:95|!";
        for late in [
            "FRLG_STAGE|END|s|!",
            "FRLG_STAGE|PROGRESS|g|!",
            NEXT,
            "FRLG_STAGE|END|s|! FRLG_STAGE|BEGIN|t|h|15000|f|e|p|q|OR;y.IL:>:95|!",
            "普通输出",
        ] {
            for (elapsed, expired) in [(14_999, false), (15_000, true), (15_001, true)] {
                let mut supervisor = StageSupervisor::new(true);
                supervisor.observe(BUDGET, 1_000);
                supervisor.observe(late, 1_000 + elapsed);
                assert_eq!(supervisor.faulted(), expired, "{late} {elapsed}");
                if expired {
                    let reason = supervisor.fault(1_000 + elapsed).unwrap();
                    assert!(reason.contains("阶段 s"), "{reason}");
                    // 登记后的标记不再改变状态。
                    supervisor.observe(ZERO, 100_000);
                    assert_eq!(
                        supervisor.current_stage().map(|s| s.stage_id.as_str()),
                        Some("s")
                    );
                } else {
                    // 未超时：标记照常生效，新阶段从此刻计时。
                    assert_eq!(supervisor.fault(1_000 + elapsed), None);
                }
            }
        }
        // 零预算阶段永不超时；切到零预算阶段后旧阶段不再计时。
        let mut supervisor = StageSupervisor::new(true);
        supervisor.observe(BUDGET, 0);
        supervisor.observe(ZERO, 14_999);
        assert_eq!(supervisor.fault(10_000_000), None);
        let mut supervisor = StageSupervisor::new(true);
        supervisor.observe(ZERO, 0);
        supervisor.observe("x", 10_000_000);
        assert!(!supervisor.faulted());
    }

    #[test]
    fn disabled_supervisor_never_stops_the_run() {
        let mut supervisor = StageSupervisor::new(false);
        supervisor.observe(BEGIN, 0);
        supervisor.observe("FRLG_STAGE|FAIL|settings.shortcut|x|!", 1);
        assert_eq!(supervisor.fault(10_000_000), None);
        assert!(!supervisor.failed());
        assert_eq!(
            supervisor.current_stage().map(|s| s.stage_id.as_str()),
            Some("settings.shortcut")
        );
    }
}
