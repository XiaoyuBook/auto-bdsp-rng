"""OpenCV 提供色彩和相关系数参考值，测试输入均由数字生成。"""
import cv2
import numpy as np


def extract():
    bgra = np.array([[[12, 34, 220, 255], [201, 131, 14, 7]],
                     [[20, 55, 99, 255], [244, 130, 50, 255]]], dtype=np.uint8)
    padded = np.full((2, 12), 0xEE, dtype=np.uint8)
    padded[:, :8] = bgra.reshape(2, 8)
    bgra_view = padded[:, :8].reshape(2, 2, 4)
    yuy2 = np.array([[[16, 128], [235, 128], [82, 90], [145, 240]],
                     [[42, 166], [70, 128], [98, 128], [199, 126]]], dtype=np.uint8)
    y = np.array([[16, 235, 82, 145], [40, 100, 120, 180]], dtype=np.uint8)
    uv = np.array([[[128, 128], [90, 240]]], dtype=np.uint8)
    frame_input = [
        (dict(format='BGRA', width=2, height=2, strides=[12], planesHex=[padded.tobytes().hex()]),
         cv2.cvtColor(bgra_view, cv2.COLOR_BGRA2RGB), [1, 0, 1, 2]),
        (dict(format='YUY2', width=4, height=2, strides=[8], planesHex=[yuy2.tobytes().hex()]),
         cv2.cvtColor(yuy2, cv2.COLOR_YUV2RGB_YUY2), [1, 0, 2, 2]),
        (dict(format='NV12', width=4, height=2, strides=[4, 4], planesHex=[y.tobytes().hex(), uv.tobytes().hex()]),
         cv2.cvtColorTwoPlane(y, uv, cv2.COLOR_YUV2RGB_NV12), [1, 0, 2, 2]),
    ]
    frames = []
    for raw, rgb, crop in frame_input:
        x, y0, w, h = crop
        roi = rgb[y0:y0 + h, x:x + w]
        frames.append(dict(**raw, cropXYWH=crop, rgb=rgb.tolist(), cropRgb=roi.tolist(),
                           gray8=cv2.cvtColor(roi, cv2.COLOR_RGB2GRAY).tolist(),
                           hsv=cv2.cvtColor(roi, cv2.COLOR_RGB2HSV).tolist()))

    template = np.array([[40, 80, 120], [50, 90, 130], [60, 100, 140]], dtype=np.uint8)
    scores = []
    for delta in (0, 48, 53, 60, 66, 75):
        target = template.copy()
        target[1, 1] += delta
        score = float(cv2.matchTemplate(target, template, cv2.TM_CCOEFF_NORMED)[0, 0])
        scores.append(dict(roi=target.tolist(), score=score, above090=score > 0.90, above085=score > 0.85))
    assert {case['above090'] for case in scores} == {True, False}
    assert {case['above085'] for case in scores} == {True, False}
    flat = np.full(template.shape, 123, dtype=np.uint8)
    return dict(source=['OpenCV:cvtColor', 'OpenCV:cvtColorTwoPlane', 'OpenCV:matchTemplate',
                        'pyside6:src/auto_bdsp_rng/blink_detection/project_xs.py',
                        'migration:docs/RUST_TAURI_ARCHITECTURE.md#4.5'],
                frames=frames, hueScale='OpenCV HSV8 H=0..179 S,V=0..255', ncc=dict(template=template.tolist(), cases=scores,
                lowTexture=dict(template=flat.tolist(), variance=float(flat.var()),
                                openCvRawScore=float(cv2.matchTemplate(template, flat, cv2.TM_CCOEFF_NORMED)[0, 0]),
                                migrationOutcome='reject')),
                duplicateGrayRoi=dict(inputs=[template.tolist(), template.tolist(), flat.tolist()],
                                      processed=[True, False, True], source='PySide6 pixel equality predicate'))
