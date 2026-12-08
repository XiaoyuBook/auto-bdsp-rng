use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD};

use bdsp_config_store::configs::ConfigStore;
use bdsp_core_gateway::{CoreGateway, GatewayError, GatewayHostPorts, GatewayOptions};
use notifier::{MemorySecretCipher, SecretCipher, TerminalEvent};
use serde_json::{Value, json};

struct Host {
    endpoint: String,
    cipher: Arc<MemorySecretCipher>,
}

impl GatewayHostPorts for Host {
    fn write_clipboard(&self, _: &str) -> Result<(), GatewayError> {
        Ok(())
    }

    fn save_path(&self, _: &str) -> Result<Option<PathBuf>, GatewayError> {
        Ok(None)
    }

    fn toast(&self, _: &TerminalEvent) -> Result<(), GatewayError> {
        Ok(())
    }

    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        self.cipher.clone()
    }

    fn qq_endpoints(&self) -> Option<(String, String)> {
        Some((self.endpoint.clone(), self.endpoint.clone()))
    }
}

fn request(core: &CoreGateway, name: &str, payload: Value) -> Value {
    core.request(name, payload)
        .unwrap_or_else(|error| panic!("{name}: {error:?}"))
}

const WAIT: Duration = Duration::from_secs(5);

#[track_caller]
fn until<T>(mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "等待 QQ 回环条件超时");
        thread::park_timeout(Duration::from_millis(10));
    }
}

struct Loopback {
    listener: TcpListener,
}

impl Loopback {
    fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        Self { listener }
    }

    fn gateway(&self, dir: &tempfile::TempDir) -> CoreGateway {
        let mut options = GatewayOptions::new(dir.path(), dir.path().join("scripts"));
        options.host = Arc::new(Host {
            endpoint: format!("http://{}", self.listener.local_addr().unwrap()),
            cipher: Arc::new(MemorySecretCipher::default()),
        });
        CoreGateway::new(options).unwrap()
    }

    fn read_request(&self) -> (TcpStream, String, Vec<u8>) {
        let mut socket = until(|| match self.listener.accept() {
            Ok((socket, _)) => Some(socket),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => None,
            Err(error) => panic!("QQ 回环连接失败 {error}"),
        });
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        socket.set_write_timeout(Some(WAIT)).unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let length = header(&headers, "content-length").map_or(0, |value| value.parse().unwrap());
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (socket, headers, body)
    }

    fn authenticate(&self) {
        let (mut socket, headers, _) = self.read_request();
        assert!(headers.starts_with("POST /app/getAppAccessToken HTTP/1.1\r\n"));
        respond(
            &mut socket,
            json!({"access_token":"loopback-token","expires_in":7200}),
        );
    }

    fn waiting_socket(&self) -> TcpStream {
        self.authenticate();
        let (mut discovery, headers, _) = self.read_request();
        assert!(headers.starts_with("GET /gateway HTTP/1.1\r\n"));
        respond(
            &mut discovery,
            json!({"url":format!("ws://{}/socket", self.listener.local_addr().unwrap())}),
        );

        let (mut socket, upgrade, _) = self.read_request();
        assert!(upgrade.starts_with("GET /socket HTTP/1.1\r\n"));
        let nonce = header(&upgrade, "sec-websocket-key").unwrap();
        write!(socket, "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", websocket_accept(nonce)).unwrap();
        send_text(
            &mut socket,
            json!({"op":10,"d":{"heartbeat_interval":30000}}),
        );
        assert_eq!(read_opcode(&mut socket), 1);
        send_text(&mut socket, json!({"op":0,"t":"READY","s":1}));
        socket
    }
}

fn header<'a>(headers: &'a str, field: &str) -> Option<&'a str> {
    headers.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case(field).then(|| value.trim())
    })
}

fn respond(socket: &mut TcpStream, value: Value) {
    let body = value.to_string();
    write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
}

