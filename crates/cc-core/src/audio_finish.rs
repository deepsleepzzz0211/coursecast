//! Audio finishing (ticket 07): bytes in → pipeline WAV bytes out.
//!
//! One module owns the private temp-file lifecycle, the ffmpeg argument arrays and the
//! EBU R128 multi-pass loudness pass so callers (ZONOS chunk ingest, ZONOS page
//! loudness, reference-audio ingest, Edge mp3 ingest) hand over bytes and receive
//! validated 24 kHz / mono / pcm_s16le WAV bytes without touching temp files or
//! re-checking the format.

use crate::error::{Error, Result};
use crate::ffmpeg;
use crate::runtime::RuntimeConfig;
use crate::wav;
use std::path::{Path, PathBuf};

/// How the payload should be finished before it enters the pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishOption {
    /// Transcode any audio payload into the pipeline format: 24 kHz / mono / pcm_s16le.
    PipelineWav,
    /// Pipeline format plus the EBU R128 loudness normalization (dynamic pass +
    /// measured linear trim, see [`ffmpeg::normalize_loudness_tts_wav_with`]).
    Loudness,
}

/// One input payload for [`finish`].
#[derive(Debug, Clone, Copy)]
pub struct AudioPayload<'a> {
    pub bytes: &'a [u8],
    /// Container hint for the private temp file (`wav`, `mp3`, `m4a`, …).
    pub extension: &'a str,
}

impl<'a> AudioPayload<'a> {
    /// WAV bytes (the server / engine output format).
    pub fn wav(bytes: &'a [u8]) -> Self {
        AudioPayload {
            bytes,
            extension: "wav",
        }
    }

    /// Arbitrary audio bytes with the extension of their original file so ffmpeg can
    /// probe containers that rely on the suffix (reference recordings).
    pub fn with_extension(bytes: &'a [u8], extension: &'a str) -> Self {
        let extension = extension.trim_start_matches('.');
        AudioPayload {
            bytes,
            extension: if extension.is_empty() {
                "bin"
            } else {
                extension
            },
        }
    }
}

fn is_pipeline_format(info: wav::WavInfo) -> bool {
    (info.sample_rate, info.channels, info.bits_per_sample) == (wav::TTS_SAMPLE_RATE, 1, 16)
}

fn mismatch(option: FinishOption, info: wav::WavInfo) -> Error {
    let what = match option {
        FinishOption::PipelineWav => "ffmpeg produced",
        FinishOption::Loudness => "loudness pass produced",
    };
    Error::InvalidWav(format!(
        "{what} {} Hz / {} ch / {} bit, expected 24000 Hz / 1 ch / 16 bit",
        info.sample_rate, info.channels, info.bits_per_sample
    ))
}

/// Private temp files for one finishing call; removed on every path.
struct TempFiles {
    src: Option<PathBuf>,
    dest: PathBuf,
}

impl TempFiles {
    fn new(runtime: &RuntimeConfig, extension: Option<&str>) -> Self {
        let id = uuid::Uuid::new_v4().simple();
        TempFiles {
            src: extension.map(|ext| runtime.temp_dir.join(format!("cc-finish-{id}.{ext}"))),
            dest: runtime.temp_dir.join(format!("cc-finish-{id}-out.wav")),
        }
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        if let Some(src) = &self.src {
            let _ = std::fs::remove_file(src);
        }
        let _ = std::fs::remove_file(&self.dest);
    }
}

/// Finish `input` into validated pipeline WAV bytes (24 kHz / mono / pcm_s16le) using
/// the runtime's temp dir and ffmpeg binary. Private temp files are removed on every
/// path, success or failure.
pub fn finish(
    runtime: &RuntimeConfig,
    input: AudioPayload<'_>,
    option: FinishOption,
) -> Result<Vec<u8>> {
    std::fs::create_dir_all(&runtime.temp_dir)?;
    let pair = TempFiles::new(runtime, Some(input.extension));
    let src = pair
        .src
        .as_ref()
        .expect("temp src path exists for byte input");
    std::fs::write(src, input.bytes).map_err(|e| Error::EngineFailure {
        engine: "audio".into(),
        message: format!("cannot write temp audio: {e}"),
    })?;
    finish_files(runtime, src, &pair.dest, option)?;
    let bytes = std::fs::read(&pair.dest).map_err(|e| Error::EngineFailure {
        engine: "audio".into(),
        message: format!("normalized wav missing: {e}"),
    })?;
    let info = wav::parse_wav(&bytes)?;
    if !is_pipeline_format(info) {
        // defensive: ffmpeg was told exactly this; a mismatch means a broken build
        return Err(mismatch(option, info));
    }
    Ok(bytes)
}

/// Finish an audio file already on disk (no copy through the caller) into validated
/// pipeline WAV bytes. Used by reference-audio ingest.
pub fn finish_file(runtime: &RuntimeConfig, src: &Path, option: FinishOption) -> Result<Vec<u8>> {
    std::fs::create_dir_all(&runtime.temp_dir)?;
    let pair = TempFiles::new(runtime, None);
    finish_files(runtime, src, &pair.dest, option)?;
    let bytes = std::fs::read(&pair.dest).map_err(|e| Error::EngineFailure {
        engine: "audio".into(),
        message: format!("normalized wav missing: {e}"),
    })?;
    let info = wav::parse_wav(&bytes)?;
    if !is_pipeline_format(info) {
        return Err(mismatch(option, info));
    }
    Ok(bytes)
}

