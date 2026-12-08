use std::{
    fmt,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha1::Sha1;
use ureq::{
    Agent, Body,
    http::{Response, header::HeaderValue},
};
use url::{Host, Url};
use zeroize::Zeroizing;

use crate::{
    NotificationError, QqBinding, SecretCipher,
    qq_binding::BindingState,
    qq_socket::{QqSocket, binding_timeout},
};

const AUTH_BASE: &str = "https://bots.qq.com";
const API_BASE: &str = "https://api.sgroup.qq.com";
const RESPONSE_LIMIT: u64 = 64 * 1024;
const MAX_IMAGE_PARTS: usize = 128;
const QQ_MD5_PREFIX_BYTES: usize = 10_002_432;

/// 附图的最大编码大小，单位为字节（20 MiB）。超限时改发纯文本并记录原因。
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

/// 由调用方编码好的图像格式，用于校验帧签名和设置 QQ 上传文件名。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageFormat {
    /// PNG 文件字节。
    Png,
    /// JPEG 文件字节。
    Jpeg,
}

/// 已编码的内存帧，共享底层字节。通知服务从不访问视频设备或屏幕。
#[derive(Clone)]
pub struct NotificationImage {
    format: ImageFormat,
    bytes: Arc<[u8]>,
}

impl NotificationImage {
    /// 包装调用方已有的字节。发送时校验签名和体积，失败会记录为图片阶段错误。
    pub fn new(format: ImageFormat, bytes: impl Into<Arc<[u8]>>) -> Self {
        Self {
            format,
            bytes: bytes.into(),
        }
    }

    fn file_name(&self) -> Result<&'static str, NotificationError> {
        if self.bytes.len() > MAX_IMAGE_BYTES {
            return Err(error(
                "qq_image_too_large",
                "图片超过 20 MiB，已跳过图片上传。",
            ));
        }
        match self.format {
            ImageFormat::Png if self.bytes.starts_with(b"\x89PNG\r\n\x1a\n") => {
                Ok("notification.png")
            }
            ImageFormat::Jpeg if self.bytes.starts_with(b"\xff\xd8\xff") => Ok("notification.jpg"),
            _ => Err(error(
                "qq_image_format",
                "帧字节与声明的 PNG 或 JPEG 格式不符。",
            )),
        }
    }
}

/// 由宿主凭据保护接口产生的 AppSecret 密文。调试输出省略内容。
#[derive(Clone)]
pub struct ProtectedAppSecret(Vec<u8>);

impl fmt::Debug for ProtectedAppSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProtectedAppSecret(..)")
    }
}

impl ProtectedAppSecret {
    /// 使用宿主的 [`SecretCipher`] 保护非空 AppSecret。失败时仅返回脱敏错误。
    pub fn protect(cipher: &dyn SecretCipher, plaintext: &str) -> Result<Self, NotificationError> {
        if plaintext.trim().is_empty() {
            return Err(error("qq_secret_missing", "请填写 AppSecret。"));
        }
        let ciphertext = cipher
            .protect(plaintext.as_bytes())
            .map_err(|_| error("qq_secret_protect", "无法保护 AppSecret。"))?;
        Ok(Self(ciphertext))
    }

    /// 载入由同一宿主密钥和作用域保存的密文，鉴权时检查能否恢复。
    pub fn from_ciphertext(ciphertext: Vec<u8>) -> Self {
        Self(ciphertext)
    }

    /// 借用密文供宿主保存。作用域及存储编码由宿主决定。
    pub fn ciphertext(&self) -> &[u8] {
        &self.0
    }
}

