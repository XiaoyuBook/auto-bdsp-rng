//! 准备阶段编译脚本和 `.IL`，运行阶段只读取冻结资产。

use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use arbiter::CancelToken;
use bdsp_actions::script_bridge::{LeaseGamepadSink, VisionLabelEvaluator};
use bdsp_actions::timing::ActionContext;
use bdsp_actions::vision_ops::image_label::SearchMethod;
use bdsp_ledger::StopCode;
use ecs_runtime::{
    AdapterError, GamepadSink, ImageLabel, LabelEvaluator, RuntimeClock, ScriptBundle, ScriptInput,
    ScriptLocation, ScriptProgram, ScriptProgress, ScriptRuntime, ScriptValue, compile_bundle,
};

use crate::ports::{AutomationContext, WorkflowFailure};

/// 槽位名到已编译脚本的映射。缺失项由流程的预检规则决定是否阻塞。
pub type FrozenScripts = BTreeMap<String, FrozenScript>;

// 图像标签返回脚本所读的原始分数。
type LabelObserver<'a> = &'a mut dyn FnMut(&str, i32);

struct ObservedLabels<'a, 'b> {
    labels: VisionLabelEvaluator<'a>,
    observe: Option<LabelObserver<'b>>,
}

impl LabelEvaluator for ObservedLabels<'_, '_> {
    fn evaluate(&mut self, label: &str, location: &ScriptLocation) -> Result<i32, AdapterError> {
        let score = self.labels.evaluate(label, location)?;
        if let Some(observe) = &mut self.observe {
            observe(label, score);
        }
        Ok(score)
    }
}

/// 脚本首个物理输入前的一次性门禁。
pub type FirstInputCheck<'a> = dyn FnMut(&ScriptLocation) -> Result<(), AdapterError> + 'a;

const HIT_PARAMETER: &str = "_闪帧";
const ADVANCE_PARAMETER: &str = "_目标帧数";
const SWITCH_LOCAL: &str = "$精灵切换开关";
const UNDERGROUND_LOCAL: &str = "$地下过帧";
const TELEPORT_PARAMETER: &str = "_瞬移精灵槽位";
const ROD_PARAMETER: &str = "_钓竿方向";
const BIKE_PARAMETER: &str = "_单车方向";
const MASTER_BALL_PARAMETER: &str = "_大师球位置";

/// 判断脚本入口是否声明了玩家存档布局参数。
pub fn uses_save_layout(program: &ScriptProgram) -> bool {
    [ROD_PARAMETER, BIKE_PARAMETER, MASTER_BALL_PARAMETER]
        .into_iter()
        .any(|name| {
            program
                .assignments(name)
                .any(|assignment| assignment.in_entry)
        })
}

