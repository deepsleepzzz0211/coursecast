//! Shared ZONOS model cache commands (ticket 03): status and explicit preparation.
//! CLI and the App Step4 call these; MCP intentionally does not expose them as tools.

use crate::error::Result;
use crate::runtime::RuntimeConfig;
use crate::zonos_model::{self, ModelFileState, ModelProgressSink, ModelStatus, PrepareReport};
use serde_json::{json, Value};
use std::path::Path;

/// User-facing hint for the explicit prepare action.
pub const PREPARE_COMMAND: &str = "cc-cli zonos_model_prepare --json";

/// Status of the ZONOS model cache at the resolved model directory.
pub fn status() -> Result<Value> {
    status_with(&RuntimeConfig::from_env())
}

/// Status of the ZONOS model cache from an explicit runtime configuration.
pub fn status_with(runtime: &RuntimeConfig) -> Result<Value> {
    Ok(status_json(
        &zonos_model::inspect(&runtime.zonos_model_dir),
        &runtime.zonos_mirror_base,
    ))
}

/// Status of the ZONOS model cache at an explicit directory.
pub fn status_in(model_dir: &Path) -> Value {
    status_in_with(model_dir, &RuntimeConfig::from_env().zonos_mirror_base)
}

fn status_in_with(model_dir: &Path, mirror_base: &str) -> Value {
    status_json(&zonos_model::inspect(model_dir), mirror_base)
}

/// Explicitly prepare the ZONOS model cache at the resolved model directory.
pub fn prepare(progress: Option<&ModelProgressSink>) -> Result<Value> {
    prepare_with(&RuntimeConfig::from_env(), progress)
}

/// Explicitly prepare the ZONOS model cache from an explicit runtime configuration.
pub fn prepare_with(
    runtime: &RuntimeConfig,
    progress: Option<&ModelProgressSink>,
) -> Result<Value> {
    let report = zonos_model::prepare_in(runtime, &runtime.zonos_model_dir, progress)?;
    Ok(prepare_json(&report, &runtime.zonos_mirror_base))
}

/// Explicitly prepare the ZONOS model cache at an explicit directory.
pub fn prepare_in(model_dir: &Path, progress: Option<&ModelProgressSink>) -> Result<Value> {
    let runtime = RuntimeConfig::from_env();
    let report = zonos_model::prepare_in(&runtime, model_dir, progress)?;
    Ok(prepare_json(&report, &runtime.zonos_mirror_base))
}

fn status_json(status: &ModelStatus, mirror_base: &str) -> Value {
    let ready_count = status
        .files
        .iter()
        .filter(|f| f.state == ModelFileState::Ready)
        .count();
    let files: Vec<Value> = status
        .files
        .iter()
        .map(|f| {
            json!({
                "path": f.path,
                "size": f.size,
                "sha256": f.sha256,
                "state": f.state.as_str(),
                "actual_size": f.actual_size,
                "partial_bytes": f.partial_bytes,
            })
        })
        .collect();
    json!({
        "ok": true,
        "ready": status.ready,
        "model_dir": status.model_dir.display().to_string(),
        "mirror": mirror_base,
        "file_count": status.files.len(),
        "ready_count": ready_count,
        "total_bytes": status.total_bytes,
        "ready_bytes": status.ready_bytes,
        "files": files,
        "missing": status.missing(),
        "corrupt": status.corrupt(),
        "prepare_command": PREPARE_COMMAND,
        "next": if status.ready {
            "ZONOS 模型已就绪，可直接合成或试听"
        } else {
            "运行 `cc-cli zonos_model_prepare --json` 或在 App Step4 下载 ZONOS 模型"
        },
    })
}

fn prepare_json(report: &PrepareReport, mirror_base: &str) -> Value {
    let mut value = status_json(&report.status, mirror_base);
    value["downloaded"] = json!(report.downloaded);
    value["skipped"] = json!(report.skipped);
    value["bytes_downloaded"] = json!(report.bytes_downloaded);
    value
}
