use axum::Json;
use axum::Router;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::post;
use futures_util::{SinkExt, StreamExt};
use openskydive_server::build_router;
use openskydive_server::engines::{MockFastEngine, UpstreamVlmProxyEngine, create_engine};
use openskydive_server::zdr::{ZdrServerLedger, scrub_vec};
use reqwest::Client;
use serde_json::Value;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_test_server(engine: Arc<dyn openskydive_server::engines::InferenceEngine>) -> (String, Arc<ZdrServerLedger>) {
    let ledger = ZdrServerLedger::new();
    let app = build_router(engine, ledger.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, ledger)
}

#[tokio::test]
async fn zdr_headers_and_attestation_work() {
    let (addr, _ledger) = spawn_test_server(Arc::new(MockFastEngine)).await;
    let resp = Client::new()
        .get(format!("http://{addr}/zdr/attest"))
        .send()
        .await
        .unwrap();

    assert_eq!(resp.status(), 200);
    assert_eq!(resp.headers().get("x-zdr-mode").unwrap(), "strict");
    assert_eq!(resp.headers().get("x-disk-writes").unwrap(), "0");

    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["policy"], "strict-zero-data-retention");
    assert_eq!(body["store"], false);
    assert_eq!(body["disk_persistence"], false);
    assert_eq!(body["ram_scrubbing"], true);
}

#[tokio::test]
async fn binary_ws_streams_sap_recovers_from_malformed_and_scrubs_ram() {
    let (addr, ledger) = spawn_test_server(Arc::new(MockFastEngine)).await;
    let (mut ws, resp) = connect_async(format!("ws://{addr}/ws/v1/stream"))
        .await
        .unwrap();
    assert_eq!(resp.headers().get("x-zdr-mode").unwrap(), "strict");

    let attest_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let attest: Value = serde_json::from_str(&attest_txt).unwrap();
    assert_eq!(attest["type"], "zdr_attest");
    assert_eq!(attest["zero_data_retention"], true);
    assert_eq!(attest["disk_writes"], false);

    // Malformed truncated frame should return error without dropping connection
    ws.send(Message::Binary(vec![1, 2].into())).await.unwrap();
    let err_txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
    let err: Value = serde_json::from_str(&err_txt).unwrap();
    assert_eq!(err["type"], "error");

    // Valid multi-turn binary frames
    let fake_jpeg = b"\xff\xd8\xff\xe0MOCKJPEG\xff\xd9";
    for step in [1usize, 2, 3] {
        let header = serde_json::to_vec(&serde_json::json!({
            "session_id": "rust-ws-test",
            "model": "mock",
            "system_prompt": "sys",
            "instruction": "Open GitHub",
            "meta": { "step": step, "screen_width": 1920, "screen_height": 1080 },
            "max_tokens": 64,
            "temperature": 0.0
        }))
        .unwrap();
        let mut pkt = Vec::with_capacity(4 + header.len() + fake_jpeg.len());
        pkt.extend_from_slice(&(header.len() as u32).to_le_bytes());
        pkt.extend_from_slice(&header);
        pkt.extend_from_slice(fake_jpeg);
        ws.send(Message::Binary(pkt.into())).await.unwrap();

        let mut chunks = String::new();
        loop {
            let txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
            let v: Value = serde_json::from_str(&txt).unwrap();
            if v["type"] == "delta" {
                chunks.push_str(v["text"].as_str().unwrap());
            } else if v["type"] == "done" {
                assert_eq!(v["zero_data_retention"], true);
                break;
            }
        }
        assert!(!chunks.is_empty());
    }

    let snap = ledger.snapshot();
    assert_eq!(snap.disk_writes, 0);
    assert_eq!(snap.ws_frames_processed, 4);
    assert!(snap.bytes_scrubbed > 0);
}

