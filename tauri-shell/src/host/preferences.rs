//! 宿主的界面、独立预览及更新检查偏好。

use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use serde::Serialize;
use serde_json::Value;

use super::windows::{MainGeometry, PreviewPreferences};

const GEOMETRY_FILE: &str = "main-window.json";
const KEYMAP_FILE: &str = "controller-keymap.json";
const UI_FILE: &str = "host-preferences.json";
const UPDATE_FILE: &str = "updates/settings.json";

/// `prefs.get` 与 `prefs.save` 返回的完整界面偏好。
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preferences {
    pub preview_always_on_top: bool,
    pub preview_show_regions: bool,
    /// WebView 缩放倍率，`None` 使用 1 倍。
    pub zoom_factor: Option<f64>,
    pub monitor_collapsed: bool,
    /// 监控面板宽度（CSS 像素），`None` 交由前端计算默认宽度。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_width: Option<u32>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            preview_always_on_top: true,
            preview_show_regions: true,
            zoom_factor: None,
            monitor_collapsed: false,
            monitor_width: None,
        }
    }
}

impl Preferences {
    fn apply_field(&mut self, key: &str, value: &Value) -> Option<()> {
        match key {
            "previewAlwaysOnTop" => self.preview_always_on_top = value.as_bool()?,
            "previewShowRegions" => self.preview_show_regions = value.as_bool()?,
            "monitorCollapsed" => self.monitor_collapsed = value.as_bool()?,
            "zoomFactor" => {
                self.zoom_factor = if value.is_null() {
                    None
                } else {
                    Some(value.as_f64().filter(|v| (0.5..=1.25).contains(v))?)
                };
            }
            "monitorWidth" => {
                self.monitor_width = if value.is_null() {
                    None
                } else {
                    // JavaScript 将 200 与 200.0 都视为整数。
                    let width = value
                        .as_f64()
                        .filter(|v| (200.0..=1000.0).contains(v) && v.fract() == 0.0)?;
                    Some(width as u32)
                };
            }
            _ => return None,
        }
        Some(())
    }

    fn preview(self) -> PreviewPreferences {
        PreviewPreferences {
            always_on_top: self.preview_always_on_top,
            show_overlay: self.preview_show_regions,
        }
    }
}

/// 更新设置与当前更新任务独立。保存设置本身不会触发检查。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettings {
    pub auto_check: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        Self { auto_check: true }
    }
}

/// 串行提交同类偏好。`Default` 仅在内存保存，适用于无数据目录的宿主或测试。
#[derive(Default)]
pub struct PreferencesStore {
    data_dir: Option<PathBuf>,
    preferences: Mutex<Preferences>,
    preferences_writer: Mutex<()>,
    updates: Mutex<UpdateSettings>,
}

impl PreferencesStore {
    /// 从应用数据目录加载设置。缺失文件或无效字段使用默认值，文件读取失败会返回错误。
    pub fn load(data_dir: impl AsRef<Path>) -> Result<Self, String> {
        let data_dir = data_dir.as_ref();
        let mut preferences = Preferences::default();
        if let Some(Value::Object(fields)) = read_json(&data_dir.join(UI_FILE))? {
            for (key, value) in &fields {
                let _ = preferences.apply_field(key, value);
            }
        }
        let auto_check = read_json(&data_dir.join(UPDATE_FILE))?
            .and_then(|saved| saved.get("autoCheck").and_then(Value::as_bool))
            .unwrap_or(true);
        Ok(Self {
            data_dir: Some(data_dir.to_owned()),
            preferences: Mutex::new(preferences),
            preferences_writer: Mutex::default(),
            updates: Mutex::new(UpdateSettings { auto_check }),
        })
    }

    pub(crate) fn main_geometry(&self) -> Result<Option<MainGeometry>, String> {
        let Some(data_dir) = &self.data_dir else {
            return Ok(None);
        };
        Ok(read_json(&data_dir.join(GEOMETRY_FILE))?.and_then(|saved| {
            serde_json::from_value::<MainGeometry>(saved)
                .ok()
                .filter(MainGeometry::valid)
        }))
    }

