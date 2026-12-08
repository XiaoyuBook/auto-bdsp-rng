use std::{
    io::{self, Read, Write},
    sync::Arc,
    time::{Duration, Instant},
};

use sha1::{Digest, Sha1};
use ureq::{
    Timeout,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, Resolver},
        transport::{
            ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport,
            TransportAdapter, time,
        },
    },
};
use url::Url;
use zeroize::Zeroizing;

use crate::NotificationError;

const GUID: &[u8] = b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const POLL_INTERVAL: Duration = Duration::from_millis(200);
// QQ 绑定只消费短文本事件，限制单条消息和升级头占用的缓冲空间。
const MAX_HEADER: usize = 16 * 1024;
const MAX_MESSAGE: usize = 1024 * 1024;

type Stream = TransportAdapter<Box<dyn Transport>>;

pub(crate) struct QqSocket {
    stream: Stream,
    input: Vec<u8>,
    fragments: Option<Vec<u8>>,
}

impl QqSocket {
    pub(crate) fn connect(
        url: &Url,
        config: &Config,
        deadline: Instant,
    ) -> Result<Self, NotificationError> {
        let mut address = url.clone();
        // SPEC-16: 共用 HTTP 的代理配置和证书验证，升级失败时不重定向或降级。
        let scheme = if url.scheme() == "wss" {
            "https"
        } else {
            "http"
        };
        address.set_scheme(scheme).map_err(|_| bad_protocol())?;
        let uri: Uri = address.as_str().parse().map_err(|_| bad_protocol())?;
        let authority = uri.authority().ok_or_else(bad_protocol)?;
        let resolver = DefaultResolver::default();
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let addrs = if config
            .proxy()
            .is_some_and(|proxy| !proxy.is_no_proxy(&uri) && !proxy.resolve_target())
        {
            resolver.empty()
        } else {
            resolver
                .resolve(&uri, config, timeout(remaining()))
                .map_err(transport_error)?
        };
        let transport = connect_transport(&ConnectionDetails {
            uri: &uri,
            addrs,
            resolver: &resolver,
            config,
            request_level: false,
            now: time::Instant::now(),
            timeout: timeout(remaining()),
            current_time: Arc::new(time::Instant::now),
            run_connector: Arc::new(connect_transport),
            register_shutdown: Arc::new(|_| Ok(())),
        })
        .map_err(transport_error)?;
        let mut stream = TransportAdapter::new(transport, Arc::new(time::Instant::now));
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| connection_error())?;
        let key = base64(&nonce);
        let target = uri.path_and_query().map_or("/", |value| value.as_str());
        stream.set_timeout(timeout(remaining()));
        write!(stream, "GET {target} HTTP/1.1\r\nHost: {authority}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n")
            .map_err(io_error)?;

