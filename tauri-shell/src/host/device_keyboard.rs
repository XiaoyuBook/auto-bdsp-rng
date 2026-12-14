//! 观察 Tao 为前台宿主接收的 Windows Raw Input，沿用手柄会话的映射和仲裁。

use super::host_commands::HostState;

mod physical_keys;
use physical_keys::PhysicalKeys;
use std::collections::HashMap;
use tauri::{AppHandle, EventLoopMessage, Manager};
use tauri_runtime_wry::{
    Context, EventLoopIterationContext, Message, Plugin, PluginBuilder, WebContextStore,
    tao::{
        event::{DeviceEvent, DeviceId, ElementState, Event, RawKeyEvent},
        event_loop::{ControlFlow, EventLoopProxy, EventLoopWindowTarget},
        platform::windows::DeviceIdExtWindows,
    },
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, GetKeyboardLayout, HKL, MAPVK_VSC_TO_VK_EX, MapVirtualKeyExW, VK_NUMLOCK, VK_SHIFT,
};

pub(crate) struct DeviceKeyboard {
    app: AppHandle,
    identified: HashMap<DeviceId, bool>,
    keys: PhysicalKeys<DeviceId>,
}

impl DeviceKeyboard {
    pub(crate) fn new(app: AppHandle) -> Self {
        Self {
            app,
            identified: HashMap::new(),
            keys: PhysicalKeys::default(),
        }
    }
}

impl PluginBuilder<EventLoopMessage> for DeviceKeyboard {
    type Plugin = Self;

    fn build(self, _: Context<EventLoopMessage>) -> Self {
        self
    }
}

impl Plugin<EventLoopMessage> for DeviceKeyboard {
    fn on_event(
        &mut self,
        event: &Event<Message<EventLoopMessage>>,
        _: &EventLoopWindowTarget<Message<EventLoopMessage>>,
        _: &EventLoopProxy<Message<EventLoopMessage>>,
        _: &mut ControlFlow,
        _: EventLoopIterationContext<'_, EventLoopMessage>,
        _: &WebContextStore,
    ) -> bool {
        if let Event::DeviceEvent {
            device_id, event, ..
        } = event
        {
            match event {
                DeviceEvent::Added | DeviceEvent::Removed => {
                    self.identified.remove(device_id);
                    // PAD-01/SPEC-LOCK：设备移除不保证逐键送松开。替该设备释放它最后持有的键。
                    for vk in self.keys.forget(*device_id) {
                        self.app.state::<HostState>().device_key(vk, false);
                    }
                }
                DeviceEvent::Key(key) => {
                    // Tao 对无句柄的输入返回 None。仅缓存查询结果，设备更换后重新判断。
                    let identified = self
                        .identified
                        .entry(*device_id)
                        .or_insert_with(|| device_id.persistent_identifier().is_some());
                    if *identified && let Some(scan) = key.physical_key.to_scancode() {
                        let down = key.state == ElementState::Pressed;
                        let edge = self.keys.edge(*device_id, scan, down, || {
                            device_edge(key, unsafe { GetKeyboardLayout(0) }, || unsafe {
                                GetKeyState(VK_NUMLOCK.0.into()) & 1 != 0
                                    && GetKeyState(VK_SHIFT.0.into()) >= 0
                            })
                            .map(|(vk, _)| vk)
                        });
                        if let Some(vk) = edge {
                            self.app.state::<HostState>().device_key(vk, down);
                        }
                    }
                }
                _ => {}
            }
        }
        false // Wry 仍须处理同一事件。
    }
}

