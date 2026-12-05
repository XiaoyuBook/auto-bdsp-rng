"""组装各领域向量。"""
from easycon_vectors import controller_vectors, script_vectors
from math_vectors import config_vectors, math_vectors
from vision_vectors import extract as vision_vectors
from scenario_vectors import extract as scenario_vectors, pause_vector


def extract(legacy, electron, root, repo):
    math, el, samples = math_vectors(electron, root)
    scripts = script_vectors(repo)
    scripts['scenarioD']['waitHotEdit'] = pause_vector(legacy, root)
    return {
        'rng/pokefinder_vectors.json': math,
        'config/legacy_config_and_delay_qsettings.json': config_vectors(legacy, electron, root, repo, samples),
        'scripts/ecs_and_il_vectors.json': scripts,
        'controller/easycon_protocol_and_keepalive.json': controller_vectors(el['gamepad']),
        'vision/pixel_and_ncc_vectors.json': vision_vectors(),
        'scenarios/tid_and_hunt_golden.json': scenario_vectors(legacy, root, el, scripts),
    }
