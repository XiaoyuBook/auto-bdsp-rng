use super::*;
use crate::hunt::timing::due_sec;

#[test]
fn one_frozen_advance_script_gets_current_frames_and_selects_the_recovery_route() {
    use AdvanceRecovery::{Recapture, Relocate};
    use bdsp_actions::controller_port::SwitchButton;
    let harness = Harness::new();
    let sleeper = |duration, _: &arbiter::CancelToken| {
        harness.now.advance_by(duration);
    };
    let ctx = harness.context(&sleeper);
    let frozen = FrozenScript::compile(&ScriptBundle::standalone("advance.ecs", "_目标帧数 = 1000\nIF _目标帧数 == 3000\n A DOWN\n A UP\nELIF _目标帧数 == 900000\n B DOWN\n B UP\nELIF _目标帧数 == 900001\n X DOWN\n X UP\nELIF _目标帧数 == 1000\n Y DOWN\n Y UP\nENDIF")).unwrap();
    let limit = HuntCorrection::default().max_adv;
    assert_eq!(limit, 900_000);
    for (frames, threshold, next, button) in [
        (3000, limit, Relocate { hint: 3000 }, SwitchButton::A),
        (900_000, limit, Relocate { hint: 900_000 }, SwitchButton::B),
        (900_001, limit, Recapture, SwitchButton::X),
        (3000, 2999, Recapture, SwitchButton::A),
    ] {
        let before = harness.transport.reports().len();
        assert_eq!(
            advance_and_plan(&frozen, &ctx, 0, frames, threshold, false, false).unwrap(),
            next
        );
        assert_eq!(
            harness.transport.reports()[before..]
                .iter()
                .filter(|r| !r.buttons.is_empty())
                .map(|r| r.buttons.as_slice())
                .collect::<Vec<_>>(),
            [&[button][..]]
        );
    }
    let before = harness.transport.reports().len();
    frozen.run(&ctx, None).unwrap();
    assert!(
        harness.transport.reports()[before..]
            .iter()
            .any(|r| r.buttons == [SwitchButton::Y])
    );
}

#[test]
fn spec02_and_05_split_at_reserve_and_keep_advancing_until_wait() {
    use AdvancePlan::*;
    for reserve in [0, 1, 500, 100_000] {
        for remaining in [0, u64::from(reserve), u64::from(reserve) + 1, 150_000] {
            let actual = advance_plan(remaining, reserve, 300, false, false, true, 90_000);
            let expected = if reserve == 0 {
                if remaining <= 300 {
                    Wait
                } else {
                    Advance(remaining)
                }
            } else if remaining <= u64::from(reserve) {
                Transition
            } else {
                Advance(remaining - u64::from(reserve))
            };
            assert_eq!(actual, expected);
        }
    }
    for (residual, expected) in [
        (650, Advance(650)),
        (510, Advance(510)),
        (301, Advance(301)),
        (300, Wait),
        (1001, Restart),
    ] {
        assert_eq!(
            advance_plan(residual, 400, 300, false, true, true, 1000),
            expected
        );
    }
    // SPEC-04: 逃跑完成复位后重新走预留，允许同一 Seed 再次过场。
    assert_eq!(
        advance_plan(300, 400, 300, false, false, true, 1000),
        Transition
    );
}

#[test]
fn spec05_post_transition_switch_never_recaptures_with_the_original_template() {
    // SPEC-03/05/09：等得起但必须换队首时仍要过帧，已出洞就不能超过重测阈值再拿起点模板测种。
    for remaining in [299, 300, 301, 499, 500, 501] {
        for switch in [false, true] {
            let expected = if !switch && remaining <= 500 {
                AdvancePlan::Wait
            } else if remaining <= 300 {
                AdvancePlan::Advance(remaining)
            } else {
                AdvancePlan::Restart
            };
            assert_eq!(
                advance_plan(remaining, 800, 500, switch, true, true, 300),
                expected
            );
        }
    }
}

#[test]
fn spec03_transition_uses_full_first_search_then_the_template_mode() {
    let mut template = fixture_run(1, 1, LoopMode::Once).prepared.seed;
    template.timeline = TimelineConfig {
        pokemon_npc: 1,
        white_delay_sec: 2.0,
        advance_delay: 7,
        ..TimelineConfig::default()
    };
    for noisy in [false, true] {
        template.one_pk_npc = noisy;
        for limit in [500_000, 1_000_001] {
            let first = CorrectionKind::FirstTransition.settings(&template, 412_345, limit);
            // SPEC-03: 首校的全量窗口不会改变保存配置决定的采样数和时钟。
            let (mode, clock) = if noisy {
                (
                    ReidentifyMode::OnePokemonNpc,
                    AdvanceMode::TimelineWithDelay(template.timeline),
                )
            } else {
                (
                    ReidentifyMode::Regular { npc: template.npc },
                    AdvanceMode::Tracking { npc: template.npc },
                )
            };
            assert_eq!(first, (mode, None, 1_000_000, clock));
            let later = CorrectionKind::AfterTransition.settings(&template, 412_345, limit);
            assert_eq!(later.1, Some(412_345));
            if noisy {
                assert_eq!(later.0, ReidentifyMode::OnePokemonNpc);
                assert_eq!(later.2, limit.max(1_000_000));
                assert_eq!(later.3, first.3);
            } else {
                assert_eq!(later.0, ReidentifyMode::Regular { npc: template.npc });
                assert_eq!(later.2, limit);
                assert_eq!(later.3, AdvanceMode::Tracking { npc: template.npc });
            }
        }
    }
}

#[test]
fn spec05_expressions_block_automatic_advance_but_keep_ordinary_rhs_effects() {
    // SPEC-05/09：自动过帧在首键前拦截调用及可变下标。普通参数覆盖仍先执行初值，
    // 函数内 B 持续 1 ms，随后才按覆盖的时长发送 A。
    for (initial, calls_function) in [
        (
            "FUNC 初始帧: INT\nB 1\nRETURN 10\nENDFUNC\n_目标帧数 = 初始帧()",
            true,
        ),
        ("_目标帧数 = [5][$精灵切换开关]", false),
    ] {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let text = format!("$精灵切换开关 = 0\n{initial}\nA _目标帧数");
        let bundle = ScriptBundle::standalone("副本.ecs", &text);
        let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
        for switch in [false, true] {
            let issue = script.missing_advance_input(false, switch).unwrap();
            assert!(issue.contains("_目标帧数") && issue.contains("固定十进制整数"));
        }
        assert!(h.transport.reports().is_empty());
        for frames in [17, 37] {
            let fence = h.transport.reports().len();
            let start = h.now.now_ms();
            script
                .run_with_parameters(
                    &ctx,
                    [("_目标帧数".into(), ecs_runtime::ScriptValue::Int(frames))],
                )
                .unwrap();
            let presses: Vec<_> = h.transport.reports()[fence..]
                .iter()
                .flat_map(|report| report.buttons.iter().copied())
                .collect();
            if calls_function {
                assert_eq!(presses, [SwitchButton::B, SwitchButton::A], "{initial}");
            } else {
                assert_eq!(presses, [SwitchButton::A], "{initial}");
            }
            assert_eq!(
                h.now.now_ms() - start,
                frames as u64 + u64::from(calls_function)
            );
        }
    }
}

