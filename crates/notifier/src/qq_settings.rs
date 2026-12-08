use serde::{Deserialize, Serialize};

use crate::QqTarget;

/// 宿主保存的 QQ 通知配置。明文 AppSecret 由宿主单独管理。
// SPEC-16: 旧版下划线字段继续读入，保存时统一写成新版驼峰字段。
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct QqStoredSettings {
    /// QQ 开放平台 AppID。
    #[serde(alias = "app_id")]
    pub app_id: String,
    /// 是否在系统凭据保护后跨进程保留 AppSecret。
    #[serde(alias = "remember_secret")]
    pub remember_secret: bool,
    /// 是否发送至私聊。
    #[serde(alias = "user_enabled")]
    pub user_enabled: bool,
    /// 是否发送至群聊。
    #[serde(alias = "group_enabled")]
    pub group_enabled: bool,
    /// 是否启用自动 QQ 通知。
    pub enabled: bool,
    /// 是否发送正常完成通知。
    #[serde(alias = "on_completed")]
    pub on_completed: bool,
    /// 是否发送异常和保护停机通知。
    #[serde(alias = "on_failed")]
    pub on_failed: bool,
    /// 是否发送手动停机通知。
    #[serde(alias = "on_stopped")]
    pub on_stopped: bool,
    /// 是否为自动通知附带图片。
    #[serde(alias = "attach_image")]
    pub attach_image: bool,
    /// 已绑定的私聊 OpenID。
    #[serde(alias = "user_openid")]
    pub user_openid: String,
    /// 界面绑定的群聊 OpenID。
    #[serde(alias = "group_openid")]
    pub group_openid: String,
    /// 附加群聊 OpenID，按配置顺序投递。
    #[serde(alias = "group_openids", skip_serializing_if = "Vec::is_empty")]
    pub group_openids: Vec<String>,
    /// 由宿主编码和解密的凭据密文。
    #[serde(alias = "protected_secret", skip_serializing_if = "Option::is_none")]
    pub protected_secret: Option<String>,
}

impl Default for QqStoredSettings {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            remember_secret: false,
            user_enabled: true,
            group_enabled: false,
            enabled: false,
            on_completed: true,
            on_failed: true,
            on_stopped: false,
            attach_image: true,
            user_openid: String::new(),
            group_openid: String::new(),
            group_openids: Vec::new(),
            protected_secret: None,
        }
    }
}

impl QqStoredSettings {
    /// 写入已通过验证码验证的接收方并启用对应渠道，返回前由宿主保存整份配置。
    pub fn record_binding(&mut self, target: QqTarget, openid: String) {
        // SPEC-16: 重绑替换同类界面接收方，保留其他渠道与显式配置的附加群。
        match target {
            QqTarget::User => {
                self.user_openid = openid;
                self.user_enabled = true;
            }
            QqTarget::Group => {
                self.group_openid = openid;
                self.group_enabled = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn reads_legacy_and_current_names_independently() {
        // 原版最小反例：默认反序列化静默丢弃已经绑定的私聊 OpenID。
        let minimal: QqStoredSettings =
            serde_json::from_value(json!({"user_openid":"id"})).unwrap();
        assert_eq!(minimal.user_openid, "id");

        let fields = [
            ("app_id", "appId", json!("app")),
            ("remember_secret", "rememberSecret", json!(true)),
            ("user_enabled", "userEnabled", json!(false)),
            ("group_enabled", "groupEnabled", json!(true)),
            ("on_completed", "onCompleted", json!(false)),
            ("on_failed", "onFailed", json!(false)),
            ("on_stopped", "onStopped", json!(true)),
            ("attach_image", "attachImage", json!(false)),
            ("user_openid", "userOpenid", json!("user")),
            ("group_openid", "groupOpenid", json!("group")),
            ("group_openids", "groupOpenids", json!(["other"])),
            ("protected_secret", "protectedSecret", json!("opaque")),
        ];
        // 每个字段可独立使用旧名或新名，保存后只写稳定的新名。
        for mask in 0..(1 << fields.len()) {
            let mut raw = serde_json::Map::new();
            for (index, (legacy, current, value)) in fields.iter().enumerate() {
                let key = if mask & (1 << index) == 0 {
                    legacy
                } else {
                    current
                };
                raw.insert((*key).to_owned(), value.clone());
            }
            let parsed: QqStoredSettings = serde_json::from_value(Value::Object(raw)).unwrap();
            let written = serde_json::to_value(parsed).unwrap();
            for (legacy, current, value) in &fields {
                assert_eq!(&written[*current], value);
                assert!(written.get(*legacy).is_none());
            }
        }
    }

    #[test]
    fn rebinding_updates_only_the_selected_recipient() {
        for target in [QqTarget::User, QqTarget::Group] {
            let mut settings = QqStoredSettings {
                user_openid: "old-user".into(),
                group_openid: "old-group".into(),
                group_openids: vec!["other-group".into()],
                user_enabled: false,
                ..Default::default()
            };
            for id in ["first", "second", "second"] {
                settings.record_binding(target, id.into());
                match target {
                    QqTarget::User => {
                        assert_eq!(settings.user_openid, id);
                        assert!(settings.user_enabled);
                        assert_eq!(settings.group_openid, "old-group");
                        assert!(!settings.group_enabled);
                    }
                    QqTarget::Group => {
                        assert_eq!(settings.group_openid, id);
                        assert!(settings.group_enabled);
                        assert_eq!(settings.user_openid, "old-user");
                        assert!(!settings.user_enabled);
                    }
                }
                assert_eq!(settings.group_openids, ["other-group"]);
            }
        }
    }
}
