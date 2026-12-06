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
                        let answer = match request.path.as_str() {
                            "/auth/app/getAppAccessToken" => {
                                json!({"access_token":"test-token","expires_in":"7200"})
                            }
                            "/api/v2/users/player/upload_prepare" => {
                                json!({"upload_id":"scene","block_size":65536,"parts":[{"index":1,"presigned_url":format!("{server_base}/png") }]})
                            }
                            "/api/v2/users/player/files" => json!({"file_info":"scene-png"}),
                            "/png"
                            | "/api/v2/users/player/messages"
                            | "/api/v2/users/player/upload_part_finish" => json!({}),
                            other => panic!("收到意外端点 {other}"),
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
    let path = line.split_ascii_whitespace().nth(1).unwrap().to_owned();
    let mut len = 0;
    loop {
        line.clear();
        let n = reader.read_line(&mut line).unwrap();
        assert_ne!(n, 0, "HTTP 头意外结束");
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            len = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; len];
    reader.read_exact(&mut body).unwrap();
    Request { path, body }
}