/// QQ 推送选项。私聊和群聊独立启用，OpenID 由宿主配置或绑定流程提供。
#[derive(Clone)]
pub struct QqSettings {
    /// 鉴权根地址。客户端追加 `/app/getAppAccessToken`，默认连接 QQ 官方鉴权服务。
    pub auth_base_url: String,
    /// API 根地址。客户端追加 `/v2/users` 或 `/v2/groups`，默认连接 QQ 官方生产服务。
    pub api_base_url: String,
    /// 机器人 AppID。
    pub app_id: String,
    /// 通过宿主保护后的 AppSecret。缺失时返回鉴权配置错误。
    pub app_secret: Option<ProtectedAppSecret>,
    /// 是否向私聊发送，默认启用。
    pub user_enabled: bool,
    /// 私聊用户 OpenID。
    pub user_openid: String,
    /// 是否向群聊发送，默认关闭。
    pub group_enabled: bool,
    /// 群 OpenID。
    pub group_openid: String,
    /// 附加群 OpenID。仅在群聊启用时投递，和主要群去重后按配置顺序发送。
    pub group_openids: Vec<String>,
    /// 自动通知是否发送调用方附带的内存帧，默认启用。手动图文测试独立于此设置。
    pub attach_image: bool,
    /// 单次 HTTP 请求（含响应读取）的总时限，默认 10 秒，必须大于零。
    pub request_timeout: Duration,
}

impl Default for QqSettings {
    fn default() -> Self {
        Self {
            auth_base_url: AUTH_BASE.into(),
            api_base_url: API_BASE.into(),
            app_id: String::new(),
            app_secret: None,
            user_enabled: true,
            user_openid: String::new(),
            group_enabled: false,
            group_openid: String::new(),
            group_openids: Vec::new(),
            attach_image: true,
            request_timeout: Duration::from_secs(10),
        }
    }
}

/// 投递报告中的接收方种类。报告不保存具体 OpenID。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum QqTarget {
    /// 私聊 OpenID。
    User,
    /// 群聊 OpenID。
    Group,
}

/// 一次渠道操作的结果。`Sent` 指接口接受提交，用户是否收到需要在客户端核对。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub enum DeliveryState {
    /// 渠道未启用、未提供对应内容或依赖步骤失败。
    NotAttempted,
    /// 渠道接受提交。
    Sent,
    /// 请求失败或内容无法提交，附脱敏原因。
    Failed(NotificationError),
}

/// 单个启用的 QQ 接收方的报告。文字和图片分别记录，以保留部分提交的事实。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "specta", derive(specta::Type))]
#[serde(rename_all = "camelCase")]
pub struct QqTargetReport {
    /// 私聊或群聊种类。
    pub target: QqTarget,
    /// 文字发送结果，可因配置校验失败而无法提交。
    pub text: DeliveryState,
    /// 图片发送结果。若图片部分失败，`text` 仍可为 `Sent`。
    pub image: DeliveryState,
}

struct AccessToken {
    value: Zeroizing<String>,
    refresh_at: Instant,
}

/// QQ 官方机器人的推送和验证码绑定客户端。可共享连接与令牌缓存。
/// HTTP 鉴权和推送会阻塞调用线程；验证码绑定使用独立监听线程。
pub struct QqClient {
    settings: QqSettings,
    cipher: Arc<dyn SecretCipher>,
    agent: Agent,
    token: Mutex<Option<Arc<AccessToken>>>,
    auth_url: Url,
    api_base: Url,
}