        let mut input = Vec::new();
        let mut chunk = [0; 4096];
        let end = loop {
            if let Some(end) = input.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                break end + 4;
            }
            if input.len() >= MAX_HEADER {
                return Err(bad_protocol());
            }
            stream.set_timeout(timeout(remaining()));
            let count = stream.read(&mut chunk).map_err(io_error)?;
            if count == 0 {
                return Err(connection_error());
            }
            input.extend_from_slice(&chunk[..count]);
        };
        if end > MAX_HEADER || !valid_upgrade(&input[..end], &accept_key(&key)) {
            return Err(bad_protocol());
        }
        // 服务端可在握手头后立即写 HELLO，须保留同一次读取携带的帧。
        input.drain(..end);
        Ok(Self {
            stream,
            input,
            fragments: None,
        })
    }

    pub(crate) fn poll(
        &mut self,
        time_budget: Duration,
    ) -> Result<Option<Vec<u8>>, NotificationError> {
        let frame = match next_frame(&mut self.input)? {
            Some(frame) => frame,
            None => {
                let mut chunk = [0; 8192];
                self.stream
                    .set_timeout(timeout(time_budget.min(POLL_INTERVAL)));
                match self.stream.read(&mut chunk) {
                    Ok(0) => return Err(connection_error()),
                    Ok(count) => self.input.extend_from_slice(&chunk[..count]),
                    Err(error) if timed_out(&error) => {}
                    Err(error) => return Err(io_error(error)),
                }
                return Ok(None);
            }
        };
        match frame.opcode {
            0 if self.fragments.is_some() => {
                let fragments = self.fragments.as_mut().unwrap();
                if fragments.len() + frame.payload.len() > MAX_MESSAGE {
                    return Err(bad_protocol());
                }
                fragments.extend_from_slice(&frame.payload);
                Ok(if frame.final_frame {
                    self.fragments.take()
                } else {
                    None
                })
            }
            1 if self.fragments.is_none() => {
                if frame.final_frame {
                    Ok(Some(frame.payload))
                } else {
                    self.fragments = Some(frame.payload);
                    Ok(None)
                }
            }
            8 if frame.payload.len() != 1 => {
                let _ = self.send(8, &frame.payload, time_budget);
                Err(connection_error())
            }
            9 => {
                self.send(10, &frame.payload, time_budget)?;
                Ok(None)
            }
            10 => Ok(None),
            _ => Err(bad_protocol()),
        }
    }

    pub(crate) fn send_text(
        &mut self,
        value: &serde_json::Value,
        timeout: Duration,
    ) -> Result<(), NotificationError> {
        let bytes = Zeroizing::new(serde_json::to_vec(value).map_err(|_| bad_protocol())?);
        self.send(1, &bytes, timeout)
    }

    pub(crate) fn close(&mut self) {
        let _ = self.send(8, &1000u16.to_be_bytes(), POLL_INTERVAL);
    }

    fn send(
        &mut self,
        opcode: u8,
        payload: &[u8],
        budget: Duration,
    ) -> Result<(), NotificationError> {
        // WebSocket 要求所有客户端帧使用独立、不可预测的掩码。
        let mut mask = [0; 4];
        getrandom::fill(&mut mask).map_err(|_| connection_error())?;
        let mut frame = Zeroizing::new(vec![0x80 | opcode]);
        match payload.len() {
            len @ 0..=125 => frame.push(0x80 | len as u8),
            len @ 126..=65535 => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(&mask);
        frame.extend(
            payload
                .iter()
                .enumerate()
                .map(|(index, byte)| byte ^ mask[index % mask.len()]),
        );
        self.stream.set_timeout(timeout(budget));
        self.stream.write_all(&frame).map_err(io_error)
    }
}

fn connect_transport(details: &ConnectionDetails<'_>) -> Result<Box<dyn Transport>, ureq::Error> {
    DefaultConnector::new()
        .connect(details, None)?
        .ok_or(ureq::Error::ConnectionFailed)
}

fn timeout(duration: Duration) -> NextTimeout {
    NextTimeout {
        after: duration.into(),
        reason: Timeout::Global,
        ..NextTimeout::default()
    }
}

fn bad_protocol() -> NotificationError {
    NotificationError::new(
        "qq_gateway_protocol",
        "QQ 网关返回了无效的 WebSocket 报文。",
    )
}

fn connection_error() -> NotificationError {
    NotificationError::new("qq_gateway_connection", "QQ 网关连接已断开，请重新绑定。")
}

fn timed_out(error: &io::Error) -> bool {
    // SPEC-16: ureq 将轮询超时包成 Other；等待玩家输码时应继续监听。
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) || matches!(
        error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<ureq::Error>()),
        Some(ureq::Error::Timeout(_))
    )
}

fn io_error(error: io::Error) -> NotificationError {
    if timed_out(&error) {
        binding_timeout()
    } else {
        connection_error()
    }
}

fn transport_error(error: ureq::Error) -> NotificationError {
    if matches!(error, ureq::Error::Timeout(_)) {
        binding_timeout()
    } else {
        connection_error()
    }
}

pub(crate) fn binding_timeout() -> NotificationError {
    NotificationError::new(
        "qq_binding_timeout",
        "绑定超时，请重新绑定并发送当前验证码。",
    )
}

