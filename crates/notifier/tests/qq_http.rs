use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use notifier::{
    DeliveryState, DispatchOutcome, DispatchReceipt, DispatchSettings, ImageFormat,
    MAX_IMAGE_BYTES, MemorySecretCipher, MemoryToastSink, NoopToastSink, NotificationDispatcher,
    NotificationError, NotificationImage, ProtectedAppSecret, QqClient, QqSettings, QqTarget,
    SecretCipher, TerminalEvent, TerminalStatus, ToastSink,
};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(5);
const TOKEN: &str = "/auth/app/getAppAccessToken";
const APP_SECRET: &str = "mock-test-credential";
const USER: &str = "/api/v2/users/user%2Fopen";
const GROUP: &str = "/api/v2/groups/group-open";
const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0,
    0, 1, 8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
    0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

struct Request {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Request {
    fn read(stream: &mut TcpStream) -> Self {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let mut start = line.split_whitespace();
        let method = start.next().unwrap().to_owned();
        let path = start.next().unwrap().to_owned();
        let mut headers = HashMap::new();
        loop {
            line.clear();
            let count = reader.read_line(&mut line).unwrap();
            assert!(count > 0, "headers ended prematurely");
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').unwrap();
            headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
        }
        let mut body = vec![
            0;
            headers
                .get("content-length")
                .map_or(0, |value| value.parse().unwrap())
        ];
        reader.read_exact(&mut body).unwrap();
        Self {
            method,
            path,
            headers,
            body,
        }
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn authorize(&self, path: &str, token: &str) {
        assert_eq!(self.method, "POST");
        assert_eq!(self.path, path);
        assert_eq!(
            self.headers.get("authorization").unwrap(),
            &format!("QQBot {token}")
        );
    }

    fn verify_credentials(&self) {
        assert_eq!(self.method, "POST");
        assert_eq!(self.path, TOKEN);
        assert!(!self.headers.contains_key("authorization"));
        assert_eq!(
            self.json(),
            json!({"appId":"mock-app","clientSecret":APP_SECRET})
        );
    }
}

fn respond(stream: &mut TcpStream, status: &str, body: Value) {
    let body = body.to_string();
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
}

fn server(
    count: usize,
    mut handler: impl FnMut(usize, Request, &mut TcpStream, &str) + Send + 'static,
) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let server_address = address.clone();
    let handle = thread::spawn(move || {
        for index in 0..count {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(WAIT)).unwrap();
            stream.set_write_timeout(Some(WAIT)).unwrap();
            let request = Request::read(&mut stream);
            handler(index, request, &mut stream, &server_address);
        }
    });
    (address, handle)
}

fn settings(base: &str, cipher: &dyn SecretCipher) -> QqSettings {
    let stored = ProtectedAppSecret::protect(cipher, APP_SECRET).unwrap();
    assert_ne!(stored.ciphertext(), APP_SECRET.as_bytes());
    QqSettings {
        auth_base_url: format!("{base}/auth/"),
        api_base_url: format!("{base}/api/"),
        app_id: "mock-app".into(),
        app_secret: Some(ProtectedAppSecret::from_ciphertext(
            stored.ciphertext().to_vec(),
        )),
        user_openid: "user/open".into(),
        group_openid: "group-open".into(),
        group_enabled: true,
        ..QqSettings::default()
    }
}

fn event(run_id: &str, status: TerminalStatus) -> TerminalEvent {
    TerminalEvent {
        run_id: run_id.into(),
        status,
        code: "fixture.stop".into(),
        title: "测试标题".into(),
        detail: "测试详情".into(),
    }
}

fn queued(outcome: DispatchOutcome) -> DispatchReceipt {
    match outcome {
        DispatchOutcome::Queued(receipt) => receipt,
        other => panic!("expected queued, got {other:?}"),
    }
}

fn failed<'a>(state: &'a DeliveryState, code: &str) -> &'a NotificationError {
    match state {
        DeliveryState::Failed(error) => {
            assert_eq!(error.code, code);
            error
        }
        other => panic!("expected {code}, got {other:?}"),
    }
}

#[derive(Default)]
struct CountingCipher {
    inner: MemorySecretCipher,
    protects: AtomicUsize,
    unprotects: AtomicUsize,
}

