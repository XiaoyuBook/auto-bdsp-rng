//! 准备阶段编译脚本和 `.IL`，运行阶段只读取冻结资产。

use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

use bdsp_actions::script_bridge::{LeaseGamepadSink, VisionLabelEvaluator};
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

/// 运行期保持不变的脚本、导入与标签。编译失败时不得进入自动流程。
#[derive(Clone, Debug)]
pub struct FrozenScript {
    program: Arc<ScriptProgram>,
    labels: Arc<BTreeMap<String, ImageLabel>>,
    /// 脚本头的 `_闪帧`，单位为帧。缺失时为零。
    pub script_wait_frames: u64,
}

impl FrozenScript {
    /// 编译已经从资产仓库读取的脚本包。冻结后修改磁盘文件对本次运行无效。
    pub fn compile(bundle: &ScriptBundle) -> Result<Self, WorkflowFailure> {
        let text = bundle.main.text();
        if text.trim().is_empty() {
            return Err(WorkflowFailure::script("脚本为空"));
        }
        let script_wait_frames = fixed_wait_frames(text)?;
        let program = compile_bundle(bundle).map_err(WorkflowFailure::script)?;
        // 如有视觉标签，在启动前报告缺失资产，避免运行中才发现路径有误。
        for label in program.label_references() {
            if !bundle.labels.contains_key(label) {
                return Err(WorkflowFailure::script(format!("脚本缺少标签 {label}")));
            }
        }
        Ok(Self {
            program: Arc::new(program),
            labels: Arc::new(bundle.labels.clone()),
            script_wait_frames,
        })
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
        self.execute(ctx, before_lease, before_first_input, [], None, false)
    }

    /// 执行冻结脚本并为本轮注入只读 ECS 参数。
    pub fn run_with_parameters<const N: usize>(
        &self,
        ctx: &AutomationContext<'_>,
        parameters: [(String, ScriptValue); N],
    ) -> Result<(), WorkflowFailure> {
        self.execute(ctx, None, None, parameters, None, false)
    }

    /// 运行撞闪脚本并转发图像标签分值，原始脚本与错误行为保持一致。
    pub(crate) fn run_observing_labels(
        &self,
        ctx: &AutomationContext<'_>,
        before_lease: Option<&mut dyn FnMut() -> Result<(), WorkflowFailure>>,
        before_first_input: Option<&mut FirstInputCheck<'_>>,
        observe: LabelObserver<'_>,
    ) -> Result<(), WorkflowFailure> {
        // SPEC-11: 游走脚本确认离开宝可表之后，才开始计算对话超时。
        self.execute(
            ctx,
            before_lease,
            before_first_input,
            [],
            Some(observe),
            false,
        )
    }

    /// 按帧注入目标推进量；过场后的补跑清零旧版地下过帧局部变量。
    pub(crate) fn run_hunt_advance(
        &self,
        ctx: &AutomationContext<'_>,
        frames: i32,
        passed: bool,
    ) -> Result<(), WorkflowFailure> {
        self.execute(
            ctx,
            None,
            None,
            [("_目标帧数".into(), ScriptValue::Int(frames))],
            None,
            passed,
        )
    }

    fn execute(
        &self,
        ctx: &AutomationContext<'_>,
        before_lease: Option<&mut dyn FnMut() -> Result<(), WorkflowFailure>>,
        mut before_first_input: Option<&mut FirstInputCheck<'_>>,
        parameters: impl IntoIterator<Item = (String, ScriptValue)>,
        observe: Option<LabelObserver<'_>>,
        disable_underground: bool,
    ) -> Result<(), WorkflowFailure> {
        ctx.check()?;
        let program = (*self.program).clone();
        let mut labels =
            VisionLabelEvaluator::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen, &self.labels);
        if let Some(ocr) = ctx.ocr {
            labels = labels.with_ocr(ocr.as_ref());
        }
        let mut labels = ObservedLabels { labels, observe };
        if let Some(check) = before_lease {
            check()?;
        }
        let lease = RefCell::new(if before_first_input.is_some() {
            None
        } else {
            Some(LeaseGamepadSink::new(ctx.lease()?))
        });
        let mut gamepad = GuardedGamepad { ctx, inner: &lease };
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
                check(location)?;
            }
            Ok(())
        });
        if disable_underground {
            // SPEC-05: 已出洞用地面脚本推进，初始化覆盖按原版变量名匹配。
            runtime = runtime.with_local_initializer("$地下过帧", ScriptValue::Int(0));
        }
        loop {
            if let Err(error) = ctx.check() {
                let _ = runtime.stop();
                return Err(error);
            }
            match runtime.poll(64) {
                Ok(ScriptProgress::Finished) => return ctx.check(),
                Ok(ScriptProgress::Waiting(millis)) => {
                    if let Err(error) = ctx.wait_ms(u64::from(millis)) {
                        let _ = runtime.stop();
                        return Err(error);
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

fn fixed_wait_frames(text: &str) -> Result<u64, WorkflowFailure> {
    for line in text.lines() {
        let code = line.split('#').next().unwrap_or_default();
        let Some((key, value)) = code.split_once('=') else {
            continue;
        };
        if key.trim() == "_闪帧" {
            return value
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|value| *value <= 1_000_000)
                .ok_or_else(|| WorkflowFailure::script("_闪帧 必须是 0 至 1000000 的固定整数"));
        }
    }
    Ok(0)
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