#[test]
fn spec05_loop_declaration_drives_one_real_advance_press() {
    // SPEC-05：把唯一数字声明前移，保留循环与按键的相对位置。注入后只能按一次 A 37 ms。
    for text in [
        "FOR 2\n_目标帧数=10\nA _目标帧数\nBREAK\nNEXT",
        "WHILE 1\n_目标帧数=10\nBREAK\nEND\nA _目标帧数",
        "FOR $i=1 TO 2\nIF $i==2\n_目标帧数=10\nA _目标帧数\nENDIF\nNEXT",
        // SPEC-05：另一轮只写统计变量，不能消耗执行副本中的唯一推进量声明。
        "FOR $i=1 TO 2\nIF $i==2\n_目标帧数=10\nA _目标帧数\nELSE\n$计数=0\nENDIF\nNEXT",
        "$x=0\n$y=1\nFOR 2\n$x=$y\nNEXT\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$x=0\nFOR $i=1 TO 2\nIF $i==1\nCONTINUE\nENDIF\n$x=1\nNEXT\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
        "$x=0\nFOR $i=1 TO 2\nIF $i==2\nBREAK\nENDIF\n$x=1\nNEXT\nIF $x\n_目标帧数=10\nA _目标帧数\nENDIF",
    ] {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let compile = |source: &str| {
            let bundle = ScriptBundle::standalone("循环.ecs", source);
            FrozenScript::compile_for_slot(&bundle, "advance").unwrap()
        };
        let original = compile(text);
        let issue = original.missing_advance_input(false, false).unwrap();
        assert!(issue.contains("主流程最外层"));
        assert!(h.transport.reports().is_empty());
        let body = text.replace("_目标帧数=10\n", "");
        let script = compile(&format!("_目标帧数=10\n{body}"));
        assert_eq!(script.missing_advance_input(false, false), None, "{text}");
        let start = h.now.now_ms();
        script.run_hunt_advance(&ctx, 37, false, false).unwrap();
        let reports = h.transport.reports();
        let keys: Vec<_> = reports
            .iter()
            .flat_map(|r| r.buttons.iter().copied())
            .collect();
        assert_eq!(keys, [SwitchButton::A], "{text}");
        assert_eq!(h.now.now_ms() - start, 37, "{text}");
        assert_eq!(
            reports.last(),
            Some(&bdsp_actions::controller_port::SwitchReport::NEUTRAL)
        );
    }
}

#[test]
fn spec05_advance_clears_legacy_underground_variable_for_each_post_transition_segment() {
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let script = FrozenScript::compile(&ScriptBundle::standalone("advance.ecs",
        "$地下过帧 = 1\n_目标帧数 = 0\nIF $地下过帧 == 0 AND _目标帧数 > 0\n A 1\nELSE\n B 1\nENDIF")).unwrap();
    for (frames, after, button) in [
        (10, false, SwitchButton::B),
        (7, true, SwitchButton::A),
        (3, true, SwitchButton::A),
        (10, false, SwitchButton::B),
    ] {
        let fence = h.transport.reports().len();
        assert_eq!(
            advance_and_plan(&script, &ctx, 0, frames, 100, after, false).unwrap(),
            AdvanceRecovery::Relocate { hint: frames }
        );
        assert!(
            h.transport.reports()[fence..]
                .iter()
                .any(|report| report.buttons == [button])
        );
    }
}

#[test]
fn spec09_condition_error_cannot_commit_the_lead() {
    // SPEC-05/09：两处开关都是固定整数。条件除零只能产生接管归中，不能按 A 或翻转队首。
    let text = "_目标帧数=10\n$精灵切换开关=0\nIF 1/0\n    $精灵切换开关=0\nENDIF\nA _目标帧数";
    for active in [false, true] {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        let bundle = ScriptBundle::standalone("过帧.ecs", text);
        let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
        run.prepared.scripts.insert("advance".into(), script);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        round.sync_active = active;
        let error = round.advance(0, 37, 100, false, true).unwrap_err();
        assert_eq!(round.sync_active, active);
        assert_eq!(error.code, StopCode::ScriptError);
        assert!(
            error.message.contains("过帧.ecs:3:") && error.message.contains("除数不能为 0"),
            "{error:?} {:?}",
            h.transport.reports()
        );
        assert_eq!(
            h.transport.reports(),
            [bdsp_actions::controller_port::SwitchReport::NEUTRAL]
        );
    }
}

#[test]
fn spec05_and_09_every_entry_switch_write_matches_the_actual_lead() {
    // SPEC-05/09：执行前覆盖入口全文。局部开关可在分支、函数内重新赋值，
    // 不能只翻转运行器里的队首，实际按键却仍走洞内或不换队首的分支。
    for setup in [
        "$精灵切换开关 = 0\n$地下过帧 = 1",
        "IF _目标帧数 > 0\n$精灵切换开关 = 0\n$地下过帧 = -1\nENDIF",
        "IF 0\nB 1\nELSE\n$精灵切换开关 = 0 # 再赋值\n$地下过帧 = 1\nENDIF",
        "FOR 2\n$精灵切换开关 = 0\n$地下过帧 = 1\nNEXT",
        "FUNC 补帧\n$精灵切换开关 = 0\n$地下过帧 = 1\nENDFUNC\nCALL 补帧",
        // SPEC-05/09：显式正号是 Rust 已接受的十进制写法，函数和循环不能绕过开关覆盖。
        "$精灵切换开关 = +0\n$地下过帧 = +1",
        "FOR 2\n$精灵切换开关 = +00\n$地下过帧 = +01\nNEXT",
        "FUNC 补帧\n$精灵切换开关 = + 0\n$地下过帧 = + 1\nENDFUNC\nCALL 补帧",
        "FUNC 补帧\n    $精灵切换开关=+ 0\n    $地下过帧=+ 001\nENDFUNC\nCALL 补帧",
        "FUNC 补帧\n$精灵切换开关=- 1\n$地下过帧=- 001\nENDFUNC\nCALL 补帧",
    ] {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        let text = format!(
            "_目标帧数=100\n$精灵切换开关=0\n$地下过帧=1\n{setup}\nIF $精灵切换开关 == 1\nA 1\nELSE\nB 1\nENDIF\nIF $地下过帧 == 0\nX 1\nELSE\nY 1\nENDIF"
        );
        let script =
            FrozenScript::compile_for_slot(&ScriptBundle::standalone("切换.ecs", &text), "advance")
                .unwrap();
        assert_eq!(script.missing_advance_input(true, true), None);
        run.prepared.scripts.insert("advance".into(), script);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let mut lead = round.sync_active;
        for (passed, switch) in [(true, true), (false, false), (true, false), (false, true)] {
            let fence = h.transport.reports().len();
            round.advance(0, 17, 100, passed, switch).unwrap();
            lead ^= switch;
            let presses: Vec<_> = h.transport.reports()[fence..]
                .iter()
                .flat_map(|report| report.buttons.iter().copied())
                .collect();
            assert_eq!(
                presses,
                [
                    if switch {
                        SwitchButton::A
                    } else {
                        SwitchButton::B
                    },
                    if passed {
                        SwitchButton::X
                    } else {
                        SwitchButton::Y
                    }
                ],
                "{setup}, 过场={passed} 切换={switch}"
            );
            assert_eq!(round.sync_active, lead);
        }
    }
}

