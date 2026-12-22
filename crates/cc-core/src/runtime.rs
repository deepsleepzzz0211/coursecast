//! Runtime discovery and engine construction (ticket 01): one place for ORT/RVM/
//! packaged-file resolution and for building TTS/matte engines, including the fake
//! seams. Shells pass user intent (engine preference); they do not probe the environment.

use crate::edge::EdgeVoice;
use crate::error::Result;
use crate::matte::{MatteEngine, RvmEngine, DEFAULT_MODEL_REL};
use crate::tts::{
    build_fallback_chain_with_voice_config, build_fallback_chain_with_zonos_config, FakeTtsEngine,
    FallbackChain, TtsEngineKind,
};
use crate::zonos::ZonosConfig;
use crate::zonos_model;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Resolved runtime configuration: paths, endpoints, model cache locations and test
/// seams. Built once from the process environment; tests construct explicit values
/// without mutating global state.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Directory for short-lived ffmpeg/engine scratch files.
    pub temp_dir: PathBuf,
    /// ffmpeg binary to spawn (`CC_FFMPEG` → packaged exe-adjacent file → PATH).
    pub ffmpeg_exe: PathBuf,
    /// Resolved pdfium.dll path (`CC_PDFIUM_DLL` → exe-adjacent/vendor → cwd walk).
    pub pdfium_dll: PathBuf,
    /// Resolved RVM ONNX model path.
    pub rvm_model: PathBuf,
    /// ONNX Runtime dylib candidate for the third-party `ORT_DYLIB_PATH` edge.
    pub ort_dylib: Option<PathBuf>,
    /// Credential file test/child-handoff seam (`CC_CREDENTIALS_FILE`).
    pub credentials_file: Option<PathBuf>,
    /// Edge registry voice (`CC_EDGE_VOICE`); invalid values stay errors until used.
    pub edge_voice: std::result::Result<EdgeVoice, String>,
    /// Edge service endpoint override (`CC_EDGE_ENDPOINT`); None = real endpoint.
    pub edge_endpoint: std::result::Result<Option<String>, String>,
    /// MiMo base URL (`CC_MIMO_BASE_URL` → production default).
    pub mimo_base_url: String,
    /// Resolved ZONOS model cache directory (`CC_ZONOS_MODEL_DIR` → user cache).
    pub zonos_model_dir: PathBuf,
    /// Resolved ZONOS model download mirror base URL.
    pub zonos_mirror_base: String,
    /// Debug-build model readiness test seam (`CC_ZONOS_TEST_MODEL_READY=1`).
    pub zonos_test_model_ready: bool,
    /// Explicit ZONOS service URL (`CC_ZONOS_BASE_URL`), if configured.
    pub zonos_base_url: std::result::Result<Option<String>, String>,
    /// Loopback port probed/reused for an external ZONOS service.
    pub zonos_external_port: u16,
    /// Explicit managed-server executable (`CC_ZONOS_SERVER`), if configured.
    pub zonos_server_override: Option<PathBuf>,
    /// Directory searched for the packaged `zonos3-server` executable.
    pub zonos_server_dir: Option<PathBuf>,
    /// Timeout waiting for a managed ZONOS server to become healthy.
    pub zonos_start_timeout: Duration,
    /// Fake TTS per-call delay seam (`CC_FAKE_TTS_DELAY_MS`).
    pub fake_tts_delay_ms: Option<u64>,
    /// Test seam forcing the offline fake TTS chain (`CC_TTS_ENGINE=fake`).
    pub force_fake_tts: bool,
    /// Test seam forcing the fake matte engine (`CC_MATTE_ENGINE=fake`).
    pub fake_matte: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        RuntimeConfig {
            temp_dir: std::env::temp_dir(),
            ffmpeg_exe: PathBuf::from("ffmpeg"),
            pdfium_dll: PathBuf::from("pdfium.dll"),
            rvm_model: PathBuf::from(DEFAULT_MODEL_REL),
            ort_dylib: None,
            credentials_file: None,
            edge_voice: Ok(EdgeVoice::Xiaoxiao),
            edge_endpoint: Ok(None),
            mimo_base_url: crate::mimo::DEFAULT_BASE_URL.to_string(),
            zonos_model_dir: zonos_model::default_model_dir(),
            zonos_mirror_base: zonos_model::ZONOS_MIRROR_BASE_URL.to_string(),
            zonos_test_model_ready: false,
            zonos_base_url: Ok(None),
            zonos_external_port: crate::zonos_server::DEFAULT_PORT,
            zonos_server_override: None,
            zonos_server_dir: None,
            zonos_start_timeout: crate::zonos_server::DEFAULT_START_TIMEOUT,
            fake_tts_delay_ms: None,
            force_fake_tts: false,
            fake_matte: false,
        }
    }
}

