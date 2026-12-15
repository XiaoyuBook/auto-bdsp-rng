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

pub(crate) const HIT_PARAMETER: &str = "_闪帧";

pub(crate) const ADVANCE_PARAMETER: &str = "_目标帧数";
pub(crate) const SWITCH_LOCAL: &str = "$精灵切换开关";
const UNDERGROUND_LOCAL: &str = "$地下过帧";
pub(crate) const TELEPORT_PARAMETER: &str = "_瞬移精灵槽位";

/// 运行期保持不变的脚本、导入与标签。编译失败时不得进入自动流程。
#[derive(Clone, Debug)]
pub struct FrozenScript {
    program: Arc<ScriptProgram>,
    labels: Arc<BTreeMap<String, ImageLabel>>,
    // SPEC-05/09：按 [过场][换队首] 冻结四种组合缺少的声明，供预检、换轮重筛和执行共用。
    advance_issues: [[Option<&'static str>; 2]; 2],
    pub(crate) has_integer_teleport_parameter: bool,
    /// 脚本头的 `_闪帧`，单位为帧。缺失时为零。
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
        // SPEC-14/31：取名依据第 64 眨定时，测种等槽也不扣撞闪等待。共用脚本中的
        // _闪帧 表达式是普通 ECS 参数，不能令这些槽误报固定帧数错误。
        let declared_flash_frames = if slot == "shiny" {
            fixed_wait_frames(text)?
        } else {
            None
        };
        let program = compile_bundle(bundle).map_err(WorkflowFailure::script)?;
        // SPEC-05/09：过帧脚本可能先按键再进入错误的 FOR。冻结时同时检查动作类型，
        // 交给下方按实际模式判断的入口开关不在这里重复推断。
        let inputs: &[&str] = match slot {
            "advance" => &[ADVANCE_PARAMETER, UNDERGROUND_LOCAL, SWITCH_LOCAL],
            "shiny" => &[HIT_PARAMETER, TELEPORT_PARAMETER],
            _ => &[],
        };
        // 如有视觉标签，在启动前报告缺失资产，避免运行中才发现路径有误。
        for label in program.label_references() {
            if !bundle.labels.contains_key(label) {
                return Err(WorkflowFailure::script(format!("脚本缺少标签 {label}")));
            }
        }
        // SPEC-05：神奥图鉴先声明局部变量。自动任务按编译后的主流程检查可注入整数，
        // 编辑器仍只展示文件顶部可编辑的参数，不能据此判断执行副本能否接受推进量。
        let has_advance_parameter = program.integer_initializer(ADVANCE_PARAMETER).is_some();
        // SPEC-05/09/31：过帧量总会替换整个右值。瞬移槽先求原式再覆盖，闪帧只在
        // 临近触发时缩短。不能把这些槽中本应执行的函数调用和变量写入当作已经消失。
        let replacements: &[&str] = if slot == "advance" {
            &[ADVANCE_PARAMETER]
        } else {
            &[]
        };
        if let Err(error) =
            program.validate_automation_types_with_replacements(inputs, replacements)
        {
            // SPEC-05：声明本身引用了错误类型时，同时保留参数名和源文件行号。
            return Err(WorkflowFailure::script(
                if slot == "advance" && !has_advance_parameter {
                    format!("无法确认整数参数 {ADVANCE_PARAMETER}。{error}")
                } else {
                    error.to_string()
                },
            ));
        }
        // SPEC-09/31：原版开关和瞬移槽要求固定数字。推进量与闪帧会在该次执行前改写，不能拿
        // 默认 1000 或 60 证明依赖它的唯一声明必然执行，否则脚本可正常退出却没有实际换队首。
        let fixed_integer = |name, inputs: &[&str]| {
            program
                .integer_initializer_with_inputs(name, inputs)
                .is_some_and(|rhs| rhs.parse::<i32>().is_ok())
        };
        let has_integer_teleport_parameter = fixed_integer(TELEPORT_PARAMETER, &[HIT_PARAMETER]);
        // SPEC-09：之后轮次可以修改体型筛选。预检未启用双表也要记住脚本能否真的切换，
        // 不能等到搜索锁定再重新编译，也不能让某个无效模式阻止其它模式单独启动。
        let check = |transition, switch| {
            let other: &[&str] = match (transition, switch) {
                (false, false) => &[],
                (true, false) => &[UNDERGROUND_LOCAL],
                (false, true) => &[SWITCH_LOCAL],
                (true, true) => &[UNDERGROUND_LOCAL, SWITCH_LOCAL],
            };
            if !has_advance_parameter
                || (!other.is_empty()
                    && program
                        .integer_initializer_with_inputs(ADVANCE_PARAMETER, other)
                        .is_none())
            {
                return Some(ADVANCE_PARAMETER);
            }
            let inputs: &[&str] = if transition {
                &[ADVANCE_PARAMETER, UNDERGROUND_LOCAL]
            } else {
                &[ADVANCE_PARAMETER]
            };
            (switch && !fixed_integer(SWITCH_LOCAL, inputs)).then_some(SWITCH_LOCAL)
        };
        let advance_issues = [
            [check(false, false), check(false, true)],
            [check(true, false), check(true, true)],
        ];
        Ok(Self {
            program: Arc::new(program),
            labels: Arc::new(bundle.labels.clone()),
            advance_issues,
            has_integer_teleport_parameter,
            script_wait_frames: declared_flash_frames.unwrap_or_default(),
            declared_flash_frames,
        })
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

    /// SPEC-05/09：仅按本次启用的过场、换队首路径复核入口开关相互依赖。返回首个无法
    /// 保证写入的变量名，正常时返回 `None`。不执行动作，也不影响未开启这些模式的脚本。
    pub(crate) fn missing_advance_input(
        &self,
        transition: bool,
        switch: bool,
    ) -> Option<&'static str> {
        self.advance_issues[usize::from(transition)][usize::from(switch)]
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
        self.execute(ctx, before_lease, before_first_input, [], None, None)
    }

    /// 执行冻结脚本并为本轮注入只读 ECS 参数。
    pub fn run_with_parameters<const N: usize>(
        &self,
        ctx: &AutomationContext<'_>,
        parameters: [(String, ScriptValue); N],
    ) -> Result<(), WorkflowFailure> {
        self.execute(ctx, None, None, parameters, None, None)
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
            teleport_slot.map(|slot| (TELEPORT_PARAMETER.into(), ScriptValue::Int(slot))),
            Some((stop_hit, observe, flash_frames)),
            None,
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
            Some((frames, passed, switch_lead)),
        )
    }