#[tokio::test]
async fn upstream_proxy_enforces_store_false_cache_prompt_and_streams_sse() {
    let seen_payload = Arc::new(Mutex::new(None::<Value>));
    let seen_headers = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let sp = seen_payload.clone();
    let sh = seen_headers.clone();

    let mock_upstream = Router::new().route(
        "/v1/chat/completions",
        post(move |headers: HeaderMap, Json(body): Json<Value>| {
            let sp = sp.clone();
            let sh = sh.clone();
            async move {
                *sp.lock().await = Some(body);
                let mut hvec = Vec::new();
                for (k, v) in headers.iter() {
                    if let Ok(s) = v.to_str() {
                        hvec.push((k.as_str().to_ascii_lowercase(), s.to_string()));
                    }
                }
                *sh.lock().await = hvec;
                let sse = concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"c 310 420; \"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"t \\\"rust-ok\\\"\"}}]}\n\n",
                    "data: [DONE]\n\n"
                );
                let mut resp = Response::new(axum::body::Body::from(sse));
                resp.headers_mut().insert(
                    "content-type",
                    axum::http::HeaderValue::from_static("text/event-stream"),
                );
                resp
            }
        }),
    );

    let up_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let up_addr = up_listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let _ = axum::serve(up_listener, mock_upstream).await;
    });

    let proxy = Arc::new(
        UpstreamVlmProxyEngine::new(format!("http://{up_addr}"), "OPENSKYDIVE_UPSTREAM_API_KEY")
            .unwrap(),
    );
    let (addr, _) = spawn_test_server(proxy).await;

    let (mut ws, _) = connect_async(format!("ws://{addr}/ws/v1/stream"))
        .await
        .unwrap();
    let _ = ws.next().await; // zdr_attest

    let header = serde_json::to_vec(&serde_json::json!({
        "session_id": "proxy-e2e",
        "model": "ByteDance-Seed/UI-TARS-1.5-7B",
        "system_prompt": "STATIC_KV_PROMPT",
        "instruction": "Type rust-ok",
        "steering": "Focus center",
        "history": ["c 10 10"],
        "meta": { "step": 1, "screen_width": 1920, "screen_height": 1080 },
    }))
    .unwrap();
    let fake_jpeg = b"\xff\xd8\xff\xd9";
    let mut pkt = Vec::with_capacity(4 + header.len() + fake_jpeg.len());
    pkt.extend_from_slice(&(header.len() as u32).to_le_bytes());
    pkt.extend_from_slice(&header);
    pkt.extend_from_slice(fake_jpeg);
    ws.send(Message::Binary(pkt.into())).await.unwrap();

    let mut out = String::new();
    loop {
        let txt = ws.next().await.unwrap().unwrap().into_text().unwrap();
        let v: Value = serde_json::from_str(&txt).unwrap();
        if v["type"] == "delta" {
            out.push_str(v["text"].as_str().unwrap());
        } else if v["type"] == "done" {
            break;
        }
    }
    assert_eq!(out, r#"c 310 420; t "rust-ok""#);

    let sent = seen_payload.lock().await.clone().unwrap();
    assert_eq!(sent["store"], false);
    assert_eq!(sent["cache_prompt"], true);
    assert_eq!(sent["messages"][0]["content"], "STATIC_KV_PROMPT");

    let hdrs = seen_headers.lock().await;
    assert!(hdrs.iter().any(|(k, v)| k == "x-zdr-policy" && v == "strict"));
}

#[test]
fn scrub_vec_and_engine_factory_work() {
    let mut buf = b"secret-frame-bytes".to_vec();
    let n = scrub_vec(&mut buf);
    assert!(n >= 18);
    assert!(buf.iter().all(|&b| b == 0));

    assert_eq!(create_engine("mock_fast", None).unwrap().name(), "mock_fast");
    assert_eq!(
        create_engine("llamacpp", Some("http://127.0.0.1:8080"))
            .unwrap()
            .name(),
        "upstream_proxy"
    );
    assert!(create_engine("invalid_engine", None).is_err());
}
