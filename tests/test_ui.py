from __future__ import annotations

from auto_bdsp_rng.log_events import LogMessage

import threading
import time
from dataclasses import replace
from datetime import datetime
from pathlib import Path
from types import SimpleNamespace

import pytest
import numpy as np

pytest.importorskip("PySide6")

from auto_bdsp_rng.blink_detection import (
    BlinkCaptureConfig,
    BlinkObservation,
    ProjectXsIntegrationError,
    ProjectXsReidentifyResult,
    ProjectXsTrackingConfig,
    SeedState32,
)
from PySide6.QtCore import QPoint, QPointF, QSettings, QSize, QThread, QTimer, Qt
from PySide6.QtGui import QPaintEvent, QPixmap, QWheelEvent
from PySide6.QtTest import QTest
from PySide6.QtWidgets import QAbstractItemView, QAbstractSpinBox, QApplication, QFileDialog, QGridLayout, QGroupBox, QLabel, QMessageBox, QPushButton, QSizePolicy, QTableWidget, QWidget

from auto_bdsp_rng.automation.auto_rng import AutoRngConfig, AutoRngPhase, AutoRngProgress, AutoRngSeedResult, AutoRngTarget
from auto_bdsp_rng.automation.auto_rng.dialog_timing import DialogTimingResult
from auto_bdsp_rng.automation.auto_rng.ocr_regions import OcrRegion, OcrRegionConfig
from auto_bdsp_rng.automation.auto_rng.runner import AutoRngRunner
from auto_bdsp_rng.automation.auto_tid_rng import AutoTidRngConfig, ProjectXsMunchlaxAdvanceCounter
from auto_bdsp_rng.automation.easycon import EasyConConfig, EasyConInstallation, EasyConRunResult, EasyConStatus
from auto_bdsp_rng.gen8_static import State8, StateFilter
from auto_bdsp_rng.rng_core import BDSPXorshift, SeedPair64
from auto_bdsp_rng.ui import MainWindow
import auto_bdsp_rng.ui.main_window as main_window_module
import auto_bdsp_rng.ui.auto_rng_panel as auto_rng_panel_module
import auto_bdsp_rng.ui.auto_tid_rng_panel as auto_tid_rng_panel_module
import auto_bdsp_rng.ui.easycon_panel as easycon_panel_module
import auto_bdsp_rng.ui.ocr_settings_dialog as ocr_settings_dialog_module
import auto_bdsp_rng.ui.tid_ocr_dialog as tid_ocr_dialog_module
from auto_bdsp_rng.automation.auto_rng.runner import _NATURE_MAP
from auto_bdsp_rng.ui.main_window import (
    NATURES_ZH,
    PictureInPicturePreview,
    _draw_easycon_search_overlay,
    _normalize_iv_ranges,
    _reverse_lookup_search_span,
    _reverse_species_label,
)
from auto_bdsp_rng.ui.auto_rng_panel import AutoRngPanel, AutoRngWorker
from auto_bdsp_rng.ui.check_box import CheckmarkCheckBox
from auto_bdsp_rng.ui.history_panel import HistoryPanel
from auto_bdsp_rng.ui.spin_box import ChevronDoubleSpinBox
from tests.ui_wait import close_all_widgets, close_widget, wait_search, wait_until


@pytest.fixture(autouse=True)
def isolated_ui_qsettings(monkeypatch, tmp_path: Path):
    isolation_root = (tmp_path / ".ui-isolation").resolve()
    isolation_root.mkdir()
    applications = {
        "MainWindowProfile": "main-window.ini",
        "AutoRngPanel": "auto-rng.ini",
        "AutoTidRngPanel": "auto-tid-rng.ini",
        "OcrSettings": "ocr.ini",
        "AutoTidRngOcr": "tid-ocr.ini",
    }
    settings = {
        application: QSettings(
            str((isolation_root / filename).resolve()),
            QSettings.Format.IniFormat,
        )
        for application, filename in applications.items()
    }
    for value in settings.values():
        value.clear()

    def router(application: str):
        def create(organization: str, requested_application: str) -> QSettings:
            assert (organization, requested_application) == (
                "auto-bdsp-rng",
                application,
            )
            return settings[application]

        return create

    monkeypatch.setattr(main_window_module, "QSettings", router("MainWindowProfile"))
    monkeypatch.setattr(auto_rng_panel_module, "QSettings", router("AutoRngPanel"))
    monkeypatch.setattr(
        auto_tid_rng_panel_module,
        "QSettings",
        router("AutoTidRngPanel"),
    )
    monkeypatch.setattr(
        ocr_settings_dialog_module,
        "QSettings",
        router("OcrSettings"),
    )
    monkeypatch.setattr(
        tid_ocr_dialog_module,
        "QSettings",
        router("AutoTidRngOcr"),
    )
    isolated_script_dir = isolation_root / "easycon-script"
    isolated_script_dir.mkdir()
    isolated_easycon_config = (isolation_root / "easycon.json").resolve()
    monkeypatch.setattr(easycon_panel_module, "SCRIPT_DIR", isolated_script_dir)
    monkeypatch.setattr(easycon_panel_module, "load_config", lambda: EasyConConfig())
    monkeypatch.setattr(
        easycon_panel_module,
        "save_config",
        lambda _config: isolated_easycon_config,
    )
    monkeypatch.setattr(main_window_module, "should_show_startup_notice", lambda: False)

    yield settings

    resolved_paths = set()
    for value in settings.values():
        value.sync()
        path = Path(value.fileName()).resolve()
        assert value.format() == QSettings.Format.IniFormat
        assert value.status() == QSettings.Status.NoError
        assert path.is_relative_to(isolation_root)
        resolved_paths.add(path)
    assert len(resolved_paths) == len(settings)


@pytest.fixture
def app(monkeypatch):
    monkeypatch.setenv("QT_QPA_PLATFORM", "offscreen")
    monkeypatch.setattr(MainWindow, "_start_ocr_warmup", lambda self: None)
    application = QApplication.instance() or QApplication([])
    yield application
    close_all_widgets(application)


def _wait_video_cleanup(window: MainWindow) -> None:
    wait_until(
        lambda: window._capture_broker_start_thread is None
        and window._capture_broker_stop_thread is None
        and window._preview_thread is None
        and not window._preview_cleanup_threads
    )


def _wait_preview_frame(window: MainWindow, expected: object) -> None:
    def presented() -> bool:
        window._update_preview_frame()
        return window._latest_preview_frame is expected

    wait_until(presented)


def _set_bdsp_seed(window: MainWindow) -> None:
    window.bdsp_seed64_inputs[0].setText("123456789ABCDEF0")
    window.bdsp_seed64_inputs[1].setText("1111111122222222")


def test_main_window_startup_webview_and_help_share_the_same_dialog(app, tmp_path, monkeypatch):
    from auto_bdsp_rng import app_settings
    from auto_bdsp_rng.ui.startup_dialog import StartupNoticeDialog
    from tests.test_startup_webview import evaluate, wait_until

    monkeypatch.setattr(app_settings, "SETTINGS_PATH", tmp_path / "welcome.json")
    legacy = {"experience_level": "beginner", "rng_mode": "guided",
              "guide_progress": {"version": 1, "session_id": "old-session",
                                 "step": "target_selection", "status": "in_progress"}}
    app_settings.save_settings(legacy)
    monkeypatch.setattr(main_window_module, "should_show_startup_notice", app_settings.should_show_startup_notice)
    window = MainWindow()
    window.show()
    wait_until(lambda: getattr(window, "_startup_notice_dialog", None) is not None)
    first = window._startup_notice_dialog
    wait_until(lambda: first.ready)
    window.tabs.setCurrentWidget(window.project_xs_tab)
    assert isinstance(first, StartupNoticeDialog)
    window.show_startup_choice()
    assert window._startup_notice_dialog is first
    evaluate(first, "document.querySelector('.start').click()")
    wait_until(lambda: window._startup_notice_dialog is None)
    assert not hasattr(window, "guide_controller")
    assert not hasattr(window, "guide_button")
    assert window.tabs.currentWidget() is window.project_xs_tab
    assert app_settings.load_settings() == dict(legacy, startup_notice_acknowledged=True)
    window._maybe_show_startup_notice()
    assert window._startup_notice_dialog is None
    window.startup_choice_action.trigger()
    wait_until(lambda: window._startup_notice_dialog is not None)
    second = window._startup_notice_dialog
    wait_until(lambda: second.ready)
    second.reject()
    wait_until(lambda: window._startup_notice_dialog is None)
    assert app_settings.load_settings() == dict(legacy, startup_notice_acknowledged=True)


@pytest.mark.parametrize("video_connected", [True, False])
def test_dev_mock_devices_are_available_and_connect_without_hardware(app, tmp_path, monkeypatch, video_connected):
    from auto_bdsp_rng import app_settings

    monkeypatch.setattr(app_settings, "SETTINGS_PATH", tmp_path / "mock-devices.json")
    monkeypatch.setattr(main_window_module, "_enumerate_capture_devices", lambda _api: [])
    window = MainWindow(dev_mock_devices=True)
    window.show()
    app.processEvents()
    wait_until(lambda: window._capture_device_enumeration_thread is None)
    video_index = window.capture_device_combo.findData("mock_video")
    port_index = window.easycon_tab.port_combo.findData("mock")
    assert video_index >= 0 and port_index >= 0
    window.capture_device_combo.setCurrentIndex(video_index)
    assert window.connect_video_source() and window._video_source_connected
    assert window._latest_preview_frame.shape == (720, 1280, 3)
    assert not window.preview_label.pixmap().isNull()
    window.start_roi_selection()
    assert window._selection_mode == "roi" and window.preview_label.selection_enabled()
    window._cancel_preview_selection()
    window.easycon_tab.port_combo.setCurrentIndex(port_index)
    from tests.test_easycon_panel import connect_native, disconnect_native
    connect_native(window.easycon_tab)
    assert window.easycon_tab._native_is_connected()
    # Exercise the development entry points, not a separately injected frame client.
    def unexpected_broker():
        raise AssertionError("Mock 视频源不应连接真实 Broker")
    monkeypatch.setattr(window, "_new_broker_client", unexpected_broker)
    client = window._new_easycon_frame_client()
    frame = client.read_array()
    assert frame.shape == (720, 1280, 3)
    frame[:] = 0
    assert np.any(client.read_array() != 0)
    if not video_connected:
        window.disconnect_video_source(force=True)
        assert not window._video_source_connected
    script = tmp_path / "mock-run.ecs"
    script.write_text("A 10\nWAIT 400\n", encoding="utf-8")
    panel = window.easycon_tab
    panel.load_script(script)
    assert panel.run_button.isEnabled()
    panel.run_button.click()
    deadline = time.monotonic() + 3
    while panel.editor.execution_line != 2 and time.monotonic() < deadline:
        QTest.qWait(20)
    assert panel.editor.execution_line == 2
    while panel.native_run_thread is not None and time.monotonic() < deadline:
        QTest.qWait(20)
    assert panel.native_run_thread is None
    panel.execution.poll()
    assert panel.execution.snapshot.state == "completed"
    assert panel.editor.execution_line == 2
    disconnect_native(window.easycon_tab)
    window.disconnect_video_source(force=True)
    with pytest.raises(RuntimeError, match="Mock"):
        client.read_array()
    assert window._mock_video_frame is None
    window.connect_video_source()
    with pytest.raises(RuntimeError, match="Mock"):
        client.read_array()
    replacement = window._new_easycon_frame_client()
    assert replacement.read_array().shape == (720, 1280, 3)
    replacement.close()
    with pytest.raises(RuntimeError, match="Mock"):
        replacement.read_array()
    window.disconnect_video_source(force=True)
    real_client = object()
    monkeypatch.setattr(window, "_new_broker_client", lambda: real_client)
    assert window._new_easycon_frame_client() is real_client
    close_widget(window)
    assert window._close_accepted and window._static_search._closed
    assert window.easycon_tab._shutdown_complete
    assert window.easycon_tab._native_lifecycle_thread is None
    assert window._capture_device_enumeration_thread is None
    assert not window._video_source_connected and window._mock_video_frame is None






def _auto_rng_settings(tmp_path: Path) -> QSettings:
    settings = QSettings(str(tmp_path / "auto_rng.ini"), QSettings.Format.IniFormat)
    settings.clear()
    return settings


def _profile_settings(tmp_path: Path) -> QSettings:
    settings = QSettings(str(tmp_path / "profile.ini"), QSettings.Format.IniFormat)
    settings.clear()
    return settings


def _project_xs_munchlax_interval(state: SeedState32) -> float:
    rng = BDSPXorshift(state)
    temp = (rng.next() & 0x7FFFFF) / 8388607.0
    return temp * 3.0 + (1.0 - temp) * 12.0 + 0.285


def test_main_window_generates_static_results(app, tmp_path):
    window = MainWindow(profile_settings=_profile_settings(tmp_path))

    assert [window.tabs.tabText(index) for index in range(window.tabs.count())
            if window.tabs.tabBar().isTabVisible(index)] == [
        "自动定点乱数",
        "自动 TID 乱数",
        "定点数据区",
        "脚本编辑区",
        "轮次记录",
        "OCR 设置",
    ]
    assert window.tabs.tabText(window.tabs.currentIndex()) == "自动定点乱数"
    assert hasattr(window, "id_tab")

    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.generate_results()
    wait_search(window._static_search)

    assert window.table.rowCount() == 3
    assert window.result_count.text() == "3 条结果"
    assert window.table.item(0, 0).text() == "0"
    assert window.table.item(0, 1).text()


def test_main_window_non_shiny_filter_uses_state_filter_zero(app):
    window = MainWindow()
    window.shiny_filter.setCurrentIndex(window.shiny_filter.findData("none"))

    state_filter, shiny_mode = window._current_filter()

    assert shiny_mode == "none"
    assert state_filter.shiny == 0


def test_bdsp_lead_menu_exposes_all_synchronize_natures(app):
    window = MainWindow()
    combo = window.lead_combo

    assert [combo.itemData(row) for row in range(combo.count())] == [
        int(main_window_module.Lead.NONE),
        *range(25),
        int(main_window_module.Lead.CUTE_CHARM_F),
        int(main_window_module.Lead.CUTE_CHARM_M),
    ]

    combo.showPopup()
    menu = combo._popup_menu
    assert menu is not None
    root_actions = [action for action in menu.actions() if not action.isSeparator()]
    assert [action.text() for action in root_actions] == [
        "无",
        "同步",
        "迷人之躯 ♀",
        "迷人之躯 ♂",
    ]
    sync_menu = root_actions[1].menu()
    assert sync_menu is not None
    assert [action.text() for action in sync_menu.actions()] == list(NATURES_ZH)
    assert [action.data() for action in sync_menu.actions()] == list(range(25))

    sync_menu.actions()[3].trigger()
    app.processEvents()

    assert combo.currentData() == 3
    assert combo.currentText() == "同步：固执"

    combo.showPopup()
    reopened = combo._popup_menu
    assert reopened is not None
    reopened_sync = [action for action in reopened.actions() if action.text() == "同步"][0].menu()
    assert reopened_sync is not None
    assert reopened_sync.actions()[3].isChecked()
    combo.hidePopup()


def test_bdsp_lead_menu_keeps_value_when_language_changes(app):
    window = MainWindow()
    combo = window.lead_combo
    combo.setCurrentIndex(combo.findData(3))

    window.lang = "en"
    window._apply_language()

    assert window.lead_label.text() == "Lead"
    assert combo.currentData() == 3
    assert combo.currentText() == "Synchronize: Adamant"

    window.lang = "zh"
    window._apply_language()

    assert window.lead_label.text() == "队首"
    assert combo.currentData() == 3
    assert combo.currentText() == "同步：固执"


def test_bdsp_generation_uses_selected_synchronize_nature(app, monkeypatch):
    window = MainWindow()
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.lead_combo.setCurrentIndex(window.lead_combo.findData(13))
    received = []

    def capture_criteria(criteria, **_kwargs):
        received.append(criteria)
        return []

    monkeypatch.setattr(main_window_module, "generate_static_candidates", capture_criteria)

    window.generate_results()

    wait_search(window._static_search)
    assert len(received) == 1
    assert received[0].lead == 13


def test_main_window_does_not_warm_ocr_until_requested(app, monkeypatch):
    started = []

    monkeypatch.setattr(MainWindow, "_start_ocr_warmup", lambda self: started.append(self))

    window = MainWindow()
    app.processEvents()

    assert started == []
    assert window._ocr_warmup_result is None


def test_static_generation_runs_in_background(app, monkeypatch):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("10000000")

    def slow_generate(_criteria, **_kwargs):
        time.sleep(0.2)
        return []

    monkeypatch.setattr(main_window_module, "generate_static_candidates", slow_generate)

    started = time.perf_counter()
    window.generate_results()
    elapsed = time.perf_counter() - started

    assert elapsed < 0.1
    assert window.generate_button.isEnabled()
    wait_search(window._static_search)
    assert window.generate_button.isEnabled()


@pytest.mark.parametrize(
    "automatic,initial_open,waiting_open,expected_open",
    [(True, True, None, True), (True, False, None, False),
     (True, False, True, True), (True, True, False, False),
     (False, True, None, False), (False, False, True, False)],
)
def test_background_generation_respects_refresh_intent_and_live_query_state(
    app, monkeypatch, automatic, initial_open, waiting_open, expected_open,
):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.generate_results()
    wait_search(window._static_search)
    states = list(window._states)
    assert states
    errors = []
    monkeypatch.setattr(window, "_show_error", lambda title, error: errors.append(error))
    gate, entered = threading.Event(), threading.Event()

    def deferred_generation(_criteria, **_kwargs):
        entered.set()
        assert gate.wait(5), "The test must release the background search"
        return states

    monkeypatch.setattr(main_window_module, "generate_static_candidates", deferred_generation)
    window.query_toggle.setChecked(initial_open)
    changes = []
    window.query_toggle.toggled.connect(changes.append)
    window.max_advances.setText("1000000")
    try:
        if automatic:
            window._auto_refresh_results()
        else:
            window.generate_button.click()
        assert entered.wait(2)
        assert window._static_search.worker_thread.is_alive()
        assert window.generate_button.isEnabled()
        assert window.query_toggle.isChecked() == initial_open
        if waiting_open is not None:
            window.query_toggle.setChecked(waiting_open)
        # The completed search must describe its submitted parameters even if
        # the user changes a draft while the worker is waiting.
        seed_at_start = window.bdsp_seed64_inputs[0].text()
        for control, value in ((window.initial_advances, "99"),
                               (window.bdsp_seed64_inputs[0], "1111111111111111")):
            control.blockSignals(True)
            control.setText(value)
            control.blockSignals(False)
        gate.set()
        deadline = time.monotonic() + 3
        while window._static_search.worker_thread is not None and time.monotonic() < deadline:
            app.processEvents()
            QTest.qWait(10)
        window._poll_static_generation_thread()
        assert window._static_search.worker_thread is None
        assert window.generate_button.isEnabled()
        assert window.query_toggle.isChecked() == expected_open
        if automatic:
            assert changes == ([] if waiting_open is None else [waiting_open])
        assert window.table.rowCount() == len(states)
        assert "搜索帧 0–1000000" in window.query_summary.text()
        assert seed_at_start in window.query_summary.toolTip()
        assert "1111111111111111" not in window.query_summary.toolTip()
        assert not errors
    finally:
        gate.set()
        worker = window._static_search.worker_thread
        if worker is not None:
            worker.join(timeout=2)
            window._poll_static_generation_thread()


@pytest.mark.parametrize("expanded", [False, True])
def test_synchronous_auto_refresh_does_not_toggle_query_panel(app, expanded):
    window = MainWindow()
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.generate_results()
    wait_search(window._static_search)
    window.query_toggle.setChecked(expanded)
    changes = []
    window.query_toggle.toggled.connect(changes.append)
    window._auto_refresh_results()
    wait_search(window._static_search)
    assert window.query_toggle.isChecked() == expanded
    assert changes == []
    assert window.table.rowCount() == 3


@pytest.mark.parametrize("expanded", [False, True])
def test_auto_seed_capture_preserves_query_panel_state(app, expanded):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    window.auto_rng_tab.max_advances.setValue(2)
    window.query_toggle.setChecked(expanded)
    changes = []
    window.query_toggle.toggled.connect(changes.append)

    window._handle_auto_seed_captured(AutoRngSeedResult(
        seed=SeedPair64(0x123456789ABCDEF0, 0x1111111122222222),
        current_advances=1, npc=0,
    ))
    wait_search(window._static_search)

    assert window.query_toggle.isChecked() == expanded
    assert changes == []
    assert window.table.rowCount() == 3
    assert window._static_result_state == "complete"


def test_bdsp_max_advances_matches_pokefinder_limit(app):
    window = MainWindow()

    assert window.max_advances.validator().top() == 1_000_000_000
    assert window.max_advances.text() == "100000"


def test_bdsp_result_display_tools_remain_visible_with_filters_collapsed(app):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    window.show()
    app.processEvents()
    show_stats = window.show_stats_check

    assert window.national_dex.text() == "全国图鉴"
    assert window.shiny_charm.text() == "闪耀护符"
    assert window.oval_charm.text() == "圆形护符"
    assert not window.filter_group.isVisible()
    assert show_stats.isVisible()
    assert not window.filter_group.isAncestorOf(show_stats)
    window.filter_toggle.setChecked(True)
    app.processEvents()
    assert window.iv_min[5].isVisible()
    assert show_stats.isVisible()


def test_project_xs_configuration_uses_shared_video_sidebar(
    app,
    isolated_ui_qsettings,
):
    window = MainWindow(
        profile_settings=isolated_ui_qsettings["MainWindowProfile"],
    )
    window.tabs.setCurrentWidget(window.project_xs_tab)
    window.resize(1280, 760)
    window.show()
    app.processEvents()
    app.processEvents()

    assert window.project_xs_tab.isAncestorOf(window.capture_group)
    assert not window.project_xs_config_scroll.isAncestorOf(window.capture_group)
    assert not hasattr(window, "video_source_group")
    assert window.video_source_dialog.parent() is window
    assert not window.video_source_dialog.isVisible()
    assert window.capture_device_combo.parent() is window.video_source_dialog
    assert window.capture_device_label.text() == "采集设备"
    assert window.capture_api_label.text() == "采集方式"
    assert [
        window.capture_api_combo.itemText(row)
        for row in range(window.capture_api_combo.count())
    ] == ["Media Foundation（推荐）", "DirectShow（兼容）", "自动选择"]
    assert not window.capture_device_combo.isEditable()
    assert not hasattr(window, "video_source_combo")
    assert window.video_source_status_dot.property("state") == "disconnected"
    assert window.video_source_header_button.text() == "视频源 未连接"
    assert window.easycon_header_button.text() == "伊机控 未连接"
    assert window.easycon_header_button.property("state") == "disconnected"
    assert window.easycon_header_button.size() == window.video_source_header_button.size()
    QTest.mouseClick(window.video_source_header_button, Qt.MouseButton.LeftButton)
    app.processEvents()
    assert window.video_source_dialog.isVisible()
    window.video_source_dialog.hide()
    assert window.easycon_header_button.menu() is window.easycon_tab.controller_tools_menu
    window.easycon_tab.controller_tools_menu.actions()[0].trigger()
    app.processEvents()
    assert window.easycon_tab.connection_dialog.isVisible()
    assert window.easycon_tab.connection_presentation()[1] == "disconnected"
    window.easycon_tab.connection_dialog.hide()
    assert window.monitor_sidebar.isAncestorOf(window.seed_group)
    assert not window.project_xs_tab.isAncestorOf(window.preview_label)
    assert window.window_prefix.parent() is window.capture_group
    assert not window.monitor_window.isVisible()
    assert not window.window_prefix.isVisible()
    assert not window.camera.isVisible()
    assert not window.display_percent.isVisible()
    assert all(not box.isVisible() for box in window.seed32_inputs)
    assert [label.text() for label in window.seed_group.findChildren(QLabel)][:2] == ["Seed0", "Seed1"]
    assert window.seed_group.parentWidget() is window.preview_label
    assert window.threshold.height() <= 32
    assert window.capture_button.height() <= 34
    assert isinstance(window.threshold, ChevronDoubleSpinBox)
    assert isinstance(window.white_delay, ChevronDoubleSpinBox)
    assert window.threshold.buttonSymbols() == QAbstractSpinBox.ButtonSymbols.UpDownArrows
    assert window.white_delay.buttonSymbols() == QAbstractSpinBox.ButtonSymbols.UpDownArrows
    assert window.preview_title_label.text() == "视频源"
    assert window.picture_in_picture_button.objectName() == "InlineLinkButton"
    assert window.calibrate_shiny_threshold_button.objectName() == "InlineLinkButton"
    assert window.iv_calculator_button.objectName() == "InlineLinkButton"
    assert window.picture_in_picture_button.toolTip()
    assert window.preview_aspect_container.hasHeightForWidth()
    assert window.preview_aspect_container.height() == (
        window.preview_aspect_container.heightForWidth(
            window.preview_aspect_container.width()
        )
    )
    assert abs(
        window.preview_aspect_container.width() * 9
        - window.preview_aspect_container.height() * 16
    ) <= 8
    preview_controls = (
        window.preview_title_label,
        window.main_preview_overlay_check,
        window.picture_in_picture_button,
    )
    assert preview_controls[0].geometry().right() < preview_controls[1].geometry().left()
    assert preview_controls[1].geometry().right() < preview_controls[2].geometry().left()
    centers = [widget.geometry().center().y() for widget in preview_controls]
    assert max(centers) - min(centers) <= 3


def test_easycon_header_uses_panel_connection_presentation(app):
    window = MainWindow()

    window.easycon_tab.connectionPresentationChanged.emit(
        "伊机控 COM17",
        "connected",
        "已连接 · COM17",
        True,
    )
    app.processEvents()

    assert window.easycon_header_button.text() == "伊机控 COM17"
    assert window.easycon_header_button.property("state") == "connected"
    assert "已连接 · COM17" in window.easycon_header_button.toolTip()
    assert window.easycon_header_button.isEnabled()
    assert window.easycon_header_button.status_text == "已连接"
    assert window.easycon_header_button.menu() is window.easycon_tab.controller_tools_menu
    window.easycon_tab.controller_tools_menu.actions()[0].trigger()
    assert window.easycon_tab.connection_dialog.isVisible()
    window.easycon_tab.connection_dialog.close_button.click()
    assert not window.easycon_tab.connection_dialog.isVisible()

    window.easycon_tab.connectionPresentationChanged.emit(
        "伊机控 故障",
        "failed",
        "连接失败",
        False,
    )
    app.processEvents()

    assert window.easycon_header_button.text() == "伊机控 故障"
    assert window.easycon_header_button.property("state") == "failed"
    assert window.easycon_header_button.isEnabled() is False
    assert window.easycon_header_button.status_text == "故障"


def test_project_xs_keeps_automation_config_sources_hidden(app):
    window = MainWindow()

    assert not hasattr(window, "status_group")
    assert not hasattr(window, "auto_capture_config_toggle")
    assert hasattr(window, "seed_config_combo")
    assert hasattr(window, "reidentify_config_combo")
    assert window.seed_config_combo.findText("config_bebe.json") >= 0
    assert window.reidentify_config_combo.findText("config_bebe.json") >= 0
    assert not window.seed_config_combo.isVisible()
    assert not window.reidentify_config_combo.isVisible()
    assert window.video_overlay.status_panel.isAncestorOf(window.progress_value)
    assert window.video_overlay.status_panel.isAncestorOf(window.progress_label)
    assert window.advances_value.parentWidget() is window.seed_group
    assert window.advances_label.parentWidget() is window.seed_group
    assert window.reidentify_button.text() == "校正"
    assert window.reidentify_1_pk_npc.text() == "1 PK NPC 校正"
    assert window.preview_label.minimumHeight() <= 270
    assert not window.progress_label.isHidden()
    assert not window.advances_label.isHidden()
    assert window.timer_label.isHidden()
    assert window.advance_button.isHidden()


def test_preview_scaling_uses_physical_pixels_on_high_dpi(app):
    source = QPixmap(780, 460)

    scaled, logical_size = main_window_module._scale_preview_pixmap(source, QSize(480, 260), 1.5)

    assert scaled.devicePixelRatio() == 1.5
    assert scaled.height() == 390
    assert scaled.width() > 600
    assert logical_size.width() <= 480
    assert logical_size.height() <= 260


def test_preview_scaling_supports_ui_scale_below_one(app):
    source = QPixmap(780, 460)

    scaled, logical_size = main_window_module._scale_preview_pixmap(source, QSize(480, 260), 0.75)

    assert scaled.devicePixelRatio() == 0.75
    assert scaled.width() <= 360
    assert scaled.height() <= 195
    assert logical_size.width() <= 480
    assert logical_size.height() <= 260


def test_ui_scale_restart_decline_keeps_current_process_running(app, monkeypatch):
    window = MainWindow(ui_scale="auto", ui_scale_percent=75)
    close_calls: list[bool] = []
    start_calls: list[bool] = []
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "question",
        lambda *_args, **_kwargs: QMessageBox.StandardButton.No,
    )
    original_close = window.close
    monkeypatch.setattr(window, "close", lambda: close_calls.append(True) or original_close())
    monkeypatch.setattr(
        main_window_module,
        "_start_detached_gui_process",
        lambda: start_calls.append(True) or True,
    )

    window._request_ui_scale_restart(70)

    assert close_calls == []
    assert start_calls == []
    assert window.statusBar().currentMessage() == "界面缩放将在下次启动时生效"


def test_ui_scale_restart_waits_for_safe_window_close(app, monkeypatch):
    window = MainWindow(ui_scale=75, ui_scale_percent=75)
    start_calls: list[bool] = []
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "question",
        lambda *_args, **_kwargs: QMessageBox.StandardButton.Yes,
    )
    monkeypatch.setattr(window, "_confirm_unsaved_easycon_script", lambda: False)
    monkeypatch.setattr(
        main_window_module,
        "_start_detached_gui_process",
        lambda: start_calls.append(True) or True,
    )

    window._request_ui_scale_restart(70)

    assert start_calls == []
    assert window.statusBar().currentMessage() == (
        "后台任务尚未完全退出，界面缩放将在下次启动时生效"
    )
    monkeypatch.setattr(window, "_confirm_unsaved_easycon_script", lambda: True)


@pytest.mark.parametrize("started", [False, True])
def test_ui_scale_restart_reports_start_failure_or_quits_old_process(
    app,
    monkeypatch,
    started,
):
    window = MainWindow(ui_scale=75, ui_scale_percent=75)
    warnings: list[tuple[str, str]] = []
    quit_calls: list[bool] = []
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "question",
        lambda *_args, **_kwargs: QMessageBox.StandardButton.Yes,
    )
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, message: warnings.append((title, message)),
    )
    monkeypatch.setattr(main_window_module, "_start_detached_gui_process", lambda: started)
    monkeypatch.setattr(
        main_window_module.QApplication,
        "quit",
        lambda: quit_calls.append(True),
    )

    window._request_ui_scale_restart(70)

    assert quit_calls == ([True] if started else [])
    assert [title for title, _message in warnings] == ([] if started else ["无法自动重启"])


def test_start_detached_gui_process_uses_python_module_in_source_mode(monkeypatch):
    calls: list[tuple[str, list[str], str]] = []
    monkeypatch.setattr(main_window_module.sys, "frozen", False, raising=False)
    monkeypatch.setattr(
        main_window_module,
        "QProcess",
        SimpleNamespace(
            startDetached=lambda program, arguments, working_directory: (
                calls.append((program, arguments, working_directory)) or (True, 1234)
            )
        ),
    )

    assert main_window_module._start_detached_gui_process() is True
    assert calls == [
        (
            main_window_module.sys.executable,
            ["-m", "auto_bdsp_rng", "gui"],
            str(Path.cwd()),
        )
    ]


def test_start_detached_gui_process_restarts_frozen_executable(monkeypatch, tmp_path):
    executable = tmp_path / "珍钻复刻自动乱数.exe"
    calls: list[tuple[str, list[str], str]] = []
    monkeypatch.setattr(main_window_module.sys, "frozen", True, raising=False)
    monkeypatch.setattr(main_window_module.sys, "executable", str(executable))
    monkeypatch.setattr(
        main_window_module,
        "QProcess",
        SimpleNamespace(
            startDetached=lambda program, arguments, working_directory: (
                calls.append((program, arguments, working_directory)) or (False, 0)
            )
        ),
    )

    assert main_window_module._start_detached_gui_process() is False
    assert calls == [(str(executable.resolve()), [], str(executable.resolve().parent))]


