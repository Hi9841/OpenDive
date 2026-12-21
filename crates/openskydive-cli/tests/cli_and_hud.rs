use futures_util::{SinkExt, StreamExt};
use openskydive_cli::hud::spawn_hud_server;
use openskydive_core::capture::SyntheticCapturer;
use openskydive_core::inference::MockFastBackend;
use openskydive_core::zdr::{EphemeralText, ZdrAuditLedger};
use openskydive_core::{AgentOrchestrator, AppConfig, ExecutionMode};
use std::process::Command;
use std::sync::Arc;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test]
async fn hud_server_serves_html_zdr_json_and_live_ws_cursor_and_controls() {
    let mut cfg = AppConfig::default();
    cfg.general.mode = ExecutionMode::DryRun;
    cfg.general.max_steps = 4;
    cfg.general.show_cursor_overlay = true;

    let ledger = ZdrAuditLedger::new();
    let inference = Arc::new(MockFastBackend::new(ledger.clone()));
    let orch = AgentOrchestrator::new(cfg, inference, ledger);
    let handle = orch.handle();

    let url = spawn_hud_server("127.0.0.1:0", handle.clone())
        .await
        .unwrap();

    // 1. Verify HTML index loads offline (no external CDN scripts) and includes cursor & voice mic toggles
    let html = reqwest::get(&url).await.unwrap().text().await.unwrap();
    assert!(html.contains("OpenSkydive"));
    assert!(html.contains("Local privacy counters"));
    assert!(html.contains("btn-cursor"));
    assert!(html.contains("btn-mic"));
    assert!(!html.contains("SpeechRecognition"));
    assert!(!html.contains("https://cdn"));

    // 2. Verify /zdr endpoint returns JSON ZDR ledger snapshot
    let zdr: serde_json::Value = reqwest::get(format!("{url}/zdr"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(zdr["disk_writes_performed"], 0);

    // 3. Connect WebSocket to /ws, test pause, toggle_cursor ON/OFF, steer, and resume
    let ws_url = url.replacen("http://", "ws://", 1) + "/ws";
    let (mut ws, _) = connect_async(&ws_url).await.unwrap();

    ws.send(Message::Text(r#"{"cmd":"pause"}"#.into()))
        .await
        .unwrap();

    while let Some(Ok(msg)) =
        tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
            .await
            .expect("pause ack timeout")
    {
        if let Message::Text(txt) = msg {
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            if v["event"] == "paused_changed" && v["paused"] == true {
                break;
            }
        }
    }

    let run_task = tokio::spawn(async move {
        orch.run_task(
            EphemeralText::new("HUD WS integration test"),
            Box::new(SyntheticCapturer::new(1280, 720)),
        )
        .await
        .unwrap()
    });

    ws.send(Message::Text(
        r#"{"cmd":"toggle_cursor","enabled":false}"#.into(),
    ))
    .await
    .unwrap();
    ws.send(Message::Text(
        r#"{"cmd":"toggle_cursor","enabled":true}"#.into(),
    ))
    .await
    .unwrap();
    ws.send(Message::Text(
        r#"{"cmd":"steer","text":"Focus search box"}"#.into(),
    ))
    .await
    .unwrap();
    ws.send(Message::Text(r#"{"cmd":"resume"}"#.into()))
        .await
        .unwrap();

    let mut saw_started = false;
    let mut saw_completed = false;
    let mut saw_steer = false;
    let mut saw_cursor_off = false;
    let mut saw_cursor_on = false;

    while let Some(Ok(msg)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("WS timeout")
    {
        if let Message::Text(txt) = msg {
            let v: serde_json::Value = serde_json::from_str(&txt).unwrap();
            match v["event"].as_str() {
                Some("session_started") => saw_started = true,
                Some("steering_queued") => saw_steer = true,
                Some("cursor_toggled") => {
                    if v["visible"] == false {
                        saw_cursor_off = true;
                    } else if v["visible"] == true {
                        saw_cursor_on = true;
                    }
                }
                Some("completed") => {
                    saw_completed = true;
                    break;
                }
                _ => {}
            }
        }
    }

    let snap = run_task.await.unwrap();
    assert!(saw_started);
    assert!(saw_steer);
    assert!(saw_cursor_off);
    assert!(saw_cursor_on);
    assert!(saw_completed);
    assert_eq!(snap.disk_writes_performed, 0);
}

#[test]
fn cli_binary_runs_zdr_audit_doctor_bench_and_cursor_flags() {
    let bin = env!("CARGO_BIN_EXE_openskydive");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    let audit = Command::new(bin)
        .current_dir(root)
        .args(["zdr-audit", "--verbose-reasons"])
        .output()
        .unwrap();
    assert!(audit.status.success(), "zdr-audit failed");
    let audit_out = String::from_utf8_lossy(&audit.stdout);
    assert!(audit_out.contains("zero_data_retention          : true"));
    assert!(audit_out.contains("forbid_disk_writes           : true"));

    let doctor = Command::new(bin)
        .current_dir(root)
        .args(["doctor"])
        .output()
        .unwrap();
    assert!(doctor.status.success(), "doctor failed");
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("Config profile `turbo-zdr` valid"));

    let bench = Command::new(bin)
        .current_dir(root)
        .args([
            "bench",
            "--frames",
            "8",
            "--with-inference",
            "--backend",
            "mock-fast",
        ])
        .output()
        .unwrap();
    assert!(bench.status.success(), "bench failed");
    let bench_out = String::from_utf8_lossy(&bench.stdout);
    assert!(bench_out.contains("Throughput:"));
    assert!(bench_out.contains("disk_writes=0"));

    // Verify --no-cursor disables cursor overlay & capture
    let run_no_cur = Command::new(bin)
        .current_dir(root)
        .args([
            "run",
            "CLI cursor off test",
            "--backend",
            "mock-fast",
            "--mode",
            "dry-run",
            "--synthetic",
            "--no-cursor",
            "--hud-bind",
            "127.0.0.1:0",
            "--max-steps",
            "4",
        ])
        .output()
        .unwrap();
    assert!(run_no_cur.status.success());
    let out_off = String::from_utf8_lossy(&run_no_cur.stdout);
    assert!(out_off.contains("cursor=false"));
    assert!(out_off.contains("ttfa="));
    assert!(out_off.contains("disk_writes=0"));

    // Verify --show-cursor enables cursor overlay & capture
    let run_cur = Command::new(bin)
        .current_dir(root)
        .args([
            "run",
            "CLI cursor on test",
            "--backend",
            "mock-fast",
            "--mode",
            "dry-run",
            "--synthetic",
            "--show-cursor",
            "--no-hud",
            "--max-steps",
            "4",
        ])
        .output()
        .unwrap();
    assert!(run_cur.status.success());
    assert!(String::from_utf8_lossy(&run_cur.stdout).contains("cursor=true"));
}

#[cfg(windows)]
#[test]
#[ignore = "Requires an isolated desktop with Calculator"]
fn real_calculator_and_rust_server_e2e_zero_python() {
    let bin = env!("CARGO_BIN_EXE_openskydive");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap();

    // Build & launch pure-Rust openskydive-server on an ephemeral port
    let srv_build = Command::new("cargo")
        .current_dir(root)
        .args(["build", "-p", "openskydive-server"])
        .output()
        .unwrap();
    assert!(srv_build.status.success(), "openskydive-server build failed");
    let srv_bin = root.join("target/debug/openskydive-server.exe");

    // Pick a free port via TcpListener
    let free_port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };

    struct ChildGuard(std::process::Child);
    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let _srv = ChildGuard(
        Command::new(&srv_bin)
            .args(["--port", &free_port.to_string(), "--engine", "mock_fast"])
            .spawn()
            .expect("spawn openskydive-server"),
    );

    // Wait for server /healthz
    let rt = tokio::runtime::Runtime::new().unwrap();
    let ready = rt.block_on(async {
        for _ in 0..40 {
            if let Ok(r) = reqwest::get(format!("http://127.0.0.1:{free_port}/healthz")).await {
                if r.status().is_success() {
                    return true;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    });
    assert!(ready, "openskydive-server failed to start");

    // Launch real Windows Calculator
    let mut calc = Command::new("calc.exe").spawn().expect("spawn calc.exe");
    std::thread::sleep(std::time::Duration::from_millis(900));

    let res = Command::new(bin)
        .current_dir(root)
        .args([
            "run",
            "Guide user on real Calculator",
            "--mode",
            "guide",
            "--backend",
            "binary-ws",
            "--endpoint",
            &format!("ws://127.0.0.1:{free_port}/ws/v1/stream"),
            "--show-cursor",
            "--no-hud",
            "--max-steps",
            "4",
        ])
        .output()
        .unwrap();


    let _ = calc.kill();
    let _ = calc.wait();

    assert!(
        res.status.success(),
        "real Calculator E2E failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    let out = String::from_utf8_lossy(&res.stdout);
    assert!(out.contains("backend=binary_ws"));
    assert!(out.contains("cursor=true"));
    assert!(out.contains("server_zdr_verified=true"));
    assert!(out.contains("disk_writes=0"));
}
