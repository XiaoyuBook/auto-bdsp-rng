"""运行 EasyCon 原生解释器、串口编码和文字标签。"""
from base64 import b64encode
from contextlib import contextmanager
from dataclasses import asdict
from hashlib import sha256
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import cv2
import numpy as np

from auto_bdsp_rng.automation.easycon.native import EasyConScriptEngine
from auto_bdsp_rng.automation.easycon.native import device as ec
from auto_bdsp_rng.automation.easycon.native.image_labels import ImageLabel, ImageLabelCollection, SearchMethod
from auto_bdsp_rng.automation.easycon.native.runtime import _stick_xy
from auto_bdsp_rng.ui import main_window as mw

from extract_all import ASSETS, git
from math_vectors import SCRIPT_FILES

DEVICE = 'pyside6:src/auto_bdsp_rng/automation/easycon/native/device.py'
ENGINE = 'pyside6:src/auto_bdsp_rng/automation/easycon/native/engine.py'
LABELS = 'pyside6:src/auto_bdsp_rng/automation/easycon/native/image_labels.py'


class VirtualWire(ec.MemoryTransport):
    def __init__(self, port, baud, clock, accepts=True):
        self.clock = clock
        self.frames = []
        self.replies = []
        super().__init__(port, baud, handshake_success=accepts, reply_factory=self.reply)

    def reply(self, command):
        result = self._default_reply(command)
        self.replies.append([command.hex(), result.hex()])
        return result

    def write(self, data, **kwargs):
        result = super().write(data, **kwargs)
        self.frames.append([self.clock.now, bytes(data).hex()])
        return result


@contextmanager
def connected(clock, accept=115200):
    wires = []

    def create(port, baudrate):
        wire = VirtualWire(port, baudrate, clock, accepts=baudrate == accept)
        wires.append(wire)
        return wire

    device = ec.NintendoSwitchDevice(transport_factory=create, fallback_delay=0, report_interval=0)
    assert device.connect('synthetic')
    try:
        yield device, wires
    finally:
        device.disconnect(release=False)


def run_program(program, **kwargs):
    clock = SimpleNamespace(now=0)
    waits, trace, actions = [], [], []

    def wait(ms, _cancel=None):
        waits.append([clock.now, ms])
        clock.now += ms

    def mark(point):
        trace.append(dict(atMs=clock.now, line=point.location.line, action=point.action,
                          durationMs=point.duration_ms,
                          loops=[dict(line=loop.location.line, iteration=loop.iteration, total=loop.total)
                                 for loop in point.loops]))

    with connected(clock) as (device, wires):
        wire = wires[-1]
        wire.frames.clear()
        device.action_sink = actions.append
        with patch.object(ec, '_wait_cancelable', wait):
            result = program.run(gamepad=ec.NativeGamePadAdapter(device), waiter=wait, trace=mark, **kwargs)
        return dict(result=result, elapsedMs=clock.now, waits=waits, trace=trace,
                    reports=list(wire.frames), actions=actions)