#[test]
fn spec05_underground_local_in_an_entry_function_only_affects_that_run() {
    // SPEC-05：函数的局部初值在主调用帧中不存在。任务交接后不能沿用上次的过场覆盖。
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let script = FrozenScript::compile(&ScriptBundle::standalone("补帧.ecs",
        "FUNC 补帧\n$地下过帧 = 1\nIF $地下过帧 == 0\nA 1\nELSE\nB 1\nENDIF\nENDFUNC\n_目标帧数 = 1\nCALL 补帧")).unwrap();
    for passed in [false, true, true, false] {
        let fence = h.transport.reports().len();
        script.run_hunt_advance(&ctx, 17, passed, false).unwrap();
        let presses: Vec<_> = h.transport.reports()[fence..]
            .iter()
            .flat_map(|report| report.buttons.iter().copied())
            .collect();
        assert_eq!(
            presses,
            [if passed {
                SwitchButton::A
            } else {
                SwitchButton::B
            }]
        );
    }
}

#[test]
fn spec09_switch_expressions_block_only_the_enabled_override() {
    // SPEC-05/09：仅改数字前缀会使后续计算覆盖开关。启用时须检查入口内的每一处写回。
    for name in ["$精灵切换开关", "$地下过帧"] {
        for write in [
            "=0+2",
            "=+0+2",
            "=-1+5",
            "+=1",
            "=+0x1",
            "=$局部",
            "=2147483648",
        ] {
            let text = format!(
                "_目标帧数=10\n$精灵切换开关=0\n$地下过帧=1\n$局部=1\nFUNC 补帧\n{name}{write}\nENDFUNC"
            );
            let bundle = ScriptBundle::standalone("过帧.ecs", &text);
            let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
            for passed in [false, true] {
                for switch in [false, true] {
                    let issue = script.missing_advance_input(passed, switch);
                    let enabled = if name == "$地下过帧" {
                        passed
                    } else {
                        switch
                    };
                    if enabled {
                        assert!(
                            issue.unwrap().contains(&format!("过帧.ecs:6: {name}")),
                            "{text}"
                        );
                    } else {
                        assert_eq!(issue, None, "{text}");
                    }
                }
            }
        }
    }
}

#[test]
fn spec09_numeric_switches_preserve_imports_and_following_expressions() {
    // SPEC-05/09/30：未启用的开关照常执行计算式。导入库同名单 $ 和字符串内容独立于入口。
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let text = "IMPORT '库.ecs'\n_目标帧数 = 1\n$精灵切换开关 = 0\n$地下过帧 = 1\n\
        $注释 = '$精灵切换开关 = 0'\n$精灵切换开关 = 0 + 2\n$地下过帧 = -1 + 5\n$地下过帧 += 1\n\
        IF $精灵切换开关 == 3 AND $地下过帧 == 6 AND $注释 == '$精灵切换开关 = 0'\nA 1\nENDIF\nCALL 库内\n\
        $精灵切换开关 = +0 + 2\n$地下过帧 = +1 + 5\n\
        IF $精灵切换开关 == 3 AND $地下过帧 == 5\nX 1\nENDIF\n\
        $地下过帧 = +0x1\nIF $地下过帧 == 1\nY 1\nENDIF";
    let library = "FUNC 库内\n$精灵切换开关 = 0\n$地下过帧 = 1\nIF $精灵切换开关 == 0 AND $地下过帧 == 1\nB 1\nENDIF\nENDFUNC";
    let mut bundle = ScriptBundle::standalone("入口.ecs", text);
    bundle.libraries.push((
        "lib/库.ecs".into(),
        ScriptBundle::standalone("库.ecs", library).main,
    ));
    let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
    let switch = script.missing_advance_input(false, true).unwrap();
    let underground = script.missing_advance_input(true, false).unwrap();
    assert!(switch.contains("$精灵切换开关"));
    assert!(underground.contains("$地下过帧"));
    assert_eq!(script.missing_advance_input(false, false), None);
    script.run_hunt_advance(&ctx, 17, false, false).unwrap();
    let presses: Vec<_> = h
        .transport
        .reports()
        .iter()
        .flat_map(|report| report.buttons.iter().copied())
        .collect();
    assert_eq!(presses, [SwitchButton::B, SwitchButton::Y]);
    assert_eq!(bundle.main.text(), text);
    assert_eq!(bundle.libraries[0].1.text(), library);

    let direct = "IMPORT '库.ecs'\n_目标帧数=10\n$精灵切换开关=0\n$地下过帧=1\n\
        $注释='$精灵切换开关 = 0'\n$精灵切换开关=+ 0\n$地下过帧=- 1\n\
        IF $精灵切换开关 == 1 AND $地下过帧 == 0 AND $注释 == '$精灵切换开关 = 0'\nA _目标帧数\nENDIF\nCALL 库内";
    bundle.main = ScriptBundle::standalone("入口.ecs", direct).main;
    let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
    assert_eq!(script.missing_advance_input(true, true), None);
    for (frames, inject) in [(17, false), (17, true), (37, true), (37, false)] {
        let fence = h.transport.reports().len();
        let start = h.now.now_ms();
        script
            .run_hunt_advance(&ctx, frames, inject, inject)
            .unwrap();
        let presses: Vec<_> = h.transport.reports()[fence..]
            .iter()
            .flat_map(|r| &r.buttons)
            .copied()
            .collect();
        if inject {
            assert_eq!(presses, [SwitchButton::A, SwitchButton::B]);
            assert_eq!(h.now.now_ms() - start, frames as u64 + 1);
        } else {
            assert_eq!(presses, [SwitchButton::B]);
            assert_eq!(h.now.now_ms() - start, 1);
        }
        assert_eq!(bundle.main.text(), direct);
        assert_eq!(bundle.libraries[0].1.text(), library);
    }
}

#[test]
fn spec09_switch_commits_only_on_success_and_does_not_leak() {
    for (initial, passed, failure) in [false, true].into_iter().flat_map(|initial| {
        [
            (initial, initial, None),
            (initial, !initial, Some(StopCode::ScriptError)),
            (initial, !initial, Some(StopCode::UserStopped)),
            (initial, initial, Some(StopCode::DeviceLost)),
        ]
    }) {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
            if failure == Some(StopCode::UserStopped) {
                h.slot.request_stop(&h.permit, std::time::Instant::now());
            } else if failure == Some(StopCode::DeviceLost) {
                h.controller.disconnect();
            }
        };
        let ctx = h.context(&sleep);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        let script = if failure == Some(StopCode::ScriptError) {
            "A -1"
        } else {
            "A 1"
        };
        let body = format!(
            "_目标帧数 = 0\n$精灵切换开关 = 0\n$地下过帧 = 1\nIF $精灵切换开关 == 1 AND _目标帧数 == 17 AND $地下过帧 == {}\n{script}\nELSE\nB 1\nENDIF",
            i32::from(!passed)
        );
        let bundle = ScriptBundle::standalone("切换.ecs", &body);
        let script = FrozenScript::compile_for_slot(&bundle, "advance").unwrap();
        run.prepared.scripts.insert("advance".into(), script);
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        round.sync_active = initial;
        let result = round.advance(0, 17, 100, passed, true);
        if let Some(code) = failure {
            assert_eq!(result.unwrap_err().code, code);
            assert_eq!(round.sync_active, initial);
        } else {
            assert_eq!(result.unwrap(), AdvanceRecovery::Relocate { hint: 17 });
            assert_ne!(round.sync_active, initial);
        }
        // SPEC-09: 即使前次中途失败，新执行实例仍读取冻结的开关默认值。
        let fresh = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            fresh.now.advance_by(duration);
        };
        advance_and_plan(
            round.get_script("advance").unwrap(),
            &fresh.context(&sleep),
            0,
            17,
            100,
            passed,
            false,
        )
        .unwrap();
        assert!(
            fresh
                .transport
                .reports()
                .iter()
                .any(|report| report.buttons == [SwitchButton::B])
        );
    }
}

