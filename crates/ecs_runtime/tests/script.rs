use std::{cell::RefCell, fs, path::Path, rc::Rc};

use ecs_assets::{ScriptBundle, ScriptLocation, TextDocument};
use ecs_runtime::{
    AdapterError, GamepadSink, LabelEvaluator, RuntimeClock, ScriptInput, ScriptOutput,
    ScriptProgress, ScriptRecorder, ScriptRuntime, ScriptStatus, ScriptValue, StickSide,
    VirtualClock, compile_bundle, compile_text,
};

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Input(u64, ScriptInput),
    Pause,
    Settled(bool, bool),
    Label(String, u32),
    Print(String),
    Alert(String),
}

type Events = Rc<RefCell<Vec<Event>>>;

struct Pad(Events, VirtualClock);
impl GamepadSink for Pad {
    fn apply(&mut self, input: &ScriptInput) -> Result<(), AdapterError> {
        self.0
            .borrow_mut()
            .push(Event::Input(self.1.now_ms(), input.clone()));
        Ok(())
    }
    fn neutral_for_pause(&mut self) -> Result<(), AdapterError> {
        self.0.borrow_mut().push(Event::Pause);
        Ok(())
    }
    fn release_after_run(&mut self, started: bool, neutral: bool) -> Result<(), AdapterError> {
        self.0.borrow_mut().push(Event::Settled(started, neutral));
        Ok(())
    }
}

struct Labels(Events, Option<i32>);
impl LabelEvaluator for Labels {
    fn evaluate(&mut self, name: &str, from: &ScriptLocation) -> Result<i32, AdapterError> {
        self.0
            .borrow_mut()
            .push(Event::Label(name.into(), from.line));
        self.1.ok_or_else(|| AdapterError {
            code: "NO_FRAME".into(),
            message: "无可用画面".into(),
        })
    }
}

struct Output(Events);
impl ScriptOutput for Output {
    fn print(&mut self, message: &str, _: &ScriptLocation) -> Result<(), AdapterError> {
        self.0.borrow_mut().push(Event::Print(message.into()));
        Ok(())
    }
    fn alert(&mut self, message: &str, _: &ScriptLocation) -> Result<(), AdapterError> {
        self.0.borrow_mut().push(Event::Alert(message.into()));
        Ok(())
    }
}

fn button(key: &str, pressed: bool) -> ScriptInput {
    ScriptInput::Button {
        key: key.into(),
        pressed,
    }
}

fn fixtures() -> (Events, VirtualClock, Pad, Labels, Output) {
    let events = Events::default();
    let clock = VirtualClock::default();
    (
        events.clone(),
        clock.clone(),
        Pad(events.clone(), clock),
        Labels(events.clone(), None),
        Output(events),
    )
}

fn drain(
    runtime: &mut ScriptRuntime<'_, VirtualClock>,
    clock: &VirtualClock,
) -> Result<(), ecs_runtime::ScriptError> {
    for _ in 0..100_000 {
        match runtime.poll(256)? {
            ScriptProgress::Runnable => {}
            ScriptProgress::Waiting(ms) => {
                clock.advance(u64::from(ms));
            }
            ScriptProgress::Finished => return Ok(()),
            ScriptProgress::Paused => panic!("未继续暂停脚本"),
        }
    }
    panic!("超出测试执行预算 {:?}", runtime.state().position);
}

#[test]
fn integer_initializers_agree_with_execution_without_changing_editor_parameters() {
    // SPEC-05：合法表达式使用与运行时相同的类型和算术规则。编辑器依旧只看到文件顶部的参数。
    for (body, valid) in [
        ("_目标帧数 = -0x10", true),
        ("_目标帧数 = (+1 + 2) / 3", true),
        ("$页 = [1, 2]\n_目标帧数 = $页[1]", true),
        ("$页 = APPEND([1], RAND(10))\n_目标帧数 = $页[0:2][1]", true),
        ("$字 = 'a#b'\n_目标帧数 = LEN($字)", true),
        ("_目标帧数 = @图标 + $$TIME", true),
        ("_目标帧数 = raNd() + RAND(-1)", true),
        ("_目标帧数 = RAND(100) + TIME()", true),
        (
            "FUNC 分母: INT\nRETURN 2\nENDFUNC\n_目标帧数 = 4 / 分母()",
            true,
        ),
        ("_目标帧数 = RAND('100')", false),
        ("_目标帧数 = RAND(1.5)", false),
        ("_目标帧数 = RAND(1) / 0", false),
        // SPEC-05：函数体留给运行时，实参的类型和能确定的运算错误在进入函数前就能判断。
        (
            "FUNC 算($数: INT): INT\nRETURN $数\nENDFUNC\n_目标帧数 = 算('1')",
            false,
        ),
        (
            "FUNC 算($数: INT): INT\nRETURN $数\nENDFUNC\n_目标帧数 = 算(1 / 0)",
            false,
        ),
        (
            "FUNC 算($数: INT): INT\nRETURN $数\nENDFUNC\n_目标帧数 = 算(TIME())",
            true,
        ),
        (
            "FUNC 小数: DOUBLE\nRETURN 1.5\nENDFUNC\nFUNC 算($数: DOUBLE): INT\nRETURN 2\nENDFUNC\n_目标帧数 = 算(小数())",
            true,
        ),
        ("_目标帧数 = [@图标, 1][0]", true),
        ("_目标帧数 = [1, '字符串'][0]", false),
        ("_目标帧数 = [1][2]", false),
        // SPEC-05：下标里的变量不应抹掉被索引数组的长度、元素类型和实际分母。
        ("_序号 = 1\n_目标帧数 = [4000][_序号]", false),
        ("$序号 = 0\n$序号 += 1\n_目标帧数 = [4000][$序号 - 1]", true),
        ("$序号 = 0\n_目标帧数 = 4 / [0][$序号]", false),
        ("$序号 = 1\n_目标帧数 = ([1] + ['错'])[$序号]", false),
        ("$序号 = 0\n_目标帧数 = ([1] + ['错'])[$序号]", true),
        ("$页 = [1]\n_目标帧数 = ($页 + ['错'])[1]", false),
        ("$页 = [1]\n_目标帧数 = ($页 + ['错'])[0]", true),
        ("$页 = [1]\n_目标帧数 = ($页 + [2])[2]", false),
        ("_目标帧数 = ([1] + ['错'])[1]", false),
        ("_目标帧数 = ([1] + ['错'])[0]", true),
        ("_目标帧数 = 1 / LEN('')", false),
        ("_目标帧数 = 1 / LEN([])", false),
        ("$空 = ''\n_目标帧数 = 1 / LEN($空)", false),
        ("fUnC 本地\n_目标帧数 = 'x'\neNdfuNc\n_目标帧数 = 2", true),
        ("_目标帧数 = 1 + 2.0", false),
        ("$值 = 'x'\n$值 = 1\n_目标帧数 = $值", false),
        ("_目标帧数 = 1\n_目标帧数 += 1", false),
        ("_目标帧数 = 1\nIF 1\n_目标帧数 = 2\nENDIF", false),
    ] {
        let text = format!("$标记 = 0\n{body}\nA _目标帧数");
        let bundle = ScriptBundle::standalone("入口.ecs", &text);
        assert!(bundle.main.parameters().is_empty());
        let program = compile_bundle(&bundle).unwrap();
        let accepted = program.integer_initializer("_目标帧数").is_some();
        let (events, clock, mut pad, mut labels, _) = fixtures();
        labels.1 = Some(95);
        let mut runtime = ScriptRuntime::new("预检", program, clock.clone(), &mut pad, &mut labels)
            .with_parameter_overrides([("_目标帧数".into(), ScriptValue::Int(37))]);
        assert_eq!(drain(&mut runtime, &clock).is_ok(), valid, "{body}");
        assert_eq!(
            events
                .borrow()
                .contains(&Event::Input(37, button("A", false))),
            valid,
            "{body}"
        );
        assert_eq!(accepted, valid, "{body}");
    }
}

#[test]
fn integer_initializers_follow_the_selected_branch_before_injection() {
    // SPEC-05：每对只交换有效和无效赋值。既要阻止除零与越界，也不能因死分支拒绝可执行脚本。
    // 使用真实解释器和 37 ms 的 A 实发时刻验证，独立期望由选中的分支与常量决定。
    for first in [0, 1] {
        let other = 1 - first;
        for (guard, selected) in [
            (
                format!("$参数 = {first}\nIF 0\n$参数 = {other}\nENDIF"),
                first,
            ),
            (
                format!("IF 1\n$参数 = {first}\nELSE\n$参数 = {other}\nENDIF"),
                first,
            ),
            (
                format!(
                    "$条件 = 2\nIF $条件 == 1\n$参数 = {other}\nELIF $条件 == 2\n$条件 = 0\n$参数 = {first}\nELSE\n$参数 = {other}\nENDIF"
                ),
                first,
            ),
            (
                format!(
                    "$条件 = [0,1]\nIF $条件[1] AND 1\nIF 0 OR 0\n$参数 = {other}\nELSE\n$参数 = {first}\nENDIF\nELSE\n$参数 = {other}\nENDIF"
                ),
                first,
            ),
            (
                format!(
                    "$参数 = {first}\nIF 1 OR 1 / 0\n$参数 = {other}\nELSE\n$参数 = {first}\nENDIF"
                ),
                other,
            ),
            (
                format!("$参数 = {first}\nWHILE 0\n$参数 = {other}\nENDWHILE"),
                first,
            ),
            (
                format!("$参数 = {first}\nFOR 0\n$参数 = {other}\nNEXT"),
                first,
            ),
            (
                format!("$参数 = {other}\nFOR 2\n$参数 = {first}\nNEXT"),
                first,
            ),
            (
                format!("$参数 = {other}\nFOR $序 = 2 TO 1 STEP -1\n$参数 = {first}\nNEXT"),
                first,
            ),
            // SPEC-05/30：计数器在循环内遮蔽外部同名变量，循环结束后必须还原。
            (
                format!("$序 = {other}\nFOR $序 = {first} TO {first}\n$参数 = $序\nNEXT"),
                first,
            ),
            (
                format!(
                    "$序 = {first}\nFOR $序 = {other} TO {other}\n$参数 = $序\nNEXT\n$参数 = $序"
                ),
                first,
            ),
            (
                format!("$参数 = {first}\nFOR 1\nBREAK\n$参数 = {other}\nNEXT"),
                first,
            ),
            (
                format!("$参数 = {first}\nFOR 2\nIF 1\nCONTINUE\nENDIF\n$参数 = {other}\nNEXT"),
                first,
            ),
            (
                format!("$参数 = {other}\nFOR 1\nIF 0\nBREAK\nENDIF\n$参数 = {first}\nNEXT"),
                first,
            ),
            (
                format!("$参数 = {other}\nIF 'a' + 'b' == 'ab'\n$参数 = {first}\nENDIF"),
                first,
            ),
            (
                format!("$参数 = {other}\nIF [1] == [1]\n$参数 = {first}\nENDIF"),
                first,
            ),
            (
                format!("$条件 = TIME() > 0\nIF 1 OR $条件\n$参数 = {first}\nENDIF"),
                first,
            ),
            (
                format!(
                    "$条件 = TIME() > 0\nIF 1\n$参数 = {first}\nELIF $条件\n$参数 = {other}\nENDIF"
                ),
                first,
            ),
        ] {
            for (rhs, valid) in [
                ("10 / $参数", selected == 1),
                ("[8][$参数]", selected == 0),
                ("([1]+['错'])[$参数]", selected == 0),
            ] {
                let text = format!("{guard}\n_目标帧数 = {rhs}\nA _目标帧数");
                let program = compile_bundle(&ScriptBundle::standalone("分支.ecs", &text)).unwrap();
                let accepted = program.integer_initializer("_目标帧数").is_some();
                let (events, clock, mut pad, mut labels, _) = fixtures();
                let mut runtime =
                    ScriptRuntime::new("分支", program, clock.clone(), &mut pad, &mut labels)
                        .with_parameter_overrides([("_目标帧数".into(), ScriptValue::Int(37))]);
                assert_eq!(drain(&mut runtime, &clock).is_ok(), valid, "{text}");
                assert_eq!(
                    events
                        .borrow()
                        .contains(&Event::Input(37, button("A", false))),
                    valid,
                    "{text}"
                );
                assert_eq!(accepted, valid, "{text}");
            }
        }
    }
}

#[test]
fn integer_declarations_must_run_once_on_the_selected_path() {
    // SPEC-05：声明必须真正执行。跳过声明时解释器仍可能按默认零执行，不能把正常退出当成注入成功。
    for (before, after, valid) in [
        ("FOR 1\nBREAK", "NEXT", false),
        ("FOR 1\nCONTINUE", "NEXT", false),
        ("FOR 1\nFOR 2\nBREAK 2\nNEXT", "NEXT", false),
        ("FOR 1", "NEXT", true),
        ("FOR 2", "NEXT", false),
        // SPEC-05：先赋值再无条件跳出只会写一次。跳过 BREAK 的 CONTINUE 仍会重复写。
        ("WHILE 1", "BREAK\nEND", true),
        ("FOR 2", "BREAK\nNEXT", true),
        ("FOR", "BREAK\nNEXT", true),
        (
            "FOR $i=3 TO 1 STEP -1\nIF $i==3",
            "ENDIF\nBREAK\nNEXT",
            true,
        ),
        ("FOR 2", "IF 1\nCONTINUE\nENDIF\nBREAK\nNEXT", false),
        ("FOR 2", "IF 0\nBREAK\nENDIF\nNEXT", false),
        ("WHILE 0", "BREAK\nEND", false),
        ("FOR 0", "BREAK\nNEXT", false),
        ("FOR 2\nFOR 2", "BREAK\nNEXT\nNEXT", false),
        ("FOR 2", "FOR 2\nCONTINUE\nNEXT\nBREAK\nNEXT", true),
        ("FOR 2\nBREAK", "NEXT", false),
        ("IF 1", "ENDIF", true),
        ("IF 1 / 0", "ENDIF", false),
        ("IF 1 OR 1 / 0", "ENDIF", true),
        // SPEC-05：第二轮条件读到新值，不能拿首轮选中的分支证明循环后的声明必达。
        (
            "$i=1\nFOR 2\nIF $i\n$参数=1\nELSE\n$参数=0\nENDIF\n$i=0\nNEXT\nIF $参数",
            "ENDIF",
            false,
        ),
        (
            "FOR $i=1 TO 2\nIF $i==2",
            "ENDIF\nNEXT\n_目标帧数=100",
            false,
        ),
    ] {
        let text = format!("{before}\n_目标帧数=100\n{after}\nA (_目标帧数+1)");
        let mut program = compile_text("跳转.ecs", &text).unwrap();
        let accepted = program.integer_initializer("_目标帧数").is_some();
        program.replace_entry_integer("_目标帧数", 37);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut runtime = ScriptRuntime::new("跳转", program, clock.clone(), &mut pad, &mut labels);
        let applied = drain(&mut runtime, &clock).is_ok()
            && events
                .borrow()
                .contains(&Event::Input(38, button("A", false)));
        assert_eq!(applied, valid, "{text}");
        assert_eq!(accepted, valid, "{text}");
    }
}

#[test]
fn counted_guards_admit_exactly_one_real_parameter_write() {
    // SPEC-05：按计数器实际取值独立统计写入次数。先 CONTINUE 会跳过这次写入，声明后 BREAK
    // 则保留本次。验证负步长、端点、越过分界值及跨零，执行副本必须真正按 A 37 毫秒。
    for (first, last, step) in [(-3, 4, 2), (4, -3, -2), (1, 3, 1), (-1, 1, 1)] {
        let values: Vec<_> = std::iter::successors(Some(first), |i| Some(i + step))
            .take_while(|&i| if step > 0 { i <= last } else { i >= last })
            .collect();
        for threshold in -4..=5 {
            for op in ["==", "!=", "<", "<=", ">", ">="] {
                let selected = |&i: &i32| match op {
                    "==" => i == threshold,
                    "!=" => i != threshold,
                    "<" => i < threshold,
                    "<=" => i <= threshold,
                    ">" => i > threshold,
                    _ => i >= threshold,
                };
                let count = values.iter().copied().filter(selected).count();
                let condition = format!("IF $i {op} {threshold}");
                let write = "_目标帧数=10\nA _目标帧数";
                for (body, once) in [
                    (format!("{condition}\n{write}\nENDIF"), count == 1),
                    (
                        format!("{condition}\nCONTINUE\nENDIF\n{write}"),
                        values.len() - count == 1,
                    ),
                    (
                        format!("{write}\n{condition}\nBREAK\nENDIF"),
                        selected(&first),
                    ),
                ] {
                    let text = format!("FOR $i={first} TO {last} STEP {step}\n{body}\nNEXT");
                    let mut program = compile_text("循环.ecs", &text).unwrap();
                    let admitted = program.integer_initializer("_目标帧数").is_some();
                    program.replace_entry_integer("_目标帧数", 37);
                    let (events, clock, mut pad, mut labels, _) = fixtures();
                    let mut runtime =
                        ScriptRuntime::new("循环", program, clock.clone(), &mut pad, &mut labels);
                    let applied = drain(&mut runtime, &clock).is_ok()
                        && events
                            .borrow()
                            .contains(&Event::Input(37, button("A", false)));
                    assert_eq!(applied, once, "{text}");
                    assert_eq!(admitted, once, "{text}");
                }
            }
        }
    }
    // 两端跨度超过 i32::MAX，预检仍只需分析比较边界，不运行玩家循环。
    let text = "FOR $i=-2147483647 TO 2147483647\nIF $i==2147483647\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT";
    assert_eq!(
        compile_text("大范围.ecs", text)
            .unwrap()
            .integer_initializer("_目标帧数"),
        Some("10")
    );
}

#[test]
fn unrelated_loop_writes_do_not_count_as_parameter_writes() {
    // SPEC-05：原版在实际命中的那轮替换推进量。记录次数、另一分支的赋值与无关条件都不消耗声明。
    // 独立枚举实际轮次，既核对零次与多次的拒绝，也核对执行副本按 A 的真实时长。
    for (first, last, step) in [(1, 3, 1), (3, 1, -1), (-1, 1, 1), (0, 4, 2)] {
        for index in [first, first + step, last, last + step] {
            for (before, other, after) in [
                ("$计数+=1", "", ""),
                ("", "ELSE\n$计数=0", ""),
                ("", "", "$计数+=1"),
                ("$计数=$i", "", "IF $计数\n$记录+=1\nENDIF"),
            ] {
                for (op, once) in [("==", index != last + step), ("!=", false)] {
                    let text = format!(
                        "$计数=0\n$记录=0\nFOR $i={first} TO {last} STEP {step}\n{before}\nIF $i {op} {index}\n_目标帧数=10\nA _目标帧数\n{other}\nENDIF\n{after}\nNEXT"
                    );
                    let mut program = compile_text("计数.ecs", &text).unwrap();
                    let admitted = program.integer_initializer("_目标帧数").is_some();
                    program.replace_entry_integer("_目标帧数", 37);
                    let (events, clock, mut pad, mut labels, _) = fixtures();
                    let mut runtime =
                        ScriptRuntime::new("计数", program, clock.clone(), &mut pad, &mut labels);
                    let applied = drain(&mut runtime, &clock).is_ok()
                        && events
                            .borrow()
                            .contains(&Event::Input(37, button("A", false)));
                    assert_eq!(applied, once, "{text}");
                    assert_eq!(admitted, once, "{text}");
                }
            }
        }
    }
}