impl RuntimeConfig {
    /// Resolve the runtime configuration from the current process environment and
    /// filesystem. Environment variables always win over packaged/default paths.
    pub fn from_env() -> Self {
        let cwd = std::env::current_dir().ok();
        let exe = std::env::current_exe().ok();
        Self::resolve(&|name| std::env::var_os(name), cwd.as_deref(), exe.as_deref())
    }

    /// Pure resolution seam used by the precedence tests: `env` supplies raw values,
    /// `cwd`/`exe` stand in for the process filesystem context.
    fn resolve(
        env: &dyn Fn(&str) -> Option<OsString>,
        cwd: Option<&Path>,
        exe: Option<&Path>,
    ) -> Self {
        let exe_dir = exe.and_then(Path::parent);
        let nonempty_os = |name: &str| env(name).filter(|v| !v.is_empty());

        let ffmpeg_exe = nonempty_os("CC_FFMPEG")
            .map(PathBuf::from)
            .or_else(|| {
                exe_dir
                    .map(|dir| dir.join("ffmpeg.exe"))
                    .filter(|path| path.is_file())
            })
            .unwrap_or_else(|| PathBuf::from("ffmpeg"));

        let pdfium_dll = env("CC_PDFIUM_DLL")
            .and_then(|value| value.into_string().ok())
            .map(PathBuf::from)
            .or_else(|| {
                let dir = exe_dir?;
                let direct = dir.join("pdfium.dll");
                if direct.is_file() {
                    return Some(direct);
                }
                let vendor = dir
                    .join("vendor")
                    .join("pdfium")
                    .join("bin")
                    .join("pdfium.dll");
                vendor.is_file().then_some(vendor)
            })
            .or_else(|| {
                let mut dir = cwd?.to_path_buf();
                loop {
                    let candidate = dir
                        .join("vendor")
                        .join("pdfium")
                        .join("bin")
                        .join("pdfium.dll");
                    if candidate.is_file() {
                        return Some(candidate);
                    }
                    if !dir.pop() {
                        break;
                    }
                }
                None
            })
            .unwrap_or_else(|| PathBuf::from("pdfium.dll"));

        let rvm_model = match env("CC_RVM_MODEL") {
            Some(value) => PathBuf::from(value),
            None => {
                let packaged = exe_dir
                    .map(|dir| dir.join("rvm_mobilenetv3_fp32.onnx"))
                    .filter(|path| path.is_file());
                packaged
                    .or_else(|| {
                        let rel = PathBuf::from(DEFAULT_MODEL_REL);
                        if cwd.is_some_and(|dir| dir.join(&rel).is_file()) {
                            return Some(rel);
                        }
                        cwd.and_then(|dir| {
                            dir.ancestors().find_map(|anc| {
                                let candidate = anc.join(DEFAULT_MODEL_REL);
                                candidate.is_file().then_some(candidate)
                            })
                        })
                    })
                    .unwrap_or_else(|| PathBuf::from(DEFAULT_MODEL_REL))
            }
        };

        let ort_dylib = match nonempty_os("ORT_DYLIB_PATH") {
            Some(value) => Some(PathBuf::from(value)),
            None => {
                let packaged = exe_dir
                    .map(|dir| dir.join("onnxruntime.dll"))
                    .filter(|path| path.is_file());
                if packaged.is_some() {
                    packaged
                } else if cwd.is_some_and(|dir| dir.join("onnxruntime.dll").is_file()) {
                    None
                } else {
                    cwd.and_then(|dir| {
                        dir.ancestors().find_map(|anc| {
                            let candidate = anc.join(
                                ".venv/Lib/site-packages/onnxruntime/capi/onnxruntime.dll",
                            );
                            candidate.is_file().then_some(candidate)
                        })
                    })
                }
            }
        };

        let credentials_file = env("CC_CREDENTIALS_FILE").map(PathBuf::from);

        let edge_voice = match env("CC_EDGE_VOICE") {
            None => Ok(EdgeVoice::Xiaoxiao),
            Some(raw) => match raw.into_string() {
                Ok(value) => EdgeVoice::parse(&value).map_err(|err| err.to_string()),
                Err(value) => Err(format!("CC_EDGE_VOICE is not valid unicode: {value:?}")),
            },
        };
        let edge_endpoint = match env("CC_EDGE_ENDPOINT") {
            None => Ok(None),
            Some(raw) => match raw.into_string() {
                Ok(value) => Ok(Some(value)),
                Err(value) => Err(format!(
                    "CC_EDGE_ENDPOINT is not valid unicode: {value:?}"
                )),
            },
        };

        let mimo_base_url = env("CC_MIMO_BASE_URL")
            .and_then(|value| value.into_string().ok())
            .unwrap_or_else(|| crate::mimo::DEFAULT_BASE_URL.to_string());

        let zonos_model_dir = nonempty_os(zonos_model::ZONOS_MODEL_DIR_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| zonos_model::default_model_dir());

        let zonos_mirror_base = env(zonos_model::ZONOS_MIRROR_BASE_ENV)
            .and_then(|value| value.into_string().ok())
            .map(|value| value.trim().trim_end_matches('/').to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| zonos_model::ZONOS_MIRROR_BASE_URL.to_string());

        let zonos_test_model_ready = cfg!(debug_assertions)
            && env(zonos_model::TEST_MODEL_READY_ENV).is_some_and(|value| value == "1");

        let zonos_base_url = match nonempty_os(crate::zonos_server::BASE_URL_ENV) {
            None => Ok(None),
            Some(raw) => match raw.into_string() {
                Err(_) => Err(format!(
                    "{} is not valid unicode",
                    crate::zonos_server::BASE_URL_ENV
                )),
                Ok(value) => {
                    let url = value.trim().trim_end_matches('/');
                    if url.is_empty() {
                        Ok(None)
                    } else {
                        Ok(Some(url.to_string()))
                    }
                }
            },
        };

        let zonos_external_port = env(crate::zonos_server::EXTERNAL_PORT_ENV)
            .and_then(|value| value.into_string().ok())
            .and_then(|value| value.trim().parse::<u16>().ok())
            .filter(|port| *port > 0)
            .unwrap_or(crate::zonos_server::DEFAULT_PORT);

        let zonos_server_override = nonempty_os(crate::zonos_server::SERVER_ENV).map(PathBuf::from);
        let zonos_server_dir = exe_dir.map(Path::to_path_buf);

        let zonos_start_timeout = env(crate::zonos_server::START_TIMEOUT_ENV)
            .and_then(|value| value.into_string().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
            .map(Duration::from_millis)
            .unwrap_or(crate::zonos_server::DEFAULT_START_TIMEOUT);

        let fake_tts_delay_ms = env("CC_FAKE_TTS_DELAY_MS")
            .and_then(|value| value.into_string().ok())
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|ms| *ms > 0);

        let force_fake_tts =
            env("CC_TTS_ENGINE").is_some_and(|value| value == OsString::from("fake"));
        let fake_matte =
            env("CC_MATTE_ENGINE").is_some_and(|value| value == OsString::from("fake"));

        RuntimeConfig {
            temp_dir: std::env::temp_dir(),
            ffmpeg_exe,
            pdfium_dll,
            rvm_model,
            ort_dylib,
            credentials_file,
            edge_voice,
            edge_endpoint,
            mimo_base_url,
            zonos_model_dir,
            zonos_mirror_base,
            zonos_test_model_ready,
            zonos_base_url,
            zonos_external_port,
            zonos_server_override,
            zonos_server_dir,
            zonos_start_timeout,
            fake_tts_delay_ms,
            force_fake_tts,
            fake_matte,
        }
    }