def test_preview_scaling_does_not_enlarge_low_resolution_source(app):
    source = QPixmap(780, 460)

    scaled, logical_size = main_window_module._scale_preview_pixmap(source, QSize(800, 600), 1.5)

    assert (scaled.width(), scaled.height()) == (780, 460)
    assert scaled.devicePixelRatio() == 1.5
    assert logical_size == QSize(520, 307)


def test_main_preview_targets_30_fps(app):
    window = MainWindow()

    assert window._preview_timer.interval() == round(1000 / 30)
    assert window._preview_timer.timerType() == Qt.TimerType.PreciseTimer


def test_shared_video_source_keeps_preview_running_and_injects_broker_capture(app, monkeypatch):
    class Client:
        def close(self):
            return None

    class BrokerProcess:
        def __init__(self):
            self.started = None
            self.stopped = False

        def start(self, *, device_index, capture_api):
            self.started = (device_index, capture_api)
            return True

        def client(self):
            return Client()

        def stop(self):
            self.stopped = True

    process = BrokerProcess()
    process.capture_diagnostics = {"actual_width": 1920, "actual_height": 1080, "reported_fps": 30.0}
    window = MainWindow(capture_broker_process=process)
    logged = []
    monkeypatch.setattr(window, "_write_run_log", lambda source, message, **kwargs: logged.append(str(message)))

    assert window.video_source_status_dot.property("state") == "disconnected"
    window.show_video_source_dialog()
    assert window.video_source_dialog.isVisible()
    assert window.connect_video_source()
    assert window.video_source_status_dot.property("state") == "connecting"
    assert "连接中" in window.video_source_header_button.text()
    deadline = time.perf_counter() + 2
    while (
        not window._video_source_connected
        or window._capture_broker_start_thread is not None
    ) and time.perf_counter() < deadline:
        app.processEvents()
        QTest.qWait(5)
    assert window._video_source_connected
    assert window._capture_broker_start_thread is None
    assert any("capture_reported_fps=30.0" in message for message in logged)
    config = window._config_from_form().capture

    assert process.started == (0, 1400)
    assert config.uses_shared_video_source
    assert callable(config.frame_source_factory)
    assert window._preview_timer.isActive()
    assert window.video_source_status_dot.property("state") == "connected"
    assert "已连接" in window.video_source_header_button.text()
    assert not window.video_source_dialog.isVisible()
    assert not window.capture_device_label.isEnabled()
    assert not window.capture_api_label.isEnabled()

    window._pause_preview_for_capture()
    assert window._preview_timer.isActive()

    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)
    assert process.stopped
    assert not window._preview_timer.isActive()
    assert window.video_source_status_dot.property("state") == "disconnected"
    assert "未连接" in window.video_source_header_button.text()
    assert window.capture_device_label.isEnabled()
    assert window.capture_api_label.isEnabled()


def test_shared_video_source_connection_does_not_block_ui(app):
    class Client:
        def close(self):
            return None

    class BrokerProcess:
        def start(self, *, device_index, capture_api):
            del device_index, capture_api
            time.sleep(0.2)
            return True

        def client(self):
            return Client()

        def stop(self):
            return None

    window = MainWindow(capture_broker_process=BrokerProcess())

    started_at = time.perf_counter()
    assert window.connect_video_source()
    assert time.perf_counter() - started_at < 0.1
    assert window._video_source_connecting

    deadline = time.perf_counter() + 2
    while (
        not window._video_source_connected
        or window._capture_broker_start_thread is not None
    ) and time.perf_counter() < deadline:
        app.processEvents()
        QTest.qWait(5)
    assert window._video_source_connected
    assert window._capture_broker_start_thread is None
    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)


def test_shared_video_source_start_failure_preserves_broker_reason(app, monkeypatch):
    expected = "采集卡正在被另一个本软件实例使用（主程序 PID 2468，视频源 PID 9876）"
    dialogs: list[tuple[str, str]] = []

    class BrokerProcess:
        failure = expected
        capture_diagnostics = {"phase": "waiting_for_frame", "reported_fps": 15.0}

        def start(self, *, device_index, capture_api):
            del device_index, capture_api
            return False

        def stop(self):
            return True

    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "critical",
        lambda _parent, title, message: dialogs.append((title, message)),
    )
    window = MainWindow(capture_broker_process=BrokerProcess())
    logged = []
    monkeypatch.setattr(window, "_write_run_log", lambda source, message, **kwargs: logged.append(str(message)))

    assert window.connect_video_source()
    _wait_video_cleanup(window)

    assert dialogs == [("视频源连接失败", expected)]
    assert any(
        "capture_phase=waiting_for_frame" in message and "capture_reported_fps=15.0" in message
        for message in logged
    )
    assert "未检测到捕捉画面" not in dialogs[0][1]
    assert not window._video_source_connected
    assert window.video_source_status.text() == "连接失败"


@pytest.mark.parametrize("running", [True, False])
def test_capture_broker_controller_cannot_change_while_start_attempt_is_pending(app, running):
    class StartThread:
        def isRunning(self):
            return running

    window = MainWindow()
    window._capture_broker_start_thread = StartThread()  # type: ignore[assignment]

    assert window.connect_video_source() is False
    with pytest.raises(RuntimeError, match="请先断开"):
        window.set_capture_broker_process(object())
    window._capture_broker_start_thread = None


def test_non_running_broker_start_attempt_disconnect_rejects_late_success(app):
    class StartThread:
        def __init__(self):
            self.interruptions = 0

        def isRunning(self):
            return False

        def requestInterruption(self):
            self.interruptions += 1

    class BrokerProcess:
        def __init__(self):
            self.stop_calls = 0

        def stop(self):
            self.stop_calls += 1
            return True

    thread = StartThread()
    process = BrokerProcess()
    window = MainWindow(capture_broker_process=process)
    window._capture_broker_start_thread = thread  # type: ignore[assignment]
    window._capture_broker_attempt = 7
    window._video_source_connecting = True
    window.video_source_button.setEnabled(False)
    window._preview_timer.start()

    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)
    generation = window._video_source_generation
    status = window.video_source_status.text()

    assert process.stop_calls == 2
    assert thread.interruptions == 1
    assert window._capture_broker_start_thread is None
    assert not window._video_source_connecting
    assert not window._video_source_cancel_requested
    assert not window._video_source_connected
    assert not window._preview_timer.isActive()
    assert window.video_source_button.isEnabled()
    assert status == "连接已取消"

    window._finish_video_source_connection(
        thread,  # type: ignore[arg-type]
        7,
        process,
        0,
        700,
        True,
        None,
    )
    window._capture_broker_start_finished(thread, 7)  # type: ignore[arg-type]

    assert window._video_source_generation == generation
    assert not window._video_source_connected
    assert not window._preview_timer.isActive()
    assert window.video_source_status.text() == status


def test_running_broker_start_cancel_finally_stops_owner_created_after_initial_stop(app):
    class BrokerProcess:
        def __init__(self):
            self.start_entered = threading.Event()
            self.allow_start = threading.Event()
            self.started = False
            self.stop_calls: list[bool] = []

        def start(self, *, device_index, capture_api):
            del device_index, capture_api
            self.start_entered.set()
            if not self.allow_start.wait(2):
                return False
            self.started = True
            return True

        def client(self):
            return SimpleNamespace(close=lambda: None)

        def stop(self):
            self.stop_calls.append(self.started)
            self.started = False
            return True

    process = BrokerProcess()
    window = MainWindow(capture_broker_process=process)

    assert window.connect_video_source()
    assert process.start_entered.wait(1)
    assert window.disconnect_video_source(force=True) is False
    wait_until(lambda: bool(process.stop_calls))
    assert process.stop_calls == [False]

    process.allow_start.set()
    _wait_video_cleanup(window)

    assert window._capture_broker_start_thread is None
    assert process.stop_calls == [False, True]
    assert not process.started
    assert not window._video_source_connected
    assert not window._video_source_connecting
    assert not window._video_source_cancel_requested
    assert window.video_source_button.isEnabled()
    assert window.video_source_status.text() == "连接已取消"


def test_non_running_broker_start_stop_failure_requires_retry_and_rejects_late_success(app):
    class StartThread:
        def isRunning(self):
            return False

        def requestInterruption(self):
            return None

    class BrokerProcess:
        stopped = False

        def stop(self):
            return self.stopped

    thread = StartThread()
    process = BrokerProcess()
    window = MainWindow(capture_broker_process=process)
    window._capture_broker_start_thread = thread  # type: ignore[assignment]
    window._capture_broker_attempt = 10
    window._video_source_connecting = True
    window.video_source_button.setEnabled(False)

    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)

    assert window._capture_broker_start_thread is None
    assert not window._video_source_connected
    assert not window._video_source_connecting
    assert window._video_source_stop_pending
    assert window.video_source_button.isEnabled()
    assert window.video_source_button.text() == "重试断开"
    assert window.connect_video_source() is False
    with pytest.raises(RuntimeError, match="请先断开"):
        window.set_capture_broker_process(object())

    window._finish_video_source_connection(
        thread,  # type: ignore[arg-type]
        10,
        process,
        0,
        700,
        True,
        None,
    )
    window._capture_broker_start_finished(thread, 10)  # type: ignore[arg-type]

    assert not window._video_source_connected
    assert window._video_source_stop_pending

    process.stopped = True
    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)
    assert not window._video_source_stop_pending
    assert window.video_source_button.text() == "连接"


def test_close_stops_non_running_broker_start_attempt_before_queued_success(app, monkeypatch):
    class StartThread:
        def __init__(self):
            self.interruptions = 0

        def isRunning(self):
            return False

        def requestInterruption(self):
            self.interruptions += 1

    class BrokerProcess:
        def __init__(self):
            self.stop_calls = 0

        def stop(self):
            self.stop_calls += 1
            return True

    thread = StartThread()
    process = BrokerProcess()
    window = MainWindow(capture_broker_process=process)
    window._capture_broker_start_thread = thread  # type: ignore[assignment]
    window._capture_broker_attempt = 8
    window._video_source_connecting = True
    window.video_source_button.setEnabled(False)
    monkeypatch.setattr(window.easycon_tab, "shutdown", lambda: True)
    window.show()

    assert window.close() is False
    wait_until(lambda: window._static_search._closed)
    generation = window._video_source_generation

    assert process.stop_calls == 2
    assert thread.interruptions == 1
    assert window._capture_broker_start_thread is None
    assert not window._video_source_connected
    assert window.video_source_button.isEnabled()
    assert window.video_source_status.text() == "连接已取消"

    window._finish_video_source_connection(
        thread,  # type: ignore[arg-type]
        8,
        process,
        0,
        700,
        True,
        None,
    )
    window._capture_broker_start_finished(thread, 8)  # type: ignore[arg-type]

    assert window._video_source_generation == generation
    assert not window._video_source_connected
    assert not window._preview_timer.isActive()


def test_broker_start_finish_while_closing_restores_controls_after_shutdown_timeout(app):
    class StartThread:
        def __init__(self):
            self.running = True

        def isRunning(self):
            return self.running

        def requestInterruption(self):
            return None

        def wait(self, _wait_ms):
            return False

    thread = StartThread()
    process = SimpleNamespace(stop=lambda: True)
    window = MainWindow(capture_broker_process=process)
    window._capture_broker_start_thread = thread  # type: ignore[assignment]
    window._capture_broker_attempt = 9
    window._video_source_connected = True
    window._video_source_connecting = False

    assert window._shutdown_capture_broker_start_thread(wait_ms=0) is False
    assert window._capture_broker_start_thread is thread
    assert window._video_source_cancel_requested
    assert window._video_source_connecting
    assert not window.video_source_button.isEnabled()
    assert window.video_source_button.text() == "正在断开..."

    window._is_closing = True
    thread.running = False
    window._capture_broker_start_finished(thread, 9)  # type: ignore[arg-type]
    window._is_closing = False
    _wait_video_cleanup(window)

    assert window._capture_broker_start_thread is None
    assert not window._video_source_connecting
    assert not window._video_source_cancel_requested
    assert window.video_source_button.isEnabled()
    assert window.video_source_status.text() == "连接已取消"


def test_stale_capture_broker_completion_cannot_publish_a_new_connection(app):
    current_thread = object()
    old_thread = object()
    process = object()
    window = MainWindow(capture_broker_process=process)
    window._capture_broker_start_thread = current_thread  # type: ignore[assignment]
    window._capture_broker_attempt = 2
    window._video_source_connecting = True

    window._finish_video_source_connection(
        old_thread,  # type: ignore[arg-type]
        1,
        process,
        0,
        700,
        True,
        None,
    )
    window._finish_video_source_connection(
        current_thread,  # type: ignore[arg-type]
        1,
        process,
        0,
        700,
        True,
        None,
    )

    assert window._video_source_connecting
    assert not window._video_source_connected
    window._capture_broker_start_thread = None
    window._video_source_connecting = False


def test_late_capture_broker_thread_finish_restores_connection_controls(app):
    thread = object()
    window = MainWindow()
    window._capture_broker_start_thread = thread  # type: ignore[assignment]
    window._capture_broker_attempt = 1
    window._video_source_connecting = True
    window._video_source_pending_status = "连接已取消"
    window.video_source_button.setEnabled(False)

    window._capture_broker_start_finished(thread, 1)  # type: ignore[arg-type]

    assert window._capture_broker_start_thread is None
    assert not window._video_source_connecting
    assert window.video_source_button.isEnabled()
    assert window.video_source_status.text() == "连接已取消"


def test_video_source_stop_failure_requires_an_explicit_retry(app):
    class BrokerProcess:
        stopped = False

        def stop(self):
            return self.stopped

    process = BrokerProcess()
    window = MainWindow(capture_broker_process=process)
    window._video_source_connected = True
    window._preview_timer.start()

    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)
    assert not window._video_source_connected
    assert window._video_source_stop_pending
    assert window.video_source_button.text() == "重试断开"
    assert window.video_source_status.text() == "停止失败，请重试"
    assert window.video_source_status_dot.property("state") == "failed"
    assert "故障" in window.video_source_header_button.text()
    assert not window.capture_device_combo.isEnabled()
    assert not window.capture_device_refresh_button.isEnabled()
    assert not window.capture_api_combo.isEnabled()

    process.stopped = True
    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)
    assert not window._video_source_stop_pending
    assert window.video_source_button.text() == "连接"
    assert window.capture_device_combo.isEnabled()


def test_video_source_stop_exception_keeps_retry_state(app):
    class BrokerProcess:
        def stop(self):
            raise OSError("device owner is still running")

    window = MainWindow(capture_broker_process=BrokerProcess())
    window._video_source_connected = True

    assert window.disconnect_video_source(force=True) is False
    _wait_video_cleanup(window)
    assert window._video_source_stop_pending
    assert window._video_source_stop_error == "device owner is still running"
    assert window.video_source_button.text() == "重试断开"
    window._capture_broker_process = None
    window._video_source_stop_pending = False


def test_main_window_refuses_close_until_video_source_stop_is_confirmed(app, monkeypatch):
    class BrokerProcess:
        stopped = False

        def stop(self):
            return self.stopped

    process = BrokerProcess()
    window = MainWindow(capture_broker_process=process)
    window._video_source_connected = True
    window.show()
    warnings: list[tuple[str, str]] = []
    easycon_shutdown_calls: list[bool] = []
    original_easycon_shutdown = window.easycon_tab.shutdown

    def shutdown_easycon() -> bool:
        easycon_shutdown_calls.append(True)
        return original_easycon_shutdown()

    monkeypatch.setattr(window.easycon_tab, "shutdown", shutdown_easycon)
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, message: warnings.append((title, message)),
    )

    assert window.close() is False
    wait_until(lambda: bool(warnings))
    assert window.isVisible()
    assert window._video_source_stop_pending
    assert warnings[-1][0] == "视频源未能停止"
    assert easycon_shutdown_calls == []
    assert window.easycon_tab._shutting_down is False
    assert window.easycon_header_button.isEnabled()

    process.stopped = True
    assert window.close() is False
    wait_until(lambda: window._static_search._closed)
    assert easycon_shutdown_calls == [True]
    assert window.easycon_tab._shutting_down is True


def test_capture_devices_use_selected_backend_and_real_indices(app, monkeypatch):
    calls: list[int] = []

    def enumerate_devices(capture_api: int) -> list[tuple[int, str]]:
        calls.append(capture_api)
        if capture_api == 0:
            return [(1400, "USB Video"), (700, "USB Video"), (701, "OBS Virtual Camera")]
        if capture_api == 1400:
            return [(0, "USB Video")]
        return [(0, "USB Video"), (1, "OBS Virtual Camera")]

    monkeypatch.setattr(
        main_window_module,
        "_enumerate_capture_devices",
        enumerate_devices,
    )
    window = MainWindow()
    window.capture_api_combo.setCurrentIndex(window.capture_api_combo.findData(700))
    window.capture_device_combo.setCurrentIndex(1)

    window.refresh_capture_devices()
    wait_until(lambda: window._capture_device_enumeration_thread is None)

    assert window.capture_device_combo.itemText(0) == "0 - USB Video"
    assert window.capture_device_combo.itemText(1) == "1 - OBS Virtual Camera"
    assert window._capture_device_index() == 1

    window.capture_api_combo.setCurrentIndex(window.capture_api_combo.findData(1400))
    wait_until(lambda: window._capture_device_enumeration_thread is None)

    assert window.capture_device_combo.count() == 1
    assert window.capture_device_combo.itemText(0) == "0 - USB Video"
    assert window._capture_device_index() == 0

    window.capture_api_combo.setCurrentIndex(window.capture_api_combo.findData(0))
    wait_until(lambda: window._capture_device_enumeration_thread is None)

    assert [window.capture_device_combo.itemData(row) for row in range(3)] == [1400, 700, 701]
    assert window._capture_device_index() == 1400
    assert calls[-3:] == [700, 1400, 0]


def test_capture_device_restores_saved_backend_domain_index(app, monkeypatch, tmp_path):
    settings = _profile_settings(tmp_path)
    settings.setValue("video_source/device_index", 1400)
    settings.setValue("video_source/capture_api", 0)
    monkeypatch.setattr(
        main_window_module,
        "_enumerate_capture_devices",
        lambda _capture_api: [(1400, "USB Video"), (701, "OBS Virtual Camera")],
    )

    window = MainWindow(profile_settings=settings)
    window.refresh_capture_devices()
    wait_until(lambda: window._capture_device_enumeration_thread is None)

    assert window.capture_api_combo.currentData() == 0
    assert window._capture_device_index() == 1400
    assert window.capture_device_combo.currentText() == "1400 - USB Video"


def test_capture_api_defaults_to_media_foundation_and_marks_settings_migrated(app, tmp_path):
    settings = _profile_settings(tmp_path)

    window = MainWindow(profile_settings=settings)

    assert window.capture_api_combo.currentData() == 1400
    assert int(settings.value("video_source/capture_api")) == 1400
    assert int(settings.value(main_window_module.CAPTURE_API_SETTINGS_VERSION_KEY)) == 1


def test_capture_api_migrates_unmarked_directshow_default_to_media_foundation(app, tmp_path):
    settings = _profile_settings(tmp_path)
    settings.setValue("video_source/capture_api", 700)

    window = MainWindow(profile_settings=settings)

    assert window.capture_api_combo.currentData() == 1400
    assert int(settings.value("video_source/capture_api")) == 1400
    assert int(settings.value(main_window_module.CAPTURE_API_SETTINGS_VERSION_KEY)) == 1


def test_capture_api_preserves_explicit_directshow_after_migration(app, tmp_path):
    settings = _profile_settings(tmp_path)
    settings.setValue("video_source/capture_api", 700)
    settings.setValue(
        main_window_module.CAPTURE_API_SETTINGS_VERSION_KEY,
        main_window_module.CAPTURE_API_SETTINGS_VERSION,
    )

    window = MainWindow(profile_settings=settings)

    assert window.capture_api_combo.currentData() == 700
    assert int(settings.value("video_source/capture_api")) == 700


@pytest.mark.parametrize("saved_api", [0, 1400])
def test_capture_api_migration_preserves_non_directshow_choices(app, tmp_path, saved_api):
    settings = _profile_settings(tmp_path)
    settings.setValue("video_source/capture_api", saved_api)

    window = MainWindow(profile_settings=settings)

    assert window.capture_api_combo.currentData() == saved_api
    assert int(settings.value("video_source/capture_api")) == saved_api
    assert int(settings.value(main_window_module.CAPTURE_API_SETTINGS_VERSION_KEY)) == 1


def test_video_source_combo_uses_opaque_menu_popup(app):
    window = MainWindow()
    window.show()
    app.processEvents()
    wait_until(lambda: window._capture_device_enumeration_thread is None)
    window.show_video_source_dialog()
    app.processEvents()

    for combo in (window.capture_device_combo, window.capture_api_combo):
        QTest.mouseClick(
            combo,
            Qt.MouseButton.LeftButton,
            pos=QPoint(combo.width() - 10, combo.height() // 2),
        )
        QTest.qWait(20)
        app.processEvents()

        menu = combo._popup_menu
        assert menu is not None
        assert menu.isVisible()
        assert menu.objectName() == "VideoSourceComboMenu"
        assert menu.autoFillBackground()
        assert [action.text() for action in menu.actions()] == [
            combo.itemText(row) for row in range(combo.count())
        ]
        assert sum(action.isChecked() for action in menu.actions()) == 1

        image = menu.grab().toImage()
        assert not image.isNull()
        assert any(
            image.pixelColor(x, y).lightness() < 100
            for y in range(0, image.height(), 2)
            for x in range(0, image.width(), 2)
        )
        combo.hidePopup()
        app.processEvents()
        assert combo._popup_menu is None


def test_device_refresh_dismisses_old_popup_before_selecting_a_new_device(app, monkeypatch, capsys):
    from shiboken6 import isValid

    monkeypatch.setattr(main_window_module, "_enumerate_capture_devices", lambda _api: [(4, "USB A"), (8, "USB B")])
    window = MainWindow()
    window.show()
    app.processEvents()
    wait_until(lambda: window._capture_device_enumeration_thread is None)
    combo = window.capture_device_combo
    combo.setCurrentIndex(combo.findData(4))
    window.show_video_source_dialog()
    combo.showPopup()
    old_menu = combo._popup_menu
    assert old_menu is not None and old_menu.isVisible()
    assert [action.text() for action in old_menu.actions()][:2] == ["4 - USB A", "8 - USB B"]
    entered, release = threading.Event(), threading.Event()

    def enumerate_devices(_api):
        entered.set()
        assert release.wait(3)
        return [(90, "USB B"), (91, "USB A")]

    monkeypatch.setattr(main_window_module, "_enumerate_capture_devices", enumerate_devices)
    window.refresh_capture_devices()
    try:
        wait_until(entered.is_set)
        assert combo._popup_menu is old_menu and old_menu.isVisible()
        release.set()
        wait_until(lambda: window._capture_device_enumeration_thread is None)
        assert combo._popup_menu is None
        assert not isValid(old_menu) or not old_menu.isVisible()
        assert combo.currentData() == 91 and window._capture_device_index() == 91
        combo.showPopup()
        menu = combo._popup_menu
        assert menu is not None and menu.isVisible()
        assert [action.text() for action in menu.actions()] == ["90 - USB B", "91 - USB A"]
        action = menu.actions()[0]
        QTest.mouseClick(menu, Qt.MouseButton.LeftButton, pos=menu.actionGeometry(action).center())
        app.processEvents()
        assert combo._popup_menu is None
        assert combo.currentText() == "90 - USB B" and window._capture_device_index() == 90
        stderr = capsys.readouterr().err
        assert "RuntimeError" not in stderr and "already deleted" not in stderr, stderr
    finally:
        release.set()


def test_enumerate_capture_devices_uses_library_indices(monkeypatch):
    cameras = [
        SimpleNamespace(index=1400, name=" USB Video "),
        SimpleNamespace(index=701, name="OBS Virtual Camera"),
    ]
    fake_module = SimpleNamespace(enumerate_cameras=lambda capture_api: cameras if capture_api == 0 else [])
    monkeypatch.setitem(__import__("sys").modules, "cv2_enumerate_cameras", fake_module)

    assert main_window_module._enumerate_capture_devices(0) == [
        (1400, "USB Video"),
        (701, "OBS Virtual Camera"),
    ]


def test_easycon_search_overlay_only_changes_display_copy():
    frame = np.zeros((24, 24, 3), dtype=np.uint8)
    result = SimpleNamespace(
        range_rect=(1, 1, 18, 18),
        match_rect=(6, 6, 5, 5),
    )

    annotated = _draw_easycon_search_overlay(frame, result)

    assert np.count_nonzero(frame) == 0
    assert annotated is not frame
    assert annotated[1, 1].tolist() == [0, 196, 255]
    assert annotated[6, 6].tolist() == [76, 210, 76]


def test_preview_annotation_failure_keeps_broker_and_raw_frame(app, monkeypatch):
    frame = np.zeros((24, 24, 3), dtype=np.uint8)
    stops: list[bool] = []
    process = SimpleNamespace(stop=lambda: stops.append(True) or True)
    window = MainWindow(capture_broker_process=process)
    window._video_source_connected = True
    warnings: list[str] = []
    monkeypatch.setattr(
        window,
        "_config_from_form",
        lambda: SimpleNamespace(capture=object()),
    )
    monkeypatch.setattr(window, "_read_live_preview_frame", lambda _config: frame)
    monkeypatch.setattr(
        main_window_module,
        "render_eye_preview",
        lambda *_args: (_ for _ in ()).throw(RuntimeError("bad eye template")),
    )
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda _source, message, **_kwargs: warnings.append(str(message)),
    )

    window._update_preview_frame()
    _wait_preview_frame(window, frame)

    assert window._video_source_connected
    assert window._latest_preview_frame is frame
    assert np.array_equal(window._latest_preview_frame, frame)
    assert np.array_equal(window._latest_annotated_preview_frame, frame)
    assert len(warnings) == 1
    assert "回退到原始画面" in warnings[0]
    assert stops == []
    window._video_source_connected = False


def test_invalid_preview_config_keeps_broker_raw_frames_updating(app, monkeypatch):
    frames = [
        np.zeros((24, 24, 3), dtype=np.uint8),
        np.full((24, 24, 3), 37, dtype=np.uint8),
    ]
    reads: list[object] = []
    stops: list[bool] = []
    warnings: list[str] = []
    process = SimpleNamespace(stop=lambda: stops.append(True) or True)
    window = MainWindow(capture_broker_process=process)
    picture_in_picture_frames: list[tuple[object, object]] = []
    window._picture_in_picture = SimpleNamespace(
        isVisible=lambda: True,
        set_frames=lambda raw, annotated: picture_in_picture_frames.append((raw, annotated)),
    )
    window._video_source_connected = True
    window._preview_timer.start()
    monkeypatch.setattr(
        window,
        "_config_from_form",
        lambda: (_ for _ in ()).throw(ValueError("editing ROI")),
    )

    def read_frame(_config):
        frame = frames[min(len(reads), len(frames) - 1)]
        reads.append(frame)
        return frame

    monkeypatch.setattr(window, "_read_live_preview_frame", read_frame)
    monkeypatch.setattr(
        main_window_module,
        "render_eye_preview",
        lambda *_args: pytest.fail("invalid annotation config must not be rendered"),
    )
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda _source, message, **_kwargs: warnings.append(str(message)),
    )

    _wait_preview_frame(window, frames[1])

    assert len(reads) >= 2
    assert np.array_equal(window._latest_preview_frame, frames[1])
    assert window._latest_preview_frame is frames[1]
    assert np.array_equal(window._latest_annotated_preview_frame, frames[1])
    assert window._latest_annotated_preview_frame is window._latest_preview_frame
    assert window._preview_timer.isActive()
    assert window._video_source_connected
    assert len(picture_in_picture_frames) >= 2
    assert np.array_equal(picture_in_picture_frames[-1][0], frames[1])
    assert np.array_equal(picture_in_picture_frames[-1][1], frames[1])
    assert stops == []
    assert len(warnings) == 1
    assert "预览识别配置无效" in warnings[0]
    assert "显示原始画面" in window.statusBar().currentMessage()
    window._picture_in_picture = None
    window._video_source_connected = False


def test_preview_frame_read_failure_disconnects_broker(app, monkeypatch):
    stopped: list[bool] = []
    process = SimpleNamespace(stop=lambda: stopped.append(True) or True)
    window = MainWindow(capture_broker_process=process)
    window._video_source_connected = True
    window._preview_timer.start()
    monkeypatch.setattr(
        window,
        "_config_from_form",
        lambda: SimpleNamespace(capture=object()),
    )
    monkeypatch.setattr(
        window,
        "_read_live_preview_frame",
        lambda _config: (_ for _ in ()).throw(RuntimeError("no new frame")),
    )
    monkeypatch.setattr(window, "_show_error", lambda *_args, **_kwargs: None)

    window._update_preview_frame()

    def disconnected() -> bool:
        if window._video_source_connected:
            window._update_preview_frame()
        return not window._video_source_connected

    wait_until(disconnected)
    _wait_video_cleanup(window)

    assert stopped == [True]
    assert not window._video_source_connected
    assert not window._preview_timer.isActive()
    assert window.video_source_status.text() == "视频源故障"
    assert window.video_source_status_dot.property("state") == "failed"


def test_easycon_search_results_are_scoped_to_source_and_script_generations(app):
    window = MainWindow()
    current = object()
    stale = object()
    window._video_source_connected = True
    window._video_source_generation = 4
    window._easycon_run_generation = 6

    window._handle_easycon_image_search_result(3, 6, stale)
    assert window._latest_easycon_image_search_result is None

    window._handle_easycon_image_search_result(4, 5, stale)
    assert window._latest_easycon_image_search_result is None

    window._handle_easycon_image_search_result(4, 6, current)
    assert window._latest_easycon_image_search_result is current

    window._latest_easycon_image_search_result = None
    window._video_source_connected = False
    window._handle_easycon_image_search_result(4, 6, current)
    assert window._latest_easycon_image_search_result is None


def test_easycon_image_result_observers_are_scoped_and_removable(app):
    window = MainWindow()
    observed: list[object] = []
    current = object()
    window._video_source_connected = True
    window._video_source_generation = 4
    window._easycon_run_generation = 6
    token = window._add_easycon_image_result_observer(
        observed.append,
        source_generation=4,
        run_generation=6,
    )

    window._notify_easycon_image_result_observers(3, 6, object())
    window._notify_easycon_image_result_observers(4, 5, object())
    assert observed == []

    window._notify_easycon_image_result_observers(4, 6, current)
    assert observed == [current]

    window._remove_easycon_image_result_observer(token)
    window._notify_easycon_image_result_observers(4, 6, object())
    assert observed == [current]
    window._video_source_connected = False


def test_new_native_script_rejects_queued_results_from_previous_run(app):
    window = MainWindow()
    window._video_source_connected = True
    window._video_source_generation = 4
    window._install_easycon_image_result_callback(4, 0)
    backend = window.easycon_tab._ensure_native_backend()
    previous_callback = backend._image_result_callback
    previous = object()
    current = object()
    window._latest_easycon_image_search_result = object()

    previous_callback(previous)

    window.easycon_tab.nativeScriptStarted.emit()
    current_callback = backend._image_result_callback
    app.processEvents()

    assert window._latest_easycon_image_search_result is None
    assert window._easycon_run_generation == 1
    assert current_callback is not previous_callback

    current_callback(current)
    app.processEvents()

    assert window._latest_easycon_image_search_result is current
    window._video_source_connected = False


def test_page_script_reservation_blocks_auto_without_replacing_overlay_generation(app):
    window = MainWindow()

    class CallbackBackend:
        def __init__(self) -> None:
            self.image_callback = None

        def status(self) -> EasyConStatus:
            return EasyConStatus.BRIDGE_CONNECTED

        def set_image_result_callback(self, callback) -> None:
            self.image_callback = callback

        def close(self) -> None:
            return None

    backend = CallbackBackend()
    window.easycon_tab.native_backend = backend
    window._video_source_connected = True

    assert window.easycon_tab.reserve_native_script_run()
    window.easycon_tab.nativeScriptStarted.emit()
    generation = window._easycon_run_generation
    callback = backend.image_callback

    with pytest.raises(RuntimeError, match="已有伊机控脚本正在运行"):
        window._prepare_auto_easycon_script("auto.txt")

    assert window._easycon_run_generation == generation
    assert backend.image_callback is callback
    window.easycon_tab.release_native_script_run()
    window._video_source_connected = False


