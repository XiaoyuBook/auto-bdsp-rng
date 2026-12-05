"""调用归档测种适配器，注入时间和视觉评分。"""
from contextlib import redirect_stdout
from dataclasses import asdict
import io
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import cv2
import numpy as np
import rngtool
from xorshift import Xorshift

from auto_bdsp_rng.automation.auto_tid_rng import ProjectXsMunchlaxAdvanceCounter
from auto_bdsp_rng.blink_detection import project_xs as px
from auto_bdsp_rng.rng_core import SeedState32

SEED = (0x12345678, 0x9ABCDEF0, 0x11111111, 0x22222222)
SOURCE = 'pyside6:src/auto_bdsp_rng/blink_detection/project_xs.py'


def replay_scores(scores, count, *, discard=None, pokemon=False):
    # 帧为 2×2 单色标签，采用实际 cvtColor 和重复帧检测。
    # 匹配分数直接从输入注入，NCC 像素向量在 vision 下单独测试。
    clock = SimpleNamespace(now=0.0, score=0.0)
    rows = iter(enumerate(scores))
    eye = np.array([[0, 20], [80, 100]], dtype=np.uint8)

    def read():
        frame_no, (clock.now, clock.score) = next(rows)
        return True, np.full((2, 2, 3), frame_no % 256, dtype=np.uint8)

    cv = SimpleNamespace(**vars(cv2))
    cv.matchTemplate = lambda *_: np.array([[clock.score]], np.float64)
    cv.minMaxLoc = lambda _: (clock.score, clock.score, (0, 0), (0, 0))
    config = px.BlinkCaptureConfig(Path('eye.png'), (0, 0, 2, 2), blink_count=count)
    progress = []
    method = px._tracking_poke_blink_controlled if pokemon else px._tracking_blink_controlled
    with patch.object(px, 'time', SimpleNamespace(perf_counter=lambda: clock.now)), \
            patch.object(px, '_load_cv2', lambda: cv), \
            patch.object(px, '_open_capture_source', lambda *a, **k: SimpleNamespace(read=read)):
        output = method(eye, config, show_window=False, should_stop=None, frame_callback=None,
                        progress_callback=lambda done, total: progress.append([clock.now, done, total]),
                        discard_first_blink_within_seconds=discard)
    return output, progress


def score_rows(events):
    rows = [[0.0, 0.99]]
    for at, double in events:
        rows.append([at, 0.7])
        if double:
            rows.append([at + 0.32, 0.7])
        rows.append([at + 0.71, 0.99])
    return rows


def player_case():
    rng = Xorshift(*SEED)
    events = []
    advance = 0
    while len(events) < 40:
        before = tuple(map(int, rng.get_state()))
        value = rng.next()
        advance += 1
        if value & 0b1110 == 0:
            events.append([2.0 + advance * 1.017, int(value & 1)])
    scores = score_rows(events)
    (types, intervals, offset), progress = replay_scores(scores, 40)
    obs = px.BlinkObservation.from_sequences(types, intervals, offset)
    with redirect_stdout(io.StringIO()):
        recovered = px.recover_seed_from_observation(obs)
    assert tuple(types) == tuple(double for _, double in events)
    # 归档以最后一次眨眼对应调用之前的状态定位。
    assert recovered.state.words == before
    return dict(source=[SOURCE, 'Project_Xs:src/rngtool.py#recov'], threshold=0.9, count=40,
                clockStartSec=0.0, frameScoreColumns=['timestampSec', 'score'], frameScores=scores,
                observation=asdict(obs), recoveredState=recovered.state.format_words(), progress=progress)


def munchlax_case():
    rng = Xorshift(*SEED)
    timestamp = 2.0
    events = [[timestamp, 0]]
    for _ in range(63):
        timestamp += rngtool.randrange(rng.next(), 100, 370) / 30 - 0.048
        events.append([timestamp, 0])
    scores = score_rows(events)
    measured, progress = replay_scores(scores, 64, discard=1.0, pokemon=True)
    obs = px.PokemonBlinkObservation.from_sequence(measured)
    result = px.recover_tidsid_seed_from_observation(obs)
    assert result.state.words == tuple(map(int, rng.get_state()))
    counter = ProjectXsMunchlaxAdvanceCounter()
    counter.reset(seed=result.state, current_advances=12, now=100.0)
    estimates = [[target, counter.estimate_target_at(target)] for target in (12, 13, 16, 19, 100013)]
    ticks = []
    for now in (100.0, estimates[1][1], estimates[2][1] + 0.15, estimates[3][1] + 0.02):
        ticks.append(dict(nowSec=now, advanced=counter.advance_to(now),
                          currentAdvances=counter.current_advances,
                          nextTickAtSec=counter.next_tick_at, lastTickAtSec=counter.last_tick_at,
                          lastTickLagSec=counter.last_tick_lag_seconds, maxTickLagSec=counter.max_tick_lag_seconds))
    return dict(source=[SOURCE, 'Project_Xs:src/rngtool.py#recov_by_munchlax',
                        'pyside6:src/auto_bdsp_rng/automation/auto_tid_rng.py#ProjectXsMunchlaxAdvanceCounter'],
                count=64, threshold=0.9, clockStartSec=0.0, frameScoreColumns=['timestampSec', 'score'],
                frameScores=scores, observation=asdict(obs), recoveredState=result.state.format_words(),
                progress=progress, counter=dict(startSec=100.0, startAdvances=12, estimates=estimates, ticks=ticks))


