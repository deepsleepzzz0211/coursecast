//! ZONOS3-Mini local model cache (ticket 03).
//!
//! The model files live in a shared user-level cache directory (`CC_ZONOS_MODEL_DIR`
//! overrides it). `MODEL_FILES` is the fixed manifest: the three required GGUF
//! weights plus the 12 zh/en preset voices' audio, embedding and codes files, each
//! pinned by size and SHA-256. Downloads come only from hf-mirror.com, resume with
//! HTTP Range from a sibling `.part` file, and are atomically renamed into place
//! after checksum verification. Nothing here downloads implicitly: `prepare` is the
//! explicit prepare action and `inspect` only reads the disk.

use crate::error::{Error, Result};
use crate::stage;
use serde::Serialize;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Environment variable overriding the shared model cache directory.
pub const ZONOS_MODEL_DIR_ENV: &str = "CC_ZONOS_MODEL_DIR";
/// Environment variable overriding the mirror base URL (test seam; production uses
/// the fixed hf-mirror URL below).
pub const ZONOS_MIRROR_BASE_ENV: &str = "CC_ZONOS_MIRROR_BASE_URL";
/// Debug-build test seam for mock-server tests: skips the expensive full-manifest hash
/// in [`ensure_ready`]. Never honored by release builds; `inspect` itself always reads
/// and verifies the real cache.
pub const TEST_MODEL_READY_ENV: &str = "CC_ZONOS_TEST_MODEL_READY";
/// Only allowed distribution source for the ZONOS3-Mini model files.
pub const ZONOS_MIRROR_BASE_URL: &str = "https://hf-mirror.com/Zyphra/ZONOS3-Mini/resolve/main";
/// Model version directory name under the user cache.
pub const ZONOS_MODEL_CACHE_NAME: &str = "zonos3-mini";

/// One pinned file of the ZONOS model manifest.
#[derive(Debug, Clone, Copy)]
pub struct ModelFile {
    /// Path relative to the model cache root (also the path under the HF repo).
    pub path: &'static str,
    /// Exact expected size in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256 digest of the file.
    pub sha256: &'static str,
}

const DOWNLOAD_ATTEMPTS: u32 = 3;
const COPY_BUFFER_BYTES: usize = 64 * 1024;