#[test]
fn bundled_advance_uses_the_requested_frame_count() {
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let script = FrozenScript::compile(&ScriptBundle::standalone(
        "bdsp过帧.txt",
        include_str!("../../../../../script/bdsp过帧.txt"),
    ))
    .unwrap();
    for (frames, expected_page_turns) in [(300, 0), (480, 1), (660, 2)] {
        let fence = h.transport.reports().len();
        script.run_hunt_advance(&ctx, frames, true, false).unwrap();
        // 随包脚本扣除 300 帧预留，每再多 180 帧翻页一次；地面收尾另有一次向右。
        let hats = h.transport.reports()[fence..]
            .iter()
            .filter(|report| {
                matches!(
                    report.hat,
                    bdsp_actions::controller_port::HatDir::Right
                        | bdsp_actions::controller_port::HatDir::Left
                )
            })
            .count();
        assert_eq!(hats, expected_page_turns + 1, "{frames}");
    }
}

#[test]
fn spec31_flash_boundaries_and_all_entry_writes() {
    // SPEC-31：缺省和显式零在余量为零时有不同结论。正值只在 6..F 内缩短一帧。
    for declared in [
        None,
        Some(0_u64),
        Some(1),
        Some(5),
        Some(6),
        Some(7),
        Some(60),
        Some(1_000_000),
    ] {
        let frames = declared.unwrap_or_default();
        for remaining in [0, 1, 5, 6, frames.saturating_sub(1), frames, frames + 1] {
            let expected = if declared.is_none() || frames > 0 && remaining > frames {
                FinalTiming::Wait
            } else if remaining == 0 || remaining < frames && remaining < 6 {
                FinalTiming::Missed
            } else if remaining < frames {
                FinalTiming::Adjust((remaining - 1) as i32)
            } else {
                FinalTiming::Calibrate
            };
            assert_eq!(
                final_timing(remaining, declared),
                expected,
                "{declared:?} {remaining}"
            );
        }
    }

    // SPEC-31/30：入口函数各自的等待都要缩短，库内普通表达式及下次执行使用各自原值。
    let text = "IMPORT '库.ecs'\nFUNC 第一段\n_闪帧=+ 060\nA _闪帧\nENDFUNC\n\
        FUNC 第二段\nIF 1\n_闪帧=7\nB _闪帧\nENDIF\nENDFUNC\nCALL 第一段\nCALL 第二段\nCALL 库内";
    let library = "FUNC 库内\n_闪帧=2+1\nX _闪帧\nENDFUNC";
    let mut bundle = ScriptBundle::standalone("撞闪.ecs", text);
    bundle.libraries.push((
        "lib/库.ecs".into(),
        ScriptBundle::standalone("库.ecs", library).main,
    ));
    let frozen = FrozenScript::compile_for_slot(&bundle, "shiny").unwrap();
    assert_eq!(frozen.declared_flash_frames, Some(60));
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    for (adjust, elapsed) in [(None, 70), (Some(8), 19), (Some(5), 13), (None, 70)] {
        let start = h.now.now_ms();
        let fence = h.transport.reports().len();
        let stop_hit = ctx.permit.cancel_token();
        frozen
            .run_hunt_hit(&ctx, None, None, None, (None, adjust), &stop_hit)
            .unwrap();
        assert_eq!(h.now.now_ms() - start, elapsed);
        let presses: Vec<_> = h.transport.reports()[fence..]
            .iter()
            .flat_map(|r| &r.buttons)
            .copied()
            .collect();
        assert_eq!(presses, [SwitchButton::A, SwitchButton::B, SwitchButton::X]);
        assert_eq!(bundle.main.text(), text);
        assert_eq!(bundle.libraries[0].1.text(), library);
    }
}

#[test]
fn spec31_original_final_adjust_and_fixed_wait_boundaries() {
    // SPEC-07/31：只剩 2、3 帧仍可正常等待，6 帧下限仅用于缩短已声明的正闪帧。
    for (remaining, declared, expected) in [
        (0, None, FinalTiming::Wait),
        (2, None, FinalTiming::Wait),
        (3, None, FinalTiming::Wait),
        (9, None, FinalTiming::Wait),
        (0, Some(0), FinalTiming::Missed),
        (9, Some(0), FinalTiming::Calibrate),
        (0, Some(60), FinalTiming::Missed),
        (2, Some(60), FinalTiming::Missed),
        (3, Some(60), FinalTiming::Missed),
        (5, Some(60), FinalTiming::Missed),
        (6, Some(60), FinalTiming::Adjust(5)),
        (9, Some(60), FinalTiming::Adjust(8)),
        (59, Some(60), FinalTiming::Adjust(58)),
        (60, Some(60), FinalTiming::Calibrate),
        (61, Some(60), FinalTiming::Wait),
    ] {
        assert_eq!(final_timing(remaining, declared), expected);
    }
    // SPEC-31: 真实达克莱伊脚本的首个 HOME 在脚本自己的等待之后。
    let text = include_str!("../../../../../script/达克莱伊.txt");
    let script = FrozenScript::compile(&ScriptBundle::standalone("达克莱伊.txt", text)).unwrap();
    let absent = FrozenScript::compile(&ScriptBundle::standalone("普通.txt", "HOME 1")).unwrap();
    for (remaining, defined, expected_ms) in [
        (5, true, None),
        (6, true, Some(5000)),
        (9, true, Some(8000)),
        (60, true, Some(60_000)),
        (61, true, Some(61 * 1018 + 60_000)),
        (9, false, Some(9 * 1018)),
    ] {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let mut run = fixture_run(
            ctx.expected_video_gen,
            ctx.expected_controller_gen,
            LoopMode::Once,
        );
        let script = if defined {
            script.clone()
        } else {
            absent.clone()
        };
        let fixed = script.script_wait_frames;
        run.prepared.scripts.insert("shiny".into(), script);
        run.prepared.first_round.delay = 30;
        run.prepared.first_round.script_wait_frames = fixed;
        let provider = Provider::default();
        let runner = HuntRunner::new(run, &provider);
        let key = RoundKey::new(ctx.permit.run_id(), 1);
        let mut round = start_search(&runner, &ctx, &key);
        let seed = SeedPair64(1, 2);
        let mut position = Position {
            seed,
            anchor: AdvAnchor {
                state: seed.into(),
                advances: 0,
                measured_at_sec: 0.0,
                mode: AdvanceMode::Tracking { npc: 0 },
            },
        };
        let mut candidate = test_candidate(&round, seed);
        candidate.adv = fixed + 30 + remaining;
        let selection = Selection {
            trigger: trigger_for(candidate.adv, round.frozen).unwrap(),
            candidate,
        };
        let first_home = Arc::new(AtomicU64::new(u64::MAX));
        let first = first_home.clone();
        let clock = h.now.clone();
        h.transport.observe_reports(move |report| {
            if report.buttons == [SwitchButton::Home] {
                let _ = first.compare_exchange(
                    u64::MAX,
                    clock.now_ms(),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                );
            }
        });
        assert_eq!(
            round
                .hit(
                    &mut position,
                    &selection,
                    &mut || {},
                    &ctx.permit.cancel_token()
                )
                .unwrap(),
            expected_ms.is_some()
        );
        assert_eq!(
            first_home.load(Ordering::Relaxed),
            expected_ms.unwrap_or(u64::MAX),
            "{remaining}"
        );
        assert_eq!(
            position.anchor.advances,
            u64::from(defined && (6..60).contains(&remaining))
        );
        assert_eq!(round.get_script("shiny").unwrap().script_wait_frames, fixed);
        if expected_ms.is_some() {
            let has_target_eta = {
                let events = h.sink.0.lock().unwrap();
                events.iter().rev().find_map(|event| match event {
                    WorkflowEvent::ProgressUpdated { progress } => Some(
                        progress
                            .target_eta_ms
                            .is_some_and(|target_eta| target_eta + 1e-6 >= progress.eta_ms),
                    ),
                    _ => None,
                })
            };
            assert_eq!(has_target_eta, Some(true));
        }
    }
    assert!(text.starts_with("_闪帧 = 60"));
}