fn finish_files(
    runtime: &RuntimeConfig,
    src: &Path,
    dest: &Path,
    option: FinishOption,
) -> Result<()> {
    match option {
        FinishOption::PipelineWav => ffmpeg::normalize_to_tts_wav_with(runtime, src, dest),
        FinishOption::Loudness => ffmpeg::normalize_loudness_tts_wav_with(runtime, src, dest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn runtime_in(tmp: &Path) -> RuntimeConfig {
        RuntimeConfig {
            temp_dir: tmp.to_path_buf(),
            ..RuntimeConfig::default()
        }
    }

    fn temp_entries(dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| entries.filter_map(|e| e.ok().map(|e| e.path())).collect())
            .unwrap_or_default()
    }

    #[test]
    fn pipeline_finish_transcodes_to_24k_mono_and_leaves_no_temp_files() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = runtime_in(tmp.path());
        // 44.1 kHz stereo payload: must become 24 kHz mono pcm_s16le.
        let samples: Vec<i16> = (0..4_410)
            .map(|i| ((i as f32 * 0.05).sin() * 6_000.0) as i16)
            .collect();
        let stereo: Vec<i16> = samples.iter().flat_map(|s| [*s, *s]).collect();
        let mut input = Vec::new();
        let data_len = (stereo.len() * 2) as u32;
        input.extend_from_slice(b"RIFF");
        input.extend_from_slice(&(36 + data_len).to_le_bytes());
        input.extend_from_slice(b"WAVE");
        input.extend_from_slice(b"fmt ");
        input.extend_from_slice(&16u32.to_le_bytes());
        input.extend_from_slice(&1u16.to_le_bytes());
        input.extend_from_slice(&2u16.to_le_bytes());
        input.extend_from_slice(&44_100u32.to_le_bytes());
        input.extend_from_slice(&(44_100u32 * 4).to_le_bytes());
        input.extend_from_slice(&4u16.to_le_bytes());
        input.extend_from_slice(&16u16.to_le_bytes());
        input.extend_from_slice(b"data");
        input.extend_from_slice(&data_len.to_le_bytes());
        for sample in stereo {
            input.extend_from_slice(&sample.to_le_bytes());
        }

        let out = finish(
            &runtime,
            AudioPayload::wav(&input),
            FinishOption::PipelineWav,
        )
        .unwrap();
        let info = wav::parse_wav(&out).unwrap();
        assert_eq!(
            (info.sample_rate, info.channels, info.bits_per_sample),
            (24_000, 1, 16)
        );
        assert!(info.duration_sec > 0.0);
        assert!(
            temp_entries(tmp.path()).is_empty(),
            "finish must remove its private temp files: {:?}",
            temp_entries(tmp.path())
        );
    }

    #[test]
    fn loudness_finish_lifts_a_quiet_page_toward_minus_16_lufs() {
        let tmp = tempfile::tempdir().unwrap();
        let runtime = runtime_in(tmp.path());
        // A quiet 24 kHz mono page (~-30 dBFS sine) with level drift: the loudness
        // pass must lift it toward -16 LUFS without clipping, byte-in/byte-out.
        let n = 24_000 * 3;
        let quiet: Vec<i16> = (0..n)
            .map(|i| {
                let t = i as f32 / 24_000.0;
                let fade = 1.0 - 0.6 * (i as f32 / n as f32);
                ((t * 2.0 * std::f32::consts::PI * 220.0).sin() * 1_200.0 * fade) as i16
            })
            .collect();
        let input = wav::encode_mono_pcm16(24_000, &quiet);

        let out = finish(&runtime, AudioPayload::wav(&input), FinishOption::Loudness).unwrap();
        let info = wav::parse_wav(&out).unwrap();
        assert_eq!(
            (info.sample_rate, info.channels, info.bits_per_sample),
            (24_000, 1, 16)
        );

        let probe = tmp.path().join("probe.wav");
        std::fs::write(&probe, &out).unwrap();
        let report = ffmpeg::run_capture_with(
            &runtime,
            &[
                "-hide_banner".into(),
                "-nostats".into(),
                "-i".into(),
                probe.to_string_lossy().into_owned(),
                "-af".into(),
                "ebur128=peak=true".into(),
                "-f".into(),
                "null".into(),
                "-".into(),
            ],
        )
        .unwrap();
        let integrated: f64 = report
            .split("Integrated loudness:")
            .nth(1)
            .and_then(|part| part.split("I:").nth(1))
            .and_then(|part| part.split("LUFS").next())
            .and_then(|value| value.trim().parse().ok())
            .expect("ebur128 report carries the integrated loudness");
        assert!(
            (integrated - ffmpeg::LOUDNESS_TARGET_LUFS).abs() <= 1.5,
            "finished page should land near -16 LUFS, got {integrated} LUFS"
        );
        std::fs::remove_file(&probe).unwrap();
        assert!(
            temp_entries(tmp.path()).is_empty(),
            "finish must remove its private temp files: {:?}",
            temp_entries(tmp.path())
        );
    }
}