// 回环服务按 RFC 6455 计算握手应答。此 SHA-1 仅用于测试协议握手。
fn websocket_accept(nonce: &str) -> String {
    let mut message = format!("{nonce}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").into_bytes();
    let bit_len = message.len() as u64 * 8;
    message.push(128);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend(bit_len.to_be_bytes());
    let mut digest = [
        0x67452301_u32,
        0xEFCDAB89,
        0x98BADCFE,
        0x10325476,
        0xC3D2E1F0,
    ];
    for block in message.chunks_exact(64) {
        let mut words = [0_u32; 80];
        for (word, bytes) in words.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes(bytes.try_into().unwrap());
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = digest;
        for (i, word) in words.into_iter().enumerate() {
            let (op, constant) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(op)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(word);
            [a, b, c, d, e] = [next, a, b.rotate_left(30), c, d];
        }
        for (value, addition) in digest.iter_mut().zip([a, b, c, d, e]) {
            *value = value.wrapping_add(addition);
        }
    }
    STANDARD.encode(digest.map(u32::to_be_bytes).concat())
}

fn send_text(socket: &mut TcpStream, event: Value) {
    let text = event.to_string();
    let mut frame = vec![0x81];
    if text.len() < 126 {
        frame.push(text.len() as u8);
    } else {
        frame.push(126);
        frame.extend(u16::try_from(text.len()).unwrap().to_be_bytes());
    }
    frame.extend(text.as_bytes());
    socket.write_all(&frame).unwrap();
}

fn read_opcode(socket: &mut TcpStream) -> u8 {
    let mut head = [0; 2];
    socket.read_exact(&mut head).unwrap();
    assert_ne!(head[1] & 0x80, 0);
    let len = usize::from(head[1] & 0x7f);
    assert!(len < 126);
    socket.read_exact(&mut vec![0; len + 4]).unwrap();
    head[0] & 0x0f
}

fn begin(core: &CoreGateway, server: &Loopback, kind: &str) -> (TcpStream, String) {
    assert_eq!(
        request(core, "notify.startQqBinding", json!({"kind":kind}))["status"],
        "connecting"
    );
    let socket = server.waiting_socket();
    let waiting = until(|| {
        let status = request(core, "notify.getQqBinding", json!({}));
        assert!(
            matches!(status["status"].as_str(), Some("connecting" | "waiting")),
            "{status}"
        );
        (status["status"] == "waiting").then_some(status)
    });
    let code = waiting["code"].as_str().unwrap();
    assert_eq!(code.len(), 6);
    assert!(code.bytes().all(|byte| byte.is_ascii_digit()));
    assert_eq!(waiting["kind"], kind);
    assert_eq!(waiting["generation"], 1);
    assert!((1..=60).contains(&waiting["remainingSeconds"].as_u64().unwrap()));
    assert!(waiting["expiresAt"].is_number());
    assert!(waiting.get("openid").is_none());
    (socket, code.to_owned())
}

fn deliver_code(socket: &mut TcpStream, kind: &str, code: &str, openid: &str) {
    let event = if kind == "group" {
        json!({"t":"GROUP_AT_MESSAGE_CREATE","d":{"content":format!("<@机器人> {code}"),"group_openid":openid}})
    } else {
        json!({"t":"C2C_MESSAGE_CREATE","d":{"content":code,"author":{"user_openid":openid}}})
    };
    let mut event = event;
    event["op"] = json!(0);
    event["s"] = json!(2);
    send_text(socket, event);
}

#[test]
fn credentials_start_a_real_listener() {
    let dir = tempfile::tempdir().unwrap();
    let server = Loopback::new();
    let core = server.gateway(&dir);
    let not_configured = request(&core, "notify.startQqBinding", json!({"kind":"user"}));
    request(
        &core,
        "notify.saveQqSettings",
        json!({"appId":"app","secret":"test-secret"}),
    );

    // SPEC-16: 最小反例，有凭据时启动实际的后台监听，应从连接态开始。
    let started = request(&core, "notify.startQqBinding", json!({"kind":"user"}));
    assert_eq!(started["status"], "connecting", "{started}");
    assert_eq!(not_configured["status"], "failed");
    assert_eq!(not_configured["ok"], false);
    assert!(
        not_configured["error"]
            .as_str()
            .unwrap()
            .contains("AppID 和 AppSecret")
    );
}