#[test]
fn custom_hit_keeps_progress_at_exact_trigger_until_shiny_script_finishes() {
    // SPEC-11：撞闪脚本开始后仍保留当前进度，判闪阶段结束前不能清空玩家可见的目标信息。
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let mut run = fixture_run(
        ctx.expected_video_gen,
        ctx.expected_controller_gen,
        LoopMode::Once,
    );
    run.prepared.scripts.insert(
        "shiny".into(),
        FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "HOME 1")).unwrap(),
    );
    run.prepared.first_round.delay = 0;
    run.prepared.first_round.script_wait_frames = 0;
    let provider = Provider::default();
    let runner = HuntRunner::new(run, &provider);
    let key = RoundKey::new(ctx.permit.run_id(), 1);
    let mut round = start_search(&runner, &ctx, &key);
    let seed = SeedPair64(1, 2);
    let mut position = Position {
        seed,
        anchor: AdvAnchor {
            state: seed.into(),
            advances: 0,
            measured_at_sec: 0.0,
            mode: AdvanceMode::Tracking { npc: 0 },
        },
    };
    let mut candidate = test_candidate(&round, seed);
    candidate.adv = 3;
    let selection = Selection {
        trigger: 2,
        candidate,
    };

    assert!(
        round
            .hit(
                &mut position,
                &selection,
                &mut || {},
                &ctx.permit.cancel_token(),
            )
            .unwrap()
    );
    let events = h.sink.0.lock().unwrap();
    let progress = events.iter().rev().find_map(|event| match event {
        WorkflowEvent::ProgressUpdated { progress } => Some(progress),
        _ => None,
    });
    assert!(progress.is_some_and(|progress| {
        progress
            .target_eta_ms
            .is_some_and(|target_eta| target_eta >= progress.eta_ms)
    }));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, WorkflowEvent::ProgressCleared { .. }))
    );
}

#[test]
fn custom_hit_target_eta_leads_trigger_eta_by_the_remaining_frames() {
    // SPEC-11：线性走表下，距目标与距触发的预计时间恰好相差 (目标 − 触发) 个推进周期，
    // 且到达触发帧后直到脚本结束都不清空进度。穷举小范围的触发帧与跨度。
    for trigger in 1..=5u64 {
        for span in 0..=8u64 {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.prepared.scripts.insert(
                "shiny".into(),
                FrozenScript::compile(&ScriptBundle::standalone("撞闪.ecs", "HOME 1")).unwrap(),
            );
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            let seed = SeedPair64(1, 2);
            let mut position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            let mut candidate = test_candidate(&round, seed);
            candidate.adv = trigger + span;
            let selection = Selection { trigger, candidate };
            let case = format!("trigger {trigger} span {span}");
            assert!(
                round
                    .hit(
                        &mut position,
                        &selection,
                        &mut || {},
                        &ctx.permit.cancel_token()
                    )
                    .unwrap(),
                "{case}"
            );
            let events = h.sink.0.lock().unwrap();
            let samples: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    WorkflowEvent::ProgressUpdated { progress } => Some(progress),
                    _ => None,
                })
                .collect();
            assert!(!samples.is_empty(), "{case}");
            let expected = span as f64 * bdsp_rng::blink::TRACKING_PERIOD_SEC * 1000.0;
            for progress in samples {
                let lead = progress.target_eta_ms.expect(&case) - progress.eta_ms;
                assert!(
                    (lead - expected).abs() < 1e-3,
                    "{case}: lead {lead} expected {expected}"
                );
            }
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, WorkflowEvent::ProgressCleared { .. })),
                "{case}"
            );
        }
    }
}

#[test]
fn target_eta_estimate_failure_uses_none_fallback() {
    // SPEC-11：目标 ETA 只是展示估计，时钟无法反解时用 None 让前端回退旧显示。
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let anchor = AdvAnchor {
        state: SeedPair64(1, 2).into(),
        advances: 0,
        measured_at_sec: f64::NAN,
        mode: AdvanceMode::Tracking { npc: 0 },
    };
    assert_eq!(due_sec(&ctx, &anchor, 10).unwrap(), None);
}

#[test]
fn spec31_prepare_keeps_the_original_event_phase_and_one_compensation() {
    use std::time::Duration;

    // SPEC-07：在确定缩短量与解释器启动之间跨越一次真实推进，必须保留原锚点供顺延。
    struct Prepare<'a>(&'a VirtualClock, u64);
    impl crate::ports::AutomationSink for Prepare<'_> {
        fn on_event(&self, event: WorkflowEvent) {
            if matches!(
                event,
                WorkflowEvent::PhaseChanged {
                    phase: Phase::Shiny,
                    ..
                }
            ) {
                self.0.advance_by(Duration::from_millis(self.1));
            }
        }
        fn on_log(
            &self,
            _: Phase,
            _: &'static str,
            _: Option<&RoundKey>,
            _: crate::ports::AutomationLogLevel,
            _: String,
        ) {
        }
    }

    // SPEC-03：每拍主角和 3 个固定 NPC，第三拍越过第 11 事件，早于任意宝可梦的首次眨眼。
    for pokemon_npc in 0..=2 {
        for (first, second) in [(0, 0), (5, 0), (0, 3), (5, 3)] {
            for (elapsed, prep, real, landed) in [
                (750, 0, first, true),
                (1016, 1, first, false),
                (3050, 1, first + 8, false),
                (3051, 0, first + 12 + second, true),
            ] {
                let h = Harness::new();
                let sleep = |d, _: &arbiter::CancelToken| {
                    h.now.advance_by(d);
                };
                let sink = Prepare(&h.now, prep);
                let mut ctx = h.context(&sleep);
                ctx.sink = &sink;
                let mut run = fixture_run(
                    ctx.expected_video_gen,
                    ctx.expected_controller_gen,
                    LoopMode::Once,
                );
                run.prepared.scripts.insert(
                    "shiny".into(),
                    FrozenScript::compile(&ScriptBundle::standalone(
                        "缩短.txt",
                        "_闪帧 = 60\nWAIT _闪帧\nHOME 1",
                    ))
                    .unwrap(),
                );
                let provider = Provider::default();
                let runner = HuntRunner::new(run, &provider);
                let key = RoundKey::new(ctx.permit.run_id(), 1);
                let mut round = start_search(&runner, &ctx, &key);
                let seed = SeedPair64(1, 2);
                let anchor = AdvAnchor {
                    advances: 0,
                    state: seed.into(),
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::TimelineWithDelay(TimelineConfig {
                        npc: 3,
                        pokemon_npc,
                        advance_delay: first,
                        advance_delay_2: second,
                        white_delay_sec: 0.0,
                    }),
                };
                let mut position = Position { seed, anchor };
                let selection = Selection {
                    trigger: 30,
                    candidate: test_candidate(&round, seed),
                };
                h.now.advance_by(Duration::from_millis(elapsed));
                let at = Arc::new(AtomicU64::new(u64::MAX));
                let (clock, home) = (h.now.clone(), at.clone());
                h.transport.observe_reports(move |report| {
                    if report.buttons == [SwitchButton::Home] {
                        home.store(clock.now_ms(), Ordering::Relaxed);
                    }
                });
                assert_eq!(
                    round
                        .hit(
                            &mut position,
                            &selection,
                            &mut || {},
                            &ctx.permit.cancel_token()
                        )
                        .unwrap(),
                    landed,
                    "{pokemon_npc} 只，补偿 {first}/{second}，{elapsed} + {prep} ms"
                );
                if landed {
                    assert_eq!(at.load(Ordering::Relaxed), elapsed + 30 - real - 1);
                    assert_eq!(position.anchor.advances, real + 1);
                } else {
                    assert_eq!(at.load(Ordering::Relaxed), u64::MAX);
                    assert_eq!(position.anchor, anchor);
                }
            }
        }
    }
}