/// 把玩家存档布局值替换到入口直接赋值，值的单位为方向编码或大师球位置。
/// SPEC-05：只替换入口直接赋值，脚本函数和导入库中的同名局部变量保持原行为。
pub fn replace_save_layout(program: &mut ScriptProgram, values: &[(&'static str, i32)]) {
    for &(name, value) in values {
        program.replace_entry_integer(name, value);
    }
}

/// 运行期保持不变的脚本、导入与标签。编译失败时不得进入自动流程。
#[derive(Clone, Debug)]
pub struct FrozenScript {
    program: Arc<ScriptProgram>,
    labels: Arc<BTreeMap<String, ImageLabel>>,
    // SPEC-05/09：下轮可能新增体型条件。独立冻结各参数的诊断，按实际模式决定是否阻塞。
    advance_issue: Option<String>,
    switch_issue: Option<String>,
    underground_issue: Option<String>,
    teleport_issue: Option<String>,
    /// 撞闪入口首个 `_闪帧` 的等待帧数。缺失时为零。
    pub script_wait_frames: u64,
    /// 显式脚本等待，单位为帧。`None` 表示没有 `_闪帧`，由流程等待。
    pub declared_flash_frames: Option<u64>,
}

impl FrozenScript {
    /// 按原接口编译脚本包并读取撞闪等待帧数。编译或固定帧数校验失败时返回脚本错误。
    pub fn compile(bundle: &ScriptBundle) -> Result<Self, WorkflowFailure> {
        Self::compile_for_slot(bundle, "shiny")
    }

    /// 在 `slot` 指定的自动任务槽内冻结脚本与标签。失败返回脚本错误，后续磁盘编辑不影响副本。
    /// 仅 `shiny` 读取固定等待帧数，其他槽的同名变量由解释器正常求值。
    pub fn compile_for_slot(bundle: &ScriptBundle, slot: &str) -> Result<Self, WorkflowFailure> {
        let text = bundle.main.text();
        if text.trim().is_empty() {
            return Err(WorkflowFailure::script("脚本为空"));
        }
        let program = compile_bundle(bundle).map_err(WorkflowFailure::script)?;
        // 如有视觉标签，在启动前报告缺失资产，避免运行中才发现路径有误。
        for label in program.label_references() {
            if !bundle.labels.contains_key(label) {
                return Err(WorkflowFailure::script(format!("脚本缺少标签 {label}")));
            }
        }
        // SPEC-14/31：取名依据第 64 眨定时，测种等槽也不扣撞闪等待。只有撞闪入口全文
        // 会在临近触发时改写，首处决定等待帧数，函数与分支内的后续写入也须可替换。
        let mut declared_flash_frames = None;
        if slot == "shiny" {
            for write in program.assignments(HIT_PARAMETER).filter(|w| w.in_entry) {
                let Some(frames) = write
                    .fixed_integer()
                    .filter(|n| (0..=1_000_000).contains(n))
                else {
                    return Err(WorkflowFailure::script(format!(
                        "{}:{}: _闪帧 必须是 0 至 1000000 的固定整数，请直接写 _闪帧 = 60",
                        write.location.file, write.location.line
                    )));
                };
                declared_flash_frames.get_or_insert(frames as u64);
            }
        }
        // SPEC-05/09：过帧脚本可能先按键再进入错误的 FOR。冻结时同时检查动作类型，
        // 交给下方按实际模式判断的入口开关不在这里重复推断。
        let inputs: &[&str] = match slot {
            "advance" => &[ADVANCE_PARAMETER, UNDERGROUND_LOCAL, SWITCH_LOCAL],
            "shiny" => &[HIT_PARAMETER, TELEPORT_PARAMETER],
            _ => &[],
        };
        let advance_issue = input_issue(&program, ADVANCE_PARAMETER, 100);
        if let Err(error) = program.validate_automation_types_with_replacements(inputs, &[]) {
            // SPEC-05：声明本身引用了错误类型时，同时保留参数诊断和通用类型错误的位置。
            if slot == "advance"
                && let Some(issue) = &advance_issue
            {
                return Err(WorkflowFailure::script(format!("{issue}。{error}")));
            }
            return Err(WorkflowFailure::script(error));
        }
        Ok(Self {
            advance_issue,
            switch_issue: input_issue(&program, SWITCH_LOCAL, 0),
            underground_issue: input_issue(&program, UNDERGROUND_LOCAL, 1),
            teleport_issue: input_issue(&program, TELEPORT_PARAMETER, 1),
            program: Arc::new(program),
            labels: Arc::new(bundle.labels.clone()),
            script_wait_frames: declared_flash_frames.unwrap_or_default(),
            declared_flash_frames,
        })
    }

    /// 返回按玩家存档布局替换入口参数后的冻结副本。原冻结脚本保持可复用。
    /// SPEC-05：布局在冻结时注入，运行期间不再读取存档文件。
    pub fn with_save_layout(&self, values: &[(&'static str, i32)]) -> Self {
        let mut copy = self.clone();
        let mut program = (*self.program).clone();
        replace_save_layout(&mut program, values);
        copy.program = Arc::new(program);
        copy
    }

    /// 判断冻结脚本入口是否声明了玩家存档布局参数。
    pub fn uses_save_layout(&self) -> bool {
        uses_save_layout(&self.program)
    }

    /// SPEC-24/30：自动任务在首键前检查入口及 IMPORT 的静态引用，含条件分支。
    /// 冻结时已确认这些标签存在。共享库的其它标签不参与检查，也不提前取帧或识别。
    pub(crate) fn missing_ocr(&self, ocr_ready: bool) -> Option<String> {
        if ocr_ready {
            return None;
        }
        self.program
            .label_references()
            .iter()
            .find(|name| self.labels[*name].search_method == SearchMethod::TesserDetect as i32)
            .map(|name| format!("未配置 OCR 引擎，无法读取文字标签「{name}」"))
    }

    /// SPEC-05/09：过帧量始终必需，过场和换队首各自启用时才检查对应开关。返回首个问题。
    pub(crate) fn missing_advance_input(&self, transition: bool, switch: bool) -> Option<&str> {
        self.advance_issue
            .as_deref()
            .or(self.underground_issue.as_deref().filter(|_| transition))
            .or(self.switch_issue.as_deref().filter(|_| switch))
    }

    /// SPEC-09：供同步游走预检和启动共用，瞬移槽可注入时返回 `None`。
    pub(crate) fn teleport_issue(&self) -> Option<&str> {
        self.teleport_issue.as_deref()
    }

    /// 执行冻结脚本。首键门禁在解释器将输入交给手柄前复核，`MISSED_TRIGGER` 映射为迟到。
    pub fn run(
        &self,
        ctx: &AutomationContext<'_>,
        before_first_input: Option<&mut FirstInputCheck<'_>>,
    ) -> Result<(), WorkflowFailure> {
        self.run_with_checks(ctx, None, before_first_input)
    }

    /// 先复制解释器程序状态，再在申请租约前复核触发窗口。
    /// 两个检查分别覆盖解释器准备时间和租约交接后到首键之间消耗的时间。
    pub fn run_with_checks(
        &self,
        ctx: &AutomationContext<'_>,
        before_lease: Option<&mut dyn FnMut() -> Result<(), WorkflowFailure>>,
        before_first_input: Option<&mut FirstInputCheck<'_>>,
    ) -> Result<(), WorkflowFailure> {
        self.execute(ctx, before_lease, before_first_input, [], None, &[])
    }

    /// 按参数原单位覆盖本次执行的只读 ECS 参数。先计算原式，类型冲突或执行失败时返回脚本错误。
    pub fn run_with_parameters<const N: usize>(
        &self,
        ctx: &AutomationContext<'_>,
        parameters: [(String, ScriptValue); N],
    ) -> Result<(), WorkflowFailure> {
        self.execute(ctx, None, None, parameters, None, &[])
    }

    /// 运行撞闪副本，按本轮槽位和等待帧数注入参数，转发游走标签分值。
    /// 判闪单独叫停副本时仍须归中，失败与整轮取消均按原错误返回。
    pub(crate) fn run_hunt_hit(
        &self,
        ctx: &AutomationContext<'_>,
        before_lease: Option<&mut dyn FnMut() -> Result<(), WorkflowFailure>>,
        before_first_input: Option<&mut FirstInputCheck<'_>>,
        observe: Option<LabelObserver<'_>>,
        (teleport_slot, flash_frames): (Option<i32>, Option<i32>),
        stop_hit: &CancelToken,
    ) -> Result<(), WorkflowFailure> {
        // SPEC-11: 游走脚本确认离开宝可表之后，才开始计算对话超时。
        self.execute(
            ctx,
            before_lease,
            before_first_input,
            [],
            Some((stop_hit, observe)),
            &[
                (TELEPORT_PARAMETER, teleport_slot),
                (HIT_PARAMETER, flash_frames),
            ],
        )
    }

    /// 注入目标推进帧数和本次执行的局部开关；执行失败则返回底层错误。
    pub(crate) fn run_hunt_advance(
        &self,
        ctx: &AutomationContext<'_>,
        frames: i32,
        passed: bool,
        switch_lead: bool,
    ) -> Result<(), WorkflowFailure> {
        self.execute(
            ctx,
            None,
            None,
            [],
            None,
            &[
                (ADVANCE_PARAMETER, Some(frames)),
                (UNDERGROUND_LOCAL, passed.then_some(0)),
                (SWITCH_LOCAL, switch_lead.then_some(1)),
            ],
        )
    }

    fn execute(
        &self,
        ctx: &AutomationContext<'_>,
        before_lease: Option<&mut dyn FnMut() -> Result<(), WorkflowFailure>>,
        mut before_first_input: Option<&mut FirstInputCheck<'_>>,
        parameters: impl IntoIterator<Item = (String, ScriptValue)>,
        judgment: Option<(&CancelToken, Option<LabelObserver<'_>>)>,
        injections: &[(&str, Option<i32>)],
    ) -> Result<(), WorkflowFailure> {
        ctx.check()?;
        let mut program = (*self.program).clone();
        // SPEC-05/09/31：在准备时间复核前改好整份执行副本。仅入口中本次启用的参数
        // 替换整条右值，函数、分支写回也须覆盖，避免实际按键和流程记录的队首不一致。
        for &(name, value) in injections {
            if let Some(value) = value {
                program.replace_entry_integer(name, value);
            }
        }
        // SPEC-05/09：地下开关可缺省，闪帧可只写在函数中，仅复核本次必需的主流程赋值。
        let mut required = injections
            .iter()
            .filter_map(|&(name, value)| value.map(|_| name))
            .filter(|&name| matches!(name, ADVANCE_PARAMETER | SWITCH_LOCAL | TELEPORT_PARAMETER));
        let (stop_hit, observe) = judgment.unzip();
        let mut labels =
            VisionLabelEvaluator::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen, &self.labels);
        if let Some(ocr) = ctx.ocr {
            labels = labels.with_ocr(ocr.as_ref());
        }
        let stopped = || stop_hit.is_some_and(CancelToken::is_cancelled);
        let mut labels = ObservedLabels {
            labels,
            observe: observe.flatten(),
        };
        if let Some(check) = before_lease {
            check()?;
        }
        let lease = RefCell::new(if before_first_input.is_some() {
            None
        } else {
            Some(LeaseGamepadSink::new(ctx.lease()?))
        });
        let mut gamepad = GuardedGamepad {
            ctx,
            inner: &lease,
            stop_hit,
        };
        let snapshot = ctx.ledger.snapshot();
        let key = snapshot
            .active()
            .map(|round| &round.summary.key)
            .filter(|key| key.run_id == ctx.permit.run_id());
        let mut output = |alert, message: &str, location: &ScriptLocation| {
            ctx.sink.on_script_output(alert, message, location, key);
            Ok(())
        };
        let mut runtime = ScriptRuntime::new(
            ctx.permit.run_id(),
            program,
            ScriptClock(ctx),
            &mut gamepad,
            &mut labels,
        )
        .with_output(&mut output)
        .with_parameter_overrides(parameters)
        .with_before_first_input(|location| {
            ctx.check().map_err(adapter_failure)?;
            if let Some(check) = before_first_input.as_mut() {
                // 等待旧写结算后才读触发时钟。取名窗口内接管不额外发送归中包。
                let acquired = ctx
                    .controller
                    .acquire_neutral()
                    .map_err(|error| adapter_failure(error.into()))?;
                *lease.borrow_mut() = Some(LeaseGamepadSink::new(acquired));
                // SPEC-12：接管等待中判闪已失败时只释放，不把未知保护误报为迟到顺延。
                if !stopped() {
                    check(location)?;
                }
            }
            Ok(())
        });
        // SPEC-11/12：长 WAIT、持续按键及无等待的循环都要能响应本次判闪；整轮取消或换代优先。
        let interrupted = || stopped() || ctx.check().is_err();
        let action = ActionContext::new(ctx, &interrupted);
        loop {
            if let Err(error) = ctx.check() {
                let _ = runtime.stop();
                return Err(error);
            }
            if stopped() {
                let released = runtime.stop();
                ctx.check()?;
                return released.map_err(WorkflowFailure::script);
            }
            match runtime.poll(64) {
                Ok(ScriptProgress::Finished) => {
                    ctx.check()?;
                    // SPEC-05/09：动态分支跳过声明时解释器也可能正常退出。必须在提交队首前复核，
                    // 保留设备故障、取消及判闪叫停的优先级，不能把未执行的切换当成成功。
                    if !stopped()
                        && let Some(name) = required.find(|name| !runtime.assigned_in_entry(name))
                    {
                        return Err(WorkflowFailure::script(format!(
                            "脚本未执行 {name} 的入口赋值"
                        )));
                    }
                    return Ok(());
                }
                Ok(ScriptProgress::Waiting(millis)) => {
                    if let Err(error) = action.wait_ms(u64::from(millis))
                        && !stopped()
                    {
                        let _ = runtime.stop();
                        return ctx.with_action(Err(error));
                    }
                }
                Ok(ScriptProgress::Runnable) => {}
                Ok(ScriptProgress::Paused) => {
                    let _ = runtime.stop();
                    return Err(WorkflowFailure::script("自动流程中的脚本不可独立暂停"));
                }
                Err(error) => {
                    ctx.check()?;
                    let code = match error.code.as_str() {
                        "MISSED_TRIGGER" => StopCode::MissedTrigger,
                        "DEVICE_LOST" | "CONTROLLER_LOST" | "LEASE_EXPIRED" => StopCode::DeviceLost,
                        "USER_STOPPED" => StopCode::UserStopped,
                        _ => StopCode::ScriptError,
                    };
                    return Err(WorkflowFailure::new(code, error.to_string()));
                }
            }
        }
    }
}

// SPEC-05/09/30：只读参数在入口与库之间共享，任何额外写入都可能冲突。单 $ 在库中
// 独立，入口可多次写回固定整数。声明位置只按编译层级判断，条件计算留给解释器。
fn input_issue(program: &ScriptProgram, name: &str, example: i32) -> Option<String> {
    let readonly = name.starts_with('_');
    let mut first = None;
    let mut top_level = false;
    for write in program.assignments(name) {
        let location = write.location;
        if !write.in_entry {
            if readonly {
                return Some(format!(
                    "{}:{}: 导入库与入口共享只读参数 {name}，请移除库内写入，只在入口主流程最外层写 {name} = {example}",
                    location.file, location.line
                ));
            }
            continue;
        }
        if readonly && first.is_some() {
            return Some(format!(
                "{}:{}: {name} 重复赋值，请只在主流程最外层保留一条 {name} = {example}",
                location.file, location.line
            ));
        }
        if write.fixed_integer().is_none() {
            return Some(format!(
                "{}:{}: {name} 须直接赋固定十进制整数（-2147483648 至 2147483647），例如 {name} = {example}",
                location.file, location.line
            ));
        }
        first.get_or_insert(location);
        top_level |= write.top_level;
    }
    if top_level || name == UNDERGROUND_LOCAL {
        return None;
    }
    Some(match first {
        Some(location) => format!(
            "{}:{}: {name} 位于分支、循环或函数内，请将 {name} = {example} 放到入口主流程最外层，保留原按键位置",
            location.file, location.line
        ),
        None => format!("入口缺少 {name}，请在主流程最外层写 {name} = {example}"),
    })
}

struct ScriptClock<'a, 'ctx>(&'a AutomationContext<'ctx>);
impl RuntimeClock for ScriptClock<'_, '_> {
    fn now_ms(&self) -> u64 {
        self.0.clock.now_ms()
    }
}

struct GuardedGamepad<'a, 'ctx> {
    ctx: &'a AutomationContext<'ctx>,
    inner: &'a RefCell<Option<LeaseGamepadSink>>,
    stop_hit: Option<&'a CancelToken>,
}

fn adapter_failure(error: WorkflowFailure) -> AdapterError {
    let code = match error.code {
        StopCode::DeviceLost => "DEVICE_LOST",
        StopCode::User | StopCode::UserStopped => "USER_STOPPED",
        _ => "SCRIPT_ERROR",
    };
    AdapterError {
        code: code.into(),
        message: error.message,
    }
}

impl GamepadSink for GuardedGamepad<'_, '_> {
    fn apply(&mut self, input: &ScriptInput) -> Result<(), AdapterError> {
        // OCR 或单个脚本轮询可能阻塞，实际输入还需复查设备代数。
        self.ctx.check().map_err(adapter_failure)?;
        // SPEC-12：同次轮询内也可能刚收到结论。丢弃尚未写出的动作（含解释器的抬键），
        // release_after_run 依据适配器的实际已发状态完成物理归中并报告失败。
        if self.stop_hit.is_some_and(CancelToken::is_cancelled) {
            return Ok(());
        }
        self.inner
            .borrow_mut()
            .as_mut()
            .expect("首键门禁已接管")
            .apply(input)
    }

    fn neutral_for_pause(&mut self) -> Result<(), AdapterError> {
        match self.inner.borrow_mut().as_mut() {
            Some(inner) => inner.neutral_for_pause(),
            None => Ok(()),
        }
    }

    fn release_after_run(
        &mut self,
        attempted_input: bool,
        neutral: bool,
    ) -> Result<(), AdapterError> {
        // 即使已经取消，也让原租约完成清理。首键门禁拒绝后静默释放确认中立的租约。
        match self.inner.borrow_mut().as_mut() {
            Some(inner) => inner.release_after_run(attempted_input, neutral),
            None => Ok(()),
        }
    }
}