#[test]
fn legacy_recipient_fields_survive_loading() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = ConfigStore::new(dir.path());
    // SPEC-16: 最小反例，旧版用下划线命名，两个已绑定渠道都应向界面显示已绑定。
    let old = json!({"user_openid":"legacy-user", "group_openid":"legacy-group"});
    config
        .save_notifications(true, old.as_object().unwrap())
        .unwrap();
    let core =
        CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("scripts"))).unwrap();
    let settings = request(&core, "notify.getQqSettings", json!({}));
    assert_eq!(settings["userBound"], true, "{settings}");
    assert_eq!(settings["groupBound"], true, "{settings}");

    // SPEC-16: 新旧拼写允许混用，读后保存仍保留原接收方和附加群。
    for flags in 0..8 {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ConfigStore::new(dir.path());
        let fields = [
            ("user_openid", "userOpenid", json!("legacy-user")),
            ("group_openid", "groupOpenid", json!("legacy-group")),
            ("group_openids", "groupOpenids", json!(["extra-group"])),
        ];
        let mut persisted = serde_json::Map::new();
        for (i, (old, new, value)) in fields.iter().enumerate() {
            persisted.insert(
                if flags & (1 << i) == 0 { *old } else { *new }.into(),
                value.clone(),
            );
        }
        config.save_notifications(true, &persisted).unwrap();
        let core =
            CoreGateway::new(GatewayOptions::new(dir.path(), dir.path().join("scripts"))).unwrap();
        let received = request(&core, "notify.saveQqSettings", json!({}));
        assert_eq!(received["userBound"], true);
        assert_eq!(received["groupBound"], true);
        assert_eq!(received["groupOpenidCount"], 1);
        let public = received.to_string();
        let reloaded = config.notifications(true).unwrap().unwrap();
        for (_, new, value) in &fields {
            assert_eq!(&reloaded[*new], value);
            assert!(!public.contains(value.to_string().trim_matches(&['[', ']', '"'][..])));
        }
    }
}