    pub(crate) fn save_main_geometry(&self, geometry: &MainGeometry) -> Result<(), String> {
        self.persist(GEOMETRY_FILE, geometry)
    }

    /// 读取宿主的 `controller-keymap.json` 键位映射。未知或损坏的映射由宿主回退到默认键位。
    pub(crate) fn load_keymap(&self) -> Result<Option<BTreeMap<String, String>>, String> {
        let Some(data_dir) = &self.data_dir else {
            return Ok(None);
        };
        Ok(read_json(&data_dir.join(KEYMAP_FILE))?
            .and_then(|value| serde_json::from_value(value.get("mapping")?.clone()).ok()))
    }

    /// 原子保存完整映射，写盘失败时原文件与运行中的键位继续有效。
    pub(crate) fn save_keymap(&self, mapping: &BTreeMap<String, String>) -> Result<(), String> {
        self.persist(KEYMAP_FILE, &serde_json::json!({"mapping": mapping}))
    }

    /// 读取最后一次成功提交的完整界面偏好。
    pub fn get(&self) -> Preferences {
        *self.preferences.lock().unwrap()
    }

    /// 校验并预览补丁应用后的完整界面偏好，不写入磁盘也不修改已提交状态。
    /// 返回 `(当前偏好, 变更后偏好)`；字段未知或值越界时返回错误。
    pub fn preview_save(&self, patch: &Value) -> Result<(Preferences, Preferences), String> {
        let patch = patch.as_object().ok_or("无效的桌面偏好请求。")?;
        let current = self.get();
        let mut next = current;
        for (key, value) in patch {
            next.apply_field(key, value)
                .ok_or_else(|| format!("无效的桌面偏好：{key}"))?;
        }
        Ok((current, next))
    }

    /// 部分更新并返回完整界面偏好。字段未知、值无效或写盘失败时保留全部旧值。
    /// `zoomFactor` 和 `monitorWidth` 的 `null` 分别恢复默认倍率和默认宽度。
    pub fn save(&self, patch: &Value) -> Result<Preferences, String> {
        let patch = patch.as_object().ok_or("无效的桌面偏好请求。")?;
        self.change_preferences(|next| {
            for (key, value) in patch {
                next.apply_field(key, value)
                    .ok_or_else(|| format!("无效的桌面偏好：{key}"))?;
            }
            Ok(())
        })
    }

    /// 从界面偏好投影预览窗口所需的两个布尔值。
    pub fn preview_preferences(&self) -> PreviewPreferences {
        self.get().preview()
    }

    /// 部分更新预览偏好并返回投影。无效请求或写盘失败时保留全部旧值。
    pub fn save_preview_preferences(&self, patch: &Value) -> Result<PreviewPreferences, String> {
        let patch = patch.as_object().ok_or("Invalid preview preferences.")?;
        self.change_preferences(|next| {
            for (key, value) in patch {
                let field = match key.as_str() {
                    "alwaysOnTop" => "previewAlwaysOnTop",
                    "showOverlay" => "previewShowRegions",
                    _ => return Err(format!("Invalid preview preference: {key}")),
                };
                next.apply_field(field, value)
                    .ok_or_else(|| format!("Invalid preview preference: {key}"))?;
            }
            Ok(())
        })
        .map(Preferences::preview)
    }

    /// 读取最后一次成功提交的自动检查设置。
    pub fn update_settings(&self) -> UpdateSettings {
        *self.updates.lock().unwrap()
    }

    /// 保存 `autoCheck` 布尔值并返回设置。缺字段、类型不符或写盘失败时保留旧值。
    pub fn save_update_settings(&self, patch: &Value) -> Result<UpdateSettings, String> {
        let auto_check = patch
            .get("autoCheck")
            .and_then(Value::as_bool)
            .ok_or("自动更新检查设置无效。")?;
        let next = UpdateSettings { auto_check };
        let mut current = self.updates.lock().unwrap();
        if next != *current {
            self.persist(UPDATE_FILE, &next)?;
            *current = next;
        }
        Ok(next)
    }