/// Fixed model manifest: 3 required weights + 12 zh/en voices (audio/embedding/codes).
pub const MODEL_FILES: &[ModelFile] = &[
    ModelFile {
        path: "gguf/backbone-ptq.gguf",
        size: 663_150_624,
        sha256: "66fceb6d73a8c30bde80249e4112bb308380ab7f3384fa11c8e4048115e4ceec",
    },
    ModelFile {
        path: "gguf/zac-keep2.gguf",
        size: 452_325_440,
        sha256: "834e5b70b88294afc3c702a478487e0664dcc6b574c16fc6167d72444aabeafd",
    },
    ModelFile {
        path: "gguf/spk-encoder.gguf",
        size: 45_385_728,
        sha256: "9539f340b70be246005403b9c254732e180e85e0b3c57fb1973f0d6bc6c59bdc",
    },
    ModelFile {
        path: "gguf/voices/English/Cillian_en-Irish_M_1.codes.npy",
        size: 5928,
        sha256: "dadae1124c63cda7a0627fd282d54aa255a8800155eae1b9da54b08b345c2f10",
    },
    ModelFile {
        path: "gguf/voices/English/Cillian_en-Irish_M_1.embedding.npy",
        size: 896,
        sha256: "f3125fae2f679fb5c8128d308ddd02986fd7d914975d17cc6dadf9eb130b1061",
    },
    ModelFile {
        path: "gguf/voices/English/Cillian_en-Irish_M_1.wav",
        size: 852_644,
        sha256: "d43eda64c4928dfb30ecf547e4a00100b8f83ed0eb5c1e07116725794da72ea2",
    },
    ModelFile {
        path: "gguf/voices/English/Imogen_en-British_F_1.codes.npy",
        size: 7728,
        sha256: "c906f6c405c9078607fe9c54cf1b71ef0e112839490499e34bf8791ed1ad7e86",
    },
    ModelFile {
        path: "gguf/voices/English/Imogen_en-British_F_1.embedding.npy",
        size: 896,
        sha256: "683424b91faeade48c8a92e05e1c3679366abbba443ef62eccba8dc40de48e9e",
    },
    ModelFile {
        path: "gguf/voices/English/Imogen_en-British_F_1.wav",
        size: 1_117_244,
        sha256: "dde4691a6ccd95f4928fbbc4e2d49089824b264575bc0bf0ac4986dd2f8082c5",
    },
    ModelFile {
        path: "gguf/voices/English/Jett_en-energetic_M_1.codes.npy",
        size: 6608,
        sha256: "8f32e946509673ae422c37cc9b79957cb569f212360745f9110d343f6f1f9f2c",
    },
    ModelFile {
        path: "gguf/voices/English/Jett_en-energetic_M_1.embedding.npy",
        size: 896,
        sha256: "624b749d220dac7fdcda479b1964cb8f7de58c838c1357f2f0161dac06e34f48",
    },
    ModelFile {
        path: "gguf/voices/English/Jett_en-energetic_M_1.wav",
        size: 952_604,
        sha256: "107c8350f191d47401da6844158528d0f493cbf46be4dee6bb81dd71bc052619",
    },
    ModelFile {
        path: "gguf/voices/English/Morgana_en-witch_F_1.codes.npy",
        size: 12_448,
        sha256: "2f60227a9f7cdc6ce696548f4c28c199d3f5afeadf7317a1bde132575a1ed731",
    },
    ModelFile {
        path: "gguf/voices/English/Morgana_en-witch_F_1.embedding.npy",
        size: 896,
        sha256: "a817387697c43138639aa1e52a9e42d9f3a629655e0faea5ac8565eb8e57c091",
    },
    ModelFile {
        path: "gguf/voices/English/Morgana_en-witch_F_1.mp3",
        size: 329_812,
        sha256: "8fec617ca7a4044f930c108ded0daf814ca93e61d97a7df626373aa182240ece",
    },
    ModelFile {
        path: "gguf/voices/English/Rupert_en-British_M_1.codes.npy",
        size: 8048,
        sha256: "abf42171c7402fea5888ec350a50b64fd78777e44d7caf665c04e4e2b629fc79",
    },
    ModelFile {
        path: "gguf/voices/English/Rupert_en-British_M_1.embedding.npy",
        size: 896,
        sha256: "0c68e699376dbafdc1ab0fadc133f48e7df9cb33b3a7b80b05f42c5c0aad8fa7",
    },
    ModelFile {
        path: "gguf/voices/English/Rupert_en-British_M_1.wav",
        size: 1_164_284,
        sha256: "3743b94cfc35c004fb5c2bcc9c2a537b605e3e15d4677e2b5b811bc18d95151e",
    },
    ModelFile {
        path: "gguf/voices/English/Sakura_en-anime_F_1.codes.npy",
        size: 9168,
        sha256: "4b8c8288b45e1a3ff5aa3adc05a4af386f5889e9ab47902ff36f9daa8900ded2",
    },
    ModelFile {
        path: "gguf/voices/English/Sakura_en-anime_F_1.embedding.npy",
        size: 896,
        sha256: "daf3e82d2e6f2ce2fe90c73473a312a721295ae7f85763f99c87ee2f861063a9",
    },
    ModelFile {
        path: "gguf/voices/English/Sakura_en-anime_F_1.wav",
        size: 1_328_924,
        sha256: "01e8f47241546efd1223bd1cac09ea81f1d9ae2cf3148260f37413f05db40229",
    },
    ModelFile {
        path: "gguf/voices/English/Savannah_en-American_F_1.codes.npy",
        size: 6968,
        sha256: "f6e450fea8fa521c6be32b64fc61f48d6f9fd8301fe5759abd2315ce6ac946fb",
    },
    ModelFile {
        path: "gguf/voices/English/Savannah_en-American_F_1.embedding.npy",
        size: 896,
        sha256: "dd81587e66f96fb62da47ef13d5d867de464ca386a83f01b4403cdd19629ca6c",
    },
    ModelFile {
        path: "gguf/voices/English/Savannah_en-American_F_1.mp3",
        size: 183_527,
        sha256: "f8d5eaf8f6c18a0a3b452652da62d821f819d4e95f6347aa29986a503e219d14",
    },
    ModelFile {
        path: "gguf/voices/English/Thaddeus_en-announcervoice_M_1.codes.npy",
        size: 9368,
        sha256: "5c76de5bf16fd10282fced313c6c00a03fa2150b1df4c2382e19c6cbad65f179",
    },
    ModelFile {
        path: "gguf/voices/English/Thaddeus_en-announcervoice_M_1.embedding.npy",
        size: 896,
        sha256: "fc8e21356730988aa20da70123991404345e0bdbfe3afe31e6371d8d93095461",
    },
    ModelFile {
        path: "gguf/voices/English/Thaddeus_en-announcervoice_M_1.mp3",
        size: 247_474,
        sha256: "c7fc96a18645b129b1e55659379ba796f5cfd70a800068b977d37f1254e93c52",
    },
    ModelFile {
        path: "gguf/voices/English/Willow_en-asrm_F_1.codes.npy",
        size: 15_048,
        sha256: "29ca4c14c16bb09b2bc48bb93f2d5a56327558d64271e54ebd1f713a4204905b",
    },
    ModelFile {
        path: "gguf/voices/English/Willow_en-asrm_F_1.embedding.npy",
        size: 896,
        sha256: "6ebb84309f21f1dcbe6371e2355dc98f8ee3d0aee5850c305d06a73fe0a7c222",
    },
    ModelFile {
        path: "gguf/voices/English/Willow_en-asrm_F_1.wav",
        size: 2_193_284,
        sha256: "6a7574e4b91794390867027eb5c2c2a12f6cef557fc7d804b45f985144a50e5e",
    },
    ModelFile {
        path: "gguf/voices/English/Wyatt_en-American_M_1.codes.npy",
        size: 10_248,
        sha256: "7a854f9b66eefa9203a9f752c2a1ec808345b4d72ac34f8547ee776c58e4b72f",
    },
    ModelFile {
        path: "gguf/voices/English/Wyatt_en-American_M_1.embedding.npy",
        size: 896,
        sha256: "b39d377b653ebaca6bbd4ecd13c382fe16d81f0cfae27217d9b626e5589a0511",
    },
    ModelFile {
        path: "gguf/voices/English/Wyatt_en-American_M_1.ogg",
        size: 147_400,
        sha256: "92c17f6eff4c9612ece96f0efae6f74f8e6b381f8c851ce739cdf0854a5a5831",
    },
    ModelFile {
        path: "gguf/voices/Mandarin Chinese/Haoran_zh-energetic_M_1.codes.npy",
        size: 6608,
        sha256: "033e6e1acb03cacf2dc9278f752c43774224747e3aa91882113422ab35dbfbb6",
    },
    ModelFile {
        path: "gguf/voices/Mandarin Chinese/Haoran_zh-energetic_M_1.embedding.npy",
        size: 896,
        sha256: "b056f91bcbf4ffda432459f8c6a80b37cdc98cd82fd296e29cf2584325809c6c",
    },
    ModelFile {
        path: "gguf/voices/Mandarin Chinese/Haoran_zh-energetic_M_1.mp3",
        size: 173_914,
        sha256: "ddd027b458401d46f893d51e42cbd0c7d9634592a7401a43127c1a639215d6be",
    },
    ModelFile {
        path: "gguf/voices/Mandarin Chinese/Meilin_zh-energetic_F_1.codes.npy",
        size: 6888,
        sha256: "8a3b3aef695ca75788eea98d94d8580d2147c783f427e08cf4ed2d66ecf5c4c6",
    },
    ModelFile {
        path: "gguf/voices/Mandarin Chinese/Meilin_zh-energetic_F_1.embedding.npy",
        size: 896,
        sha256: "8430a2852291d874f327666d05bd15ee854a009cc54b9d3cdba9005d6bc7f59b",
    },
    ModelFile {
        path: "gguf/voices/Mandarin Chinese/Meilin_zh-energetic_F_1.wav",
        size: 993_764,
        sha256: "4200f7e397be1ff2a5dac9169daba8338af911e12cf47e925999016d65969612",
    },
];