impl SecretCipher for CountingCipher {
    fn encrypt(&self, plaintext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        self.protects.fetch_add(1, Ordering::Relaxed);
        self.inner.encrypt(plaintext)
    }

    fn decrypt(&self, ciphertext: &[u8]) -> Result<Vec<u8>, NotificationError> {
        self.unprotects.fetch_add(1, Ordering::Relaxed);
        self.inner.decrypt(ciphertext)
    }
}

#[test]
fn dispatches_cached_png_to_both_enabled_targets_once() {
    let (base, mock) = server(17, |index, request, stream, base| {
        if index == 0 {
            request.verify_credentials();
            respond(
                stream,
                "200 OK",
                json!({"access_token":"token-one","expires_in":"7200"}),
            );
            return;
        }
        let path = if index <= 8 { USER } else { GROUP };
        let upload_id = if path == USER {
            "upload-private"
        } else {
            "upload-group"
        };
        let slot = (index - 1) % 8;
        let split = 40;
        match slot {
            0 => {
                request.authorize(&format!("{path}/messages"), "token-one");
                assert_eq!(
                    request.json(),
                    json!({"msg_type":0,"content":"测试标题\n测试详情"})
                );
                respond(stream, "200 OK", json!({}));
            }
            1 => {
                request.authorize(&format!("{path}/upload_prepare"), "token-one");
                let body = request.json();
                assert_eq!(body["file_type"], 1);
                assert_eq!(body["file_size"], PNG.len().to_string());
                assert_eq!(body["file_name"], "notification.png");
                assert_eq!(body["md5"].as_str().unwrap().len(), 32);
                assert_eq!(body["sha1"].as_str().unwrap().len(), 40);
                assert_eq!(body["md5_10m"], body["md5"]);
                respond(
                    stream,
                    "200 OK",
                    json!({"upload_id":upload_id,"block_size":split.to_string(),"parts":[
                        {"index":"2","presigned_url":format!("{base}/upload/{upload_id}/2?signature=mock")},
                        {"index":1,"presigned_url":format!("{base}/upload/{upload_id}/1?signature=mock")}
                    ]}),
                );
            }
            2 | 4 => {
                let part = slot / 2;
                assert_eq!(request.method, "PUT");
                assert_eq!(
                    request.path,
                    format!("/upload/{upload_id}/{part}?signature=mock")
                );
                assert!(!request.headers.contains_key("authorization"));
                assert_eq!(request.headers["content-type"], "application/octet-stream");
                assert_eq!(
                    request.body,
                    if part == 1 {
                        &PNG[..split]
                    } else {
                        &PNG[split..]
                    }
                );
                respond(stream, "200 OK", json!({}));
            }
            3 | 5 => {
                let part = (slot - 1) / 2;
                request.authorize(&format!("{path}/upload_part_finish"), "token-one");
                let body = request.json();
                assert_eq!(body["upload_id"], upload_id);
                assert_eq!(body["part_index"], part);
                let len = if part == 1 { split } else { PNG.len() - split };
                assert_eq!(body["block_size"], len.to_string());
                assert_eq!(body["md5"].as_str().unwrap().len(), 32);
                respond(stream, "200 OK", json!({}));
            }
            6 => {
                request.authorize(&format!("{path}/files"), "token-one");
                assert_eq!(request.json(), json!({"file_type":1,"upload_id":upload_id}));
                respond(
                    stream,
                    "200 OK",
                    json!({"file_info":format!("media-{upload_id}")}),
                );
            }
            7 => {
                request.authorize(&format!("{path}/messages"), "token-one");
                assert_eq!(
                    request.json(),
                    json!({"msg_type":7,"media":{"file_info":format!("media-{upload_id}")}})
                );
                respond(stream, "200 OK", json!({}));
            }
            _ => unreachable!(),
        }
    });
    let cipher = Arc::new(CountingCipher::default());
    let qq = Arc::new(QqClient::new(settings(&base, cipher.as_ref()), cipher.clone()).unwrap());
    qq.test_connection().unwrap();
    let toast = Arc::new(MemoryToastSink::default());
    let dispatcher =
        NotificationDispatcher::new(DispatchSettings::default(), Some(toast.clone()), Some(qq))
            .unwrap();
    let terminal = event("single-run", TerminalStatus::ProtectedStop);
    let receipt = queued(dispatcher.dispatch(
        terminal.clone(),
        Some(NotificationImage::new(ImageFormat::Png, PNG)),
    ));
    assert!(matches!(
        dispatcher.dispatch(event("single-run", TerminalStatus::Completed), None),
        DispatchOutcome::Duplicate
    ));
    let report = receipt.wait(WAIT).unwrap();
    assert_eq!(report.status, TerminalStatus::ProtectedStop);
    assert_eq!(report.toast, DeliveryState::Sent);
    assert!(report.qq_error.is_none());
    assert_eq!(
        report
            .qq_targets
            .iter()
            .map(|item| item.target)
            .collect::<Vec<_>>(),
        [QqTarget::User, QqTarget::Group]
    );
    for target in &report.qq_targets {
        assert_eq!(target.text, DeliveryState::Sent);
        assert_eq!(target.image, DeliveryState::Sent);
    }
    assert_eq!(dispatcher.recent_reports(), [report]);
    assert_eq!(toast.events(), [terminal]);
    assert_eq!(cipher.protects.load(Ordering::Relaxed), 1);
    assert_eq!(cipher.unprotects.load(Ordering::Relaxed), 1);
    mock.join().unwrap();
}

