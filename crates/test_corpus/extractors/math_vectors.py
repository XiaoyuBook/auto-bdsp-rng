"""静态和 ID 正向生成、Delay 与旧配置。"""
from dataclasses import asdict, replace
from hashlib import sha256
import json
from pathlib import Path
import subprocess

from auto_bdsp_rng.automation.auto_rng.delay_profiles import DelayProfile, decode_delay_profiles, encode_delay_profiles
from auto_bdsp_rng.automation.auto_rng.delay_strategy import (
    DelaySampleRound, DelayStrategy, DelayStrategyConfig, estimate_delay, evaluate_delay_samples,
)
from auto_bdsp_rng.blink_detection import load_project_xs_config, save_project_xs_config
from auto_bdsp_rng.data import get_static_encounters
from auto_bdsp_rng.gen8_id import generate_ids
from auto_bdsp_rng.gen8_static import Lead, PersonalInfo8, Profile8, Shiny, StateFilter, StaticGenerator8, StaticTemplate8
from auto_bdsp_rng.rng_core import SeedPair64

from extract_all import ASSETS, git

SCRIPT_FILES = ('阿尔宙斯.txt', '冥王龙.txt', '御三家测种.txt', '御三家撞帧.txt', '取名.txt')


def math_vectors(electron, root):
    normal_seed = SeedPair64(1311768467139281697, 9756277977086449272)
    shiny_seed = SeedPair64(0xF60D851240A516EB, 0xF478CC49CA821A1)
    profile = Profile8('-', 'BDSP', tid=12345, sid=54321)
    static = []

    def generate(label, template, start, span, seed=normal_seed, shiny=None, limit=None):
        state_filter = StateFilter(shiny=255 if shiny is None else shiny)
        rows = StaticGenerator8(start, span, 0, Lead.NONE, template, profile, state_filter).generate(*seed.seeds)
        picked = rows if limit is None else rows[:limit]
        vectors = [asdict(row) for row in picked]
        assert vectors, label
        static.append(dict(name=label, template=asdict(template), seed=seed.format_seeds(), initialAdvances=start,
                           maxAdvances=span, shinyFilter=shiny, take=limit, rows=vectors))
        return vectors

    def encounter(species, category=None, match=lambda record: True):
        return next(record.template for record in get_static_encounters(category)
                    if record.template.species == species and match(record))

    rows = generate('starter_turtwig', encounter(387), 0, 9)
    for species in (390, 393):
        generate(f'starter_{species}', encounter(species), 0, 3)
    generate('normal_roamer', StaticTemplate8(481, roamer=True, iv_count=3, level=50, info=PersonalInfo8(255, 1)), 0, 2)
    shaymin = StaticTemplate8(492, iv_count=3, level=30, fateful=True, info=PersonalInfo8(255, 2))
    generate('stationary_square', shaymin, 14113, 0, shiny_seed, 2)
    generate('stationary_star', StaticTemplate8(483, iv_count=3, level=47), 0, 100000, shiny_seed, 1, limit=2)
    generate('stationary_normal', StaticTemplate8(487, iv_count=3, level=70), 0, 3, normal_seed, 0)
    for species in (144, 145, 146, 243, 244, 245, 377, 378, 379, 380, 381):
        template = encounter(species, match=lambda row: row.template.level == 70 and row.template.iv_count == 3)
        generate(f'ramanas_{species}', template, 100, 1)

    # 过滤器输入在静态结果上附测试能力值。像真实的 RPC 行一样传给旧版筛选。
    static_rows = [dict(row, stats=[20 + i, 11 + i, 10, 10, 10, 10]) for i, row in enumerate(rows)]
    groups = [
        dict(ivMin=[0, 15, 0, 0, 0, 0], statMin=[22, None, None, None, None, None],
             statMax=[26, None, None, None, None, None]),
        dict(statMin=[23, 15, None, None, None, None], statMax=[27, None, None, None, None, None]),
        dict(statMin=[99, None, None, None, None, None]),
    ]
    capture = subprocess.run(
        ['node', str(Path(__file__).with_name('electron_vectors.cjs')), str(electron), str(root / 'electron-edge')],
        input=json.dumps(dict(staticRows=static_rows, groups=groups, seed=normal_seed.format_seeds())),
        text=True, encoding='utf-8', capture_output=True, check=False,
    )
    if capture.returncode:
        raise RuntimeError(capture.stderr)
    el = json.loads(capture.stdout)
    assert el['filter']['filtered']['rows']
    id_seed = SeedPair64(0x1111111122222222, 0x3333333344444444)
    id_rows = [dict(asdict(row), displayTidText=f'{row.display_tid:06d}')
               for row in generate_ids(id_seed, max_advances=14)]
    assert id_rows[13]['displayTidText'] == '065781'
    samples = [DelaySampleRound(candidate, round_number=i + 1, excluded=(i == 6))
               for i, candidate in enumerate(((77,), (99,), (100,), (104, 106), (102,), (102,), (5,), (135,), ())) ]
    names = ('fixed', 'last', 'mode', 'median', 'rolling', 'ema', 'trimmed', 'dense')
    algorithms = []
    for name, strategy in zip(names, DelayStrategy, strict=True):
        for policy in ('weighted', 'ignore'):
            config = DelayStrategyConfig(strategy, 103, policy, 7, 0.4, 3)
            algorithms.append(dict(name=name, config=asdict(config), output=asdict(estimate_delay(config, samples)),
                                   statuses=[evaluation.status for evaluation in evaluate_delay_samples(config, samples)]))
    case = dict(source=['pyside6:src/auto_bdsp_rng/gen8_static/generator.py',
                        'pyside6:src/auto_bdsp_rng/gen8_id/generator.py',
                        'pyside6:src/auto_bdsp_rng/automation/auto_rng/delay_strategy.py',
                        'electron:desktop/iv-calculator.cjs', 'electron:desktop/src/hunt-search.cjs'],
                profile=asdict(profile), static=static,
                id=dict(seed=id_seed.format_seeds(), initialAdvances=0, maxAdvances=14, rows=id_rows),
                ramanasReverseRequests=el['reverseInputs'],
                multiFilter=dict(groups=groups, rows=static_rows, result=el['filter']),
                ivReverse=el['iv'], delay=dict(samples=[asdict(row) for row in samples], algorithms=algorithms))
    return case, el, samples