/// Per-file state in `inspect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelFileState {
    Ready,
    Missing,
    Corrupt,
}

impl ModelFileState {
    pub fn as_str(self) -> &'static str {
        match self {
            ModelFileState::Ready => "ready",
            ModelFileState::Missing => "missing",
            ModelFileState::Corrupt => "corrupt",
        }
    }
}

/// One manifest file's observed disk state.
#[derive(Debug, Clone)]
pub struct ModelFileStatus {
    pub path: String,
    pub size: u64,
    pub sha256: String,
    pub state: ModelFileState,
    pub actual_size: Option<u64>,
    pub partial_bytes: u64,
}

/// Whole-manifest status.
#[derive(Debug, Clone)]
pub struct ModelStatus {
    pub model_dir: PathBuf,
    pub ready: bool,
    pub total_bytes: u64,
    pub ready_bytes: u64,
    pub files: Vec<ModelFileStatus>,
}

impl ModelStatus {
    fn from_files(model_dir: &Path, files: Vec<ModelFileStatus>, total_bytes: u64) -> Self {
        let ready = !files.is_empty() && files.iter().all(|f| f.state == ModelFileState::Ready);
        let ready_bytes = files
            .iter()
            .filter(|f| f.state == ModelFileState::Ready)
            .map(|f| f.size)
            .sum();
        Self {
            model_dir: model_dir.to_path_buf(),
            ready,
            total_bytes,
            ready_bytes,
            files,
        }
    }

    pub fn missing(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|f| f.state == ModelFileState::Missing)
            .map(|f| f.path.clone())
            .collect()
    }

    pub fn corrupt(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|f| f.state == ModelFileState::Corrupt)
            .map(|f| f.path.clone())
            .collect()
    }

    /// Human-readable guidance for a not-ready cache (includes the explicit prepare
    /// command and the App Step4 entry point). Used by `model_not_ready` errors.
    pub fn not_ready_guidance(&self) -> String {
        let missing = self.missing();
        let corrupt = self.corrupt();
        let mut parts = Vec::new();
        if !missing.is_empty() {
            parts.push(format!(
                "缺少 {} 个文件（如 {}）",
                missing.len(),
                missing[0]
            ));
        }
        if !corrupt.is_empty() {
            parts.push(format!("{} 个文件损坏（如 {}）", corrupt.len(), corrupt[0]));
        }
        if parts.is_empty() {
            parts.push("模型文件不完整".to_string());
        }
        format!(
            "{}；请运行 `cc-cli zonos_model_prepare --json` 或在 App Step4 下载模型（模型目录：{}）",
            parts.join("，"),
            self.model_dir.display()
        )
    }
}

/// Progress event emitted by an explicit prepare run.
#[derive(Debug, Clone, Serialize)]
pub struct ModelProgressEvent {
    /// `start` | `progress` | `done` | `failed`
    pub state: &'static str,
    /// File currently being downloaded, when applicable.
    pub file: Option<String>,
    /// Overall bytes already ready or downloaded (including resumed bytes).
    pub downloaded_bytes: u64,
    /// Sum of all manifest file sizes.
    pub total_bytes: u64,
    pub message: Option<String>,
}

pub type ModelProgressSink = Arc<dyn Fn(ModelProgressEvent) + Send + Sync>;

/// Result of an explicit prepare run.
#[derive(Debug, Clone)]
pub struct PrepareReport {
    /// Manifest paths actually transferred and verified in this run.
    pub downloaded: Vec<String>,
    /// Manifest paths already present with a matching checksum.
    pub skipped: Vec<String>,
    /// Bytes received from the mirror in this run.
    pub bytes_downloaded: u64,
    pub status: ModelStatus,
}