struct Frame {
    final_frame: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn next_frame(input: &mut Vec<u8>) -> Result<Option<Frame>, NotificationError> {
    let [flags, size, rest @ ..] = &input[..] else {
        return Ok(None);
    };
    let final_frame = flags & 0x80 != 0;
    let opcode = flags & 0x0f;
    let size = *size;
    if flags & 0x70 != 0 || size & 0x80 != 0 || (opcode >= 8 && (!final_frame || size > 125)) {
        return Err(bad_protocol());
    }
    let (len, offset) = match (size, rest) {
        (126, [a, b, ..]) => (u16::from_be_bytes([*a, *b]) as u64, 4),
        (127, [a, b, c, d, e, f, g, h, ..]) => {
            (u64::from_be_bytes([*a, *b, *c, *d, *e, *f, *g, *h]), 10)
        }
        (126 | 127, _) => return Ok(None),
        (len, _) => (len as u64, 2),
    };
    if len > MAX_MESSAGE as u64 || (size == 126 && len < 126) || (size == 127 && len < 65536) {
        return Err(bad_protocol());
    }
    let end = offset + len as usize;
    if input.len() < end {
        return Ok(None);
    }
    let payload = input[offset..end].to_vec();
    input.drain(..end);
    Ok(Some(Frame {
        final_frame,
        opcode,
        payload,
    }))
}

fn accept_key(nonce: &str) -> String {
    let mut sha = Sha1::new();
    sha.update(nonce.as_bytes());
    sha.update(GUID);
    base64(&sha.finalize())
}

fn valid_upgrade(raw: &[u8], expected: &str) -> bool {
    let Ok(headers) = std::str::from_utf8(raw) else {
        return false;
    };
    let mut lines = headers.split("\r\n");
    let Some(status) = lines.next() else {
        return false;
    };
    if !status
        .split_ascii_whitespace()
        .take(2)
        .eq(["HTTP/1.1", "101"])
    {
        return false;
    }
    let mut upgrade = false;
    let mut connection = false;
    let mut accepted = false;
    for line in lines.take_while(|line| !line.is_empty()) {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        let has_token = |wanted: &str| {
            value
                .split(',')
                .any(|token| token.trim().eq_ignore_ascii_case(wanted))
        };
        if name.eq_ignore_ascii_case("Upgrade") {
            upgrade |= has_token("websocket");
        } else if name.eq_ignore_ascii_case("Connection") {
            connection |= has_token("Upgrade");
        } else if name.eq_ignore_ascii_case("Sec-WebSocket-Accept") {
            if accepted || value.trim() != expected {
                return false;
            }
            accepted = true;
        } else if name.eq_ignore_ascii_case("Sec-WebSocket-Extensions")
            || name.eq_ignore_ascii_case("Sec-WebSocket-Protocol")
        {
            // 未请求扩展或子协议，不接受服务端单方面启用。
            return false;
        }
    }
    upgrade && connection && accepted
}

// WebSocket 握手只需要固定长度的短 Base64 数据，不引入额外依赖。
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let char_at = |index: u8| char::from(ALPHABET[usize::from(index)]);
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or_default();
        let c = chunk.get(2).copied().unwrap_or_default();
        encoded.push(char_at(a >> 2));
        encoded.push(char_at((a & 3) << 4 | b >> 4));
        encoded.push(if chunk.len() >= 2 {
            char_at((b & 15) << 2 | c >> 6)
        } else {
            '='
        });
        encoded.push(if chunk.len() == 3 {
            char_at(c & 63)
        } else {
            '='
        });
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handshake_validates_the_rfc_example_and_rejects_bad_responses() {
        let key = accept_key("dGhlIHNhbXBsZSBub25jZQ==");
        assert_eq!(key, "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
        let good = format!(
            "HTTP/1.1 101 Switching Protocols\r\nconnection: keep-alive, Upgrade\r\nUpgrade: WebSocket\r\nSec-WebSocket-Accept: {key}\r\n\r\n"
        );
        assert!(valid_upgrade(good.as_bytes(), &key));
        for (what, replaced) in [
            ("101", "302"),
            ("keep-alive, Upgrade", "keep-alive"),
            ("Upgrade: WebSocket", "Upgrade: h2"),
            (key.as_str(), "bad"),
        ] {
            assert!(!valid_upgrade(
                good.replace(what, replaced).as_bytes(),
                &key
            ));
        }
    }

    #[test]
    fn only_timeout_errors_continue_polling() {
        let wrapped_timeout = ureq::Error::Timeout(Timeout::Global).into_io();
        assert!(timed_out(&wrapped_timeout));
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock] {
            assert!(timed_out(&io::Error::from(kind)));
        }
        for kind in [
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::Other,
        ] {
            assert!(!timed_out(&io::Error::from(kind)));
        }
        assert!(!timed_out(&ureq::Error::ConnectionFailed.into_io()));
    }