def first_blink_cases(legacy):
    # 从归档入口核查参数来源。检测和求解器之间以观察值为边界。
    main = (legacy / 'src/auto_bdsp_rng/ui/main_window.py').read_text(encoding='utf-8')
    assert 'AUTO_CAPTURE_WARMUP_DISCARD_SECONDS = 1.0' in main
    assert main.count('discard_first_blink_within_seconds=AUTO_CAPTURE_WARMUP_DISCARD_SECONDS') >= 4
    cases = []
    for first in (0.5, 1.0, 1.01):
        scores = score_rows([(first, 1), (3.252, 0), (6.303, 1), (11.388, 0)])
        observed = {}
        for names, discard, pokemon in (
            (('configuration_test', 'manual_seed'), None, False),
            (('hunt_seed_script', 'hunt_direct_capture', 'hunt_reidentify'), 1.0, False),
            (('auto_tid',), 1.0, True),
        ):
            result, progress = replay_scores(scores, 3, discard=discard, pokemon=pokemon)
            value = dict(intervals=result, progress=progress) if pokemon else dict(
                blinks=result[0], intervals=result[1], offsetTimeSec=result[2], progress=progress)
            for name in names:
                observed[name] = value
        cases.append(dict(firstBlinkSec=first, frameScores=scores, observations=observed))
    return dict(source=[SOURCE, 'pyside6:src/auto_bdsp_rng/ui/main_window.py',
                        'pyside6:tests/test_seed_entry_consistency.py'],
                threshold=0.9, warmupDiscardSeconds=1.0, count=3,
                frameScoreColumns=['timestampSec', 'score'], cases=cases)


def reidentify_cases():
    def blink_positions(start, size, state=SEED):
        rng = Xorshift(*state)
        rng.advance(start)
        return [index for index in range(start, start + size) if rng.next() & 0b1110 == 0]

    def observation(positions, *, noise=None):
        gaps = [b - a for a, b in zip(positions, positions[1:])]
        if noise is not None:
            gaps[noise] -= 1
        return px.BlinkObservation.from_sequences([0] * len(positions), [0, *gaps], 0.0)

    def search(seed, obs, bounds, noisy=False):
        fn = px.reidentify_seed_from_observation_noisy if noisy else px.reidentify_seed_from_observation
        try:
            with redirect_stdout(io.StringIO()):
                result = fn(seed, obs, search_min=bounds[0], search_max=bounds[1])
        except px.ProjectXsIntegrationError as error:
            # Python 旧版在无匹配时将 None 拆包并包装为校正失败。
            if isinstance(error, px.ProjectXsSeedRecoveryError) or isinstance(error.__cause__, TypeError):
                return dict(bounds=bounds, outcome='miss', legacyException=type(error).__name__)
            raise
        return dict(bounds=bounds, outcome='match', advances=result.advances, state=result.state.format_words())

    seed = SeedState32(*SEED)
    positions = blink_positions(1200, 1000)
    ordinary = observation(positions[:7])
    # 注入一次非玩家推进，观测时钟中不计入该次 RNG 调用。
    noisy_pos = positions[:20]
    skip = next(index for index, (a, b) in enumerate(zip(noisy_pos, noisy_pos[1:])) if b - a > 2)
    noisy = observation(noisy_pos, noise=skip)
    # 前移基准种子，使采样图案的第七眨正好位于排他上界之前一帧。
    raw = blink_positions(1000000, 1000)[:7]
    shifted = Xorshift(*SEED)
    shifted.advance(raw[-1] - 1000000)
    edge_seed = SeedState32(*map(int, shifted.get_state()))
    edge = observation(raw)
    attempts = [search(edge_seed, edge, [20000, 50000]), search(edge_seed, edge, [0, 1000001])]
    assert [row['outcome'] for row in attempts] == ['miss', 'match'] and attempts[-1]['advances'] == 1000000, (raw, attempts)
    return dict(source=[SOURCE, 'Project_Xs:src/rngtool.py#reidentiy_by_intervals',
                        'Project_Xs:src/rngtool.py#reidentiy_by_intervals_noisy',
                        'pyside6:src/auto_bdsp_rng/ui/main_window.py#L9482'], cases=[
        dict(name='normal_7', seed=seed.format_words(), observation=asdict(ordinary),
             searchMaxMeaning='exclusive_upper_bound', attempts=[search(seed, ordinary, [1100, 2000])]),
        dict(name='one_pokemon_noise_20', seed=seed.format_words(), observation=asdict(noisy),
             injectedNoiseGapIndex=skip, searchMaxMeaning='window_length',
             attempts=[search(seed, noisy, [1100, 1050], noisy=True)]),
        dict(name='hint_miss_at_inclusive_limit', seed=edge_seed.format_words(), observation=asdict(edge),
             hint=30000, searchMaxMeaning='exclusive_upper_bound', attempts=attempts)])


def extract(legacy):
    return {
        'rng/blink_40_seed.json': player_case(),
        'rng/blink_64_munchlax.json': munchlax_case(),
        'rng/blink_reidentify.json': reidentify_cases(),
        'actions/first_blink_entry_diff.json': first_blink_cases(legacy),
    }