/// Shared user-level cache directory (overridable via `CC_ZONOS_MODEL_DIR`).
pub fn default_model_dir() -> PathBuf {
    let base = dirs::cache_dir()
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(PathBuf::from))
        .unwrap_or_else(std::env::temp_dir);
    base.join("coursecast")
        .join("models")
        .join(ZONOS_MODEL_CACHE_NAME)
}

/// Effective model cache directory for this process.
pub fn model_dir() -> PathBuf {
    crate::runtime::RuntimeConfig::from_env().zonos_model_dir
}

/// Effective mirror base URL: the fixed hf-mirror URL, or the test seam override.
pub fn mirror_base() -> String {
    crate::runtime::RuntimeConfig::from_env().zonos_mirror_base
}

/// Read-only status of the fixed manifest in `model_dir`.
pub fn inspect(model_dir: &Path) -> ModelStatus {
    inspect_files(model_dir, MODEL_FILES)
}

/// Verify the shared model cache is complete and matches the pinned manifest before
/// synthesis/preview. Never downloads; returns `model_not_ready` with prepare guidance
/// when any file is missing or corrupt.
pub fn ensure_ready() -> Result<()> {
    ensure_ready_in(&crate::runtime::RuntimeConfig::from_env())
}

/// Verify the model cache using an explicit runtime configuration.
pub fn ensure_ready_in(runtime: &crate::runtime::RuntimeConfig) -> Result<()> {
    if cfg!(debug_assertions) && runtime.zonos_test_model_ready {
        return Ok(());
    }
    let status = inspect(&runtime.zonos_model_dir);
    if status.ready {
        Ok(())
    } else {
        Err(Error::ModelNotReady {
            message: status.not_ready_guidance(),
        })
    }
}

/// Explicitly download/verify all missing or corrupt manifest files into `model_dir`.
pub fn prepare(model_dir: &Path, progress: Option<&ModelProgressSink>) -> Result<PrepareReport> {
    prepare_in(&crate::runtime::RuntimeConfig::from_env(), model_dir, progress)
}

/// Explicitly prepare the cache with an explicit runtime configuration (mirror URL).
pub fn prepare_in(
    runtime: &crate::runtime::RuntimeConfig,
    model_dir: &Path,
    progress: Option<&ModelProgressSink>,
) -> Result<PrepareReport> {
    prepare_files(model_dir, MODEL_FILES, &runtime.zonos_mirror_base, progress)
}

fn inspect_files(model_dir: &Path, files: &[ModelFile]) -> ModelStatus {
    let total_bytes = files.iter().map(|f| f.size).sum();
    let statuses = files
        .iter()
        .map(|file| inspect_one(model_dir, file))
        .collect::<Vec<_>>();
    ModelStatus::from_files(model_dir, statuses, total_bytes)
}

fn inspect_one(model_dir: &Path, file: &ModelFile) -> ModelFileStatus {
    let dest = model_dir.join(file.path);
    let partial_bytes = fs::metadata(part_path(&dest)).map(|m| m.len()).unwrap_or(0);
    let (state, actual_size) = match fs::metadata(&dest) {
        Ok(meta) if meta.is_file() => {
            let actual = meta.len();
            if actual == file.size && hash_file(&dest).is_ok_and(|h| h == file.sha256) {
                (ModelFileState::Ready, Some(actual))
            } else {
                (ModelFileState::Corrupt, Some(actual))
            }
        }
        // A directory sitting at a file path is corrupt, not missing.
        Ok(meta) => (ModelFileState::Corrupt, Some(meta.len())),
        Err(_) => (ModelFileState::Missing, None),
    };
    ModelFileStatus {
        path: file.path.to_string(),
        size: file.size,
        sha256: file.sha256.to_string(),
        state,
        actual_size,
        partial_bytes,
    }
}

fn part_path(dest: &Path) -> PathBuf {
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    dest.with_file_name(format!("{name}.part"))
}

fn hash_file(path: &Path) -> Result<String> {
    let hashed = stage::sha256_file(path)?;
    Ok(hashed.trim_start_matches("sha256:").to_string())
}

fn verify_file(path: &Path, file: &ModelFile) -> Result<()> {
    let actual = hash_file(path)?;
    if actual == file.sha256 {
        Ok(())
    } else {
        Err(Error::ModelNotReady {
            message: format!(
                "{} SHA-256 校验失败（期望 {}，实际 {}）；请运行 `cc-cli zonos_model_prepare --json` 重新下载",
                file.path, file.sha256, actual
            ),
        })
    }
}

fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn download_url(base_url: &str, path: &str) -> String {
    format!("{}/{}", base_url.trim_end_matches('/'), encode_path(path))
}

fn body_tail(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= 200 {
        trimmed.to_string()
    } else {
        let tail: String = trimmed
            .chars()
            .rev()
            .take(200)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("…{tail}")
    }
}

fn http_client() -> Result<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(15))
        .user_agent(concat!("CourseCast/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| Error::ModelNotReady {
            message: format!("无法创建下载客户端：{e}"),
        })
}

fn emit_progress(
    sink: Option<&ModelProgressSink>,
    state: &'static str,
    file: Option<String>,
    downloaded_bytes: u64,
    total_bytes: u64,
    message: Option<String>,
) {
    if let Some(sink) = sink {
        sink(ModelProgressEvent {
            state,
            file,
            downloaded_bytes,
            total_bytes,
            message,
        });
    }
}

