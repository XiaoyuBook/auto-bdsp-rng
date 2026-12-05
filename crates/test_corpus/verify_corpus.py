#!/usr/bin/env python3
"""校验 JSON 文件清单、回放字段与跨文件契约。仅依赖 Python 标准库。"""
import argparse
from hashlib import sha256
import json
import math
from pathlib import Path
import re

ROOT = Path(__file__).resolve().parent


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def load(path):
    return json.loads(path.read_text(encoding='utf-8'))


def checked_shapes(doc, fields, name):
    require(doc.get('schemaVersion') == 1, f'{name}: schemaVersion')
    require(isinstance(doc.get('source'), list) and all(doc['source']), f'{name}: 缺来源')
    for field in fields:
        require(field in doc and bool(doc[field]), f'{name}: 缺少非空字段 {field}')


def validate(data):
    forty = data['rng/blink_40_seed.json']
    munch = data['rng/blink_64_munchlax.json']
    for doc, count in ((forty, 40), (munch, 64)):
        require(doc['count'] == count and len(doc['observation']['intervals']) == count, '眨眼数')
        require(len(doc['progress']) == count and len(doc['frameScores']) >= count, '帧及进度')
        require(len(doc['recoveredState']) == 4 and all(re.fullmatch('[0-9A-F]{8}', x) for x in doc['recoveredState']), '状态字')
    require(set(forty['observation']['blinks']) == {0, 1}, '单眨和双眨')
    require(len(munch['counter']['estimates']) >= 4 and len(munch['counter']['ticks']) >= 4, '估时和推进')

    correction = data['rng/blink_reidentify.json']['cases']
    require([len(case['observation']['intervals']) for case in correction] == [7, 20, 7], '校正样本数量')
    require(all(case['attempts'][-1]['outcome'] == 'match' for case in correction), '校正命中')
    edge = correction[-1]['attempts']
    require([attempt['outcome'] for attempt in edge] == ['miss', 'match'], '校正提示回退')
    require(edge[-1]['advances'] == 1_000_000 and edge[-1]['bounds'] == [0, 1_000_001], '校正百万帧边界')

    for case in data['actions/first_blink_entry_diff.json']['cases']:
        observed = case['observations']
        expected = case['firstBlinkSec'] > 1.0
        for source in ('hunt_seed_script', 'hunt_direct_capture', 'hunt_reidentify', 'auto_tid'):
            require((observed[source]['progress'][0][0] == case['firstBlinkSec']) is expected, f'{source}: 首眨边界')
        for source in ('configuration_test', 'manual_seed'):
            require(observed[source]['progress'][0][0] == case['firstBlinkSec'], f'{source}: 保留首眨')

    ctrl = data['controller/easycon_protocol_and_keepalive.json']
    require([row['baud'] for row in ctrl['handshake']] == [115200, 9600], '波特率回退')
    require(ctrl['handshake'][-1]['reply'] == '80', '握手回执')
    for row in ctrl['keepalive']:
        require([call['blink'] for call in row['writes']] == list(range(10, row['total'], 10)), '保活次数')
        require(all(call['durationMs'] == 100 for call in row['writes']), '保活时长')
    require([len(case['switchReports']) for case in ctrl['aCore']] == [4, 2], '手柄边沿和接管')

    rng = data['rng/pokefinder_vectors.json']
    require(len(rng['static']) >= 9 and all(case['rows'] for case in rng['static']), '静态向量')
    require({case['rows'][0]['shiny'] for case in rng['static']} == {0, 1, 2}, '普通星闪方闪')
    require(any(row['displayTidText'] == '065781' for row in rng['id']['rows']), '前导零')
    require(any(len(row['matchedGroups']) > 1 for row in rng['multiFilter']['result']['filtered']['rows']), '多组交集')
    algorithms = {case['name'] for case in rng['delay']['algorithms']}
    require(algorithms == {'fixed', 'last', 'mode', 'median', 'rolling', 'ema', 'trimmed', 'dense'}, 'Delay 算法')
    require(len(rng['ivReverse']) >= 3 and all(row['rows'] for row in rng['ivReverse']), 'IV 反推')

    ecs = data['scripts/ecs_and_il_vectors.json']
    require(len(ecs['scripts']) == 5 and all(row['reports'] and row['trace'] and row['waits'] for row in ecs['scripts']), '脚本轨迹')
    require(ecs['scripts'][-1]['path'].endswith('取名.txt') and ecs['scripts'][-1]['actions'][0] == 'Down A', '取名首条报文')
    methods = {row['method']: row for row in ecs['imageLabels']['methods']}
    require(set(methods) == {*range(10), 11, 12, 13}, '图像标签方法')
    require(all(methods[i]['location'] == [-1, -1] and methods[i]['scriptValue'] == 0 for i in (6, 7, 8, 9, 13)), '图像标签失败哨兵')
    require(ecs['textLabel']['scriptValue'] == 50 and all(row['actions'] for row in ecs['textLabel']['cases']), '文字标签结果')
    require(ecs['scenarioD']['skipped']['videoRequests'] == 0 and ecs['scenarioD']['waitHotEdit']['retainsRunSlot'], '暂停热改和懒视觉')

    config = data['config/legacy_config_and_delay_qsettings.json']
    require(config['qsettings']['validSpeciesAfterCorruption'] == [487], 'QSettings 按物种隔离')
    require(set(config['qsettings']['firstDelay']) == {'487', '493'}, '首次 Delay')
    for vector in config['scriptEncodings']:
        encoded = vector['gb18030CRLF']
        raw = bytes.fromhex(encoded['hex'])
        require(len(raw) == encoded['bytes'] and sha256(raw).hexdigest() == encoded['sha256'], f"{vector['path']}: GB18030 字节")
        require(raw.decode('gb18030').count('\r\n') == encoded['crlf'] > 0, f"{vector['path']}: CRLF")

    scenarios = data['scenarios/tid_and_hunt_golden.json']
    require([case['namingStarts'] for case in scenarios['tidTiming']] == [1, 0, 0, 0, 0], 'TID 四种迟到')
    require(scenarios['tidHistoryClear']['afterClear'] == {'oldRoundRows': 0, 'activeRoundRows': 14, 'manualRows': 7}, '历史清理作用域')
    require(scenarios['hunt']['shiny']['monitor'][0]['isShiny'], '判闪停机')
    panel = scenarios['hunt']['panelOcr']
    require(panel['notes']['nature'] and panel['notes']['characteristic'] and panel['pageChange'][1][0] == 'RIGHT', '双页红字与翻页')
    require(panel['stats'][0]['result']['stats'] and panel['stats'][1]['result']['stats'] is None, '能力值扩框和掉位拦截')
    require(scenarios['namingFirstReport'] == ecs['scripts'][-1]['reports'][0], '取名共用首报文')
    require(all(not case['output']['scripts'] for case in scenarios['hunt']['reverse'] if case['shiny']), '反查唯一闪')
    require([case['status'] for case in scenarios['hunt']['starter']] == ['selected'] * 3 + ['missed'] * 2, '御三家定拍')
    require(scenarios['hunt']['zoom']['actions'] == ['Down HOME', 'Up HOME'] * 2, '缩放退出 HOME 双按')

    vision = data['vision/pixel_and_ncc_vectors.json']
    require({row['format'] for row in vision['frames']} == {'BGRA', 'YUY2', 'NV12'}, '像素格式')
    for case in vision['frames']:
        require(all(case[key] for key in ('rgb', 'cropRgb', 'gray8', 'hsv', 'planesHex')), '像素裁剪和转换结果')
        require(case['strides'][0] * case['height'] == len(bytes.fromhex(case['planesHex'][0])), '首平面步幅')
    for threshold in ('above090', 'above085'):
        require({case[threshold] for case in vision['ncc']['cases']} == {True, False}, 'NCC 阈值两侧')
    require(all(math.isfinite(row['score']) for row in vision['ncc']['cases']), 'NCC 有限值')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--corpus', type=Path, default=ROOT)
    parser.add_argument('--against', type=Path, help='可选，与另一轮提取结果逐字节比较')
    args = parser.parse_args()
    manifest = load(ROOT / 'MANIFEST.json')
    data = {}
    for entry in manifest['vectors']:
        name = entry['path']
        path = args.corpus / name
        data[name] = load(path)
        checked_shapes(data[name], entry['required'], name)
        if args.against is not None:
            require(path.read_bytes() == (args.against / name).read_bytes(), f'{name}: 重跑结果变化')
        print(f'checked {name}')
    validate(data)
    print(f'OK: {len(data)} corpus files, structure and cross-file invariants verified')


if __name__ == '__main__':
    main()