#[test]
fn remote_failures_record_500_and_timeout_without_touching_terminal_state() {
    let (started, ready) = mpsc::sync_channel(1);
    let (release, unblock) = mpsc::sync_channel(1);
    let (base, mock) = server(3, move |index, request, stream, _| match index {
        0 => {
            request.verify_credentials();
            respond(
                stream,
                "200 OK",
                json!({"access_token":"token-one","expires_in":7200}),
            );
        }
        1 => {
            request.authorize(&format!("{USER}/messages"), "token-one");
            respond(stream, "500 Server Error", json!({"echo":APP_SECRET}));
        }
        2 => {
            request.authorize(&format!("{GROUP}/messages"), "token-one");
            started.send(()).unwrap();
            unblock.recv_timeout(WAIT).unwrap();
        }
        _ => unreachable!(),
    });
    let cipher = Arc::new(MemorySecretCipher::default());
    let mut options = settings(&base, cipher.as_ref());
    options.request_timeout = Duration::from_millis(400);
    let client = Arc::new(QqClient::new(options, cipher).unwrap());
    let toast = Arc::new(MemoryToastSink::default());
    let dispatcher = NotificationDispatcher::new(
        DispatchSettings::default(),
        Some(toast.clone()),
        Some(client),
    )
    .unwrap();
    let terminal = event("already-committed", TerminalStatus::Completed);
    let pending = queued(dispatcher.dispatch(terminal.clone(), None));
    ready.recv_timeout(WAIT).unwrap();
    assert_eq!(toast.events().as_slice(), std::slice::from_ref(&terminal));
    let report = pending.wait(WAIT).unwrap();
    release.send(()).unwrap();
    assert_eq!(report.status, TerminalStatus::Completed);
    assert_eq!(report.toast, DeliveryState::Sent);
    let error = failed(&report.qq_targets[0].text, "qq_http_status");
    assert!(error.message.contains("500"));
    assert!(!error.message.contains(APP_SECRET));
    failed(&report.qq_targets[1].text, "qq_timeout");
    assert_eq!(dispatcher.recent_reports(), [report]);
    assert!(matches!(
        dispatcher.dispatch(terminal, None),
        DispatchOutcome::Duplicate
    ));
    mock.join().unwrap();
}