def test_auto_script_reservation_blocks_page_without_replacing_overlay_generation(app):
    window = MainWindow()

    class CallbackBackend:
        def __init__(self) -> None:
            self.image_callback = None

        def status(self) -> EasyConStatus:
            return EasyConStatus.BRIDGE_CONNECTED

        def set_image_result_callback(self, callback) -> None:
            self.image_callback = callback

        def close(self) -> None:
            return None

    backend = CallbackBackend()
    window.easycon_tab.native_backend = backend
    window._video_source_connected = True

    assert window._prepare_auto_easycon_script("auto.txt") is backend
    generation = window._easycon_run_generation
    callback = backend.image_callback

    page_reserved = window.easycon_tab.reserve_native_script_run()
    if page_reserved:
        window.easycon_tab.nativeScriptStarted.emit()

    assert page_reserved is False
    assert window._easycon_run_generation == generation
    assert backend.image_callback is callback
    window._fail_auto_script(RuntimeError("test cleanup"))
    window._video_source_connected = False


def test_auto_script_terminal_signal_holds_reservation_until_all_slots_return(app):
    window = MainWindow()

    class CallbackBackend:
        def __init__(self) -> None:
            self.image_callback = None

        def status(self) -> EasyConStatus:
            return EasyConStatus.BRIDGE_CONNECTED

        def set_image_result_callback(self, callback) -> None:
            self.image_callback = callback

        def close(self) -> None:
            return None

    backend = CallbackBackend()
    window.easycon_tab.native_backend = backend
    window._video_source_connected = True
    assert window._prepare_auto_easycon_script("auto.txt") is backend
    nested_reservations: list[bool] = []
    window.autoScriptFinished.connect(
        lambda _result: nested_reservations.append(window.easycon_tab.reserve_native_script_run())
    )
    result = EasyConRunResult(
        status=EasyConStatus.COMPLETED,
        exit_code=0,
        started_at=datetime.now(),
        ended_at=datetime.now(),
        script_path=Path("auto.txt"),
        port="COM1",
    )

    assert window._finalize_auto_script_result(result, "auto.txt") is result

    assert nested_reservations == [False]
    assert window.easycon_tab._native_run_reserved is False
    assert window.easycon_tab.reserve_native_script_run()
    window.easycon_tab.release_native_script_run()
    window._video_source_connected = False


def test_picture_in_picture_preview_controls_are_independent(app):
    window = MainWindow()
    picture_in_picture = PictureInPicturePreview(window)

    assert window.picture_in_picture_button.text() == "独立预览"
    assert picture_in_picture.windowTitle() == "独立预览"
    assert window.main_preview_overlay_check.isChecked()
    assert picture_in_picture.overlay_enabled()
    assert picture_in_picture.frame_label.overlay_enabled()
    assert not picture_in_picture.always_on_top()

    picture_in_picture.set_overlay_enabled(False)
    picture_in_picture.set_always_on_top(True)

    assert window.main_preview_overlay_check.isChecked()
    assert not picture_in_picture.overlay_enabled()
    assert not picture_in_picture.frame_label.overlay_enabled()
    assert picture_in_picture.always_on_top()

    window.main_preview_overlay_check.setChecked(False)
    picture_in_picture.set_overlay_enabled(True)

    assert not window.main_preview_overlay_check.isChecked()
    assert picture_in_picture.overlay_enabled()
    assert picture_in_picture.frame_label.overlay_enabled()


@pytest.mark.parametrize("preview_first", [True, False])
def test_widget_cleanup_keeps_independent_preview_alive_until_main_window_closes(app, monkeypatch, capsys, preview_first):
    from shiboken6 import isValid

    entered, release = threading.Event(), threading.Event()

    def enumerate_devices(_api):
        entered.set()
        assert release.wait(3)
        return []

    monkeypatch.setattr(main_window_module, "_enumerate_capture_devices", enumerate_devices)
    window = MainWindow()
    window.show()
    window.show_picture_in_picture()
    preview = window._picture_in_picture
    assert preview is not None and preview.parentWidget() is None
    wait_until(entered.is_set)
    assert window._capture_device_enumeration_thread is not None
    roots = app.topLevelWidgets()
    first = [preview, window] if preview_first else [window, preview]
    monkeypatch.setattr(app, "topLevelWidgets", lambda: first + [root for root in roots if root not in first])
    QTimer.singleShot(50, window, release.set)
    try:
        close_all_widgets(app)
        assert window._close_accepted and window._static_search._closed
        assert window.easycon_tab._shutdown_complete
        assert window._capture_device_enumeration_thread is None
        assert not isValid(window) and not isValid(preview)
        stderr = capsys.readouterr().err
        assert "RuntimeError" not in stderr and "already deleted" not in stderr, stderr
    finally:
        release.set()


def test_picture_in_picture_right_drag_emits_source_frame_roi(app):
    picture_in_picture = PictureInPicturePreview()
    selected = []
    picture_in_picture.roiSelected.connect(selected.append)
    picture_in_picture.show()
    picture_in_picture.set_frames(np.zeros((100, 200, 3), dtype=np.uint8))
    picture_in_picture.set_selection_enabled(True)
    app.processEvents()

    frame_rect = picture_in_picture.frame_label._pixmap_rect
    assert not frame_rect.isNull()
    assert picture_in_picture.frame_label._image_width == 200
    assert picture_in_picture.frame_label._image_height == 100

    QTest.mousePress(
        picture_in_picture.frame_label,
        Qt.MouseButton.RightButton,
        pos=frame_rect.topLeft(),
    )
    QTest.mouseRelease(
        picture_in_picture.frame_label,
        Qt.MouseButton.RightButton,
        pos=frame_rect.bottomRight(),
    )

    assert selected == [(0, 0, 200, 100)]


def test_picture_in_picture_roi_tracks_inner_layout_changes(app):
    preview = PictureInPicturePreview()
    preview.resize(640, 440)
    preview.show()
    preview.set_frames(np.zeros((720, 1280, 3), dtype=np.uint8))
    app.processEvents()
    heading = QLabel("OCR 框选提示")
    heading.setFixedHeight(75)
    preview.layout().insertWidget(0, heading)
    app.processEvents()
    app.processEvents()
    label = preview.frame_label
    image_rect = label._pixmap_rect
    assert abs(image_rect.center().y() - label.contentsRect().center().y()) <= 1
    assert abs(image_rect.center().x() - label.contentsRect().center().x()) <= 1
    assert image_rect.width() <= label.contentsRect().width()
    assert image_rect.height() <= label.contentsRect().height()
    selected = []
    preview.roiSelected.connect(selected.append)
    preview.set_selection_enabled(True)
    QTest.mousePress(label, Qt.MouseButton.RightButton, pos=image_rect.topLeft())
    QTest.mouseRelease(label, Qt.MouseButton.RightButton, pos=image_rect.bottomRight())
    assert selected == [(0, 0, 1280, 720)]
    preview.hide()
    preview.deleteLater()


def test_picture_in_picture_confirms_ocr_selection_and_restores_live_frame(app, monkeypatch):
    window = MainWindow()
    initial_frame = np.full((120, 160, 3), 20, dtype=np.uint8)
    live_frame = np.full((120, 160, 3), 220, dtype=np.uint8)
    window._latest_preview_frame = initial_frame
    window._latest_annotated_preview_frame = initial_frame
    window._video_source_connected = True
    window._preview_timer.start()
    emitted = []
    window.ocrRegionSelected.connect(lambda field, roi: emitted.append((field, roi)))

    window.start_ocr_region_selection("characteristic")
    frozen_frame = window._selection_preview_frame
    window._latest_preview_frame = live_frame
    window._latest_annotated_preview_frame = live_frame
    window.show_picture_in_picture()
    app.processEvents()
    picture_in_picture = window._picture_in_picture

    assert picture_in_picture is not None
    assert frozen_frame is not None
    assert window.preview_label._selection_enabled
    assert picture_in_picture.selection_enabled()
    assert np.array_equal(picture_in_picture._raw_frame, frozen_frame)
    monkeypatch.setattr(window, "_confirm_preview_selection", lambda _roi: True)

    picture_in_picture.roiSelected.emit((10, 20, 30, 40))

    assert emitted == [("characteristic", (10, 20, 30, 40))]
    assert window._selection_mode is None
    assert window._ocr_selection_field is None
    assert window._selection_preview_frame is None
    assert not window.preview_label._selection_enabled
    assert not picture_in_picture.selection_enabled()
    assert window.preview_label._ocr_overlay_region == OcrRegion(10, 20, 30, 40)
    assert picture_in_picture.frame_label._ocr_overlay_region == OcrRegion(10, 20, 30, 40)
    assert picture_in_picture.isVisible()
    assert picture_in_picture._raw_frame is live_frame
    assert window._preview_timer.isActive()


def test_picture_in_picture_cancel_keeps_previous_ocr_region(app, monkeypatch):
    window = MainWindow()
    initial_frame = np.full((120, 160, 3), 20, dtype=np.uint8)
    live_frame = np.full((120, 160, 3), 220, dtype=np.uint8)
    old_region = OcrRegion(1, 2, 30, 40)
    window._latest_preview_frame = initial_frame
    window._latest_annotated_preview_frame = initial_frame
    window._video_source_connected = True
    window._preview_timer.start()
    window.show_picture_in_picture()
    picture_in_picture = window._picture_in_picture
    assert picture_in_picture is not None
    window._set_preview_ocr_overlay("nature", old_region)
    emitted = []
    window.ocrRegionSelected.connect(lambda field, roi: emitted.append((field, roi)))

    window.start_ocr_region_selection("nature")
    window._latest_preview_frame = live_frame
    window._latest_annotated_preview_frame = live_frame
    window._sync_picture_in_picture_frame()
    monkeypatch.setattr(window, "_confirm_preview_selection", lambda _roi: False)
    picture_in_picture.roiSelected.emit((10, 20, 50, 60))

    assert emitted == []
    assert window._selection_mode is None
    assert window._ocr_selection_field is None
    assert window._selection_preview_frame is None
    assert not window.preview_label._selection_enabled
    assert not picture_in_picture.selection_enabled()
    assert window.preview_label._ocr_overlay_region == old_region
    assert picture_in_picture.frame_label._ocr_overlay_region == old_region
    assert picture_in_picture._raw_frame is live_frame
    assert window._preview_timer.isActive()


def test_picture_in_picture_topmost_toggle_keeps_independent_window_visible(app):
    window = MainWindow()
    window.show()
    window.show_picture_in_picture()
    app.processEvents()
    picture_in_picture = window._picture_in_picture

    assert picture_in_picture is not None
    assert picture_in_picture.isVisible()
    assert picture_in_picture.parentWidget() is None
    assert picture_in_picture.windowHandle() is not None
    assert picture_in_picture.windowHandle().transientParent() is None
    assert not (picture_in_picture.windowFlags() & Qt.WindowType.WindowStaysOnTopHint)
    original_geometry = picture_in_picture.geometry()

    picture_in_picture.always_on_top_check.click()
    app.processEvents()

    assert picture_in_picture.isVisible()
    assert picture_in_picture.windowFlags() & Qt.WindowType.WindowStaysOnTopHint
    assert picture_in_picture.geometry() == original_geometry

    picture_in_picture.always_on_top_check.click()
    app.processEvents()

    assert picture_in_picture.isVisible()
    assert not (picture_in_picture.windowFlags() & Qt.WindowType.WindowStaysOnTopHint)
    assert picture_in_picture.geometry() == original_geometry

    close_widget(window)
    assert window._close_accepted and window._static_search._closed
    assert not picture_in_picture.isVisible()


def test_tidsid_capture_updates_seed_inputs(app, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    calls: list[tuple[int, bool, bool, bool]] = []

    def fake_capture(config, **kwargs):
        calls.append(
            (
                config.blink_count,
                kwargs.get("show_window"),
                callable(kwargs.get("frame_callback")),
                callable(kwargs.get("progress_callback")),
            )
        )
        kwargs["progress_callback"](config.blink_count, config.blink_count)
        return SimpleNamespace(intervals=[1, 2, 3])

    monkeypatch.setattr(main_window_module, "capture_pokemon_blinks", fake_capture)
    monkeypatch.setattr(
        main_window_module,
        "recover_tidsid_seed_from_observation",
        lambda observation: SimpleNamespace(state=seed_state, observation=observation),
    )
    window._latest_preview_frame = object()

    window.capture_tidsid_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()
    wait_search(window.auto_tid_rng_tab._manual_search)

    assert calls == [(64, False, True, True)]
    assert [box.text() for box in window.seed32_inputs] == ["AAAAAAAA", "BBBBBBBB", "CCCCCCCC", "DDDDDDDD"]
    assert window.seed64_outputs[0].text() == "AAAAAAAABBBBBBBB"
    assert [box.text() for box in window.auto_tid_rng_tab.tid_seed_inputs] == list(seed_state.format_seed64_pair())
    panel = window.auto_tid_rng_tab
    table = panel.id_table
    expected_count = panel.frame_threshold.value() + 1
    assert len(panel._id_states) == table.pager.total == expected_count
    assert table.rowCount() == table.pager.page_size
    advances = [int(table.item(row, 0).text()) for row in range(table.rowCount())]
    table.pager.next_button.click()
    assert table.rowCount() == expected_count - table.pager.page_size
    advances.extend(int(table.item(row, 0).text()) for row in range(table.rowCount()))
    assert sorted(advances) == list(range(expected_count))
    assert window.tidsid_button.isEnabled()


@pytest.mark.parametrize(
    ("total", "expected_milestones"),
    [
        (7, []),
        (20, [10]),
        (40, [10, 20, 30]),
        (64, [10, 20, 30, 40, 50, 60]),
    ],
)
def test_capture_progress_keep_awake_milestones(app, monkeypatch, total, expected_milestones):
    window = MainWindow()
    emitted: list[tuple[int, int]] = []
    monkeypatch.setattr(window.easycon_tab, "request_capture_keep_awake", lambda *_args, **_kwargs: None)
    window.captureKeepAwakeRequested.connect(lambda done, count: emitted.append((done, count)))
    progress_callback = window._wrap_capture_progress_with_keep_awake(lambda _done, _total: None)

    for done in range(1, total + 1):
        progress_callback(done, total)
        if done == 10:
            progress_callback(done, total)

    assert emitted == [(milestone, total) for milestone in expected_milestones]


def test_capture_keep_awake_sends_short_l_and_ignores_failure(app, monkeypatch):
    window = MainWindow()
    calls: list[tuple[int, int, dict[str, object]]] = []
    logs: list[tuple[str, str]] = []

    def capture_press(done: int, total: int, **kwargs) -> None:
        calls.append((done, total, kwargs))

    monkeypatch.setattr(window.easycon_tab, "request_capture_keep_awake", capture_press)
    window._handle_capture_keep_awake_requested(10, 40)

    assert calls == [
        (
            10,
            40,
            {
                "duration_ms": 100,
            },
        )
    ]

    monkeypatch.setattr(
        window.easycon_tab,
        "request_capture_keep_awake",
        lambda *_args, **_kwargs: (_ for _ in ()).throw(RuntimeError("offline")),
    )
    monkeypatch.setattr(window.easycon_tab, "_append_log", lambda level, message: logs.append((level, message)))

    window._handle_capture_keep_awake_requested(20, 40)

    assert logs == [("warn", "捕捉亮屏保活发送 L 失败，继续捕捉: offline")]


def test_capture_keep_awake_cli_slot_does_not_run_delayed_discovery(app, monkeypatch, tmp_path):
    window = MainWindow()
    cli_index = window.easycon_tab.backend_mode.findData("cli")
    window.easycon_tab.backend_mode.setCurrentIndex(cli_index)
    window.easycon_tab.installation = EasyConInstallation(
        path=tmp_path / "ezcon.exe",
        version="test",
        source="test",
    )
    discovery_called = threading.Event()
    starts: list[tuple[str, int]] = []

    def delayed_discovery() -> None:
        discovery_called.set()
        time.sleep(0.5)

    def capture_start(log_label: str, duration_ms: int) -> bool:
        starts.append((log_label, duration_ms))
        return True

    monkeypatch.setattr(window.easycon_tab, "detect_easycon", delayed_discovery)
    monkeypatch.setattr(window.easycon_tab, "_start_capture_keep_awake_cli", capture_start)

    started_at = time.monotonic()
    window._handle_capture_keep_awake_requested(10, 40)
    elapsed = time.monotonic() - started_at

    assert elapsed < 0.1
    assert not discovery_called.is_set()
    assert starts == [("捕捉亮屏保活 10/40", 100)]


def test_capture_keep_awake_bridge_does_not_block_gui_or_create_unbounded_tasks(app):
    window = MainWindow()
    backend_started = threading.Event()
    backend_release = threading.Event()
    calls: list[tuple[str, int, float | None, bool]] = []

    class BlockingBridgeBackend:
        def close(self) -> None:
            backend_release.set()

        def press(
            self,
            button: str,
            duration_ms: int,
            *,
            timeout_seconds: float | None = None,
            terminate_on_timeout: bool = False,
        ) -> None:
            calls.append((button, duration_ms, timeout_seconds, terminate_on_timeout))
            backend_started.set()
            backend_release.wait(timeout=1)
            raise RuntimeError("Bridge request timed out")

    bridge_index = window.easycon_tab.backend_mode.findData("bridge")
    window.easycon_tab.backend_mode.setCurrentIndex(bridge_index)
    window.easycon_tab.bridge_backend = BlockingBridgeBackend()
    window.easycon_tab.bridge_status = EasyConStatus.BRIDGE_CONNECTED

    started_at = time.monotonic()
    window._handle_capture_keep_awake_requested(10, 40)
    elapsed = time.monotonic() - started_at

    assert elapsed < 0.1
    assert backend_started.wait(timeout=0.5)
    for milestone in (20, 30, 30, 30):
        window._handle_capture_keep_awake_requested(milestone, 40)
    assert calls == [("L", 100, 2.0, True)]

    class AliveCaptureThread:
        @staticmethod
        def is_alive() -> bool:
            return True

    window._capture_thread = AliveCaptureThread()
    window._capture_cancel.clear()
    window.capture_button.click()
    assert window._capture_cancel.is_set()
    window._capture_thread = None

    backend_release.set()
    deadline = time.monotonic() + 1
    while window.easycon_tab._capture_keep_awake_future is not None and time.monotonic() < deadline:
        app.processEvents()
        time.sleep(0.005)
    app.processEvents()

    assert window.easycon_tab._capture_keep_awake_future is None
    assert "捕捉亮屏保活发送 L 失败，继续捕捉: Bridge request timed out" in window.easycon_tab.log_view.toPlainText()


def test_tidsid_capture_starts_project_xs_munchlax_tracking(app, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x01020304, 0x11121314, 0x21222324, 0x31323334)
    monkeypatch.setattr(main_window_module.time, "monotonic", lambda: 100.0)
    monkeypatch.setattr(
        main_window_module,
        "capture_pokemon_blinks",
        lambda config, **kwargs: SimpleNamespace(intervals=[]),
    )
    monkeypatch.setattr(
        main_window_module,
        "recover_tidsid_seed_from_observation",
        lambda observation: SimpleNamespace(state=seed_state, observation=observation),
    )
    window._latest_preview_frame = object()

    window.capture_tidsid_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    assert isinstance(window._advance_counter, ProjectXsMunchlaxAdvanceCounter)
    assert window._advance_counter.current_advances == 0
    assert window._advance_counter.next_tick_at == pytest.approx(100.0 + _project_xs_munchlax_interval(seed_state))


def test_tidsid_tracking_timer_schedules_next_munchlax_blink(app, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x01020304, 0x11121314, 0x21222324, 0x31323334)
    now_values = iter([100.0, 100.0, 100.0])
    monkeypatch.setattr(
        main_window_module,
        "capture_pokemon_blinks",
        lambda config, **kwargs: SimpleNamespace(intervals=[]),
    )
    monkeypatch.setattr(
        main_window_module,
        "recover_tidsid_seed_from_observation",
        lambda observation: SimpleNamespace(state=seed_state, observation=observation),
    )
    window._latest_preview_frame = object()

    # Restore the real clock before the app fixture's asynchronous close.
    with monkeypatch.context() as clock_patch:
        clock_patch.setattr(main_window_module.time, "monotonic", lambda: next(now_values))
        window.capture_tidsid_seed()
        window._capture_thread.join(timeout=2)
        window._poll_capture_thread()

        expected_ms = round(_project_xs_munchlax_interval(seed_state) * 1000)
        assert window._advance_timer.interval() == expected_ms


def test_munchlax_advance_tick_reschedules_to_following_blink(app, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x01020304, 0x11121314, 0x21222324, 0x31323334)
    counter = ProjectXsMunchlaxAdvanceCounter()
    counter.reset(current_advances=0, seed=seed_state, now=100.0)
    first_tick = counter.next_tick_at
    window._advance_counter = counter
    window._advance_timer.setInterval(1018)
    monkeypatch.setattr(main_window_module.time, "monotonic", lambda: first_tick)

    window._advance_tick()

    assert window._tracked_advances == 1
    assert window._advance_timer.interval() == round((counter.next_tick_at - first_tick) * 1000)


def test_blink_parameter_spinboxes_ignore_mouse_wheel(app):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.project_xs_tab)
    window.show()
    app.processEvents()
    window.threshold.setValue(0.5)
    window.threshold.setFocus()

    wheel = QWheelEvent(
        QPointF(10, 10),
        QPointF(10, 10),
        QPoint(0, 0),
        QPoint(0, 120),
        Qt.MouseButton.NoButton,
        Qt.KeyboardModifier.NoModifier,
        Qt.ScrollPhase.ScrollUpdate,
        False,
    )
    QApplication.sendEvent(window.threshold, wheel)

    assert window.threshold.value() == 0.5


def test_bdsp_table_uses_pokefinder_cell_interactions(app):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("30")
    iv_header_count = len(window._result_headers())
    window.show_stats_check.setChecked(True)
    window.generate_results()
    wait_search(window._static_search)

    height_column = window._result_headers().index("身高")
    window.table.item(5, height_column).setText("208")
    window.table.setCurrentCell(0, height_column)
    QTest.keyClicks(window.table, "208")

    assert window.table.selectionBehavior() == QAbstractItemView.SelectionBehavior.SelectItems
    assert window.table.currentColumn() == height_column
    assert window.table.currentItem().text().startswith("208")
    assert len(window._result_headers()) == iv_header_count
    assert "HP能力" in window._result_headers()
    assert "HP" not in window._result_headers()
    assert window._result_headers()[7:13] == ["HP能力", "攻击能力", "防御能力", "特攻能力", "特防能力", "速度能力"]


def test_main_window_tab_labels_are_copyable(app):
    window = MainWindow()
    for tab_index in range(window.tabs.count()):
        tab = window.tabs.widget(tab_index)
        labels = [label for label in tab.findChildren(QLabel) if label.text()]
        for label in labels:
            flags = label.textInteractionFlags()
            assert flags & Qt.TextInteractionFlag.TextSelectableByMouse
            assert flags & Qt.TextInteractionFlag.TextSelectableByKeyboard


def test_auto_rng_reverse_lookup_window_is_configurable(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path)

    panel.reverse_lookup_window.setValue(500)
    config = panel.build_config()

    assert config.reverse_lookup_window == 500
    assert panel.reverse_lookup_window.maximum() == 10_000
    assert panel.reverse_lookup_window.buttonSymbols() == QAbstractSpinBox.ButtonSymbols.NoButtons


