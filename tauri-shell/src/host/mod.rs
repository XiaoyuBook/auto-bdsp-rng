//! Windows 宿主适配模块。业务核心通过 `host_commands::CoreHost` 接入。

pub(crate) mod demo;
pub mod dpapi;
pub mod host_commands;
pub mod keyboard_hook;
pub mod protocol;
pub mod toast;
pub mod updater;
pub mod windows;