impl QqClient {
    /// 构造客户端并验证端点和时限。此操作不进行网络请求，也不解密凭据。
    /// 端点接受 HTTPS，另允许本地测试使用 HTTP 回环地址。
    pub fn new(
        settings: QqSettings,
        cipher: Arc<dyn SecretCipher>,
    ) -> Result<Self, NotificationError> {
        if settings.request_timeout.is_zero()
            || Instant::now()
                .checked_add(settings.request_timeout)
                .is_none()
        {
            return Err(error("qq_timeout_config", "请求时限超出有效范围。"));
        }
        let auth_base = base_url(&settings.auth_base_url)?;
        let api_base = base_url(&settings.api_base_url)?;
        let auth_url = extend_url(&auth_base, &["app", "getAppAccessToken"])?;
        // Windows x64 使用 ring 及其预构建汇编，TLS 仍按 WebPKI 信任库验证 QQ 证书。
        #[allow(
            deprecated,
            reason = "ring 提供兼容 QQ 端点的常规 TLS，并避免引入 CMake 或 NASM"
        )]
        let provider = rustls::crypto::ring::default_provider();
        let tls = ureq::tls::TlsConfig::builder()
            .unversioned_rustls_crypto_provider(Arc::new(provider))
            .build();
        let agent = Agent::config_builder()
            .tls_config(tls)
            .timeout_global(Some(settings.request_timeout))
            .http_status_as_error(false)
            .max_redirects(0)
            .build()
            .into();
        Ok(Self {
            settings,
            cipher,
            agent,
            token: Mutex::new(None),
            auth_url,
            api_base,
        })
    }

    /// 强制重新鉴权。成功会替换令牌缓存，失败返回已脱敏的凭据或网络错误。
    /// 此方法只验证凭据，接收方可达性由 [`Self::send_test_message`] 检查。
    pub fn test_connection(&self) -> Result<(), NotificationError> {
        self.access_token(true).map(|_| ())
    }

    /// 启动官方 QQ 网关监听并立即返回可轮询句柄。所选目标必须发回有效验证码。
    /// 线程启动错误立即返回，网络与验证失败通过快照报告。宿主保存成功返回的 OpenID。
    pub fn start_binding(self: &Arc<Self>, kind: QqTarget) -> Result<QqBinding, NotificationError> {
        let client = self.clone();
        QqBinding::spawn(kind, move |state| client.listen_for_binding(state))
    }

    fn listen_for_binding(&self, state: &Mutex<BindingState>) -> Result<(), NotificationError> {
        let token = self.access_token(false)?;
        let auth = authorization(&token)?;
        let endpoint = extend_url(&self.api_base, &["gateway"])?;
        let response = self
            .agent
            .get(endpoint.as_str())
            .header("Authorization", auth)
            .call()
            .map_err(transport_error)?;
        let gateway: GatewayResponse = read_json(check_status(response)?)?;
        let address = Url::parse(&gateway.url)
            .ok()
            .filter(|url| {
                url.has_host()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none()
                    && (url.scheme() == "wss"
                        || (url.scheme() == "ws"
                            && is_loopback(url)
                            && is_loopback(&self.api_base)))
            })
            .ok_or_else(|| error("qq_gateway_url", "QQ 接口未返回有效的 WebSocket 网关地址。"))?;
        if !state.lock().unwrap().active() {
            return Ok(());
        }
        let startup_deadline = Instant::now() + self.settings.request_timeout;
        let mut socket = QqSocket::connect(&address, self.agent.config(), startup_deadline)?;
        let mut heartbeat: Option<(Duration, Instant)> = None;
        let mut awaiting_ack = false;
        let mut ready = false;
        let mut sequence = None;
        loop {
            let now = Instant::now();
            if !state.lock().unwrap().maintain(now) {
                socket.close();
                return Ok(());
            }
            if !ready && now >= startup_deadline {
                return Err(binding_timeout());
            }
            // SPEC-16: 发送带最近事件序号的心跳，失去应答时提示重绑并停止换码。
            if let Some((interval, at)) = &mut heartbeat
                && now >= *at
            {
                if awaiting_ack {
                    return Err(error(
                        "qq_gateway_heartbeat",
                        "QQ 网关心跳未收到响应，请重新绑定。",
                    ));
                }
                socket.send_text(
                    &json!({"op": 1, "d": sequence}),
                    self.settings.request_timeout,
                )?;
                awaiting_ack = true;
                *at = now + *interval;
            }
            let mut budget = self.settings.request_timeout;
            if !ready {
                budget = budget.min(startup_deadline.saturating_duration_since(now));
            }
            if let Some((_, next_heartbeat)) = heartbeat {
                budget = budget.min(next_heartbeat.saturating_duration_since(now));
            }
            let Some(message) = socket.poll(budget)? else {
                continue;
            };
            let event: Value = serde_json::from_slice(&message)
                .map_err(|_| error("qq_gateway_response", "QQ 网关返回了无效的事件。"))?;
            if let Some(next) = event["s"].as_u64() {
                sequence = Some(next);
            }
            let data = &event["d"];
            match event["op"].as_u64() {
                Some(10) if heartbeat.is_none() => {
                    let now = Instant::now();
                    let interval = data["heartbeat_interval"]
                        .as_u64()
                        .filter(|value| *value > 0)
                        .map(Duration::from_millis)
                        .and_then(|interval| now.checked_add(interval).map(|at| (interval, at)))
                        .ok_or_else(|| error("qq_gateway_interval", "QQ 网关心跳间隔无效。"))?;
                    heartbeat = Some(interval);
                    let authentication = Zeroizing::new(format!("QQBot {}", token.value.as_str()));
                    socket.send_text(&json!({"op": 2, "d": {"token": authentication.as_str(), "intents": 1u32 << 25, "shard": [0, 1]}}), self.settings.request_timeout)?;
                }
                Some(11) => awaiting_ack = false,
                Some(1) if heartbeat.is_some() => {
                    socket.send_text(
                        &json!({"op": 1, "d": sequence}),
                        self.settings.request_timeout,
                    )?;
                    awaiting_ack = true;
                }
                Some(7 | 9) => {
                    return Err(error(
                        "qq_gateway_rejected",
                        "QQ 网关要求重新连接或鉴权失败，请重新绑定。",
                    ));
                }
                Some(0) if heartbeat.is_some() => {
                    if event["t"] == "READY" {
                        ready = true;
                        state.lock().unwrap().ready(Instant::now());
                    } else if ready {
                        accept_gateway_event(&mut state.lock().unwrap(), &event, Instant::now());
                    }
                }
                _ => {}
            }
        }
    }

    /// 向各启用目标提交测试文字和调用方提供的测试图片，允许使用空文字进行单独测图。
    /// 每个目标返回独立结果。仅当所请求的内容均为 `Sent` 时，该目标的测试通过。
    /// 全部接收方未勾选时返回配置错误。图片失败仍保留已提交的文字。
    pub fn send_test_message(
        &self,
        text: &str,
        image: &NotificationImage,
    ) -> Result<Vec<QqTargetReport>, NotificationError> {
        self.send(text, Some(image), true)
    }

    /// 提交一条终态通知。返回私聊在先、主群和附加群在后的逐目标结果。
    /// 图片遵循自动附图开关；无启用目标时返回配置错误。
    pub fn send_notification(
        &self,
        text: &str,
        image: Option<&NotificationImage>,
    ) -> Result<Vec<QqTargetReport>, NotificationError> {
        self.send(text, image, self.settings.attach_image)
    }

    fn send(
        &self,
        text: &str,
        image: Option<&NotificationImage>,
        attach_image: bool,
    ) -> Result<Vec<QqTargetReport>, NotificationError> {
        let mut reports = Vec::new();
        // SPEC-16: 私聊、主群及附加群各自投递；失败保留在对应报告，不中断下一目标。
        if self.settings.user_enabled {
            reports.push(self.send_target(
                QqTarget::User,
                &self.settings.user_openid,
                text,
                image,
                attach_image,
            ));
        }
        if self.settings.group_enabled {
            let mut seen = std::collections::HashSet::new();
            let groups =
                std::iter::once(&self.settings.group_openid).chain(&self.settings.group_openids);
            for id in groups.map(|id| id.trim()).filter(|id| !id.is_empty()) {
                if seen.insert(id) {
                    reports.push(self.send_target(QqTarget::Group, id, text, image, attach_image));
                }
            }
            if seen.is_empty() {
                reports.push(self.send_target(QqTarget::Group, "", text, image, attach_image));
            }
        }
        if reports.is_empty() {
            Err(error("qq_no_target", "请至少启用一个 QQ 接收方。"))
        } else {
            Ok(reports)
        }
    }

    fn send_target(
        &self,
        target: QqTarget,
        openid: &str,
        text: &str,
        image: Option<&NotificationImage>,
        attach_image: bool,
    ) -> QqTargetReport {
        let mut report = QqTargetReport {
            target,
            text: DeliveryState::NotAttempted,
            image: DeliveryState::NotAttempted,
        };
        let send_text = !text.trim().is_empty();
        let mut send = || {
            let openid = openid.trim();
            if openid.is_empty() || openid == "." || openid == ".." {
                return Err(error("qq_target_missing", "请填写或绑定该目标的 OpenID。"));
            }
            let collection = match target {
                QqTarget::User => "users",
                QqTarget::Group => "groups",
            };
            let base = extend_url(&self.api_base, &["v2", collection, openid])?;
            let messages = extend_url(&base, &["messages"])?;
            if send_text {
                self.post(&messages, &json!({"msg_type": 0, "content": text}))?;
                report.text = DeliveryState::Sent;
            }
            if attach_image {
                let image =
                    image.ok_or_else(|| error("qq_image_missing", "未提供内存帧或备用图片。"))?;
                let info = self.upload_image(&base, image)?;
                self.post(
                    &messages,
                    &json!({"msg_type": 7, "media": {"file_info": info}}),
                )?;
                report.image = DeliveryState::Sent;
            }
            Ok(())
        };
        if let Err(failure) = send() {
            let stage = if send_text && report.text != DeliveryState::Sent {
                &mut report.text
            } else {
                &mut report.image
            };
            *stage = DeliveryState::Failed(failure);
        }
        report
    }

    fn access_token(&self, force: bool) -> Result<Arc<AccessToken>, NotificationError> {
        let mut cached = self.token.lock().unwrap_or_else(|err| err.into_inner());
        if !force
            && let Some(token) = &*cached
            && Instant::now() < token.refresh_at
        {
            return Ok(token.clone());
        }
        *cached = None;
        let app_id = self.settings.app_id.trim();
        if app_id.is_empty() {
            return Err(error("qq_app_id_missing", "请填写机器人 AppID。"));
        }
        let protected = self
            .settings
            .app_secret
            .as_ref()
            .ok_or_else(|| error("qq_secret_missing", "请填写 AppSecret。"))?;
        let plaintext = Zeroizing::new(
            self.cipher
                .unprotect(protected.ciphertext())
                .map_err(|_| error("qq_secret_unprotect", "无法恢复 AppSecret，请重新填写。"))?,
        );
        let client_secret = std::str::from_utf8(&plaintext)
            .ok()
            .filter(|secret| !secret.trim().is_empty())
            .ok_or_else(|| error("qq_secret_invalid", "AppSecret 为空或格式无效。"))?;
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct AuthRequest<'a> {
            app_id: &'a str,
            client_secret: &'a str,
        }
        let requested_at = Instant::now();
        let body = self
            .agent
            .post(self.auth_url.as_str())
            .send_json(AuthRequest {
                app_id,
                client_secret,
            })
            .map_err(transport_error)?;
        let response: AuthResponse = read_json(check_status(body)?)?;
        let value = Zeroizing::new(response.access_token);
        if value.trim().is_empty() || HeaderValue::from_str(&value).is_err() {
            return Err(error("qq_token_invalid", "鉴权未返回有效 access_token。"));
        }
        let lifetime = Duration::from_secs(response.expires_in.value().unwrap_or(0));
        // 从开始请求计时，不把网络时延算进令牌有效期。短租期仍保留半程可用窗口。
        let lead = Duration::from_secs(60).min(lifetime / 2);
        let refresh_at = requested_at
            .checked_add(lifetime - lead)
            .unwrap_or(requested_at);
        let token = Arc::new(AccessToken { value, refresh_at });
        *cached = Some(token.clone());
        Ok(token)
    }

    fn post(&self, url: &Url, body: &Value) -> Result<Response<Body>, NotificationError> {
        let token = self.access_token(false)?;
        let authorization = authorization(&token)?;
        let response = self
            .agent
            .post(url.as_str())
            .header("Authorization", authorization)
            .send_json(body)
            .map_err(transport_error)?;
        if response.status().as_u16() == 401 {
            let mut cached = self.token.lock().unwrap_or_else(|err| err.into_inner());
            if cached
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &token))
            {
                *cached = None;
            }
            // 失败后清除旧令牌，不自动重放可能已被接收的主动消息。
        }
        check_status(response)
    }

    fn upload_image(
        &self,
        base: &Url,
        image: &NotificationImage,
    ) -> Result<String, NotificationError> {
        let file_name = image.file_name()?;
        let bytes = &image.bytes;
        let prepare = self.post(&extend_url(base, &["upload_prepare"])?, &json!({
            "file_type": 1, "file_size": bytes.len().to_string(), "file_name": file_name,
            "md5": format!("{:x}", Md5::digest(bytes)), "sha1": format!("{:x}", Sha1::digest(bytes)),
            "md5_10m": format!("{:x}", Md5::digest(&bytes[..bytes.len().min(QQ_MD5_PREFIX_BYTES)])),
        }))?;
        let mut prepared: UploadPrepare = read_json(prepare)?;
        let part_error = || error("qq_upload_parts", "QQ 图片上传接口返回了无效的分片信息。");
        let block_size = prepared
            .block_size
            .value()
            .and_then(|size| usize::try_from(size).ok())
            .filter(|&size| size > 0)
            .ok_or_else(part_error)?;
        let count = bytes.len().div_ceil(block_size);
        if prepared.upload_id.is_empty() || count > MAX_IMAGE_PARTS || prepared.parts.len() != count
        {
            return Err(part_error());
        }
        prepared.parts.sort_by_key(|part| part.index.value());
        if !prepared
            .parts
            .iter()
            .enumerate()
            .all(|(offset, part)| part.index.value() == Some((offset + 1) as u64))
        {
            return Err(part_error());
        }
        let finish_url = extend_url(base, &["upload_part_finish"])?;
        for (offset, (part, chunk)) in prepared
            .parts
            .iter()
            .zip(bytes.chunks(block_size))
            .enumerate()
        {
            let index = offset + 1;
            let upload_url = Url::parse(&part.presigned_url)
                .ok()
                .filter(|url| safe_endpoint(url, is_loopback(&self.api_base)))
                .ok_or_else(|| error("qq_upload_url", "QQ 图片上传接口返回了无效的预签名地址。"))?;
            // 预签名地址自带授权。禁止向上传域名转发 QQBot 令牌或跟随重定向。
            check_status(
                self.agent
                    .put(upload_url.as_str())
                    .header("Content-Type", "application/octet-stream")
                    .send(chunk)
                    .map_err(transport_error)?,
            )?;
            self.post(&finish_url, &json!({
                "upload_id": prepared.upload_id, "part_index": index, "block_size": chunk.len().to_string(),
                "md5": format!("{:x}", Md5::digest(chunk)),
            }))?;
        }
        let merged = self.post(
            &extend_url(base, &["files"])?,
            &json!({"file_type": 1, "upload_id": prepared.upload_id}),
        )?;
        let info: FileInfo = read_json(merged)?;
        if info.file_info.trim().is_empty() {
            return Err(error("qq_file_info", "QQ 图片合并接口未返回 file_info。"));
        }
        Ok(info.file_info)
    }
}

