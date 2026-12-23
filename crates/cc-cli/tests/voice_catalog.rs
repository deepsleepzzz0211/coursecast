//! Ticket 09 seam: `cc-cli voice_catalog --json` is the serialized core catalog, and
//! `voice_configure` accepts raw preference patches through the single core
//! conversion/validation path (language-only -> default voice, voice-only -> language,
//! mismatched pair rejected without mutating the project).

use assert_cmd::Command;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn cli() -> Command {
    Command::cargo_bin("cc-cli").unwrap()
}

struct Project {
    data_dir: PathBuf,
    id: String,
    dir: PathBuf,
}

fn create_project(tmp: &Path) -> Project {
    let data_dir = tmp.join("data");
    let out = cli()
        .args([
            "--data-dir",
            data_dir.to_str().unwrap(),
            "project",
            "create",
            "--name",
            "音色目录测试",
            "--json",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "project create failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let id = v["project_id"].as_str().unwrap().to_string();
    Project {
        dir: data_dir.join("projects").join(&id),
        data_dir,
        id,
    }
}

fn configure_json(project: &Project, extra: &[&str]) -> (std::process::Output, Value) {
    let mut cmd = cli();
    cmd.args(["--data-dir", project.data_dir.to_str().unwrap()])
        .args(["voice_configure", "--project", &project.id, "--json"])
        .args(extra);
    let out = cmd.output().unwrap();
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON: {e}\n{}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    (out, v)
}

#[test]
fn voice_catalog_json_is_the_serialized_core_catalog() {
    let out = cli().args(["voice_catalog", "--json"]).output().unwrap();
    assert!(
        out.status.success(),
        "voice_catalog failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["voices"].as_array().unwrap().len(), 12);
    assert_eq!(
        v["languages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| (
                l["id"].as_str().unwrap(),
                l["default_voice"].as_str().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![("zh", "meilin"), ("en", "imogen")]
    );
    assert_eq!(
        v["edge_voices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["xiaoxiao", "yunxi"]
    );
    assert_eq!(v["defaults"]["engine"], "zonos");
    assert_eq!(v["defaults"]["zonos_mode"], "preset");
    assert_eq!(v["defaults"]["zonos_voice"], "meilin");
    assert_eq!(v["defaults"]["zonos_language"], "zh");
    // Exactly the shared command-layer catalog: the CLI adds no second voice table.
    assert_eq!(
        v,
        serde_json::to_value(cc_core::command::voice::catalog()).unwrap()
    );
}

#[test]
fn voice_catalog_human_output_names_counts_and_default() {
    let out = cli().arg("voice_catalog").output().unwrap();
    assert!(
        out.status.success(),
        "voice_catalog failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(
        text.contains("12 voices (zh 2, en 10)") && text.contains("default zonos/meilin"),
        "unexpected human output: {text}"
    );
}

#[test]
fn preference_patch_cli_uses_the_core_language_voice_coupling() {
    let tmp = tempfile::tempdir().unwrap();
    let project = create_project(tmp.path());

    // Language-only switch lands on that language's default voice.
    let (out, v) = configure_json(&project, &["--engine", "zonos", "--zonos-language", "en"]);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["tts"]["engine"], "zonos");
    assert_eq!(v["tts"]["zonos_language"], "en");
    assert_eq!(v["tts"]["zonos_voice"], "imogen");

    // Voice-only switch follows the voice's language.
    let (out, v) = configure_json(&project, &["--zonos-voice", "haoran"]);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["tts"]["zonos_voice"], "haoran");
    assert_eq!(v["tts"]["zonos_language"], "zh");

    // A mismatched language+voice pair is rejected before any mutation.
    let (out, v) = configure_json(
        &project,
        &["--zonos-language", "zh", "--zonos-voice", "wyatt"],
    );
    assert!(!out.status.success());
    assert_eq!(v["ok"], false);
    assert_eq!(v["error"]["code"], "invalid_argument", "{v}");
    let saved: Value =
        serde_json::from_str(&std::fs::read_to_string(project.dir.join("project.json")).unwrap())
            .unwrap();
    assert_eq!(saved["tts"]["zonos_voice"], "haoran");
    assert_eq!(saved["tts"]["zonos_language"], "zh");

    // Unknown voice ids are rejected by the same validation path.
    let (out, v) = configure_json(&project, &["--zonos-voice", "not-a-voice"]);
    assert!(!out.status.success());
    assert_eq!(v["error"]["code"], "invalid_argument", "{v}");

    // Engine-only switches keep the stored ZONOS options for restore.
    let (out, v) = configure_json(&project, &["--engine", "edge", "--edge-voice", "yunxi"]);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["tts"]["engine"], "edge");
    assert_eq!(v["tts"]["edge_voice"], "yunxi");
    let (out, v) = configure_json(&project, &["--engine", "zonos"]);
    assert!(out.status.success(), "{v}");
    assert_eq!(v["tts"]["engine"], "zonos");
    assert_eq!(v["tts"]["zonos_voice"], "haoran");
    assert_eq!(v["tts"]["zonos_language"], "zh");
    assert_eq!(v["tts"]["edge_voice"], "yunxi");
}