    /// Edge voice already validated by the resolver.
    pub fn edge_voice(&self) -> Result<EdgeVoice> {
        self.edge_voice
            .clone()
            .map_err(crate::error::Error::InvalidArgument)
    }

    /// Edge endpoint override already validated by the resolver.
    pub fn edge_endpoint(&self) -> Result<Option<String>> {
        self.edge_endpoint
            .clone()
            .map_err(crate::error::Error::InvalidArgument)
    }
}

/// Resolve the packaged runtime (exe-adjacent files) and the dev ORT fallback. Safe to
/// call repeatedly; explicit environment variables always win.
pub fn prepare() {
    pin_packaged_runtime();
    ensure_ort_dylib();
}

/// Packaged layout (ticket 14): ffmpeg.exe, onnxruntime.dll, the RVM model and
/// pdfium.dll sit next to the exe. Dev checkouts keep the PATH/vendor/venv rules.
fn pin_packaged_runtime() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    for (var, file) in [
        ("CC_FFMPEG", "ffmpeg.exe"),
        ("ORT_DYLIB_PATH", "onnxruntime.dll"),
        ("CC_RVM_MODEL", "rvm_mobilenetv3_fp32.onnx"),
        ("CC_PDFIUM_DLL", "pdfium.dll"),
    ] {
        let path = dir.join(file);
        if std::env::var_os(var).is_none() && path.is_file() {
            std::env::set_var(var, &path);
        }
    }
}