def config_vectors(legacy, electron, root, repo, samples):
    from PySide6.QtCore import QSettings
    xs = legacy / 'third_party/Project_Xs_CHN/configs/config_munchlax.json'
    good = load_project_xs_config(xs, blink_count=64)
    serialized = save_project_xs_config(good, xs.with_name('corpus-roundtrip.json'))
    obj = json.loads(serialized.read_text(encoding='utf-8'))
    # 临时绝对路径仅作为资源定位，结果用相对于固定 checkout 的路径。
    for key, value in obj.items():
        if isinstance(value, str):
            obj[key] = value.replace(str(legacy).replace('\\', '/'), '$PYSIDE6').replace(str(legacy), '$PYSIDE6')
    profiles = {
        493: DelayProfile(DelayStrategyConfig('median', 103, 'weighted', 7), samples, 12),
        487: DelayProfile(DelayStrategyConfig('last', 150), [replace(samples[1], round_number=3)], 4),
    }
    text = encode_delay_profiles(profiles)
    settings = QSettings(str(root / 'AutoRngPanel.ini'), QSettings.Format.IniFormat)
    settings.setValue('delay_profiles_json', text)
    settings.sync()
    assert settings.status() == QSettings.Status.NoError
    reread = QSettings(str(root / 'AutoRngPanel.ini'), QSettings.Format.IniFormat).value('delay_profiles_json')
    decoded = decode_delay_profiles(reread)
    broken = json.loads(text)
    broken['profiles']['493']['next_round_number'] = 'malformed'
    corrupt_decoded = decode_delay_profiles(broken)
    assert set(corrupt_decoded) == {487}
    formats = []
    originals = root / 'gb18030-originals'
    originals.mkdir()
    for name in SCRIPT_FILES:
        blob = git(repo, 'show', f'{ASSETS}:script/{name}')
        utf8 = blob.decode('utf-8-sig')
        crlf = utf8.replace('\r\n', '\n').replace('\n', '\r\n')
        encoded = crlf.encode('gb18030')
        assert encoded.decode('gb18030') == crlf
        (originals / name).write_bytes(encoded)
        formats.append(dict(path=f'script/{name}', originalSha256=sha256(blob).hexdigest(), originalBytes=len(blob),
                            originalCRLF=blob.count(b'\r\n'), originalLF=blob.count(b'\n'),
                            gb18030CRLF=dict(sha256=sha256(encoded).hexdigest(), bytes=len(encoded),
                                             crlf=encoded.count(b'\r\n'), hex=encoded.hex())))
    app_data = root / 'gb18030-app'
    subprocess.run(['node', '-e', '''
const fs = require('node:fs');
const { createStorage } = require(process.argv[1]);
const [existingRoot, userData] = process.argv.slice(2);
const storage = createStorage({ existingRoot, userData });
(async () => {
  for (const name of fs.readdirSync(existingRoot)) {
    const { text } = await storage.read(name);
    await storage.save(name, text);
  }
  await storage.close();
})().catch(error => { console.error(error); process.exitCode = 1; });
''', str(electron / 'desktop/script-storage.cjs'), str(originals), str(app_data)], check=True)
    for case in formats:
        saved = (app_data / 'script-overrides' / Path(case['path']).name).read_bytes()
        case['electronSavedSha256'] = sha256(saved).hexdigest()
        assert saved == bytes.fromhex(case['gb18030CRLF']['hex'])
    return dict(source=['electron:desktop/script-storage.cjs',
                        'pyside6:src/auto_bdsp_rng/automation/auto_rng/delay_profiles.py',
                        'pyside6:src/auto_bdsp_rng/ui/auto_rng_panel.py',
                        'Project_Xs:configs/config_munchlax.json', 'pyside6:src/auto_bdsp_rng/blink_detection/project_xs.py'],
                qsettings=dict(organization='auto-bdsp-rng', application='AutoRngPanel', key='delay_profiles_json',
                               payload=json.loads(text), corruptPayload=broken,
                               validSpecies=sorted(decoded), validSpeciesAfterCorruption=sorted(corrupt_decoded),
                               firstDelay={str(k): estimate_delay(v.config, v.samples).value for k, v in decoded.items()}),
                projectXs=dict(input=json.loads(xs.read_text(encoding='utf-8-sig')), saved=obj,
                               roi=good.capture.roi, threshold=good.capture.threshold, blinkCount=good.capture.blink_count),
                scriptEncodings=formats)