def test_auto_rng_strategy_parameters_have_hover_explanations(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    form = panel.strategy_group.layout()

    explained_rows = (
        (panel.max_advances, "过 100 万帧大约需要 10 分钟"),
        (panel.delay_settings_button, "delay 越大，撞闪脚本启动得越早"),
        (panel.max_wait_frames, "越依赖过帧脚本接近目标"),
        (panel.shiny_threshold_seconds, "判定为疑似闪光并停止自动流程"),
    )
    for field, expected_text in explained_rows:
        assert expected_text in field.toolTip()
        form_field = (
            panel.delay_settings_field
            if field is panel.delay_settings_button
            else field
        )
        label = form.labelForField(form_field)
        assert label is not None
        assert label.toolTip() == field.toolTip()

    assert form.labelForField(panel.max_advances).text() == "搜索范围"
    assert form.labelForField(panel.shiny_threshold_seconds).text() == "闪光阈值"
    assert panel.max_advances.suffix() == " 帧"
    assert panel.max_wait_frames.suffix() == " 帧"
    assert panel.shiny_threshold_seconds.suffix() == " 秒"
    assert form.indexOf(panel.reseeding_threshold) == -1
    assert panel.reseeding_threshold.parentWidget().findChild(QLabel, "TaskFieldTitle").text() == "过场预留帧数"
    assert panel.config_groups.pages["transition"].isAncestorOf(panel.reseeding_threshold)
    for control in (
        panel.sync_combo,
        panel.sync_nature_input,
        panel.auto_reverse_combo,
        panel.reverse_lookup_window,
    ):
        assert control.toolTip() == ""


def test_auto_rng_panel_persists_exit_script_and_reseeding_threshold(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("_目标帧数 = 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text("_闪帧 = 100\n", encoding="utf-8")
    (tmp_path / "离开地下.txt").write_text("B 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path)

    panel.exit_script_combo.setCurrentIndex(panel.exit_script_combo.findText("离开地下.txt"))
    panel.reseeding_threshold.setValue(12345)
    config = panel.build_config()

    assert config.exit_script_path == tmp_path / "离开地下.txt"
    assert config.reseeding_threshold == 12345
    assert panel.refresh_scripts_button.text() == "刷新"
    assert panel.refresh_scripts_button.toolTip() == "刷新脚本列表"


def test_auto_rng_script_group_uses_escape_continue_layout(app, tmp_path):
    (tmp_path / "逃跑.txt").write_text("B 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    layout = panel.script_group.layout()

    fields = (
        ("测种脚本", panel.seed_script_combo, 1, 0),
        ("过帧脚本", panel.advance_script_combo, 3, 0),
        ("撞闪脚本", panel.hit_script_combo, 5, 0),
        ("过场脚本", panel.exit_script_combo, 7, 0),
        ("反查脚本", panel.reverse_script_combo, 9, 0),
        ("逃跑脚本", panel.escape_script_combo, 11, 0),
    )
    for label, combo, row, column in fields:
        assert layout.itemAtPosition(row, column).widget().text().startswith(label + " · ")
        picker = panel.script_picker_widgets[combo]
        assert layout.itemAtPosition(row + 1, column).widget() is picker
        assert combo.parentWidget() is picker
        edit_button = panel.script_edit_buttons[combo]
        assert edit_button.parentWidget() is picker
        assert picker.layout().itemAt(0).widget() is combo
        assert picker.layout().itemAt(1).widget() is edit_button
        assert edit_button.toolTip() == f"编辑{label}"
    assert layout.itemAtPosition(14, 0).widget() is panel.escape_continue_check
    assert panel.escape_continue_check.text() == "未命中时逃跑续搜"
    assert panel.escape_continue_check.layoutDirection() == Qt.LayoutDirection.LeftToRight
    assert "background: transparent" in panel.escape_continue_check.styleSheet()
    assert layout.itemAtPosition(14, 0).alignment() == (
        Qt.AlignmentFlag.AlignLeft | Qt.AlignmentFlag.AlignVCenter
    )
    panel.resize(1000, 700)
    panel.show()
    app.processEvents()
    for combo in panel._script_combos():
        assert combo.geometry().right() < panel.script_edit_buttons[combo].geometry().left()
    advance_label = layout.itemAtPosition(1, 0).widget()
    assert panel.escape_continue_check.geometry().left() == advance_label.geometry().left()
    assert not panel.escape_continue_check.isChecked()
    assert not panel.escape_script_combo.isEnabled()
    assert "每次未出闪都会重复" in panel.escape_continue_check.toolTip()
    assert "回到能够捕捉玩家眨眼" in panel.escape_script_combo.toolTip()
    assert not panel.build_config().escape_continue
    assert panel.build_config().escape_script_path is None

    panel.escape_continue_check.setChecked(True)
    panel.escape_script_combo.setCurrentIndex(panel.escape_script_combo.findText("逃跑.txt"))
    panel.escape_continue_check.setChecked(False)

    assert not panel.escape_script_combo.isEnabled()
    assert panel.escape_script_combo.currentText() == "逃跑.txt"


def test_auto_rng_script_combos_refresh_on_popup_and_preserve_each_selection(app, tmp_path, monkeypatch):
    selected_names = (
        "测种-A.txt",
        "过帧-A.txt",
        "撞闪-A.txt",
        "逃跑-A.txt",
        "过场-A.txt",
        "反查-A.txt",
    )
    for name in selected_names:
        (tmp_path / name).write_text("A 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    combos = (
        panel.seed_script_combo,
        panel.advance_script_combo,
        panel.hit_script_combo,
        panel.escape_script_combo,
        panel.exit_script_combo,
        panel.reverse_script_combo,
    )
    for combo, name in zip(combos, selected_names, strict=True):
        combo.setCurrentIndex(combo.findText(name))

    (tmp_path / "新增脚本.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / selected_names[3]).unlink()
    refresh_calls = []
    original_refresh = panel.refresh_scripts

    def track_refresh() -> None:
        refresh_calls.append(True)
        original_refresh()

    monkeypatch.setattr(panel, "refresh_scripts", track_refresh)
    for combo in combos:
        combo.showPopup()
        combo.hidePopup()

    assert len(refresh_calls) == len(combos)
    assert all(combo.findText("新增脚本.txt") >= 0 for combo in combos)
    assert [combo.currentText() for combo in combos] == [
        selected_names[0],
        selected_names[1],
        selected_names[2],
        "请选择",
        selected_names[4],
        selected_names[5],
    ]


def test_auto_rng_script_edit_buttons_emit_each_selected_path(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    combos = panel._script_combos()
    expected_paths = []
    for index, combo in enumerate(combos):
        path = tmp_path / f"脚本-{index}.txt"
        path.write_text("A 100\n", encoding="utf-8")
        combo.addItem(path.name, str(path))
        combo.setCurrentIndex(combo.findData(str(path)))
        expected_paths.append(path)

    panel.escape_continue_check.setChecked(True)

    emitted = []
    panel.scriptEditRequested.connect(emitted.append)
    for combo in combos:
        button = panel.script_edit_buttons[combo]
        assert button.isEnabled()
        button.click()

    assert emitted == expected_paths

    panel.seed_script_combo.setCurrentIndex(0)
    assert not panel.script_edit_buttons[panel.seed_script_combo].isEnabled()


def test_auto_rng_panel_persists_escape_continue_and_script(app, tmp_path):
    escape_script = tmp_path / "逃跑.txt"
    escape_script.write_text("B 100\n", encoding="utf-8")
    settings = _auto_rng_settings(tmp_path)
    panel = AutoRngPanel(script_dir=tmp_path, settings=settings)
    panel.escape_continue_check.setChecked(True)
    panel.escape_script_combo.setCurrentIndex(panel.escape_script_combo.findText(escape_script.name))

    panel._save_panel_state()
    settings.sync()
    restored = AutoRngPanel(script_dir=tmp_path, settings=settings)

    assert restored.escape_continue_check.isChecked()
    assert restored.escape_script_combo.isEnabled()
    assert restored.build_config().escape_continue
    assert restored.build_config().escape_script_path == escape_script


def test_auto_rng_panel_migrates_legacy_internal_script_setting(app, tmp_path):
    script_dir = tmp_path / "script"
    script_dir.mkdir()
    hit_script = script_dir / "谢米.txt"
    hit_script.write_text("_闪帧 = 60\n", encoding="utf-8")
    settings = _auto_rng_settings(tmp_path)
    settings.setValue(
        "hit_script",
        str(tmp_path / "_internal" / "script" / hit_script.name),
    )

    panel = AutoRngPanel(script_dir=script_dir, settings=settings)

    assert panel.hit_script_combo.currentData() == str(hit_script)
    assert panel.build_config().hit_script_path == hit_script
    assert settings.value("hit_script") == str(hit_script)


def test_auto_rng_panel_blocks_invalid_escape_continue_settings(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("_目标帧数 = 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text("_闪帧 = 100\n", encoding="utf-8")
    (tmp_path / "逃跑.txt").write_text("B 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    emitted = []
    panel.startRequested.connect(emitted.append)
    panel.hit_script_combo.setCurrentIndex(panel.hit_script_combo.findText("谢米.txt"))
    panel.escape_continue_check.setChecked(True)

    panel.start_button.click()

    assert emitted == []
    assert panel.status_badge.text() == "配置错误"
    assert "逃跑脚本" in panel.log_view.toPlainText()

    panel.log_view.clear()
    panel.escape_script_combo.setCurrentIndex(panel.escape_script_combo.findText("逃跑.txt"))
    panel.shiny_threshold_seconds.setValue(0)
    panel.start_button.click()

    assert emitted == []
    assert "闪光阈值" in panel.log_view.toPlainText()


def test_auto_rng_panel_defaults_reseeding_threshold_to_500000_without_saved_setting(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))

    assert panel.reseeding_threshold.value() == 500_000
    assert panel.build_config().reseeding_threshold == 500_000


def test_auto_rng_panel_restores_saved_reseeding_threshold(app, tmp_path):
    settings = _auto_rng_settings(tmp_path)
    settings.setValue("reseeding_threshold", 12345)

    panel = AutoRngPanel(script_dir=tmp_path, settings=settings)

    assert panel.reseeding_threshold.value() == 12345
    assert panel.build_config().reseeding_threshold == 12345


def test_reverse_lookup_search_span_uses_symmetric_window():
    assert _reverse_lookup_search_span(500, 500) == (0, 1000, 1000)
    assert _reverse_lookup_search_span(2000, 500) == (1500, 2500, 1000)
    assert _reverse_lookup_search_span(20_000, 20_000) == (10_000, 30_000, 20_000)


def test_reverse_species_label_uses_chinese_names():
    assert _reverse_species_label("Registeel") == "雷吉斯奇鲁"
    assert _reverse_species_label("Regirock") == "雷吉洛克"
    assert _reverse_species_label("Unknownmon") == "Unknownmon"


def test_reverse_lookup_groups_include_legendary_birds():
    assert main_window_module._reverse_lookup_group_descriptions("Articuno") == ("Articuno", "Zapdos", "Moltres")
    assert main_window_module._reverse_lookup_group_descriptions("Zapdos") == ("Articuno", "Zapdos", "Moltres")
    assert main_window_module._reverse_lookup_group_descriptions("Moltres") == ("Articuno", "Zapdos", "Moltres")
    assert main_window_module._reverse_lookup_group_descriptions("Unknownmon") == ("Unknownmon",)


def test_main_window_waits_around_right_after_notes_ocr(app, monkeypatch):
    window = MainWindow()
    events = []

    monkeypatch.setattr(main_window_module.time, "sleep", lambda seconds: events.append(("sleep", seconds)))
    monkeypatch.setattr(window, "_send_easycon_right", lambda log_details=True: events.append(("right", log_details)))

    window._pause_ocr_and_turn_to_stats_page()

    assert events == [("sleep", 0.1), ("right", True), ("sleep", 0.1)]


def test_main_window_can_silence_internal_right_logs(app, monkeypatch):
    window = MainWindow()
    events = []

    monkeypatch.setattr(main_window_module.time, "sleep", lambda seconds: events.append(("sleep", seconds)))
    monkeypatch.setattr(window, "_send_easycon_right", lambda log_details=True: events.append(("right", log_details)))

    window._pause_ocr_and_turn_to_stats_page(log_details=False)

    assert events == [("sleep", 0.1), ("right", False), ("sleep", 0.1)]


def test_auto_rng_nature_map_matches_ui_nature_order():
    assert [_NATURE_MAP[name] for name in NATURES_ZH] == list(range(25))
    assert _NATURE_MAP["温顺"] == 21


def test_normalize_iv_ranges_rejects_impossible_native_sentinel():
    assert _normalize_iv_ranges([(30, 31), (31, 0), (0, 3), (24, 26), (30, 31), (30, 31)]) is None
    assert _normalize_iv_ranges([(30, 31), (10, 13), (17, 23), (30, 31), (27, 29), (30, 31)]) == (
        [30, 10, 17, 30, 27, 30],
        [31, 13, 23, 31, 29, 31],
    )


def test_bdsp_characteristic_matches_pokefinder_tie_break_and_translation(app):
    window = MainWindow()
    state = State8(
        advances=14113,
        ec=0x38458EDC,
        sidtid=0,
        pid=0xE4B100B9,
        ivs=(31, 31, 31, 9, 23, 31),
        ability=1,
        gender=2,
        level=30,
        nature=16,
        shiny=2,
        height=165,
        weight=135,
    )

    assert window._characteristic_text(state) == "经常睡午觉"


def test_main_window_exports_txt_from_results(app, monkeypatch, tmp_path):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.generate_results()
    wait_search(window._static_search)
    output = tmp_path / "results.txt"
    monkeypatch.setattr(QFileDialog, "getSaveFileName", lambda *_args, **_kwargs: (str(output), "Text files (*.txt)"))

    window.export_results_txt()

    text = output.read_text(encoding="utf-8")
    assert text.startswith("帧数\tEC\tPID")
    assert "\t个性\n" in text.splitlines()[0] + "\n"


def test_main_window_syncs_seed64_display(app):
    window = MainWindow()

    assert window.seed64_outputs[0].text() == ""
    assert window.seed64_outputs[1].text() == ""


def test_seed_update_auto_refreshes_existing_results(app):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.generate_results()
    wait_search(window._static_search)
    first_ec = window.table.item(0, 1).text()

    window.bdsp_seed64_inputs[0].setText("0000000000000001")
    window.bdsp_seed64_inputs[1].setText("0000000000000002")
    window._sync_state32_from_bdsp_seed64()

    wait_search(window._static_search)
    assert window.table.rowCount() == 3
    assert window.table.item(0, 1).text() != first_ec


def test_reidentify_updates_advances_and_keeps_seed(app, monkeypatch):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.generate_results()
    wait_search(window._static_search)
    observation = BlinkObservation.from_sequences([0, 1, 0], [0, 12, 24])
    state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)

    capture_counts: list[int] = []
    run_logs: list[str] = []

    def fake_capture(config, *args, **kwargs):
        capture_counts.append(config.blink_count)
        return observation

    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.capture_player_blinks", fake_capture)
    monkeypatch.setattr(
        "auto_bdsp_rng.ui.main_window.reidentify_seed_from_observation",
        lambda *_args, **_kwargs: ProjectXsReidentifyResult(state=state, observation=observation, advances=42),
    )
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda _source, message, **_kwargs: run_logs.append(str(message)),
    )
    original_words = ["12345678", "9ABCDEF0", "11111111", "22222222"]
    for box, text in zip(window.seed32_inputs, original_words):
        box.setText(text)
    window._latest_preview_frame = object()

    window.reidentify_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    assert [box.text() for box in window.seed32_inputs] == original_words
    assert int(window.advances_value.text()) >= 42
    assert capture_counts == [7]
    assert window.result_count.text() == "3 条结果"
    assert window.statusBar().currentMessage() == "Seed 校正完成"
    assert any(message.startswith("开始校正；") for message in run_logs)
    assert any(message.startswith("校正完成；") for message in run_logs)


def test_reidentify_noisy_option_uses_20_blinks_and_noisy_reidentify(app, monkeypatch):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    observation = BlinkObservation.from_sequences([0, 1, 0], [0, 12, 24])
    state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    capture_counts: list[int] = []

    def fake_capture(config, *args, **kwargs):
        capture_counts.append(config.blink_count)
        return observation

    def fail_regular(*_args, **_kwargs):
        raise AssertionError("regular reidentify should not be used")

    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.capture_player_blinks", fake_capture)
    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.reidentify_seed_from_observation", fail_regular)
    monkeypatch.setattr(
        "auto_bdsp_rng.ui.main_window.reidentify_seed_from_observation_noisy",
        lambda *_args, **_kwargs: ProjectXsReidentifyResult(state=state, observation=observation, advances=43),
    )
    original_words = ["12345678", "9ABCDEF0", "11111111", "22222222"]
    for box, text in zip(window.seed32_inputs, original_words):
        box.setText(text)
    window.reidentify_1_pk_npc.setChecked(True)
    window._latest_preview_frame = object()

    window.reidentify_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    assert capture_counts == [20]
    assert [box.text() for box in window.seed32_inputs] == original_words
    assert window.advances_value.text() == "43"


def test_reidentify_noisy_uses_tracked_advances_before_stopping_tracking(app, monkeypatch):
    window = MainWindow()
    observation = BlinkObservation.from_sequences([], [0, 12, 24])
    window.reidentify_1_pk_npc.setChecked(True)
    window._tracked_advances = 120_000
    window.max_advances.setText("100000")
    window._latest_preview_frame = object()
    search_ranges: list[tuple[int, int]] = []

    def fake_capture(*_args, **_kwargs):
        return observation

    def fake_noisy(_state, _observation, **kwargs):
        search_ranges.append((kwargs["search_min"], kwargs["search_max"]))
        return ProjectXsReidentifyResult(
            state=SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD),
            observation=observation,
            advances=110_000,
        )

    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation_noisy", fake_noisy)
    for box, text in zip(window.seed32_inputs, ["12345678", "9ABCDEF0", "11111111", "22222222"]):
        box.setText(text)

    window.reidentify_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    assert search_ranges == [(110_000, 100_000)]


def test_capture_seed_restores_running_preview(app, monkeypatch):
    window = MainWindow()
    observation = SimpleNamespace(offset_time=100.0)
    seed_state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 100.0)
    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.capture_player_blinks", lambda *_args, **_kwargs: observation)
    monkeypatch.setattr(
        "auto_bdsp_rng.ui.main_window.recover_seed_from_observation",
        lambda *_args, **_kwargs: SimpleNamespace(state=seed_state),
    )
    window._preview_timer.start()
    window._latest_preview_frame = object()

    window.capture_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    preview_active = window._preview_timer.isActive()
    window._preview_timer.stop()

    assert preview_active


def test_capture_seed_initializes_preview_when_no_frame_was_seen(app, monkeypatch):
    window = MainWindow()
    observation = SimpleNamespace(offset_time=100.0)
    seed_state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    preview_updates: list[str] = []
    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 100.0)
    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.capture_player_blinks", lambda *_args, **_kwargs: observation)
    monkeypatch.setattr(
        "auto_bdsp_rng.ui.main_window.recover_seed_from_observation",
        lambda *_args, **_kwargs: SimpleNamespace(state=seed_state),
    )

    def fake_update_preview() -> None:
        preview_updates.append("updated")

        def publish_frame() -> None:
            window._latest_preview_frame = object()
            window._latest_preview_source = window._preview_source

        QTimer.singleShot(10, window, publish_frame)

    monkeypatch.setattr(window, "_update_preview_frame", fake_update_preview)
    window._preview_timer.setInterval(100_000)

    window.capture_seed()
    assert window._capture_thread is None
    wait_until(lambda: window._capture_thread is not None)
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    assert preview_updates == ["updated"]
    assert window._latest_preview_frame is not None


def test_reidentify_restores_running_preview(app, monkeypatch):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    observation = BlinkObservation.from_sequences([0, 1, 0], [0, 12, 24])
    state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.capture_player_blinks", lambda *_args, **_kwargs: observation)
    monkeypatch.setattr(
        "auto_bdsp_rng.ui.main_window.reidentify_seed_from_observation",
        lambda *_args, **_kwargs: ProjectXsReidentifyResult(state=state, observation=observation, advances=42),
    )
    for box, text in zip(window.seed32_inputs, ["12345678", "9ABCDEF0", "11111111", "22222222"]):
        box.setText(text)
    window._preview_timer.start()
    window._latest_preview_frame = object()

    window.reidentify_seed()
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    preview_active = window._preview_timer.isActive()
    window._preview_timer.stop()

    assert preview_active


def test_reidentify_initializes_preview_when_no_frame_was_seen(app, monkeypatch):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    observation = BlinkObservation.from_sequences([0, 1, 0], [0, 12, 24])
    state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    preview_updates: list[str] = []
    monkeypatch.setattr("auto_bdsp_rng.ui.main_window.capture_player_blinks", lambda *_args, **_kwargs: observation)
    monkeypatch.setattr(
        "auto_bdsp_rng.ui.main_window.reidentify_seed_from_observation",
        lambda *_args, **_kwargs: ProjectXsReidentifyResult(state=state, observation=observation, advances=42),
    )
    for box, text in zip(window.seed32_inputs, ["12345678", "9ABCDEF0", "11111111", "22222222"]):
        box.setText(text)

    def fake_update_preview() -> None:
        preview_updates.append("updated")

        def publish_frame() -> None:
            window._latest_preview_frame = object()
            window._latest_preview_source = window._preview_source

        QTimer.singleShot(10, window, publish_frame)

    monkeypatch.setattr(window, "_update_preview_frame", fake_update_preview)
    window._preview_timer.setInterval(100_000)

    window.reidentify_seed()
    assert window._capture_thread is None
    wait_until(lambda: window._capture_thread is not None)
    window._capture_thread.join(timeout=2)
    window._poll_capture_thread()

    assert preview_updates == ["updated"]
    assert window._latest_preview_frame is not None


def test_main_window_loads_project_xs_config_fields(app, monkeypatch, tmp_path):
    config_dir = tmp_path / "project_xs_configs"
    config_dir.mkdir()
    (config_dir / "config_bebe.json").write_text(
        """{
    "MonitorWindow": true,
    "WindowPrefix": "PotPlayer",
    "image": "./images/bebe/eye2.png",
    "view": [516, 377, 38, 53],
    "thresh": 0.7,
    "white_delay": 0.0,
    "advance_delay": 0,
    "advance_delay_2": 0,
    "npc": 1,
    "pokemon_npc": 0,
    "timeline_npc": 0,
    "crop": [0, 0, 0, 0],
    "camera": 0,
    "display_percent": 80
}
""",
        encoding="utf-8",
    )
    monkeypatch.setattr(main_window_module, "PROJECT_XS_CONFIGS", config_dir)
    window = MainWindow()
    index = window.config_combo.findText("config_bebe.json")
    assert index >= 0
    window.config_combo.setCurrentIndex(index)

    assert window.window_prefix.text() == "PotPlayer"
    assert window.monitor_window.isChecked() is True
    assert window.x.text() == "516"
    assert window.y.text() == "377"
    assert window.w.text() == "38"
    assert window.h.text() == "53"
    assert window.threshold.value() == 0.7


def test_main_window_header_shows_auto_rng_runtime_status(app):
    window = MainWindow()

    assert not hasattr(window, "language_combo")
    assert not hasattr(window, "language_label")
    assert not hasattr(window, "seed_badge")
    assert window.auto_loop_badge.text() == "循环 0"
    assert window.auto_phase_badge.text() == "阶段 空闲"
    assert window.auto_advance_badge.text() == "advance 0"

    window.auto_rng_tab.autoProgressChanged.emit(AutoRngProgress(phase=AutoRngPhase.REIDENTIFY))
    assert window.auto_phase_badge.text() == "阶段 校正位置"

    window.auto_rng_tab.autoProgressChanged.emit(
        AutoRngProgress(
            phase=AutoRngPhase.RUN_HIT_SCRIPT,
            loop_index=3,
            current_advances=4567,
        )
    )

    assert window.auto_loop_badge.text() == "循环 3"
    assert window.auto_phase_badge.text() == "阶段 运行撞闪脚本"
    assert window.auto_advance_badge.text() == "advance 4567"


def test_main_window_has_auto_rng_tab(app):
    window = MainWindow()

    assert window.tabs.count() == 7
    assert window.tabs.tabText(0) == "自动定点乱数"
    assert window.tabs.tabText(1) == "自动 TID 乱数"
    assert window.tabs.tabText(5) == "轮次记录"
    assert window.tabs.tabText(6) == "OCR 设置"
    assert hasattr(window, "id_tab")


def test_id_panel_syncs_seed_pair_and_generates_results(app):
    window = MainWindow()

    _set_bdsp_seed(window)
    window._sync_state32_from_bdsp_seed64()

    assert [box.text() for box in window.id_tab.seed_inputs] == ["123456789ABCDEF0", "1111111122222222"]

    window.id_tab.seed_inputs[0].setText("AAAAAAAA55555555")
    window.id_tab.seed_inputs[1].setText("33333333CCCCCCCC")
    window.id_tab._emit_seed_changed()

    assert [box.text() for box in window.bdsp_seed64_inputs] == ["AAAAAAAA55555555", "33333333CCCCCCCC"]

    window.id_tab.max_advances.setValue(3)
    window.id_tab.generate_results()
    wait_search(window.id_tab._search)

    assert window.id_tab.table.rowCount() == 3
    assert window.id_tab.table.columnCount() == 5


def test_auto_rng_panel_blocks_start_when_required_script_parameter_is_missing(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text("_闪帧 = 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path)
    emitted = []
    panel.startRequested.connect(lambda payload: emitted.append(payload))
    panel.hit_script_combo.setCurrentIndex(panel.hit_script_combo.findText("谢米.txt"))

    panel.start_button.click()

    assert emitted == []
    assert "缺少必需参数 _目标帧数" in panel.log_view.toPlainText()


def test_auto_rng_start_button_uses_primary_toolbutton_style(app):
    window = MainWindow()

    assert window.auto_rng_tab.start_button.isEnabled()
    assert window.auto_rng_tab.start_button.objectName() == "PrimaryButton"
    assert "QToolButton#PrimaryButton" in window.styleSheet()


def test_profile_version_syncs_auto_rng_target_choices(app):
    window = MainWindow()

    window._set_profile_version(main_window_module.GameVersion.SP)

    assert window.auto_rng_tab._target_version == main_window_module.GameVersion.SP
    form = window.auto_rng_tab.target_form
    form.category_combo.setCurrentIndex(form.category_combo.findData("ramanasParkPureSpace"))
    bird_descriptions = [
        form.encounter_combo.itemData(index).description
        for index in range(form.encounter_combo.count())
        if form.encounter_combo.itemData(index).description in {"Articuno", "Zapdos", "Moltres"}
    ]
    assert bird_descriptions == ["Articuno", "Zapdos", "Moltres"]


def test_main_window_restores_profile_settings(app, tmp_path):
    settings = _profile_settings(tmp_path)
    settings.setValue("name", "Pearl main")
    settings.setValue("tid", 24680)
    settings.setValue("sid", 13579)
    settings.setValue("version", main_window_module.GameVersion.SP.value)
    settings.setValue("national_dex", True)
    settings.setValue("shiny_charm", True)
    settings.setValue("oval_charm", True)

    window = MainWindow(profile_settings=settings)

    assert window.profile_name.text() == "Pearl main"
    assert window.tid.text() == "24680"
    assert window.sid.text() == "13579"
    assert window.tsv.text() == str(24680 ^ 13579)
    assert window._profile_version == main_window_module.GameVersion.SP
    assert window.profile_game_value.text() == "明亮珍珠"
    assert window.auto_rng_tab._target_version == main_window_module.GameVersion.SP
    assert window.national_dex.isChecked()
    assert window.shiny_charm.isChecked()
    assert window.oval_charm.isChecked()


def test_main_window_saves_profile_settings_on_close(app, tmp_path):
    settings = _profile_settings(tmp_path)
    window = MainWindow(profile_settings=settings)
    window.profile_name.setText("Diamond main")
    window.tid.setText("11111")
    window.sid.setText("22222")
    window.national_dex.setChecked(True)
    window.shiny_charm.setChecked(False)
    window.oval_charm.setChecked(True)
    window._set_profile_version(main_window_module.GameVersion.BD)

    window.close()

    assert settings.value("name") == "Diamond main"
    assert int(settings.value("tid")) == 11111
    assert int(settings.value("sid")) == 22222
    assert settings.value("version") == main_window_module.GameVersion.BD.value
    assert settings.value("national_dex", type=bool)
    assert not settings.value("shiny_charm", type=bool)
    assert settings.value("oval_charm", type=bool)


def test_auto_rng_panel_emits_config_when_starting_with_valid_scripts(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("_目标帧数 = 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text("_瞬移精灵槽位 = 1\nA 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    emitted: list[AutoRngConfig] = []
    panel.startRequested.connect(lambda config: emitted.append(config))
    panel.hit_script_combo.setCurrentIndex(panel.hit_script_combo.findText("谢米.txt"))
    panel.fixed_delay.setValue(1200)
    panel.max_wait_frames.setValue(300)

    panel.start_button.click()

    assert len(emitted) == 1
    config = emitted[0]
    assert isinstance(config, AutoRngConfig)
    assert config.script_dir == tmp_path
    assert config.seed_script_path == tmp_path / "BDSP测种.txt"
    assert config.advance_script_path == tmp_path / "bdsp过帧.txt"
    assert config.hit_script_path == tmp_path / "谢米.txt"
    assert config.fixed_delay == 1200
    assert config.max_wait_frames == 300
    assert config.start_phase == AutoRngPhase.RUN_SEED_SCRIPT
    assert config.reseed_threshold_frames == 900_000
    assert config.min_final_flash_frames == 5


def test_auto_rng_panel_can_start_from_capture_seed_via_menu(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("_目标帧数 = 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text(
        "_闪帧 = 100\n_瞬移精灵槽位 = 1\n",
        encoding="utf-8",
    )
    panel = AutoRngPanel(script_dir=tmp_path)
    emitted: list[AutoRngConfig] = []
    panel.startRequested.connect(lambda config: emitted.append(config))
    panel.hit_script_combo.setCurrentIndex(panel.hit_script_combo.findText("谢米.txt"))

    panel.start_from_capture_action.trigger()

    assert len(emitted) == 1
    assert emitted[0].start_phase == AutoRngPhase.CAPTURE_SEED
    assert emitted[0].seed_script_path == tmp_path / "BDSP测种.txt"


def test_auto_rng_panel_can_start_from_reidentify_via_menu(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("_目标帧数 = 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text(
        "_闪帧 = 100\n_瞬移精灵槽位 = 1\n",
        encoding="utf-8",
    )
    panel = AutoRngPanel(script_dir=tmp_path)
    emitted: list[AutoRngConfig] = []
    panel.startRequested.connect(lambda config: emitted.append(config))
    panel.hit_script_combo.setCurrentIndex(panel.hit_script_combo.findText("谢米.txt"))

    assert panel.start_from_reidentify_action.text() == "从校正开始"
    panel.start_from_reidentify_action.trigger()

    assert len(emitted) == 1
    assert emitted[0].start_phase == AutoRngPhase.REIDENTIFY


def test_main_window_reidentify_start_requires_existing_seed(app, tmp_path, monkeypatch):
    window = MainWindow()
    config = AutoRngConfig(script_dir=tmp_path, start_phase=AutoRngPhase.REIDENTIFY)
    started: list[object] = []
    warnings: list[str] = []
    monkeypatch.setattr(window.auto_rng_tab, "run_with_runner", started.append)
    monkeypatch.setattr(main_window_module.QMessageBox, "warning", lambda _parent, _title, text: warnings.append(text))
    for box in window.seed32_inputs:
        box.clear()

    window._start_auto_rng(config)

    assert not started
    assert warnings
    assert "从校正开始需要先填入有效 Seed" in warnings[0]
    assert "reidentify" not in warnings[0].lower()


def test_main_window_exposes_shiny_threshold_calibration_button_on_seed_capture_tab(app):
    window = MainWindow()

    assert window.calibrate_shiny_threshold_button.text() == "校准闪光判定"


def test_shiny_threshold_calibration_rejects_concurrent_ocr_activity(app, monkeypatch):
    window = MainWindow()
    warnings = []
    window._ocr_warmup_running = True
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, message: warnings.append((title, message)),
    )

    window.calibrate_shiny_threshold()

    assert window._shiny_calibration_worker is None
    window._refresh_shiny_calibration_button_state()
    assert not window.calibrate_shiny_threshold_button.isEnabled()
    assert not window.auto_rng_tab.shiny_calibration_button.isEnabled()
    assert warnings == [
        (
            "OCR 正在使用",
            "请等待当前 OCR 预热、识别或测试完成后再校准闪光判定。",
        )
    ]


@pytest.mark.parametrize("use_task_button", [False, True])
def test_shiny_threshold_calibration_runs_in_background_without_wait_cursor(app, monkeypatch, use_task_button):
    window = MainWindow()
    cursor_states: list[bool] = []
    shown: list[float] = []

    def fake_measure_keyword_interval(*_args, **_kwargs):
        cursor_states.append(QApplication.overrideCursor() is not None)
        time.sleep(0.15)
        return SimpleNamespace(interval_seconds=2.5)

    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure_keyword_interval)
    monkeypatch.setattr(window, "_show_shiny_threshold_dialog", lambda interval: shown.append(interval))

    started_at = time.monotonic()
    button = window.auto_rng_tab.shiny_calibration_button if use_task_button else window.calibrate_shiny_threshold_button
    button.click()
    elapsed = time.monotonic() - started_at

    assert elapsed < 0.1
    assert "[闪光判定校准] 开始监控" in window.auto_rng_tab.log_view.toPlainText()
    assert window.calibrate_shiny_threshold_button.text() == "停止校准"
    assert window.auto_rng_tab.shiny_calibration_button.text() == "停止校准"
    for _ in range(20):
        if shown:
            break
        QTest.qWait(50)
    assert cursor_states == [False]
    assert shown == [2.5]
    assert window.calibrate_shiny_threshold_button.text() == "校准闪光判定"
    assert window.auto_rng_tab.shiny_calibration_button.text() == "校准闪光判定"


def test_starter_shiny_threshold_calibration_uses_two_stage_regions(app, monkeypatch):
    window = MainWindow()
    record = next(
        item for item in main_window_module.get_static_encounters()
        if item.template.species == 387
    )
    window.auto_rng_tab.set_targets([(record, StateFilter(), "any")])
    slices: list[object] = []
    calls: list[dict[str, object]] = []
    shown: list[float] = []

    class FakeFrame:
        shape = (1080, 1920, 3)

        def __getitem__(self, key):
            slices.append(key)
            return key

    def fake_measure_keyword_interval(capture_frame, _read_text, **kwargs):
        capture_frame()
        kwargs["second_capture_frame"]()
        calls.append(kwargs)
        return SimpleNamespace(interval_seconds=2.5)

    monkeypatch.setattr(window, "_ocr_region_config", OcrRegionConfig)
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _config: FakeFrame())
    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure_keyword_interval)
    monkeypatch.setattr(window, "_show_shiny_threshold_dialog", lambda interval: shown.append(interval))

    window.calibrate_shiny_threshold()

    for _ in range(20):
        if shown:
            break
        QTest.qWait(50)

    assert shown == [2.5]
    assert len(calls) == 1
    assert calls[0]["first_keyword"] == ("去吧", "上吧")
    assert calls[0]["second_keyword"] == ("战斗", "戰鬥")
    assert callable(calls[0]["second_capture_frame"])
    assert slices == [
        (slice(540, 1080, None), slice(0, 1920, None)),
        (slice(620, 715, None), slice(1540, 1710, None)),
    ]
    assert "开始监控 去吧/上吧 -> 战斗按钮出现" in window.auto_rng_tab.log_view.toPlainText()


def test_auto_rng_panel_includes_editable_shiny_threshold_in_config(app, tmp_path):
    (tmp_path / "BDSP测种.txt").write_text("A 100\n", encoding="utf-8")
    (tmp_path / "bdsp过帧.txt").write_text("_目标帧数 = 100\n", encoding="utf-8")
    (tmp_path / "谢米.txt").write_text("_闪帧 = 100\n", encoding="utf-8")
    panel = AutoRngPanel(script_dir=tmp_path)
    panel.hit_script_combo.setCurrentIndex(panel.hit_script_combo.findText("谢米.txt"))
    panel.shiny_threshold_seconds.setValue(2.8)

    config = panel.build_config()

    assert config.shiny_threshold_seconds == 2.8


def test_auto_rng_panel_defaults_shiny_threshold_to_four_seconds_without_saved_setting(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))

    assert panel.shiny_threshold_seconds.value() == 4.0
    assert panel.build_config().shiny_threshold_seconds == 4.0


def test_auto_rng_panel_restores_saved_shiny_threshold(app, tmp_path):
    settings = _auto_rng_settings(tmp_path)
    settings.setValue("shiny_threshold", 2.5)

    panel = AutoRngPanel(script_dir=tmp_path, settings=settings)

    assert panel.shiny_threshold_seconds.value() == 2.5
    assert panel.build_config().shiny_threshold_seconds == 2.5


def test_auto_rng_panel_has_target_button_and_no_old_main_regions(app):
    panel = AutoRngPanel()
    group_titles = {group.title() for group in panel.findChildren(QGroupBox)}

    assert "目标精灵设置" not in group_titles
    assert "运行摘要" not in group_titles
    assert "定点目标 / 存档信息 / 个体筛选" not in group_titles
    assert "候选结果" not in group_titles
    assert hasattr(panel, "candidate_table")
    assert panel.candidate_table.isHidden()
    assert not panel.candidate_section.isHidden()
    assert not panel.candidate_empty_label.isHidden()
    assert not hasattr(panel, "search_target_summary")
    assert hasattr(panel, "target_button")
    assert panel.target_button.text() == "目标设置"
    assert panel.target_button.toolTip() == "打开目标精灵设置"
    assert not hasattr(panel, "parameter_preview")
    assert not hasattr(panel, "preview_button")
    assert panel.log_view.isReadOnly() is True
    labels = {label.text() for label in panel.findChildren(QLabel)}
    assert "重新测 seed 阈值" not in labels
    assert "最小 final flash frames" not in labels


def test_auto_rng_panel_keeps_hidden_message_mirror_and_live_runtime_card(app):
    panel = AutoRngPanel()
    group_titles = {group.title() for group in panel.findChildren(QGroupBox)}

    assert "运行摘要" not in group_titles
    assert panel.runtime_card.property("state") == "idle"
    assert panel.runtime_phase_label.text() == "待完成配置"
    assert panel.runtime_round_label.text() == "任务已停止"
    assert panel.runtime_script_summary.isHidden()
    assert not panel.script_group.isHidden()
    assert panel.runtime_current_value.text() == "—"
    assert panel.runtime_target_value.text() == "—"
    assert panel.runtime_remaining_value.text() == "—"
    assert panel.runtime_delay_value.text() == "—"
    assert panel.target_data_button.text() == "查看目标数据"
    assert panel.view_round_button is panel.runtime_log_button
    assert panel.log_group.maximumWidth() == 16777215
    assert panel.log_group.title() == ""
    assert panel.log_group.isHidden()
    assert panel.log_view.isHidden()
    assert panel.latest_log_time_label.text() == "—"
    assert panel.latest_log_label.text() == "暂无消息"
    assert panel.view_log_button.text() == "完整日志"
    assert panel.content_grid.itemAtPosition(1, 0).widget() is panel.log_group
    index = panel.content_grid.indexOf(panel.log_group)
    assert index >= 0
    row, column, row_span, column_span = panel.content_grid.getItemPosition(index)
    assert (row, column, row_span, column_span) == (1, 0, 1, 2)
    assert panel.content_grid.itemAtPosition(0, 0).widget() is panel.config_panel
    assert panel.overview.isAncestorOf(panel.target_summary_group)
    assert panel.overview.isAncestorOf(panel.runtime_card)
    assert not hasattr(panel, "local_views")


def test_auto_rng_target_data_and_script_shortcuts_use_existing_workspaces(
    app,
    tmp_path,
    monkeypatch,
):
    window = MainWindow(profile_settings=_profile_settings(tmp_path))
    window.tabs.setCurrentWidget(window.auto_rng_tab)

    window.auto_rng_tab.target_data_button.click()
    assert window.tabs.currentWidget() is window.bdsp_tab

    script = tmp_path / "快捷编辑.txt"
    script.write_text("A 100\n", encoding="utf-8")
    combo = window.auto_rng_tab.hit_script_combo
    combo.addItem(script.name, str(script))
    combo.setCurrentIndex(combo.findData(str(script)))
    loaded = []
    monkeypatch.setattr(window.easycon_tab, "load_script", loaded.append)
    window.tabs.setCurrentWidget(window.auto_rng_tab)

    window.auto_rng_tab.script_edit_buttons[combo].click()

    assert loaded == [script]
    assert window.tabs.currentWidget() is window.easycon_tab


def test_automation_script_shortcut_keeps_dirty_same_script_and_honors_cancel(
    app,
    tmp_path,
    monkeypatch,
):
    window = MainWindow(profile_settings=_profile_settings(tmp_path))
    current = tmp_path / "当前.txt"
    other = tmp_path / "其他.txt"
    current.write_text("A 100\n", encoding="utf-8")
    other.write_text("B 100\n", encoding="utf-8")
    window.easycon_tab.current_script_path = current
    window.easycon_tab.editor.setPlainText("尚未保存的内容")
    loaded = []
    monkeypatch.setattr(window.easycon_tab, "load_script", loaded.append)

    window.tabs.setCurrentWidget(window.auto_rng_tab)
    window._open_automation_script_editor(current)

    assert loaded == []
    assert window.tabs.currentWidget() is window.easycon_tab
    assert window.easycon_tab.editor.toPlainText() == "尚未保存的内容"

    monkeypatch.setattr(
        window,
        "_confirm_unsaved_easycon_script",
        lambda *, action_text="关闭程序": action_text != "打开其他脚本",
    )
    window.tabs.setCurrentWidget(window.auto_rng_tab)
    window._open_automation_script_editor(other)
    editor_text = window.easycon_tab.editor.toPlainText()
    window.easycon_tab._saved_editor_text = editor_text

    assert loaded == []
    assert window.tabs.currentWidget() is window.auto_rng_tab
    assert editor_text == "尚未保存的内容"


def test_automation_script_shortcut_stays_put_when_script_is_not_utf8(
    app,
    tmp_path,
    monkeypatch,
):
    window = MainWindow(profile_settings=_profile_settings(tmp_path))
    current = tmp_path / "当前.txt"
    invalid = tmp_path / "编码错误.txt"
    current.write_text("A 100\n", encoding="utf-8")
    invalid.write_bytes(b"\xff\xfe\x00")
    window.easycon_tab.current_script_path = current
    window.easycon_tab.current_script_name = current.name
    window.easycon_tab._saved_editor_text = "A 100\n"
    window.easycon_tab.editor.setPlainText("A 100\n")
    warnings = []
    monkeypatch.setattr(
        QMessageBox,
        "warning",
        lambda *args, **kwargs: warnings.append((args, kwargs)),
    )
    window.tabs.setCurrentWidget(window.auto_rng_tab)

    window._open_automation_script_editor(invalid)

    assert warnings
    assert window.tabs.currentWidget() is window.auto_rng_tab
    assert window.easycon_tab.current_script_path == current
    assert window.easycon_tab.editor.toPlainText() == "A 100\n"


@pytest.mark.parametrize(
    ("choice", "should_save", "should_open"),
    (
        (QMessageBox.StandardButton.Save, True, True),
        (QMessageBox.StandardButton.Discard, False, True),
        (QMessageBox.StandardButton.Cancel, False, False),
    ),
)
def test_automation_script_shortcut_honors_unsaved_choice(
    app,
    tmp_path,
    monkeypatch,
    choice,
    should_save,
    should_open,
):
    window = MainWindow(profile_settings=_profile_settings(tmp_path))
    current = tmp_path / "当前.txt"
    other = tmp_path / "其他.txt"
    current.write_text("A 100\n", encoding="utf-8")
    other.write_text("B 100\n", encoding="utf-8")
    window.easycon_tab.current_script_path = current
    window.easycon_tab._saved_editor_text = "A 100\n"
    window.easycon_tab.editor.setPlainText("尚未保存的内容")
    saved = []
    loaded = []

    monkeypatch.setattr(QMessageBox, "question", lambda *args, **kwargs: choice)
    monkeypatch.setattr(
        window.easycon_tab,
        "save_script",
        lambda: saved.append(current) or current,
    )

    def load(path):
        loaded.append(path)
        window.easycon_tab.current_script_path = path
        return True

    monkeypatch.setattr(window.easycon_tab, "load_script", load)
    window.tabs.setCurrentWidget(window.auto_rng_tab)

    window._open_automation_script_editor(other)

    assert bool(saved) is should_save
    assert loaded == ([other] if should_open else [])
    expected_page = window.easycon_tab if should_open else window.auto_rng_tab
    assert window.tabs.currentWidget() is expected_page
    window.easycon_tab._saved_editor_text = window.easycon_tab.editor.toPlainText()


def test_auto_rng_page_uses_compact_toolbar_and_resizable_left_sidebar(app, tmp_path):
    panel = AutoRngPanel(
        script_dir=tmp_path,
        settings=_auto_rng_settings(tmp_path),
    )

    assert 56 <= panel.toolbar.maximumHeight() <= 64
    assert panel.mode_combo.width() == 120
    assert panel.loop_count.width() == 70
    assert panel.start_button.height() == 34
    assert panel.stop_button.height() == 34
    assert panel.config_panel.minimumWidth() == 280
    assert panel.config_panel.maximumWidth() > panel.config_panel.minimumWidth()
    assert panel.strategy_group.minimumHeight() < 400
    assert panel.strategy_group.sizePolicy().verticalPolicy() == QSizePolicy.Policy.Preferred
    assert panel.strategy_group.maximumHeight() == 16777215  # 未设固定高度
    assert panel.script_group.maximumHeight() == 16777215  # 未设固定高度
    assert panel.max_advances.width() == 156
    assert panel.delay_settings_button.size().toTuple() == (156, 32)
    assert panel.delay_settings_button._strategy_text == "固定 delay"
    assert panel.delay_settings_button._estimate_text == "100"
    assert panel.delay_settings_button.text() == "固定 delay · 下轮 100"
    assert panel.delay_active_label.text() == "下轮预计 100 帧"
    assert panel.runtime_card.minimumHeight() == 0
    assert panel.runtime_card.maximumHeight() == 16777215
    assert isinstance(panel.debug_output_check, CheckmarkCheckBox)
    assert isinstance(panel.escape_continue_check, CheckmarkCheckBox)
    assert panel.seed_script_combo.minimumWidth() == 0
    assert panel.config_contents.layout().spacing() == 10
    assert panel.strategy_form.verticalSpacing() == 8
    script_layout = panel.script_group.layout()
    assert script_layout.contentsMargins().top() == 0
    assert all(script_layout.indexOf(panel.script_picker_widgets[combo]) >= 0 for combo in panel._script_combos())
    target_tags = panel.findChild(QWidget, "TargetTags")
    assert target_tags is not None
    assert target_tags.parentWidget() is panel.target_name_label.parentWidget()
    config_layout = panel.config_contents.layout()
    assert panel.task_config_card.isAncestorOf(panel.config_groups)
    assert panel.config_groups.pages["basic"].isAncestorOf(panel.script_group)
    assert panel.config_groups.pages["shiny"].isAncestorOf(panel.shiny_threshold_seconds)
    assert config_layout.itemAt(config_layout.count() - 1).spacerItem() is not None
    assert panel.runtime_script_card.isHidden()
    assert panel.config_footer.isHidden()
    assert panel.more_strategy_button.isHidden()
    assert panel.refresh_scripts_button.text() == "刷新"
    assert panel.refresh_scripts_button.toolTip() == "刷新脚本列表"
    assert not any(button.text() == "参数预览" for button in panel.findChildren(QPushButton))


def test_auto_rng_page_surfaces_start_readiness_and_dirty_config(app, tmp_path):
    panel = AutoRngPanel(
        script_dir=tmp_path,
        settings=_auto_rng_settings(tmp_path),
    )

    assert panel.toolbar_status.text() == "待选择 · 过帧、撞闪"
    assert panel.toolbar_status.property("state") == "warning"
    assert panel.script_status_label.text() == "待配置 · 缺少 2 项"
    assert panel.runtime_description_label.text() == "请先选择过帧、撞闪脚本；下方已标出缺项。"

    for combo, name in (
        (panel.advance_script_combo, "advance.txt"),
        (panel.hit_script_combo, "hit.txt"),
    ):
        combo.addItem(name, str(tmp_path / name))
        combo.setCurrentIndex(combo.count() - 1)

    assert panel.script_status_label.text() == "脚本已就绪"
    assert panel.script_status_label.property("state") == "ready"
    assert panel.toolbar_status.text() == "有未保存修改"
    assert panel.config_saved_label.text() == "已保存"
    assert panel.script_save_state_label.text() == "有未保存修改"

    panel.save_scripts_button.click()

    assert panel.toolbar_status.text() == "配置已就绪"

    panel._set_config_saved(False)

    assert panel.save_config_button.property("state") == "dirty"
    assert panel.toolbar_status.text() == "有未保存修改"


def test_auto_rng_missing_script_shortcut_reveals_and_focuses_field(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    panel.resize(1126, 740)
    panel.show()
    assert not panel.script_group.isHidden()
    panel.config_panel.verticalScrollBar().setValue(0)
    app.processEvents()
    panel.runtime_setup_button.click()
    app.processEvents()
    assert not panel.script_group.isHidden()
    assert panel.advance_script_combo.hasFocus()
    assert panel.advance_script_combo.property("missing") is True

    for combo in (panel.advance_script_combo, panel.hit_script_combo):
        combo.addItem("configured.txt", str(tmp_path / "configured.txt"))
        combo.setCurrentIndex(combo.count() - 1)
    assert panel.runtime_setup_button.isHidden()
    assert panel.runtime_phase_label.text() == "等待开始"
    panel.escape_continue_check.setChecked(True)
    assert "逃跑" in panel.toolbar_status.text()
    panel.runtime_setup_button.click()
    assert panel.escape_script_combo.hasFocus()


def test_auto_rng_progress_preserves_selected_configuration_group_and_stop_priority(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    panel.config_groups.select_group("transition")
    panel.apply_progress(AutoRngProgress(phase=AutoRngPhase.CAPTURE_SEED))
    panel.apply_progress(AutoRngProgress(phase=AutoRngPhase.SEARCH_TARGET))
    assert panel.config_groups.stack.currentWidget() is panel.config_groups.pages["transition"]
    panel.config_groups.select_group("basic")
    assert not panel.script_group.isHidden()
    panel.set_preparing(True)
    assert panel.toolbar_status.text() == "正在准备 · 请稍候"
    try:
        assert panel.request_stop()
        assert panel.toolbar_status.text() == "正在停止 · 请稍候"
        assert not panel.start_button.isEnabled()
        assert not panel.stop_button.isEnabled()
    finally:
        panel.set_preparing(False)
    panel.apply_progress(AutoRngProgress(phase=AutoRngPhase.COMPLETED))
    assert panel.runtime_card.property("state") == "completed"
    assert panel.toolbar_status.text() == "流程已完成 · 可查看轮次"
    panel.apply_progress(AutoRngProgress(
        phase=AutoRngPhase.FAILED, log_message=LogMessage("没有可用画面", summary="没有可用画面"),
    ))
    assert panel.runtime_card.property("state") == "failed"
    assert panel.runtime_description_label.text() == "没有可用画面"


def test_auto_rng_negative_remaining_keeps_value_and_explains_passed_trigger(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    panel.apply_progress(AutoRngProgress(
        phase=AutoRngPhase.FINAL_WAIT,
        current_advances=1500,
        trigger_advances=1200,
    ))
    assert panel.runtime_remaining_value.text() == "-300 帧"
    assert panel.runtime_description_label.text() == "启动点已过去 300 帧；请留意后续阶段和日志。"


def test_auto_rng_workspace_keeps_configuration_and_running_candidates_in_view(app, tmp_path, monkeypatch):
    window = MainWindow(profile_settings=_profile_settings(tmp_path))
    from PySide6.QtCore import QRect
    monkeypatch.setattr(window, "_screen_available_geometry", lambda: QRect(0, 0, 1800, 1100))
    window.resize(1150, 900)
    window.tabs.setCurrentWidget(window.auto_rng_tab)
    window.show()
    app.processEvents()
    panel = window.auto_rng_tab
    assert not panel.script_group.isHidden()
    app.processEvents()
    viewport = panel.config_panel.viewport()

    def within_view(widget):
        position = widget.mapTo(viewport, QPoint(0, 0))
        assert position.y() >= 0
        assert position.y() + widget.height() <= viewport.height()

    within_view(panel.runtime_card)
    assert panel.config_panel.isAncestorOf(panel.config_groups)
    assert panel.config_panel.isAncestorOf(panel.script_group)
    within_view(panel.target_summary_group)
    panel.apply_progress(AutoRngProgress(phase=AutoRngPhase.FINAL_WAIT))
    panel.set_candidate_targets([
        SimpleNamespace(advances=1000 + i, shiny=0, nature=0, ivs=(31,) * 6)
        for i in range(25)
    ], locked_index=24)
    panel.runtime_details_toggle.click()
    app.processEvents()
    viewport = panel.runtime_panel.viewport()
    assert panel.runtime_dialog.isVisible()
    within_view(panel.candidate_table)
    assert panel.candidate_table.item(0, 0).text() == "已锁定"
    panel.candidate_table.setFocus()
    QTest.keyClick(panel.candidate_table, Qt.Key.Key_PageDown)
    assert panel.candidate_table.verticalScrollBar().value() > 0
    panel.config_groups.select_group("continuation")
    app.processEvents()
    within_view(panel.candidate_table)


def test_auto_rng_configuration_groups_scroll_inside_fixed_sidebar(app, tmp_path):
    panel = AutoRngPanel(
        script_dir=tmp_path,
        settings=_auto_rng_settings(tmp_path),
    )
    panel.resize(1126, 700)
    panel.show()
    app.processEvents()

    assert panel.config_panel.horizontalScrollBarPolicy() == Qt.ScrollBarPolicy.ScrollBarAlwaysOff
    assert panel.config_contents.minimumSizeHint().width() <= panel.config_panel.viewport().width()
    for group, field in (
        ("basic", panel.seed_script_combo),
        ("shiny", panel.reverse_field),
        ("transition", panel.reseeding_threshold),
        ("continuation", panel.sync_field),
    ):
        panel.config_groups.select_group(group)
        app.processEvents()
        panel.config_panel.ensureWidgetVisible(field)
        app.processEvents()
        assert field.isVisible()
        assert panel.config_panel.horizontalScrollBar().maximum() == 0

    panel.config_panel.ensureWidgetVisible(panel.save_task_button)
    app.processEvents()
    save_top = panel.save_task_button.mapTo(panel.config_panel.viewport(), QPoint(0, 0)).y()
    assert 0 <= save_top
    assert save_top + panel.save_task_button.height() <= panel.config_panel.viewport().height()


def test_auto_rng_content_is_added_directly_below_toolbar(app):
    panel = AutoRngPanel()

    content = panel.layout().itemAt(1).widget()

    assert content is not None
    assert content.objectName() == "AutoRngContent"
    assert content.parentWidget() is panel
    assert not hasattr(panel, "content_scroll")
    assert panel.content_grid.indexOf(panel.config_panel) >= 0
    assert not hasattr(panel, "local_views")
    assert panel.layout().itemAt(0).widget() is panel.toolbar


def test_auto_rng_target_summary_uses_chinese_compact_rows_and_scroll(app):
    panel = AutoRngPanel()
    from auto_bdsp_rng.data import get_static_encounters

    record = next(r for r in get_static_encounters() if r.description == "Shaymin")
    panel.set_targets([
        (record, StateFilter(height_min=0, height_max=0, shiny=2), "square"),
        (record, StateFilter(height_min=255, height_max=255, shiny=2), "square"),
    ])

    assert panel.target_summary_title.text() == "精灵筛选列表：谢米"
    assert panel.target_summary_labels[0].text() == "1. 异色：方闪 | 身高：0"
    assert panel.target_summary_labels[1].text() == "2. 异色：方闪 | 身高：255"
    assert "任意" not in panel.target_summary_labels[0].text()
    assert "Height" not in panel.target_summary_labels[0].text()
    assert "Weight" not in panel.target_summary_labels[0].text()
    assert panel.target_summary_scroll.verticalScrollBarPolicy() == Qt.ScrollBarPolicy.ScrollBarAsNeeded
    assert panel.target_summary_scroll.maximumHeight() <= 150


@pytest.mark.parametrize(
    ("description", "species"),
    [("Mespirit", 481), ("Cresselia", 488)],
)
def test_auto_rng_panel_build_config_reports_roamer_species(app, tmp_path, description, species):
    from auto_bdsp_rng.data import get_static_encounters

    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))
    record = next(r for r in get_static_encounters() if r.description == description)
    panel.set_targets([(record, StateFilter(), "any")])

    assert panel.build_config().target_species == species


def test_auto_rng_target_summary_describes_shiny_only_without_repetition(app):
    panel = AutoRngPanel()
    from auto_bdsp_rng.data import get_static_encounters

    record = next(r for r in get_static_encounters() if r.description == "Shaymin")
    panel.set_targets([(record, StateFilter(shiny=3), "shiny")])

    assert panel.target_summary_labels[0].text() == "1. 异色：仅异色"


def test_auto_rng_target_summary_scrolls_when_many_conditions(app):
    panel = AutoRngPanel()
    from auto_bdsp_rng.data import get_static_encounters

    record = next(r for r in get_static_encounters() if r.description == "Shaymin")
    panel.set_targets([
        (record, StateFilter(height_min=i, height_max=i, shiny=2), "square")
        for i in range(12)
    ])

    assert len(panel.target_summary_labels) == 12
    assert panel.target_summary_scroll.maximumHeight() <= 150


def test_auto_rng_panel_restores_persisted_multi_targets(app, tmp_path):
    from auto_bdsp_rng.data import get_static_encounters

    first = AutoRngPanel(script_dir=tmp_path)
    first._settings.clear()
    record = next(r for r in get_static_encounters() if r.description == "Shaymin")
    first.set_targets([
        (record, StateFilter(height_min=0, height_max=0, weight_min=10, weight_max=20, shiny=2), "square"),
        (record, StateFilter(height_min=255, height_max=255, ability=1, gender=0, shiny=2), "square"),
    ])
    first.close()
    app.processEvents()

    restored = AutoRngPanel(script_dir=tmp_path)

    targets = restored.targets()
    assert len(targets) == 2
    assert [target[0].description for target in targets] == ["Shaymin", "Shaymin"]
    assert targets[0][1].height_min == 0
    assert targets[0][1].height_max == 0
    assert targets[0][1].weight_min == 10
    assert targets[0][1].weight_max == 20
    assert targets[1][1].height_min == 255
    assert targets[1][1].height_max == 255
    assert targets[1][1].ability == 1
    assert targets[1][1].gender == 0
    assert [target[2] for target in targets] == ["square", "square"]
    assert restored.target_summary_title.text() == "精灵筛选列表：谢米"
    restored._settings.clear()


def test_auto_rng_stop_button_requests_runner_stop_immediately(app):
    panel = AutoRngPanel()
    stops: list[str] = []
    emissions: list[str] = []
    panel.stopRequested.connect(lambda: emissions.append("emitted"))
    panel._runner_worker = SimpleNamespace(stop=lambda: stops.append("stopped"))
    panel.set_preparing(True)

    panel.stop_button.click()

    assert stops == ["stopped"]
    assert emissions == ["emitted"]
    assert panel.stop_button.text() == "正在停止"
    assert not panel.stop_button.isEnabled()


def test_auto_rng_panel_apply_progress_updates_summary_and_log(app):
    panel = AutoRngPanel()
    panel.begin_runtime_cycle(2)

    panel.apply_progress(AutoRngProgress(phase=AutoRngPhase.REIDENTIFY))
    assert panel.status_badge.text() == "校正位置"

    panel.apply_progress(
        AutoRngProgress(
            phase=AutoRngPhase.RUN_HIT_SCRIPT,
            loop_index=2,
            seed_text="seed-1",
            locked_target=AutoRngTarget(raw_target_advances=1300, label="Shaymin"),
            raw_target_advances=1300,
            fixed_delay=1200,
            trigger_advances=100,
            current_advances=0,
            remaining_to_trigger=100,
            final_flash_frames=100,
            log_message=LogMessage("最终撞闪剩余 100 帧", summary="最终撞闪剩余 100 帧"),
        )
    )

    assert panel.status_badge.text() == "运行撞闪脚本"
    assert panel.runtime_card.property("state") == "active"
    assert panel.toolbar_status.property("state") == "active"
    assert panel.toolbar_status.text().startswith("运行中")
    assert panel.runtime_script_card.isHidden()
    assert not panel.script_group.isHidden()
    assert panel.previous_round_label.isHidden()
    assert panel.runtime_phase_label.text() == "运行撞闪脚本"
    assert panel.runtime_round_label.text() == "第 2 轮"
    assert panel.runtime_current_value.text() == "0"
    assert panel.runtime_target_value.text() == "1,300"
    assert panel.runtime_remaining_value.text() == "100 帧"
    assert panel.runtime_delay_value.text() == "1,200"
    assert panel.runtime_step_labels[4].property("state") == "active"
    assert panel.runtime_step_labels[3].property("state") == "completed"
    assert [label.property("state") for label in panel.runtime_step_labels[:3]] == [
        "idle",
        "idle",
        "idle",
    ]
    assert not panel.runtime_delay_state_label.isHidden()
    assert panel.config_groups.stack.currentWidget() is panel.config_groups.pages["basic"]
    panel.set_live_advances(25)
    assert panel.runtime_current_value.text() == "25"
    assert panel.runtime_remaining_value.text() == "75 帧"
    assert "当前 25" in panel.runtime_compact_values.text()
    assert "距离 75 帧" in panel.runtime_compact_values.text()
    assert "最终撞闪剩余 100 帧" in panel.log_view.toPlainText()
    assert panel.latest_log_time_label.text() != "—"


def test_auto_rng_runtime_marks_software_wait_as_advance_stage(app):
    panel = AutoRngPanel()
    panel.begin_runtime_cycle(1)
    for phase in (
        AutoRngPhase.RUN_SEED_SCRIPT,
        AutoRngPhase.CAPTURE_SEED,
        AutoRngPhase.SEARCH_TARGET,
        AutoRngPhase.DECIDE_ADVANCE,
    ):
        panel.apply_progress(AutoRngProgress(phase=phase, loop_index=1))

    assert panel.runtime_step_labels[2].property("state") == "active"

    panel.apply_progress(
        AutoRngProgress(
            phase=AutoRngPhase.FINAL_WAIT,
            loop_index=1,
            current_advances=120,
            trigger_advances=180,
            remaining_to_trigger=60,
            log_message="还需过 60 帧，由软件等待到脚本启动点",
        )
    )

    assert panel.runtime_step_labels[2].property("state") == "active"
    assert panel.runtime_step_labels[1].property("state") == "completed"
    assert panel.runtime_step_labels[3].property("state") == "idle"
    assert "软件活帧等待" in panel.runtime_step_labels[2].toolTip()

    panel.apply_progress(
        AutoRngProgress(
            phase=AutoRngPhase.FINAL_WAIT,
            loop_index=1,
            current_advances=121,
            trigger_advances=180,
            remaining_to_trigger=59,
        )
    )

    assert panel.runtime_description_label.text() != "等待新的运行数据。"
    assert "活帧" in panel.runtime_description_label.text()


def test_auto_rng_runtime_steps_only_complete_stages_visited_in_this_cycle(app):
    panel = AutoRngPanel()
    panel.begin_runtime_cycle(1)

    for phase in (
        AutoRngPhase.RUN_SEED_SCRIPT,
        AutoRngPhase.CAPTURE_SEED,
        AutoRngPhase.SEARCH_TARGET,
        AutoRngPhase.COMPLETED,
    ):
        panel.apply_progress(AutoRngProgress(phase=phase, loop_index=1))

    assert [label.property("state") for label in panel.runtime_step_labels] == [
        "completed",
        "completed",
        "idle",
        "idle",
        "idle",
        "completed",
    ]


def test_auto_rng_runtime_steps_keep_visited_calibration_when_returning_to_advance(app):
    panel = AutoRngPanel()
    panel.begin_runtime_cycle(1)

    for phase in (
        AutoRngPhase.RUN_SEED_SCRIPT,
        AutoRngPhase.CAPTURE_SEED,
        AutoRngPhase.SEARCH_TARGET,
        AutoRngPhase.DECIDE_ADVANCE,
        AutoRngPhase.RUN_ADVANCE_SCRIPT,
        AutoRngPhase.REIDENTIFY,
        AutoRngPhase.DECIDE_ADVANCE,
        AutoRngPhase.FINAL_WAIT,
    ):
        panel.apply_progress(AutoRngProgress(phase=phase, loop_index=1))

    assert panel.runtime_step_labels[2].property("state") == "active"
    assert panel.runtime_step_labels[3].property("state") == "completed"
    assert panel.runtime_step_labels[4].property("state") == "idle"


def test_auto_rng_begin_runtime_cycle_clears_previous_round_values_and_candidates(app):
    panel = AutoRngPanel()
    panel.set_candidate_targets(
        [SimpleNamespace(advances=123, shiny=0, nature=0, ivs=(1, 2, 3, 4, 5, 6))],
        locked_index=0,
    )
    panel.apply_progress(
        AutoRngProgress(
            phase=AutoRngPhase.RUN_ADVANCE_SCRIPT,
            loop_index=1,
            raw_target_advances=123,
            current_advances=10,
            remaining_to_trigger=40,
            fixed_delay=70,
        )
    )

    panel.begin_runtime_cycle(2)

    assert [label.property("state") for label in panel.runtime_step_labels] == ["idle"] * 6
    assert panel.runtime_current_value.text() == "—"
    assert panel.runtime_target_value.text() == "—"
    assert panel.runtime_remaining_value.text() == "—"
    assert panel.runtime_delay_value.text() == "—"
    assert panel.candidate_table.rowCount() == 0
    assert panel.candidate_count_label.text() == "0 条候选"


def test_auto_rng_runtime_candidates_are_capped_and_keep_locked_target_visible(app):
    panel = AutoRngPanel()
    candidates = [
        SimpleNamespace(
            advances=100 + index,
            shiny=0,
            nature=index % len(NATURES_ZH),
            ivs=(31, 30, 29, 28, 27, 26),
        )
        for index in range(25)
    ]

    panel.set_candidate_targets(candidates, locked_index=22, sync_flags=["no_sync"] * 25)

    assert not panel.candidate_section.isHidden()
    assert panel.candidate_table.rowCount() == 20
    assert panel.candidate_table.height() >= 182
    assert panel.candidate_count_label.text() == "25 条候选 · 显示 20 条"
    displayed_advances = {
        panel.candidate_table.item(row, 1).text()
        for row in range(panel.candidate_table.rowCount())
    }
    assert "122" in displayed_advances
    assert panel.candidate_table.item(0, 0).text() == "已锁定"

    panel.clear_candidate_targets()
    assert not panel.candidate_section.isHidden()
    assert not panel.candidate_empty_label.isHidden()
    assert panel.candidate_table.rowCount() == 0


def test_auto_rng_runtime_round_label_uses_count_mode(app):
    panel = AutoRngPanel()
    panel.mode_combo.setCurrentIndex(panel.mode_combo.findData("count"))
    panel.loop_count.setValue(10)

    assert panel._runtime_round_text(4) == "第 4 / 10 轮"


def test_manual_reidentify_invalid_seed_uses_chinese_error_title(app, monkeypatch):
    window = MainWindow()
    errors: list[str] = []
    monkeypatch.setattr(window, "_show_error", lambda title, _error, **_kwargs: errors.append(title))
    for box in window.seed32_inputs:
        box.clear()

    window.reidentify_seed()

    assert errors == ["校正失败"]
    window._capture_mode = "reidentify"
    assert window._capture_mode_label() == "校正捕捉"


def test_auto_rng_progress_current_advances_syncs_header_counter(app):
    window = MainWindow()
    window._advance_timer.stop()
    window._advance_step = 1
    window._tracked_advances = 990
    window._update_auto_rng_header(advances=990)

    window._apply_auto_rng_header_progress(
        AutoRngProgress(
            phase=AutoRngPhase.RUN_HIT_SCRIPT,
            loop_index=1,
            current_advances=1000,
        )
    )

    assert window._tracked_advances == 1000
    assert window.auto_advance_badge.text() == "advance 1000"
    assert not window._advance_timer.isActive()


def test_auto_seed_captured_does_not_start_local_advance_timer(app):
    window = MainWindow()
    window._advance_timer.stop()

    window._handle_auto_seed_captured(
        AutoRngSeedResult(
            seed=SeedPair64(0x1111111122222222, 0x3333333344444444),
            current_advances=1234,
            npc=0,
        )
    )

    assert window._tracked_advances == 1234
    assert window.auto_advance_badge.text() == "advance 1234"
    assert not window._advance_timer.isActive()


def test_advance_tick_catches_up_from_elapsed_time(app, monkeypatch):
    window = MainWindow()
    current_time = [100.0]
    monkeypatch.setattr(main_window_module.time, "monotonic", lambda: current_time[0])

    window._start_auto_advance_tracking(
        AutoRngSeedResult(
            seed=SeedPair64(0, 0),
            current_advances=990,
            npc=0,
            measured_at=100.0,
        )
    )
    current_time[0] = 100.0 + 10 * 1.018
    window._advance_tick()

    assert window._tracked_advances == 1000
    assert window.auto_advance_badge.text() == "advance 1000"


def test_history_panel_reverse_lookup_candidates_use_table(app):
    panel = HistoryPanel()
    state = SimpleNamespace(
        advances=1234,
        ec=0xAABBCCDD,
        pid=0x11223344,
        ivs=(31, 30, 29, 28, 27, 26),
        ability=1,
        gender=0,
        nature=0,
        shiny=2,
        height=255,
        weight=12,
    )

    panel.reverse_lookup_results([state], characteristic="非常喜欢吃东西", delays=[99])

    tables = [table for table in panel.findChildren(QTableWidget) if table.accessibleName() == "反查候选表"]
    assert len(tables) == 1
    table = tables[0]
    headers = [table.horizontalHeaderItem(column).text() for column in range(table.columnCount())]
    assert headers == [
        "#", "状态", "Adv", "实际 delay", "异色", "性格", "个性",
        "HP", "攻", "防", "特攻", "特防", "速",
        "特性", "性别", "EC", "PID", "身高", "体重",
    ]
    assert table.accessibleName() == "反查候选表"
    assert table.rowCount() == 1
    assert table.item(0, headers.index("Adv")).text() == "1234"
    assert table.item(0, headers.index("实际 delay")).text() == "99"
    assert table.item(0, headers.index("个性")).text() == "非常喜欢吃东西"
    assert table.item(0, headers.index("HP")).text() == "31"
    assert table.item(0, headers.index("EC")).text() == "AABBCCDD"
    assert table.item(0, headers.index("PID")).text() == "11223344"
    assert table.item(0, headers.index("身高")).text() == "255"
    assert table.item(0, headers.index("体重")).text() == "12"
    assert table.item(0, headers.index("异色")).background().color().name() == "#fef3c7"

    lines = [line for line in panel.text_view.toPlainText().splitlines() if line.strip()]
    reverse_lines = [line for line in lines if "反查候选" in line]
    assert len(reverse_lines) == 1
    assert "adv=1234" in reverse_lines[0]
    assert "delay=99" in reverse_lines[0]
    assert "EC=AABBCCDD" in reverse_lines[0]
    assert "PID=11223344" in reverse_lines[0]
    assert "HP=31" in reverse_lines[0]
    assert "身高=255" in reverse_lines[0]
    assert "体重=12" in reverse_lines[0]
    assert not any(line.strip().startswith("EC:") for line in lines)


def test_history_panel_reports_ignored_characteristic_without_hiding_candidates(app):
    panel = HistoryPanel()
    state = SimpleNamespace(
        advances=1234,
        ec=0,
        pid=0x11223344,
        ivs=(1, 2, 3, 4, 5, 6),
        ability=1,
        gender=0,
        nature=0,
        shiny=0,
        height=0,
        weight=0,
    )

    panel.reverse_lookup_results(
        [state],
        delays=[99],
        ocr_stats={
            "nature": "浮躁",
            "characteristic": None,
            "characteristic_raw": "识别错误文本",
            "characteristic_match_failed": True,
        },
    )

    text = panel.text_view.toPlainText()
    assert "个性匹配失败，已忽略个性条件" in text
    assert "OCR 个性原文: 识别错误文本" in text
    assert "反查结果 (1 个匹配)" in text
    assert "未找到匹配个体" not in text
    tables = [table for table in panel.findChildren(QTableWidget) if table.accessibleName() == "反查候选表"]
    assert len(tables) == 1
    table = tables[0]
    headers = [table.horizontalHeaderItem(column).text() for column in range(table.columnCount())]
    assert table.item(0, headers.index("个性")).text() == "对声音敏感"


def test_history_panel_reports_no_candidates_after_ignoring_characteristic(app):
    panel = HistoryPanel()

    panel.reverse_lookup_results(
        [],
        ocr_stats={
            "nature": "浮躁",
            "characteristic": None,
            "characteristic_raw": "识别错误文本",
            "characteristic_match_failed": True,
            "stats": {"HP": 20, "攻击": 11, "防御": 10, "特攻": 11, "特防": 9, "速度": 11},
        },
    )

    text = panel.text_view.toPlainText()
    failure_index = text.index("个性匹配失败，已忽略个性条件")
    no_candidates_index = text.index("反查结果: 未找到匹配个体")
    assert failure_index < no_candidates_index
    assert "OCR 性格: 浮躁" in text
    assert "OCR 能力值: HP=20 / 攻击=11 / 防御=10 / 特攻=11 / 特防=9 / 速度=11" in text
    assert panel.round_candidate_table.rowCount() == 0
    assert panel.history_scroll.findChildren(QTableWidget) == []


def test_history_panel_candidates_do_not_show_global_delay(app):
    panel = HistoryPanel()
    state = SimpleNamespace(
        advances=1234,
        ec=0xAABBCCDD,
        pid=0x11223344,
        ivs=(31, 30, 29, 28, 27, 26),
        ability=1,
        gender=0,
        nature=0,
        shiny=2,
        height=255,
        weight=12,
    )
    sync_state = SimpleNamespace(
        advances=1500,
        ec=0xDEADBEEF,
        pid=0x55667788,
        ivs=(31, 31, 31, 0, 31, 31),
        ability=2,
        gender=1,
        nature=13,
        shiny=0,
        height=88,
        weight=104,
    )

    panel.resize(900, 500)
    panel.show()
    panel.candidates_found([state, sync_state], locked_index=0, sync_flags=["", "sync"])
    panel.feed_toggle.setChecked(True)
    panel.detail_scroll.ensureWidgetVisible(panel.history_scroll)
    app.processEvents()

    text = panel.text_view.toPlainText()
    assert "adv=1234" in text
    assert "delay=" not in text

    tables = [table for table in panel.findChildren(QTableWidget) if table.accessibleName() == "候选结果表"]
    assert len(tables) == 1
    table = tables[0]
    headers = [table.horizontalHeaderItem(column).text() for column in range(table.columnCount())]
    assert headers == [
        "#", "状态", "Adv", "异色", "性格",
        "HP", "攻", "防", "特攻", "特防", "速",
        "特性", "性别", "EC", "PID", "身高", "体重",
    ]
    assert table.rowCount() == 2
    assert table.item(0, headers.index("状态")).text() == "锁定"
    assert table.item(1, headers.index("状态")).text() == "同步"
    assert table.item(0, headers.index("Adv")).text() == "1234"
    assert table.item(0, headers.index("HP")).text() == "31"
    assert table.item(0, headers.index("特性")).text() == "1"
    assert table.item(0, headers.index("性别")).text() == "雄"
    assert table.item(0, 0).background().color().name() == "#eaf7f1"
    assert table.item(1, headers.index("状态")).background().color().name() == "#cffafe"
    assert table.item(0, headers.index("异色")).background().color().name() == "#fef3c7"
    # A styled item border can silently mask BackgroundRole despite correct data.
    image = table.viewport().grab().toImage()
    rect = table.visualItemRect(table.item(0, 0))
    dpr = image.devicePixelRatio()
    assert image.pixelColor(round((rect.x() + 5) * dpr), round((rect.y() + 5) * dpr)).name() == "#eaf7f1"
    assert table.wordWrap() is False
    assert table.horizontalScrollBar().maximum() > 0


def test_history_panel_keeps_scroll_position_when_reviewing_old_records(app):
    panel = HistoryPanel()
    panel.resize(800, 260)
    panel.show()
    for index in range(30):
        panel.auto_tid_log(f"记录 {index}")
    panel.feed_toggle.setChecked(True)
    panel.detail_scroll.ensureWidgetVisible(panel.history_scroll)
    app.processEvents()

    scroll_bar = panel.history_scroll.verticalScrollBar()
    assert scroll_bar.maximum() > 0
    scroll_bar.setValue(0)
    panel.auto_tid_log("查看旧记录时追加")
    app.processEvents()
    assert scroll_bar.value() == 0

    scroll_bar.setValue(scroll_bar.maximum())
    panel.auto_tid_log("跟随最新记录")
    app.processEvents()
    assert scroll_bar.value() == scroll_bar.maximum()

    panel.clear()
    app.processEvents()
    assert panel.text_view.toPlainText() == ""
    assert panel._feed_layout.count() == 0
    assert panel.summary_label.text() == "0 轮 · 0 条候选"
    assert panel.copy_button.isEnabled() is False


def test_history_panel_distinguishes_no_candidate_and_preserves_trigger(app, monkeypatch):
    window = MainWindow()
    run_logs: list[str] = []
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda _source, message, **_kwargs: run_logs.append(str(message)),
    )

    window._handle_auto_history_event("cycle_no_candidate", ())
    no_candidate_text = window.history_tab.text_view.toPlainText()
    assert "本轮结果: 无候选" in no_candidate_text
    assert "未出闪" not in no_candidate_text
    assert run_logs == ["本轮结果：无候选"]

    window._handle_auto_history_event("cycle_result", (False, 2.345, 1234, 100))
    result_text = window.history_tab.text_view.toPlainText()
    assert "本轮结果: 未出闪" in result_text
    assert "脚本启动 Adv: 1234" in result_text
    assert "使用 delay: 100" in result_text
    assert run_logs[-1] == "本轮结果：未出闪；间隔 2.345；启动 Adv 1234；delay 100"


def test_auto_rng_cycle_restart_closes_previous_history_round(app, monkeypatch):
    window = MainWindow()
    run_logs: list[tuple[str, str]] = []
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda source, message, **_kwargs: run_logs.append((str(source), str(message))),
    )
    run_id = "auto-rng-retry"
    window._active_auto_rng_run_id = run_id
    window.history_tab.begin_run(run_id, "谢米")
    window._handle_auto_history_event("cycle_start", (1,))

    window._handle_auto_history_event("cycle_restart", ("补救测 Seed 失败，进入下一轮测种",))

    record = window.history_tab._active_record()
    assert record is not None
    assert record.outcome == "继续重试"
    assert record.detail_title == "本轮结束，继续重试"
    assert run_logs[-1] == (
        "历史记录",
        "本轮结束，继续重试：补救测 Seed 失败，进入下一轮测种",
    )


def test_history_seed_recapture_clears_old_locked_summary(app):
    panel = HistoryPanel()
    panel.begin_run("run-reseed", "谢米")
    panel.cycle_start(1)
    panel.seed_captured("old seed", 0, 0, 100_000)
    record = panel._active_record()
    assert record is not None
    record.locked_advances = 1_234
    record.candidate_count = 5

    panel.seed_captured("new seed", 0, 1, 100_000)

    assert record.seed_text == "new seed"
    assert record.locked_advances is None
    assert record.candidate_count == 0
    assert record.detail_title == "Seed 已重新捕获"


def test_auto_rng_escape_attempt_history_includes_loop_and_attempt(app, monkeypatch):
    window = MainWindow()
    run_logs: list[str] = []
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda _source, message, **_kwargs: run_logs.append(str(message)),
    )

    window._handle_auto_history_event(
        "attempt_result",
        (2, 3, False, 2.3456, 1234, 100),
    )

    history_text = window.history_tab.text_view.toPlainText()
    assert "第 2 轮 / 第 3 次撞闪" in history_text
    assert "准备运行逃跑脚本，完成后继续搜索" in history_text
    assert "逃跑后继续" not in history_text
    assert run_logs == [
        "第 2 轮 / 第 3 次撞闪未出闪；间隔 2.3456；启动 Adv 1234；delay 100"
    ]


def test_auto_rng_log_adds_timestamp(app, monkeypatch):
    panel = AutoRngPanel()

    class FixedDatetime(datetime):
        @classmethod
        def now(cls):
            return cls(2026, 5, 14, 12, 34, 56)

    monkeypatch.setattr("auto_bdsp_rng.ui.auto_rng_panel.datetime", FixedDatetime)

    panel.add_log("第一行\n[01:02:03] 已有时间")

    lines = panel.log_view.toPlainText().splitlines()
    assert lines[0] == "[12:34:56] 第一行"
    assert lines[1] == "[01:02:03] 已有时间"


def test_auto_rng_log_sink_receives_levels_and_cannot_break_ui(app):
    events: list[tuple[str, str]] = []
    panel = AutoRngPanel(run_log_sink=lambda level, message: events.append((level, message)))

    panel.add_log("普通事件")
    panel.apply_progress(AutoRngProgress(phase=AutoRngPhase.FAILED, log_message="流程失败"))
    panel._runner_failed("worker 失败")

    assert events == [
        ("INFO", "普通事件"),
        ("ERROR", "流程失败"),
        ("ERROR", "worker 失败"),
    ]

    def broken_sink(_level: str, _message: str) -> None:
        raise OSError("disk full")

    panel._run_log_sink = broken_sink
    panel.add_log("仍写入界面")

    assert "仍写入界面" in panel.log_view.toPlainText()




def test_auto_rng_panel_logs_same_failed_progress_message_once(app, tmp_path):
    events: list[tuple[str, str]] = []
    panel = AutoRngPanel(
        script_dir=tmp_path,
        settings=_auto_rng_settings(tmp_path),
        run_log_sink=lambda level, message: events.append((level, message)),
    )
    progress = AutoRngProgress(
        phase=AutoRngPhase.FAILED,
        log_message="OCR 结果未知，请人工确认",
    )

    class FailedRunner:
        def run(self) -> AutoRngProgress:
            self.progress_callback(progress)
            return progress

    worker = AutoRngWorker(FailedRunner())
    worker.progressChanged.connect(panel.apply_progress)
    worker.failed.connect(panel._runner_failed)
    worker.run()

    assert panel.status_badge.text() == "失败"
    assert panel.log_view.toPlainText().count(progress.log_message) == 1
    assert events == [("ERROR", progress.log_message)]


def test_auto_rng_panel_reports_cancelled_idle_result_as_stopped(app, tmp_path):
    panel = AutoRngPanel(script_dir=tmp_path, settings=_auto_rng_settings(tmp_path))

    panel._runner_finished(AutoRngProgress(phase=AutoRngPhase.IDLE))

    assert panel.status_badge.text() == "已停止"


def test_auto_rng_worker_emits_progress_and_finished(app):
    progress = AutoRngProgress(phase=AutoRngPhase.COMPLETED, log_message="完成")

    class FakeRunner:
        def __init__(self) -> None:
            self.progress_callback = None
            self.log_callback = None
            self.stopped = False

        def run(self) -> AutoRngProgress:
            self.progress_callback(progress)
            if self.log_callback is not None:
                self.log_callback("完成")
            return progress

        def stop(self) -> None:
            self.stopped = True

    runner = FakeRunner()
    worker = AutoRngWorker(runner)
    progress_events: list[AutoRngProgress] = []
    logs: list[str] = []
    finished: list[AutoRngProgress] = []
    worker.progressChanged.connect(progress_events.append)
    worker.logEmitted.connect(logs.append)
    worker.finished.connect(finished.append)

    worker.run()
    worker.stop()

    assert progress_events == [progress]
    assert logs == []
    assert finished == [progress]
    assert runner.stopped is True


def test_auto_rng_worker_emits_failed_for_failed_result(app):
    progress = AutoRngProgress(phase=AutoRngPhase.FAILED, log_message="OCR 结果未知，请人工确认")

    class FakeRunner:
        def run(self) -> AutoRngProgress:
            return progress

    worker = AutoRngWorker(FakeRunner())
    finished = []
    failed = []
    worker.finished.connect(finished.append)
    worker.failed.connect(failed.append)

    worker.run()

    assert finished == []
    assert failed == ["OCR 结果未知，请人工确认"]


def test_main_window_starts_auto_rng_runner_from_panel_signal(app, tmp_path, monkeypatch):
    window = MainWindow()
    window._ocr_warmup_result = (True, "OCR预热完成")
    seed_script = tmp_path / "BDSP测种.txt"
    advance_script = tmp_path / "bdsp过帧.txt"
    hit_script = tmp_path / "谢米.txt"
    seed_script.write_text("A 100\n", encoding="utf-8")
    advance_script.write_text("_目标帧数 = 100\n", encoding="utf-8")
    hit_script.write_text("_闪帧 = 100\n", encoding="utf-8")
    config = AutoRngConfig(
        script_dir=tmp_path,
        seed_script_path=seed_script,
        advance_script_path=advance_script,
        hit_script_path=hit_script,
    )
    started: list[AutoRngRunner] = []
    window._latest_preview_frame = object()
    monkeypatch.setattr(window.easycon_tab, "_native_status", lambda: EasyConStatus.BRIDGE_CONNECTED)
    monkeypatch.setattr(window.auto_rng_tab, "run_with_runner", started.append)

    window._start_auto_rng(config)

    assert len(started) == 1
    assert isinstance(started[0], AutoRngRunner)
    assert started[0].config == AutoRngConfig(
        script_dir=tmp_path,
        seed_script_path=seed_script,
        advance_script_path=advance_script,
        hit_script_path=hit_script,
        seed_config_path=window._selected_auto_seed_config_path(),
        reidentify_config_path=window._selected_auto_reidentify_config_path(),
    )


def test_main_window_auto_rng_start_prepares_preview_frame_when_inactive(app, tmp_path, monkeypatch):
    window = MainWindow()
    window._ocr_warmup_result = (True, "OCR预热完成")
    config = AutoRngConfig(script_dir=tmp_path)
    started: list[AutoRngRunner] = []
    preview_updates: list[str] = []

    def fake_update_preview() -> None:
        preview_updates.append("updated")

        def publish_frame() -> None:
            window._latest_preview_frame = object()
            window._latest_preview_source = window._preview_source

        QTimer.singleShot(10, window, publish_frame)

    monkeypatch.setattr(window, "_update_preview_frame", fake_update_preview)
    window._preview_timer.setInterval(100_000)
    monkeypatch.setattr(window.easycon_tab, "_native_status", lambda: EasyConStatus.BRIDGE_CONNECTED)
    monkeypatch.setattr(window.auto_rng_tab, "run_with_runner", started.append)

    window._start_auto_rng(config)
    assert started == []
    wait_until(lambda: bool(started))

    assert not window._preview_timer.isActive()
    assert preview_updates == ["updated"]
    assert len(started) == 1


def test_main_window_auto_rng_waits_for_lazy_ocr_warmup_then_starts(app, tmp_path, monkeypatch):
    window = MainWindow()
    config = AutoRngConfig(script_dir=tmp_path)
    started: list[AutoRngRunner] = []
    warmups: list[bool] = []
    window._latest_preview_frame = object()
    monkeypatch.setattr(window, "_start_ocr_warmup", lambda: warmups.append(True))
    monkeypatch.setattr(window.easycon_tab, "_native_status", lambda: EasyConStatus.BRIDGE_CONNECTED)
    monkeypatch.setattr(window.auto_rng_tab, "run_with_runner", started.append)

    window._start_auto_rng(config)

    assert warmups == [True]
    assert started == []
    assert window._ocr_after_warmup is not None
    assert window._ocr_after_warmup[0] == "auto_rng"

    window._handle_ocr_warmup_completed(True, "OCR预热完成")
    app.processEvents()

    assert len(started) == 1


def test_live_preview_only_keeps_wgc_capture_open(app, monkeypatch):
    class FakePreviewCapture:
        instances = []

        def __init__(self, config):
            self.config = config
            self.keep_open_for_preview = config.monitor_window
            self.release_count = 0
            type(self).instances.append(self)

        def read(self):
            return f"frame-{len(type(self).instances)}"

        def release(self):
            self.release_count += 1

    monkeypatch.setattr(main_window_module, "PreviewFrameCapture", FakePreviewCapture)
    window = MainWindow()
    camera_config = BlinkCaptureConfig(Path("eye.png"), (0, 0, 1, 1), monitor_window=False)

    assert window._read_live_preview_frame(camera_config) == "frame-1"
    assert window._read_live_preview_frame(camera_config) == "frame-2"
    assert window._preview_capture is None
    assert [capture.release_count for capture in FakePreviewCapture.instances] == [1, 1]

    obs_config = BlinkCaptureConfig(
        Path("eye.png"),
        (0, 0, 1, 1),
        monitor_window=True,
        window_prefix="投影 - 源：窗口采集 2",
    )
    assert window._read_live_preview_frame(obs_config) == "frame-3"
    same_source_config = BlinkCaptureConfig(
        Path("different-eye.png"),
        (10, 20, 30, 40),
        blink_count=7,
        monitor_window=True,
        window_prefix="投影 - 源：窗口采集 2",
        crop=(0, 0, 0, 0),
    )
    assert window._read_live_preview_frame(same_source_config) == "frame-3"
    assert len(FakePreviewCapture.instances) == 3
    assert window._preview_capture is FakePreviewCapture.instances[2]

    window._release_preview_capture()
    _wait_video_cleanup(window)

    assert FakePreviewCapture.instances[2].release_count == 1


def test_active_preview_frame_request_reads_fresh_on_capture_owner(app, monkeypatch):
    config = BlinkCaptureConfig(
        Path("eye.png"),
        (0, 0, 1, 1),
        monitor_window=True,
        window_prefix="投影 - 源：窗口采集 2",
    )

    class FakePreviewCapture:
        keep_open_for_preview = True

        def __init__(self, actual_config):
            self.config = actual_config
            self.read_count = 0

        def read(self):
            self.read_count += 1
            read_threads.append(threading.get_ident())
            return f"shared-frame-{self.read_count}"

        def release(self):
            pass

    read_threads = []
    monkeypatch.setattr(main_window_module, "PreviewFrameCapture", FakePreviewCapture)
    monkeypatch.setattr(
        main_window_module,
        "capture_preview_frame",
        lambda _config: pytest.fail("Active preview must reuse its capture source"),
    )
    window = MainWindow()
    monkeypatch.setattr(window, "_config_from_form", lambda: SimpleNamespace(capture=config))
    window._latest_preview_frame = "stale-display-frame"
    window._preview_timer.setInterval(100_000)
    window._preview_timer.start()

    assert window._capture_preview_frame_for_config(config) == "shared-frame-1"
    assert window._capture_preview_frame_for_config(config) == "shared-frame-2"
    assert window._preview_capture.read_count == 2
    assert len(set(read_threads)) == 1 and threading.get_ident() not in read_threads


def test_main_window_close_stops_manual_capture_thread(app):
    window = MainWindow()
    started = threading.Event()

    def capture_worker() -> None:
        started.set()
        window._capture_cancel.wait(2.0)

    thread = threading.Thread(target=capture_worker, daemon=True)
    window._capture_thread = thread
    thread.start()
    assert started.wait(1.0)

    window.close()
    wait_until(lambda: window._static_search._closed)

    assert window._capture_cancel.is_set()
    assert not thread.is_alive()


def test_main_window_cancelled_close_keeps_update_task_running(app, monkeypatch):
    window = MainWindow()
    window.show()
    shutdown_calls: list[bool] = []
    monkeypatch.setattr(window.easycon_tab, "has_unsaved_script_changes", lambda: True)
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "question",
        lambda *_args, **_kwargs: QMessageBox.StandardButton.Cancel,
    )
    monkeypatch.setattr(
        window.update_controller,
        "shutdown",
        lambda **_kwargs: shutdown_calls.append(True) or True,
    )

    assert window.close() is False
    assert window.isVisible()
    assert shutdown_calls == []

    monkeypatch.setattr(window.easycon_tab, "has_unsaved_script_changes", lambda: False)
    assert window.close() is True


def test_main_window_refuses_close_while_easycon_thread_is_still_running(app, monkeypatch):
    window = MainWindow()
    window.show()
    warnings: list[tuple[str, str]] = []
    shutdown_order: list[str] = []
    monkeypatch.setattr(
        window,
        "_request_automation_runner_stop",
        lambda _panel, label: shutdown_order.append(label),
    )
    monkeypatch.setattr(
        window,
        "_shutdown_automation_runner",
        lambda _panel, _label, **_kwargs: True,
    )
    monkeypatch.setattr(
        window.easycon_tab,
        "shutdown",
        lambda: shutdown_order.append("伊机控") or False,
    )
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, message: warnings.append((title, message)),
    )

    assert window.close() is False
    assert window.isVisible()
    assert window._is_closing is False
    assert warnings and warnings[-1][0] == "正在停止伊机控任务"
    assert shutdown_order == ["自动定点", "自动 TID", "伊机控"]

    monkeypatch.setattr(window.easycon_tab, "shutdown", lambda: True)
    assert window.close() is True


def test_shutdown_automation_runner_requests_stop_and_polls_without_wait(app):
    window = MainWindow()
    calls = []

    class FakeThread:
        def __init__(self):
            self.running = True

        def quit(self):
            calls.append("quit")

        def isRunning(self):
            return self.running

        def wait(self, milliseconds):
            pytest.fail(f"GUI shutdown must not wait: {milliseconds}")

    panel = SimpleNamespace(
        _runner_worker=SimpleNamespace(stop=lambda: calls.append("stop")),
        _runner_thread=FakeThread(),
    )

    assert window._shutdown_automation_runner(panel, "测试流程") is False
    assert calls == ["stop", "quit"]

    panel._runner_thread.running = False
    assert window._shutdown_automation_runner(panel, "测试流程", request_stop=False) is True
    assert calls == ["stop", "quit", "quit"]


def test_shutdown_worker_thread_reports_timeout(app):
    window = MainWindow()
    calls = []

    class FakeThread:
        def quit(self):
            calls.append("quit")

        def isRunning(self):
            return True

        def wait(self, milliseconds):
            calls.append(("wait", milliseconds))
            return False

    worker = SimpleNamespace(stop=lambda: calls.append("stop"))

    assert window._shutdown_worker_thread(worker, FakeThread(), "测试流程", wait_ms=0) is False
    assert calls == ["stop", "quit"]


def test_shutdown_capture_thread_reports_timeout(app):
    window = MainWindow()

    class FakeCaptureThread:
        def is_alive(self):
            return True

        def join(self, *, timeout):
            pytest.fail(f"zero wait must not call join: {timeout}")

    window._capture_thread = FakeCaptureThread()  # type: ignore[assignment]
    assert window._shutdown_capture_thread(wait_ms=0) is False
    window._capture_thread = None


def test_shutdown_ocr_warmup_is_bounded_and_never_terminates_thread(app):
    window = MainWindow()
    calls = []

    class FakeSignal:
        def disconnect(self, _slot):
            calls.append("disconnect")

    class FakeWarmupThread:
        completed = FakeSignal()

        def __init__(self):
            self.running = True

        def requestInterruption(self):
            calls.append("interrupt")

        def isRunning(self):
            return self.running

        def wait(self, milliseconds):
            pytest.fail(f"GUI shutdown must not wait: {milliseconds}")

    window._ocr_warmup_running = True
    window._ocr_warmup_thread = FakeWarmupThread()  # type: ignore[assignment]

    assert window._shutdown_ocr_warmup_thread() is False
    assert calls == ["interrupt"]
    window._ocr_warmup_thread.running = False
    assert window._shutdown_ocr_warmup_thread() is True
    assert calls == ["interrupt", "interrupt", "disconnect"]
    assert window._ocr_warmup_running is False
    window._ocr_warmup_thread = None


def test_main_window_notifies_automation_before_easycon_and_refuses_live_runner(app, monkeypatch):
    window = MainWindow()
    window.show()
    shutdown_order: list[str] = []
    warnings: list[tuple[str, str]] = []

    monkeypatch.setattr(
        window,
        "_request_automation_runner_stop",
        lambda _panel, label: shutdown_order.append(f"notify:{label}"),
    )
    monkeypatch.setattr(
        window.easycon_tab,
        "shutdown",
        lambda: shutdown_order.append("easycon") or True,
    )

    def shutdown_runner(_panel, label, **_kwargs):
        shutdown_order.append(f"wait:{label}")
        return label != "自动定点"

    monkeypatch.setattr(window, "_shutdown_automation_runner", shutdown_runner)
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, message: warnings.append((title, message)),
    )

    assert window.close() is False
    assert window.isVisible()
    assert window._is_closing is True
    assert shutdown_order == [
        "notify:自动定点",
        "notify:自动 TID",
        "wait:自动定点",
        "wait:自动 TID",
    ]
    window._close_deadline = 0
    window._poll_confirmed_close()
    assert window._is_closing is False
    assert shutdown_order == [
        "notify:自动定点",
        "notify:自动 TID",
        "wait:自动定点",
        "wait:自动 TID",
        "wait:自动定点",
        "wait:自动 TID",
    ]
    assert warnings == [("正在停止后台任务", "自动定点尚未退出，请稍后再关闭程序。")]

    monkeypatch.setattr(
        window,
        "_shutdown_automation_runner",
        lambda _panel, _label, **_kwargs: True,
    )
    assert window.close() is True