fn authorization(token: &AccessToken) -> Result<HeaderValue, NotificationError> {
    let header = Zeroizing::new(format!("QQBot {}", token.value.as_str()));
    let mut authorization = HeaderValue::from_str(&header)
        .map_err(|_| error("qq_token_invalid", "鉴权未返回有效 access_token。"))?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

#[derive(Deserialize)]
struct GatewayResponse {
    url: String,
}

fn accept_gateway_event(state: &mut BindingState, event: &Value, now: Instant) {
    let data = &event["d"];
    // SPEC-16: 仅对应的 QQ 消息能绑定，好友新增与入群事件不会隐式更换接收人。
    let (kind, id) = match event["t"].as_str() {
        Some("C2C_MESSAGE_CREATE") => (QqTarget::User, &data["author"]["user_openid"]),
        Some("GROUP_AT_MESSAGE_CREATE" | "GROUP_MESSAGE_CREATE") => {
            (QqTarget::Group, &data["group_openid"])
        }
        _ => return,
    };
    if let (Some(content), Some(id)) = (data["content"].as_str(), id.as_str()) {
        state.accept(kind, content, id, now);
    }
}

#[derive(Deserialize, Default)]
#[serde(untagged)]
enum Number {
    Integer(u64),
    String(String),
    #[default]
    Missing,
}

impl Number {
    fn value(&self) -> Option<u64> {
        match self {
            Self::Integer(value) => Some(*value),
            Self::String(value) => value.parse().ok(),
            Self::Missing => None,
        }
    }
}

#[derive(Deserialize)]
struct AuthResponse {
    #[serde(default)]
    access_token: String,
    #[serde(default)]
    expires_in: Number,
}

#[derive(Deserialize)]
struct UploadPrepare {
    upload_id: String,
    block_size: Number,
    parts: Vec<UploadPart>,
}

#[derive(Deserialize)]
struct UploadPart {
    index: Number,
    presigned_url: String,
}

#[derive(Deserialize)]
struct FileInfo {
    #[serde(default)]
    file_info: String,
}

fn error(code: &str, message: &str) -> NotificationError {
    NotificationError::new(code, message)
}

fn check_status(response: Response<Body>) -> Result<Response<Body>, NotificationError> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else {
        let code = if status.as_u16() == 401 || status.as_u16() == 403 {
            "qq_auth_failed"
        } else {
            "qq_http_status"
        };
        Err(NotificationError::new(
            code,
            format!("QQ 请求失败（HTTP {}）。", status.as_u16()),
        ))
    }
}

