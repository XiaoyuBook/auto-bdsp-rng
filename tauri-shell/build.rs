fn main() {
    let attributes =
        tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(&[
            "host_request",
            "host_input",
            "host_pad_capture_state",
            "host_snapshot",
        ]));
    tauri_build::try_build(attributes).expect("无法生成 Tauri 宿主清单");
}