#[test]
fn spec09_teleport_expression_runs_only_as_an_ordinary_parameter() {
    // SPEC-09：游走同步启用时函数型初值无法注入。关闭同步时仍先按 B，接着按函数结果等待。
    let text = "FUNC 槽位: INT\nB 1\nRETURN 2\nENDFUNC\n_瞬移精灵槽位=槽位()\nA _瞬移精灵槽位";
    let bundle = ScriptBundle::standalone("撞闪.ecs", text);
    let script = FrozenScript::compile_for_slot(&bundle, "shiny").unwrap();
    let issue = script.teleport_issue().unwrap();
    assert!(issue.contains("撞闪.ecs:5: _瞬移精灵槽位"));
    let h = Harness::new();
    let sleep = |duration, _: &arbiter::CancelToken| {
        h.now.advance_by(duration);
    };
    let ctx = h.context(&sleep);
    let stop_hit = ctx.permit.cancel_token();
    script
        .run_hunt_hit(&ctx, None, None, None, (None, None), &stop_hit)
        .unwrap();
    let presses: Vec<_> = h
        .transport
        .reports()
        .into_iter()
        .flat_map(|r| r.buttons)
        .collect();
    assert_eq!(presses, [SwitchButton::B, SwitchButton::A]);
    assert_eq!(h.now.now_ms(), 3);
}

#[test]
fn spec09_only_sync_roamers_override_teleport_slot_for_each_lead() {
    for species in [481, 488, 483] {
        for (enabled, active) in [(true, true), (true, false), (false, false)] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            run.encounter = *encounter(species, run.prepared.profile.version).unwrap();
            run.prepared.first_round.species = species;
            run.prepared.first_round.delay = 0;
            run.prepared.first_round.script_wait_frames = 0;
            run.sync_lead = enabled.then_some(Lead::Synchronize(3));
            let text = "_瞬移精灵槽位 = 3\nIF _瞬移精灵槽位 == 1\nA 1\nELSE\nIF _瞬移精灵槽位 == 2\nB 1\nELSE\nX 1\nENDIF\nENDIF";
            run.prepared.scripts.insert(
                "shiny".into(),
                FrozenScript::compile(&ScriptBundle::standalone("共用撞闪.txt", text)).unwrap(),
            );
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            round.sync_active = active;
            let seed = SeedPair64(1, 2);
            let mut position = Position {
                seed,
                anchor: AdvAnchor {
                    state: seed.into(),
                    advances: 0,
                    measured_at_sec: 0.0,
                    mode: AdvanceMode::Tracking { npc: 0 },
                },
            };
            let selection = Selection {
                candidate: test_candidate(&round, seed),
                trigger: 0,
            };
            assert!(
                round
                    .hit(
                        &mut position,
                        &selection,
                        &mut || {},
                        &ctx.permit.cancel_token()
                    )
                    .unwrap()
            );
            let expected = match (uses_teleport_slot(u32::from(species)) && enabled, active) {
                (true, true) => SwitchButton::A,
                (true, false) => SwitchButton::B,
                _ => SwitchButton::X,
            };
            let presses = h
                .transport
                .reports()
                .into_iter()
                .filter(|report| !report.buttons.is_empty())
                .collect::<Vec<_>>();
            assert_eq!(presses.len(), 1);
            assert_eq!(presses[0].buttons, [expected]);
        }
    }
}

#[test]
fn spec09_called_guard_cannot_commit_a_skipped_lead_switch() {
    // SPEC-05/09：原反例注入 37 时只按 B，注入 100 时才按 A、B。预检时还不知道目标，
    // 必须阻止这种副本用于换队首。无论旧队首是哪一方，拒绝后保持原状且串口零输入。
    for active in [false, true] {
        for frames in [37, 100] {
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            let mut run = fixture_run(
                ctx.expected_video_gen,
                ctx.expected_controller_gen,
                LoopMode::Once,
            );
            let body = "_目标帧数=100\n$$允许=1\nFUNC 准备\nIF _目标帧数 < 50\n$$允许=0\nENDIF\nENDFUNC\nCALL 准备\nIF $$允许\n$精灵切换开关=0\nENDIF\nIF $精灵切换开关\nA _目标帧数\nENDIF\nB 1";
            let script = FrozenScript::compile_for_slot(
                &ScriptBundle::standalone("切换.ecs", body),
                "advance",
            )
            .unwrap();
            assert_eq!(script.missing_advance_input(false, false), None);
            run.prepared
                .scripts
                .insert("advance".into(), script.clone());
            let provider = Provider::default();
            let runner = HuntRunner::new(run, &provider);
            let key = RoundKey::new(ctx.permit.run_id(), 1);
            let mut round = start_search(&runner, &ctx, &key);
            round.sync_active = active;
            let result = round.advance(0, frames, 100, false, true);
            assert_eq!(
                round.sync_active,
                active,
                "{frames}: {result:?}, {:?}",
                h.transport.reports()
            );
            assert!(result.unwrap_err().message.contains("$精灵切换开关"));
            assert!(h.transport.reports().is_empty());
            // SPEC-09：直接驱动实际副本，绕开预检模拟漏判。解释器正常结束时仍须核实切换声明。
            let result = script.run_hunt_advance(&ctx, frames as i32, false, true);
            let keys: Vec<_> = h
                .transport
                .reports()
                .into_iter()
                .flat_map(|r| r.buttons)
                .collect();
            if frames == 37 {
                assert!(result.unwrap_err().message.contains("$精灵切换开关"));
                assert_eq!(keys, [SwitchButton::B]);
            } else {
                result.unwrap();
                assert_eq!(keys, [SwitchButton::A, SwitchButton::B]);
            }
        }
    }
}