def test_main_window_refuses_close_while_local_background_threads_are_running(app, monkeypatch):
    window = MainWindow()
    window.show()
    warnings: list[tuple[str, str]] = []
    easycon_shutdown_calls: list[bool] = []
    monkeypatch.setattr(window, "_request_automation_runner_stop", lambda *_args: None)
    monkeypatch.setattr(
        window,
        "_shutdown_automation_runner",
        lambda _panel, _label, **_kwargs: True,
    )
    monkeypatch.setattr(
        window.easycon_tab,
        "shutdown",
        lambda: easycon_shutdown_calls.append(True) or True,
    )
    monkeypatch.setattr(window, "_shutdown_worker_thread", lambda *_args, **_kwargs: False)
    monkeypatch.setattr(window, "_shutdown_capture_thread", lambda **_kwargs: False)
    monkeypatch.setattr(window, "_shutdown_ocr_warmup_thread", lambda **_kwargs: False)
    monkeypatch.setattr(window, "_shutdown_ocr_task_thread", lambda **_kwargs: False)
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, message: warnings.append((title, message)),
    )

    assert window.close() is False
    assert window.isVisible()
    assert window._is_closing is True
    window._close_deadline = 0
    window._poll_confirmed_close()
    assert window._is_closing is False
    assert easycon_shutdown_calls == []
    assert window.easycon_header_button.isEnabled()
    assert warnings == [
        (
            "正在停止后台任务",
            "闪光判定校准、Seed 捕捉、OCR 预热、OCR 识别尚未退出，请稍后再关闭程序。",
        )
    ]

    monkeypatch.setattr(window, "_shutdown_worker_thread", lambda *_args, **_kwargs: True)
    monkeypatch.setattr(window, "_shutdown_capture_thread", lambda **_kwargs: True)
    monkeypatch.setattr(window, "_shutdown_ocr_warmup_thread", lambda **_kwargs: True)
    monkeypatch.setattr(window, "_shutdown_ocr_task_thread", lambda **_kwargs: True)
    assert window.close() is True
    assert easycon_shutdown_calls == [True]