    fn change_preferences(
        &self,
        apply: impl FnOnce(&mut Preferences) -> Result<(), String>,
    ) -> Result<Preferences, String> {
        // 写入串行，但读取已提交偏好时不等待磁盘同步。
        let _writer = self.preferences_writer.lock().unwrap();
        let current = self.get();
        let mut next = current;
        apply(&mut next)?;
        if next != current {
            self.persist(UI_FILE, &next)?;
            *self.preferences.lock().unwrap() = next;
        }
        Ok(next)
    }

    fn persist(&self, file: &str, data: &impl Serialize) -> Result<(), String> {
        if let Some(data_dir) = &self.data_dir {
            let path = data_dir.join(file);
            let mut bytes = serde_json::to_vec_pretty(data).map_err(|error| error.to_string())?;
            bytes.push(b'\n');
            replace_file(&path, &bytes)
                .map_err(|error| format!("保存偏好 {} 失败：{error}", path.display()))?;
        }
        Ok(())
    }
}

fn read_json(path: &Path) -> Result<Option<Value>, String> {
    match fs::read(path) {
        Ok(bytes) => {
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes);
            // 损坏的 JSON 按空值处理，由调用方使用默认设置。
            Ok(Some(serde_json::from_slice(bytes).unwrap_or(Value::Null)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("读取偏好 {} 失败：{error}", path.display())),
    }
}

fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    // 临时文件与目标同目录，确保替换在同一卷内。独占创建避免碰到其他写入者的临时文件。
    let (temp, mut file) = loop {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(".host-prefs-{}-{id}.tmp", std::process::id()));
        match File::create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn defaults_and_preview_are_projected_from_ui() {
        let store = PreferencesStore::default();
        assert_eq!(
            json!(store.get()),
            json!({"previewAlwaysOnTop": true, "previewShowRegions": true,
                "zoomFactor": null, "monitorCollapsed": false})
        );
        assert_eq!(json!(store.update_settings()), json!({"autoCheck": true}));
        assert_eq!(
            json!(
                store
                    .save_preview_preferences(&json!({"showOverlay": false}))
                    .unwrap()
            ),
            json!({"alwaysOnTop": true, "showOverlay": false})
        );
        assert!(!store.get().preview_show_regions);
        store.save(&json!({"previewAlwaysOnTop": false})).unwrap();
        assert!(!store.preview_preferences().always_on_top);
    }

    #[test]
    fn patches_validate_all_fields_before_changing_any() {
        let store = PreferencesStore::default();
        for patch in [
            json!([true]),
            json!({"monitorCollapsed": true, "zoomFactor": 1.26}),
            json!({"zoomFactor": 0.49}),
            json!({"monitorWidth": 199}),
            json!({"monitorWidth": 1001}),
            json!({"monitorWidth": 200.5}),
            json!({"monitorCollapsed": null}),
            json!({"video": "camera"}),
        ] {
            assert!(store.save(&patch).is_err(), "{patch}");
        }
        assert!(
            store
                .save_preview_preferences(&json!({"alwaysOnTop": false, "showOverlay": null}))
                .is_err()
        );
        assert!(
            store
                .save_preview_preferences(&json!({"previewAlwaysOnTop": false}))
                .is_err()
        );
        for patch in [json!({}), json!({"autoCheck": "false"}), Value::Null] {
            assert!(store.save_update_settings(&patch).is_err());
        }
        assert_eq!(store.get(), Preferences::default());
        assert!(store.update_settings().auto_check);
        let preferences = store
            .save(&json!({"zoomFactor": 0.5, "monitorWidth": 200.0}))
            .unwrap();
        assert_eq!(preferences.zoom_factor, Some(0.5));
        assert_eq!(preferences.monitor_width, Some(200));
        let preferences = store
            .save(&json!({"zoomFactor": 1.25, "monitorWidth": 1000}))
            .unwrap();
        assert_eq!(preferences.zoom_factor, Some(1.25));
        assert_eq!(preferences.monitor_width, Some(1000));
    }

    #[test]
    fn persists_patches_and_resets_across_loads() {
        let root = tempfile::tempdir().unwrap();
        let data_dir = root.path().join("用户设置");
        let store = PreferencesStore::load(&data_dir).unwrap();
        store
            .save(&json!({"zoomFactor": 0.8, "monitorWidth": 500, "monitorCollapsed": true}))
            .unwrap();
        store
            .save_preview_preferences(&json!({"alwaysOnTop": false}))
            .unwrap();
        store
            .save_update_settings(&json!({"autoCheck": false}))
            .unwrap();

        let reopened = PreferencesStore::load(&data_dir).unwrap();
        assert_eq!(reopened.get(), store.get());
        assert!(!reopened.preview_preferences().always_on_top);
        assert!(!reopened.update_settings().auto_check);
        reopened
            .save(&json!({"zoomFactor": null, "monitorWidth": null}))
            .unwrap();
        let after_reset = PreferencesStore::load(&data_dir).unwrap();
        assert_eq!(
            json!(after_reset.get()),
            json!({"previewAlwaysOnTop": false, "previewShowRegions": true,
                "zoomFactor": null, "monitorCollapsed": true})
        );
        assert!(!after_reset.update_settings().auto_check);
    }

    #[test]
    fn ignores_legacy_ui_fields_and_defaults_corrupt_settings() {
        let root = tempfile::tempdir().unwrap();
        let legacy = root.path().join("automation/desktop-preferences.json");
        let saved = br#"{"previewAlwaysOnTop":false,"zoomFactor":0.8,"video":{"id":"camera"}}"#;
        replace_file(&legacy, saved).unwrap();
        let store = PreferencesStore::load(root.path()).unwrap();
        assert_eq!(store.get(), Preferences::default());
        assert_eq!(store.update_settings(), UpdateSettings::default());
        assert!(!root.path().join(UI_FILE).exists());

        let saved_ui = store.save(&json!({"monitorCollapsed": true})).unwrap();
        let saved_updates = store
            .save_update_settings(&json!({"autoCheck": false}))
            .unwrap();
        let reopened = PreferencesStore::load(root.path()).unwrap();
        assert_eq!(reopened.get(), saved_ui);
        assert_eq!(reopened.update_settings(), saved_updates);

        replace_file(&root.path().join(UPDATE_FILE), b"broken json").unwrap();
        let reopened = PreferencesStore::load(root.path()).unwrap();
        assert_eq!(reopened.get(), saved_ui);
        assert_eq!(reopened.update_settings(), UpdateSettings::default());

        replace_file(&root.path().join(UI_FILE), b"broken json").unwrap();
        assert_eq!(
            PreferencesStore::load(root.path()).unwrap().get(),
            Preferences::default()
        );
        assert_eq!(fs::read(legacy).unwrap(), saved);
    }

    #[test]
    fn preview_save_validates_without_mutating_memory_or_disk() {
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::load(root.path()).unwrap();
        let (previous, planned) = store
            .preview_save(&json!({"zoomFactor": 1.15, "monitorCollapsed": true}))
            .unwrap();
        assert_eq!(previous, Preferences::default());
        assert_eq!(planned.zoom_factor, Some(1.15));
        assert!(planned.monitor_collapsed);
        assert_eq!(store.get(), Preferences::default());
        assert!(!root.path().join(UI_FILE).exists());
        assert!(
            store
                .preview_save(&json!({"monitorCollapsed": true, "zoomFactor": 2.0}))
                .is_err()
        );
        assert_eq!(store.get(), Preferences::default());
    }

    #[test]
    fn failed_replacements_leave_memory_unchanged_and_remove_temp_file() {
        let root = tempfile::tempdir().unwrap();
        let store = PreferencesStore::load(root.path()).unwrap();
        fs::create_dir(root.path().join(UI_FILE)).unwrap();
        fs::create_dir_all(root.path().join(UPDATE_FILE)).unwrap();
        assert!(store.save(&json!({"monitorCollapsed": true})).is_err());
        assert!(
            store
                .save_update_settings(&json!({"autoCheck": false}))
                .is_err()
        );
        assert_eq!(store.get(), Preferences::default());
        assert!(store.update_settings().auto_check);
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 2);
        assert_eq!(
            fs::read_dir(root.path().join("updates")).unwrap().count(),
            1
        );
    }
}