fn device_edge(
    key: &RawKeyEvent,
    layout: HKL,
    numeric_pad: impl FnOnce() -> bool,
) -> Option<(u8, bool)> {
    let scan = key.physical_key.to_scancode()?;
    // MAPVK_VSC_TO_VK_EX 对数字区始终给导航 VK，即使 NumLock 已开。
    // 0x47..=0x53 中的减号、加号有独立 VK，应始终按布局转换。
    let vk = if matches!(scan, 0x47..=0x49 | 0x4B..=0x4D | 0x4F..=0x53) && numeric_pad() {
        const KEYPAD: [u8; 13] = [
            0x67, 0x68, 0x69, 0, 0x64, 0x65, 0x66, 0, 0x61, 0x62, 0x63, 0x60, 0x6E,
        ];
        KEYPAD[(scan - 0x47) as usize]
    } else {
        u8::try_from(unsafe { MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK_EX, Some(layout)) }).ok()?
    };
    (vk != 0).then_some((vk, key.state == ElementState::Pressed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_runtime_wry::tao::keyboard::{KeyCode, NativeKeyCode};
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, MAPVK_VK_TO_VSC_EX};

    #[test]
    fn wry_setup_registers_observer_and_continues_event_loop() {
        let mut context = tauri::generate_context!();
        context.config_mut().app.windows.clear();
        let app = tauri::Builder::default()
            .any_thread()
            .manage(HostState::default())
            .setup(|app| {
                app.wry_plugin(DeviceKeyboard::new(app.handle().clone()));
                Ok(())
            })
            .build(context)
            .unwrap();
        // 只运行无窗口的 Ready→Exit 生命周期，确认注册后 Wry 仍处理退出消息。
        let code = app.run_return(|app, event| {
            if matches!(event, tauri::RunEvent::Ready) {
                app.exit(7);
            }
        });
        assert_eq!(code, 7);
    }

    #[test]
    fn device_edges_follow_each_loaded_layout_in_both_directions() {
        // 读取已加载布局，不安装或切换布局，也不向桌面发送输入。
        let mut layouts = vec![HKL::default(); unsafe { GetKeyboardLayoutList(None) } as usize];
        let count = unsafe { GetKeyboardLayoutList(Some(&mut layouts)) };
        assert!(count > 0);
        for &layout in &layouts[..count as usize] {
            for state in [ElementState::Pressed, ElementState::Released] {
                let edge = |physical_key| {
                    device_edge(
                        &RawKeyEvent {
                            physical_key,
                            state,
                        },
                        layout,
                        || false,
                    )
                };
                let down = state == ElementState::Pressed;
                // 保留默认 L 和方向键反例；从布局反推物理位置也覆盖 AZERTY、QWERTZ 和 OEM 键。
                for vk in [b'L', 0x25, 0x26, 0x27, 0x28, 0x6B, 0x6D]
                    .into_iter()
                    .chain(b'A'..=b'Z')
                    .chain(b'0'..=b'9')
                    .chain([0xBB, 0xBD])
                {
                    let scan =
                        unsafe { MapVirtualKeyExW(vk.into(), MAPVK_VK_TO_VSC_EX, Some(layout)) };
                    if scan != 0 {
                        assert_eq!(
                            edge(KeyCode::from_scancode(scan)),
                            Some((vk, down)),
                            "VK {vk:#x}, scan {scan:#x}"
                        );
                    }
                }
                for (key, numeric, navigation) in [
                    (KeyCode::Numpad8, 0x68, 0x26),
                    (KeyCode::Numpad2, 0x62, 0x28),
                    (KeyCode::Numpad4, 0x64, 0x25),
                    (KeyCode::Numpad6, 0x66, 0x27),
                    (KeyCode::Numpad0, 0x60, 0x2D),
                    (KeyCode::NumpadDecimal, 0x6E, 0x2E),
                ] {
                    for digits in [true, false] {
                        let key = RawKeyEvent {
                            physical_key: key,
                            state,
                        };
                        assert_eq!(
                            device_edge(&key, layout, || digits),
                            Some((if digits { numeric } else { navigation }, down))
                        );
                    }
                }
                for physical_key in [
                    KeyCode::Unidentified(NativeKeyCode::Unidentified),
                    KeyCode::F35,
                    KeyCode::Unidentified(NativeKeyCode::Windows(0xFFFF)),
                ] {
                    assert_eq!(edge(physical_key), None);
                }
            }
        }
    }
}