def test_close_rejection_cancels_lazy_ocr_auto_start_and_restores_idle_status(app):
    window = MainWindow()
    window._ocr_shutdown_requested = True
    window._ocr_after_warmup = ("auto_rng", lambda: None)
    window._ocr_warmup_running = True
    window.auto_rng_tab.set_phase_text("初始化 OCR")

    window._restore_interrupted_ocr_state_if_idle()

    assert window._ocr_after_warmup is None
    assert window._ocr_warmup_running is False
    assert window.auto_rng_tab.status_badge.text() == AutoRngPhase.IDLE.value
    assert "自动流程未启动" in window.auto_rng_tab.log_view.toPlainText()


def test_main_window_auto_rng_services_search_with_bdsp_snapshot(app, tmp_path):
    window = MainWindow()
    window.tabs.setCurrentWidget(window.bdsp_tab)
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    record, _state_filter, _shiny_mode = window.auto_rng_tab.targets()[0]
    window.auto_rng_tab.set_targets([(record, StateFilter(), "any")])
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path, max_advances=2))

    candidates = services.search_candidates(AutoRngSeedResult(seed=window._current_seed_pair()))

    assert [state.advances for state in candidates] == [0, 1, 2]
    assert "搜索目标" in window.auto_rng_tab.log_view.toPlainText()


def test_main_window_auto_rng_delay_services_stay_bound_to_started_species(
    app,
    tmp_path,
    monkeypatch,
):
    from auto_bdsp_rng.automation.auto_rng.delay_strategy import DelayStrategyConfig
    from auto_bdsp_rng.data import get_static_encounters

    species_a = 480
    species_b = 482
    records = {
        record.template.species: record
        for record in get_static_encounters()
        if record.template.species in (species_a, species_b)
    }
    assert set(records) == {species_a, species_b}

    window = MainWindow(profile_settings=_profile_settings(tmp_path))
    panel = window.auto_rng_tab
    panel._settings = _auto_rng_settings(tmp_path)
    panel._delay_profiles.clear()
    panel._active_delay_by_species.clear()

    def select_species(species: int) -> None:
        panel.set_targets([(records[species], StateFilter(), "any")])

    select_species(species_a)
    panel._commit_delay_strategy_config(
        DelayStrategyConfig(strategy="last", baseline_delay=1400),
        persist=True,
        emit=False,
    )
    panel.record_delay_sample(
        [1401],
        observed_at="2026-09-05T19:30:00+08:00",
    )
    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, target_species=species_a)
    )

    select_species(species_b)
    panel._commit_delay_strategy_config(
        DelayStrategyConfig(strategy="last", baseline_delay=1500),
        persist=True,
        emit=False,
    )
    panel.record_delay_sample(
        [1501],
        observed_at="2026-09-05T19:35:00+08:00",
    )
    monkeypatch.setattr(window, "_call_on_ui_thread", lambda callback: callback())

    assert services.resolve_round_delay() == 1401
    assert panel._active_delay_by_species == {species_a: 1401}
    assert panel.delay_strategy_dialog.current_delay_value.text() == "—"

    services.record_delay_observation([1402])

    assert [sample.candidates for sample in panel.delay_sample_records(species_a)] == [
        (1401,),
        (1402,),
    ]
    assert [sample.candidates for sample in panel.delay_sample_records(species_b)] == [
        (1501,),
    ]
    assert panel.effective_delay_for_species(species_a) == 1402
    assert panel.effective_delay_for_next_round() == 1501


def test_zoom_recovery_pauses_preview_and_waits_before_capturing(app, monkeypatch):
    window = MainWindow()
    capture_config = BlinkCaptureConfig(Path("eye.png"), (0, 0, 1, 1), monitor_window=False)
    events = []
    window._preview_timer.start()

    monkeypatch.setattr(main_window_module.time, "sleep", lambda seconds: events.append(("wait", seconds)))
    monkeypatch.setattr(main_window_module, "capture_preview_frame", lambda _config: events.append(("capture",)) or object())

    def fake_recover(capture_frame, _run_script_text, *, should_stop):
        assert not window._preview_timer.isActive()
        assert should_stop() is False
        capture_frame()
        events.append(("recover",))
        return True

    monkeypatch.setattr(main_window_module, "recover_zoom_overlay", fake_recover)

    assert window._recover_zoom_mode_with_preview_paused(capture_config, lambda _text, _name: None) is True
    assert events == [("wait", 0.3), ("capture",), ("recover",)]
    assert window._preview_timer.isActive()


def test_auto_rng_zoom_recovery_service_uses_preview_safe_recovery(app, tmp_path, monkeypatch):
    window = MainWindow()
    capture_config = BlinkCaptureConfig(Path("eye.png"), (0, 0, 1, 1), monitor_window=False)
    tracking_config = ProjectXsTrackingConfig(Path("seed.json"), capture_config)
    calls = []
    monkeypatch.setattr(main_window_module, "load_project_xs_config", lambda *_args, **_kwargs: tracking_config)
    monkeypatch.setattr(
        window,
        "_recover_zoom_mode_with_preview_paused",
        lambda actual_capture, _run_script: calls.append(actual_capture) or True,
    )

    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    assert services.recover_zoom_mode() is True
    assert calls == [capture_config]


