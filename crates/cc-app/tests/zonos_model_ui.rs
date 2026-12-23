//! Ticket 07 app-layer seam: Step4 ZONOS model status/prepare commands go through the
//! shared cc-core command layer, stream download progress to the shell, and keep the
//! structured `model_not_ready` envelope on mirror failure.

use cc_app::pipeline::{zonos_model_prepare_impl_with, zonos_model_status_impl_with};
use cc_core::runtime::RuntimeConfig;
use cc_core::zonos_model::{ModelProgressEvent, ModelProgressSink};
use serde_json::Value;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn model_status_reports_missing_and_corrupt_without_downloading() {
    let tmp = tempdir().unwrap();
    let model_dir = tmp.path().join("model-cache");
    let corrupt = model_dir.join("gguf/backbone-ptq.gguf");
    std::fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
    std::fs::write(&corrupt, b"not the real weights").unwrap();
    let runtime = RuntimeConfig {
        zonos_model_dir: model_dir.clone(),
        zonos_mirror_base: "http://127.0.0.1:9".to_string(),
        ..RuntimeConfig::default()
    };

    let status: Value = zonos_model_status_impl_with(&runtime).unwrap();
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["ready"], false);
    assert_eq!(status["file_count"], 39);
    assert_eq!(status["ready_count"], 0);
    assert_eq!(status["model_dir"], model_dir.display().to_string());
    assert_eq!(
        status["prepare_command"], "cc-cli zonos_model_prepare --json",
        "status must point at the shared CLI prepare command"
    );
    assert_eq!(
        status["corrupt"],
        serde_json::json!(["gguf/backbone-ptq.gguf"])
    );
    assert_eq!(status["missing"].as_array().unwrap().len(), 38);
    assert!(status["total_bytes"].as_u64().unwrap() > 1_000_000_000);
    // Read-only: the corrupt file is untouched and no other file was created.
    assert_eq!(std::fs::read(&corrupt).unwrap(), b"not the real weights");
    assert!(!model_dir.join("gguf/zac-keep2.gguf").exists());
}

#[test]
fn model_prepare_streams_progress_and_returns_structured_failure() {
    let tmp = tempdir().unwrap();
    let model_dir = tmp.path().join("model-cache");
    let mut config = RuntimeConfig {
        zonos_model_dir: model_dir.clone(),
        ..RuntimeConfig::default()
    };

    // A multi-thread runtime keeps the mock mirror alive while the blocking download
    // client runs on this (non-runtime) test thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let server = runtime.block_on(MockServer::start());
    runtime.block_on(async {
        server
            .register(
                Mock::given(method("GET"))
                    .respond_with(ResponseTemplate::new(404).set_body_string("not on test mirror")),
            )
            .await;
    });
    config.zonos_mirror_base = format!("{}/Zyphra/ZONOS3-Mini/resolve/main", server.uri());

    let events: Arc<Mutex<Vec<ModelProgressEvent>>> = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    let sink: ModelProgressSink = Arc::new(move |event| seen.lock().unwrap().push(event));

    let err = zonos_model_prepare_impl_with(&config, &sink).unwrap_err();
    assert_eq!(err.code(), "model_not_ready");
    let message = err.to_string();
    assert!(message.contains("HTTP 404"), "{message}");

    let events = events.lock().unwrap();
    assert_eq!(events.first().unwrap().state, "start", "{events:?}");
    assert_eq!(events.first().unwrap().total_bytes, {
        let status = zonos_model_status_impl_with(&config).unwrap();
        status["total_bytes"].as_u64().unwrap()
    });
    let last = events.last().unwrap();
    assert_eq!(last.state, "failed", "{events:?}");
    assert_eq!(
        last.file.as_deref(),
        Some("gguf/backbone-ptq.gguf"),
        "{events:?}"
    );
    assert!(
        last.message.as_deref().unwrap_or("").contains("HTTP 404"),
        "{events:?}"
    );

    // Failed prepare leaves the cache not ready and no final file at the manifest path.
    let status: Value = zonos_model_status_impl_with(&config).unwrap();
    assert_eq!(status["ready"], false);
    assert_eq!(status["missing"].as_array().unwrap().len(), 39);
    assert!(!model_dir.join("gguf/backbone-ptq.gguf").exists());
}