#[test]
fn matched_code_auto_saves_once_and_refreshes_all_recipients() {
    for (first, second) in [("user", "group"), ("group", "user")] {
        let dir = tempfile::tempdir().unwrap();
        let server = Loopback::new();
        let mut config = ConfigStore::new(dir.path());
        let old = json!({"app_id":"app","group_openids":["extra-group"]});
        config
            .save_notifications(true, old.as_object().unwrap())
            .unwrap();
        let core = server.gateway(&dir);
        let saved = request(
            &core,
            "notify.saveQqSettings",
            json!({"secret":"test-secret", "rememberSecret":true}),
        );
        assert_eq!(saved["hasSecret"], true);
        assert!(!saved.to_string().contains("test-secret"));
        assert!(saved.get("protectedSecret").is_none());
        for kind in [first, second] {
            let openid = format!("private-{kind}-openid");
            let field = if kind == "user" {
                "userOpenid"
            } else {
                "groupOpenid"
            };
            let (mut socket, code) = begin(&core, &server, kind);
            deliver_code(&mut socket, kind, &code, &openid);
            assert_eq!(read_opcode(&mut socket), 8);
            // SPEC-16: 不查询网关便能读到持久化结果，界面关闭也不丢已匹配接收方。
            let persisted = until(|| {
                let latest = config.notifications(true).unwrap().unwrap();
                (latest.get(field) == Some(&json!(openid))).then_some(latest)
            });
            assert_eq!(persisted["groupOpenids"], json!(["extra-group"]));
            let status = request(&core, "notify.getQqBinding", json!({}));
            assert_eq!(
                status,
                json!({"ok":true,"kind":kind,"status":"bound","remainingSeconds":0,"generation":1})
            );
            assert!(!status.to_string().contains(&openid));

            // 外部改动可检测轮询是否对同一已完成绑定重复落盘。
            let mut adjusted = persisted;
            adjusted.insert(field.into(), json!("changed-on-disk"));
            config.save_notifications(true, &adjusted).unwrap();
            for _ in 0..3 {
                assert_eq!(request(&core, "notify.getQqBinding", json!({})), status);
            }
            assert_eq!(
                config.notifications(true).unwrap().unwrap()[field],
                "changed-on-disk"
            );
        }
        let server_thread = thread::scope(|scope| {
            let mock = scope.spawn(|| {
                server.authenticate();
                let mut messages = Vec::new();
                for _ in 0..3 {
                    let (mut text, headers, body) = server.read_request();
                    assert!(
                        serde_json::from_slice::<Value>(&body).unwrap()["content"]
                            .as_str()
                            .unwrap()
                            .contains("QQ 通知测试")
                    );
                    let path = headers.split_ascii_whitespace().nth(1).unwrap();
                    let (target_path, operation) = path.rsplit_once('/').unwrap();
                    assert_eq!(operation, "messages");
                    messages.push(target_path.to_owned());
                    respond(&mut text, json!({}));
                    // 文本和图片测试独立；固定让上传准备失败以继续测试所有文本收件人。
                    let (mut image, headers, _) = server.read_request();
                    assert!(headers.starts_with(&format!("POST {target_path}/upload_prepare ")));
                    write!(
                        image,
                        "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .unwrap();
                }
                messages
            });
            let deliveries = request(&core, "notify.testQq", json!({}));
            let paths = mock.join().unwrap();
            assert_eq!(deliveries["deliveries"].as_array().unwrap().len(), 3);
            paths
        });
        assert_eq!(
            server_thread,
            [
                "/v2/users/private-user-openid",
                "/v2/groups/private-group-openid",
                "/v2/groups/extra-group"
            ]
        );
    }
}

#[test]
fn cancellation_rejects_stale_bindings_on_each_transition() {
    for (kind, next) in [("user", "group"), ("group", "user")] {
        for transition in ["cancel", "change-app", "change-secret", "restart"] {
            let dir = tempfile::tempdir().unwrap();
            let server = Loopback::new();
            let config = ConfigStore::new(dir.path());
            let core = server.gateway(&dir);
            request(
                &core,
                "notify.saveQqSettings",
                json!({"appId":"app","secret":"test-secret"}),
            );
            let (mut old, _) = begin(&core, &server, kind);
            if transition != "restart" {
                // SPEC-16: 重复保存相同的凭据不应打断仍然有效的绑定。
                request(
                    &core,
                    "notify.saveQqSettings",
                    json!({"appId":"app","secret":"test-secret"}),
                );
                assert_eq!(
                    request(&core, "notify.getQqBinding", json!({}))["status"],
                    "waiting"
                );
            }
            match transition {
                "cancel" => {
                    let cancelled = request(&core, "notify.cancelQqBinding", json!({}));
                    assert_eq!(
                        cancelled,
                        json!({"ok":true,"status":"cancelled","kind":kind,"remainingSeconds":0,"generation":1})
                    );
                }
                "change-app" => {
                    request(&core, "notify.saveQqSettings", json!({"appId":"other"}));
                }
                "change-secret" => {
                    request(
                        &core,
                        "notify.saveQqSettings",
                        json!({"secret":"replacement"}),
                    );
                }
                "restart" => {
                    let (mut replacement, code) = begin(&core, &server, next);
                    assert_eq!(read_opcode(&mut old), 8);
                    deliver_code(&mut replacement, next, &code, "replacement-openid");
                    assert_eq!(read_opcode(&mut replacement), 8);
                    let replacement_status = until(|| {
                        let status = request(&core, "notify.getQqBinding", json!({}));
                        (status["status"] == "bound").then_some(status)
                    });
                    assert_eq!(replacement_status["kind"], next);
                    let previous_field = if kind == "user" {
                        "userOpenid"
                    } else {
                        "groupOpenid"
                    };
                    assert_eq!(
                        config.notifications(true).unwrap().unwrap()[previous_field],
                        ""
                    );
                    continue;
                }
                _ => unreachable!(),
            }
            // 服务器看到关闭帧，说明旧监听本身已取消，非仅替换前端状态。
            assert_eq!(read_opcode(&mut old), 8);
            assert_eq!(
                request(&core, "notify.getQqBinding", json!({}))["status"],
                "cancelled"
            );
            let saved = config.notifications(true).unwrap().unwrap();
            assert_eq!(saved["userOpenid"], "");
            assert_eq!(saved["groupOpenid"], "");
        }
    }
}
