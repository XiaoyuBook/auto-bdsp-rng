//! A-win：真实 Windows 原生挂钩、DPAPI、预览与更新排空。
#![cfg(windows)]

#[path = "host_windows/dpapi.rs"]
mod dpapi;
#[path = "host_windows/keyboard.rs"]
mod keyboard;
#[path = "host_windows/pad_window.rs"]
mod pad_window;
#[path = "host_windows/preview.rs"]
mod preview;
#[path = "host_windows/updater.rs"]
mod updater;