fn prepare_files(
    model_dir: &Path,
    files: &[ModelFile],
    base_url: &str,
    progress: Option<&ModelProgressSink>,
) -> Result<PrepareReport> {
    let status = inspect_files(model_dir, files);
    let total_bytes = status.total_bytes;
    let mut completed_bytes = status.ready_bytes;
    let mut downloaded = Vec::new();
    let mut skipped = Vec::new();
    let mut bytes_downloaded = 0u64;

    emit_progress(
        progress,
        "start",
        None,
        completed_bytes,
        total_bytes,
        Some(format!("准备 ZONOS 模型（{} 个文件）", files.len())),
    );

    let client = http_client()?;
    let mut final_files = status.files.clone();
    for (index, file) in files.iter().enumerate() {
        if status.files[index].state == ModelFileState::Ready {
            skipped.push(file.path.to_string());
            continue;
        }
        let dest = model_dir.join(file.path);
        let file_base = completed_bytes;
        let mut last_percent = if total_bytes == 0 {
            100
        } else {
            completed_bytes.saturating_mul(100) / total_bytes
        };
        let mut on_bytes = |in_file: u64| {
            let overall = file_base.saturating_add(in_file);
            let percent = if total_bytes == 0 {
                100
            } else {
                overall.saturating_mul(100) / total_bytes
            };
            if percent > last_percent || overall >= total_bytes {
                last_percent = percent;
                emit_progress(
                    progress,
                    "progress",
                    Some(file.path.to_string()),
                    overall,
                    total_bytes,
                    Some(format!("下载 {}", file.path)),
                );
            }
        };
        match download_file(&client, base_url, file, &dest, &mut on_bytes) {
            Ok(bytes) => {
                bytes_downloaded += bytes;
                completed_bytes = completed_bytes.saturating_add(file.size);
                downloaded.push(file.path.to_string());
                let state = &mut final_files[index];
                state.state = ModelFileState::Ready;
                state.actual_size = Some(file.size);
                state.partial_bytes = 0;
                emit_progress(
                    progress,
                    "progress",
                    Some(file.path.to_string()),
                    completed_bytes,
                    total_bytes,
                    Some(format!("已下载并校验 {}", file.path)),
                );
            }
            Err(err) => {
                emit_progress(
                    progress,
                    "failed",
                    Some(file.path.to_string()),
                    completed_bytes,
                    total_bytes,
                    Some(err.to_string()),
                );
                return Err(err);
            }
        }
    }
    let final_status = ModelStatus::from_files(model_dir, final_files, total_bytes);
    emit_progress(
        progress,
        "done",
        None,
        final_status.ready_bytes,
        total_bytes,
        Some("ZONOS 模型已就绪".to_string()),
    );
    Ok(PrepareReport {
        downloaded,
        skipped,
        bytes_downloaded,
        status: final_status,
    })
}

fn replace_file(part: &Path, dest: &Path) -> Result<()> {
    match fs::rename(part, dest) {
        Ok(()) => Ok(()),
        Err(first) => {
            if dest.exists() {
                fs::remove_file(dest)?;
                fs::rename(part, dest)?;
                Ok(())
            } else {
                Err(Error::Io(first))
            }
        }
    }
}