    #[test]
    fn frame_lengths_and_partial_reads_preserve_payload() {
        for len in [0usize, 1, 125, 126, 127, 65_535, 65_536, MAX_MESSAGE] {
            let mut encoded = vec![0x81];
            if len <= 125 {
                encoded.push(len as u8);
            } else if len <= 65_535 {
                encoded.push(126);
                encoded.extend_from_slice(&(len as u16).to_be_bytes());
            } else {
                encoded.push(127);
                encoded.extend_from_slice(&(len as u64).to_be_bytes());
            }
            encoded.resize(encoded.len() + len, b'a');
            for split in [0, 1, encoded.len() - 1] {
                let mut buffer = encoded[..split].to_vec();
                assert!(next_frame(&mut buffer).unwrap().is_none());
                assert_eq!(buffer, encoded[..split]);
                buffer.extend_from_slice(&encoded[split..]);
                let frame = next_frame(&mut buffer).unwrap().unwrap();
                assert_eq!(frame.payload, vec![b'a'; len]);
                assert!(buffer.is_empty());
            }
        }
        for invalid in [
            vec![0x81, 0x80],
            vec![0x09, 0],
            vec![0xc1, 0],
            vec![0x81, 126, 0, 125],
            vec![0x81, 127, 128, 0, 0, 0, 0, 0, 0, 0],
        ] {
            assert!(next_frame(&mut invalid.clone()).is_err());
        }
    }
}

#[cfg(test)]
mod loopback {
    use std::{
        net::{TcpListener, TcpStream},
        thread,
    };

    use serde_json::{Value, json};

    use super::*;
    use crate::{
        MemorySecretCipher, ProtectedAppSecret, QqBindingStatus, QqClient, QqSettings, QqTarget,
    };

    #[test]
    fn binds_private_and_group_messages_over_the_official_gateway_protocol() {
        for kind in [QqTarget::User, QqTarget::Group] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let (send_code, receive_code) = std::sync::mpsc::channel::<String>();
            let gateway = thread::spawn(move || {
                let (mut auth, request) = accept(&listener);
                assert!(request.starts_with("POST /app/getAppAccessToken HTTP/1.1\r\n"));
                respond(
                    &mut auth,
                    json!({"access_token":"mock-token","expires_in":600}),
                );
                drop(auth);
                let (mut discovery, request) = accept(&listener);
                assert!(request.starts_with("GET /gateway HTTP/1.1\r\n"));
                assert!(
                    request
                        .to_ascii_lowercase()
                        .contains("authorization: qqbot mock-token\r\n")
                );
                respond(
                    &mut discovery,
                    json!({"url": format!("ws://{address}/socket?v=1")}),
                );
                drop(discovery);

                let (mut ws, request) = accept(&listener);
                assert!(request.starts_with("GET /socket?v=1 HTTP/1.1\r\n"));
                assert!(!request.to_ascii_lowercase().contains("authorization:"));
                let nonce = request
                    .lines()
                    .find_map(|line| line.strip_prefix("Sec-WebSocket-Key: "))
                    .unwrap();
                let mut response = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n", accept_key(nonce)).into_bytes();
                response.extend(server_frame(
                    0x81,
                    br#"{"op":10,"d":{"heartbeat_interval":5000}}"#,
                ));
                // HELLO 与握手响应同写，客户端不会丢弃响应头之后的帧。
                ws.write_all(&response).unwrap();
                assert_eq!(
                    read_json_frame(&mut ws),
                    json!({"op":2,"d":{"token":"QQBot mock-token","intents":1u32<<25,"shard":[0,1]}})
                );
                send_event(&mut ws, json!({"op":0,"t":"READY","s":12}));
                let code = receive_code.recv_timeout(Duration::from_secs(5)).unwrap();
                // 一次或多次读取超时只是轮询节拍，不能终止等待验证码。
                thread::sleep(POLL_INTERVAL * 2);
                send_event(&mut ws, json!({"op":1,"d":null}));
                assert_eq!(read_json_frame(&mut ws), json!({"op":1,"d":12}));
                send_event(&mut ws, json!({"op":11}));
                send_event(
                    &mut ws,
                    json!({"op":0,"t":"GROUP_ADD_ROBOT","d":{"content":code,"group_openid":"wrong-event"}}),
                );
                let wrong_kind = if kind == QqTarget::User {
                    "GROUP_AT_MESSAGE_CREATE"
                } else {
                    "C2C_MESSAGE_CREATE"
                };
                let right_kind = if kind == QqTarget::User {
                    "C2C_MESSAGE_CREATE"
                } else {
                    "GROUP_AT_MESSAGE_CREATE"
                };
                let message = |event, text: String, id| json!({"op":0,"t":event,"s":13,"d":{"content":text,"author":{"user_openid":id},"group_openid":id}});
                send_event(&mut ws, message(wrong_kind, code.clone(), "wrong-kind"));
                send_event(
                    &mut ws,
                    message(right_kind, format!("{code}9"), "wrong-code"),
                );
                let matched =
                    message(right_kind, format!("<@机器人> {code}"), "new-openid").to_string();
                let split = matched.len() / 2;
                ws.write_all(&server_frame(0x01, &matched.as_bytes()[..split]))
                    .unwrap();
                ws.write_all(&server_frame(0x89, b"ping")).unwrap();
                assert_eq!(read_client_frame(&mut ws), (10, b"ping".to_vec()));
                ws.write_all(&server_frame(0x80, &matched.as_bytes()[split..]))
                    .unwrap();
                assert_eq!(read_client_frame(&mut ws).0, 8);
            });
            let cipher = Arc::new(MemorySecretCipher::default());
            let settings = QqSettings {
                api_base_url: format!("http://{address}"),
                auth_base_url: format!("http://{address}"),
                app_id: "fixture".into(),
                app_secret: Some(
                    ProtectedAppSecret::protect(cipher.as_ref(), "fixture-secret").unwrap(),
                ),
                request_timeout: Duration::from_secs(5),
                ..Default::default()
            };
            let client = Arc::new(QqClient::new(settings, cipher).unwrap());
            let binding = client.start_binding(kind).unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let awaiting = loop {
                let status = binding.status();
                if status.status != QqBindingStatus::Connecting {
                    break status;
                }
                assert!(
                    Instant::now() < deadline,
                    "gateway failed to leave connecting"
                );
                thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(awaiting.status, QqBindingStatus::Waiting, "{awaiting:?}");
            assert_eq!(awaiting.generation, 1);
            send_code.send(awaiting.code.unwrap()).unwrap();
            gateway.join().unwrap();
            let done = binding.status();
            assert_eq!(done.status, QqBindingStatus::Bound, "{done:?}");
            assert_eq!(done.openid.as_deref(), Some("new-openid"));
            assert_eq!(done.kind, kind);
        }
    }

