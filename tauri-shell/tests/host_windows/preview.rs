use std::{
    sync::{Arc, Barrier, Mutex},
    thread,
    time::Duration,
};

use bdsp_config_store::{
    Rect,
    seed_config::{PixelFormat as SeedPixelFormat, SeedStore, SourceFrame},
};
use tauri::http::{Method, Request, Response, StatusCode, header};
use tauri_shell::host::protocol::ProtocolState;
use video_hub::{FrameHub, PinnedFrames, PixelFormat, PlaneLayout, RawFrame, VideoError};
use vision_ops::pixel::decode_image;

const WINDOWS: &str = "http://bdsp-preview.localhost";
const NATIVE: &str = "bdsp-preview://localhost";

fn fixture() -> (ProtocolState, Arc<Mutex<SeedStore>>) {
    let store = Arc::new(Mutex::new(SeedStore::new("unused", None)));
    (ProtocolState::empty(store.clone()).unwrap(), store)
}

fn publish(state: &ProtocolState, frame_id: u64, frame_seq: u64) -> Arc<RawFrame> {
    let hub = state.capture().lock().unwrap().hub();
    let frame = Arc::new(RawFrame {
        source_id: "capture-card".into(),
        frame_id,
        frame_seq,
        video_generation: hub.generation(),
        captured_at_ms: 0,
        width: 2,
        height: 2,
        pixel_format: PixelFormat::Bgra8,
        planes: vec![PlaneLayout {
            offset: 1,
            stride: 10,
        }],
        bytes: Arc::new(vec![
            99, 30, 20, 10, 255, 60, 50, 40, 255, 99, 99, 90, 80, 70, 255, 120, 110, 100, 255,
        ]),
    });
    hub.publish(frame.clone()).unwrap();
    frame
}

fn get(state: &ProtocolState, url: String) -> Response<Vec<u8>> {
    state.respond(&Request::get(url).body(()).unwrap())
}

fn assert_image_headers(response: &Response<Vec<u8>>, mime: &str, frame: &RawFrame) {
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
    assert_eq!(
        response.headers()["x-frame-seq"],
        frame.frame_seq.to_string()
    );
    assert_eq!(
        response.headers()["x-stream-gen"],
        frame.video_generation.to_string()
    );
}

fn assert_expired(response: Response<Vec<u8>>) {
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(response.body(), b"FRAME_EXPIRED");
}

