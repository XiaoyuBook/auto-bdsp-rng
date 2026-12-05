//! 准备阶段编译脚本和 `.IL`，运行阶段只读取冻结资产。

use std::{collections::BTreeMap, sync::Arc};

use bdsp_actions::script_bridge::{LeaseGamepadSink, VisionLabelEvaluator};
use bdsp_ledger::StopCode;
use ecs_runtime::{
    AdapterError, GamepadSink, ImageLabel, RuntimeClock, ScriptBundle, ScriptInput, ScriptLocation,
    ScriptProgram, ScriptProgress, ScriptRuntime, compile_bundle,
};

use crate::ports::{AutomationContext, WorkflowFailure};

/// 槽位名到已编译脚本的映射。缺失项由流程的预检规则决定是否阻塞。
pub type FrozenScripts = BTreeMap<String, FrozenScript>;

/// 脚本首个物理输入前的一次性门禁。返回错误时解释器通过适配器静默释放租约。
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
        mut before_first_input: Option<&mut FirstInputCheck<'_>>,
    ) -> Result<(), WorkflowFailure> {
        ctx.check()?;
        let program = (*self.program).clone();
        let mut labels =
            VisionLabelEvaluator::new(ctx.frame_hub.as_ref(), ctx.expected_video_gen, &self.labels);
        if let Some(ocr) = ctx.ocr {
            labels = labels.with_ocr(ocr.as_ref());
        }
        if let Some(check) = before_lease {
            check()?;
        }
        // 当存在首键门禁（例如 TID 取名触发帧复核）时，延迟到门禁通过后的首次物理输入
        // 再申请控制器租约；否则在首键前先归中会写出 8 字节串口报文，违背“首次发键迟到零报文”。
        let inner = if before_first_input.is_some() {
            None
        } else {
            Some(LeaseGamepadSink::new(ctx.lease()?))
        };
        let mut gamepad = GuardedGamepad { ctx, inner };
        let mut runtime = ScriptRuntime::new(
            ctx.permit.run_id(),
            program,
            ScriptClock(ctx),
            &mut gamepad,
            &mut labels,
        )
        .with_before_first_input(|location| {
            ctx.check().map_err(adapter_failure)?;
            if let Some(check) = before_first_input.as_mut() {
                check(location)?;
            }
            Ok(())
        });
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
    inner: Option<LeaseGamepadSink>,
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
        let inner = match self.inner.as_mut() {
            Some(inner) => inner,
            None => {
                let lease = self.ctx.lease().map_err(adapter_failure)?;
                self.inner.insert(LeaseGamepadSink::new(lease))
            }
        };
        inner.apply(input)
    }

    fn neutral_for_pause(&mut self) -> Result<(), AdapterError> {
        match self.inner.as_mut() {
            Some(inner) => inner.neutral_for_pause(),
            None => Ok(()),
        }
    }

    fn release_after_run(
        &mut self,
        attempted_input: bool,
        neutral: bool,
    ) -> Result<(), AdapterError> {
        // 即使已经取消，也让原租约完成清理。首键门禁拒绝前未申请租约，保持严格零报文。
        match self.inner.as_mut() {
            Some(inner) => inner.release_after_run(attempted_input, neutral),
            None => Ok(()),
        }
    }
}