#[test]
fn spec05_and_09_skipped_task_inputs_cannot_finish_as_success() {
    // SPEC-05/09：直接用冻结副本检验运行时保护，避免预检本身把测试短路。
    // 未命中推进量、队首或游走槽位声明时，解释器正常退出也不能算自动任务成功。
    for (text, name) in [
        ("IF 0\n_目标帧数=1\nENDIF", "_目标帧数"),
        ("_目标帧数=1\nIF 0\n$精灵切换开关=0\nENDIF", "$精灵切换开关"),
        ("IF 0\n_瞬移精灵槽位=1\nENDIF", "_瞬移精灵槽位"),
    ] {
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let ctx = h.context(&sleep);
        let script = FrozenScript::compile(&ScriptBundle::standalone("遗漏.ecs", text)).unwrap();
        let result = if name == "_瞬移精灵槽位" {
            script.run_hunt_hit(
                &ctx,
                None,
                None,
                None,
                (Some(2), None),
                &ctx.permit.cancel_token(),
            )
        } else {
            script.run_hunt_advance(&ctx, 37, false, name == "$精灵切换开关")
        };
        let err = result.unwrap_err();
        assert_eq!(err.code, StopCode::ScriptError);
        assert!(err.message.contains(name), "{err:?}");
        // 直接调用已绕过启动预检，普通接管的唯一报文必须是归中，不能再发按键或二次归中。
        assert_eq!(
            h.transport.reports(),
            [bdsp_actions::controller_port::SwitchReport::NEUTRAL]
        );
    }
}

#[test]
fn spec05_bundled_scripts_match_the_frozen_execution_baseline() {
    use bdsp_actions::{
        controller_port::SwitchReport,
        vision_ops::ocr::{MockOcrEngine, OcrEngine},
    };
    use std::{fs, path::Path};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
    let ocr: Arc<dyn OcrEngine> = Arc::new(MockOcrEngine::fixed("艾姆利多在水域", 1.0));
    // SPEC-05/09/31：按真实槽位冻结。每份脚本连续跑完各个副本，比较总毫秒数、报告数
    // 和按发送顺序拼接的「虚拟毫秒时刻 + EasyCon 八字节」FNV-1a 摘要，含接管和归中。
    for ((name, slot, flash), expected) in [
        (
            ("bdsp过帧.txt", "advance", None),
            (100500, 184, 0xf92e1abcbee8c702),
        ),
        (
            ("bdsp过帧(优化）.txt", "advance", None),
            (109100, 192, 0x25f4c27499fcad6c),
        ),
        (
            ("神奥图鉴过帧.txt", "advance", None),
            (141300, 200, 0xfa768728ec292cef),
        ),
        (
            ("阿尔宙斯.txt", "shiny", Some(1)),
            (84248, 357, 0x0bc85cc18234afa4),
        ),
        (
            ("冥王龙.txt", "shiny", Some(10)),
            (28150, 134, 0x6e80e1b02f84064c),
        ),
        (
            ("谢米.txt", "shiny", Some(5)),
            (23170, 419, 0xee21378f912eb232),
        ),
        (
            ("达克莱伊.txt", "shiny", Some(60)),
            (83508, 158, 0x67914a41b460e30c),
        ),
        (
            ("玫瑰公园.txt", "shiny", Some(60)),
            (109424, 302, 0x50db7d779b1a71db),
        ),
        (
            ("御三家撞帧.txt", "shiny", Some(5)),
            (34483, 37, 0xe521d2488691b5b8),
        ),
        (
            ("红圣菇.txt", "shiny", None),
            (303150, 1865, 0x50622799e87dbf68),
        ),
        (
            ("美梦神.txt", "shiny", None),
            (271800, 1001, 0x1d7e2535a7dc5591),
        ),
        (
            ("BDSP测种.txt", "seed", None),
            (36350, 329, 0xc2c2fd6cb9617118),
        ),
        (
            ("BDSP地下测种.txt", "seed", None),
            (50800, 429, 0x1de1d2854c93119d),
        ),
        (
            ("id测种.txt", "seed", None),
            (46499, 51, 0x94be5e2b8489ebbe),
        ),
        (
            ("御三家测种.txt", "seed", None),
            (61947, 59, 0xa9e71017bc1e7d0f),
        ),
        (("取名.txt", "naming", None), (9185, 43, 0x29c09df0a7d8cab9)),
        (
            ("达克莱伊过场.txt", "transition", None),
            (20623, 35, 0x441b19b67dd772ee),
        ),
        (
            ("捕捉反查脚本.txt", "reverse", None),
            (44600, 153, 0x3373ad6f7253523c),
        ),
        (
            ("捕捉反查脚本 游走.txt", "reverse", None),
            (44600, 153, 0xc61b1a400427d07c),
        ),
        (
            ("玫瑰公园捕捉反查脚本.txt", "reverse", None),
            (53350, 203, 0xca18b4be7a7fbd36),
        ),
        (
            ("达克莱伊捕捉反查.txt", "reverse", None),
            (63600, 261, 0x0dbc29632f8f44a8),
        ),
        (
            ("御三家反查.txt", "reverse", None),
            (98537, 67, 0xec491f4c1394ce68),
        ),
        (("录屏.txt", "capture", None), (5000, 3, 0x5e8ff7f8d4233832)),
        (("seed.ecs", "seed", None), (61947, 59, 0xa9e71017bc1e7d0f)),
        (
            ("reverse.ecs", "reverse", None),
            (98537, 67, 0xec491f4c1394ce68),
        ),
    ] {
        let text = if name.ends_with(".ecs") {
            let spec = ManagedRecipe::Starter { species: 387 }.spec();
            let (_, source) = spec.scripts.iter().find(|(key, _)| *key == slot).unwrap();
            source.to_string()
        } else {
            fs::read_to_string(root.join(name)).unwrap()
        };
        let mut bundle = ScriptBundle::standalone(name, &text);
        let roamer = matches!(name, "红圣菇.txt" | "美梦神.txt");
        if roamer {
            // SPEC-09：用随包标签名模拟右侧水域命中、宝可表消失，走完实际瞬移和遭遇动作。
            for key in ["艾姆利多在水域", "艾姆利多在202路", "喷雾消失了", "宝可表"]
            {
                let mut label =
                    ecs_runtime::ImageLabel::read(root.join(format!("ImgLabel/{key}.IL"))).unwrap();
                label.search_method =
                    bdsp_actions::vision_ops::image_label::SearchMethod::TesserDetect as i32;
                label.image_base64 = key.into();
                label.target_x = 0;
                label.target_y = 0;
                label.target_width = 2;
                label.target_height = 2;
                label.range_x = 0;
                label.range_y = 0;
                label.range_width = 2;
                label.range_height = 2;
                bundle.labels.insert(key.into(), label);
            }
        }
        let frozen = FrozenScript::compile_for_slot(&bundle, slot).unwrap();
        assert_eq!(frozen.declared_flash_frames, flash, "{name}");
        assert_eq!(frozen.teleport_issue().is_none(), roamer, "{name}");
        let h = Harness::new();
        let sleep = |duration, _: &arbiter::CancelToken| {
            h.now.advance_by(duration);
        };
        let mut ctx = h.context(&sleep);
        ctx.ocr = Some(&ocr);
        let digest = Arc::new(Mutex::new(0xcbf29ce484222325_u64));
        let recorded = digest.clone();
        let clock = h.now.clone();
        h.transport.observe_reports(move |report| {
            let mut hash = recorded.lock().unwrap();
            let timestamp = clock.now_ms().to_le_bytes();
            for byte in timestamp.into_iter().chain(report.to_easycon_bytes()) {
                *hash = (*hash ^ u64::from(byte)).wrapping_mul(0x100000001b3);
            }
        });
        match slot {
            "advance" => {
                for passed in [false, true] {
                    for switch in [false, true] {
                        assert_eq!(frozen.missing_advance_input(passed, switch), None, "{name}");
                        frozen
                            .run_hunt_advance(&ctx, 1_120, passed, switch)
                            .unwrap();
                        assert_eq!(h.transport.reports().last(), Some(&SwitchReport::NEUTRAL));
                    }
                }
            }
            "shiny" => {
                let inputs = if roamer {
                    &[(Some(1), None), (Some(2), None), (None, None)][..]
                } else if flash.is_some_and(|frames| frames > 9) {
                    &[(None, Some(8)), (None, None)][..]
                } else {
                    &[(None, None)][..]
                };
                let stop_hit = ctx.permit.cancel_token();
                for &parameters in inputs {
                    frozen
                        .run_hunt_hit(&ctx, None, None, None, parameters, &stop_hit)
                        .unwrap();
                    assert_eq!(h.transport.reports().last(), Some(&SwitchReport::NEUTRAL));
                }
            }
            _ => frozen.run(&ctx, None).unwrap(),
        }
        let reports = h.transport.reports();
        assert_eq!(reports.last(), Some(&SwitchReport::NEUTRAL), "{name}");
        assert_eq!(bundle.main.text(), text);
        let trace = (h.now.now_ms(), reports.len(), *digest.lock().unwrap());
        assert_eq!(trace, expected, "{name}");
    }
}