/// ort is built load-dynamic: the dll comes from ORT_DYLIB_PATH or the default search
/// path. Dev checkouts find it in the main repo's Python venv by walking up.
fn ensure_ort_dylib() {
    if std::env::var_os("ORT_DYLIB_PATH").is_some_and(|p| !p.is_empty()) {
        return;
    }
    if PathBuf::from("onnxruntime.dll").is_file() {
        return;
    }
    if let Ok(cwd) = std::env::current_dir() {
        for anc in cwd.ancestors() {
            let cand = anc.join(".venv/Lib/site-packages/onnxruntime/capi/onnxruntime.dll");
            if cand.is_file() {
                std::env::set_var("ORT_DYLIB_PATH", cand);
                return;
            }
        }
    }
}

/// RVM model location: CC_RVM_MODEL, else the default relative path, else the same
/// path found by walking up from the cwd (worktrees do not carry gitignored vendor/).
pub fn model_path() -> PathBuf {
    RuntimeConfig::from_env().rvm_model
}

/// RVM model location from an explicit runtime configuration.
pub fn model_path_with(runtime: &RuntimeConfig) -> PathBuf {
    runtime.rvm_model.clone()
}

/// Offline fake TTS engine; `CC_FAKE_TTS_DELAY_MS` is the acceptance-test seam that
/// makes kill -9 land mid-synthesis deterministically.
pub fn fake_tts_engine() -> FakeTtsEngine {
    fake_tts_engine_with(&RuntimeConfig::from_env())
}

/// Offline fake TTS engine with an explicit runtime configuration.
pub fn fake_tts_engine_with(runtime: &RuntimeConfig) -> FakeTtsEngine {
    let mut fake = FakeTtsEngine::new();
    if let Some(ms) = runtime.fake_tts_delay_ms {
        fake = fake.slow_first_attempts(u32::MAX, Duration::from_millis(ms));
    }
    fake
}

/// Build the TTS chain for a user preference with the default Edge voice.
/// `CC_TTS_ENGINE=fake` is the test seam and overrides the preference.
pub fn tts_chain(preference: TtsEngineKind) -> Result<FallbackChain> {
    tts_chain_with_voice(preference, None)
}

/// Build the TTS chain with an explicit runtime configuration.
pub fn tts_chain_with_config(
    preference: TtsEngineKind,
    runtime: &RuntimeConfig,
) -> Result<FallbackChain> {
    tts_chain_with_voice_config(preference, None, runtime)
}

/// Build the TTS chain with an explicit Edge voice (project preference). The fake test
/// seam overrides every real preference.
pub fn tts_chain_with_voice(
    preference: TtsEngineKind,
    edge_voice: Option<EdgeVoice>,
) -> Result<FallbackChain> {
    tts_chain_with_voice_config(preference, edge_voice, &RuntimeConfig::from_env())
}

/// Build the TTS chain with an explicit Edge voice and runtime configuration.
pub fn tts_chain_with_voice_config(
    preference: TtsEngineKind,
    edge_voice: Option<EdgeVoice>,
    runtime: &RuntimeConfig,
) -> Result<FallbackChain> {
    tts_chain_with_zonos_config(
        preference,
        edge_voice,
        ZonosConfig::default(),
        runtime,
    )
}