    fn execute(
        &self,
        ctx: &AutomationContext<'_>,
        before_lease: Option<&mut dyn FnMut() -> Result<(), WorkflowFailure>>,
        mut before_first_input: Option<&mut FirstInputCheck<'_>>,
        parameters: impl IntoIterator<Item = (String, ScriptValue)>,
        judgment: Option<(&CancelToken, Option<LabelObserver<'_>>, Option<i32>)>,
        advance: Option<(i32, bool, bool)>,
    ) -> Result<(), WorkflowFailure> {
        ctx.check()?;
        let mut program = (*self.program).clone();
        if let Some((frames, passed, switch_lead)) = advance {
            // SPEC-05：预检校验原声明，原版运行时先替换右值再执行。旧表达式中的函数可能按键，
            // 换队首后的下标也可能越界，不能等它求值完才覆盖。编辑器的普通覆盖语义保持不变。
            program.replace_entry_integer(ADVANCE_PARAMETER, frames);
            // SPEC-05/09：原版在入口全文替换数字赋值。只覆盖主调用帧首个初值会被后续分支或函数
            // 写回，脚本没有实际换队首，流程却已翻转内部状态。导入库和下一次执行仍用冻结原值。
            if passed {
                program.replace_entry_local_digits(UNDERGROUND_LOCAL, 0, true);
            }
            if switch_lead {
                program.replace_entry_local_digits(SWITCH_LOCAL, 1, false);
            }
        }
        let mut labels =
            VisionLabelEvaluator::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen, &self.labels);
        if let Some(ocr) = ctx.ocr {
            labels = labels.with_ocr(ocr.as_ref());
        }
        let (stop_hit, observe) = if let Some((stop, observe, flash_frames)) = judgment {
            // SPEC-31：原版撞闪按入口全文替换，函数内的等待也要缩短。只改本次副本，
            // 并在首键准备复核前完成，不能占用下一次候选的时钟或改动原脚本。
            if let Some(frames) = flash_frames {
                program.replace_entry_integer(HIT_PARAMETER, frames);
            }
            (Some(stop), observe)
        } else {
            (None, None)
        };
        let stopped = || stop_hit.is_some_and(CancelToken::is_cancelled);
        let mut labels = ObservedLabels { labels, observe };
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
        // SPEC-05/09：只核对这次自动副本必须注入的声明。普通运行、编辑器和未启用的开关保持原样。
        let mut parameters = parameters.into_iter().peekable();
        let required = match advance {
            Some((_, _, switch)) => [Some(ADVANCE_PARAMETER), switch.then_some(SWITCH_LOCAL)],
            None if stop_hit.is_some()
                && parameters
                    .peek()
                    .is_some_and(|(name, _)| name == TELEPORT_PARAMETER) =>
            {
                [Some(TELEPORT_PARAMETER), None]
            }
            None => [None; 2],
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
        if let Some((_, _, true)) = advance {
            // SPEC-09：保留主线已接受的显式有符号开关初值。后续写入只按原版匹配无符号数字。
            runtime = runtime.with_local_initializer(SWITCH_LOCAL, ScriptValue::Int(1));
        }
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
                        && let Some(name) = required
                            .into_iter()
                            .flatten()
                            .find(|name| !runtime.assigned_in_entry(name))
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

fn fixed_wait_frames(text: &str) -> Result<Option<u64>, WorkflowFailure> {
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or_default();
        let Some((key, value)) = code.split_once('=') else {
            continue;
        };
        if key.trim() == HIT_PARAMETER {
            return value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|value| *value <= 1_000_000)
                .map(Some)
                .ok_or_else(|| WorkflowFailure::script("_闪帧 必须是 0 至 1000000 的固定整数"));
        }
    }
    Ok(None)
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