#[test]
fn save_layout_injection_runs_all_real_layout_scripts() {
    use bdsp_actions::{
        controller_port::{HatDir, SwitchButton},
        vision_ops::ocr::{MockOcrEngine, OcrEngine},
    };
    use std::{fs, path::Path};

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script");
    // 游走脚本先在「尝试右侧水域」轮询水域 50 次，再在轮询点轮询 202 路 50 次，
    // 之后才轮询水域并骑自行车。前 100 次读数都不命中，才能走到真实的单车分支；
    // 之后读数不是「宝可表」，等待水域遭遇时立即判定进入战斗并结束。
    let roamer_ocr = || -> Arc<dyn OcrEngine> {
        let reads = std::sync::atomic::AtomicUsize::new(0);
        Arc::new(MockOcrEngine::new(move |_, _| {
            let n = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let text = if n < 100 {
                "无"
            } else {
                "艾姆利多在水域"
            };
            Ok((text.into(), 1.0))
        }))
    };

    fn direction_after_plus(
        reports: &[bdsp_actions::controller_port::SwitchReport],
    ) -> Option<HatDir> {
        let last_plus = reports
            .iter()
            .rposition(|report| report.buttons.contains(&SwitchButton::Plus))?;
        reports[last_plus + 1..]
            .iter()
            .map(|report| report.hat)
            .find(|hat| *hat != HatDir::Center)
    }

    fn master_ball_rights(reports: &[bdsp_actions::controller_port::SwitchReport]) -> usize {
        let throw = reports
            .iter()
            .position(|report| report.buttons.contains(&SwitchButton::A))
            .expect("脚本应按 A 扔球");
        reports[..throw]
            .iter()
            .filter(|report| report.hat == HatDir::Right)
            .count()
    }

    let directions = [HatDir::Up, HatDir::Right, HatDir::Down, HatDir::Left];
    for (name, slot, parameter, default, run_kind) in [
        ("BDSP测种.txt", "seed", "_钓竿方向", 2, 0),
        ("bdsp过帧.txt", "advance", "_钓竿方向", 2, 1),
        ("bdsp过帧(优化）.txt", "advance", "_钓竿方向", 2, 1),
        ("神奥图鉴过帧.txt", "advance", "_钓竿方向", 3, 1),
        ("红圣菇.txt", "shiny", "_单车方向", 1, 2),
        ("美梦神.txt", "shiny", "_单车方向", 1, 2),
    ] {
        let text = fs::read_to_string(root.join(name)).unwrap();
        for value in 0..=4 {
            let mut bundle = ScriptBundle::standalone(name, &text);
            if matches!(name, "红圣菇.txt" | "美梦神.txt") {
                for key in ["艾姆利多在水域", "艾姆利多在202路", "喷雾消失了", "宝可表"]
                {
                    let mut label =
                        ecs_runtime::ImageLabel::read(root.join(format!("ImgLabel/{key}.IL")))
                            .unwrap();
                    label.search_method =
                        bdsp_actions::vision_ops::image_label::SearchMethod::TesserDetect as i32;
                    label.image_base64 = key.into();
                    label.target_x = 0;
                    label.target_y = 0;
                    label.target_width = 2;
                    label.target_height = 2;
                    label.range_x = 0;
                    label.range_y = 0;
                    label.range_width = 2;
                    label.range_height = 2;
                    bundle.labels.insert(key.into(), label);
                }
            }
            let base = FrozenScript::compile_for_slot(&bundle, slot).unwrap();
            let frozen = if value == 0 {
                base
            } else {
                base.with_save_layout(&[(parameter, value)])
            };
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let mut ctx = h.context(&sleep);
            let ocr = roamer_ocr();
            if matches!(name, "红圣菇.txt" | "美梦神.txt") {
                ctx.ocr = Some(&ocr);
            }
            match run_kind {
                0 => frozen.run(&ctx, None).unwrap(),
                1 => frozen.run_hunt_advance(&ctx, 1_120, true, false).unwrap(),
                _ => {
                    frozen.run(&ctx, None).unwrap();
                }
            }
            let expected_index = if value == 0 { default - 1 } else { value - 1 };
            let expected = directions[expected_index as usize];
            assert_eq!(
                direction_after_plus(&h.transport.reports()),
                Some(expected),
                "{name} value={value}"
            );
        }
    }

    for (name, default) in [
        ("捕捉反查脚本.txt", 3),
        ("捕捉反查脚本 游走.txt", 3),
        ("玫瑰公园捕捉反查脚本.txt", 3),
        ("达克莱伊捕捉反查.txt", 2),
    ] {
        let text = fs::read_to_string(root.join(name)).unwrap();
        for value in 0..=30 {
            let bundle = ScriptBundle::standalone(name, &text);
            let base = FrozenScript::compile_for_slot(&bundle, "reverse").unwrap();
            let frozen = if value == 0 {
                base
            } else {
                base.with_save_layout(&[("_大师球位置", value)])
            };
            let h = Harness::new();
            let sleep = |duration, _: &arbiter::CancelToken| {
                h.now.advance_by(duration);
            };
            let ctx = h.context(&sleep);
            frozen.run(&ctx, None).unwrap();
            let expected = if value == 0 { default } else { value };
            assert_eq!(
                master_ball_rights(&h.transport.reports()),
                (expected - 1) as usize,
                "{name} value={value}"
            );
        }
    }
}