#[test]
fn a_counted_guard_sees_the_iteration_variable_and_not_the_outer_value() {
    // SPEC-05/30：独立枚举 64 组，既查漏放也查误拒。自动副本成功退出仍须核实 A 的实际时长。
    for outer in -1..=2 {
        for counter in -1..=2 {
            for guard in -1..=2 {
                let text = format!(
                    "$i={outer}\nFOR $i={counter} TO {counter}\nIF $i=={guard}\n_目标帧数=10\nENDIF\nNEXT\nA (_目标帧数+1)"
                );
                let mut program = compile_text("条件.ecs", &text).unwrap();
                assert_eq!(
                    program.integer_initializer("_目标帧数").is_some(),
                    counter == guard,
                    "{text}"
                );
                program.replace_entry_integer("_目标帧数", 37);
                let (events, clock, mut pad, mut labels, _) = fixtures();
                let mut runtime =
                    ScriptRuntime::new("计数器", program, clock.clone(), &mut pad, &mut labels);
                drain(&mut runtime, &clock).unwrap();
                let held = if counter == guard { 38 } else { 1 };
                assert!(
                    events
                        .borrow()
                        .contains(&Event::Input(held, button("A", false))),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn adjusted_flash_replaces_entry_assignments_and_keeps_imports_and_next_runs() {
    // SPEC-31：入口里两个函数的同名初值都要替换，包括分支内声明；导入库仍按原值等待。
    let mut bundle = ScriptBundle::standalone(
        "入口.ecs",
        "IMPORT '帮手.ecs'\nFUNC 起步\n_闪帧 = 60\nWAIT _闪帧\nENDFUNC\n\
         FUNC 接力\nIF 1\n_闪帧 = 30 + 2\nWAIT _闪帧\nENDIF\nENDFUNC\n\
         CALL 起步\nCALL 接力\nCALL 库动作\nA 1",
    );
    bundle.libraries.push((
        "lib/帮手.ecs".into(),
        TextDocument::new("FUNC 库动作\n_闪帧 = 17\nWAIT _闪帧\nENDFUNC"),
    ));
    let frozen = compile_bundle(&bundle).unwrap();
    for (adjust, at) in [(None, 109), (Some(8), 33), (Some(5), 27), (None, 109)] {
        let mut program = frozen.clone();
        if let Some(frames) = adjust {
            program.replace_entry_integer("_闪帧", frames);
        }
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut runtime = ScriptRuntime::new("撞闪", program, clock.clone(), &mut pad, &mut labels);
        drain(&mut runtime, &clock).unwrap();
        assert_eq!(events.borrow()[0], Event::Input(at, button("A", true)));
    }
}

#[test]
fn only_main_initializers_can_receive_task_overrides() {
    // SPEC-05/09：库内同名只读参数仍会抢占初值，单 $ 开关则只覆盖入口，后续仍允许改写。
    for (library, accepted) in [
        ("$标记 = 0", true),
        ("$精灵切换开关 = '库值'", true),
        ("_目标帧数 = 1", false),
    ] {
        let bundle = import_bundle(
            "_目标帧数 = 0\n$精灵切换开关 = 0\n$精灵切换开关 += 1\nA $精灵切换开关",
            library,
        );
        let program = compile_bundle(&bundle).unwrap();
        assert_eq!(program.integer_initializer("_目标帧数").is_some(), accepted);
        assert_eq!(program.integer_initializer("$精灵切换开关"), Some("0"));
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut runtime = ScriptRuntime::new("预检", program, clock.clone(), &mut pad, &mut labels)
            .with_local_initializer("$精灵切换开关", ScriptValue::Int(1));
        assert_eq!(drain(&mut runtime, &clock).is_ok(), accepted);
        assert_eq!(
            events
                .borrow()
                .contains(&Event::Input(2, button("A", false))),
            accepted
        );
    }
}

fn import_bundle(main: &str, library: &str) -> ScriptBundle {
    let mut bundle = ScriptBundle::standalone("入口.ecs", format!("IMPORT '库.ecs'\n{main}"));
    bundle
        .libraries
        .push(("lib/库.ecs".into(), TextDocument::new(library)));
    bundle
}

#[test]
fn imported_initializer_dependencies_use_the_defining_file() {
    // SPEC-05/09：两边的共享变量按各自所在文件求值，库内同名下标不能使入口误判为越界或有效。
    for (library_index, main_index, valid) in [(0, 0, true), (1, 0, false), (0, 1, false)] {
        let bundle = import_bundle(
            &format!("$序号 = {main_index}\n_目标帧数 = $$基数 + [2][$序号]\nA _目标帧数"),
            &format!("$序号 = {library_index}\n$$基数 = [3][$序号]"),
        );
        let program = compile_bundle(&bundle).unwrap();
        assert_eq!(program.integer_initializer("_目标帧数").is_some(), valid);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut runtime = ScriptRuntime::new("预检", program, clock.clone(), &mut pad, &mut labels);
        assert_eq!(drain(&mut runtime, &clock).is_ok(), valid);
        assert_eq!(
            events
                .borrow()
                .contains(&Event::Input(5, button("A", false))),
            valid
        );
    }
}

#[test]
fn imported_durations_keep_their_own_values_across_calls_pause_and_restart() {
    // SPEC-30：最小反例为库和入口均定义 $时长。跨库复用计数，入口热改与下一轮不能串值。
    let compile = |key| {
        let mut bundle = import_bundle(
            &format!("$时长 = 5000\nCALL 动作\n{key} $时长\nCALL 动作"),
            "IMPORT '计时.ecs'\nFUNC 动作\n$时长 += 1\nWAIT 10\nA $时长\nENDFUNC",
        );
        bundle
            .libraries
            .insert(0, ("lib/计时.ecs".into(), TextDocument::new("$时长 = 100")));
        compile_bundle(&bundle).unwrap()
    };
    let program = compile("B");
    for key in ["B", "X", "B"] {
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut runtime = ScriptRuntime::new(
            "重入",
            program.clone(),
            clock.clone(),
            &mut pad,
            &mut labels,
        );
        assert_eq!(runtime.poll(128).unwrap(), ScriptProgress::Waiting(10));
        assert_eq!(runtime.pause().unwrap().position.file, "lib/库.ecs");
        runtime.live_edit(compile(key)).unwrap();
        runtime.resume().unwrap();
        drain(&mut runtime, &clock).unwrap();
        assert_eq!(
            *events.borrow(),
            [
                Event::Input(10, button("A", true)),
                Event::Input(111, button("A", false)),
                Event::Input(111, button(key, true)),
                Event::Input(5111, button(key, false)),
                Event::Input(5121, button("A", true)),
                Event::Input(5223, button("A", false)),
                Event::Settled(true, true),
            ]
        );
    }
}

#[test]
fn imported_locals_parameters_and_loop_counters_shadow_only_their_own_scope() {
    // SPEC-30：库内声明独立于入口，函数的形参、计数器优先于库变量，$$ 仍由全局共享。
    for (body, expected) in [
        ("FUNC 动作\n$时长 = 7\nPRINT $时长\nENDFUNC\n", vec!["7"]),
        (
            "$时长 = '库'\nFUNC 动作\nPRINT $时长\nENDFUNC\n",
            vec!["库"],
        ),
        (
            "$时长 = 100\nFUNC 动作\nFOR $时长 = 1 TO 2\nPRINT $时长\nNEXT\nPRINT $时长\nENDFUNC\n",
            vec!["1", "2", "100"],
        ),
        (
            "FUNC 带参($时长)\nPRINT $时长\nENDFUNC\nFUNC 动作\nCALL 带参(3)\nENDFUNC\n",
            vec!["3"],
        ),
        (
            "$时长 = 9\nFOR $时长 = 1 TO 2\nPRINT $时长\nNEXT\nFUNC 动作\nPRINT $时长\nENDFUNC\n",
            vec!["1", "2", "9"],
        ),
        // 函数可以先定义后初始化。反向调用入口函数时，仍按入口自身的声明读取。
        (
            "FUNC 动作\nCALL 回调\nPRINT $时长\nENDFUNC\n$时长 = 9\n",
            vec!["5000", "9"],
        ),
    ] {
        let bundle = import_bundle(
            "FUNC 回调\nPRINT $时长\nENDFUNC\n$时长 = 5000\nCALL 动作\nPRINT $时长\nPRINT $$共享",
            &format!("{body}$$共享 = 8"),
        );
        let (events, clock, mut pad, mut labels, mut output) = fixtures();
        let mut runtime = ScriptRuntime::new(
            "作用域",
            compile_bundle(&bundle).unwrap(),
            clock.clone(),
            &mut pad,
            &mut labels,
        )
        .with_output(&mut output);
        drain(&mut runtime, &clock).unwrap();
        let expected: Vec<_> = expected
            .into_iter()
            .chain(["5000", "8"])
            .map(|text| Event::Print(text.into()))
            .chain([Event::Settled(false, true)])
            .collect();
        assert_eq!(*events.borrow(), expected, "{body}");
    }
}

#[test]
fn imported_names_cannot_substitute_for_missing_declarations_or_values() {
    // SPEC-30：跨文件读取和复合赋值都须在发键前定位。形参、分支和循环内的声明不得泄漏。
    for (main, library, file, line) in [
        ("A 1\nB $时长", "$时长 = 100", "入口.ecs", 3),
        (
            "$时长 = 5000\nCALL 动作",
            "FUNC 动作\nA $时长\nENDFUNC",
            "lib/库.ecs",
            2,
        ),
        (
            "$时长 = 5000\nCALL 动作",
            "FUNC 动作\n$时长 += 1\nENDFUNC",
            "lib/库.ecs",
            2,
        ),
        (
            "$时长 = 5000",
            "FUNC 甲($时长)\nENDFUNC\nFUNC 乙\nA $时长\nENDFUNC",
            "lib/库.ecs",
            4,
        ),
        (
            "$时长 = 5000",
            "IF TRUE\n$时长 = 1\nENDIF\nA $时长",
            "lib/库.ecs",
            4,
        ),
        (
            "FOR $时长 = 1 TO 2\nNEXT\nA $时长",
            "$时长 = 100",
            "入口.ecs",
            4,
        ),
    ] {
        let err = compile_bundle(&import_bundle(main, library)).unwrap_err();
        assert_eq!(
            (
                err.code.as_str(),
                err.location.file.as_str(),
                err.location.line
            ),
            ("SCRIPT_COMPILE", file, line)
        );
        assert!(err.message.contains("$时长"));
    }
    // 原版 WHILE 声明在函数内可见，但循环没进入时仍是未赋值，不能拿入口的 5000 继续发键。
    let bundle = import_bundle(
        "$时长 = 5000\nCALL 动作",
        "FUNC 动作\nWHILE FALSE\n$时长 = 1\nEND\nA $时长\nENDFUNC",
    );
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let mut runtime = ScriptRuntime::new(
        "未赋值",
        compile_bundle(&bundle).unwrap(),
        clock.clone(),
        &mut pad,
        &mut labels,
    );
    let err = drain(&mut runtime, &clock).unwrap_err();
    assert_eq!(
        (err.code.as_str(), err.location.line),
        ("SCRIPT_RUNTIME", 5)
    );
    assert!(err.message.contains("$时长"));
    assert_eq!(*events.borrow(), [Event::Settled(false, true)]);
}

#[test]
fn damaged_labels_only_block_scripts_that_reference_them() {
    let builtin = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
    let root = std::env::temp_dir().join(format!("ecs-damaged-labels-{}", std::process::id()));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    fs::create_dir_all(root.join("ImgLabel")).unwrap();
    fs::create_dir_all(root.join("lib")).unwrap();
    fs::write(root.join("ImgLabel/broken_label.IL"), "{").unwrap();
    fs::write(root.join("lib/wrapper.ecs"), "IMPORT 'inner.ecs'").unwrap();
    fs::write(root.join("lib/inner.ecs"), "PRINT @broken_label").unwrap();
    let repo = ecs_assets::ScriptRepository::new(&builtin, &root);
    let reason = repo.read_label("broken_label").unwrap_err().to_string();

    // 实际取名脚本、纯按键及健康标签脚本都应完整执行。
    for (bundle, expected_label) in [
        (repo.bundle("取名.txt"), None),
        (
            repo.bundle_document("test.ecs", TextDocument::new("A 20")),
            None,
        ),
        (
            repo.bundle_document("test.ecs", TextDocument::new("PRINT @宝可表\nA 20")),
            Some("宝可表"),
        ),
    ] {
        let bundle = bundle.unwrap();
        if let Some(label) = expected_label {
            assert!(bundle.labels.contains_key(label));
        }
        let program = compile_bundle(&bundle).unwrap();
        let (events, clock, mut pad, mut labels, _) = fixtures();
        labels.1 = Some(100);
        let mut runtime = ScriptRuntime::new("test", program, clock.clone(), &mut pad, &mut labels);
        drain(&mut runtime, &clock).unwrap();
        let events = events.borrow();
        assert!(events.iter().any(|event| matches!(event, Event::Input(..))));
        assert_eq!(
            events.iter().find_map(|event| match event {
                Event::Label(name, _) => Some(name.as_str()),
                _ => None,
            }),
            expected_label
        );
    }

    // 主文件、直接库和递归导入的坏标签引用应定位到表达式所在行。
    for (text, file, line) in [
        ("A 20\nPRINT @broken_label", "test.ecs", 2),
        ("IMPORT 'inner.ecs'", "lib/inner.ecs", 1),
        ("IMPORT 'wrapper.ecs'", "lib/inner.ecs", 1),
    ] {
        let bundle = repo
            .bundle_document("test.ecs", TextDocument::new(text))
            .unwrap();
        let error = compile_bundle(&bundle).unwrap_err();
        assert!(error.message.contains("broken_label"), "{error}");
        assert!(error.message.contains(&reason), "{error}");
        assert_eq!(error.location.file, file);
        assert_eq!(error.location.line, line);
    }
}

// 位置标签命中，进入战斗后界面标签消失，使轮询脚本走到正常终态。
struct EncounterLabels;
impl LabelEvaluator for EncounterLabels {
    fn evaluate(&mut self, label: &str, _: &ScriptLocation) -> Result<i32, AdapterError> {
        Ok(if matches!(label, "宝可表" | "喷雾消失了") {
            0
        } else {
            100
        })
    }
}

#[test]
fn all_shipped_scripts_compile_and_execute() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
    let mut count = 0;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
        {
            continue;
        }
        let doc = TextDocument::read(&path).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        let program = compile_text(name, doc.text()).unwrap_or_else(|error| panic!("{error}"));
        let (events, clock, mut pad, _, mut output) = fixtures();
        let mut labels = EncounterLabels;
        let mut runtime =
            ScriptRuntime::new("fixture", program, clock.clone(), &mut pad, &mut labels)
                .with_output(&mut output);
        drain(&mut runtime, &clock).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(runtime.state().status, ScriptStatus::Idle, "{name}");
        assert!(
            events
                .borrow()
                .iter()
                .any(|event| matches!(event, Event::Input(_, _))),
            "{name}"
        );
        count += 1;
    }
    assert_eq!(count, 23);
}

#[test]
fn pause_retains_lease_freezes_wait_and_replays_held_on_edited_resume() {
    let (events, clock, mut pad, mut labels, mut output) = fixtures();
    let program = compile_text("script.ecs", "A DOWN\nLS LEFT\nWAIT 100\nA UP\nPRINT old").unwrap();
    let mut runtime = ScriptRuntime::new("run-7", program, clock.clone(), &mut pad, &mut labels)
        .with_output(&mut output);
    assert_eq!(runtime.poll(40).unwrap(), ScriptProgress::Waiting(100));
    clock.advance(27);
    assert_eq!(runtime.state().wait_left_ms, Some(73));
    let snapshot = runtime.pause().unwrap();
    assert_eq!(snapshot, runtime.pause().unwrap());
    assert_eq!(snapshot.position.line, 3);
    assert_eq!(snapshot.wait_left_ms, Some(73));
    assert_eq!(
        snapshot.held_inputs,
        [
            button("A", true),
            ScriptInput::Stick {
                side: StickSide::Left,
                x: 0,
                y: 128
            }
        ]
    );
    assert_eq!(events.borrow().last(), Some(&Event::Pause));
    clock.advance(3000);
    assert_eq!(runtime.state().wait_left_ms, Some(73));
    let incompatible = compile_text("script.ecs", "B DOWN\nLS LEFT\nWAIT 100\nB UP").unwrap();
    assert_eq!(
        runtime.live_edit(incompatible).unwrap_err().location.line,
        1
    );
    assert_eq!(runtime.pause_snapshot(), Some(snapshot));
    let updated = compile_text("script.ecs", "# remap position\nA DOWN\nLS LEFT\nWAIT 100\nIF FALSE\n  A @missing\nENDIF\nA UP\nLS RESET\nPRINT new").unwrap();
    runtime.live_edit(updated).unwrap();
    assert_eq!(runtime.pause_snapshot().unwrap().position.line, 4);
    runtime.resume().unwrap();
    assert_eq!(runtime.poll(40).unwrap(), ScriptProgress::Waiting(73));
    clock.advance(72);
    assert_eq!(runtime.poll(40).unwrap(), ScriptProgress::Waiting(1));
    clock.advance(1);
    drain(&mut runtime, &clock).unwrap();
    assert_eq!(
        *events.borrow(),
        [
            Event::Input(0, button("A", true)),
            Event::Input(
                0,
                ScriptInput::Stick {
                    side: StickSide::Left,
                    x: 0,
                    y: 128
                }
            ),
            Event::Pause,
            Event::Input(3027, button("A", true)),
            Event::Input(
                3027,
                ScriptInput::Stick {
                    side: StickSide::Left,
                    x: 0,
                    y: 128
                }
            ),
            Event::Input(3100, button("A", false)),
            Event::Input(
                3100,
                ScriptInput::Stick {
                    side: StickSide::Left,
                    x: 128,
                    y: 128
                }
            ),
            Event::Print("new".into()),
            Event::Settled(true, true),
        ]
    );
}

#[test]
fn accessed_label_failure_reports_its_line_and_releases_all_held_inputs() {
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let program = compile_text(
        "visual.ecs",
        "A DOWN\nB DOWN\nIF TRUE\n  IF @画面 > 50\n    X 10\n  ENDIF\nENDIF",
    )
    .unwrap();
    assert!(program.label_references().contains("画面"));
    assert!(events.borrow().is_empty());
    let mut runtime = ScriptRuntime::new("id", program, clock.clone(), &mut pad, &mut labels);
    let error = drain(&mut runtime, &clock).unwrap_err();
    assert_eq!(
        (
            error.code.as_str(),
            error.location.file.as_str(),
            error.location.line
        ),
        ("NO_FRAME", "visual.ecs", 4)
    );
    assert_eq!(runtime.state().status, ScriptStatus::Error);
    runtime.stop().unwrap();
    assert_eq!(
        *events.borrow(),
        [
            Event::Input(0, button("A", true)),
            Event::Input(0, button("B", true)),
            Event::Label("画面".into(), 4),
            Event::Input(0, button("A", false)),
            Event::Input(0, button("B", false)),
            Event::Settled(true, true)
        ]
    );
}

#[test]
fn before_first_input_guard_can_abort_after_wait_with_zero_reports() {
    let (events, clock, mut pad, mut labels, mut output) = fixtures();
    let program = compile_text("test.ecs", "WAIT 50\nALERT 准备好\nA DOWN\nWAIT 100").unwrap();
    let clock_at_hook = clock.clone();
    let mut runtime = ScriptRuntime::new("id", program, clock.clone(), &mut pad, &mut labels)
        .with_output(&mut output)
        .with_before_first_input(move |loc| {
            assert_eq!(loc.line, 3);
            assert_eq!(clock_at_hook.now_ms(), 1000);
            Err(AdapterError {
                code: "TOO_LATE".into(),
                message: "触发点已过".into(),
            })
        });
    assert_eq!(runtime.poll(40).unwrap(), ScriptProgress::Waiting(50));
    runtime.pause().unwrap();
    runtime.resume().unwrap();
    clock.advance(1000);
    assert_eq!(runtime.poll(40).unwrap_err().code, "TOO_LATE");
    assert_eq!(
        *events.borrow(),
        [Event::Alert("准备好".into()), Event::Settled(false, true)]
    );
}

#[test]
fn imported_function_keeps_caller_expression_and_nested_loop_frames() {
    let (events, clock, mut pad, mut labels, mut output) = fixtures();
    let main = "IMPORT 'helper.ecs'\n$result = 10 + calc(3)\nPRINT old & $result";
    let old_library = "FUNC calc($n: INT): INT\n$sum = 0\nFOR $i = 1 TO $n\n  WAIT 10\n  IF $i == 2\n    CONTINUE\n  ENDIF\n  $sum += $i\nNEXT\nRETURN $sum\nENDFUNC";
    let compile = |main, library| {
        let mut bundle = ScriptBundle::standalone("test.ecs", main);
        bundle
            .libraries
            .push(("lib/helper.ecs".into(), TextDocument::new(library)));
        compile_bundle(&bundle).unwrap()
    };
    let mut runtime = ScriptRuntime::new(
        "id",
        compile(main, old_library),
        clock.clone(),
        &mut pad,
        &mut labels,
    )
    .with_output(&mut output);
    assert_eq!(runtime.poll(256).unwrap(), ScriptProgress::Waiting(10));
    clock.advance(5);
    assert_eq!(runtime.pause().unwrap().position.file, "lib/helper.ecs");
    let new_main = main.replace("PRINT old", "PRINT new");
    let new_lib = old_library.replace("$sum += $i", "$sum += $i * 2");
    runtime.live_edit(compile(&new_main, &new_lib)).unwrap();
    runtime.resume().unwrap();
    drain(&mut runtime, &clock).unwrap();
    assert_eq!(clock.now_ms(), 30);
    assert_eq!(
        *events.borrow(),
        [Event::Print("new18".into()), Event::Settled(false, true)]
    );
}

#[test]
fn ocr_threshold_and_short_circuit_only_read_the_entered_label() {
    let (events, clock, mut pad, mut labels, _) = fixtures();
    labels.1 = Some(50);
    let program = compile_text(
        "test.ecs",
        "IF FALSE AND @隐藏\n  X\nELIF @文字 >= 50\n  Y 5\nELSE\n  B\nENDIF",
    )
    .unwrap();
    let mut runtime = ScriptRuntime::new("id", program, clock.clone(), &mut pad, &mut labels);
    drain(&mut runtime, &clock).unwrap();
    assert_eq!(
        *events.borrow(),
        [
            Event::Label("文字".into(), 3),
            Event::Input(0, button("Y", true)),
            Event::Input(5, button("Y", false)),
            Event::Settled(true, true)
        ]
    );
}

// SPEC-30: 最小反例为晚一毫秒按下、松开后又等一毫秒，首尾空闲均不能进入脚本。
#[test]
fn recording_trims_idle_before_press_and_after_release() {
    let mut recorder = ScriptRecorder::new(0);
    recorder.record(1, &button("A", true)).unwrap();
    recorder.record(2, &button("A", false)).unwrap();
    assert_eq!(recorder.finish(3).unwrap(), "A DOWN\nWAIT 1\nA UP");
}

// SPEC-30: 最小空录制只经过一毫秒，导出也必须为空。
#[test]
fn empty_recording_has_no_wait() {
    assert_eq!(ScriptRecorder::new(0).finish(1).unwrap(), "");
}

// SPEC-30: 任意首尾空闲与重复输入都不改变导出，操作间等待按原毫秒数保留。
#[test]
fn recording_idle_does_not_change_exports() {
    let max_wait = i32::MAX as u64;
    for leading in [0, 1, 73, max_wait + 2] {
        for trailing in [0, 1, 91, max_wait + 2] {
            let start = 11;
            let first = start + leading;
            for (gap, expected) in [
                (0, "A UP".into()),
                (7, "WAIT 7\nA UP".into()),
                (max_wait + 2, format!("WAIT {max_wait}\nWAIT 2\nA UP")),
            ] {
                let mut recorder = ScriptRecorder::new(start);
                assert!(
                    recorder
                        .record(first, &button("A", false))
                        .unwrap()
                        .is_empty()
                );
                assert_eq!(
                    recorder.record(first, &button("A", true)).unwrap(),
                    ["A DOWN"]
                );
                recorder.record(first + gap, &button("A", true)).unwrap();
                recorder.record(first + gap, &button("A", false)).unwrap();
                recorder
                    .record(first + gap + trailing, &button("A", false))
                    .unwrap();
                assert_eq!(
                    recorder.finish(first + gap + trailing).unwrap(),
                    format!("A DOWN\n{expected}")
                );
            }
            let mut empty = ScriptRecorder::new(start);
            empty.record(first, &button("A", false)).unwrap();
            empty
                .record(
                    first + trailing,
                    &ScriptInput::Stick {
                        side: StickSide::Left,
                        x: 128,
                        y: 128,
                    },
                )
                .unwrap();
            assert_eq!(empty.finish(first + trailing).unwrap(), "");
        }
    }
}

// SPEC-29: 暂停/停止共用的录制结尾会释放所有且仅释放仍然按住的控件。
#[test]
fn recording_finish_releases_every_held_control() {
    for key in ["A", "B", "LCLICK", "UPRIGHT"] {
        for hold_ms in [0, 1, 63] {
            for (side, stick) in [(StickSide::Left, "LS"), (StickSide::Right, "RS")] {
                let mut recorder = ScriptRecorder::new(0);
                recorder.record(0, &button("X", true)).unwrap();
                recorder.record(0, &button("X", false)).unwrap();
                recorder.record(0, &button(key, true)).unwrap();
                recorder
                    .record(0, &ScriptInput::Stick { side, x: 0, y: 255 })
                    .unwrap();
                let wait = if hold_ms == 0 {
                    String::new()
                } else {
                    format!("WAIT {hold_ms}\n")
                };
                assert_eq!(
                    recorder.finish(hold_ms).unwrap(),
                    format!(
                        "X DOWN\nX UP\n{key} DOWN\n{stick} (0,255)\n{wait}{key} UP\n{stick} RESET"
                    )
                );
            }
        }
    }
}

// SPEC-30: 旧指令的大小写、参数和调用形式均须收到同一条中文编译诊断。
#[test]
fn removed_amiibo_command_reports_unsupported_at_source() {
    for keyword in ["AMIIBO", "amiibo", "AmIiBo"] {
        for statement in [
            format!("{keyword} 0"),
            format!("{keyword}\t15 # 旧脚本"),
            keyword.to_owned(),
            format!("{keyword}(0)"),
            format!("CALL {keyword} 0"),
            format!("_x = {keyword}(0)"),
        ] {
            let error = compile_text("legacy.ecs", &format!("WAIT 0\n{statement}")).unwrap_err();
            assert_eq!(error.code, "SCRIPT_COMPILE");
            assert_eq!(error.message, "本软件不支持 Amiibo 功能");
            assert_eq!(error.location.file, "legacy.ecs");
            assert_eq!(error.location.line, 2);
        }
    }
    // 注释和字符串里同名的普通文本仍然可用。
    assert!(compile_text("legacy.ecs", "# AMIIBO\nPRINT 'AMIIBO'").is_ok());
}

#[test]
fn recorded_hat_edges_replay_in_all_eight_directions() {
    // SPEC-29/30：录制器输出键名在前，UP/DOWN 同时是方向名和动作，松开后不能误按相反方向。
    for key in [
        "UP",
        "DOWN",
        "LEFT",
        "RIGHT",
        "UPLEFT",
        "UPRIGHT",
        "DOWNLEFT",
        "DOWNRIGHT",
    ] {
        for release in [false, true] {
            let mut recorder = ScriptRecorder::new(0);
            recorder.record(10, &button(key, true)).unwrap();
            if release {
                recorder.record(110, &button(key, false)).unwrap();
            }
            let text = recorder.finish(110).unwrap();
            let program = compile_text("录制.ecs", &text).unwrap();
            let (events, clock, mut pad, mut labels, _) = fixtures();
            let mut runtime =
                ScriptRuntime::new("回放", program, clock.clone(), &mut pad, &mut labels);
            drain(&mut runtime, &clock).unwrap();
            assert_eq!(
                *events.borrow(),
                [
                    Event::Input(0, button(key, true)),
                    Event::Input(100, button(key, false)),
                    Event::Settled(true, true),
                ],
                "{text}"
            );
        }
    }
}

#[test]
fn unambiguous_button_prefix_and_suffix_syntax_still_agree() {
    // SPEC-29：无歧义的前缀兼容写法和录制器后缀均按原键位执行，大小写不影响动作。
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let program = compile_text(
        "方向.ecs",
        "dOwN Left\nup left\nLeft down\nLEFT up\nDOWN A\nA UP",
    )
    .unwrap();
    let mut runtime = ScriptRuntime::new("兼容", program, clock.clone(), &mut pad, &mut labels);
    drain(&mut runtime, &clock).unwrap();
    assert_eq!(
        *events.borrow(),
        [
            Event::Input(0, button("LEFT", true)),
            Event::Input(0, button("LEFT", false)),
            Event::Input(0, button("LEFT", true)),
            Event::Input(0, button("LEFT", false)),
            Event::Input(0, button("A", true)),
            Event::Input(0, button("A", false)),
            Event::Settled(true, true),
        ]
    );
}

#[test]
fn recording_folds_repeated_input_and_round_trips() {
    let mut recorder = ScriptRecorder::new(10);
    assert_eq!(recorder.record(10, &button("A", true)).unwrap(), ["A DOWN"]);
    assert!(recorder.record(15, &button("A", true)).unwrap().is_empty());
    assert_eq!(
        recorder.record(30, &button("A", false)).unwrap(),
        ["WAIT 20", "A UP"]
    );
    let stick = ScriptInput::Stick {
        side: StickSide::Right,
        x: 50,
        y: 210,
    };
    assert_eq!(
        recorder.record(35, &stick).unwrap(),
        ["WAIT 5", "RS (50,210)"]
    );
    let text = recorder.finish(45).unwrap();
    assert_eq!(
        text,
        "A DOWN\nWAIT 20\nA UP\nWAIT 5\nRS (50,210)\nWAIT 10\nRS RESET"
    );
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let program = compile_text("recording.ecs", &text).unwrap();
    let mut runtime = ScriptRuntime::new("id", program, clock.clone(), &mut pad, &mut labels);
    drain(&mut runtime, &clock).unwrap();
    assert_eq!(
        *events.borrow(),
        [
            Event::Input(0, button("A", true)),
            Event::Input(20, button("A", false)),
            Event::Input(25, stick),
            Event::Input(
                35,
                ScriptInput::Stick {
                    side: StickSide::Right,
                    x: 128,
                    y: 128
                }
            ),
            Event::Settled(true, true)
        ]
    );
}

#[test]
fn stop_during_pause_terminates_once_without_restoring_keys() {
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let program = compile_text("test.ecs", "A 500\nB 10").unwrap();
    let mut runtime = ScriptRuntime::new("id", program, clock, &mut pad, &mut labels);
    assert_eq!(runtime.poll(256).unwrap(), ScriptProgress::Waiting(500));
    runtime.pause().unwrap();
    runtime.stop().unwrap();
    runtime.stop().unwrap();
    assert!(runtime.resume().is_err());
    assert_eq!(runtime.poll(256).unwrap(), ScriptProgress::Finished);
    assert_eq!(
        *events.borrow(),
        [
            Event::Input(0, button("A", true)),
            Event::Pause,
            Event::Settled(true, true)
        ]
    );
}

#[test]
fn reference_traces_match_archived_player_entry() {
    // 从迁移回放语料的 actions/reports/waits 提取的数量与 FNV-1a 摘要。
    // 操作的绝对时间以虚拟时钟零点为基准，手柄协议字节由宿主适配器编码。
    let fixtures = [
        (
            "阿尔宙斯.txt",
            84248,
            356,
            0x6f2cad2f4ebfb0fe,
            356,
            0xfdc960ee511c8e6f,
        ),
        (
            "冥王龙.txt",
            15085,
            66,
            0xb870c0824dd9b685,
            75,
            0xe251fa9a9ed9f03d,
        ),
        (
            "御三家测种.txt",
            61947,
            58,
            0x5424c221b705ea12,
            57,
            0x349aeb3285988258,
        ),
        (
            "御三家撞帧.txt",
            34483,
            36,
            0x7a35a4e33252ccaf,
            39,
            0x4cd0ad6de21a6405,
        ),
        (
            "取名.txt",
            9185,
            42,
            0xa3be435f1c6ffb46,
            41,
            0x5d7daaa6f8f1d307,
        ),
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
    for (name, elapsed, action_count, action_digest, wait_count, wait_digest) in fixtures {
        let text = TextDocument::read(root.join(name)).unwrap();
        let (events, clock, mut pad, mut labels, _) = self::fixtures();
        let program = compile_text(name, text.text()).unwrap();
        let mut runtime =
            ScriptRuntime::new("archive", program, clock.clone(), &mut pad, &mut labels);
        let mut waits = Vec::new();
        loop {
            match runtime.poll(256).unwrap() {
                ScriptProgress::Runnable => {}
                ScriptProgress::Waiting(ms) => {
                    waits.push(format!("{}:{ms}\n", clock.now_ms()));
                    clock.advance(u64::from(ms));
                }
                ScriptProgress::Finished => break,
                ScriptProgress::Paused => panic!("脚本未暂停"),
            }
            assert!(waits.len() <= wait_count, "{name}");
        }
        let events = events.borrow();
        let actions: Vec<_> = events
            .iter()
            .filter_map(|event| {
                let Event::Input(at, input) = event else {
                    return None;
                };
                let action = match input {
                    ScriptInput::Button { key, pressed } => {
                        format!("{} {key}", if *pressed { "Down" } else { "Up" })
                    }
                    ScriptInput::Stick { side, x, y } => format!(
                        "Stick {} ({x},{y})",
                        if *side == StickSide::Left { "LS" } else { "RS" }
                    ),
                };
                Some(format!("{at}:{action}\n"))
            })
            .collect();
        assert_eq!(clock.now_ms(), elapsed, "{name}");
        assert_eq!(actions.len(), action_count, "{name}");
        assert_eq!(trace_digest(&actions), action_digest, "{name}");
        assert_eq!(waits.len(), wait_count, "{name}");
        assert_eq!(trace_digest(&waits), wait_digest, "{name}");
    }
}

fn trace_digest(trace: &[String]) -> u64 {
    trace
        .iter()
        .flat_map(|line| line.bytes())
        .fold(0xcbf29ce484222325, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        })
}

#[test]
fn external_calls_use_host_binding_and_work_inside_a_while_expression() {
    use ecs_runtime::{ScriptExternal, ScriptValue};

    #[derive(Default)]
    struct Bindings(Vec<i32>);

    impl ScriptExternal for Bindings {
        fn call(
            &mut self,
            module: &str,
            name: &str,
            args: &[ScriptValue],
            location: &ScriptLocation,
        ) -> Result<ScriptValue, AdapterError> {
            assert_eq!((module, name, location.line), ("registered", "advance", 4));
            let [ScriptValue::Int(x)] = args else {
                panic!("参数类型有误")
            };
            self.0.push(*x);
            Ok(ScriptValue::Int(*x + 1))
        }
    }

    let (_, clock, mut pad, mut labels, _) = fixtures();
    let mut bindings = Bindings::default();
    let code = "EXTERN FUNC advance($n:INT):INT FROM 'registered'\n$n = 0\nWHILE $n < 3\n$n = advance($n)\nENDWHILE";
    let program = compile_text("extern.ecs", code).unwrap();
    {
        let mut runtime = ScriptRuntime::new("test", program, clock.clone(), &mut pad, &mut labels)
            .with_external(&mut bindings);
        drain(&mut runtime, &clock).unwrap();
    }
    assert_eq!(bindings.0, [0, 1, 2]);
}

#[test]
fn called_writes_determine_whether_the_only_initializer_runs() {
    // SPEC-05/09/30：同一函数是否调用、修改根变量还是形参都会改变声明可达性。
    // 不能沿用调用前的旧值，也不能把未进入的函数体算成有效赋值。
    for key in ["$$允许", "$允许"] {
        for old in [0, 1] {
            for new in [0, 1] {
                for change in [format!("{key}={new}"), format!("{key}+={}", new - old)] {
                    for (call, taken) in [
                        ("", false),
                        ("CALL 更新", true),
                        ("IF 0\nCALL 更新\nENDIF", false),
                        ("IF 1\nCALL 更新\nENDIF", true),
                    ] {
                        let expected = if taken { new } else { old } == 1;
                        let text = format!(
                            "{key}={old}\nFUNC 更新\n{change}\nENDFUNC\n{call}\nIF {key}\n_目标帧数=10\nA _目标帧数\nENDIF\nB 1"
                        );
                        let mut program = compile_text("调用.ecs", &text).unwrap();
                        let admitted = program.integer_initializer("_目标帧数").is_some();
                        program.replace_entry_integer("_目标帧数", 37);
                        let (events, clock, mut pad, mut labels, _) = fixtures();
                        let mut runtime = ScriptRuntime::new(
                            "调用",
                            program,
                            clock.clone(),
                            &mut pad,
                            &mut labels,
                        );
                        drain(&mut runtime, &clock).unwrap();
                        let actions = events.borrow();
                        assert_eq!(
                            actions.contains(&Event::Input(37, button("A", false))),
                            expected,
                            "{text}"
                        );
                        assert!(
                            actions.contains(&Event::Input(
                                if expected { 37 } else { 0 },
                                button("B", true)
                            )),
                            "{text}"
                        );
                        assert_eq!(admitted, expected, "{text}");
                    }
                }
            }
        }
    }
}

#[test]
fn function_effects_respect_scope_and_the_actual_call_site() {
    // SPEC-05/09/30：形参及库内的单 $ 不能污染入口。表达式、间接调用与共享库的 $$ 都会改变根变量。
    for (main, lib, expected) in [
        (
            "$门=1\nFUNC 改($门)\n$门=0\nENDFUNC\nCALL 改 1\nIF $门",
            "",
            true,
        ),
        (
            "$门=1\nCALL 改\nIF $门",
            "$门=1\nFUNC 改\n$门=0\nENDFUNC",
            true,
        ),
        (
            "$$门=1\nCALL 改\nIF $$门",
            "FUNC 改\n$$门=0\nENDFUNC",
            false,
        ),
        (
            "$$门=1\nFUNC 调用\nCALL 改\nENDFUNC\nCALL 调用\nIF $$门",
            "FUNC 改\n$$门=0\nENDFUNC",
            false,
        ),
        (
            "$$门=1\nFUNC 改: INT\n$$门=0\nRETURN 1\nENDFUNC\n$值=改()\nIF $$门",
            "",
            false,
        ),
        (
            "$$门=1\nFUNC 改\n$$门=0\nENDFUNC\nCALL 改\n$$门=1\nIF $$门",
            "",
            true,
        ),
        ("$$门=1\nFUNC 改\n$$门=0\nENDFUNC\nIF $$门", "", true),
    ] {
        let text = format!("{main}\n_目标帧数=10\nA _目标帧数\nENDIF");
        let mut program = compile_bundle(&import_bundle(&text, lib)).unwrap();
        let admitted = program.integer_initializer("_目标帧数").is_some();
        program.replace_entry_integer("_目标帧数", 37);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut runtime =
            ScriptRuntime::new("作用域", program, clock.clone(), &mut pad, &mut labels);
        drain(&mut runtime, &clock).unwrap();
        assert_eq!(
            events
                .borrow()
                .contains(&Event::Input(37, button("A", false))),
            expected,
            "{text}"
        );
        assert_eq!(admitted, expected, "{text}");
    }
}

#[test]
fn call_effects_follow_replacements_short_circuits_and_loop_boundaries() {
    // SPEC-05/09：用真实执行结果和独立的条件值交叉核对。循环在第一轮读取旧值，
    // 后续轮次只能读到轮末调用写入的新值。已被替换、被短路的函数都不产生写入。
    for old in [0, 1] {
        for new in [0, 1] {
            let write = format!("$$门={new}");
            for (body, site, expected) in [
                (format!("IF 1\n{write}\nENDIF"), "CALL 改", new),
                (format!("IF 0\n{write}\nENDIF"), "CALL 改", old),
                (write.clone(), "CALL 包装", new),
                (write.clone(), "IF 1 OR 改()\nWAIT 0\nENDIF", old),
                (write.clone(), "_目标帧数=改()", old),
                (
                    write.clone(),
                    "FOR 2\nIF $$门\n$有效=1\nELSE\n$有效=0\nENDIF\nCALL 改\nNEXT\n$$门=$有效",
                    new,
                ),
                (
                    write.clone(),
                    "FOR 17\nIF $$门\n$有效=1\nELSE\n$有效=0\nENDIF\nCALL 改\nNEXT\n$$门=$有效",
                    new,
                ),
                (write.clone(), "FOR 2\nBREAK\nCALL 改\nNEXT", old),
            ] {
                let text = format!(
                    "$$门={old}\nFUNC 包装\nCALL 改\nENDFUNC\nFUNC 改: INT\n{body}\nRETURN 1\nENDFUNC\n{site}\nIF $$门\n$精灵切换开关=0\nIF $精灵切换开关\nA 37\nENDIF\nENDIF"
                );
                let mut program = compile_text("调用分支.ecs", &text).unwrap();
                let admitted = program
                    .integer_initializer_with_inputs("$精灵切换开关", &["_目标帧数"])
                    .is_some();
                program.replace_entry_integer("_目标帧数", 37);
                program.replace_entry_local_digits("$精灵切换开关", 1, false);
                let (events, clock, mut pad, mut labels, _) = fixtures();
                let mut run =
                    ScriptRuntime::new("调用", program, clock.clone(), &mut pad, &mut labels);
                drain(&mut run, &clock).unwrap();
                assert_eq!(
                    events
                        .borrow()
                        .contains(&Event::Input(37, button("A", false))),
                    expected == 1,
                    "{text}"
                );
                assert_eq!(
                    run.assigned_in_entry("$精灵切换开关"),
                    expected == 1,
                    "{text}"
                );
                assert_eq!(admitted, expected == 1, "{text}");
            }
        }
    }
    // 不能在预检递归展开用户调用或按循环次数模拟。递归可能改门值，不据此放行。
    for (site, expected) in [
        ("CALL 递归", false),
        (
            "FOR 2147483647\nIF $$门\n$有效=1\nELSE\n$有效=0\nENDIF\nCALL 改\nNEXT\n$$门=$有效",
            true,
        ),
    ] {
        let text = format!(
            "$$门=1\nFUNC 递归\nCALL 递归\n$$门=0\nENDFUNC\nFUNC 改\n$$门=1\nENDFUNC\n{site}\nIF $$门\n_目标帧数=10\nENDIF"
        );
        assert_eq!(
            compile_text("大范围.ecs", &text)
                .unwrap()
                .integer_initializer("_目标帧数")
                .is_some(),
            expected,
            "{text}"
        );
    }
}

#[test]
fn called_switch_write_keeps_the_entry_type() {
    // SPEC-09：换队首开关已是入口整数。函数内重新赋字符串会在实际按键前出错，不能准入。
    for (value, valid) in [("0", true), ("'0'", false), ("false", false)] {
        let text =
            format!("$精灵切换开关=0\nFUNC 准备\n$精灵切换开关={value}\nENDFUNC\nCALL 准备\nA 1");
        let mut program = compile_text("开关.ecs", &text).unwrap();
        let admitted = program.integer_initializer("$精灵切换开关").is_some();
        program.replace_entry_local_digits("$精灵切换开关", 1, false);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut run = ScriptRuntime::new("切换", program, clock.clone(), &mut pad, &mut labels);
        assert_eq!(drain(&mut run, &clock).is_ok(), valid, "{text}");
        assert_eq!(
            events
                .borrow()
                .contains(&Event::Input(1, button("A", false))),
            valid,
            "{text}"
        );
        assert_eq!(admitted, valid, "{text}");
    }
}

// SPEC-05/09：按原版把 37 注入分支内的声明，既看写入也看 A 的实际按下、松开与终态。
// 若没有写入，或原版在循环内写多次，不能把一次成功的按键当作准入依据。
fn check_guarded_injection(text: &str, writes: usize) {
    let mut program = compile_text("开关.ecs", text).unwrap();
    let admitted = program.integer_initializer("_目标帧数").is_some();
    program.replace_entry_integer("_目标帧数", 37);
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let mut run = ScriptRuntime::new("开关", program, clock.clone(), &mut pad, &mut labels);
    let completed = drain(&mut run, &clock).is_ok();
    assert_eq!(completed, writes <= 1, "{text}");
    if writes == 1 {
        assert!(run.assigned_in_entry("_目标帧数"));
        assert_eq!(
            &*events.borrow(),
            &[
                Event::Input(0, button("A", true)),
                Event::Input(37, button("A", false)),
                Event::Settled(true, true)
            ],
            "{text}"
        );
    } else if writes == 0 {
        assert!(!run.assigned_in_entry("_目标帧数"));
        assert_eq!(&*events.borrow(), &[Event::Settled(false, true)], "{text}");
    }
    assert_eq!(admitted, writes == 1, "{text}");
}

#[test]
fn constant_flag_loops_match_the_actual_injection_and_input() {
    // SPEC-05：独立按每轮选择计算写入次数。门值可在声明前、轮末或跳转前被覆盖。
    let hit = "IF $门\n_目标帧数=100\nA _目标帧数\nENDIF";
    for (first, last, step) in [(1, 1, 1), (1, 2, 1), (1, 3, 1), (3, 1, -1), (-1, 4, 2)] {
        for initial in [0, 1] {
            for tail in [0, 1] {
                for op in ["==", "!=", "<", ">"] {
                    for threshold in 0..=3 {
                        for branch in ["BREAK", "CONTINUE", "$门=0", "$门=1"] {
                            let mut flag = initial;
                            let mut count = 0;
                            let mut i = first;
                            while if step > 0 { i <= last } else { i >= last } {
                                let selected = match op {
                                    "==" => i == threshold,
                                    "!=" => i != threshold,
                                    "<" => i < threshold,
                                    _ => i > threshold,
                                };
                                i += step;
                                if selected {
                                    match branch {
                                        "BREAK" => break,
                                        "CONTINUE" => continue,
                                        "$门=0" => flag = 0,
                                        _ => flag = 1,
                                    }
                                }
                                count += flag;
                                flag = tail;
                            }
                            let start = format!(
                                "$门={initial}\nFOR $i={first} TO {last} STEP {step}\nIF $i{op}{threshold}\n{branch}\nENDIF"
                            );
                            check_guarded_injection(
                                &format!("{start}\n$门={tail}\nNEXT\n{hit}"),
                                flag,
                            );
                            check_guarded_injection(
                                &format!("{start}\n{hit}\n$门={tail}\nNEXT"),
                                count,
                            );
                        }
                    }
                }
            }
        }
    }
    // 超大循环只分析比较分界。第一轮进入、后续进入、跨段再写三种情况不能混用。
    for (initial, tail, once) in [(1, 0, true), (0, 1, false), (1, 1, false), (0, 0, false)] {
        let body =
            format!("$门={initial}\nFOR $i=-2147483647 TO 2147483647\n{hit}\n$门={tail}\nNEXT");
        assert_eq!(
            compile_text("边界.ecs", &body)
                .unwrap()
                .integer_initializer("_目标帧数")
                .is_some(),
            once,
            "{body}"
        );
    }
}

#[test]
fn spec05_loop_flag_comparisons_follow_the_previous_pass() {
    // SPEC-05：原版允许同一分支声明后立即按键。第一轮读初值，余下各轮读轮末常量。
    // 正反比较都要区分零次、仅一次和重复声明，不能把比较本身当作读开关的真值。
    for n in 1..=3 {
        for initial in [0, 1] {
            for tail in [0, 1] {
                let ones = initial + (n - 1) * tail;
                for (test, writes) in [
                    ("$门==1", ones),
                    ("$门!=0", ones),
                    ("0<$门", ones),
                    ("1<=$门", ones),
                    ("$门>0", ones),
                    ("$门>=1", ones),
                    ("0==$门", n - ones),
                    ("1!=$门", n - ones),
                ] {
                    let text = format!(
                        "$门={initial}\nFOR {n}\nIF {test}\n_目标帧数=100\nA _目标帧数\nENDIF\n$门={tail}\nNEXT"
                    );
                    check_guarded_injection(&text, writes);
                }
            }
        }
    }
    // SPEC-05：超大跨度也只检查分界附近的轮次，第二轮才首次命中时必须检查第三轮。
    for (initial, tail, once) in [(1, 0, true), (0, 1, false)] {
        let text = format!(
            "$门={initial}\nFOR 2147483647\nIF $门==1\n_目标帧数=100\nA _目标帧数\nENDIF\n$门={tail}\nNEXT"
        );
        assert_eq!(
            compile_text("大范围.ecs", &text)
                .unwrap()
                .integer_initializer("_目标帧数")
                .is_some(),
            once,
            "{text}"
        );
    }
}

#[test]
fn short_circuit_calls_only_change_the_gate_if_evaluated() {
    // SPEC-05：右侧调用受短路影响。用左值和运算符独立求期望，不把未求值的赋值算成已执行。
    for old in [0, 1] {
        for new in [0, 1] {
            for (lhs, truth) in [
                ("0", false),
                ("1", true),
                ("$x", old == 1),
                ("1-$x", old == 0),
            ] {
                for op in ["AND", "OR"] {
                    let expected = if truth == (op == "AND") { new } else { old };
                    for (guard, writes) in [("$$门", expected), ("1-$$门", 1 - expected)] {
                        let text = format!(
                            "$$门={old}\n$x={old}\nFUNC 改(): INT\n$$门={new}\nRETURN 1\nENDFUNC\n$y={lhs} {op} 改()\nIF {guard}\n_目标帧数=100\nA _目标帧数\nENDIF"
                        );
                        check_guarded_injection(&text, writes);
                    }
                }
            }
        }
    }
}

#[test]
fn nested_short_circuit_calls_use_each_left_operand() {
    // SPEC-05/09：AND 优先于 OR。对照显式括号，右侧会将判断条件翻转。
    for a in [0, 1] {
        for b in [0, 1] {
            for (test, called) in [
                ("$a OR $b AND 改()", a == 0 && b == 1),
                ("($a OR $b) AND 改()", a == 1 || b == 1),
                ("$a AND $b OR 改()", a == 0 || b == 0),
                ("($a AND $b) OR 改()", a == 0 || b == 0),
            ] {
                for old in [0, 1] {
                    let text = format!(
                        "$$门={old}\n$a={a}\n$b={b}\nFUNC 改(): INT\n$$门={}\nRETURN 1\nENDFUNC\n$y={test}\nIF $$门\n_目标帧数=100\nA _目标帧数\nENDIF",
                        1 - old
                    );
                    check_guarded_injection(&text, if called { 1 - old } else { old });
                }
            }
        }
    }
}

#[test]
fn spec05_short_circuit_calls_follow_both_subtrees_and_if_conditions() {
    // SPEC-05/09：先求左侧，再按 AND / OR 决定是否进入右侧。调用藏在左子树时，
    // 外层右值不能撤回已经发生的写入。相同表达式放在赋值和 IF 条件中应一致。
    for a in [0, 1] {
        for b in [0, 1] {
            for (test, called) in [
                (format!("{a} OR 改()"), a == 0),
                (format!("({a} OR 改()) OR {b}"), a == 0),
                (format!("{a} OR ({b} OR 改())"), a == 0 && b == 0),
                ("($a AND 改()) OR $b".into(), a == 1),
                ("($a OR 改()) AND $b".into(), a == 0),
                ("$a AND (改() OR $b)".into(), a == 1),
                ("$a OR ($b AND 改())".into(), a == 0 && b == 1),
            ] {
                for old in [0, 1] {
                    for site in [format!("$y={test}"), format!("IF {test}\n$y=1\nENDIF")] {
                        let text = format!(
                            "$$门={old}\n$a={a}\n$b={b}\nFUNC 改(): INT\n$$门={}\nRETURN 1\nENDFUNC\n{site}\nIF $$门\n_目标帧数=100\nA _目标帧数\nENDIF",
                            1 - old
                        );
                        check_guarded_injection(&text, if called { 1 - old } else { old });
                    }
                }
            }
        }
    }
}

#[test]
fn spec05_short_circuit_writes_cannot_prove_a_skipped_branch() {
    // SPEC-05：改写开关不等于本次 IF 成立。不能回头用新值重选分支，已跳过的 ELIF 也不调用。
    for body in [
        "IF $$门 OR 改()\n_目标帧数=100\nA _目标帧数\nENDIF",
        "IF 1\n$y=0\nELIF 0 OR 改()\n$y=1\nENDIF\nIF $$门\n_目标帧数=100\nA _目标帧数\nENDIF",
    ] {
        let text = format!("$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 0\nENDFUNC\n{body}");
        check_guarded_injection(&text, 0);
    }
    // SPEC-09：注入前默认值不能证明另一项声明必到，未知设备读数也不能代替实际求值。
    for guard in ["_目标帧数", "RAND(2)", "$$TIME"] {
        for site in [
            format!("$y={guard} OR 改()"),
            format!("$y=({guard} OR 改()) OR 0"),
            format!("$y=NOT ({guard} OR 改())"),
            format!("IF {guard} OR 改()\n$y=1\nENDIF"),
            format!("IF NOT ({guard} OR 改())\n$y=1\nENDIF"),
        ] {
            let text = format!(
                "_目标帧数=100\n$$门=1\nFUNC 改(): INT\n$$门=0\nRETURN 1\nENDFUNC\n{site}\nIF $$门\n$精灵切换开关=0\nENDIF"
            );
            let p = compile_text("待注入.ecs", &text).unwrap();
            assert_eq!(
                p.integer_initializer_with_inputs("$精灵切换开关", &["_目标帧数"]),
                None,
                "{text}"
            );
        }
    }
}

#[test]
fn spec05_counted_gate_updates_follow_the_real_pass() {
    // SPEC-05：每轮增减的开关可能只在首轮、末轮或中间一轮满足条件。更新放在判断前后各验一次。
    check_guarded_injection(
        "$门=0\nFOR 2\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门+=1\nNEXT",
        1,
    );
    for (update, delta) in [
        ("$门+=1", 1),
        ("$门-=2", -2),
        ("$门=$门+2", 2),
        ("$门=1+$门", 1),
        ("$门=$门-1", -1),
    ] {
        for start in [-2, 0, 3] {
            for n in [0, 1, 2, 3, 7, 13] {
                for before in [false, true] {
                    let values = (0..n).map(|i| start + delta * (i + i32::from(before)));
                    for (test, count) in [
                        ("$门", values.clone().filter(|v| *v != 0).count()),
                        ("$门==1", values.clone().filter(|v| *v == 1).count()),
                        ("-1>=$门", values.clone().filter(|v| *v <= -1).count()),
                        ("$门>5", values.clone().filter(|v| *v > 5).count()),
                    ] {
                        let hit = format!("IF {test}\n_目标帧数=10\nA _目标帧数\nENDIF");
                        let body = if before {
                            format!("{update}\n{hit}")
                        } else {
                            format!("{hit}\n{update}")
                        };
                        check_guarded_injection(
                            &format!("$门={start}\nFOR {n}\n{body}\nNEXT"),
                            count,
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn spec05_counted_gate_keeps_the_last_value_and_counter_scope() {
    // SPEC-05/09：换队首时初值会变，不能拿默认的 0 推导只会在第二轮声明。
    let text = "$精灵切换开关=0\nFOR 2\nIF $精灵切换开关\n_目标帧数=10\nA _目标帧数\nENDIF\n$精灵切换开关+=1\nNEXT";
    check_guarded_injection(text, 1);
    let program = compile_text("切换.ecs", text).unwrap();
    assert_eq!(
        program.integer_initializer_with_inputs("_目标帧数", &["$精灵切换开关"]),
        None
    );
    // SPEC-05/30：末轮的更新不能丢失。计数器还原外层同名变量，跳转不能凭空制造更新。
    for (body, writes) in [
        ("FOR 17\n$门+=1\nNEXT\nIF $门==17", 1),
        ("FOR 17\n$门+=1\nNEXT\nIF $门==3", 0),
        ("$i=10\nFOR $i=9 TO 1 STEP -2\n$门+=2\nNEXT\nIF $门==$i", 1),
        ("FOR $门=1 TO 2\n$无关=1\nNEXT\nIF $门", 0),
        ("FOR 7\n$门+=1\nIF $门==2\nBREAK\nENDIF\nNEXT\nIF $门==2", 1),
        ("FOR 7\nCONTINUE\n$门+=1\nNEXT\nIF $门", 0),
    ] {
        check_guarded_injection(
            &format!("$门=0\n{body}\n_目标帧数=10\nA _目标帧数\nENDIF"),
            writes,
        );
    }
    // SPEC-05：超大跨度只看条件分界。重复命中、根本没命中、可能跳过更新或溢出回绕不能放行。
    for (test, admitted) in [
        ("$门==2147483646", true),
        ("$门>=2147483645", false),
        ("$门==2147483647", false),
    ] {
        let text = format!("$门=0\nFOR 2147483647\nIF {test}\n_目标帧数=10\nENDIF\n$门+=1\nNEXT");
        assert_eq!(
            compile_text("边界.ecs", &text)
                .unwrap()
                .integer_initializer("_目标帧数")
                .is_some(),
            admitted,
            "{text}"
        );
    }
    for body in [
        "FOR $门=0 TO 1\nIF $门\n_目标帧数=10\nENDIF\n$门+=1\nNEXT",
        "FOR 7\nIF $门==3\n_目标帧数=10\nENDIF\n$门+=1\n$门=0\nNEXT",
        "FOR 7\nIF $门==3\n_目标帧数=10\nENDIF\nIF $门==2\nCONTINUE\nENDIF\n$门+=1\nNEXT",
        "FOR 9\nIF $门==0\n_目标帧数=10\nENDIF\n$门+=1073741824\nNEXT",
    ] {
        let text = format!("$门=0\n{body}");
        assert_eq!(
            compile_text("跳过.ecs", &text)
                .unwrap()
                .integer_initializer("_目标帧数"),
            None,
            "{text}"
        );
    }
}

#[test]
fn spec05_wrapped_short_circuit_calls_still_follow_evaluation_order() {
    // SPEC-05/09：NOT、比较和下标等外层表达式只改变结果。是否调用仍由通向调用的 AND、OR 决定。
    check_guarded_injection(
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\n$x=NOT (0 OR 改())\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
        1,
    );
    for a in [0, 1] {
        for old in [0, 1] {
            for (test, called) in [
                ("NOT ($a OR 改())", a == 0),
                ("NOT (NOT ($a AND 改()))", a == 1),
                ("($a AND 改()) == true", a == 1),
                ("false != ($a OR 改())", a == 0),
                ("[NOT ($a OR 改())][0]", a == 0),
                ("$a OR NOT (0 OR 改())", a == 0),
            ] {
                for site in [format!("$x={test}"), format!("IF {test}\n$x=0\nENDIF")] {
                    let text = format!(
                        "$$门={old}\n$a={a}\nFUNC 改(): INT\n$$门={}\nRETURN 1\nENDFUNC\n{site}\nIF $$门\n_目标帧数=10\nA _目标帧数\nENDIF",
                        1 - old
                    );
                    check_guarded_injection(&text, if called { 1 - old } else { old });
                }
            }
        }
    }
    // SPEC-05：调用前的左值不能按调用后的新门值重算，否则会误放实际跳过的声明。
    check_guarded_injection(
        "$$门=0\nFUNC 改(): INT\n$$门=1\nRETURN 0\nENDFUNC\n$x=NOT ($$门 OR 改())\nIF $$门 AND NOT $x\n_目标帧数=10\nA _目标帧数\nENDIF",
        0,
    );
}

#[test]
fn spec05_last_conditional_assignment_drives_the_gate_after_the_loop() {
    // SPEC-05：声明在循环外时，也要先追溯分支条件的轮末赋值。只有上一轮的开关控制本轮选择。
    for initial in [0, 1] {
        for tail in [1, 0] {
            for n in [2, 0, 1, 3, 17] {
                for old in [0, 1] {
                    let text = format!(
                        "$门={initial}\n$开={old}\nFOR {n}\nIF $门\n$开=1\nELSE\n$开=0\nENDIF\n$门={tail}\nNEXT\nIF $开\n_目标帧数=10\nA _目标帧数\nENDIF"
                    );
                    check_guarded_injection(
                        &text,
                        match n {
                            0 => old,
                            1 => initial,
                            _ => tail,
                        },
                    );
                }
            }
        }
    }
    // SPEC-05：开关互相改写时不存在稳定的轮末常量，不得把第三轮当作第四轮。
    check_guarded_injection(
        "$门=0\nFOR 4\nIF $门\n$门=0\nELSE\n$门=1\nENDIF\nNEXT\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF",
        0,
    );
}

#[test]
fn spec05_leading_constant_keeps_the_action_inside_the_guard() {
    // SPEC-05：复杂条件不一定能证明声明必达。只把常量声明前移，原分支仍决定是否发键。
    // 这几组与归档解释器对照过，原执行副本与前移版都只应按一次 A 37 毫秒。
    for condition in [
        "$门=-3\n$开=0\nFOR $i=1 TO 2\nIF $i==3\nCONTINUE\nENDIF\nIF $门\n$开=1\nELSE\n$开=0\nENDIF\n$门+=1\nNEXT\nIF $开",
        "$门=-3\n$开=0\nFOR $i=1 TO 2\nIF $开\nBREAK\nENDIF\nIF $门\n$开=1\nELSE\n$开=0\nENDIF\n$门+=1\nNEXT\nIF $开",
        "$门=-3\n$开=0\nFOR $i=1 TO 3\nIF $开!=1\n$开=1\nELSE\n$开=0\nENDIF\n$门+=1\nNEXT\nIF $开",
        "$$门=0\nFUNC 改(): INT\n$$门=0\nRETURN 0\nENDFUNC\n$x=NOT ($$门 OR 改())\nIF $x",
    ] {
        check_guarded_injection(&format!("_目标帧数=10\n{condition}\nA _目标帧数\nENDIF"), 1);
    }
    // SPEC-05：复杂跳转、长循环复制和函数副作用可能让预检无法证明声明只执行一次。
    // 只前移常量声明，保留条件、变量改写与按键的次序，直接核对注入后的完整输入。
    for body in [
        "$$门=0\n$y=0\nFUNC 改(): INT\n$$门=1\nRETURN 1\nENDFUNC\nIF $y\n$x=1\nELIF 改()\n$x=2\nENDIF\nIF $$门\nA _目标帧数\nENDIF",
        "$a=0\n$b=1\nFOR $i=1 TO 2\n$a=$b\nIF $a\nA _目标帧数\nENDIF\nBREAK\nNEXT",
        "$a=0\n$b=1\n$门=0\nFOR $i=1 TO 4\n$a=$b\nIF $a\n$门=1\nELSE\n$门=0\nENDIF\n$b=$a\nNEXT\nIF $门\nA _目标帧数\nENDIF",
        "$g=0\nFOR $i=1 TO 4\n$g=$i\nIF $g==1\nA _目标帧数\nENDIF\nNEXT",
        "FUNC f(): INT\nRETURN 0\nENDFUNC\n$v=(1 AND f()) OR 1\nIF $v\nA _目标帧数\nENDIF",
    ] {
        check_guarded_injection(&format!("_目标帧数=10\n{body}"), 1);
    }
    // SPEC-05：第二轮末尾可能回绕，前移声明时仍只在第二轮按键，不能把动作提到循环之前。
    check_guarded_injection(
        "_目标帧数=10\n$门=0\n$开=0\nFOR $i=1 TO 2\nIF $门\nA _目标帧数\nENDIF\n$门+=1073741824\nNEXT",
        1,
    );
}

#[test]
fn spec05_cross_pass_reads_use_the_previous_tail_for_each_write() {
    // SPEC-05/09：本轮复制的是上轮末值。独立推算写入次数，前置声明把漏声明的反例反转成重复写入。
    let write = "_目标帧数=10\nA _目标帧数\n";
    for count in [1, 2, 3, 4, 7] {
        for (first, last, step) in [(1, count, 1), (count, 1, -1)] {
            for (initial, tail) in [(1, 0), (0, 1), (0, 0), (1, 1)] {
                for which in [first, last] {
                    for prior in [0, 1] {
                        let expected = prior + if which == first { initial } else { tail };
                        let text = format!(
                            "$g={initial}\n$h=0\nFOR $i={first} TO {last} STEP {step}\nIF $i=={which}\n$h=$g\nENDIF\n$g={tail}\nNEXT\n{}IF $h\n{write}ENDIF",
                            write.repeat(prior)
                        );
                        check_guarded_injection(&text, expected);
                    }
                }
            }
        }
    }
    // SPEC-05：依赖可能经多条赋值传递，尾部也可能是反馈或复合写，不能沿用入口旧值。
    for tail in ["$g=0", "$g-=1", "$g=1-$g", "$g=$h"] {
        let text = format!(
            "$g=1\n$h=0\nFOR $i=1 TO 2\nIF $i==2\n$h=$g\nENDIF\n{tail}\nNEXT\nIF $h\n{write}ENDIF"
        );
        check_guarded_injection(&text, 0);
    }
    for tail in [0, 1] {
        let text = format!(
            "$g={}\n$m=0\n$h=0\nFOR $i=1 TO 3\nIF $i==3\n$h=$m\nENDIF\n$m=$g\n$g={tail}\nNEXT\nIF $h\n{write}ENDIF",
            1 - tail
        );
        check_guarded_injection(&text, tail);
    }
}

#[test]
fn spec05_copied_flag_may_only_reach_the_declaration_on_the_third_pass() {
    // SPEC-05：第 1 轮写入 g，第 2 轮复制给 h，第 3 轮才首次读到。若还有第 4 轮则是重复声明。
    for n in [2, 3, 4, 5, 9] {
        for (initial, tail, test) in [(0, 1, "$h"), (1, 0, "$h==0")] {
            let text = format!(
                "$g={initial}\n$h={initial}\nFOR {n}\nIF {test}\n_目标帧数=10\nA _目标帧数\nENDIF\n$h=$g\n$g={tail}\nNEXT"
            );
            check_guarded_injection(&text, n - 2);
        }
    }
    let text = "$g=0\n$h=0\nFOR 2147483647\nIF $h\n_目标帧数=10\nENDIF\n$h=$g\n$g=1\nNEXT";
    assert_eq!(
        compile_text("长区间.ecs", text)
            .unwrap()
            .integer_initializer("_目标帧数"),
        None
    );
}

#[test]
fn spec05_short_loops_keep_the_only_write_in_place() {
    // SPEC-05：原版这些循环均只按一次 A。保留原声明位置，验跳过、回绕、互赋、复合条件和计数器。
    for text in [
        "$门=0\nFOR 2\nIF $门==2\nCONTINUE\nENDIF\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门=1\nNEXT",
        "$门=0\nFOR 2\nIF $门\n_目标帧数=10\nA _目标帧数\nENDIF\n$门+=1073741824\nNEXT",
        "$开=0\nFOR 3\nIF $开!=1\n$开=1\nELSE\n$开=0\nENDIF\nNEXT\nIF $开\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$a=0\n$b=1\nFOR 2\nIF $a\n_目标帧数=10\nA _目标帧数\nENDIF\n$a=$b\nNEXT",
        "$a=0\n$b=1\nFOR 2\nIF $a OR $b\n_目标帧数=10\nA _目标帧数\nENDIF\n$b=0\nNEXT",
        "$a=1\nFOR $i=1 TO 2\nIF $i==$a\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT",
        "$a=0\nFOR $i=1 TO 3\nIF $i==2\n$a=0\nENDIF\nIF $a\n_目标帧数=10\nA _目标帧数\nENDIF\n$a+=1\nNEXT",
    ] {
        check_guarded_injection(text, 1);
    }
    // SPEC-05：CONTINUE 的条件同样读取上轮末值，不能因此多算一次声明或把缺失当成必达。
    for initial in [0, 1] {
        let text = format!(
            "$g={initial}\nFOR $i=1 TO 2\nIF $g\nCONTINUE\nENDIF\nIF $i==2\n_目标帧数=10\nA _目标帧数\nENDIF\n$g=1\nNEXT"
        );
        check_guarded_injection(&text, 0);
    }
}

#[test]
fn spec05_immutable_loop_thresholds_match_literal_bounds_and_real_inputs() {
    // SPEC-05：长循环用计数器或等差变量对比不变整数时，改用变量名不能丢掉唯一一轮的按键。
    // 独立枚举命中次数，并让解释器核对恰好一次 A 37 毫秒、零次无按键、重复时执行失败。
    for n in [3, 4, 5, 11] {
        for fixed in ["_指定轮", "$指定轮", "$$指定轮"] {
            for limit in [0, 1, 2, n - 1, n, n + 1] {
                for (body, values) in [
                    (format!("FOR $i=1 TO {n}"), (1..=n).collect::<Vec<_>>()),
                    (format!("FOR $i={n} TO 1 STEP -1"), (1..=n).rev().collect()),
                    (format!("$i=0\nFOR {n}\n$i+=1"), (1..=n).collect()),
                    (
                        format!("$i={n}+2\nFOR {n}\n$i-=2"),
                        (0..n).map(|a| n - 2 * a).collect(),
                    ),
                ] {
                    for (guard, count) in [
                        (
                            format!("$i=={fixed}"),
                            values.iter().filter(|&&i| i == limit).count(),
                        ),
                        (
                            format!("{fixed}==$i"),
                            values.iter().filter(|&&i| i == limit).count(),
                        ),
                        (
                            format!("$i<={fixed}"),
                            values.iter().filter(|&&i| i <= limit).count(),
                        ),
                        (
                            format!("{fixed}<$i"),
                            values.iter().filter(|&&i| i > limit).count(),
                        ),
                    ] {
                        check_guarded_injection(
                            &format!(
                                "{fixed}={limit}\n{body}\nIF {guard}\n_目标帧数=100\nA _目标帧数\nENDIF\nNEXT"
                            ),
                            count,
                        );
                    }
                }
            }
        }
    }
    // SPEC-05/09：同名计数器会遮蔽外值。循环内改写、函数副作用或本轮注入都不能视为固定阈值。
    for text in [
        "$i=1\nFOR $i=1 TO 7\nIF $i==$i\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT",
        "$限=1\nFOR $i=1 TO 7\nIF $i==$限\n_目标帧数=10\nA _目标帧数\nENDIF\n$限=7\nNEXT",
        "$$限=1\nFUNC 改\n$$限=7\nENDFUNC\nFOR $i=1 TO 7\nIF $$限==$i\n_目标帧数=10\nA _目标帧数\nENDIF\nCALL 改\nNEXT",
    ] {
        check_guarded_injection(text, 2);
    }
    let text = "$精灵切换开关=1\nFOR $i=1 TO 7\nIF $i==$精灵切换开关\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT";
    check_guarded_injection(text, 1);
    let program = compile_text("切换.ecs", text).unwrap();
    assert_eq!(
        program.integer_initializer_with_inputs("_目标帧数", &["$精灵切换开关"]),
        None
    );
}

#[test]
fn spec05_while_calls_include_the_exit_test_before_the_guarded_input() {
    // SPEC-05/09：条件先更新变量再比较。末次不进循环也算一次，独立逐次计数对照实际 A 和松键。
    for key in ["$g", "$$g"] {
        for (initial, delta, op, reverse) in [
            (0, 1, "<", ">"),
            (-2, 2, "<=", ">="),
            (4, -1, ">", "<"),
            (3, -2, ">=", "<="),
        ] {
            for end in [1, 2, 3, 0, -2, 7] {
                let mut last = initial;
                loop {
                    last += delta;
                    if !match op {
                        "<" => last < end,
                        "<=" => last <= end,
                        ">" => last > end,
                        _ => last >= end,
                    } {
                        break;
                    }
                }
                // SPEC-05：归档解释器的单声明副本另核这四种写法。前置声明再验证漏判重复写。
                for test in [format!("检查(){op}{end}"), format!("{end}{reverse}检查()")]
                    .into_iter()
                    .flat_map(|term| {
                        [
                            format!("NOT (NOT ({term}))"),
                            format!("({term}) AND 1"),
                            format!("({term}) OR 0"),
                            term,
                        ]
                    })
                {
                    for wanted in [initial + delta, last, last + delta] {
                        let prefix = format!(
                            "{key}={initial}\nFUNC 检查(): INT\n{key}+={delta}\nRETURN {key}\nENDFUNC\nWHILE {test}\n$z=0\nEND"
                        );
                        let write = "_目标帧数=10\nA _目标帧数\n";
                        for prior in 0..=1 {
                            let text = format!(
                                "{prefix}\n{}IF {key}=={wanted}\n{write}ENDIF",
                                write.repeat(prior)
                            );
                            check_guarded_injection(&text, prior + usize::from(last == wanted));
                        }
                    }
                }
            }
        }
    }
    // SPEC-05：只检查比较端点，不可按次数展开。遇到回绕则不能用外推值证明声明会执行。
    for (start, delta, end, expected) in
        [(0, 1, 2147483647, true), (2147483646, 2, 2147483647, false)]
    {
        let text = format!(
            "$g={start}\nFUNC 检查(): INT\n$g+={delta}\nRETURN $g\nENDFUNC\nWHILE 检查()<{end}\nEND\nIF $g=={end}\n_目标帧数=10\nENDIF"
        );
        assert_eq!(
            compile_text("边界.ecs", &text)
                .unwrap()
                .integer_initializer("_目标帧数")
                .is_some(),
            expected,
            "{text}"
        );
    }
}

#[test]
fn spec05_while_calls_do_not_leak_the_first_pass_through_other_paths() {
    // SPEC-05：检查与 FOR 次数表达式的差异。CONTINUE 仍会求值，BREAK 直接离开。
    let before = "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC";
    for (body, writes) in [
        ("FOR 检查()+2\n$z=0\nNEXT", 1),
        ("IF 检查()<2\n$z=0\nENDIF", 1),
        ("WHILE NOT (检查()>=3)\n$z=0\nEND", 0),
        ("WHILE 0 AND 检查()<3\n$z=0\nEND", 0),
        ("WHILE 检查()<3\nIF $$g==1\nCONTINUE\nENDIF\nBREAK\nEND", 0),
        ("WHILE 检查()<3\nBREAK\nEND", 1),
        ("WHILE 检查()<3\nCONTINUE\nEND", 0),
        ("WHILE 检查()<3 AND 1\n$z=0\nEND", 0),
        ("WHILE 检查()<3\n$$g=5\nEND", 0),
        ("WHILE 检查()<3\nIF $$g==2\nBREAK\nENDIF\nEND", 0),
        ("WHILE 检查()<3\n$z=0\nEND\n$$g=1", 1),
        (
            "FUNC 外层\nWHILE 检查()<3\n$z=0\nEND\nENDFUNC\nCALL 外层",
            0,
        ),
        ("FOR 1\nWHILE 检查()<3\n$z=0\nEND\nNEXT", 0),
        ("IF 0\nWHILE 检查()<3\n$z=0\nEND\nENDIF", 0),
    ] {
        check_guarded_injection(
            &format!("{before}\n{body}\nIF $$g==1\n_目标帧数=10\nA _目标帧数\nENDIF"),
            writes,
        );
    }
    // SPEC-05：入口前移依旧按原分支按键，首轮被短路也不能推断余下各轮一定跳过。
    let delayed = "$门=1\nWHILE $门 OR 检查()<3\n$门=0\nEND";
    check_guarded_injection(
        &format!("{before}\n{delayed}\nIF $$g==0\n_目标帧数=10\nA _目标帧数\nENDIF"),
        0,
    );
    check_guarded_injection(
        &format!("_目标帧数=10\n{before}\n{delayed}\nIF $$g==3\nA _目标帧数\nENDIF"),
        1,
    );
}

#[test]
fn spec05_while_calls_must_compare_the_return_of_the_actual_writer() {
    // SPEC-05：外层直接返回 9，内层增量只发生一次。按内层返回值外推会同时漏掉缺失与重复声明。
    let before = "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC\nFUNC 包装($n: INT): INT\nRETURN 9\nENDFUNC";
    let call = "WHILE 包装(检查())<3\n$z=0\nEND";
    let write = "_目标帧数=10\nA _目标帧数";
    check_guarded_injection(&format!("{before}\n{call}\nIF $$g==3\n{write}\nENDIF"), 0);
    check_guarded_injection(
        &format!("{before}\n{write}\n{call}\nIF $$g==1\n{write}\nENDIF"),
        2,
    );
    // SPEC-05：保留判断与按键位置，只有常量声明前移。入口副本仍在外层返回 9 时按一次 A。
    check_guarded_injection(
        &format!("_目标帧数=10\n{before}\n{call}\nIF $$g==1\nA _目标帧数\nENDIF"),
        1,
    );
}

#[test]
fn spec05_while_calls_check_types_before_an_immediate_break() {
    // SPEC-05：NOT 只作用于函数时布尔结果不能与整数比较。直接 BREAK 也不能跳过该错误。
    let before = "$$g=0\nFUNC 检查(): INT\n$$g+=1\nRETURN $$g\nENDFUNC";
    for (test, valid) in [
        ("NOT 检查()>=3", false),
        ("检查()<true", false),
        ("检查()>'0'", false),
        ("检查()>=1.0", true),
        ("检查()!=false", true),
        ("NOT (检查()>=3)", true),
    ] {
        let text = format!(
            "{before}\nWHILE {test}\nBREAK\nEND\nIF $$g==1\n_目标帧数=10\nA _目标帧数\nENDIF"
        );
        if valid {
            check_guarded_injection(&text, 1);
            continue;
        }
        let program = compile_text("条件.ecs", &text).unwrap();
        let accepted = program.integer_initializer("_目标帧数").is_some();
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut run = ScriptRuntime::new("类型", program, clock.clone(), &mut pad, &mut labels);
        assert!(
            drain(&mut run, &clock)
                .unwrap_err()
                .message
                .contains("整数")
        );
        assert!(
            !events
                .borrow()
                .iter()
                .any(|e| matches!(e, Event::Input(..)))
        );
        assert!(!accepted, "{text}");
    }
}

#[test]
fn spec05_action_types_preserve_the_source_scope_and_actual_hold() {
    // SPEC-05/30：导入与入口的单 $ 各自绑定，函数可先定义。WHILE 的赋值留在外层，
    // 而 FOR 计数器在 NEXT 和 BREAK 之后必须还原。既验证文件和行号，也实跑同一副本。
    for (main, library, file, line) in [
        ("$n=37\nA $n", "$n=true", "", 0),
        (
            "$n=true\nCALL 动作",
            "FUNC 动作\nA $n\nENDFUNC\n$n=37",
            "",
            0,
        ),
        (
            "$n=37\nCALL 动作",
            "FUNC 动作\nA $n\nENDFUNC\n$n=true",
            "lib/库.ecs",
            2,
        ),
        ("$n=true\nFOR $n=37 TO 37\nA $n\nNEXT", "", "", 0),
        (
            "$n=true\nFOR $n=1 TO 1\nBREAK\nNEXT\nA $n",
            "",
            "入口.ecs",
            6,
        ),
        ("WHILE 1\n$n=true\nBREAK\nEND\nA $n", "", "入口.ecs", 6),
        (
            "WHILE 1\nWHILE 1\n$n=true\nBREAK 2\nEND\nEND\nWAIT $n",
            "",
            "入口.ecs",
            8,
        ),
        (
            "FUNC 动作($n: BOOL)\nA $n\nENDFUNC\n$n=37\nCALL 动作(true)",
            "",
            "入口.ecs",
            3,
        ),
        (
            "FUNC 时长(): INT\nRETURN false\nENDFUNC\nA 时长()",
            "",
            "入口.ecs",
            3,
        ),
    ] {
        let program = compile_bundle(&import_bundle(main, library)).unwrap();
        let check = program.validate_automation_types(&[]);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut run = ScriptRuntime::new("作用域", program, clock.clone(), &mut pad, &mut labels);
        let executed = drain(&mut run, &clock);
        if line == 0 {
            executed.unwrap();
            check.unwrap();
            assert!(
                events
                    .borrow()
                    .contains(&Event::Input(37, button("A", false))),
                "{main}"
            );
        } else {
            assert!(executed.is_err(), "{main}");
            let error = check.expect_err(main);
            assert_eq!(
                (error.location.file.as_str(), error.location.line),
                (file, line)
            );
        }
    }
}

#[test]
fn spec05_action_arrays_distinguish_literal_types_from_concatenation() {
    // SPEC-05：字面量必须同型。Rust 的数组拼接和整表替换可改变取到的元素类型，
    // 编译期不能把先前的布尔元素误当成现在的按键时长。
    for (text, ok) in [
        ("$a=[true]\n$a=[37]\nA $a[0]", true),
        ("$a=[37]\n$a=[true]\nA $a[0]", false),
        ("$a=[true]\nIF 1\n$a=[37]\nENDIF\nA $a[0]", true),
        ("$a=[true]+[37]\nA $a[1]", true),
        ("A [37,true][0]", false),
        ("A LEN([37,false])", false),
        ("A LEN([true,'1'])", false),
    ] {
        let program = compile_text("数组.ecs", text).unwrap();
        let check = program.validate_automation_types(&[]);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut run = ScriptRuntime::new("数组", program, clock.clone(), &mut pad, &mut labels);
        assert_eq!(drain(&mut run, &clock).is_ok(), ok, "{text}");
        assert_eq!(
            events
                .borrow()
                .contains(&Event::Input(37, button("A", false))),
            ok,
            "{text}"
        );
        assert_eq!(check.is_ok(), ok, "{text}: {check:?}");
    }
}

#[test]
fn spec05_action_element_types_come_from_the_actual_array() {
    // SPEC-05/30：Rust 函数边界只检查是否为数组，不按签名转换元素。空切片可从头 APPEND，
    // 不能用原表或形参名字推定首元素，也不能仅因数组签名不同就拒绝只取长度的合法调用。
    let mut mismatches = Vec::new();
    for (body, hold) in [
        ("$i=0\nA [true,false][$i]", None),
        ("$i=0\nA [37,2][$i]", Some(37)),
        ("$i=0\nA '1'[$i]", None),
        ("FUNC 试\n$a=[true]\nA $a[0]\nENDFUNC\nCALL 试", None),
        ("FUNC 试\n$a=[37]\nA $a[0]\nENDFUNC\nCALL 试", Some(37)),
        ("A [[true]][0][0]", None),
        ("A [[37]][0][0]", Some(37)),
        ("A ([37]+[true])[1]", None),
        ("A APPEND([true][0:0],37)[0]", Some(37)),
        ("A APPEND([],true)[0]", None),
        (
            "CALL 计时([37])\nFUNC 计时($a: BOOL[])\nA $a[0]\nENDFUNC",
            Some(37),
        ),
        (
            "CALL 计时([true])\nFUNC 计时($a: INT[])\nA $a[0]\nENDFUNC",
            None,
        ),
        (
            "CALL 计时([true])\nFUNC 计时($a: INT[])\nA LEN($a)\nENDFUNC",
            Some(1),
        ),
        (
            "A 计时()[0]\nFUNC 计时(): BOOL[]\nRETURN [37]\nENDFUNC",
            Some(37),
        ),
        (
            "A 计时()[0]\nFUNC 计时(): INT[]\nRETURN [true]\nENDFUNC",
            None,
        ),
        ("$a=[37]\nIF 1\n$a=[true]\nENDIF\nA $a[0]", None),
        ("$a=[37]\nIF 0\n$a=[true]\nENDIF\nA $a[0]", Some(37)),
        (
            "$a=[true]\nFUNC 改\n$a=[37]\nENDFUNC\nCALL 改\nA $a[0]",
            Some(37),
        ),
    ] {
        let text = format!("_目标帧数=10\nB 100\n{body}");
        let mut program = compile_text("数组.ecs", &text).unwrap();
        assert!(program.integer_initializer("_目标帧数").is_some());
        let check = program.validate_automation_types(&["_目标帧数"]);
        program.replace_entry_integer("_目标帧数", 37);
        let (events, clock, mut pad, mut labels, _) = fixtures();
        let mut run = ScriptRuntime::new("数组", program, clock.clone(), &mut pad, &mut labels);
        assert_eq!(drain(&mut run, &clock).is_ok(), hold.is_some(), "{body}");
        assert!(
            events
                .borrow()
                .contains(&Event::Input(100, button("B", false)))
        );
        let release = events.borrow().iter().find_map(|e| match e {
            Event::Input(t, key) if *key == button("A", false) => Some(*t - 100),
            _ => None,
        });
        assert_eq!(release, hold, "{body}");
        if check.is_ok() != hold.is_some() {
            mismatches.push((body, check));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
}

// SPEC-05/30：每组都把实际的 B 放在错误之前。保留编辑器运行路径作为反例的独立依据，
// 冻结检查本身不调用解释器。合法对照必须真的按下 B 和 A，分别在 37 和 74 毫秒释放。
fn check_frozen_program(body: &str, failure: Option<(u32, &str)>) {
    let text = format!("_目标帧数=10\nB _目标帧数\n{body}");
    check_frozen_source(&text, failure);
}

// SPEC-05：用真实入口替换整条声明的右值。即使预检拒绝也在隔离解释器中核对原来的失败和按键。
fn check_frozen_source(body: &str, failure: Option<(u32, &str)>) {
    let mut program = compile_text("只读.ecs", body).unwrap();
    assert!(program.integer_initializer("_目标帧数").is_some(), "{body}");
    let checked = program.validate_automation_types(&["_目标帧数"]);
    program.replace_entry_integer("_目标帧数", 37);
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let mut run = ScriptRuntime::new("冻结", program, clock.clone(), &mut pad, &mut labels);
    let actual = drain(&mut run, &clock);
    let inputs: Vec<_> = events
        .borrow()
        .iter()
        .filter_map(|v| match v {
            Event::Input(t, k) => Some((*t, k.clone())),
            _ => None,
        })
        .collect();
    let mut expected = vec![(0, button("B", true)), (37, button("B", false))];
    if let Some((line, reason)) = failure {
        actual.expect_err(body);
        let issue = checked.expect_err(body);
        assert_eq!(issue.code, "SCRIPT_COMPILE");
        assert_eq!(
            (issue.location.file.as_str(), issue.location.line),
            ("只读.ecs", line),
            "{body}"
        );
        assert!(issue.message.contains(reason), "{body}: {issue}");
    } else {
        actual.unwrap();
        checked.unwrap_or_else(|err| panic!("{body}: {err}"));
        expected.extend([(37, button("A", true)), (74, button("A", false))]);
    }
    assert_eq!(inputs, expected, "{body}");
}

#[test]
fn spec05_readonly_counter_is_local_to_the_active_loop() {
    // SPEC-05：正文内包括多层分支均不能写当前计数器。内层同名计数器退出后恢复外层。
    for op in ["=", "+=", "-=", "*="] {
        for (prefix, suffix, line) in [
            ("", "", 4),
            ("IF 1\n", "\nENDIF", 5),
            ("FOR 1\n", "\nNEXT", 5),
        ] {
            let body = format!("FOR $页=1 TO 1\n{prefix}$页{op}1{suffix}\nNEXT");
            check_frozen_program(&body, Some((line, "$页")));
        }
    }
    for body in [
        "$页=0\nFOR $页=1 TO 1\nBREAK\nNEXT\n$页=_目标帧数\nA $页",
        "FOR $页=37 TO 37\nFOR $页=1 TO 1\nCONTINUE\nNEXT\nA $页\nNEXT",
        "FOR $页=1 TO 1\nCALL 计时(1)\nNEXT\nFUNC 计时($页: INT)\n$页=_目标帧数\nA $页\nENDFUNC",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_readonly_constants_are_distinct_from_the_injected_parameter() {
    // SPEC-05/09：普通常量重复定义也会在首键后失败。互斥分支和调用帧分别核对。
    for (body, line) in [
        ("_页=1\n_页=2", 4),
        ("_页='一'\n_页='二'", 4),
        ("_页=1\nIF 1\n_页=2\nENDIF", 5),
        ("IF 1\n_页=1\n_页=2\nENDIF", 5),
        ("FUNC 页数\n_页=1\n_页=2\nENDFUNC\nCALL 页数", 5),
    ] {
        check_frozen_program(body, Some((line, "_页")));
    }
    for body in [
        "IF 0\n_页=1\nELSE\n_页=_目标帧数\nENDIF\nA _页",
        "FUNC 计时\n_页=1\nENDFUNC\nCALL 计时\nCALL 计时\nA _目标帧数",
        "_页=_目标帧数\nIF 0\n_页=2\nENDIF\nA _页",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_typed_functions_cannot_fall_through_to_the_implicit_return() {
    // SPEC-05：函数签名不是返回值。检查未覆盖分支、嵌套和可跳过的循环，同时保留有兜底的函数。
    for missing in [
        "",
        "IF $页\nRETURN 1\nENDIF",
        "FOR 0\nRETURN 1\nNEXT",
        "IF $页\nRETURN 1\nELIF $页==0\nIF $页\nRETURN 2\nENDIF\nELSE\nRETURN 3\nENDIF",
    ] {
        let body = format!("FUNC 页数($页: INT): INT\n{missing}\nENDFUNC\nA 页数(0)");
        check_frozen_program(&body, Some((3, "页数")));
    }
    for complete in [
        "RETURN _目标帧数",
        "IF $页\nRETURN 1\nELSE\nRETURN _目标帧数\nENDIF",
        "IF $页\nRETURN 1\nELIF $页==0\nRETURN _目标帧数\nELSE\nRETURN 3\nENDIF",
        "FOR $页\nRETURN 1\nNEXT\nRETURN _目标帧数",
    ] {
        let body = format!("A 页数(0)\nFUNC 页数($页: INT): INT\n{complete}\nENDFUNC");
        check_frozen_program(&body, None);
    }
}

#[test]
fn spec05_guaranteed_branch_values_keep_their_runtime_type() {
    // SPEC-05/30：解释器在同一调用帧保存已选分支的变量。不能在 ENDIF 后把布尔时长当成未知整数。
    for (body, line) in [
        ("IF 1\n$时长=true\nENDIF\nA $时长", 6),
        ("$值=true\nIF 1\n$时长=$值\nENDIF\nA $时长", 7),
        ("IF 0\n$时长=37\nELSE\n$时长=true\nENDIF\nA $时长", 8),
        ("IF 0\n$时长=37\nELIF 1\n$时长=true\nENDIF\nA $时长", 8),
    ] {
        check_frozen_program(body, Some((line, "整数")));
    }
    for body in [
        "IF 1\n$时长=_目标帧数\nELSE\n$时长=true\nENDIF\nA $时长",
        "IF 0\n$时长=true\nELSE\n$时长=_目标帧数\nENDIF\nA $时长",
        "IF 0\n$时长=true\nENDIF\nA _目标帧数+$时长",
        "WHILE 0\n$时长=true\nEND\nA _目标帧数+$时长",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_known_index_expressions_select_the_actual_element_type() {
    // SPEC-05：下标计算、局部复制和切片仍取实际元素。副本重写、函数副作用和计数器不能用默认值代替。
    for index in ["1+0", "2*2-3", "-(-1)", "LEN([0])", "3%2", "1<<0"] {
        for (value, ok) in [("true", false), ("'错'", false), ("37", true)] {
            let body = format!("A ([37]+[{value}])[{index}]");
            check_frozen_program(&body, (!ok).then_some((3, "整数")));
        }
    }
    for (body, line) in [
        ("A [true][0:1][0+0]", 3),
        ("A [[true]][0+0][0]", 3),
        ("$i=0\n$j=1\nA [true][$i:$j][0]", 5),
        ("$i=1\n$table=[37]+[true]\nA $table[$i]", 5),
        ("_号=1\nA ([37]+['错'])[_号]", 4),
        ("A [37][WAIT(1)]", 3),
    ] {
        check_frozen_program(body, Some((line, "整数")));
    }
    check_frozen_program("A LEN($无)", Some((3, "LEN")));
    check_frozen_program("A $无[0]", Some((3, "索引")));
    for body in [
        "A [37][:][0]",
        "A [37][WAIT(0):][0]",
        "$i=0\n$j=1\nA [37][$i:$j][0]",
        "$i=1\n$table=[true]+[37]\nA $table[$i]",
        "_号=1\nA ([true]+[37])[_号]",
        "A ([true]+[37])[_目标帧数%2]",
        "$i=_目标帧数%2\nA ([true]+[37])[$i]",
        "$i=0\nFOR 1\n$i+=1\nNEXT\nA ([true]+[37])[$i]",
        "$i=0\nFOR $i=1 TO 1\nA ([true]+[37])[$i]\nNEXT",
        "$i=0\nIF 1\n$i=1\nENDIF\nA ([true]+[37])[$i]",
        "$i=0\nFUNC 改\n$i=1\nENDFUNC\nCALL 改\nA ([true]+[37])[$i]",
        "$a=[true]\nFOR 1\n$a=[37]\nNEXT\nA $a[0]",
        "$无+=37\nA $无",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_dynamic_indices_need_a_common_element_type() {
    // SPEC-05：注入前的默认下标不能决定异型切片。元素都是布尔值时，任何有效下标都不是时长。
    for list in ["([@]+[@])", "[@,@][0:2]", "APPEND([@],@)", "([@,@][:]+[@])"] {
        for (value, ok) in [("true", false), ("37", true)] {
            let text = format!("A {}[_目标帧数%2]", list.replace('@', value));
            check_frozen_program(&text, (!ok).then_some((3, "整数")));
        }
    }
    check_frozen_program("A ([true]+[37])[_目标帧数%2:][0]", None);
    // SPEC-05：首段动态切片可以为空。拼接后只能使用两侧共有类型，不能套用左表首元素。
    check_frozen_program("A ([true][_目标帧数%2:]+[37])[0]", None);
    check_frozen_program("A ([true][_目标帧数%2:]+[true])[0]", Some((3, "整数")));
    check_frozen_program(
        "$表=[true,false]\nFUNC 执行\nFOR $表[1]\nNEXT\nENDFUNC\nCALL 执行",
        Some((5, "整数")),
    );
    check_frozen_program("$i=0\n$i=1-$i\nA ([true]+[37])[$i:][0]", None);
    check_frozen_program("$i=0\n$i=1-$i\nA ([37]+[true])[$i]", Some((5, "整数")));
}

#[test]
fn spec05_array_element_types_survive_indirect_bounds_and_pure_returns() {
    // SPEC-05：越界本身仍是运行期错误，但不能因下标未知或越界而丢掉同型数组的静态错误。
    for (body, line) in [
        ("A [true][1+0]", 3),
        ("$i=1\nA [true][$i]", 4),
        ("A [true][-1]", 3),
        ("A [true][LEN([1])]", 3),
        ("A [true][0:1+1][0]", 3),
        ("A '字'[1+0]", 3),
        (
            "FUNC 计(): INT[]\nRETURN APPEND([true],true)\nENDFUNC\nA 计()[0]",
            6,
        ),
    ] {
        check_frozen_program(body, Some((line, "整数")));
    }
    check_frozen_program(
        "FUNC 计(): BOOL[]\nRETURN APPEND([37],37)\nENDFUNC\nA 计()[1]",
        None,
    );
    // SPEC-05：纯按键运行仍保留短路和首轮与末轮不同的下标来源。
    for body in [
        "IF 1 OR LEN($无)\nA _目标帧数\nENDIF",
        "IF 1 OR 指(1)\nA _目标帧数\nENDIF\nFUNC 指($p: PTR): INT\nRETURN 1\nENDFUNC",
        "$表=[true]\nFOR 2\n$首=$表\n$表=[37]\nNEXT\nA $首[0]",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_pointer_conversion_only_accepts_known_null_integers() {
    // SPEC-05/30：解释器对 PTR 只放行空指针整数，运行期值不能在预检时猜测。
    for value in ["1", "-1", "2+1", "0"] {
        let bad = value != "0";
        let call = format!("CALL 指({value})\nA _目标帧数\nFUNC 指($p: PTR)\nENDFUNC");
        check_frozen_program(&call, bad.then_some((3, "PTR")));
        let ret = format!("CALL 指\nA _目标帧数\nFUNC 指(): PTR\nRETURN {value}\nENDFUNC");
        check_frozen_program(&ret, bad.then_some((6, "PTR")));
    }
    check_frozen_program(
        "CALL 指(_目标帧数-37)\nA _目标帧数\nFUNC 指($p: PTR)\nENDFUNC",
        None,
    );
}

#[test]
fn spec05_function_calls_use_the_active_state_instead_of_the_last_root_value() {
    // SPEC-05/30：函数可能在根变量首次赋值前调用，或看到嵌套的计数器。不能代入主流程结束时的值。
    for body in [
        "$i=1\nFOR $i=0 TO 0\nCALL 取\nNEXT\nFUNC 取\nA ([37]+[true])[$i]\nENDFUNC",
        "CALL 取\n$i=1\nFUNC 取\nA ([37]+[true])[$i]\nENDFUNC",
        "CALL 取\n_页=1\nFUNC 取\n_页=_目标帧数\nA _页\nENDFUNC",
        "IF 1\n$时长=true\nELSE\n$时长=37\nA $时长\nENDIF\nA _目标帧数",
        "A 取()\nFUNC 取(): INT\nIF 1 AND 1\nRETURN _目标帧数\nENDIF\nENDFUNC",
        "A 取()\nFUNC 取(): INT\nIF 1==1\nRETURN _目标帧数\nENDIF\nENDFUNC",
        "A 取()\nFUNC 取(): INT\nFOR 1+0\nRETURN _目标帧数\nNEXT\nENDFUNC",
        "FUNC 未用(): INT\nENDFUNC\nA _目标帧数",
        "FOR 1\n$时长=_目标帧数\nNEXT\nA $时长",
        "FOR 0\n$时长=true\nNEXT\nA $时长+_目标帧数",
        "FOR 1\nBREAK\n$时长=true\nNEXT\nA $时长+_目标帧数",
    ] {
        check_frozen_program(body, None);
    }
    check_frozen_program(
        "_页=1\nCALL 取\nFUNC 取\n_页=_目标帧数\nA _页\nENDFUNC",
        Some((6, "_页")),
    );
    check_frozen_program("FOR 1\n$时长=true\nNEXT\nA $时长", Some((6, "整数")));
}

#[test]
fn spec05_known_lengths_follow_exact_replacements() {
    // SPEC-05：同型字符串改写会改变 LEN，当下标使用时不能读到第一次赋值的长度。
    check_frozen_program("$字='a'\n$字=''\nA ([37]+[true])[LEN($字)]", None);
    check_frozen_program(
        "$字=''\n$字='a'\nA ([37]+[true])[LEN($字)]",
        Some((5, "整数")),
    );
}

#[test]
fn spec05_static_loop_indices_do_not_reuse_the_first_iteration() {
    // SPEC-05：同一纯整数变换可能不再变化，也可能在两个下标间交替。独立按奇偶计算最终下标。
    for start in [0, 1] {
        for count in 1..=8 {
            for update in ["$i=1-$i", "$i=$i^1", "$i=1", "$i=$i"] {
                let index = match update {
                    "$i=1" => 1,
                    "$i=$i" => start,
                    _ => (start + count) % 2,
                };
                for (table, good) in [("([37]+[true])", 0), ("([true]+[37])", 1)] {
                    for select in ["[$i]", "[$i+0]", "[$i:2][0]"] {
                        let body =
                            format!("$i={start}\nFOR {count}\n{update}\nNEXT\nA {table}{select}");
                        check_frozen_program(&body, (index != good).then_some((7, "整数")));
                    }
                }
            }
        }
    }
    // 右值依赖注入，或循环提前退出时，按实际结果发 A，不能套用固定的交替规律。
    for body in [
        "$i=0\nFOR 2\n$i=_目标帧数%2\nNEXT\nA ([true]+[37])[$i]",
        "$i=0\nFOR 2\n$i=1-$i\nBREAK\nNEXT\nA ([true]+[37])[$i]",
        "$i=0\nFOR 3\n$i=($i+1)%3\nNEXT\nA ([37]+[true,true])[$i]",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_returned_local_arrays_keep_their_actual_elements() {
    // SPEC-05/30：归档在按键前拒绝布尔时长。Rust 接受数组签名与元素类型不同，
    // 因此既检查真实返回值，也必须保留声明 BOOL[] 但返回整数的可执行脚本。
    for signature in ["INT[]", "BOOL[]"] {
        for (value, bad) in [
            ("true", true),
            ("'37'", true),
            ("37.0", true),
            ("37", false),
        ] {
            for body in [
                "$t=[@]\nRETURN $t",
                "$t=[@]\n$u=$t\nRETURN $u",
                "$t=[@]\nRETURN $t[0:1]",
                "$t=[@]\nRETURN APPEND($t,@)",
                "$t=[@]\nRETURN $t+$t",
                "$t=[37]\n$t=[@]\nRETURN $t",
                "$t=[@]\nIF _目标帧数\nRETURN $t\nELSE\nRETURN [@]\nENDIF",
            ] {
                let f = format!(
                    "FUNC 表(): {signature}\n{}\nENDFUNC",
                    body.replace('@', value)
                );
                for text in [format!("{f}\nA 表()[0]"), format!("A 表()[0]\n{f}")] {
                    let line = text.lines().position(|s| s.starts_with("A ")).unwrap() as u32 + 3;
                    check_frozen_program(&text, bad.then_some((line, "整数")));
                }
            }
        }
    }
}

#[test]
fn spec05_returned_arrays_flow_through_callers_without_using_the_declaration() {
    // SPEC-05：传入实参、两层包装、前向引用与重复调用均不应丢掉已确定的元素类型。
    for (value, bad) in [("true", true), ("37", false)] {
        for body in [
            "A 取([@])[0]\nFUNC 取($表: INT[]): BOOL[]\nRETURN $表\nENDFUNC",
            "A 取()[0]\nFUNC 取(): INT[]\nRETURN 表()\nENDFUNC\nFUNC 表(): BOOL[]\n$t=[@]\nRETURN $t\nENDFUNC",
            "A 取()[0]\nFUNC 表(): BOOL[]\nRETURN [@]\nENDFUNC\nFUNC 取(): INT[]\n$t=表()\nRETURN $t\nENDFUNC",
            "A 取()[0]\nFUNC 取(): INT[]\nRETURN 包([@])\nENDFUNC\nFUNC 包($表: INT[]): BOOL[]\nRETURN $表\nENDFUNC",
            "A 取()[0]\n$备=取()\nFUNC 取(): BOOL[]\n$t=[@]\nRETURN $t\nENDFUNC",
        ] {
            check_frozen_program(&body.replace('@', value), bad.then_some((3, "整数")));
        }
    }
    // 多处调用不能拿另一次实参或未执行的返回分支判定本次时长。
    for body in [
        "$备=取([true])\nA 取([37])[0]\nFUNC 取($表: INT[]): BOOL[]\nRETURN $表\nENDFUNC",
        "A 取()[0]\nFUNC 取(): BOOL[]\nIF 0\nRETURN [true]\nENDIF\nRETURN [37]\nENDFUNC",
        "A 取()[0]\nFUNC 取(): BOOL[]\nIF _目标帧数==37\nRETURN [37]\nENDIF\nRETURN [true]\nENDFUNC",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_known_conditions_use_only_values_available_at_the_branch() {
    // SPEC-05/30：已执行的赋值和纯表达式可决定后续分支；会被注入、改写或遮蔽的值不能直接套用。
    for key in ["$k", "_k", "$$k"] {
        for test in ["@", "@==1", "@>0", "NOT (@==0)", "@ AND 1"] {
            let test = test.replace('@', key);
            for (yes, no) in [("true", "37"), ("37", "true")] {
                let text = format!("{key}=1\nIF {test}\n$n={yes}\nELSE\n$n={no}\nENDIF\nA $n");
                check_frozen_program(&text, (yes != "37").then_some((9, "整数")));
            }
        }
    }
    for (body, line, reason) in [
        ("_k=1\nIF _k\n$n=true\nENDIF\nA $n", 7, "整数"),
        ("$g=1\nIF $g\n_页=2\nENDIF\n_页=1\nA _页", 7, "_页"),
        ("$g=1\n$h=$g\nIF $h\n$n='37'\nENDIF\nA $n", 8, "整数"),
        ("$g=1\nWHILE $g\n$n=true\nBREAK\nEND\nA $n", 8, "整数"),
    ] {
        check_frozen_program(body, Some((line, reason)));
    }
    for body in [
        "$k=1\n$k=0\nIF $k\n$n=true\nELSE\n$n=37\nENDIF\nA $n",
        "$k=1\nCALL 清除\nIF $k\n$n=true\nELSE\n$n=37\nENDIF\nA $n\nFUNC 清除\n$k=0\nENDFUNC",
        "$k=1\nFOR $k=0 TO 0\nIF $k\n$n=true\nELSE\n$n=37\nENDIF\nA $n\nNEXT",
        "IF _目标帧数==10\n$n=true\nELSE\n$n=37\nENDIF\nA $n",
        "$k=1\nFOR 2\n$k=0\nNEXT\nIF $k\n$n=true\nELSE\n$n=37\nENDIF\nA $n",
    ] {
        check_frozen_program(body, None);
    }
}

#[test]
fn spec05_known_counter_range_and_constant_count_respect_shadowing() {
    // SPEC-05：表的两侧不同型，仅一次执行的计数器可以直接选中对应元素。离开后读外层原值。
    for (start, end, step) in [(0, 0, 1), (1, 1, 1), (0, 1, 2), (1, 0, -2)] {
        for (list, good) in [("([37]+[true])", 0), ("([true]+[37])", 1)] {
            let body = format!("FOR $i={start} TO {end} STEP {step}\nA {list}[$i]\nNEXT");
            check_frozen_program(&body, (start != good).then_some((4, "整数")));
        }
    }
    check_frozen_program(
        "$g=1\nFOR $g=0 TO 0\nNEXT\nIF $g\n$n=true\nENDIF\nA $n",
        Some((9, "整数")),
    );
    check_frozen_program("_次数=1\nFOR _次数\n$n=true\nNEXT\nA $n", Some((7, "整数")));
    check_frozen_program("$g=0\nWHILE $g\n$n=true\nBREAK\nEND\nA ($n+37)", None);
}

#[test]
fn spec05_repeated_calls_and_parameters_keep_the_individual_argument() {
    // SPEC-05/30：不能因同一函数被调用两次而丢掉各自的实参，也不能让不用的结果污染下一次调用。
    let echo = "FUNC 取($表: INT[]): BOOL[]\nRETURN $表\nENDFUNC";
    for first in ["37", "true"] {
        for second in ["37", "true"] {
            let body = format!("{echo}\n$备=取([{first}])\nA 取([{second}])[0]");
            check_frozen_program(&body, (second != "37").then_some((7, "整数")));
        }
    }
    for (body, line) in [
        (
            "FUNC 表(): BOOL[]\n$t=[true]\nRETURN $t\nENDFUNC\nFUNC 用($表: BOOL[])\nA $表[0]\nENDFUNC\nCALL 用(表())",
            8,
        ),
        (
            "FUNC 用($表: BOOL[])\nA $表[0]\nENDFUNC\nCALL 用([true])\nCALL 用([37])",
            4,
        ),
        (
            "FUNC 用($g: INT)\nIF $g\n$n=true\nENDIF\nA ($n+37)\nENDFUNC\nCALL 用(1)",
            7,
        ),
        (
            "$g=0\nFUNC 改\n$g=1\nENDFUNC\nCALL 改\nIF $g\n$n=true\nENDIF\nA ($n+37)",
            11,
        ),
    ] {
        check_frozen_program(
            body,
            Some((
                line,
                if body.contains("+37") {
                    "运算符"
                } else {
                    "整数"
                },
            )),
        );
    }
    for g in [0, 1] {
        let body = format!(
            "FUNC 取($g: INT): BOOL[]\nIF $g\nRETURN [true]\nELSE\nRETURN [37]\nENDIF\nENDFUNC\nA 取({g})[0]"
        );
        check_frozen_program(&body, (g == 1).then_some((10, "整数")));
    }
}

#[test]
fn spec05_all_paths_must_agree_before_a_dynamic_value_is_rejected() {
    // SPEC-05：入口会注入 37，不能拿磁盘默认 10 选择分支。所有出口均非整数时才可确定拒绝。
    for condition in ["_目标帧数%2", "_目标帧数==10"] {
        let same = format!("IF {condition}\n$n=true\nELSE\n$n=false\nENDIF\nA $n");
        check_frozen_program(&same, Some((8, "整数")));
    }
    check_frozen_program("IF _目标帧数%2\n$n=37\nELSE\n$n=true\nENDIF\nA $n", None);
    check_frozen_program("IF _目标帧数==10\n$n=true\nENDIF\nA ($n+37)", None);
    check_frozen_program(
        "$g=0\n$g+=1\nIF $g\n$n=true\nENDIF\nA $n",
        Some((8, "整数")),
    );
    check_frozen_program("$g=0\n$n=37\nIF $g\n$n=true\nENDIF\nA $n", None);
    check_frozen_program("$g=0\n_页=37\nIF $g\n_页=1\nENDIF\nA _页", None);
}

#[test]
fn spec05_while_exit_is_checked_after_the_first_true_test() {
    // SPEC-05：首次进循环后可以经普通回边退出，END 后仍要检查动作与只读写入。
    for step in ["$g=0", "$g-=1", "CALL 关"] {
        let prefix = format!("$g=1\nWHILE $g\n{step}\nEND");
        for (tail, bad) in [
            ("$n=37\nA $n", None),
            ("$n=true\nA $n", Some((8, "整数"))),
            ("_页=1\n_页=2", Some((8, "_页"))),
        ] {
            check_frozen_program(&format!("{prefix}\n{tail}\nFUNC 关\n$g=0\nENDFUNC"), bad);
        }
    }
}

#[test]
fn spec05_reused_call_sites_distinguish_later_arguments_and_loop_writes() {
    // SPEC-05：包装函数内同一行会接收不同参数，第二次可能走到隐式空返回。
    let callee = "FUNC 单($n: INT): INT\nIF $n\nRETURN 37\nENDIF\nENDFUNC\nFUNC 包($n: INT): INT\nRETURN 单($n)\nENDFUNC";
    for n in [0, 1] {
        let calls = format!("CALL 包(1)\nCALL 包({n})");
        for call in [
            calls.clone(),
            format!("FUNC 外层\n{calls}\nENDFUNC\nCALL 外层"),
        ] {
            check_frozen_program(
                &format!("{callee}\n{call}\nA 37"),
                (n == 0).then_some((3, "返回")),
            );
        }
    }
    // SPEC-05：循环中根变量第二次会改变，不能按首轮常量跳过实际会执行的短路右侧。
    for (op, initial) in [("AND", 0), ("OR", 1)] {
        for count in [1, 2] {
            let body = format!(
                "$g={initial}\nFOR {count}\nCALL 核\n$g=1-$g\nNEXT\nFUNC 核\n$n=$g {op} RAND(false)\nENDFUNC\nA 37"
            );
            check_frozen_program(&body, (count == 2).then_some((9, "整数")));
        }
    }
}

#[test]
fn spec05_injected_initializer_does_not_call_the_original_rhs() {
    // SPEC-05/31：被覆盖的旧表达式不会改写 $i，独立 CALL 才能生效。用相反的表顺序交叉验证。
    let start = "$i=0\nFUNC 改(): INT\n$i=1\nRETURN 10\nENDFUNC";
    for (declaration, real) in [("_目标帧数=改()", false), ("CALL 改\n_目标帧数=10", true)]
    {
        let prefix = format!("{start}\n{declaration}\nB _目标帧数");
        let line = if real { 9 } else { 8 };
        for (list, second) in [("([37]+[true])", false), ("([true]+[37])", true)] {
            check_frozen_source(
                &format!("{prefix}\nA {list}[$i]"),
                (real != second).then_some((line, "整数")),
            );
        }
        check_frozen_source(
            &format!("{prefix}\n$v=$i OR RAND(false)\nA 37"),
            (!real).then_some((line, "整数")),
        );
    }
}

#[test]
fn spec09_runtime_overrides_evaluate_the_original_rhs_before_assignment() {
    // SPEC-09：运行期覆盖改变槽位值但不会跳过求值。按下 B 的时长来自覆盖，A 的下标来自原调用。
    let text =
        "$i=0\nFUNC 改(): INT\n$i=1\nRETURN 10\nENDFUNC\n_槽=改()\nB _槽\nA ([true]+[37])[$i]";
    let program = compile_text("运行期.ecs", text).unwrap();
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let mut run = ScriptRuntime::new("运行期", program, clock.clone(), &mut pad, &mut labels)
        .with_parameter_overrides([("_槽".into(), ScriptValue::Int(31))]);
    drain(&mut run, &clock).unwrap();
    let inputs: Vec<_> = events
        .borrow()
        .iter()
        .filter_map(|e| match e {
            Event::Input(t, k) => Some((*t, k.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        inputs,
        [
            (0, button("B", true)),
            (31, button("B", false)),
            (31, button("A", true)),
            (68, button("A", false))
        ]
    );
}

#[test]
fn spec05_join_only_the_last_assignment_of_each_reachable_arm() {
    // SPEC-05/30：入口与函数体的两臂都可能先写临时表，时长只取最后的表。
    for (first, last) in [("true", "37"), ("37", "true")] {
        let arm = format!("$t=[{first}]\n$t=[{last}]");
        let choice = format!("IF _目标帧数%2\n{arm}\nELSE\n{arm}\nENDIF\nA $t[0]");
        for (body, line) in [
            (choice.clone(), 10),
            (format!("CALL 计\nFUNC 计\n{choice}\nENDFUNC"), 12),
        ] {
            check_frozen_program(&body, (last != "37").then_some((line, "整数")));
        }
    }
}

#[test]
fn spec05_nested_checks_do_not_unroll_recursive_or_branching_calls() {
    // SPEC-05/30：只编译不执行。递归和每层两次调用会产生无穷或指数条路径，检查按源码位置去重。
    let mut text =
        String::from("_目标帧数=10\nCALL 起点\nFUNC 起点\nCALL 起点\nCALL 层0\nENDFUNC\n");
    for n in 0..32 {
        text.push_str(&format!(
            "FUNC 层{n}\nCALL 层{0}\nCALL 层{0}\nENDFUNC\n",
            n + 1
        ));
    }
    text.push_str("FUNC 层32\nA _目标帧数\nENDFUNC");
    for value in ["_目标帧数", "false"] {
        let source = text.replace("A _目标帧数", &format!("A {value}"));
        let program = compile_text("调用.ecs", &source).unwrap();
        let result = program.validate_automation_types(&["_目标帧数"]);
        if value == "false" {
            let err = result.unwrap_err();
            assert_eq!(err.location.line, 136);
            assert!(err.message.contains("整数"));
        } else {
            result.unwrap();
        }
    }
}

#[test]
fn spec05_call_results_and_new_globals_reach_their_actual_reader() {
    // SPEC-05/30：函数首次写入的 $$ 立即全局可读，单 $ 若没有外层绑定仍留在函数内。
    for (rhs, use_at) in [
        ("true", "$$n"),
        ("[true]", "$$n[0]"),
        ("37", "$$n"),
        ("[37]", "$$n[0]"),
    ] {
        let body = format!("FUNC 改\n$$n={rhs}\nENDFUNC\nCALL 改\nA {use_at}");
        check_frozen_program(&body, rhs.contains("true").then_some((7, "整数")));
    }
    check_frozen_program("FUNC 改\n$n=true\nENDFUNC\nCALL 改\nA ($n+37)", None);
    check_frozen_program(
        "FUNC 改\n$$n=true\nENDFUNC\nIF 0\nCALL 改\nENDIF\nA ($$n+37)",
        None,
    );
    for n in [0, 1] {
        let f = format!(
            "FUNC 取($x: INT): INT\nRETURN $x\nENDFUNC\nIF 取({n})\n$n=true\nENDIF\nA ($n+37)"
        );
        check_frozen_program(&f, (n == 1).then_some((9, "运算符")));
        let f =
            format!("FUNC 改($x: INT)\nIF $x\n$$n=true\nENDIF\nENDFUNC\nCALL 改({n})\nA ($$n+37)");
        check_frozen_program(&f, (n == 1).then_some((9, "运算符")));
    }
    // SPEC-05：同一实参再次调用时，复用结果也必须保留返回的 1。
    check_frozen_program(
        "FUNC 取(): INT\nRETURN 1\nENDFUNC\nCALL 取\nIF 取()\n$n=true\nENDIF\nA $n",
        Some((10, "整数")),
    );
}

#[test]
fn spec05_counted_durations_cover_only_the_elements_actually_selected() {
    // SPEC-05：跨过拼接点才遇到错误时，不能仅看第一项，也不能拦截步长正好跳过坏元素的写法。
    for (start, end, step) in [
        (0, 2, 1),
        (2, 0, -1),
        (0, 2, 2),
        (2, 0, -2),
        (0, 1, 1),
        (2, 1, -1),
    ] {
        for nested in [false, true] {
            let table = "([37]+[true]+[37])";
            let body = if nested {
                format!(
                    "FOR $i={start} TO {end} STEP {step}\nCALL 用($i)\nNEXT\nFUNC 用($k: INT)\nA {table}[$k]\nENDFUNC"
                )
            } else {
                format!("FOR $i={start} TO {end} STEP {step}\nA {table}[$i]\nNEXT")
            };
            let text = format!("_目标帧数=10\nB _目标帧数\n{body}");
            let mut program = compile_text("遍历.ecs", &text).unwrap();
            let result = program.validate_automation_types(&["_目标帧数"]);
            program.replace_entry_integer("_目标帧数", 37);
            let (events, clock, mut pad, mut labels, _) = fixtures();
            let mut run = ScriptRuntime::new("遍历", program, clock.clone(), &mut pad, &mut labels);
            let actual = drain(&mut run, &clock);
            let mut expected = vec![
                (0, button("B", true)),
                (37, button("B", false)),
                (37, button("A", true)),
                (74, button("A", false)),
            ];
            if step == 1 || step == -1 {
                let issue = result.expect_err(&text);
                assert_eq!(issue.location.line, if nested { 7 } else { 4 });
                assert!(issue.message.contains("整数"));
                assert!(actual.expect_err(&text).message.contains("整数"));
            } else {
                result.unwrap();
                actual.unwrap();
                expected.extend([(74, button("A", true)), (111, button("A", false))]);
            }
            let inputs: Vec<_> = events
                .borrow()
                .iter()
                .filter_map(|e| match e {
                    Event::Input(t, k) => Some((*t, k.clone())),
                    _ => None,
                })
                .collect();
            assert_eq!(inputs, expected, "{text}");
        }
    }
    check_frozen_program("FOR $i=0 TO 1\nA ([37]+[true])[$i]\nBREAK\nNEXT", None);
    check_frozen_program(
        "FOR $i=0 TO 1\nIF $i==0\nA ([37]+[true])[$i]\nENDIF\nNEXT",
        None,
    );
}

#[test]
fn spec05_counter_stride_intersects_slices_and_shared_array_segments() {
    // SPEC-05：同一张表拼接到两个位置时，两次访问区间可以不同。按原始序列枚举独立期望。
    for (table, flags) in [
        ("$t+$t", vec![false, true, false, true]),
        ("($t+$t)[1:4]", vec![true, false, true]),
        ("[37]+$t+[37]", vec![false, false, true, false]),
    ] {
        for first in 0..flags.len() {
            for last in 0..flags.len() {
                for by in 1..=4 {
                    let sign = if last >= first { 1 } else { -1 };
                    let step = sign * by as i32;
                    let bad = (0..=first.abs_diff(last))
                        .step_by(by)
                        .any(|offset| flags[(first as i32 + sign * offset as i32) as usize]);
                    let text = format!(
                        "_目标帧数=10\n$t=[37]+[true]\nFOR $i={first} TO {last} STEP {step}\nA ({table})[$i]\nNEXT"
                    );
                    let check = compile_text("遍历.ecs", &text)
                        .unwrap()
                        .validate_automation_types(&["_目标帧数"]);
                    assert_eq!(check.is_err(), bad, "{text} {check:?}");
                    if let Err(issue) = check {
                        assert_eq!(issue.location.line, 4);
                        assert!(issue.message.contains("整数"));
                    }
                }
            }
        }
    }
    // SPEC-05：避免预检按十亿轮展开，计数边界用 i64 且不需要真正创建十亿项的表。
    let text = format!(
        "$t=[37]\n{}FOR $i=0 TO 1000000000\nA $t[$i]\nNEXT",
        "$t=$t+$t\n".repeat(30)
    );
    compile_text("大表.ecs", &text)
        .unwrap()
        .validate_automation_types(&[])
        .unwrap();
}

#[test]
fn spec05_transformed_counter_indices_match_real_holds_and_failures() {
    // SPEC-05：从一开始计数的页码、反向翻页和隔项读取都可映射到同一张表。
    // 按实际访问次序列出下标，逐个移动坏项。预检必须精确区分会触碰和会跳过的情况。
    for (bounds, expression, indices) in [
        ("1 TO 3", "$i-1", [0, 1, 2]),
        ("3 TO 1 STEP -1", "$i-_首", [2, 1, 0]),
        ("1 TO 3", "3-$i", [2, 1, 0]),
        ("-2 TO 0", "2+$i", [0, 1, 2]),
        ("-2 TO 0", "-$i", [2, 1, 0]),
        ("0 TO 2", "$i*2", [0, 2, 4]),
        ("0 TO 2", "$i+$i", [0, 2, 4]),
        ("0 TO 2", "$i-$i", [0, 0, 0]),
        ("0 TO 4 STEP 2", "$i/2", [0, 1, 2]),
        ("0 TO 2", "(2-$i)*2", [4, 2, 0]),
        ("0 TO 2", "$i%2", [0, 1, 0]),
        ("0 TO 2", "$i & 1", [0, 1, 0]),
        (
            "2147483645 TO 2147483647",
            "($i+3)-(-2147483647-1)",
            [0, 1, 2],
        ),
    ] {
        for bad in 0..5 {
            let table = (0..5)
                .map(|i| {
                    if bad == i {
                        "[true]"
                    } else {
                        "[_目标帧数]"
                    }
                })
                .collect::<Vec<_>>()
                .join("+");
            let text =
                format!("_目标帧数=10\n_首=1\nFOR $i={bounds}\nA ({table})[{expression}]\nNEXT");
            let mut program = compile_text("偏移.ecs", &text).unwrap();
            let checked = program.validate_automation_types(&["_目标帧数"]);
            program.replace_entry_integer("_目标帧数", 37);
            let (events, clock, mut pad, mut labels, _) = fixtures();
            let mut run = ScriptRuntime::new("偏移", program, clock.clone(), &mut pad, &mut labels);
            let actual = drain(&mut run, &clock);
            let count = indices.iter().take_while(|&&i| i != bad).count();
            let inputs: Vec<_> = events
                .borrow()
                .iter()
                .filter_map(|e| match e {
                    Event::Input(t, k) => Some((*t, k.clone())),
                    _ => None,
                })
                .collect();
            let expected: Vec<_> = (0..count as u64)
                .flat_map(|i| {
                    [
                        (37 * i, button("A", true)),
                        (37 * (i + 1), button("A", false)),
                    ]
                })
                .collect();
            assert_eq!(inputs, expected, "{text}");
            if count == indices.len() {
                actual.unwrap();
                checked.unwrap_or_else(|e| panic!("{text}: {e}"));
            } else {
                assert!(actual.expect_err(&text).message.contains("整数"));
                let issue = checked.expect_err(&text);
                assert_eq!(issue.location.line, 4);
                assert!(issue.message.contains("整数"));
            }
        }
    }
}

// SPEC-05：即使预检拒绝也在虚拟解释器核验。第二项非法时只有第一段 37 ms，合法时共 74 ms。
fn check_two_durations(text: &str, invalid_second: bool) {
    let mut program = compile_text("两次读取.ecs", text).unwrap();
    let checked = program.validate_automation_types(&["_目标帧数"]);
    program.replace_entry_integer("_目标帧数", 37);
    let (_, clock, mut pad, mut labels, _) = fixtures();
    let mut run = ScriptRuntime::new("两次读取", program, clock.clone(), &mut pad, &mut labels);
    let actual = drain(&mut run, &clock);
    assert_eq!(actual.is_err(), invalid_second, "{text}: {actual:?}");
    assert_eq!(
        clock.now_ms(),
        if invalid_second { 37 } else { 74 },
        "{text}"
    );
    assert_eq!(checked.is_err(), invalid_second, "{text}: {checked:?}");
}

#[test]
fn spec05_counter_proofs_follow_local_variables_and_call_arguments() {
    // SPEC-05/30：动作可以先取下标、先读时长、经函数传入或直接等待。检查每种写法
    // 的错误和合法对照，并且在预检拒绝时仍单独复跑解释器，防止把合法扩展一起拦掉。
    for body in [
        "$j=$i-1\nA 表[$j]",
        "$other=17\nA 表[$i-1]",
        "$n=表[$i-1]\nA $n",
        "WAIT 表[$i-1]",
        "LS LEFT, 表[$i-1]",
        "A 表[$i-1]+0",
        "CALL 读($i-1,37)",
        "CALL 读($i-1,$i)",
        "CALL 按(表[$i-1])",
        "IF 1\nA 表[$i-1]\nENDIF",
        "FOR 1\nA 表[$i-1]\nNEXT",
    ] {
        for last in ["true", "37"] {
            let text = format!(
                "_目标帧数=10\nFOR $i=1 TO 2\n{body}\nNEXT\n\
                 FUNC 读($n: INT,$x: INT)\nA 表[$n]\nENDFUNC\nFUNC 按($n: INT)\nA $n\nENDFUNC"
            )
            .replace("表", &format!("([37]+[{last}])"));
            check_two_durations(&text, last == "true");
        }
    }
}

#[test]
fn spec05_unused_or_skipped_table_entries_cannot_block_automation() {
    // SPEC-05：BREAK、重复改写、计数器遮蔽与现场值决定的下标，都不能按整段访问处理。
    for body in [
        "FOR $i=1 TO 2\nA 表[$i-1]\nBREAK\nNEXT",
        "FOR $i=1 TO 2\nIF $i==1\nA 表[$i-1]\nENDIF\nNEXT",
        "FOR $i=1 TO 2\n$j=$i-1\n$j=0\nA 表[$j]\nNEXT",
        "FOR $i=1 TO 2\nFOR $i=0 TO 0\nA 表[$i]\nNEXT\nNEXT",
        "FOR $i=1 TO 2\nIF 表[$i-1]==0\nA 37\nENDIF\nNEXT",
        "FOR $i=1 TO 2\nA LEN(表)\nNEXT",
        "FOR $i=1 TO 2\nA 表[$i-_目标帧数+37-1]\nBREAK\nNEXT",
        "FOR $i=1 TO 2\nA 表[$i-1]\n$表=[37,37]\nNEXT",
    ] {
        let text = if body.contains("$表=") {
            format!(
                "_目标帧数=10\n$表=[37]+[true]\n{}",
                body.replace("A 表", "A $表")
            )
        } else {
            format!("_目标帧数=10\n{}", body.replace("表", "([37]+[true])"))
        };
        let mut program = compile_text("跳过.ecs", &text).unwrap();
        let checked = program.validate_automation_types(&["_目标帧数"]);
        program.replace_entry_integer("_目标帧数", 37);
        let (_, clock, mut pad, mut labels, _) = fixtures();
        let mut run = ScriptRuntime::new("跳过", program, clock.clone(), &mut pad, &mut labels);
        drain(&mut run, &clock).unwrap_or_else(|e| panic!("{text}: {e}"));
        checked.unwrap_or_else(|e| panic!("{text}: {e}"));
    }
}

#[test]
fn spec05_early_exit_limits_the_proof_to_the_first_reached_index() {
    // SPEC-05：只访问第一项也可能失败。不能因 BREAK 放行该项，也不能误报未访问的项。
    for (bounds, index) in [("1 TO 2", "$i-1"), ("2 TO 1 STEP -1", "2-$i")] {
        for tail in ["BREAK", "BREAK 1"] {
            let first = format!("FOR $i={bounds}\nA ([true]+[37])[{index}]\n{tail}\nNEXT");
            check_frozen_program(&first, Some((4, "整数")));
            check_frozen_program(&first.replace("[true]+[37]", "[37]+[true]"), None);
        }
    }
}

#[test]
fn spec05_counter_expression_types_survive_return_and_further_arithmetic() {
    // SPEC-05：下标传过返回语句后仍指向同一项。明确的非整数项也不能经过正号或相加后充当时长。
    for action in [
        "A 表[页($i)]",
        "A 时长($i)",
        "A +表[$i-1]",
        "A 表[$i-1]+表[$i-1]-37",
    ] {
        for last in ["true", "37"] {
            let text = format!(
                "_目标帧数=10\nFOR $i=1 TO 2\n{action}\nNEXT\n\
                 FUNC 页($n: INT): INT\nRETURN $n-1\nENDFUNC\nFUNC 时长($n: INT): INT\nRETURN 表[$n-1]\nENDFUNC"
            ).replace("表", &format!("([37]+[{last}])"));
            check_two_durations(&text, last == "true");
        }
    }
}

#[test]
fn spec05_signed_span_distinguishes_wraparound_from_interior_indices() {
    // SPEC-05：乘积抵达 i32::MIN 时，端点之差的绝对值恰好仍是 2^31。
    // 实际下标为 2、3、0，中间的 1 从未访问。解释器在两端极值后也须正常退出。
    for (bounds, expr, durations) in [
        ("0 TO 2", "($i*1073741824)/1073741824+2", vec![13, 14, 12]),
        ("2147483646 TO 2147483647", "$i-2147483646", vec![12, 13]),
        (
            "-2147483647 TO (-2147483647-1) STEP -1",
            "-2147483647-$i",
            vec![12, 13],
        ),
    ] {
        let table = if bounds == "0 TO 2" {
            "[12]+[true]+[13,14]"
        } else {
            "[12,13]+[true]"
        };
        check_counter_holds(
            &format!("FOR $i={bounds}\nA ({table})[{expr}]\nNEXT"),
            0,
            &durations,
        );
    }
}

#[test]
fn spec05_selected_void_can_omit_a_slice_bound_but_cannot_index_an_array() {
    // SPEC-05：WAIT(1) 的结果在切片中表示省略边界。先等一毫秒，再按实际选中的时长执行。
    for (slice, durations) in [("[下标:][0]", [13, 12]), ("[:下标][0]", [12, 12])] {
        let text = format!(
            "FOR $i=0 TO 1\nA [12,13]{}\nNEXT",
            slice.replace("下标", "([1]+[WAIT(1)])[$i]")
        );
        check_counter_holds(&text, 1, &durations);
    }
    let text = "FOR $i=0 TO 1\nA [12,13][([WAIT(1)]+[1])[$i]]\nNEXT";
    check_frozen_program(text, Some((4, "整数")));
}

// SPEC-05：核对完整虚拟按键序列，断言每次等待、按下与释放均未被预检改变。
fn check_counter_holds(body: &str, wait: u64, durations: &[u64]) {
    let program = compile_text("区间.ecs", body).unwrap();
    let checked = program.validate_automation_types(&[]);
    let (events, clock, mut pad, mut labels, _) = fixtures();
    let mut run = ScriptRuntime::new("区间", program, clock.clone(), &mut pad, &mut labels);
    drain(&mut run, &clock).unwrap_or_else(|e| panic!("{body}: {e}"));
    let mut t = 0;
    let mut expected = Vec::new();
    for n in durations {
        t += wait;
        expected.push(Event::Input(t, button("A", true)));
        t += n;
        expected.push(Event::Input(t, button("A", false)));
    }
    expected.push(Event::Settled(true, true));
    assert_eq!(*events.borrow(), expected, "{body}");
    checked.unwrap_or_else(|e| panic!("{body}: {e}"));
}

#[test]
fn spec05_mixed_bounds_and_angles_check_all_reached_types() {
    // SPEC-05/30：极角允许小数，切片允许 VOID 表示省略。表尾的例外不能掩盖表中间的布尔值。
    for (template, special) in [
        ("LS 表[$i],1", "45.0"),
        ("A [12,13][表[$i]:][0]", "WAIT(1)"),
    ] {
        for mid in ["true", "1"] {
            for row in [
                format!("[0]+[{mid}]+[{special}]"),
                format!("[{special}]+[{mid}]+[0]"),
            ] {
                let text = format!(
                    "FOR $i=0 TO 2\n{}\nNEXT",
                    template.replace("表", &format!("({row})"))
                );
                let program = compile_text("混合.ecs", &text).unwrap();
                let checked = program.validate_automation_types(&[]);
                let (_, clock, mut pad, mut labels, _) = fixtures();
                let mut run =
                    ScriptRuntime::new("混合", program, clock.clone(), &mut pad, &mut labels);
                let actual = drain(&mut run, &clock);
                assert_eq!(actual.is_err(), mid == "true", "{text}: {actual:?}");
                assert_eq!(checked.is_err(), mid == "true", "{text}: {checked:?}");
            }
        }
    }
}

#[test]
fn spec05_nonuniform_indices_use_only_proven_points() {
    // SPEC-05：回绕、位运算和两项下标运算不一定等差。与真实的三次取值核对，不可填满间隙。
    for (index, visits) in [
        ("($i*1073741824)/1073741824+2", [2, 3, 0]),
        ("1<<$i", [1, 2, 4]),
        ("$i*$i", [0, 1, 4]),
        ("($i+1)-$i", [1, 1, 1]),
        ("$i&2", [0, 0, 2]),
        ("$i>>1", [0, 0, 1]),
    ] {
        for bad in 0..5 {
            let row = (0..5)
                .map(|i| if i == bad { "[true]" } else { "[37]" })
                .collect::<Vec<_>>()
                .join("+");
            let text = format!("FOR $i=0 TO 2\nA ({row})[{index}]\nNEXT");
            let program = compile_text("离散.ecs", &text).unwrap();
            let checked = program.validate_automation_types(&[]);
            let (_, clock, mut pad, mut labels, _) = fixtures();
            let mut run = ScriptRuntime::new("离散", program, clock.clone(), &mut pad, &mut labels);
            let actual = drain(&mut run, &clock);
            assert_eq!(actual.is_err(), visits.contains(&bad), "{text}: {actual:?}");
            assert_eq!(
                clock.now_ms(),
                37 * visits.iter().take_while(|&&i| i != bad).count() as u64,
                "{text}"
            );
            assert_eq!(
                checked.is_err(),
                visits.contains(&bad),
                "{text}: {checked:?}"
            );
        }
    }
}

#[test]
fn spec05_counter_guards_and_early_jumps_preserve_the_visited_indices() {
    // SPEC-05：固定条件的作用要按源码先后顺序判断。先按再退出仍会用本轮下标，
    // 先退出再按则必须跳过，不能因循环中有跳转就一律放行或拒绝。
    for (body, indices) in [
        ("IF $i<=1\n按键\nENDIF", vec![0, 1]),
        ("IF $i==1\n按键\nENDIF", vec![1]),
        ("IF $i!=0\n按键\nENDIF", vec![1]),
        ("IF $i==0\n按键\nENDIF", vec![0]),
        ("IF 0\nBREAK\nENDIF\n按键", vec![0, 1]),
        ("按键\nIF $i==1\nBREAK\nENDIF", vec![0, 1]),
        ("按键\nIF $i==0\nBREAK\nENDIF", vec![0]),
        ("IF $i==1\nBREAK\nENDIF\n按键", vec![0]),
        ("IF $i==1\nCONTINUE\nENDIF\n按键", vec![0]),
        ("CALL 取($i,0)", vec![0, 1]),
    ] {
        for bad in 0..3 {
            let row = (0..3)
                .map(|i| if i == bad { "[true]" } else { "[37]" })
                .collect::<Vec<_>>()
                .join("+");
            let body = body.replace("按键", &format!("A ({row})[$i]"));
            let text = format!(
                "FOR $i=0 TO 1\n{body}\nNEXT\nFUNC 取($x: INT, $y: INT)\nIF 1\nA ({row})[$x]\nENDIF\nENDFUNC"
            );
            let program = compile_text("分支.ecs", &text).unwrap();
            let checked = program.validate_automation_types(&[]);
            let (_, clock, mut pad, mut labels, _) = fixtures();
            let mut run = ScriptRuntime::new("分支", program, clock.clone(), &mut pad, &mut labels);
            let actual = drain(&mut run, &clock);
            assert_eq!(
                actual.is_err(),
                indices.contains(&bad),
                "{text}: {actual:?}"
            );
            assert_eq!(
                clock.now_ms(),
                37 * indices.iter().take_while(|&&i| i != bad).count() as u64,
                "{text}"
            );
            assert_eq!(
                checked.is_err(),
                indices.contains(&bad),
                "{text}: {checked:?}"
            );
        }
    }
}

#[test]
fn spec05_interior_counter_guards_do_not_reduce_to_endpoints() {
    // SPEC-05：坏项可位于任意一次翻页。用实际页码序列生成期望，不以预检选中的点为参考。
    for (bounds, pages) in [
        ("0 TO 6", (0..=6).collect::<Vec<_>>()),
        ("6 TO 0 STEP -1", (0..=6).rev().collect()),
        ("1 TO 6 STEP 2", vec![1, 3, 5]),
    ] {
        for split in 0..=6 {
            for (pattern, visited) in [
                (
                    "IF $i==界\n按\nENDIF",
                    pages
                        .iter()
                        .copied()
                        .filter(|&i| i == split)
                        .collect::<Vec<_>>(),
                ),
                (
                    "IF $i==界\nCONTINUE\nENDIF\n按",
                    pages.iter().copied().filter(|&i| i != split).collect(),
                ),
                (
                    "IF $i>=界\nBREAK\nENDIF\n按",
                    pages.iter().copied().take_while(|&i| i < split).collect(),
                ),
                (
                    "IF $i<界\nWAIT 0\nELSE\n按\nENDIF",
                    pages.iter().copied().filter(|&i| i >= split).collect(),
                ),
            ] {
                for bad in 0..=6 {
                    let row = (0..7)
                        .map(|i| if i == bad { "[true]" } else { "[37]" })
                        .collect::<Vec<_>>()
                        .join("+");
                    let body = pattern
                        .replace('界', &split.to_string())
                        .replace('按', &format!("A ({row})[$i]"));
                    let text = format!("FOR $i={bounds}\n{body}\nNEXT");
                    let program = compile_text("分段.ecs", &text).unwrap();
                    let checked = program.validate_automation_types(&[]);
                    assert_eq!(
                        checked.is_err(),
                        visited.contains(&bad),
                        "{text}: {checked:?}"
                    );
                }
            }
        }
    }
    // 只验证比较分界，不得执行这条极长循环。
    let text =
        "FOR $i=0 TO 2000000000\nIF $i==1000000001\nA ([37]+[true])[$i-1000000000]\nENDIF\nNEXT";
    let e = compile_text("长循环.ecs", text)
        .unwrap()
        .validate_automation_types(&[])
        .unwrap_err();
    assert!(e.message.contains("整数"));
    assert_eq!(e.location.line, 3);
}

#[test]
fn spec05_selected_values_cannot_change_the_type_of_a_local_between_iterations() {
    // SPEC-05/30：临时变量属于同一调用帧，第二轮赋值已经报错，不能等到某个按键使用时才拦截。
    // 反过来，取值经比较变为布尔值、步长跳过异型项时，不能按原表类型判定赋值失败。
    for (expression, step, bad) in [
        ("([37]+[true])[$i]", 1, true),
        ("([true]+[false])[$i]", 1, false),
        ("([37]+[1.5])[$i]", 1, true),
        ("([true]+['文字'])[$i]", 1, true),
        ("([37]+[true])[$i]==0", 1, false),
        ("([37]+[1.5])[$i]+1.0", 1, false),
        ("([37]+[true]+[38])[$i]", 2, false),
    ] {
        let body = format!("FOR $i=0 TO {step} STEP {step}\n$时长={expression}\nNEXT\nA 37");
        check_frozen_program(&body, bad.then_some((4, "类型")));
    }
}

#[test]
fn spec05_read_only_helpers_may_use_the_injected_duration_or_an_outer_table() {
    // SPEC-05：读取注入量或外层表不会改写表。只有无外部读写的标量函数可以按同参复用，
    // 但传给只读函数的下标仍应按本次调用判断，不能因为要重新读取外层变量而丢失。
    for table in ["([_目标帧数]+[末项])", "$表"] {
        for forwarding in [false, true] {
            for last in ["true", "_目标帧数"] {
                let call = if forwarding { "转发" } else { "取" };
                let text = format!(
                    "_目标帧数=10\n$表=[_目标帧数]+[末项]\nFOR $i=1 TO 2\nCALL {call}($i)\nNEXT\n\
                     FUNC 转发($k: INT)\nCALL 取($k)\nENDFUNC\nFUNC 取($k: INT)\nA {table}[$k-1]\nENDFUNC"
                ).replace("末项", last);
                check_two_durations(&text, last == "true");
            }
        }
    }
}

#[test]
fn spec05_call_writes_clear_old_counter_copies() {
    // SPEC-05：函数在按键前改写外层下标，预检不能拿改写前的页码误拒真实可运行的脚本。
    for body in ["CALL 改", "CALL 包"] {
        let text = format!(
            "FOR $i=0 TO 1\n$$页=$i\n{body}\nA ([true]+[37])[$$页]\nNEXT\nFUNC 改\n$$页=1\nENDFUNC\nFUNC 包\nCALL 改\nENDFUNC"
        );
        check_counter_holds(&text, 0, &[37, 37]);
    }
}

#[test]
fn spec05_execution_copy_preserves_source_and_imports() {
    // SPEC-05/09：整条替换必须跳过会按 B 的右值和数字后的运算。库内单 $、同名前缀、
    // $$ 与复合赋值仍由解释器按原文处理。两次默认执行夹住所有注入组合，检查副本隔离。
    let text = "FUNC 初始帧: INT\nB 1\nRETURN 10\nENDFUNC\n_目标帧数 = 初始帧()\nA _目标帧数\n\
        $精灵切换开关=0+2\n$地下过帧=-1+5\nPRINT $精灵切换开关 & $地下过帧\n\
        FUNC 补帧\nIF 1\n$精灵切换开关=+ 0\n$地下过帧=+ 001\nENDIF\n\
        $地下过帧+=1\nPRINT $精灵切换开关 & $地下过帧\nENDFUNC\nCALL 补帧\n\
        $$精灵切换开关=3\n$地下过帧后=4\nPRINT $$精灵切换开关 & $地下过帧后\nCALL 库内";
    let library =
        "FUNC 库内\n$精灵切换开关=0\n$地下过帧=1\nPRINT $精灵切换开关 & $地下过帧\nENDFUNC";
    let bundle = import_bundle(text, library);
    let frozen = compile_bundle(&bundle).unwrap();
    for (frames, switch, passed) in [
        (None, false, false),
        (Some(17), false, false),
        (Some(37), true, false),
        (Some(17), true, true),
        (Some(37), false, true),
        (None, false, false),
    ] {
        let mut program = frozen.clone();
        if let Some(value) = frames {
            program.replace_entry_integer("_目标帧数", value);
        }
        if switch {
            program.replace_entry_integer("$精灵切换开关", 1);
            program.replace_entry_integer("$$精灵切换开关", 1);
        }
        if passed {
            program.replace_entry_integer("$地下过帧", 0);
        }
        let (events, clock, mut pad, mut labels, mut output) = fixtures();
        let mut runtime = ScriptRuntime::new("副本", program, clock.clone(), &mut pad, &mut labels)
            .with_output(&mut output);
        drain(&mut runtime, &clock).unwrap();
        let mut expected = Vec::new();
        if frames.is_none() {
            expected.push(Event::Input(0, button("B", true)));
            expected.push(Event::Input(1, button("B", false)));
        }
        let start = u64::from(frames.is_none());
        expected.extend([
            Event::Input(start, button("A", true)),
            Event::Input(start + frames.unwrap_or(10) as u64, button("A", false)),
            Event::Print(format!(
                "{}{}",
                if switch { 1 } else { 2 },
                if passed { 0 } else { 4 }
            )),
            Event::Print(format!(
                "{}{}",
                i32::from(switch),
                if passed { 1 } else { 2 }
            )),
            Event::Print("34".into()),
            Event::Print("01".into()),
            Event::Settled(true, true),
        ]);
        assert_eq!(*events.borrow(), expected, "{frames:?} {switch} {passed}");
        assert_eq!(bundle.main.text(), format!("IMPORT '库.ecs'\n{text}"));
        assert_eq!(bundle.libraries[0].1.text(), library);
    }
}

#[test]
fn spec05_decimal_inputs_match_the_literal_contract() {
    // SPEC-05/09：符号后的空白由 ECS 词法处理。十进制边界按有符号值判断，
    // 尤其不能把 2147483648 或 4294967295 当成回绕后的负数。
    for name in [
        "$精灵切换开关",
        "_瞬移精灵槽位",
        "_目标帧数",
        "$地下过帧",
        "_闪帧",
    ] {
        for (rhs, expected) in [
            ("+ 001", Some(1)),
            ("0", Some(0)),
            ("-0", Some(0)),
            ("+1", Some(1)),
            ("-10", Some(-10)),
            ("- 0002147483648", Some(i32::MIN)),
            ("+\t2147483647", Some(i32::MAX)),
            ("2147483648", None),
            ("+ 2147483648", None),
            ("-2147483649", None),
            ("4294967295", None),
            ("--1", None),
            ("+ +1", None),
            ("-+1", None),
            ("0x10", None),
            ("1.0", None),
            ("true", None),
            ("\"100\"", None),
            ("(10)", None),
            ("1+2", None),
            ("$变量", None),
            ("RAND(10)", None),
            ("[10]", None),
            ("[10][0]", None),
        ] {
            let text = format!("{name} = {rhs} # 尾注");
            let program = compile_text("声明.ecs", &text).unwrap();
            let write = program.assignments(name).next().unwrap();
            assert_eq!(write.rhs, rhs);
            assert_eq!(write.fixed_integer(), expected, "{text}");
        }
    }
}

#[test]
fn spec05_declaration_is_structural_and_independent_of_guards() {
    // SPEC-05：编译得到的语法层级与条件真值、短路调用、循环次数和提前跳出无关。
    let declaration = "_目标帧数=10";
    for guard in ["1", "0", "检查()", "1 OR 检查()", "0 AND 检查()"] {
        for (prefix, suffix) in [
            (format!("IF {guard}"), "ENDIF"),
            (format!("IF 0\nELIF {guard}"), "ENDIF"),
            (format!("IF {guard}\nELSE"), "ENDIF"),
            (format!("WHILE {guard}"), "BREAK\nEND"),
            (format!("FOR {guard}"), "BREAK\nNEXT"),
            (format!("FUNC 写入\nIF {guard}"), "ENDIF\nENDFUNC"),
            (
                format!("FOR $i=1 TO 4\n$g=$i\nIF $g=={guard}"),
                "ENDIF\nNEXT",
            ),
        ] {
            for top_level in [true, false] {
                let body = if top_level {
                    format!("  {declaration}\n{prefix}\nWAIT 1\n{suffix}")
                } else {
                    format!("{prefix}\n{declaration}\n{suffix}")
                };
                let text = format!("FUNC 检查: INT\nRETURN 1\nENDFUNC\n$g=0\n{body}");
                let program = compile_text("位置.ecs", &text).unwrap();
                let mut writes = program.assignments("_目标帧数");
                let write = writes.next().unwrap();
                assert!(write.in_entry);
                assert_eq!(write.top_level, top_level, "{text}");
                assert_eq!(write.fixed_integer(), Some(10));
                assert!(writes.next().is_none(), "{text}");
            }
        }
    }
}

#[test]
fn spec05_declarations_ignore_comments_strings_and_similar_names() {
    // SPEC-05/09：入口与库可以有同名单 $，按定义文件区分。形参和计数器不产生赋值。
    let library = "$精灵切换开关=9\nFUNC 库内\n$精灵切换开关=8\nENDFUNC";
    for newline in ["\n", "\r\n"] {
        for indent in ["", "  ", "\t"] {
            let main = [
                "# $精灵切换开关=7",
                "",
                "$说明 = '文本 # $精灵切换开关=6'",
                "$$精灵切换开关=5",
                "$精灵切换开关后=4",
                "FUNC 比较($精灵切换开关: INT)",
                "IF $精灵切换开关 == 3",
                "PRINT $精灵切换开关",
                "ENDIF",
                "ENDFUNC",
                "FOR $精灵切换开关=1 TO 2",
                "NEXT",
                "$精灵切换开关 = + 001 # 初值",
                "$精灵切换开关 += 1",
            ]
            .join(&format!("\n{indent}"));
            let mut bundle = import_bundle(&main, library);
            let source = bundle.main.text().replace('\n', newline);
            bundle.main = TextDocument::new(format!("\u{feff}{source}"));
            let program = compile_bundle(&bundle).unwrap();
            let writes: Vec<_> = program
                .assignments("$精灵切换开关")
                .map(|write| {
                    assert_eq!(write.name, "$精灵切换开关");
                    (
                        write.location.file.as_str(),
                        write.location.line,
                        write.in_entry,
                        write.top_level,
                        write.operator,
                        write.rhs,
                        write.fixed_integer(),
                    )
                })
                .collect();
            assert_eq!(
                writes,
                [
                    ("lib/库.ecs", 1, false, true, "=", "9", Some(9)),
                    ("lib/库.ecs", 3, false, false, "=", "8", Some(8)),
                    ("入口.ecs", 14, true, true, "=", "+ 001", Some(1)),
                    ("入口.ecs", 15, true, true, "+=", "1", None),
                ]
            );
            assert_eq!(program.assignments("$精灵").count(), 0);
        }
    }
}
