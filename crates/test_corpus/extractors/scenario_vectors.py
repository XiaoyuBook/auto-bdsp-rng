"""回放归档工作流并补充迁移明确新增的屏幕校验契约。"""
from dataclasses import asdict, is_dataclass, replace
from importlib.util import module_from_spec, spec_from_file_location
import sys
from types import SimpleNamespace
from unittest.mock import patch

import numpy as np

from auto_bdsp_rng.automation.auto_rng.zoom_recovery import recover_zoom_overlay
from auto_bdsp_rng.automation.easycon.native import EasyConScriptEngine

from easycon_vectors import run_program


def load_test(legacy, name):
    path = legacy / 'tests/automation' / f'{name}.py'
    spec = spec_from_file_location(f'corpus_{name}', path)
    module = module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


def starter_vectors(legacy):
    harness = load_test(legacy, 'test_starter_flow')
    cases = []
    for species, delay, late in [(387, 40, None), (390, 40, None), (393, 40, None),
                                  (387, 40, 'first'), (387, 40, 'second')]:
        scripts, timings, cursor = [], [], []
        try:
            output, _, observations, _, seed = harness.run_flow(species, delay, late_zero=late,
                script_log=scripts, timing_log=timings, cursor_log=cursor)
        except harness.StarterTargetMissed as error:
            assert late is not None
            outcome = dict(status='missed', detail=str(error))
        else:
            assert late is None
            transitions = [entry for i, entry in enumerate(observations) if i == 0 or entry[0] != observations[i - 1][0]]
            outcome = dict(status='selected', result=asdict(output) if is_dataclass(output) else output,
                           stageTransitions=transitions)
        cases.append(dict(species=species, delay=delay, injectLatenessMs=200 if late else 0,
                          injectedAt=late, scripts=scripts, cursor=cursor,
                          timing=[asdict(row) if is_dataclass(row) else row for row in timings], **outcome))
    return cases


def hunt_vectors(legacy, root):
    harness = load_test(legacy, 'test_auto_rng_runner')
    reverse_cases = []
    for shiny in (0, 1, 2):
        delays, history, scripts = [], [], []
        scenario_dir = root / f'hunt-{shiny}'
        scenario_dir.mkdir()
        reverse_result = harness.ReverseLookupResult(candidates=(harness.FakeState(2000, shiny=shiny),), delays=(1452,))
        runner = harness._runner_ready_for_reverse_lookup(scenario_dir,
            reverse_lookup=lambda *_: reverse_result, recorded_rounds=delays, history=history)
        runner.config = replace(runner.config, loop_mode='infinite', loop_count=10)
        runner.services = replace(runner.services, run_script_text=lambda text, name: scripts.append([name, text]))
        runner._completed_loops = 1
        runner._last_shiny_interval = 2.3
        # 只走一次反查，下一轮设备准备不在这个离线输入之内。
        runner.run(max_steps=1)
        reverse_cases.append(dict(shiny=shiny, hitAdv=2000, inputDelays=[1452], loopMode='infinite',
            output=dict(phase=runner.progress.phase.value, log=runner.progress.log_message,
                        writtenDelayRounds=delays, history=history, scripts=scripts)))
    assert all(not case['output']['scripts'] for case in reverse_cases[1:])

    frames = ['zoom-1', 'zoom-2', 'clear-1', 'clear-2']
    reader, sleeps, zoom_scripts = iter(frames), [], []
    recovered = recover_zoom_overlay(lambda: next(reader), lambda text, name: zoom_scripts.append([text, name]),
        detect_overlay=lambda frame: frame.startswith('zoom'), sleep=sleeps.append)
    assert recovered and len(zoom_scripts) == 1
    engine = EasyConScriptEngine()
    zoom_output = run_program(engine.compile(zoom_scripts[0][0]))
    return dict(reverse=reverse_cases, zoom=dict(frames=frames, sleepsSec=sleeps, recovered=recovered,
        scripts=zoom_scripts, **zoom_output), starter=starter_vectors(legacy), panelOcr=panel_ocr_vectors(),
        shiny=shiny_vectors(harness, root))


def shiny_vectors(harness, root):
    # 保留归档单测的实际 Runner，捕获其输入配置及完成状态。
    real_runner = harness.AutoRngRunner
    records = []

    def create(config, *, services):
        events = []
        forward = services.run_hit_script_with_shiny_check

        def compare(text, name, threshold):
            decision = forward(text, name, threshold)
            events.append(dict(script=name, thresholdSec=threshold, intervalSec=decision.interval_seconds,
                               isShiny=decision.is_shiny))
            return decision

        instance = real_runner(config, services=replace(services, run_hit_script_with_shiny_check=compare))
        records.append((instance, events))
        return instance

    with patch.object(harness, 'AutoRngRunner', create):
        harness.test_runner_stops_after_hit_monitor_reports_shiny(root)
    runner, events = records[0]
    return dict(monitor=events, phase=runner.progress.phase.value,
                round=runner.progress.loop_index, log=runner.progress.log_message)


