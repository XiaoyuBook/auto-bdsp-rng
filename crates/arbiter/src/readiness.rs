use crate::{
    AdmissionError, AutomationRunSlot, ReadinessItem, ReadinessStatus, RunPermit, StopPlan,
};

/// 新预检接口的三态结果。仅必需项缺失会阻止签发。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum ReadinessCheckStatus {
    /// 检查通过。
    Ok,
    /// 存在提示或可继续运行的问题。
    Warn,
    /// 所需资源、配置或条件缺失。
    Missing,
}

/// 单项预检的详细结果。显示顺序遵循规则注册顺序。
#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct ReadinessCheckItem {
    /// 稳定机器标识。调用方应使同一入口的标识唯一。
    pub id: String,
    /// 界面显示名称。
    pub label: String,
    /// 缺失时是否阻塞运行。
    pub required: bool,
    /// 当前检查状态。
    pub status: ReadinessCheckStatus,
    /// 人类可读的当前状态或缺失原因。
    pub why: String,
    /// 可行的修复建议，无建议时为 `None`。
    pub fix: Option<String>,
}

impl From<&ReadinessCheckItem> for ReadinessItem {
    fn from(item: &ReadinessCheckItem) -> Self {
        Self {
            code: item.id.clone(),
            status: if item.required && item.status == ReadinessCheckStatus::Missing {
                ReadinessStatus::Blocked
            } else {
                ReadinessStatus::Ok
            },
            message: item.why.clone(),
        }
    }
}

type Rule<C> = Box<dyn Fn(&C) -> Option<ReadinessCheckItem> + Send + Sync>;

/// 按调用方提供的入口上下文执行只读检查。
/// 上下文应是即将交给运行任务的不可变快照；对实时设备的 I/O 仍须验证连接代数。
pub struct ReadinessChecker<C> {
    rules: Vec<Rule<C>>,
}

impl<C> Default for ReadinessChecker<C> {
    fn default() -> Self {
        Self { rules: Vec::new() }
    }
}

/// 预检与签发的联合结果。即使未签发，仍返回本次入口的全部检查详情。
pub struct ReadinessDecision {
    /// 适用的规则结果，按注册顺序排列。
    pub items: Vec<ReadinessCheckItem>,
    /// 检查通过且槽位原子取得时返回令牌，失败时返回阻塞原因。
    pub admission: Result<RunPermit, ReadinessRejection>,
}

/// 签发失败原因。预检阻塞的具体条目存放于 `ReadinessDecision::items`。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadinessRejection {
    /// 至少一项必需规则返回 `Missing`。
    MissingRequired,
    /// 预检通过后争抢槽位时，槽已占用、封门或编号耗尽。
    Admission(AdmissionError),
}

impl<C> ReadinessChecker<C> {
    /// 注册一项只读规则。规则可返回 `None` 表示不适用于当前入口。
    pub fn register(
        &mut self,
        rule: impl Fn(&C) -> Option<ReadinessCheckItem> + Send + Sync + 'static,
    ) {
        self.rules.push(Box::new(rule));
    }

    /// 汇总只读预检快照。允许和硬件任务并行，调用不会占用槽或分配会话代数。
    pub fn check(&self, context: &C) -> Vec<ReadinessCheckItem> {
        self.rules.iter().filter_map(|rule| rule(context)).collect()
    }

    /// 重新检查并尝试签发。检查通过后在同一个临界区完成关门、互斥、编号分配和进入 `Preparing`。
    /// 规则在锁外执行，不能持有或变更硬件租约。签发前须提供该会话的停止计划。
    pub fn check_and_prepare(
        &self,
        context: &C,
        slot: &AutomationRunSlot,
        plan: StopPlan,
    ) -> ReadinessDecision {
        let items = self.check(context);
        let admission = if items
            .iter()
            .any(|item| item.required && item.status == ReadinessCheckStatus::Missing)
        {
            Err(ReadinessRejection::MissingRequired)
        } else {
            slot.prepare(plan).map_err(ReadinessRejection::Admission)
        };
        ReadinessDecision { items, admission }
    }
}