    fn accept(listener: &TcpListener) -> (TcpStream, String) {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut headers = Vec::new();
        let mut byte = [0];
        while !headers.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            headers.push(byte[0]);
        }
        let headers = String::from_utf8(headers).unwrap();
        let declared_length = headers.to_ascii_lowercase().lines().find_map(|line| {
            line.strip_prefix("content-length:")
                .map(|n| n.trim().parse::<usize>().unwrap())
        });
        if let Some(length) = declared_length {
            stream.read_exact(&mut vec![0; length]).unwrap();
        }
        (stream, headers)
    }

    fn respond(stream: &mut TcpStream, body: Value) {
        let body = body.to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    }

    fn server_frame(flags: u8, data: &[u8]) -> Vec<u8> {
        let mut frame = vec![flags];
        if data.len() <= 125 {
            frame.push(data.len() as u8);
        } else {
            frame.push(126);
            frame.extend_from_slice(&(data.len() as u16).to_be_bytes());
        }
        frame.extend_from_slice(data);
        frame
    }

    fn send_event(stream: &mut TcpStream, data: Value) {
        stream
            .write_all(&server_frame(0x81, data.to_string().as_bytes()))
            .unwrap();
    }

    fn read_json_frame(stream: &mut TcpStream) -> Value {
        let (opcode, data) = read_client_frame(stream);
        assert_eq!(opcode, 1);
        serde_json::from_slice(&data).unwrap()
    }

    fn read_client_frame(stream: &mut TcpStream) -> (u8, Vec<u8>) {
        let mut header = [0; 2];
        stream.read_exact(&mut header).unwrap();
        assert_eq!(header[0] & 0xf0, 0x80);
        assert_eq!(header[1] & 0x80, 0x80);
        let length = match header[1] & 0x7f {
            126 => {
                let mut length = [0; 2];
                stream.read_exact(&mut length).unwrap();
                u16::from_be_bytes(length) as usize
            }
            length => length as usize,
        };
        let mut mask = [0; 4];
        stream.read_exact(&mut mask).unwrap();
        let mut data = vec![0; length];
        stream.read_exact(&mut data).unwrap();
        for (index, byte) in data.iter_mut().enumerate() {
            *byte ^= mask[index % mask.len()];
        }
        (header[0] & 0x0f, data)
    }
}