#[test]
fn live_windows_share_one_encode_and_idle_requests_skip_images() {
    let (state, _) = fixture();
    let empty = get(&state, format!("{WINDOWS}/live/1"));
    assert_eq!(empty.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(empty.body(), b"NO_FRAMES");

    let seq = u64::MAX - 1;
    let frame = publish(&state, 1, seq);
    thread::sleep(Duration::from_millis(100));
    assert_eq!(state.capture().lock().unwrap().preview_encodes(), 0);

    // 两个窗口同时请求首帧，只安排一次编码。最后一位读者离开后仍可复用 JPEG。
    let barrier = Barrier::new(2);
    thread::scope(|scope| {
        let load = || {
            barrier.wait();
            get(&state, format!("{WINDOWS}/live/1"))
        };
        let second = scope.spawn(load);
        let first = load();
        let second = second.join().unwrap();
        assert_image_headers(&first, "image/jpeg", &frame);
        assert_image_headers(&second, "image/jpeg", &frame);
        assert_eq!(first.body(), second.body());
    });
    for url in [
        format!("{WINDOWS}/live/1?v=cache-bust"),
        format!("{NATIVE}/live/1"),
        "bdsp-preview://live/1".to_owned(),
    ] {
        let response = get(&state, url);
        assert_image_headers(&response, "image/jpeg", &frame);
        assert!(response.body().starts_with(&[0xff, 0xd8]));
        let decoded = decode_image(response.body()).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
    }
    let counters = || state.capture().lock().unwrap().preview_encodes();
    assert_eq!(counters(), 1);
    let unchanged = get(&state, format!("{WINDOWS}/live/1?v=2&after={seq}"));
    assert_eq!(unchanged.status(), StatusCode::NO_CONTENT);
    assert_eq!(unchanged.headers()[header::CACHE_CONTROL], "no-store");
    assert!(unchanged.body().is_empty());
    let next = publish(&state, 2, u64::MAX);
    thread::sleep(Duration::from_millis(160));
    assert_eq!(counters(), 1);
    let delivered = get(&state, format!("{WINDOWS}/live/1?after={seq}"));
    assert_image_headers(&delivered, "image/jpeg", &next);
    assert_eq!(counters(), 2);

    let hub = state.capture().lock().unwrap().hub();
    hub.advance_generation();
    assert_expired(get(&state, format!("{WINDOWS}/live/1?after={seq}")));
    let waiting = get(&state, format!("{WINDOWS}/live/2"));
    assert_eq!(waiting.body(), b"NO_FRAMES");
    let replacement = publish(&state, 2, u64::MAX);
    assert_image_headers(
        &get(&state, format!("{WINDOWS}/live/2")),
        "image/jpeg",
        &replacement,
    );
    assert_eq!(counters(), 3);
}

#[test]
fn preview_frame_and_pin_are_exact_and_invalidated_by_generation() {
    let (state, _) = fixture();
    let hub = state.capture().lock().unwrap().hub();
    let original = publish(&state, 7, 19);
    let key = hub.pin_latest(original.key()).unwrap();
    let latest = publish(&state, 8, 20);
    let still = get(&state, format!("{NATIVE}/frame/1/8"));
    assert_image_headers(&still, "image/jpeg", &latest);
    assert!(still.body().starts_with(&[0xff, 0xd8]));
    assert_image_headers(
        &get(&state, format!("{WINDOWS}/frame/1/7")),
        "image/jpeg",
        &original,
    );
    assert_expired(get(&state, format!("{WINDOWS}/frame/1/9")));
    assert_expired(get(&state, format!("{WINDOWS}/pinned/1/8")));

    let pinned = get(&state, format!("{WINDOWS}/pinned/1/7"));
    assert_image_headers(&pinned, "image/png", &original);
    let decoded = decode_image(pinned.body()).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (2, 2));
    assert_eq!(
        decoded.bytes(),
        [
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255
        ]
    );
    assert_eq!(state.capture().lock().unwrap().preview_encodes(), 0);

    hub.release(key);
    assert_expired(get(&state, format!("{WINDOWS}/pinned/1/7")));
    assert_expired(get(&state, format!("{WINDOWS}/frame/1/7")));
    hub.advance_generation();
    let replacement = publish(&state, 8, 1);
    assert_expired(get(&state, format!("{WINDOWS}/live/1")));
    assert_expired(get(&state, format!("{WINDOWS}/frame/1/8")));
    assert_image_headers(
        &get(&state, format!("{WINDOWS}/frame/2/8")),
        "image/jpeg",
        &replacement,
    );
}

#[test]
fn scaled_live_and_full_size_stills_refer_to_the_same_original() {
    let (state, _) = fixture();
    let hub = state.capture().lock().unwrap().hub();
    let frame = Arc::new(RawFrame {
        source_id: "wide-test".into(),
        frame_id: 7,
        frame_seq: 19,
        video_generation: hub.generation(),
        captured_at_ms: 0,
        width: 1920,
        height: 12,
        pixel_format: PixelFormat::Gray8,
        planes: vec![PlaneLayout {
            offset: 0,
            stride: 1920,
        }],
        bytes: vec![80; 1920 * 12].into(),
    });
    hub.publish(frame.clone()).unwrap();
    hub.pin(frame.clone()).unwrap();
    for (url, mime, size) in [
        ("live/1", "image/jpeg", (1280, 8)),
        ("frame/1/7", "image/jpeg", (1920, 12)),
        ("pinned/1/7", "image/png", (1920, 12)),
    ] {
        let response = get(&state, format!("{WINDOWS}/{url}"));
        assert_image_headers(&response, mime, &frame);
        assert_eq!(response.headers()["x-frame-key"], "7");
        if url.starts_with("live/") {
            assert_eq!(response.headers()["x-source-width"], "1920");
            assert_eq!(response.headers()["x-source-height"], "12");
        }
        let image = decode_image(response.body()).unwrap();
        assert_eq!((image.width(), image.height()), size);
    }
}