def test_auto_tid_zoom_recovery_service_uses_preview_safe_recovery(app, tmp_path, monkeypatch):
    window = MainWindow()
    capture_config = BlinkCaptureConfig(Path("eye.png"), (0, 0, 1, 1), monitor_window=False)
    tracking_config = ProjectXsTrackingConfig(Path("seed.json"), capture_config)
    calls = []
    monkeypatch.setattr(main_window_module, "load_project_xs_config", lambda *_args, **_kwargs: tracking_config)
    monkeypatch.setattr(
        window,
        "_recover_zoom_mode_with_preview_paused",
        lambda actual_capture, _run_script: calls.append(actual_capture) or True,
    )

    services = window._build_auto_tid_rng_services(AutoTidRngConfig(script_dir=tmp_path))

    assert services.recover_zoom_mode() is True
    assert calls == [capture_config]


def test_main_window_auto_rng_services_search_uses_multi_targets(app, tmp_path, monkeypatch):
    window = MainWindow()
    _set_bdsp_seed(window)
    window.max_advances.setText("2")
    window.auto_rng_tab.max_advances.setValue(9)
    # 直接设置 _targets 列表模拟已添加目标
    from auto_bdsp_rng.data import get_static_encounters
    from auto_bdsp_rng.gen8_static import StateFilter
    records = [r for r in get_static_encounters() if r.description == "Shaymin"]
    if records:
        sf = StateFilter(height_min=0, height_max=0)
        window.auto_rng_tab._targets = [(records[0], sf, "square")]
    captured = []

    def fake_generate(criteria, targets, *, cancellation=None):
        captured.append((criteria, targets))
        return []

    monkeypatch.setattr(main_window_module, "generate_static_candidates_multi", fake_generate)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path, max_advances=9))

    services.search_candidates(AutoRngSeedResult(seed=window._current_seed_pair()))

    assert len(captured) == 1
    criteria, targets = captured[0]
    assert criteria.record.description == "Shaymin"
    assert criteria.max_advances == 9
    assert targets[0].shiny_mode == "square"
    assert targets[0].state_filter.height_min == 0
    assert targets[0].state_filter.height_max == 0


def test_main_window_auto_rng_capture_service_uses_project_xs(app, tmp_path, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x11111111, 0x22222222, 0x33333333, 0x44444444)
    observation = BlinkObservation.from_sequences([1, 0], [12, 24], offset_time=100.0)
    captured_counts: list[int] = []
    warmup_windows: list[float | None] = []
    recovered_observations: list[BlinkObservation] = []

    def fake_capture(config, *_args, **kwargs):
        captured_counts.append(config.blink_count)
        warmup_windows.append(kwargs.get("discard_first_blink_within_seconds"))
        return observation

    def fake_recover(actual_observation, npc):
        recovered_observations.append(actual_observation)
        return SimpleNamespace(state=seed_state, advances=0)

    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 100.0)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "recover_seed_from_observation", fake_recover)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    result = services.capture_seed()

    assert result.seed == seed_state
    assert result.current_advances == 0
    assert result.seed_text == "1111111122222222 3333333344444444"
    assert captured_counts == [40]
    assert warmup_windows == [1.0]
    assert recovered_observations[0].blinks == (1, 0)
    assert recovered_observations[0].intervals == (12, 24)


def test_main_window_auto_rng_capture_syncs_seed_tab_and_bdsp_results(app, tmp_path, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x11111111, 0x22222222, 0x33333333, 0x44444444)
    observation = BlinkObservation.from_sequences([1, 0], [12, 24], offset_time=100.0)
    displayed_frames: list[object] = []
    generated = []

    def fake_capture(_config, **kwargs):
        kwargs["progress_callback"](3, 40)
        kwargs["frame_callback"]("frame-1")
        return observation

    def fake_generate(criteria, **_kwargs):
        generated.append(criteria)
        return []

    monkeypatch.setattr(window, "_display_frame", lambda frame: displayed_frames.append(frame))
    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 100.0)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(
        main_window_module,
        "recover_seed_from_observation",
        lambda actual_observation, npc: SimpleNamespace(state=seed_state, advances=0),
    )
    monkeypatch.setattr(main_window_module, "generate_static_candidates", fake_generate)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path, max_advances=9))

    result = services.capture_seed()
    QApplication.processEvents()
    wait_search(window._static_search)

    assert result.seed == seed_state
    assert displayed_frames == ["frame-1"]
    assert window.progress_value.text() == "3/40"
    assert [box.text() for box in window.seed32_inputs] == ["11111111", "22222222", "33333333", "44444444"]
    assert [box.text() for box in window.bdsp_seed64_inputs] == ["1111111122222222", "3333333344444444"]
    _, target_filter, _ = window.auto_rng_tab.targets()[0]
    assert window.iv_min[0].text() == str(target_filter.iv_min[0])
    assert window.iv_max[0].text() == str(target_filter.iv_max[0])
    assert window.height_max.text() == str(target_filter.height_max)
    assert len(generated) >= 1
    assert generated[-1].seed == seed_state.to_seed_pair64()
    assert generated[-1].state_filter.iv_min[0] == target_filter.iv_min[0]


def test_main_window_auto_rng_capture_stop_does_not_show_failure_dialog(app, tmp_path, monkeypatch):
    window = MainWindow()
    warnings: list[tuple[str, str]] = []

    def fake_capture(_config, **_kwargs):
        window._capture_cancel.set()
        raise ProjectXsIntegrationError("Blink capture stopped")

    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(
        main_window_module.QMessageBox,
        "warning",
        lambda _parent, title, text: warnings.append((title, text)),
    )
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    with pytest.raises(ProjectXsIntegrationError, match="Blink capture stopped"):
        services.capture_seed()

    assert warnings == []


def test_main_window_auto_rng_capture_preview_controls_run_on_ui_thread(app, tmp_path, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x11111111, 0x22222222, 0x33333333, 0x44444444)
    observation = SimpleNamespace(offset_time=100.0)
    ui_thread = window.thread()
    touched: list[str] = []
    generation_errors: list[object] = []

    def assert_ui_thread(name: str) -> None:
        assert QThread.currentThread() == ui_thread
        touched.append(name)

    # The service only needs an active timer to exercise pause/resume. Detach its
    # real frame callback so event ordering cannot open a modal preview error
    # before the worker's queued pause reaches the UI.
    window._preview_timer.timeout.disconnect()
    window._preview_timer.start()
    original_stop_preview = window._preview_timer.stop
    original_start_preview = window._preview_timer.start

    def stop_preview() -> None:
        assert_ui_thread("stop_preview")
        original_stop_preview()

    def start_preview() -> None:
        assert_ui_thread("start_preview")
        original_start_preview()

    monkeypatch.setattr(window._preview_timer, "stop", stop_preview)
    monkeypatch.setattr(window._preview_timer, "start", start_preview)
    monkeypatch.setattr(window.preview_label, "clear", lambda: assert_ui_thread("clear_preview"))
    monkeypatch.setattr(window.preview_label, "setText", lambda _text: assert_ui_thread("set_preview_label"))
    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 100.0)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", lambda *_args, **_kwargs: observation)
    monkeypatch.setattr(
        main_window_module,
        "recover_seed_from_observation",
        lambda actual_observation, npc: SimpleNamespace(state=seed_state, advances=0),
    )
    monkeypatch.setattr(main_window_module, "generate_static_candidates", lambda _criteria, *, cancellation=None: [])
    monkeypatch.setattr(
        window, "_show_error", lambda _title, error, **_kwargs: generation_errors.append(error),
    )
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    class CaptureRunner:
        def run(self):
            services.capture_seed()
            return AutoRngProgress(phase=AutoRngPhase.IDLE)

        def stop(self) -> None:
            pass

    window.auto_rng_tab.run_with_runner(CaptureRunner())
    deadline = time.monotonic() + 2.0
    while window.auto_rng_tab._runner_thread is not None and time.monotonic() < deadline:
        QApplication.processEvents()
        time.sleep(0.01)
    QApplication.processEvents()
    wait_search(window._static_search)

    assert window.auto_rng_tab._runner_thread is None
    assert generation_errors == []
    assert "stop_preview" in touched
    assert "start_preview" in touched
    window._preview_timer.stop()
    window.close()


def test_main_window_auto_rng_reidentify_service_uses_project_xs(app, tmp_path, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    calls: list[SeedState32] = []
    capture_counts: list[int] = []
    warmup_windows: list[float | None] = []
    passed_observations: list[BlinkObservation] = []
    observation = BlinkObservation.from_sequences([1, 0], [12, 24], offset_time=100.0)

    # Keep the elapsed-advance assertion independent of the user's NPC config.
    def fake_load_config(path, blink_count):
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 40, 40),
                blink_count=blink_count,
            ),
            npc=0,
        )

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)

    def fake_capture(config, *_args, **kwargs):
        capture_counts.append(config.blink_count)
        warmup_windows.append(kwargs.get("discard_first_blink_within_seconds"))
        return observation

    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 105.0)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)

    def fake_reidentify(current_state, actual_observation, **kwargs):
        assert (kwargs["search_min"], kwargs["search_max"]) == (0, 1_000_001)
        calls.append(current_state)
        passed_observations.append(actual_observation)
        return SimpleNamespace(state=seed_state, advances=42)

    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation", fake_reidentify)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    result = services.reidentify(AutoRngSeedResult(seed=SeedPair64(0x1111111122222222, 0x3333333344444444)))
    QApplication.processEvents()

    assert calls == [SeedState32(0x11111111, 0x22222222, 0x33333333, 0x44444444)]
    assert result.seed == SeedPair64(0x1111111122222222, 0x3333333344444444)
    assert result.current_advances == 47
    assert capture_counts == [7]
    assert warmup_windows == [1.0]
    assert passed_observations[0].blinks == (1, 0)
    assert passed_observations[0].intervals == (12, 24)
    assert int(window.advances_value.text()) >= 47
    assert not window._advance_timer.isActive()


@pytest.mark.parametrize(("hint", "expected_range"), [
    (50_000, (40_000, 70_000)),
    (1_000_000, (990_000, 1_000_001)),
    (1_200_000, (0, 1_000_001)),
])
def test_main_window_auto_rng_reidentify_uses_hint_limited_regular_search_range(
    app, tmp_path, monkeypatch, hint, expected_range,
):
    window = MainWindow()
    seed_state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    observation = BlinkObservation.from_sequences([1, 0], [12, 24], offset_time=0.0)
    search_ranges: list[tuple[int, int, int]] = []

    def fake_load_config(path, blink_count):
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 1, 1),
                blink_count=blink_count,
            ),
            npc=2,
        )

    def fake_capture(config, *_args, **_kwargs):
        return observation

    def fake_reidentify(current_state, _observation, **kwargs):
        search_ranges.append((kwargs["search_min"], kwargs["search_max"], kwargs["npc"]))
        return ProjectXsReidentifyResult(state=seed_state, observation=observation, advances=50_100)

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation", fake_reidentify)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            seed_config_path=str(tmp_path / "seed.json"),
            reidentify_config_path=str(tmp_path / "exit.json"),
            max_advances=2_000_000,
        )
    )

    services.reidentify(
        AutoRngSeedResult(
            seed=SeedPair64(0x1111111122222222, 0x3333333344444444),
            expected_advances_hint=hint,
        )
    )

    assert search_ranges == [(*expected_range, 2)]


@pytest.mark.parametrize(("intervals", "expected_frame"), [
    ([0, 19, 5, 4, 6, 20, 2], 500_061),
    ([0, 9, 8, 3, 11, 10, 1], 500_111),
])
def test_main_window_auto_rng_reidentify_retries_wide_range_after_hint_miss(
    app, tmp_path, monkeypatch, intervals, expected_frame,
):
    window = MainWindow()
    seed = SeedPair64(0xDE15C3C06E3C491D, 0x5679AE7823512BA9)
    observation = BlinkObservation.from_sequences([], intervals)
    search_ranges: list[tuple[int, int]] = []
    capture_counts: list[int] = []
    reidentify = main_window_module.reidentify_seed_from_observation

    def fake_load_config(path, blink_count):
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 1, 1),
                blink_count=blink_count,
            ),
            npc=0,
        )

    def fake_capture(config, *_args, **_kwargs):
        capture_counts.append(config.blink_count)
        return observation

    def record_reidentify(current_state, observation, **kwargs):
        search_ranges.append((kwargs["search_min"], kwargs["search_max"]))
        return reidentify(current_state, observation, **kwargs)

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation", record_reidentify)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            seed_config_path=str(tmp_path / "seed.json"),
            reidentify_config_path=str(tmp_path / "exit.json"),
            max_advances=460_000,
        )
    )

    result = services.reidentify(
        AutoRngSeedResult(
            seed=seed,
            expected_advances_hint=450_000,
        )
    )

    assert capture_counts == [7]
    assert search_ranges == [(440_000, 470_000), (0, 1_000_001)]
    assert result.current_advances == expected_frame


def test_main_window_auto_rng_reidentify_uses_hint_limited_noisy_search_window(app, tmp_path, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0xAAAAAAAA, 0xBBBBBBBB, 0xCCCCCCCC, 0xDDDDDDDD)
    observation = BlinkObservation.from_sequences([1, 0], [12, 24], offset_time=0.0)
    search_ranges: list[tuple[int, int]] = []

    def fake_load_config(path, blink_count):
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 1, 1),
                blink_count=blink_count,
            ),
            npc=2,
            pokemon_npc=1,
        )

    def fake_capture(config, *_args, **_kwargs):
        return observation

    def fake_noisy(current_state, _observation, **kwargs):
        search_ranges.append((kwargs["search_min"], kwargs["search_max"]))
        return ProjectXsReidentifyResult(state=seed_state, observation=observation, advances=50_100)

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation_noisy", fake_noisy)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            seed_config_path=str(tmp_path / "seed.json"),
            reidentify_config_path=str(tmp_path / "exit.json"),
            max_advances=2_000_000,
        )
    )

    services.reidentify(
        AutoRngSeedResult(
            seed=SeedPair64(0x1111111122222222, 0x3333333344444444),
            expected_advances_hint=50_000,
            after_exit_reseed=True,
        )
    )

    assert search_ranges == [(40_000, 30_000)]


def test_main_window_auto_rng_exit_reidentify_searches_million_frames(app, tmp_path, monkeypatch):
    window = MainWindow()
    seed_state = SeedState32(0x12345678, 0x9ABCDEF0, 0x11111111, 0x22222222)
    # Twenty player blinks with one Pokemon NPC, starting at advance 900,000.
    # Project_Xs identifies the final blink at advance 900,234.
    observation = BlinkObservation.from_sequences(
        [0] * 20,
        [0, 13, 1, 2, 6, 11, 6, 8, 4, 5, 6, 6, 27, 5, 26, 19, 17, 12, 4, 2],
        offset_time=0.0,
    )
    search_ranges: list[tuple[int, int]] = []
    reidentify_noisy = main_window_module.reidentify_seed_from_observation_noisy

    def fake_load_config(path, blink_count):
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 1, 1),
                blink_count=blink_count,
            ),
            pokemon_npc=1,
        )

    def fake_capture(config, *_args, **_kwargs):
        assert config.blink_count == 20
        return observation

    def record_noisy(current_state, actual_observation, **kwargs):
        search_ranges.append((kwargs["search_min"], kwargs["search_max"]))
        return reidentify_noisy(current_state, actual_observation, **kwargs)

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation_noisy", record_noisy)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            seed_config_path=str(tmp_path / "seed.json"),
            reidentify_config_path=str(tmp_path / "exit.json"),
            max_advances=2_000_000,
        )
    )

    result = services.reidentify_exit(AutoRngSeedResult(seed=seed_state, current_advances=900_000))

    assert search_ranges == [(0, 1_000_000)]
    assert result.current_advances == 900_234
    assert result.seed == seed_state
    assert result.timing_seed == main_window_module.advance_seed_state(seed_state, 900_234).state
    assert result.pokemon_npc == 1
    assert result.advance_mode == "timeline"


def test_main_window_auto_rng_reidentify_after_exit_uses_reidentify_config(app, tmp_path, monkeypatch):
    window = MainWindow()
    observation = SimpleNamespace(offset_time=100.0)
    loaded: list[tuple[str, int]] = []
    capture_counts: list[int] = []
    normal_calls: list[SeedState32] = []
    noisy_calls: list[SeedState32] = []

    def fake_load_config(path, blink_count):
        loaded.append((str(path), blink_count))
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 1, 1),
                blink_count=blink_count,
            ),
            npc=7,
            pokemon_npc=2,
            timeline_npc=3,
            white_delay=0.5,
            advance_delay=11,
            advance_delay_2=13,
        )

    def fake_capture(config, *_args, **_kwargs):
        capture_counts.append(config.blink_count)
        return observation

    def fake_reidentify(current_state, _observation, **_kwargs):
        normal_calls.append(current_state)
        return ProjectXsReidentifyResult(state=current_state, observation=observation, advances=42)

    def fake_noisy(current_state, _observation, **_kwargs):
        noisy_calls.append(current_state)
        return ProjectXsReidentifyResult(state=current_state, observation=observation, advances=42)

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation", fake_reidentify)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation_noisy", fake_noisy)
    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 105.0)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            seed_config_path=str(tmp_path / "seed.json"),
            reidentify_config_path=str(tmp_path / "exit.json"),
        )
    )

    result = services.reidentify(
        AutoRngSeedResult(
            seed=SeedPair64(0x1111111122222222, 0x3333333344444444),
            after_exit_reseed=True,
        )
    )

    assert loaded == [
        (str(tmp_path / "seed.json"), 40),
        (str(tmp_path / "exit.json"), 20),
    ]
    assert capture_counts == [20]
    assert normal_calls == []
    assert noisy_calls == [SeedState32(0x11111111, 0x22222222, 0x33333333, 0x44444444)]
    assert result.current_advances == 82
    assert result.npc == 7
    assert result.after_exit_reseed is True
    assert result.advance_mode == "timeline"
    assert result.pokemon_npc == 2
    assert result.timeline_npc == 3
    assert result.white_delay == 0.5
    assert result.advance_delay == 11
    assert result.advance_delay_2 == 13


def test_main_window_auto_rng_exit_reidentify_uses_reidentify_config(app, tmp_path, monkeypatch):
    window = MainWindow()
    # Settle the initial combo refresh before observing only service loads.
    app.processEvents()
    observation = SimpleNamespace(offset_time=100.0)
    loaded: list[tuple[str, int]] = []
    capture_counts: list[int] = []
    noisy_calls: list[SeedState32] = []

    def fake_load_config(path, blink_count):
        loaded.append((str(path), blink_count))
        return ProjectXsTrackingConfig(
            source_path=tmp_path / Path(str(path)).name,
            capture=BlinkCaptureConfig(
                eye_image_path=tmp_path / "eye.png",
                roi=(0, 0, 1, 1),
                blink_count=blink_count,
            ),
            npc=0,
            pokemon_npc=2,
            timeline_npc=3,
            white_delay=0.5,
            advance_delay=11,
            advance_delay_2=13,
        )

    def fake_capture(config, *_args, **_kwargs):
        capture_counts.append(config.blink_count)
        return observation

    def fake_noisy(current_state, _observation, **_kwargs):
        noisy_calls.append(current_state)
        return ProjectXsReidentifyResult(state=current_state, observation=observation, advances=42)

    monkeypatch.setattr(main_window_module, "load_project_xs_config", fake_load_config)
    monkeypatch.setattr(main_window_module, "capture_player_blinks", fake_capture)
    monkeypatch.setattr(main_window_module, "reidentify_seed_from_observation_noisy", fake_noisy)
    monkeypatch.setattr(main_window_module.time, "perf_counter", lambda: 105.0)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            seed_config_path=str(tmp_path / "seed.json"),
            reidentify_config_path=str(tmp_path / "exit.json"),
        )
    )

    result = services.reidentify_exit(
        AutoRngSeedResult(seed=SeedPair64(0x1111111122222222, 0x3333333344444444))
    )
    QApplication.processEvents()

    assert loaded == [
        (str(tmp_path / "seed.json"), 40),
        (str(tmp_path / "exit.json"), 20),
    ]
    assert capture_counts == [20]
    assert noisy_calls == [SeedState32(0x11111111, 0x22222222, 0x33333333, 0x44444444)]
    assert result.current_advances == 47
    assert result.npc == 0
    assert result.advance_mode == "timeline"
    assert result.pokemon_npc == 2
    assert result.timeline_npc == 3
    assert result.white_delay == 0.5
    assert result.advance_delay == 11
    assert result.advance_delay_2 == 13


def _install_connected_native_backend(window, monkeypatch, backend) -> None:
    window._video_source_connected = True
    monkeypatch.setattr(window.easycon_tab, "_native_status", lambda: EasyConStatus.BRIDGE_CONNECTED)
    monkeypatch.setattr(window.easycon_tab, "_ensure_native_backend", lambda: backend)


def _run_with_qt_events(app, callback):
    results: list[object] = []
    errors: list[BaseException] = []

    def run() -> None:
        try:
            results.append(callback())
        except BaseException as exc:
            errors.append(exc)

    worker = threading.Thread(target=run)
    worker.start()
    deadline = time.perf_counter() + 2
    while worker.is_alive() and time.perf_counter() < deadline:
        app.processEvents()
        QTest.qWait(5)
    worker.join(timeout=0.1)
    app.processEvents()
    assert not worker.is_alive()
    return results, errors


@pytest.mark.parametrize("shiny_values", [(), (0,), (1,), (2,), (0, 1), (1, 2)])
@pytest.mark.parametrize("clear_history", [False, True])
def test_auto_rng_non_shiny_script_stop_preserves_reverse_lookup_and_checks_unique_shiny(
    app, tmp_path, monkeypatch, shiny_values, clear_history,
):
    window = MainWindow()
    hit_script = tmp_path / "hit.txt"
    reverse_script = tmp_path / "reverse.txt"
    seed_script = tmp_path / "seed.txt"
    for path in (hit_script, reverse_script, seed_script):
        path.write_text("A 100\n", encoding="utf-8")
    scripts, stopped, history_events = [], [], []

    class FakeBackend:
        def run_script_text(self, _text, name, *, script_dir):
            scripts.append(name)
            return "ok"

        def stop_current_script(self):
            stopped.append(True)

    # Different candidates deliberately share an advance/delay. Uniqueness
    # must be based on the final candidates, not the deduplicated delays.
    candidates = [
        State8(1204, 0, 0, index, (1, 2, 3, 4, 5, 6), 0, 0, 50, 24, shiny, 0, 0)
        for index, shiny in enumerate(shiny_values)
    ]
    frame = np.zeros((100, 200, 3), dtype=np.uint8)

    def extract(**kwargs):
        if "notes_image" in kwargs:
            return {"nature": "浮躁", "characteristic": "对声音敏感"}
        return {"stats": {"HP": 20, "攻击": 11, "防御": 10, "特攻": 11, "特防": 9, "速度": 11}}

    from auto_bdsp_rng.rng_core import _native as native_module

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(window, "_call_on_ui_thread", lambda action: action())
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _capture: frame)
    monkeypatch.setattr(window, "_pause_ocr_and_turn_to_stats_page", lambda **_kwargs: None)
    monkeypatch.setattr(main_window_module.time, "sleep", lambda _seconds: None)
    monkeypatch.setattr(main_window_module, "extract_pokemon_info", extract)
    monkeypatch.setattr(main_window_module, "generate_static_candidates", lambda *_args, **_kwargs: candidates)
    monkeypatch.setattr(native_module, "compute_iv_ranges", lambda *_args: [(0, 31)] * 6)
    monkeypatch.setattr(
        main_window_module, "measure_keyword_interval",
        lambda *_args, **_kwargs: DialogTimingResult(10.0, 12.0, 2.0),
    )
    window.autoHistoryEvent.connect(lambda event, args: history_events.append((event, args)))
    if clear_history:
        prepare = window.history_tab._archive._prepare_candidates

        def clear_during_preparation(event, values, **kwargs):
            window.history_tab.clear()
            return prepare(event, values, **kwargs)

        monkeypatch.setattr(window.history_tab._archive, "_prepare_candidates", clear_during_preparation)
    config = AutoRngConfig(
        script_dir=tmp_path, hit_script_path=hit_script, reverse_script_path=reverse_script,
        seed_script_path=seed_script, auto_reverse=True, loop_mode="infinite",
        shiny_threshold_seconds=3.0, max_advances=3,
    )
    services = replace(window._build_auto_rng_services(config), monotonic=lambda: 10.0)
    runner = AutoRngRunner(config, services=services, history_callback=window.autoHistoryEvent.emit)
    runner._seed_result = AutoRngSeedResult(seed=SeedPair64(1, 2), current_advances=1104, measured_at=10.0)
    runner._locked_target = AutoRngTarget(raw_target_advances=1204, used_delay=100)
    runner._completed_loops = 1
    runner._cycle_started = True
    runner._history("cycle_start", 1)
    runner.progress = AutoRngProgress(phase=AutoRngPhase.RUN_HIT_SCRIPT, loop_index=1)

    # Exercise the real hit monitor, its script cleanup, reverse service,
    # history admission and runner decision together.
    runner.run(max_steps=2)

    assert stopped == [True]
    assert scripts == ["hit.txt", "reverse.txt"]
    reverse_events = [args for event, args in history_events if event == "reverse_lookup_results"]
    if clear_history and candidates:
        assert not reverse_events
    else:
        assert len(reverse_events) == 1
        assert tuple(reverse_events[0][0]) == tuple(candidates)
    cycle_results = [args for event, args in history_events if event == "cycle_result"]
    expected_shiny = len(shiny_values) == 1 and shiny_values[0] in (1, 2)
    assert len(cycle_results) == 1 and cycle_results[0][0] is expected_shiny
    if expected_shiny:
        assert runner.progress.phase == AutoRngPhase.COMPLETED
        assert "反查唯一候选为闪光" in runner.progress.log_message
        runner.run(max_steps=5)
        assert scripts == ["hit.txt", "reverse.txt"]
    else:
        assert runner.progress.phase == AutoRngPhase.RUN_SEED_SCRIPT
        # The same run's search token must remain usable after ordinary cleanup.
        assert isinstance(services.search_candidates(runner._seed_result), list)


def test_auto_reverse_lookup_uses_three_expansion_levels_before_success_or_failure(app, tmp_path, monkeypatch):
    window = MainWindow()
    reverse_script = tmp_path / "reverse.txt"
    reverse_script.write_text("A 100\n", encoding="utf-8")
    frame = np.zeros((1080, 1920, 3), dtype=np.uint8)
    expansion_levels: list[int] = []
    fallback_flags: list[bool] = []
    iv_range_calls: list[list[int]] = []
    generated: list[object] = []
    history_events: list[tuple[str, object]] = []

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            return "ok"

    def fake_extract_pokemon_info(**kwargs):
        if "notes_image" in kwargs:
            return {"stats": None, "nature": "浮躁", "characteristic": "对声音敏感"}
        expansion_levels.append(kwargs["stats_region_expansion_level"])
        fallback_flags.append(kwargs["allow_stats_page_fallback"])
        return {
            "stats": {"HP": 20, "攻击": 11, "防御": 10, "特攻": 11, "特防": 9, "速度": 11},
            "nature": None,
            "characteristic": None,
        }

    def fake_compute_iv_ranges(_base_stats, actual_stats, _nature, _level):
        iv_range_calls.append(list(actual_stats))
        if len(iv_range_calls) < 3:
            return [(31, 0)] * 6
        return [(0, 31)] * 6

    candidate = SimpleNamespace(advances=1204, ivs=(1, 2, 3, 4, 5, 6), ec=0, pid=0)

    def fake_generate(criteria):
        generated.append(criteria)
        return [candidate]

    from auto_bdsp_rng.rng_core import _native as native_module

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(main_window_module.time, "sleep", lambda _seconds: None)
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _capture: frame)
    monkeypatch.setattr(window, "_pause_ocr_and_turn_to_stats_page", lambda **_kwargs: None)
    monkeypatch.setattr(main_window_module, "extract_pokemon_info", fake_extract_pokemon_info)
    monkeypatch.setattr(
        main_window_module,
        "recognize_characteristic_full_frame",
        lambda _frame: pytest.fail("合法个性不应触发全图 OCR"),
    )
    monkeypatch.setattr(main_window_module, "generate_static_candidates", fake_generate)
    monkeypatch.setattr(native_module, "compute_iv_ranges", fake_compute_iv_ranges)
    window.autoHistoryEvent.connect(lambda event, args: history_events.append((event, args)))
    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, reverse_script_path=reverse_script)
    )

    observed_delays = services.run_reverse_lookup(
        AutoRngSeedResult(seed=SeedPair64(1, 2)),
        AutoRngTarget(raw_target_advances=1204, used_delay=1452),
    )

    assert expansion_levels == [0, 1, 2]
    assert fallback_flags == [False, False, False]
    assert iv_range_calls == [[20, 11, 10, 11, 9, 11]] * 3
    assert len(generated) == 1
    assert history_events[-1][0] == "reverse_lookup_results"
    assert history_events[-1][1][0] == (candidate,)
    assert history_events[-1][1][2] == (1452,)
    assert observed_delays.delays == (1452,)
    assert observed_delays.candidates == (candidate,)

    expansion_levels.clear()
    fallback_flags.clear()
    history_events.clear()
    monkeypatch.setattr(native_module, "compute_iv_ranges", lambda *_args: [(31, 0)] * 6)

    observed_delays = services.run_reverse_lookup(
        AutoRngSeedResult(seed=SeedPair64(1, 2)),
        AutoRngTarget(raw_target_advances=1204, used_delay=1452),
    )

    assert expansion_levels == [0, 1, 2]
    assert fallback_flags == [False, False, False]
    assert history_events[-1][0] == "reverse_lookup_results"
    assert history_events[-1][1][0] == []
    assert observed_delays.delays == ()
    assert observed_delays.candidates == ()
    log_text = window.auto_rng_tab.log_view.toPlainText()
    assert "能力页 OCR 第1次（原始六项 ROI）" in log_text
    assert "能力页 OCR 第2次（六项 ROI 每边扩大约 12%（至少 4px））" in log_text
    assert "能力页 OCR 第3次（六项 ROI 每边扩大约 24%（至少 8px））" in log_text
    assert "OCR 能力值: HP=20 / 攻击=11 / 防御=10 / 特攻=11 / 特防=9 / 速度=11" in log_text
    assert "3次尝试均未找到匹配个体" in log_text