/// Build the TTS chain with the project's Edge and ZONOS preferences. The fake test
/// seam overrides every real preference.
pub fn tts_chain_with_zonos(
    preference: TtsEngineKind,
    edge_voice: Option<EdgeVoice>,
    zonos: ZonosConfig,
) -> Result<FallbackChain> {
    tts_chain_with_zonos_config(
        preference,
        edge_voice,
        zonos,
        &RuntimeConfig::from_env(),
    )
}

/// Build the TTS chain with explicit Edge/ZONOS preferences and runtime configuration.
pub fn tts_chain_with_zonos_config(
    preference: TtsEngineKind,
    edge_voice: Option<EdgeVoice>,
    zonos: ZonosConfig,
    runtime: &RuntimeConfig,
) -> Result<FallbackChain> {
    if runtime.force_fake_tts || preference == TtsEngineKind::Fake {
        return Ok(FallbackChain::single(Arc::new(fake_tts_engine_with(runtime))));
    }
    if preference == TtsEngineKind::Zonos {
        return build_fallback_chain_with_zonos_config(preference, edge_voice, zonos, runtime);
    }
    build_fallback_chain_with_voice_config(preference, edge_voice, runtime)
}

/// The matte backend: the fake seam or the real RVM engine. Calls `prepare()` so ORT is
/// resolvable even when a shell forgot the startup call.
pub fn matte_engine() -> Result<Box<dyn MatteEngine>> {
    matte_engine_with(&RuntimeConfig::from_env())
}