#[test]
fn preview_draft_reads_pool_bytes_only_for_bound_generation() {
    let (state, store) = fixture();
    let frame = publish(&state, 1, 17);
    let frame_source = SourceFrame {
        frame_id: frame.frame_id,
        source_id: "1",
        width: 2,
        height: 2,
        stride: 6,
        format: SeedPixelFormat::Rgb24,
        pixels: &[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120],
    };
    let rect = Rect {
        x: 0,
        y: 0,
        w: 2,
        h: 2,
    };
    let draft = store
        .lock()
        .unwrap()
        .capture_template("config_preview.json", &frame_source, rect)
        .unwrap();
    let url = format!("{WINDOWS}/draft/{}", draft.draft_id);
    assert_expired(get(&state, url.clone()));
    state.bind_draft(&draft, &frame).unwrap();
    let response = get(&state, url.clone());
    assert_image_headers(&response, "image/png", &frame);
    assert_eq!(
        response.body(),
        store.lock().unwrap().drafts().png(&draft.draft_id).unwrap()
    );

    let replacement = store
        .lock()
        .unwrap()
        .capture_template("config_other.json", &frame_source, rect)
        .unwrap();
    assert_expired(get(&state, url));
    state.bind_draft(&replacement, &frame).unwrap();
    let hub = state.capture().lock().unwrap().hub();
    hub.advance_generation();
    assert_expired(get(
        &state,
        format!("{NATIVE}/draft/{}", replacement.draft_id),
    ));
    assert_eq!(
        state.bind_draft(&replacement, &frame),
        Err(VideoError::FrameExpired)
    );
}

#[test]
fn preview_rejects_unknown_urls_and_limits_cors() {
    let (state, _) = fixture();
    publish(&state, 1, 1);
    for url in [
        "http://bdsp-preview.localhost.invalid/live/1",
        "http://user@bdsp-preview.localhost/live/1",
        "http://bdsp-preview.localhost:8080/live/1",
        "bdsp-preview://example/live/1",
        "bdsp-preview://localhost/live/1/",
        "bdsp-preview://localhost/live/%31",
        "bdsp-preview://localhost/live/1?after=",
        "bdsp-preview://localhost/live/1?after=+1",
        "bdsp-preview://localhost/live/1?after=1&after=2",
        "bdsp-preview://localhost/live/1?after=18446744073709551616",
        "bdsp-preview://localhost/frame/1/18446744073709551616",
    ] {
        let response = get(&state, url.to_owned());
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{url}");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let request = Request::builder()
        .uri(format!("{WINDOWS}/live/1"))
        .method(Method::POST)
        .body(())
        .unwrap();
    let response = state.respond(&request);
    assert_eq!(response.status(), StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(response.headers()[header::ALLOW], "GET");
    assert_eq!(state.capture().lock().unwrap().preview_encodes(), 0);

    let cors = |origin| {
        state.respond(
            &Request::get(format!("{WINDOWS}/frame/1/1"))
                .header(header::ORIGIN, origin)
                .body(())
                .unwrap(),
        )
    };
    let allowed = cors("http://tauri.localhost");
    assert_eq!(
        allowed.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        "http://tauri.localhost"
    );
    assert_eq!(
        allowed.headers()[header::ACCESS_CONTROL_EXPOSE_HEADERS],
        "X-Frame-Key, X-Frame-Seq, X-Stream-Gen, X-Source-Width, X-Source-Height"
    );
    assert!(
        !cors("https://example.invalid")
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN)
    );
}