def test_auto_reverse_lookup_falls_back_to_full_frame_and_continues_without_characteristic(
    app, tmp_path, monkeypatch,
):
    window = MainWindow()
    reverse_script = tmp_path / "reverse.txt"
    reverse_script.write_text("A 100\n", encoding="utf-8")
    frame = np.zeros((1080, 1920, 3), dtype=np.uint8)
    extract_calls: list[str] = []
    full_frame_calls: list[object] = []
    page_turns: list[bool] = []
    generated: list[object] = []
    history_events: list[tuple[str, object]] = []
    full_frame_results = iter(["对声音敏感", None, None])
    note_results = iter(["不是标准个性", None, None])

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            return "ok"

    def fake_extract_pokemon_info(**kwargs):
        if "notes_image" in kwargs:
            extract_calls.append("notes")
            return {"stats": None, "nature": "浮躁", "characteristic": next(note_results)}
        extract_calls.append("stats")
        return {
            "stats": {"HP": 20, "攻击": 11, "防御": 10, "特攻": 11, "特防": 9, "速度": 11},
            "nature": None,
            "characteristic": None,
        }

    def fake_full_frame(image):
        full_frame_calls.append(image)
        return next(full_frame_results)

    candidate = SimpleNamespace(advances=1204, ivs=(1, 2, 3, 4, 5, 6), ec=0, pid=0)
    other_candidate = SimpleNamespace(
        advances=1205,
        ivs=(31, 0, 0, 0, 0, 0),
        ec=0,
        pid=1,
    )

    def fake_generate(criteria):
        generated.append(criteria)
        return [candidate, other_candidate]

    from auto_bdsp_rng.rng_core import _native as native_module

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(main_window_module.time, "sleep", lambda _seconds: None)
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _capture: frame)
    monkeypatch.setattr(
        window,
        "_pause_ocr_and_turn_to_stats_page",
        lambda **_kwargs: page_turns.append(True),
    )
    monkeypatch.setattr(main_window_module, "extract_pokemon_info", fake_extract_pokemon_info)
    monkeypatch.setattr(main_window_module, "recognize_characteristic_full_frame", fake_full_frame)
    monkeypatch.setattr(main_window_module, "generate_static_candidates", fake_generate)
    monkeypatch.setattr(native_module, "compute_iv_ranges", lambda *_args: [(0, 31)] * 6)
    window.autoHistoryEvent.connect(lambda event, args: history_events.append((event, args)))
    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, reverse_script_path=reverse_script)
    )

    services.run_reverse_lookup(
        AutoRngSeedResult(seed=SeedPair64(1, 2)),
        AutoRngTarget(raw_target_advances=1204),
    )

    assert extract_calls == ["notes", "stats"]
    assert full_frame_calls == [frame]
    assert page_turns == [True]
    assert len(generated) == 1
    assert history_events[-1][1][0] == (candidate,)
    assert history_events[-1][1][1] == "对声音敏感"
    assert "全图个性匹配成功: 对声音敏感" in window.auto_rng_tab.log_view.toPlainText()

    window.auto_rng_tab.log_view.clear()
    run_logs: list[tuple[str, str]] = []
    monkeypatch.setattr(
        window,
        "_write_run_log",
        lambda _source, message, *, level="INFO": run_logs.append((level, message)),
    )
    services.run_reverse_lookup(
        AutoRngSeedResult(seed=SeedPair64(1, 2)),
        AutoRngTarget(raw_target_advances=1204),
    )

    assert extract_calls == ["notes", "stats", "notes", "stats"]
    assert full_frame_calls == [frame, frame]
    assert page_turns == [True, True]
    assert len(generated) == 2
    assert history_events[-1][0] == "reverse_lookup_results"
    assert history_events[-1][1][0] == (candidate, other_candidate)
    assert history_events[-1][1][1] is None
    assert history_events[-1][1][3]["characteristic_match_failed"] is True
    log_text = window.auto_rng_tab.log_view.toPlainText()
    assert "个性匹配失败" in log_text
    assert "已忽略个性条件，将按性格和能力值继续反查" in log_text
    assert "未找到匹配个体" not in log_text
    history_text = window.history_tab.text_view.toPlainText()
    assert "个性匹配失败，已忽略个性条件" in history_text
    assert "反查结果 (2 个匹配)" in history_text
    assert (
        "WARNING",
        "个性匹配失败，已忽略个性条件；反查完成；候选 2 个",
    ) in run_logs
    assert not any("反查失败" in message for _level, message in run_logs)

    window.auto_rng_tab.log_view.clear()
    window.history_tab.clear()
    app.processEvents()
    history_events.clear()
    run_logs.clear()
    empty_searches: list[object] = []

    def fake_empty_generate(criteria):
        empty_searches.append(criteria)
        return []

    monkeypatch.setattr(main_window_module, "generate_static_candidates", fake_empty_generate)
    services.run_reverse_lookup(
        AutoRngSeedResult(seed=SeedPair64(1, 2)),
        AutoRngTarget(raw_target_advances=1204),
    )

    assert extract_calls[-4:] == ["notes", "stats", "stats", "stats"]
    assert full_frame_calls == [frame, frame, frame]
    assert page_turns == [True, True, True]
    assert len(empty_searches) == 3
    assert history_events[-1][0] == "reverse_lookup_results"
    assert history_events[-1][1][0] == []
    assert history_events[-1][1][1] is None
    final_context = history_events[-1][1][3]
    assert final_context["characteristic_match_failed"] is True
    assert final_context["stats"] == {
        "HP": 20,
        "攻击": 11,
        "防御": 10,
        "特攻": 11,
        "特防": 9,
        "速度": 11,
    }
    log_text = window.auto_rng_tab.log_view.toPlainText()
    assert "个性匹配失败" in log_text
    assert "已忽略个性条件，将按性格和能力值继续反查" in log_text
    assert "3次尝试均未找到匹配个体" in log_text
    history_text = window.history_tab.text_view.toPlainText()
    assert history_text.index("个性匹配失败，已忽略个性条件") < history_text.index(
        "反查结果: 未找到匹配个体"
    )
    assert (
        "WARNING",
        "个性匹配失败，已忽略个性条件；反查完成；候选 0 个",
    ) in run_logs
    assert not any("反查失败" in message for _level, message in run_logs)


def test_main_window_auto_rng_run_script_service_uses_native_backend(app, tmp_path, monkeypatch):
    window = MainWindow()
    calls: list[tuple[str, str, Path]] = []

    class FakeBackend:
        def run_script_text(self, script_text: str, name: str, *, script_dir: Path) -> str:
            calls.append((script_text, name, script_dir))
            return "ok"

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    assert services.run_script_text("A 100", "hit.txt") == "ok"
    assert calls == [("A 100", "hit.txt", tmp_path)]


def test_auto_rng_script_installs_overlay_generation_before_backend_runs(app, tmp_path, monkeypatch):
    window = MainWindow()
    image_result = object()
    observations: list[tuple[int, object | None]] = []

    class FakeBackend:
        def __init__(self):
            self.image_callback = None

        def set_image_result_callback(self, callback):
            self.image_callback = callback

        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            observations.append((window._easycon_run_generation, self.image_callback))
            assert self.image_callback is not None
            self.image_callback(image_result)
            return "ok"

    backend = FakeBackend()
    _install_connected_native_backend(window, monkeypatch, backend)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))
    results: list[object] = []
    errors: list[BaseException] = []

    def run_service() -> None:
        try:
            results.append(services.run_script_text("A 100", "hit.txt"))
        except BaseException as exc:
            errors.append(exc)

    worker = threading.Thread(target=run_service)
    worker.start()
    deadline = time.perf_counter() + 2
    while worker.is_alive() and time.perf_counter() < deadline:
        app.processEvents()
        QTest.qWait(5)
    worker.join(timeout=0.1)
    app.processEvents()

    assert not worker.is_alive()
    assert errors == []
    assert results == ["ok"]
    assert len(observations) == 1
    assert observations[0][0] == 1
    assert observations[0][1] is not None
    assert window._latest_easycon_image_search_result is image_result
    window._video_source_connected = False


@pytest.mark.parametrize("target_species", [481, 488])
def test_roamer_shiny_ocr_starts_only_after_battle_image_event(
    app,
    tmp_path,
    monkeypatch,
    target_species,
):
    window = MainWindow()
    ocr_started = threading.Event()
    calls: list[str] = []

    class FakeBackend:
        def __init__(self) -> None:
            self.image_callback = None

        def set_image_result_callback(self, callback) -> None:
            self.image_callback = callback

        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            assert self.image_callback is not None
            calls.append("script")
            self.image_callback(SimpleNamespace(label_name="艾姆利多在水域", script_value=99))
            self.image_callback(SimpleNamespace(label_name="宝可表", script_value=95))
            assert not ocr_started.wait(timeout=0.05)
            calls.append("battle")
            self.image_callback(SimpleNamespace(label_name="宝可表", script_value=94))
            assert ocr_started.wait(timeout=1.0)
            return "ok"

        def stop_current_script(self) -> None:
            return None

    def fake_measure(_capture_frame, _read_text, **_kwargs):
        calls.append("ocr")
        ocr_started.set()
        return DialogTimingResult(101.0, 104.5, 3.5)

    backend = FakeBackend()
    _install_connected_native_backend(window, monkeypatch, backend)
    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure)
    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            target_species=target_species,
            shiny_threshold_seconds=3.0,
        )
    )

    results, errors = _run_with_qt_events(
        app,
        lambda: services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0),
    )

    assert errors == []
    assert results == [main_window_module.ShinyCheckResult(is_shiny=True, interval_seconds=3.5)]
    assert calls == ["script", "battle", "ocr"]
    assert window._easycon_image_result_observers == {}
    window._video_source_connected = False


def test_roamer_shiny_check_returns_unknown_when_script_ends_without_battle_event(
    app,
    tmp_path,
    monkeypatch,
):
    window = MainWindow()
    ocr_calls: list[bool] = []

    class FakeBackend:
        def set_image_result_callback(self, _callback) -> None:
            return None

        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            return "ok"

        def stop_current_script(self) -> None:
            return None

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(
        main_window_module,
        "measure_keyword_interval",
        lambda *_args, **_kwargs: ocr_calls.append(True),
    )
    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, target_species=481, shiny_threshold_seconds=3.0)
    )

    results, errors = _run_with_qt_events(
        app,
        lambda: services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0),
    )

    assert errors == []
    assert results == [main_window_module.ShinyCheckResult(is_shiny=False)]
    assert ocr_calls == []
    assert window._easycon_image_result_observers == {}
    window._video_source_connected = False


def test_roamer_shiny_check_can_be_cancelled_while_waiting_for_battle_event(
    app,
    tmp_path,
    monkeypatch,
):
    window = MainWindow()
    script_started = threading.Event()
    script_stopped = threading.Event()
    ocr_calls: list[bool] = []

    class FakeBackend:
        def set_image_result_callback(self, _callback) -> None:
            return None

        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            script_started.set()
            assert script_stopped.wait(timeout=1.0)
            return "cancelled"

        def stop_current_script(self) -> None:
            script_stopped.set()

    def cancel_when_script_starts() -> None:
        assert script_started.wait(timeout=1.0)
        window._capture_cancel.set()

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(
        main_window_module,
        "measure_keyword_interval",
        lambda *_args, **_kwargs: ocr_calls.append(True),
    )
    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, target_species=481, shiny_threshold_seconds=3.0)
    )
    canceller = threading.Thread(target=cancel_when_script_starts)
    canceller.start()

    results, errors = _run_with_qt_events(
        app,
        lambda: services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0),
    )
    canceller.join(timeout=0.1)

    assert results == []
    assert len(errors) == 1
    assert "自动流程已停止" in str(errors[0])
    assert not canceller.is_alive()
    assert script_stopped.is_set()
    assert ocr_calls == []
    assert window._easycon_image_result_observers == {}
    window._video_source_connected = False


def test_non_roamer_shiny_ocr_starts_while_script_is_running(app, tmp_path, monkeypatch):
    window = MainWindow()
    ocr_started = threading.Event()
    ocr_started_during_script: list[bool] = []

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            ocr_started_during_script.append(ocr_started.wait(timeout=1.0))
            return "ok"

        def stop_current_script(self) -> None:
            return None

    def fake_measure(_capture_frame, _read_text, **_kwargs):
        ocr_started.set()
        return DialogTimingResult(101.0, 103.0, 2.0)

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure)
    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, target_species=492, shiny_threshold_seconds=3.0)
    )

    results, errors = _run_with_qt_events(
        app,
        lambda: services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0),
    )

    assert errors == []
    assert results == [main_window_module.ShinyCheckResult(is_shiny=False, interval_seconds=2.0)]
    assert ocr_started_during_script == [True]
    window._video_source_connected = False


@pytest.mark.parametrize(
    ("target_species", "send_out_keyword"),
    [(387, "去吧"), (390, "上吧"), (393, "去吧")],
)
def test_starter_shiny_check_accepts_send_out_text_then_uses_independent_battle_roi(
    app,
    tmp_path,
    monkeypatch,
    target_species,
    send_out_keyword,
):
    window = MainWindow()
    logs: list[str] = []
    slices: list[object] = []
    measure_calls: list[dict[str, object]] = []

    class FakeFrame:
        shape = (1080, 1920, 3)

        def __getitem__(self, key):
            slices.append(key)
            return key

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            return "ok"

        def stop_current_script(self) -> None:
            return None

    def fake_measure(capture_frame, _read_text, **kwargs):
        assert capture_frame() == (slice(540, 1080, None), slice(0, 1920, None))
        second_capture = kwargs["second_capture_frame"]
        assert second_capture() == (slice(620, 715, None), slice(1540, 1710, None))
        callback = kwargs["event_callback"]
        first = main_window_module.DialogTimingEvent("first_seen", 101.25, 1.25, keyword=send_out_keyword)
        second = main_window_module.DialogTimingEvent("second_seen", 104.75, 4.75, 3.5, "战斗")
        callback(main_window_module.DialogTimingEvent("monitor_started", 100.0, 0.0))
        callback(first)
        callback(second)
        measure_calls.append(kwargs)
        return DialogTimingResult(101.25, 104.75, 3.5, (first, second))

    window.auto_rng_tab.captureLog.connect(logs.append)
    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(window, "_call_on_ui_thread", lambda callback: callback())
    monkeypatch.setattr(window, "_ocr_region_config", OcrRegionConfig)
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _config: FakeFrame())
    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure)

    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            target_species=target_species,
            shiny_threshold_seconds=3.0,
        )
    )
    result = services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0)

    assert result == main_window_module.ShinyCheckResult(
        is_shiny=True,
        interval_seconds=3.5,
        first_event_text=send_out_keyword,
        second_event_text="战斗",
    )
    assert len(measure_calls) == 1
    assert measure_calls[0]["first_keyword"] == ("去吧", "上吧")
    assert measure_calls[0]["second_keyword"] == ("战斗", "戰鬥")
    assert callable(measure_calls[0]["second_capture_frame"])
    assert slices == [
        (slice(540, 1080, None), slice(0, 1920, None)),
        (slice(620, 715, None), slice(1540, 1710, None)),
    ]
    assert any("御三家战斗区域有效 ROI" in message for message in logs)
    assert any(f"识别到「{send_out_keyword}」" in message for message in logs)
    assert any("识别到「战斗」" in message and "关键词间隔 3.500s" in message for message in logs)


@pytest.mark.parametrize(
    ("target_species", "expected_stage", "expected_action", "first_event_text", "second_event_text"),
    [
        (492, "出现了", "按未出闪继续自动流程", "出现了", "去吧"),
        (387, "去吧/上吧", "停止自动流程并等待人工确认", "去吧/上吧", "战斗"),
    ],
)
def test_main_window_auto_rng_shiny_timeout_returns_unknown_result(
    app,
    tmp_path,
    monkeypatch,
    target_species,
    expected_stage,
    expected_action,
    first_event_text,
    second_event_text,
):
    window = MainWindow()
    stops: list[bool] = []
    logs: list[str] = []

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            return "ok"

        def stop_current_script(self) -> None:
            stops.append(True)

    backend = FakeBackend()
    window.auto_rng_tab.captureLog.connect(logs.append)
    _install_connected_native_backend(window, monkeypatch, backend)
    monkeypatch.setattr(window, "_call_on_ui_thread", lambda callback: callback())

    def raise_timeout(*_args, **_kwargs):
        event = main_window_module.DialogTimingEvent("timeout_before_first", 31.0, 31.0)
        callback = _kwargs.get("event_callback")
        if callback is not None:
            callback(event)
        raise main_window_module.DialogKeywordTimeoutError(
            "OCR timeout",
            stage="before_first",
            event=event,
            events=(event,),
        )

    monkeypatch.setattr(main_window_module, "measure_keyword_interval", raise_timeout)
    services = window._build_auto_rng_services(
        AutoRngConfig(
            script_dir=tmp_path,
            escape_continue=True,
            target_species=target_species,
            shiny_threshold_seconds=2.8,
        )
    )

    result = services.run_hit_script_with_shiny_check("A 100", "hit.txt", 2.8)

    assert result.is_shiny is False
    assert result.interval_seconds is None
    assert result.first_event_text == first_event_text
    assert result.second_event_text == second_event_text
    assert stops == []
    assert any("阶段=等待" in message and expected_stage in message for message in logs)
    assert any(expected_action in message for message in logs)


def test_main_window_auto_rng_shiny_check_crops_default_roi_and_logs_event_times(app, tmp_path, monkeypatch):
    window = MainWindow()
    logs: list[str] = []
    slices: list[object] = []

    class FakeFrame:
        shape = (100, 200, 3)

        def __getitem__(self, key):
            slices.append(key)
            return "dialog-roi"

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            return "ok"

    def fake_measure(capture_frame, _read_text, **kwargs):
        assert capture_frame() == "dialog-roi"
        assert kwargs["first_keyword"] == "出现了！"
        assert kwargs["second_keyword"] == ("去吧", "上吧")
        assert kwargs["second_capture_frame"] is None
        callback = kwargs["event_callback"]
        callback(main_window_module.DialogTimingEvent("monitor_started", 100.0, 0.0))
        first = main_window_module.DialogTimingEvent("first_seen", 101.25, 1.25, keyword="出现了！")
        second = main_window_module.DialogTimingEvent("second_seen", 104.75, 4.75, 3.5, "上吧")
        callback(first)
        callback(second)
        return DialogTimingResult(101.25, 104.75, 3.5, (first, second))

    window.auto_rng_tab.captureLog.connect(logs.append)
    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(window, "_call_on_ui_thread", lambda callback: callback())
    monkeypatch.setattr(window, "_ocr_region_config", OcrRegionConfig)
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _config: FakeFrame())
    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure)

    services = window._build_auto_rng_services(
        AutoRngConfig(script_dir=tmp_path, target_species=492, shiny_threshold_seconds=3.0)
    )
    result = services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0)

    assert result == main_window_module.ShinyCheckResult(is_shiny=True, interval_seconds=3.5)
    assert slices == [(slice(50, 100, None), slice(0, 200, None))]
    assert any(
        "首关键词：撞闪脚本运行期间持续监控，脚本结束后宽限 30.000s" in message
        and "次关键词：识别首关键词后等待 30.000s" in message
        and "脚本硬超时 300.000s" in message
        for message in logs
    )
    assert any("有效 ROI" in message and "Y=50" in message and "H=50" in message for message in logs)
    assert any("识别到「出现了! / 出现了！」" in message and "监控累计 1.250s" in message for message in logs)
    assert any("识别到「上吧」" in message and "关键词间隔 3.500s" in message for message in logs)
    assert not any("御三家战斗区域" in message for message in logs)


def test_main_window_auto_rng_shiny_check_propagates_script_error_before_ocr_result(app, tmp_path, monkeypatch):
    window = MainWindow()

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            raise RuntimeError("EasyCon failed")

        def stop_current_script(self) -> None:
            pass

    def fake_measure(_capture_frame, _read_text, **kwargs):
        deadline = time.monotonic() + 1.0
        while not kwargs["should_stop"]() and time.monotonic() < deadline:
            time.sleep(0.001)
        raise RuntimeError("monitor stopped")

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    monkeypatch.setattr(window, "_call_on_ui_thread", lambda callback: callback())
    monkeypatch.setattr(main_window_module, "measure_keyword_interval", fake_measure)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path, shiny_threshold_seconds=3.0))

    with pytest.raises(RuntimeError, match="EasyCon failed"):
        services.run_hit_script_with_shiny_check("A 100", "hit.txt", 3.0)


def test_main_window_auto_rng_script_rejects_when_broker_is_disconnected(app, tmp_path, monkeypatch):
    window = MainWindow()
    calls: list[str] = []

    class FakeBackend:
        def run_script_text(self, script_text: str, name: str, *, script_dir: Path) -> str:
            calls.append(name)
            return "ok"

    backend = FakeBackend()
    monkeypatch.setattr(window.easycon_tab, "_native_status", lambda: EasyConStatus.BRIDGE_CONNECTED)
    monkeypatch.setattr(window.easycon_tab, "_ensure_native_backend", lambda: backend)
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    with pytest.raises(RuntimeError, match="连接视频源"):
        services.run_script_text("A 100", "hit.txt")
    assert calls == []


def test_main_window_auto_rng_run_script_syncs_easycon_status_and_output(app, tmp_path, monkeypatch):
    window = MainWindow()
    started = datetime(2026, 5, 8, 12, 0, 0)
    ended = datetime(2026, 5, 8, 12, 0, 1)

    class FakeBackend:
        def run_script_text(self, script_text: str, name: str, *, script_dir: Path) -> EasyConRunResult:
            assert script_dir == tmp_path
            return EasyConRunResult(
                status=EasyConStatus.COMPLETED,
                exit_code=0,
                started_at=started,
                ended_at=ended,
                script_path=tmp_path / name,
                port="COM1",
                stdout="done\n",
            )

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    services.run_script_text("A 100", "hit.txt")
    QApplication.processEvents()

    assert window.easycon_tab.task_state_text == "已完成"
    assert "自动流程运行脚本: hit.txt" in window.easycon_tab.log_view.toPlainText()
    assert "done" in window.easycon_tab.log_view.toPlainText()
    assert window.easycon_tab.easycon_status.currentMessage() == "已完成，连接保持"


def test_main_window_auto_rng_run_script_raises_on_easycon_failure(app, tmp_path, monkeypatch):
    window = MainWindow()
    started = datetime(2026, 5, 24, 12, 0, 0)
    ended = datetime(2026, 5, 24, 12, 0, 1)
    finished_results: list[object] = []
    failed_messages: list[str] = []
    window.autoScriptFinished.connect(finished_results.append)
    window.autoScriptFailed.connect(failed_messages.append)

    class FakeBackend:
        def run_script_text(self, script_text: str, name: str, *, script_dir: Path) -> EasyConRunResult:
            assert script_dir == tmp_path
            return EasyConRunResult(
                status=EasyConStatus.FAILED,
                exit_code=1,
                started_at=started,
                ended_at=ended,
                script_path=tmp_path / name,
                port="COM7",
                stdout="CLI 模式[right_press]: 准备\n",
                stderr="串口连接失败: COM7\n",
            )

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    services = window._build_auto_rng_services(AutoRngConfig(script_dir=tmp_path))

    with pytest.raises(RuntimeError, match="串口连接失败"):
        services.run_script_text("A 100", "BDSP测种.txt")
    QApplication.processEvents()

    assert "串口连接失败" in window.easycon_tab.log_view.toPlainText()
    assert len(finished_results) == 1
    assert failed_messages == []


def test_main_window_auto_tid_run_script_uses_native_backend_and_script_dir(app, tmp_path, monkeypatch):
    window = MainWindow()
    calls: list[tuple[str, str, Path]] = []

    class FakeBackend:
        def run_script_text(self, script_text: str, name: str, *, script_dir: Path) -> str:
            calls.append((script_text, name, script_dir))
            return "ok"

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    services = window._build_auto_tid_rng_services(AutoTidRngConfig(script_dir=tmp_path))

    assert services.run_script_text("A 100", "tid.txt") == "ok"
    assert calls == [("A 100", "tid.txt", tmp_path)]
    assert window.easycon_tab._native_run_reserved is False


def test_main_window_auto_tid_releases_native_reservation_after_base_exception(app, tmp_path, monkeypatch):
    window = MainWindow()

    class FatalScriptError(BaseException):
        pass

    class FakeBackend:
        def run_script_text(self, _script_text: str, _name: str, *, script_dir: Path) -> str:
            assert script_dir == tmp_path
            raise FatalScriptError("fatal script failure")

    _install_connected_native_backend(window, monkeypatch, FakeBackend())
    services = window._build_auto_tid_rng_services(AutoTidRngConfig(script_dir=tmp_path))

    with pytest.raises(FatalScriptError, match="fatal script failure"):
        services.run_script_text("A 100", "tid.txt")

    assert window.easycon_tab._native_run_reserved is False
    assert window.easycon_tab.task_state_text == "失败"


def test_main_window_send_easycon_right_reuses_connected_native_backend(app, monkeypatch):
    window = MainWindow()
    presses: list[tuple[str, int]] = []

    class FakeBackend:
        def press(self, button: str, duration_ms: int) -> None:
            presses.append((button, duration_ms))

    backend = FakeBackend()
    _install_connected_native_backend(window, monkeypatch, backend)

    window._send_easycon_right(log_details=False)

    assert presses == [("RIGHT", 200)]


def test_main_window_applies_selected_roi(app, monkeypatch):
    window = MainWindow()

    class FakeImage:
        shape = (10, 12)

    monkeypatch.setattr("auto_bdsp_rng.blink_detection.project_xs._load_eye_template", lambda _config: FakeImage())

    window.apply_selected_roi((20, 30, 40, 50))

    assert window.x.text() == "20"
    assert window.y.text() == "30"
    assert window.w.text() == "40"
    assert window.h.text() == "50"


def test_preview_selection_cancel_keeps_previous_roi(app, monkeypatch):
    window = MainWindow()
    window.x.setText("1")
    window.y.setText("2")
    window.w.setText("30")
    window.h.setText("40")
    window._selection_mode = "roi"
    window._roi_before_selection = (1, 2, 30, 40)
    window.preview_label.set_selection_enabled(True)
    monkeypatch.setattr(window, "_confirm_preview_selection", lambda _roi: False)

    window._handle_preview_selection((10, 20, 50, 60))

    assert (window.x.text(), window.y.text(), window.w.text(), window.h.text()) == ("1", "2", "30", "40")
    assert window._selection_mode is None


def test_preview_selection_cancel_keeps_previous_eye_path(app, monkeypatch, tmp_path):
    window = MainWindow()
    old_eye = tmp_path / "old_eye.png"
    window._eye_image_path = old_eye
    initial_frame = np.full((12, 16, 3), 20, dtype=np.uint8)
    live_frame = np.full((12, 16, 3), 220, dtype=np.uint8)
    rendered_frames = []
    monkeypatch.setattr(
        window,
        "_frame_to_pixmap",
        lambda frame: rendered_frames.append(frame) or QPixmap(16, 12),
    )
    window._latest_preview_frame = initial_frame
    window._latest_annotated_preview_frame = initial_frame
    window._video_source_connected = True
    window._preview_timer.start()
    window.start_eye_capture_selection()

    frozen_frame = window._selection_preview_frame
    assert frozen_frame is not initial_frame
    assert np.array_equal(frozen_frame, initial_frame)
    assert window._preview_timer.isActive()

    window._latest_preview_frame = live_frame
    window._latest_annotated_preview_frame = live_frame
    window._display_frame(live_frame)
    assert rendered_frames[-1] is frozen_frame

    called = []
    monkeypatch.setattr(window, "_confirm_preview_selection", lambda _roi: False)
    monkeypatch.setattr(window, "apply_selected_eye", lambda _roi: called.append(_roi))

    window._handle_preview_selection((10, 20, 30, 40))

    assert window._eye_image_path == old_eye
    assert called == []
    assert window._selection_mode is None
    assert window._selection_preview_frame is None
    assert rendered_frames[-1] is live_frame
    assert window._preview_timer.isActive()


def test_eye_capture_uses_frozen_frame_then_restores_live_preview(app, monkeypatch, tmp_path):
    window = MainWindow()
    frozen_frame = np.full((12, 16, 3), 40, dtype=np.uint8)
    live_frame = np.full((12, 16, 3), 200, dtype=np.uint8)
    rendered_frames = []
    monkeypatch.setattr(
        window,
        "_frame_to_pixmap",
        lambda frame: rendered_frames.append(frame) or QPixmap(16, 12),
    )
    window._selection_preview_frame = frozen_frame
    window._latest_preview_frame = live_frame
    window._latest_annotated_preview_frame = live_frame
    window._selection_mode = "eye"
    window._resume_preview_after_selection = True
    window._video_source_connected = True
    window._preview_timer.start()
    written_images = []

    import cv2

    monkeypatch.setattr(main_window_module, "resource_path", lambda *_parts: tmp_path)
    monkeypatch.setattr(window, "_selected_config_path", lambda: "profile.json")
    monkeypatch.setattr(
        main_window_module,
        "write_image",
        lambda _path, image: written_images.append(image.copy()),
    )

    window.apply_selected_eye((2, 3, 4, 5))

    assert len(written_images) == 1
    assert written_images[0].shape == (5, 4)
    assert np.all(written_images[0] == 40)
    assert window._selection_mode == "roi"
    assert window._selection_preview_frame is None
    assert window.preview_label._selection_enabled
    assert rendered_frames[-1] is live_frame
    assert window._preview_timer.isActive()


def test_eye_capture_updates_template_in_chinese_install_directory(app, monkeypatch, tmp_path):
    from auto_bdsp_rng.image_io import read_image

    window = MainWindow()
    output_dir = tmp_path / "中文软件目录 with spaces" / "images"
    monkeypatch.setattr(main_window_module, "resource_path", lambda *_parts: output_dir)
    monkeypatch.setattr(window, "_selected_config_path", lambda: "中文配置.json")
    window._selection_preview_frame = np.full((12, 16, 3), 40, dtype=np.uint8)
    window._latest_preview_frame = np.full((12, 16, 3), 200, dtype=np.uint8)
    failures = []
    monkeypatch.setattr(window, "_show_error", lambda *args: failures.append(args))

    window.apply_selected_eye((2, 3, 4, 5), preserve_roi=True)

    assert not failures
    assert window._eye_image_path == output_dir / "中文配置_eye.png"
    assert np.all(read_image(window._eye_image_path) == 40)
    window._selection_preview_frame = np.full((12, 16, 3), 80, dtype=np.uint8)
    window.apply_selected_eye((2, 3, 4, 5), preserve_roi=True)
    assert not failures
    assert np.all(read_image(window._eye_image_path) == 80)


def test_raw_screenshot_saves_to_chinese_filename(app, monkeypatch, tmp_path):
    from auto_bdsp_rng.image_io import read_image

    window = MainWindow()
    frame = np.arange(6 * 8 * 3, dtype=np.uint8).reshape((6, 8, 3))
    output = tmp_path / "中文截图目录 with spaces" / "原始截图.png"
    monkeypatch.setattr(main_window_module.QFileDialog, "getSaveFileName", lambda *_args: (str(output), ""))
    monkeypatch.setattr(window, "_capture_preview_frame_for_config", lambda _config: frame)
    failures = []
    monkeypatch.setattr(window, "_show_error", lambda *args: failures.append(args))

    window.save_raw_screenshot()

    assert not failures
    assert np.array_equal(read_image(output), frame)


def test_preview_label_stores_ocr_overlay_region(app):
    window = MainWindow()

    window.preview_label.set_ocr_overlay("nature", OcrRegion(10, 20, 30, 40))

    assert window.preview_label._ocr_overlay_field == "nature"
    assert window.preview_label._ocr_overlay_region == OcrRegion(10, 20, 30, 40)


def test_preview_label_paints_drag_and_ocr_overlay_with_one_painter(app, monkeypatch):
    window = MainWindow()
    label = window.preview_label
    label.resize(200, 120)
    label.set_image_geometry(200, 120, label.rect())
    label.set_selection_enabled(True)
    label._drag_start = QPoint(10, 10)
    label._drag_current = QPoint(80, 50)
    label.set_ocr_overlay("nature", OcrRegion(20, 20, 40, 30))
    active = {"count": 0}

    class FakePainter:
        def __init__(self, _device):
            if active["count"]:
                raise RuntimeError("nested painter")
            active["count"] += 1

        def setPen(self, _pen):
            pass

        def drawRect(self, _rect):
            pass

        def end(self):
            active["count"] = 0

        def __del__(self):
            active["count"] = 0

    monkeypatch.setattr(main_window_module, "QPainter", FakePainter)

    label.paintEvent(QPaintEvent(label.rect()))


def test_ocr_region_selection_confirm_emits_field_and_roi(app, monkeypatch):
    window = MainWindow()
    emitted = []
    window.ocrRegionSelected.connect(lambda field, roi: emitted.append((field, roi)))
    frame = np.zeros((12, 16, 3), dtype=np.uint8)
    window._latest_preview_frame = frame
    window._latest_annotated_preview_frame = frame
    window._video_source_connected = True
    window._preview_timer.start()
    window.start_ocr_region_selection("characteristic")
    monkeypatch.setattr(window, "_confirm_preview_selection", lambda _roi: True)

    window._handle_preview_selection((10, 20, 30, 40))

    assert emitted == [("characteristic", (10, 20, 30, 40))]
    assert window._selection_mode is None
    assert window._ocr_selection_field is None
    assert window._selection_preview_frame is None
    assert window._preview_timer.isActive()
    assert window.preview_label._ocr_overlay_region == OcrRegion(10, 20, 30, 40)


def test_ocr_region_selection_cancel_does_not_emit(app, monkeypatch):
    window = MainWindow()
    emitted = []
    window.ocrRegionSelected.connect(lambda field, roi: emitted.append((field, roi)))
    window._selection_mode = "ocr_region"
    window._ocr_selection_field = "nature"
    window.preview_label.set_selection_enabled(True)
    monkeypatch.setattr(window, "_confirm_preview_selection", lambda _roi: False)

    window._handle_preview_selection((10, 20, 30, 40))

    assert emitted == []
    assert window._selection_mode is None
    assert window._ocr_selection_field is None