def panel_ocr_vectors():
    from auto_bdsp_rng.automation.auto_rng import pokemon_info_ocr as ocr
    from auto_bdsp_rng.automation.auto_rng.ocr_regions import OcrRegion, OcrRegionConfig
    from auto_bdsp_rng.ui import main_window as mw

    notes_text = ('自大的性格。', '2026年05月12日', '在花之乐园，',
                  '命中注定般地遇见了当时Lv.30的它。', '经常睡午觉。', '喜欢苦味。')
    notes = np.zeros((200, 100, 3), dtype=np.uint8)
    red_bands = [10, 110]
    for y in red_bands:
        notes[y:y + 12, :, :] = [0, 0, 210]
    note_rows = [dict(text=text, bbox=[[0, y], [100, y], [100, y + 12], [0, y + 12]], confidence=.99)
                 for y, text in zip(range(10, 111, 20), notes_text, strict=True)]
    nature, characteristic = ocr._extract_nature_and_characteristic(notes, note_rows)
    page_change = []
    fake_window = SimpleNamespace(_send_easycon_right=lambda **k: page_change.append(['RIGHT', k['log_details']]))
    with patch.object(mw, 'time', SimpleNamespace(sleep=lambda n: page_change.append(['sleepSec', n]))):
        mw.MainWindow._pause_ocr_and_turn_to_stats_page(fake_window)
    stats_cases = []
    stats_input = [('expanded', 1, ('HP 18/20', '攻击11', '防御10', '特攻11', '特防9', '速度11')),
                   ('digit_drop', 0, ('108', '6', '65', '74', '74', '9'))]
    for case, level, readings in stats_input:
        pixels = np.zeros((100, 200, 3), dtype=np.uint8)
        config = OcrRegionConfig()
        regions = {}
        for index, field in enumerate(('hp', 'attack', 'defense', 'sp_attack', 'sp_defense', 'speed')):
            coords = [20 + index * 20, 30, 10, 10]
            regions[field] = coords
            config.set(field, OcrRegion(*coords))
        calls = []

        def rows(_image, roi_bounds, **_kwargs):
            calls.append(tuple(roi_bounds))
            return [dict(text=readings[len(calls) - 1], bbox=None, confidence=0.99)]

        with patch.object(ocr, '_ocr_rows', rows):
            result = ocr.extract_pokemon_info(stats_image=pixels, ocr_regions=config,
                stats_region_expansion_level=level, allow_stats_page_fallback=False)
        stats_cases.append(dict(case=case, statsFrameShape=list(pixels.shape), regions=regions,
                                expansionLevel=level, ocrText=readings, roiCalls=calls, result=result))
    return dict(notes=dict(frameShape=list(notes.shape), backgroundBgr=[0, 0, 0], redBgr=[0, 0, 210],
                           redBandHeight=12, redBandStarts=red_bands, rows=note_rows,
                           nature=nature, characteristic=characteristic),
                pageChange=page_change, stats=stats_cases)


def pause_vector(legacy, root):
    from auto_bdsp_rng.automation.easycon.native.device import SwitchReport
    from auto_bdsp_rng.automation.easycon.native_backend import NativeEasyConBusyError
    harness = load_test(legacy, 'test_easycon_pause')
    text = 'PRINT "before"\n$n = 7\nA DOWN\nWAIT 400\nA UP\nPRINT $n'
    updated = text.replace('PRINT $n', '$n += 1\nPRINT $n')
    with harness.running_script(text, root) as (backend, thread, results):
        harness.pause_during_wait(backend, 4)
        snapshot = backend.execution_trace.snapshot()
        neutral = backend.get_report().to_bytes().hex()
        assert backend.get_report() == SwitchReport()
        try:
            backend.run_script_text('A 10')
        except NativeEasyConBusyError:
            retains_run_slot = True
        else:
            raise AssertionError('paused session lost its slot')
        assert backend.execution_trace.snapshot().point is snapshot.point
        backend.resume_script_text(updated)
        harness.until(lambda: backend.get_report().button != 0)
        resumed = backend.get_report().to_bytes().hex()
        thread.join(2)
        assert results and not thread.is_alive()
        return dict(script=text, editedScript=updated, pausedLine=snapshot.point.location.line,
                    pausedState=snapshot.state, retainsRunSlot=retains_run_slot, neutralReport=neutral,
                    resumedReport=resumed, finalReport=backend.get_report().to_bytes().hex(),
                    status=results[0].status.value, stdout=results[0].stdout)


def extract(legacy, root, el, scripts):
    return dict(source=['electron-edge:desktop/tests/tid-service.test.cjs',
                        'pyside6:tests/automation/test_auto_rng_runner.py',
                        'pyside6:tests/automation/test_zoom_recovery.py',
                        'pyside6:tests/automation/test_starter_flow.py',
                        'pyside6:src/auto_bdsp_rng/automation/auto_rng/pokemon_info_ocr.py',
                        'migration:docs/RUST_TAURI_ARCHITECTURE.md#4.13'],
                tidTiming=el['tid'], tidHistoryClear=el['historyClear'], namingFirstAction=scripts['scripts'][-1]['actions'][0],
                namingFirstReport=scripts['scripts'][-1]['reports'][0],
                hunt=hunt_vectors(legacy, root),
                tidScreenVerification=dict(evidence='migration_contract', targetDisplayTid='065781', cases=[
                    dict(enabled=False, read=None, expected='manualVerification', reads=0),
                    dict(enabled=True, read='065781', expected='verifiedHit', reads=1),
                    dict(enabled=True, read='065782', expected='reverseLookupThenMissPolicy', reads=1),
                    dict(enabled=True, read=None, expected='manualVerificationPreserveScene', reads=1),
                ]))