fn transport_error(err: ureq::Error) -> NotificationError {
    // 库错误可能包含 URL、预签名查询或服务响应。统一生成不含请求数据的告警。
    if matches!(err, ureq::Error::Timeout(_)) {
        error("qq_timeout", "QQ 请求超时。")
    } else {
        error("qq_network", "QQ 请求无法完成，请检查网络连接。")
    }
}

fn read_json<T: serde::de::DeserializeOwned>(
    mut response: Response<Body>,
) -> Result<T, NotificationError> {
    let body = Zeroizing::new(
        response
            .body_mut()
            .with_config()
            .limit(RESPONSE_LIMIT)
            .read_to_vec()
            .map_err(transport_error)?,
    );
    serde_json::from_slice(&body).map_err(|_| error("qq_response", "QQ 接口响应格式无效。"))
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(addr)) => addr.is_loopback(),
        Some(Host::Ipv6(addr)) => addr.is_loopback(),
        Some(Host::Domain(host)) => host.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

fn safe_endpoint(url: &Url, allow_loopback_http: bool) -> bool {
    url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        && (url.scheme() == "https"
            || (allow_loopback_http && url.scheme() == "http" && is_loopback(url)))
}

fn base_url(raw: &str) -> Result<Url, NotificationError> {
    Url::parse(raw)
        .ok()
        .filter(|url| safe_endpoint(url, true) && url.query().is_none())
        .ok_or_else(|| {
            error(
                "qq_endpoint",
                "QQ 服务地址必须为有效的 HTTPS 或本地回环 HTTP 根地址。",
            )
        })
}

fn extend_url(base: &Url, segments: &[&str]) -> Result<Url, NotificationError> {
    let mut url = base.clone();
    url.path_segments_mut()
        .map_err(|_| error("qq_endpoint", "QQ 服务地址无法追加请求路径。"))?
        .pop_if_empty()
        .extend(segments.iter().copied());
    Ok(url)
}