/// Build the matte engine with an explicit runtime configuration.
pub fn matte_engine_with(runtime: &RuntimeConfig) -> Result<Box<dyn MatteEngine>> {
    if runtime.fake_matte {
        return Ok(Box::new(crate::FakeMatteEngine::new()));
    }
    prepare();
    Ok(Box::new(RvmEngine::load(&runtime.rvm_model)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;
    use std::collections::HashMap;

    fn env_map(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), OsString::from(v)))
            .collect()
    }

    fn resolve_with(
        env: &HashMap<String, OsString>,
        cwd: Option<&Path>,
        exe: Option<&Path>,
    ) -> RuntimeConfig {
        RuntimeConfig::resolve(&|name| env.get(name).cloned(), cwd, exe)
    }

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, b"x").unwrap();
    }

    #[test]
    fn fake_chain_is_a_single_fake_engine() {
        let chain = tts_chain_with_config(TtsEngineKind::Fake, &RuntimeConfig::default()).unwrap();
        assert_eq!(chain.engines.len(), 1);
        assert_eq!(chain.engines[0].name(), "fake");
        assert_eq!(chain.engines[0].model(), "fake-sine-24k");
    }

    #[test]
    fn unknown_engine_is_a_structured_invalid_argument() {
        let err = "nope".parse::<TtsEngineKind>().unwrap_err();
        assert!(matches!(err, Error::InvalidArgument(_)));
    }

    #[test]
    fn explicit_edge_voice_changes_the_engine_model() {
        let runtime = RuntimeConfig {
            edge_voice: Ok(EdgeVoice::Yunxi),
            ..RuntimeConfig::default()
        };
        let chain =
            tts_chain_with_voice_config(TtsEngineKind::Edge, Some(EdgeVoice::Yunxi), &runtime)
                .unwrap();
        assert_eq!(chain.engines[0].name(), "edge");
        assert_eq!(chain.engines[0].model(), "zh-CN-YunxiNeural");
    }

    #[test]
    fn explicit_override_wins_over_packaged_files_and_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("bin").join("cc-cli.exe");
        let exe_dir = exe.parent().unwrap();
        touch(&exe_dir.join("ffmpeg.exe"));
        touch(&exe_dir.join("rvm_mobilenetv3_fp32.onnx"));
        touch(&exe_dir.join("onnxruntime.dll"));
        touch(&exe_dir.join("pdfium.dll"));
        let cwd = tmp.path().join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();

        let overlay = tmp.path().join("custom-ffmpeg.exe");
        let model = tmp.path().join("custom.onnx");
        let dylib = tmp.path().join("custom-ort.dll");
        let pdfium = tmp.path().join("custom-pdfium.dll");
        let credentials = tmp.path().join("credentials.key");
        let env = env_map(&[
            ("CC_FFMPEG", overlay.to_str().unwrap()),
            ("CC_RVM_MODEL", model.to_str().unwrap()),
            ("ORT_DYLIB_PATH", dylib.to_str().unwrap()),
            ("CC_PDFIUM_DLL", pdfium.to_str().unwrap()),
            ("CC_CREDENTIALS_FILE", credentials.to_str().unwrap()),
        ]);
        let config = resolve_with(&env, Some(&cwd), Some(&exe));
        assert_eq!(config.ffmpeg_exe, overlay);
        assert_eq!(config.rvm_model, model);
        assert_eq!(config.ort_dylib, Some(dylib));
        assert_eq!(config.pdfium_dll, pdfium);
        assert_eq!(config.credentials_file, Some(credentials));
    }

    #[test]
    fn packaged_files_win_over_defaults_and_cwd_fallbacks() {
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("bin").join("cc-app.exe");
        let exe_dir = exe.parent().unwrap();
        let packaged_ffmpeg = exe_dir.join("ffmpeg.exe");
        let packaged_rvm = exe_dir.join("rvm_mobilenetv3_fp32.onnx");
        let packaged_ort = exe_dir.join("onnxruntime.dll");
        let packaged_pdfium = exe_dir.join("pdfium.dll");
        for path in [
            &packaged_ffmpeg,
            &packaged_rvm,
            &packaged_ort,
            &packaged_pdfium,
        ] {
            touch(path);
        }
        let cwd = tmp.path().join("repo").join("nested");
        std::fs::create_dir_all(&cwd).unwrap();
        touch(&cwd.join(DEFAULT_MODEL_REL));
        touch(&tmp.path().join("repo/vendor/pdfium/bin/pdfium.dll"));

        let config = resolve_with(&env_map(&[]), Some(&cwd), Some(&exe));
        assert_eq!(config.ffmpeg_exe, packaged_ffmpeg);
        assert_eq!(config.rvm_model, packaged_rvm);
        assert_eq!(config.ort_dylib, Some(packaged_ort));
        assert_eq!(config.pdfium_dll, packaged_pdfium);
    }

    #[test]
    fn defaults_and_test_seams_resolve_without_explicit_overrides() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("repo").join("nested");
        std::fs::create_dir_all(&cwd).unwrap();
        let cwd_model = cwd.join(DEFAULT_MODEL_REL);
        let cwd_pdfium = tmp.path().join("repo/vendor/pdfium/bin/pdfium.dll");
        touch(&cwd_model);
        touch(&cwd_pdfium);
        let ort = tmp
            .path()
            .join("repo/.venv/Lib/site-packages/onnxruntime/capi/onnxruntime.dll");
        touch(&ort);
        let model_dir = tmp.path().join("zonos-cache");
        let env = env_map(&[
            ("CC_ZONOS_MODEL_DIR", model_dir.to_str().unwrap()),
            ("CC_ZONOS_MIRROR_BASE_URL", "http://127.0.0.1:9/mirror//"),
            ("CC_ZONOS_EXTERNAL_PORT", "19999"),
            ("CC_ZONOS_START_TIMEOUT_MS", "2500"),
            ("CC_FAKE_TTS_DELAY_MS", "700"),
            ("CC_TTS_ENGINE", "fake"),
            ("CC_MATTE_ENGINE", "fake"),
            ("CC_EDGE_VOICE", "Yunxi"),
            ("CC_EDGE_ENDPOINT", "ws://127.0.0.1:1234/test"),
            ("CC_MIMO_BASE_URL", "http://127.0.0.1:4321/v1/"),
            ("CC_ZONOS_BASE_URL", " http://127.0.0.1:59999/ "),
            ("CC_ZONOS_SERVER", tmp.path().join("server.exe").to_str().unwrap()),
        ]);
        let config = resolve_with(&env, Some(&cwd), None);
        assert_eq!(config.ffmpeg_exe, PathBuf::from("ffmpeg"));
        assert_eq!(config.pdfium_dll, cwd_pdfium);
        assert_eq!(config.rvm_model, PathBuf::from(DEFAULT_MODEL_REL));
        assert_eq!(config.ort_dylib, Some(ort));
        assert_eq!(config.zonos_model_dir, model_dir);
        assert_eq!(config.zonos_mirror_base, "http://127.0.0.1:9/mirror");
        assert_eq!(config.zonos_external_port, 19999);
        assert_eq!(config.zonos_start_timeout, Duration::from_millis(2500));
        assert_eq!(config.fake_tts_delay_ms, Some(700));
        assert!(config.force_fake_tts);
        assert!(config.fake_matte);
        assert_eq!(config.edge_voice().unwrap(), EdgeVoice::Yunxi);
        assert_eq!(
            config.edge_endpoint().unwrap().as_deref(),
            Some("ws://127.0.0.1:1234/test")
        );
        assert_eq!(config.mimo_base_url, "http://127.0.0.1:4321/v1/");
        assert_eq!(
            config.zonos_base_url,
            Ok(Some("http://127.0.0.1:59999".to_string()))
        );
        assert_eq!(
            config.zonos_server_override,
            Some(tmp.path().join("server.exe"))
        );
    }

    #[test]
    fn default_values_match_the_adr_0004_contracts() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("empty");
        std::fs::create_dir_all(&cwd).unwrap();
        let config = resolve_with(&env_map(&[]), Some(&cwd), None);
        assert_eq!(config.ffmpeg_exe, PathBuf::from("ffmpeg"));
        assert_eq!(config.pdfium_dll, PathBuf::from("pdfium.dll"));
        assert_eq!(config.rvm_model, PathBuf::from(DEFAULT_MODEL_REL));
        assert_eq!(config.edge_voice().unwrap(), EdgeVoice::Xiaoxiao);
        assert_eq!(config.edge_endpoint().unwrap(), None);
        assert_eq!(config.mimo_base_url, crate::mimo::DEFAULT_BASE_URL);
        assert_eq!(
            config.zonos_mirror_base,
            zonos_model::ZONOS_MIRROR_BASE_URL
        );
        assert_eq!(config.zonos_base_url, Ok(None));
        assert_eq!(
            config.zonos_external_port,
            crate::zonos_server::DEFAULT_PORT
        );
        assert_eq!(
            config.zonos_start_timeout,
            crate::zonos_server::DEFAULT_START_TIMEOUT
        );
        assert!(!config.zonos_test_model_ready);
        assert_eq!(config.fake_tts_delay_ms, None);
        assert!(!config.force_fake_tts);
        assert!(!config.fake_matte);
    }

    #[test]
    fn invalid_unicode_and_voice_errors_are_preserved_as_config_errors() {
        #[cfg(windows)]
        let bad = {
            use std::os::windows::ffi::OsStringExt;
            OsString::from_wide(&[0xD800])
        };
        #[cfg(not(windows))]
        let bad = {
            use std::os::unix::ffi::OsStringExt;
            OsString::from_vec(vec![0xFF])
        };
        let mut env = env_map(&[]);
        env.insert("CC_EDGE_VOICE".into(), bad.clone());
        env.insert("CC_EDGE_ENDPOINT".into(), bad.clone());
        env.insert("CC_ZONOS_BASE_URL".into(), bad);
        let config = resolve_with(&env, None, None);
        assert!(config
            .edge_voice()
            .unwrap_err()
            .to_string()
            .contains("CC_EDGE_VOICE is not valid unicode"));
        assert!(config
            .edge_endpoint()
            .unwrap_err()
            .to_string()
            .contains("CC_EDGE_ENDPOINT is not valid unicode"));
        assert!(config.zonos_base_url.is_err());

        let mut invalid_voice = env_map(&[]);
        invalid_voice.insert("CC_EDGE_VOICE".into(), OsString::from("garbage"));
        let config = resolve_with(&invalid_voice, None, None);
        let err = config.edge_voice().unwrap_err();
        assert!(err.to_string().contains("garbage"), "{err}");
    }

    #[test]
    fn zonos_test_ready_seam_honors_only_exact_one_in_debug() {
        let mut env = env_map(&[]);
        env.insert("CC_ZONOS_TEST_MODEL_READY".into(), OsString::from("1"));
        let config = resolve_with(&env, None, None);
        assert_eq!(config.zonos_test_model_ready, cfg!(debug_assertions));

        env.insert("CC_ZONOS_TEST_MODEL_READY".into(), OsString::from("true"));
        let config = resolve_with(&env, None, None);
        assert!(!config.zonos_test_model_ready);
    }
}