#[test]
fn refreshes_tokens_and_does_not_replay_rejected_messages() {
    let (base, mock) = server(5, |index, request, stream, _| match index {
        0 => {
            request.verify_credentials();
            respond(
                stream,
                "200 OK",
                json!({"access_token":"expires-now","expires_in":0}),
            );
        }
        1 => {
            request.verify_credentials();
            respond(
                stream,
                "200 OK",
                json!({"access_token":"expired-remotely","expires_in":7200}),
            );
        }
        2 => {
            request.authorize(&format!("{USER}/messages"), "expired-remotely");
            respond(
                stream,
                "401 Unauthorized",
                json!({"echo":"expired-remotely"}),
            );
        }
        3 => {
            request.verify_credentials();
            respond(
                stream,
                "200 OK",
                json!({"access_token":"refreshed","expires_in":7200}),
            );
        }
        4 => {
            request.authorize(&format!("{USER}/messages"), "refreshed");
            respond(stream, "200 OK", json!({}));
        }
        _ => unreachable!(),
    });
    let cipher = Arc::new(MemorySecretCipher::default());
    let mut options = settings(&base, cipher.as_ref());
    options.group_enabled = false;
    let client = Arc::new(QqClient::new(options, cipher).unwrap());
    client.test_connection().unwrap();
    let dispatcher =
        NotificationDispatcher::new(DispatchSettings::default(), None, Some(client)).unwrap();
    let first = queued(dispatcher.dispatch(event("run-auth-1", TerminalStatus::Failed), None))
        .wait(WAIT)
        .unwrap();
    assert_eq!(first.qq_targets.len(), 1);
    failed(&first.qq_targets[0].text, "qq_auth_failed");
    let second = queued(dispatcher.dispatch(event("run-auth-2", TerminalStatus::Custom), None))
        .wait(WAIT)
        .unwrap();
    assert_eq!(second.qq_targets.len(), 1);
    assert_eq!(second.qq_targets[0].text, DeliveryState::Sent);
    failed(&second.qq_targets[0].image, "qq_image_missing");
    mock.join().unwrap();
}

#[test]
fn image_test_reports_partial_success_and_other_target_still_sends() {
    let (base, mock) = server(2, |index, request, stream, _| {
        if index == 0 {
            request.verify_credentials();
            respond(
                stream,
                "200 OK",
                json!({"access_token":"test-mode","expires_in":7200}),
            );
        } else {
            request.authorize(&format!("{GROUP}/messages"), "test-mode");
            assert_eq!(request.json(), json!({"msg_type":0,"content":"手动测试"}));
            respond(stream, "200 OK", json!({}));
        }
    });
    let cipher = Arc::new(MemorySecretCipher::default());
    let mut options = settings(&base, cipher.as_ref());
    options.user_openid.clear();
    options.attach_image = false;
    let client = QqClient::new(options, cipher).unwrap();
    let image = NotificationImage::new(ImageFormat::Jpeg, vec![0; MAX_IMAGE_BYTES + 1]);
    let reports = client.send_test_message("手动测试", &image).unwrap();
    failed(&reports[0].text, "qq_target_missing");
    assert_eq!(reports[1].text, DeliveryState::Sent);
    failed(&reports[1].image, "qq_image_too_large");
    mock.join().unwrap();
}

struct BlockingToast {
    entered: mpsc::SyncSender<()>,
    release: std::sync::Mutex<mpsc::Receiver<()>>,
}

impl ToastSink for BlockingToast {
    fn show(&self, _: &TerminalEvent) -> Result<(), NotificationError> {
        if self.entered.try_send(()).is_ok() {
            self.release.lock().unwrap().recv_timeout(WAIT).unwrap();
        }
        Ok(())
    }
}

#[test]
fn full_queue_does_not_wait_and_unadmitted_run_can_be_retried() {
    let (entered, waiting) = mpsc::sync_channel(1);
    let (release, unblock) = mpsc::sync_channel(1);
    let toast = Arc::new(BlockingToast {
        entered,
        release: std::sync::Mutex::new(unblock),
    });
    let dispatch = NotificationDispatcher::new(
        DispatchSettings {
            queue_capacity: 1,
            ..DispatchSettings::default()
        },
        Some(toast),
        None,
    )
    .unwrap();
    let first = queued(dispatch.dispatch(event("busy", TerminalStatus::Completed), None));
    waiting.recv_timeout(WAIT).unwrap();
    let second = queued(dispatch.dispatch(event("queued", TerminalStatus::Completed), None));
    let retry = event("retry", TerminalStatus::Completed);
    assert!(matches!(
        dispatch.dispatch(retry.clone(), None),
        DispatchOutcome::QueueFull
    ));
    release.send(()).unwrap();
    waiting.recv_timeout(WAIT).unwrap();
    release.send(()).unwrap();
    first.wait(WAIT).unwrap();
    second.wait(WAIT).unwrap();
    let receipt = queued(dispatch.dispatch(retry, None));
    waiting.recv_timeout(WAIT).unwrap();
    release.send(()).unwrap();
    receipt.wait(WAIT).unwrap();
}

