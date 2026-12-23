//! Ticket 03: CLI model cache status/prepare envelopes. No real hf-mirror traffic: the
//! prepare path is exercised against a local mock HTTP server via the test seam.

use assert_cmd::Command;
use serde_json::Value;
use std::sync::Arc;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

fn cli() -> Command {
    Command::cargo_bin("cc-cli").unwrap()
}

#[tokio::test]
async fn cli_model_status_reports_missing_and_corrupt_without_downloading() {
    let tmp = tempfile::tempdir().unwrap();
    let model_dir = tmp.path().join("model-cache");
    let corrupt = model_dir.join("gguf/backbone-ptq.gguf");
    std::fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
    std::fs::write(&corrupt, b"not the real weights").unwrap();

    let out = cli()
        .env("CC_ZONOS_MODEL_DIR", &model_dir)
        .env("CC_ZONOS_MIRROR_BASE_URL", "http://127.0.0.1:9")
        .args(["zonos_model_status", "--json"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["ready"], false);
    assert_eq!(status["file_count"], 39);
    assert_eq!(status["ready_count"], 0);
    assert_eq!(
        status["model_dir"],
        model_dir.display().to_string(),
        "CC_ZONOS_MODEL_DIR must override the shared default"
    );
    assert_eq!(
        status["corrupt"],
        serde_json::json!(["gguf/backbone-ptq.gguf"])
    );
    assert_eq!(status["missing"].as_array().unwrap().len(), 38);
    assert!(status["files"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["path"] == "gguf/backbone-ptq.gguf"
            && f["state"] == "corrupt"
            && f["actual_size"] == 20));
    assert_eq!(
        status["prepare_command"], "cc-cli zonos_model_prepare --json",
        "status must point at the explicit prepare action"
    );
    // Status is read-only: it never fetches missing files or touches the corrupt one.
    assert_eq!(std::fs::read(&corrupt).unwrap(), b"not the real weights");
    let files: Vec<_> = walk_files(&model_dir);
    assert_eq!(files, vec!["gguf/backbone-ptq.gguf".to_string()]);
}

#[tokio::test]
async fn cli_model_prepare_reports_progress_and_structured_error_on_mirror_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let model_dir = tmp.path().join("model-cache");
    let server = MockServer::start().await;
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_in = Arc::clone(&seen);
    server
        .register(
            Mock::given(method("GET")).respond_with(move |req: &Request| {
                seen_in.lock().unwrap().push(req.url.path().to_string());
                ResponseTemplate::new(404).set_body_string("not on mock mirror")
            }),
        )
        .await;

    let out = cli()
        .env("CC_ZONOS_MODEL_DIR", &model_dir)
        .env(
            "CC_ZONOS_MIRROR_BASE_URL",
            format!("{}/Zyphra/ZONOS3-Mini/resolve/main", server.uri()),
        )
        .args(["zonos_model_prepare", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let failure: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(failure["ok"], false, "{failure}");
    assert_eq!(failure["error"]["code"], "model_not_ready");
    assert!(failure["error"]["message"]
        .as_str()
        .unwrap()
        .contains("HTTP 404"));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("准备 ZONOS 模型"), "{stderr}");
    assert!(stderr.contains("HTTP 404"), "{stderr}");

    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec!["/Zyphra/ZONOS3-Mini/resolve/main/gguf/backbone-ptq.gguf".to_string()],
        "only the fixed hf-mirror repo/path layout is requested"
    );
    // Failed prepare leaves the cache not ready and no partial file at the final path.
    assert!(!model_dir.join("gguf/backbone-ptq.gguf").exists());
    let out = cli()
        .env("CC_ZONOS_MODEL_DIR", &model_dir)
        .env(
            "CC_ZONOS_MIRROR_BASE_URL",
            format!("{}/Zyphra/ZONOS3-Mini/resolve/main", server.uri()),
        )
        .args(["zonos_model_status", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let status: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(status["ready"], false);
    assert_eq!(status["missing"].as_array().unwrap().len(), 39);
}

fn walk_files(root: &std::path::Path) -> Vec<String> {
    fn visit(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                visit(root, &path, out);
            } else if path.is_file() {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    visit(root, root, &mut out);
    out.sort();
    out
}