def script_vectors(repo):
    engine = EasyConScriptEngine()
    scripts = []
    for name in SCRIPT_FILES:
        raw = git(repo, 'show', f'{ASSETS}:script/{name}')
        program = engine.compile(raw.decode('utf-8-sig'), source=name)
        result = run_program(program)
        scripts.append(dict(path=f'script/{name}', sha256=sha256(raw).hexdigest(), **result))
    assert scripts[-1]['actions'][0] == 'Down A'

    frame = np.zeros((12, 12, 3), dtype=np.uint8)
    patch_pixels = np.array([[25, 180, 0], [74, 45, 222], [140, 8, 90]], dtype=np.uint8)
    frame[4:7, 2:5, :] = patch_pixels[..., None]
    template = b64encode(cv2.imencode('.png', frame[4:7, 2:5])[1]).decode('ascii')
    methods = []
    for method in (0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12, 13):
        label = ImageLabel('image', Path('synthetic.IL'), SearchMethod(method), template, (0, 0, 12, 12), (2, 4, 3, 3))
        match = label.search(frame)
        methods.append(dict(method=method, **asdict(match), scriptValue=match.script_value))
    label = ImageLabel('文字', Path('synthetic.IL'), SearchMethod.TESSER_DETECT, '皮卡丘', (0, 0, 12, 12), (2, 4, 3, 3))
    recognized = label.search(frame, ocr_reader=lambda _: ('皮卡', 0.75))
    assert recognized.script_value == 50
    collection = ImageLabelCollection({'文字': label}, 1, 0, ())
    text_cases = []
    for threshold in (49, 50, 51):
        reads = []
        getters = collection.external_getters(lambda: reads.append(True) or frame, ocr_reader=lambda _: ('皮卡', 0.75))
        text = f'IF @文字 >= {threshold}\nA 100\nELSE\nB 100\nENDIF'
        result = run_program(engine.compile(text), external_getters=getters)
        text_cases.append(dict(threshold=threshold, text=text, frameReads=len(reads), **result))

    skipped_text = 'IF FALSE\n  $value = @文字\nENDIF\nX 100'
    reads = []
    skipped = run_program(engine.compile(skipped_text), external_getters={'文字': lambda: reads.append(True) or 0})
    assert not reads
    return dict(source=[ENGINE, DEVICE, LABELS, 'pyside6:tests/automation/test_easycon_pause.py'], scripts=scripts,
                imageLabels=dict(frameShape=list(frame.shape), frameBgrHex=frame.tobytes().hex(), templatePngBase64=template,
                                 targetRect=[2, 4, 3, 3], rangeRect=[0, 0, 12, 12], methods=methods),
                textLabel=dict(method=107, expectedText='皮卡丘', injectedText='皮卡', confidence=0.75,
                               result=asdict(recognized), scriptValue=recognized.script_value, cases=text_cases),
                scenarioD=dict(skipped=dict(text=skipped_text, videoRequests=len(reads), **skipped)))


def controller_vectors(gamepad):
    source = [DEVICE, 'pyside6:src/auto_bdsp_rng/ui/main_window.py',
              'electron-edge:desktop/tests/gamepad-notify.test.cjs', 'electron:desktop/src/automation-controller.cjs']
    clock = SimpleNamespace(now=0)
    attempts = []
    with connected(clock, accept=9600) as (device, wires):
        for wire in wires:
            attempts.append(dict(baud=wire.baudrate, firstWrite=wire.writes[0].hex(), reply=wire.replies[0][1] if wire.replies else ''))
        wire = wires[-1]
        wire.frames.clear()
        operations = []

        def op(action, *args):
            initial = len(wire.frames)
            result = getattr(device, action)(*args)
            operations.append(dict(action=action, args=args, packets=[row[1] for row in wire.frames[initial:]], result=result))

        op('press_buttons', 'A')
        op('press_buttons', 'HOME')
        op('press_buttons', 'UP_RIGHT')
        op('set_stick', 'LS', *_stick_xy(37))
        op('set_stick', 'RS', *_stick_xy(221))
        op('release_buttons', 'A')
        op('change_amiibo', 7)
        op('reset')
        replies = wire.replies[:]

    keep = []
    for total in (7, 20, 40, 64):
        calls = []
        panel = SimpleNamespace(request_capture_keep_awake=lambda done, count, duration_ms: calls.append(
            dict(blink=done, total=count, button=mw.CAPTURE_KEEP_AWAKE_BUTTON, durationMs=duration_ms)))
        harness = SimpleNamespace(easycon_tab=panel)
        harness.captureKeepAwakeRequested = SimpleNamespace(emit=lambda *args: mw.MainWindow._handle_capture_keep_awake_requested(harness, *args))
        callback = mw.MainWindow._wrap_capture_progress_with_keep_awake(harness, lambda *_: None)
        progress = [done for done in range(total + 1) for _ in range(2)]
        for done in progress:
            callback(done, total)
        keep.append(dict(total=total, progress=progress, writes=calls))

    for case in gamepad:
        report = ec.SwitchReport()
        packets = []
        for cmd, payload in case['commands']:
            if cmd == 'controller.release':
                report = ec.SwitchReport()
            elif payload['pressed']:
                ec.to_ec_key('HOME').down(report)
            else:
                ec.to_ec_key('HOME').up(report)
            packets.append(report.to_bytes().hex())
        case['switchReports'] = packets
    return dict(source=source, handshake=attempts, operations=operations, replies=replies,
                stickAnglesDegrees={'LS': 37, 'RS': 221}, keepalive=keep,
                electronKeepAliveDurationMs=50, aCore=gamepad)