fn download_file(
    client: &reqwest::blocking::Client,
    base_url: &str,
    file: &ModelFile,
    dest: &Path,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<u64> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let part = part_path(dest);
    let mut transferred = 0u64;
    let mut last_error = String::new();

    for _attempt in 0..DOWNLOAD_ATTEMPTS {
        let mut part_len = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if part_len > file.size {
            let _ = fs::remove_file(&part);
            part_len = 0;
        }
        if part_len == file.size && file.size > 0 {
            match verify_file(&part, file) {
                Ok(()) => {
                    replace_file(&part, dest)?;
                    return Ok(transferred);
                }
                Err(_err) => {
                    let _ = fs::remove_file(&part);
                    part_len = 0;
                }
            }
        }

        let url = download_url(base_url, file.path);
        let mut request = client.get(&url);
        if part_len > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={part_len}-"));
        }
        let response = match request.send() {
            Ok(response) => response,
            Err(err) => {
                last_error = format!("请求 {url} 失败：{err}");
                continue;
            }
        };
        let status = response.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            let _ = fs::remove_file(&part);
            last_error = format!("{url} 拒绝断点续传（HTTP 416），已清除 .part 重试");
            continue;
        }
        if !status.is_success() {
            let code = status.as_u16();
            let detail = response.text().unwrap_or_default();
            last_error = format!("{url} 返回 HTTP {code}：{}", body_tail(&detail));
            if !(status.is_server_error() || code == 408 || code == 429) {
                break;
            }
            continue;
        }

        let resuming = status == reqwest::StatusCode::PARTIAL_CONTENT && part_len > 0;
        let mut out = if resuming {
            OpenOptions::new().append(true).open(&part)?
        } else {
            File::create(&part)?
        };
        let mut current = if resuming { part_len } else { 0 };
        let mut reader = response;
        let mut buf = [0u8; COPY_BUFFER_BYTES];
        let mut read_failure = None;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    out.write_all(&buf[..n])?;
                    current += n as u64;
                    transferred += n as u64;
                    on_bytes(current);
                }
                Err(err) => {
                    read_failure = Some(err.to_string());
                    break;
                }
            }
        }
        drop(out);
        if let Some(reason) = read_failure {
            last_error = format!("下载 {url} 中断：{reason}");
            continue;
        }
        let actual_len = fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if actual_len != file.size {
            last_error = format!("下载 {} 不完整：{actual_len}/{} 字节", file.path, file.size);
            if actual_len > file.size {
                let _ = fs::remove_file(&part);
            }
            continue;
        }
        if let Err(err) = verify_file(&part, file) {
            let _ = fs::remove_file(&part);
            return Err(err);
        }
        replace_file(&part, dest)?;
        return Ok(transferred);
    }

    Err(Error::ModelNotReady {
        message: format!(
            "下载 {} 失败（已重试 {DOWNLOAD_ATTEMPTS} 次）：{last_error}；请运行 `cc-cli zonos_model_prepare --json` 重试（断点文件会保留）",
            file.path
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    fn file(rel: &str, content: &[u8]) -> ModelFile {
        let hashed = stage::sha256_hex(content);
        ModelFile {
            path: Box::leak(rel.to_string().into_boxed_str()),
            size: content.len() as u64,
            sha256: Box::leak(
                hashed
                    .trim_start_matches("sha256:")
                    .to_string()
                    .into_boxed_str(),
            ),
        }
    }

    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;

    async fn mount_responder(
        responder: impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static,
    ) -> (MockServer, Seen) {
        let server = MockServer::start().await;
        let seen: Seen = Arc::new(Mutex::new(Vec::new()));
        let seen_in = Arc::clone(&seen);
        let responder = Arc::new(responder);
        let responder_in = Arc::clone(&responder);
        server
            .register(
                Mock::given(method("GET")).respond_with(move |req: &Request| {
                    let range = req
                        .headers
                        .get("range")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_string);
                    seen_in
                        .lock()
                        .unwrap()
                        .push((req.url.path().to_string(), range));
                    responder_in(req)
                }),
            )
            .await;
        (server, seen)
    }

    async fn blocking_prepare(
        dir: PathBuf,
        files: Vec<ModelFile>,
        base: String,
    ) -> Result<PrepareReport> {
        tokio::task::spawn_blocking(move || prepare_files(&dir, &files, &base, None))
            .await
            .unwrap()
    }

    #[test]
    fn manifest_pins_three_weights_and_twelve_voices() {
        assert_eq!(MODEL_FILES.len(), 3 + 12 * 3);
        let weights: Vec<&str> = MODEL_FILES
            .iter()
            .map(|f| f.path)
            .filter(|p| !p.starts_with("gguf/voices/"))
            .collect();
        assert_eq!(
            weights,
            vec![
                "gguf/backbone-ptq.gguf",
                "gguf/zac-keep2.gguf",
                "gguf/spk-encoder.gguf"
            ]
        );
        let mut unique = std::collections::BTreeSet::new();
        for f in MODEL_FILES {
            assert!(unique.insert(f.path), "duplicate manifest path {}", f.path);
            assert!(f.size > 0, "{}", f.path);
            assert_eq!(f.sha256.len(), 64, "{}", f.path);
            assert!(f.sha256.bytes().all(|b| b.is_ascii_hexdigit()));
            assert!(!f.path.contains("..") && !f.path.starts_with('/'));
        }
        let voices: std::collections::BTreeSet<&str> = MODEL_FILES
            .iter()
            .filter_map(|f| f.path.strip_prefix("gguf/voices/"))
            .filter_map(|rest| rest.split('/').nth(1))
            .map(|name| name.split('_').next().unwrap_or(name))
            .collect();
        assert_eq!(voices.len(), 12, "voices: {voices:?}");
        for voice in [
            "Cillian", "Imogen", "Jett", "Morgana", "Rupert", "Sakura", "Savannah", "Thaddeus",
            "Willow", "Wyatt",
        ] {
            assert!(voices.contains(voice), "missing voice {voice}");
        }
        assert!(voices.contains("Haoran") && voices.contains("Meilin"));
        assert!(ZONOS_MIRROR_BASE_URL.starts_with("https://hf-mirror.com/"));
        assert!(!ZONOS_MIRROR_BASE_URL.contains("huggingface.co"));
    }

    #[test]
    fn default_mirror_is_hf_mirror_and_model_dir_env_overrides() {
        let _guard = crate::test_env_lock();
        let original_mirror = std::env::var_os(ZONOS_MIRROR_BASE_ENV);
        std::env::remove_var(ZONOS_MIRROR_BASE_ENV);
        assert_eq!(mirror_base(), ZONOS_MIRROR_BASE_URL);
        let original_dir = std::env::var_os(ZONOS_MODEL_DIR_ENV);
        let tmp = tempfile::tempdir().unwrap();
        std::env::set_var(ZONOS_MODEL_DIR_ENV, tmp.path());
        assert_eq!(model_dir(), tmp.path());
        match original_dir {
            Some(value) => std::env::set_var(ZONOS_MODEL_DIR_ENV, value),
            None => std::env::remove_var(ZONOS_MODEL_DIR_ENV),
        }
        match original_mirror {
            Some(value) => std::env::set_var(ZONOS_MIRROR_BASE_ENV, value),
            None => std::env::remove_var(ZONOS_MIRROR_BASE_ENV),
        }
    }

    #[tokio::test]
    async fn full_download_lands_files_verifies_checksums_and_skips_on_rerun() {
        let tmp = tempfile::tempdir().unwrap();
        let files = vec![
            file("gguf/a.bin", b"first payload"),
            file("gguf/voices/Mandarin Chinese/v.wav", b"second payload!"),
        ];
        let (server, seen) = mount_responder(|req| {
            if req.url.path().ends_with("/a.bin") {
                ResponseTemplate::new(200).set_body_bytes(b"first payload".to_vec())
            } else if req.url.path().ends_with("/Mandarin%20Chinese/v.wav") {
                ResponseTemplate::new(200).set_body_bytes(b"second payload!".to_vec())
            } else {
                ResponseTemplate::new(404)
            }
        })
        .await;

        let report = blocking_prepare(tmp.path().to_path_buf(), files.clone(), server.uri())
            .await
            .unwrap();
        assert_eq!(report.downloaded, vec![files[0].path, files[1].path]);
        assert!(report.skipped.is_empty());
        assert_eq!(report.bytes_downloaded, 13 + 15);
        assert!(report.status.ready);
        assert_eq!(
            fs::read(tmp.path().join("gguf/a.bin")).unwrap(),
            b"first payload"
        );
        assert_eq!(
            fs::read(tmp.path().join("gguf/voices/Mandarin Chinese/v.wav")).unwrap(),
            b"second payload!"
        );
        assert!(!tmp.path().join("gguf/a.bin.part").exists());
        let seen_paths: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|(p, _)| p.clone())
            .collect();
        assert_eq!(seen_paths.len(), 2, "{seen_paths:?}");
        assert!(seen_paths.iter().all(|p| p.starts_with("/gguf/")));
        assert!(seen
            .lock()
            .unwrap()
            .iter()
            .all(|(_, range)| range.is_none()));

        // second run skips both verified files without touching the mirror
        let report2 = blocking_prepare(tmp.path().to_path_buf(), files.clone(), server.uri())
            .await
            .unwrap();
        assert!(report2.downloaded.is_empty());
        assert_eq!(report2.skipped, vec![files[0].path, files[1].path]);
        assert_eq!(report2.bytes_downloaded, 0);
        assert_eq!(seen.lock().unwrap().len(), 2, "no HTTP requests on skip");
    }

    #[tokio::test]
    async fn partial_part_file_resumes_with_range_header() {
        let tmp = tempfile::tempdir().unwrap();
        let content = b"0123456789abcdef";
        let files = vec![file("gguf/backbone.gguf", content)];
        let dest = tmp.path().join("gguf/backbone.gguf");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(tmp.path().join("gguf/backbone.gguf.part"), &content[..6]).unwrap();

        let (server, seen) = mount_responder(|req| {
            let expected = "bytes=6-";
            let got = req
                .headers
                .get("range")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if got == expected {
                ResponseTemplate::new(206).set_body_bytes(content[6..].to_vec())
            } else {
                ResponseTemplate::new(400).set_body_string("missing Range header")
            }
        })
        .await;

        let report = blocking_prepare(tmp.path().to_path_buf(), files.clone(), server.uri())
            .await
            .unwrap();
        assert_eq!(report.downloaded, vec![files[0].path]);
        assert_eq!(report.bytes_downloaded, 10);
        assert_eq!(fs::read(&dest).unwrap(), content);
        assert!(!tmp.path().join("gguf/backbone.gguf.part").exists());
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].1.as_deref(), Some("bytes=6-"));
    }

    #[tokio::test]
    async fn checksum_failure_keeps_not_ready_removes_part_and_keeps_ready_files() {
        let tmp = tempfile::tempdir().unwrap();
        let good = file("gguf/good.bin", b"good content");
        let bad = file("gguf/bad.bin", b"expected content");
        let bad_dest = tmp.path().join("gguf/bad.bin");
        fs::create_dir_all(bad_dest.parent().unwrap()).unwrap();
        fs::write(tmp.path().join("gguf/good.bin"), b"good content").unwrap();

        let (server, seen) = mount_responder(|req| {
            if req.url.path().ends_with("/bad.bin") {
                ResponseTemplate::new(200).set_body_bytes(b"wrongful content".to_vec())
            } else {
                ResponseTemplate::new(500)
            }
        })
        .await;

        let err = blocking_prepare(tmp.path().to_path_buf(), vec![good, bad], server.uri())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "model_not_ready", "{err}");
        assert!(err.to_string().contains("SHA-256"), "{err}");
        assert!(!bad_dest.exists(), "failed download must not land");
        assert!(
            !tmp.path().join("gguf/bad.bin.part").exists(),
            "checksum failure must remove the bad .part"
        );
        assert_eq!(
            fs::read(tmp.path().join("gguf/good.bin")).unwrap(),
            b"good content",
            "already-ready files must not be touched"
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "only the missing file is fetched"
        );
        let status = inspect_files(tmp.path(), &[good, bad]);
        assert!(!status.ready);
        assert_eq!(
            status.files[0].state,
            ModelFileState::Ready,
            "good file stays ready"
        );
        assert_eq!(
            status.files[1].state,
            ModelFileState::Missing,
            "bad file was never landed"
        );
    }

    #[tokio::test]
    async fn corrupt_existing_file_is_reported_corrupt_and_replaced_by_download() {
        let tmp = tempfile::tempdir().unwrap();
        let content = b"right bytes";
        let f = file("gguf/x.bin", content);
        let dest = tmp.path().join("gguf/x.bin");
        fs::create_dir_all(dest.parent().unwrap()).unwrap();
        fs::write(&dest, b"wrong bytes").unwrap();
        let status = inspect_files(tmp.path(), std::slice::from_ref(&f));
        assert_eq!(status.files[0].state, ModelFileState::Corrupt);
        assert_eq!(status.files[0].actual_size, Some(11));
        assert_eq!(status.corrupt(), vec!["gguf/x.bin"]);
        assert!(!status.ready);

        let (server, seen) =
            mount_responder(|_| ResponseTemplate::new(200).set_body_bytes(content.to_vec())).await;
        let report = blocking_prepare(tmp.path().to_path_buf(), vec![f], server.uri())
            .await
            .unwrap();
        assert_eq!(report.downloaded, vec![f.path]);
        assert_eq!(fs::read(&dest).unwrap(), content);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert!(report.status.ready);
    }

    #[tokio::test]
    async fn network_failure_retries_and_resumes_from_received_prefix() {
        let tmp = tempfile::tempdir().unwrap();
        let content = b"the quick brown fox jumps over the lazy dog";
        let files = vec![file("gguf/retry.bin", content)];
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let (server, seen) = mount_responder(move |req| {
            let n = calls_in.fetch_add(1, Ordering::SeqCst);
            let range = req
                .headers
                .get("range")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            match n {
                // first response is a truncated transfer (only the first 10 bytes)
                0 => {
                    assert!(range.is_empty());
                    ResponseTemplate::new(200).set_body_bytes(content[..10].to_vec())
                }
                // automatic retry must continue from the partial file with Range
                1 => {
                    assert_eq!(range, "bytes=10-");
                    ResponseTemplate::new(206).set_body_bytes(content[10..].to_vec())
                }
                _ => ResponseTemplate::new(500),
            }
        })
        .await;

        let report = blocking_prepare(tmp.path().to_path_buf(), files.clone(), server.uri())
            .await
            .unwrap();
        assert_eq!(report.downloaded, vec![files[0].path]);
        assert!(report.status.ready);
        assert_eq!(
            fs::read(tmp.path().join("gguf/retry.bin")).unwrap(),
            content
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].1.as_deref(), Some("bytes=10-"));
    }

    #[tokio::test]
    async fn network_failure_returns_structured_error_and_keeps_partial_for_resume() {
        let tmp = tempfile::tempdir().unwrap();
        let content = b"will be resumed later";
        let files = vec![file("gguf/net.bin", content)];
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let (server, _seen) = mount_responder(move |_| {
            calls_in.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(503).set_body_string("mirror busy")
        })
        .await;

        let err = blocking_prepare(tmp.path().to_path_buf(), files.clone(), server.uri())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "model_not_ready", "{err}");
        assert!(err.to_string().contains("HTTP 503"), "{err}");
        assert!(err.to_string().contains("断点"), "{err}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            DOWNLOAD_ATTEMPTS as usize,
            "network failures are retried"
        );
        assert!(!tmp.path().join("gguf/net.bin").exists());
        let status = inspect_files(tmp.path(), &files);
        assert!(!status.ready);
        assert_eq!(status.files[0].state, ModelFileState::Missing);

        // a pre-existing partial file is kept across a failed prepare call
        fs::create_dir_all(tmp.path().join("gguf")).unwrap();
        fs::write(tmp.path().join("gguf/net.bin.part"), &content[..4]).unwrap();
        let _ = blocking_prepare(tmp.path().to_path_buf(), files, server.uri()).await;
        assert_eq!(
            fs::read(tmp.path().join("gguf/net.bin.part")).unwrap(),
            &content[..4],
            "failed network call must preserve the resume partial"
        );
    }

    #[tokio::test]
    async fn http_404_is_not_retried_and_reports_body() {
        let tmp = tempfile::tempdir().unwrap();
        let files = vec![file("gguf/missing.bin", b"x")];
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_in = Arc::clone(&calls);
        let (server, _seen) = mount_responder(move |_| {
            calls_in.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(404).set_body_string("not found on mirror")
        })
        .await;
        let err = blocking_prepare(tmp.path().to_path_buf(), files, server.uri())
            .await
            .unwrap_err();
        assert_eq!(err.code(), "model_not_ready");
        assert!(err.to_string().contains("HTTP 404"), "{err}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn progress_events_report_start_progress_and_done() {
        let tmp = tempfile::tempdir().unwrap();
        let files = vec![file("gguf/p.bin", b"progress bytes")];
        let (server, _seen) = mount_responder(|_| {
            ResponseTemplate::new(200).set_body_bytes(b"progress bytes".to_vec())
        })
        .await;
        let events = Arc::new(Mutex::new(Vec::<Value>::new()));
        let sink: ModelProgressSink = {
            let events = Arc::clone(&events);
            Arc::new(move |event| {
                events
                    .lock()
                    .unwrap()
                    .push(serde_json::to_value(&event).unwrap());
            })
        };
        let dir = tmp.path().to_path_buf();
        let base = server.uri();
        let report =
            tokio::task::spawn_blocking(move || prepare_files(&dir, &files, &base, Some(&sink)))
                .await
                .unwrap()
                .unwrap();
        assert!(report.status.ready);
        let events = events.lock().unwrap();
        assert!(events.first().unwrap()["state"] == "start", "{events:?}");
        assert!(
            events
                .iter()
                .any(|e| e["state"] == "progress" && e["total_bytes"] == 14),
            "{events:?}"
        );
        let done = events.last().unwrap();
        assert_eq!(done["state"], "done");
        assert_eq!(done["downloaded_bytes"], 14);
    }
}