#[test]
fn concurrent_run_is_admitted_once_and_stopped_is_configurable() {
    let dispatcher = Arc::new(
        NotificationDispatcher::new(
            DispatchSettings::default(),
            Some(Arc::new(NoopToastSink)),
            None,
        )
        .unwrap(),
    );
    assert!(matches!(
        dispatcher.dispatch(event("stopped", TerminalStatus::Stopped), None),
        DispatchOutcome::Filtered
    ));
    let barrier = Arc::new(Barrier::new(8));
    let handles = (0..8)
        .map(|_| {
            let barrier = barrier.clone();
            let dispatcher = dispatcher.clone();
            thread::spawn(move || {
                barrier.wait();
                dispatcher.dispatch(event("racing", TerminalStatus::Custom), None)
            })
        })
        .collect::<Vec<_>>();
    let mut admitted = 0;
    for handle in handles {
        match handle.join().unwrap() {
            DispatchOutcome::Queued(receipt) => {
                receipt.wait(WAIT).unwrap();
                admitted += 1;
            }
            DispatchOutcome::Duplicate => {}
            other => panic!("unexpected outcome: {other:?}"),
        }
    }
    assert_eq!(admitted, 1);
    let dispatcher = NotificationDispatcher::new(
        DispatchSettings {
            on_stopped: true,
            ..DispatchSettings::default()
        },
        Some(Arc::new(NoopToastSink)),
        None,
    )
    .unwrap();
    let report = queued(dispatcher.dispatch(event("stopped", TerminalStatus::Stopped), None))
        .wait(WAIT)
        .unwrap();
    assert_eq!(report.status, TerminalStatus::Stopped);
}

#[test]
fn missing_targets_and_cipher_scope_errors_are_reported_without_network() {
    let (base, mock) = server(0, |_, _, _, _| unreachable!());
    mock.join().unwrap();
    let cipher = Arc::new(MemorySecretCipher::default());
    let mut options = settings(&base, cipher.as_ref());
    options.user_enabled = false;
    options.group_enabled = false;
    let client = Arc::new(QqClient::new(options, Arc::new(MemorySecretCipher::default())).unwrap());
    assert_eq!(
        client.test_connection().unwrap_err().code,
        "qq_secret_unprotect"
    );
    let dispatcher =
        NotificationDispatcher::new(DispatchSettings::default(), None, Some(client)).unwrap();
    let report = queued(dispatcher.dispatch(event("no-target", TerminalStatus::Completed), None))
        .wait(WAIT)
        .unwrap();
    assert_eq!(report.qq_error.unwrap().code, "qq_no_target");
}

#[test]
fn every_enabled_recipient_is_attempted_even_if_another_target_fails() {
    let paths = [USER, GROUP, "/api/v2/groups/second", "/api/v2/groups/third"];
    // 枚举单个失败的位置：私聊失败和中间群失败均不影响后续目标。
    for failing_index in 0..paths.len() {
        let (base, worker) = server(paths.len() + 1, move |index, request, stream, _| {
            if index == 0 {
                request.verify_credentials();
                respond(
                    stream,
                    "200 OK",
                    json!({"access_token":"token","expires_in":600}),
                );
                return;
            }
            let target = index - 1;
            request.authorize(&format!("{}/messages", paths[target]), "token");
            assert_eq!(request.json(), json!({"msg_type":0,"content":"任务已停止"}));
            let status = if target == failing_index {
                "500 Internal Server Error"
            } else {
                "200 OK"
            };
            respond(stream, status, json!({}));
        });
        let cipher = Arc::new(MemorySecretCipher::default());
        let settings = QqSettings {
            group_openids: vec![" group-open ".into(), "second".into(), "third".into()],
            attach_image: false,
            ..settings(&base, cipher.as_ref())
        };
        let client = QqClient::new(settings, cipher).unwrap();
        let reports = client.send_notification("任务已停止", None).unwrap();
        assert_eq!(reports.len(), paths.len());
        for (index, report) in reports.iter().enumerate() {
            assert_eq!(
                report.target,
                if index == 0 {
                    QqTarget::User
                } else {
                    QqTarget::Group
                }
            );
            if index == failing_index {
                failed(&report.text, "qq_http_status");
            } else {
                assert_eq!(report.text, DeliveryState::Sent);
            }
            assert_eq!(report.image, DeliveryState::NotAttempted);
        }
        worker.join().unwrap();
    }
}
