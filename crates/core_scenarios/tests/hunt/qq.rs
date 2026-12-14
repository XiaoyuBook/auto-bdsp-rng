use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use bdsp_config_store::configs::ConfigStore;
use bdsp_core_gateway::{GatewayError, GatewayHostPorts, GatewayOptions, HeadlessHostPorts};
use notifier::{SecretCipher, TerminalEvent};
use serde_json::{Value, json};

use super::replay::WAIT;

struct LocalHost {
    endpoints: (String, String),
    toast: mpsc::Sender<TerminalEvent>,
    headless: HeadlessHostPorts,
}
impl GatewayHostPorts for LocalHost {
    fn write_clipboard(&self, text: &str) -> Result<(), GatewayError> {
        self.headless.write_clipboard(text)
    }
    fn save_path(&self, name: &str) -> Result<Option<PathBuf>, GatewayError> {
        self.headless.save_path(name)
    }
    fn toast(&self, event: &TerminalEvent) -> Result<(), GatewayError> {
        self.toast.send(event.clone()).unwrap();
        Ok(())
    }
    fn secret_cipher(&self) -> Arc<dyn SecretCipher> {
        self.headless.secret_cipher()
    }
    fn qq_endpoints(&self) -> Option<(String, String)> {
        Some(self.endpoints.clone())
    }
}

pub struct LocalQq {
    base: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    incoming: mpsc::Receiver<Request>,
}

pub struct Request {
    method: String,
    authorized: bool,
    pub path: String,
    pub body: Vec<u8>,
}
impl Request {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

impl LocalQq {
    pub fn new() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (messages, incoming) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let server_stop = stop.clone();
        let server_base = base.clone();
        let worker = thread::spawn(move || {
            while !server_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Windows 的 accept 可继承监听端的非阻塞模式。已连接套接字使用读写超时。
                        stream.set_nonblocking(false).unwrap();
                        stream.set_read_timeout(Some(WAIT)).unwrap();
                        stream.set_write_timeout(Some(WAIT)).unwrap();
                        let request = read_request(&mut stream);
                        // SPEC-16/19：回环端口的无凭据空 GET/HEAD 探测不属于通知协议。明确回 404，
                        // 不占用投递队列。所有业务请求仍严格核对方法、路径、顺序、正文与重复次数。
                        let answer = match (request.method.as_str(), request.path.as_str()) {
                            ("GET" | "HEAD", "/")
                                if !request.authorized && request.body.is_empty() =>
                            {
                                // 探测端可能在取状态前主动断开，不能连带关闭后面的通知连接。
                                let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                                continue;
                            }
                            ("POST", "/auth/app/getAppAccessToken") => {
                                json!({"access_token":"test-token","expires_in":"7200"})
                            }
                            ("POST", "/api/v2/users/player/upload_prepare") => {
                                json!({"upload_id":"scene","block_size":65536,"parts":[{"index":1,"presigned_url":format!("{server_base}/png") }]})
                            }
                            ("POST", "/api/v2/users/player/files") => {
                                json!({"file_info":"scene-png"})
                            }
                            ("PUT", "/png")
                            | (
                                "POST",
                                "/api/v2/users/player/messages"
                                | "/api/v2/users/player/upload_part_finish",
                            ) => json!({}),
                            (method, path) => panic!("收到意外端点 {method} {path}"),
                        };
                        let body = answer.to_string();
                        write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
                        if messages.send(request).is_err() {
                            return;
                        }
                    }
                    Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::park_timeout(Duration::from_millis(2))
                    }
                    Err(error) => panic!("测试 HTTP 监听失败 {error}"),
                }
            }
        });
        Self {
            base,
            stop,
            worker: Some(worker),
            incoming,
        }
    }

    pub fn configure(&self, options: &mut GatewayOptions, toast: mpsc::Sender<TerminalEvent>) {
        // 由真实配置仓库保存既有的绑定，AppSecret 仍使用公开命令交给生产密钥逻辑。
        let binding = json!({"appId":"fixture","userOpenid":"player"});
        ConfigStore::new(&options.config_dir)
            .save_notifications(true, binding.as_object().unwrap())
            .unwrap();
        options.host = Arc::new(LocalHost {
            endpoints: (
                format!("{}/auth/", self.base),
                format!("{}/api/", self.base),
            ),
            toast,
            headless: HeadlessHostPorts::default(),
        });
    }

    pub fn receive(&self, expected: &str) -> Request {
        let request = self
            .incoming
            .recv_timeout(WAIT)
            .unwrap_or_else(|_| panic!("未收到 HTTP {expected}"));
        assert_eq!(request.path, expected);
        request
    }

    pub fn assert_no_repeat(&self) {
        match self.incoming.recv_timeout(Duration::from_millis(250)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            other => panic!(
                "终态通知重复，或测试端点提前退出：{:?}",
                other.map(|r| r.path)
            ),
        }
    }
}

impl Drop for LocalQq {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.thread().unpark();
            let _ = worker.join();
        }
    }
}

fn read_request(stream: &mut TcpStream) -> Request {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut first = line.split_ascii_whitespace();
    let method = first.next().unwrap().to_owned();
    let path = first.next().unwrap().to_owned();
    let mut authorized = false;
    let mut len = 0;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert_ne!(n, 0, "HTTP 头意外结束");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            authorized |= name.eq_ignore_ascii_case("authorization");
            if name.eq_ignore_ascii_case("content-length") {
                len = value.trim().parse().unwrap();
            }
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    Request {
        method,
        path,
        body,
        authorized,
    }
}

#[test]
fn local_qq_rejects_root_probes_without_consuming_a_delivery() {
    // SPEC-16/19：本地测试端口还可能收到根路径探测。探测须得到 404，不能使回环服务退出、
    // 占用通知序号，也不能掩盖随后多发的消息或把错误的鉴权路径当成成功。
    let local = LocalQq::new();
    let send = |method: &str, path: &str| {
        let address = local.base.strip_prefix("http://").unwrap();
        let mut stream = TcpStream::connect(address).unwrap();
        stream.set_read_timeout(Some(WAIT)).unwrap();
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
        ).unwrap();
        // Windows 上读到状态行就断开会中止服务端仍在写入的响应，须按 Connection: close 读完。
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        response
    };
    for method in ["GET", "HEAD"] {
        let response = send(method, "/");
        assert!(response.starts_with("HTTP/1.1 404 "));
        assert!(response.ends_with("\r\n\r\n"));
        let path = "/auth/app/getAppAccessToken";
        let response = send("POST", path);
        assert!(response.starts_with("HTTP/1.1 200 "));
        assert_eq!(
            serde_json::from_str::<Value>(response.split_once("\r\n\r\n").unwrap().1).unwrap()["access_token"],
            "test-token"
        );
        local.receive(path);
    }
    local.assert_no_repeat();
}
