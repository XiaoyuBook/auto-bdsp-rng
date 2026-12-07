//! Windows 宿主适配模块。正式业务由 `bdsp_core_gateway::CoreGateway` 提供。

pub(crate) mod demo;
pub(crate) mod device_keyboard;
pub mod dpapi;
pub(crate) mod gateway_ports;
pub mod host_commands;
pub mod keyboard_hook;
pub(crate) mod preferences;
pub mod protocol;
pub(crate) mod startup;
pub mod toast;
pub mod updater;
pub mod windows;
