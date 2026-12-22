//! ffmpeg invocation. Spec MCP 权限边界: "ffmpeg 一律参数数组调用，绝不拼 shell 字符串" —
//! `Command::new("ffmpeg").args(...)` never goes through a shell.

use crate::error::{Error, Result};
use std::path::Path;
use std::process::Command;

/// The ffmpeg binary to spawn: `CC_FFMPEG` (absolute path) overrides the PATH
/// lookup — packaged builds pin their bundled minimal build this way, dev
/// checkouts keep plain `ffmpeg` (same pattern as CC_RVM_MODEL / CC_PDFIUM_DLL).
pub(crate) fn ffmpeg_exe() -> std::ffi::OsString {
    std::env::var_os("CC_FFMPEG")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "ffmpeg".into())
}

/// Transcode any audio file into the pipeline wav format: 24kHz / mono / pcm_s16le
/// (spec "TTS 主引擎" — 与输出采样率一致，音轨拼接无需重采样). Shared by the
/// reference-audio ingest (ticket 05) and the SAPI output normalization (ticket 06).
/// Argument array only, never a shell string (spec 权限边界).
pub fn normalize_to_tts_wav(src: &Path, dest: &Path) -> Result<()> {
    let args: Vec<String> = [
        "-y",
        "-i",
        src.to_str().expect("input paths are valid unicode"),
        "-vn",
        "-ac",
        "1",
        "-ar",
        "24000",
        "-acodec",
        "pcm_s16le",
        "-f",
        "wav",
        dest.to_str().expect("output paths are valid unicode"),
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    run(&args)
}

/// Page loudness normalization for synthesized speech: one dynamic EBU R128 pass
/// (`loudnorm`, I=-16 LUFS, TP=-1.5 dBFS, LRA=3 LU) evens out the long within-page
/// level drift local models show, then a measured linear trim lands the integrated
/// loudness on -16 LUFS without letting the true peak cross -1.5 dBFS. Output stays
/// 24 kHz mono pcm_s16le. Argument array only, never a shell string.
pub const LOUDNESS_TARGET_LUFS: f64 = -16.0;
/// True-peak ceiling for the loudness normalization (dBFS).
pub const LOUDNESS_TRUE_PEAK_DB: f64 = -1.5;
/// Loudness range target for the dynamic pass (LU): tight enough to flatten the
/// within-page fade, loose enough to keep normal speech dynamics.
pub const LOUDNESS_RANGE_LU: f64 = 3.0;

pub fn normalize_loudness_tts_wav(src: &Path, dest: &Path) -> Result<()> {
    let tmp =
        std::env::temp_dir().join(format!("cc-loudness-{}.wav", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        // 1. dynamic pass: flattens within-page drift and lifts quiet pages
        let dynamic_filter = format!(
            "loudnorm=I={LOUDNESS_TARGET_LUFS}:TP={LOUDNESS_TRUE_PEAK_DB}:LRA={LOUDNESS_RANGE_LU}"
        );
        run(&[
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-i".into(),
            src.to_str().expect("input paths are valid unicode").into(),
            "-af".into(),
            dynamic_filter,
            "-ar".into(),
            "24000".into(),
            "-ac".into(),
            "1".into(),
            "-c:a".into(),
            "pcm_s16le".into(),
            "-f".into(),
            "wav".into(),
            tmp.to_str().expect("temp paths are valid unicode").into(),
        ])?;
        // 2. measure the pass output: the dynamic pass alone can land a few LU off
        let report = run_capture(&[
            "-hide_banner".into(),
            "-nostats".into(),
            "-i".into(),
            tmp.to_str().expect("temp paths are valid unicode").into(),
            "-af".into(),
            "ebur128=peak=true".into(),
            "-f".into(),
            "null".into(),
            "-".into(),
        ])?;
        let (integrated, peak) = parse_loudness_report(&report).ok_or_else(|| Error::Ffmpeg {
            stderr: format!(
                "cannot parse ebur128 loudness report: {}",
                report_tail(&report)
            ),
        })?;
        // 3. linear trim to the target, capped so the true peak stays under the ceiling
        let gain = (LOUDNESS_TARGET_LUFS - integrated).min(LOUDNESS_TRUE_PEAK_DB - peak);
        let trim_filter = format!(
            "volume={gain:.2}dB,alimiter=limit={:.2}:level=disabled",
            10f64.powf(LOUDNESS_TRUE_PEAK_DB / 20.0)
        );
        run(&[
            "-y".into(),
            "-v".into(),
            "error".into(),
            "-i".into(),
            tmp.to_str().expect("temp paths are valid unicode").into(),
            "-af".into(),
            trim_filter,
            "-ar".into(),
            "24000".into(),
            "-ac".into(),
            "1".into(),
            "-c:a".into(),
            "pcm_s16le".into(),
            "-f".into(),
            "wav".into(),
            dest.to_str()
                .expect("output paths are valid unicode")
                .into(),
        ])
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Parse the summary of `ebur128=peak=true`: `Integrated loudness: I: <x> LUFS` and
/// `True peak: Peak: <x> dBFS`.
fn parse_loudness_report(stderr: &str) -> Option<(f64, f64)> {
    let integrated_part = stderr.split("Integrated loudness:").nth(1)?;
    let integrated = integrated_part
        .split("I:")
        .nth(1)?
        .split("LUFS")
        .next()?
        .trim()
        .parse::<f64>()
        .ok()?;
    let peak_part = stderr.split("True peak:").nth(1)?;
    let peak = peak_part
        .split("Peak:")
        .nth(1)?
        .split("dBFS")
        .next()?
        .trim()
        .parse::<f64>()
        .ok()?;
    Some((integrated, peak))
}

fn report_tail(text: &str) -> String {
    let lines: Vec<&str> = text.lines().rev().take(6).collect();
    lines.into_iter().rev().collect::<Vec<_>>().join("\n")
}

/// Run `ffmpeg` and return its captured stderr (filters such as `ebur128` report
/// measurements there). Argument array only, never a shell string.
pub fn run_capture(args: &[String]) -> Result<String> {
    let out = Command::new(ffmpeg_exe())
        .args(args)
        .output()
        .map_err(|e| Error::Ffmpeg {
            stderr: format!("failed to spawn ffmpeg: {e}"),
        })?;
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        return Err(Error::Ffmpeg {
            stderr: report_tail(&stderr),
        });
    }
    Ok(stderr)
}

/// Run `ffmpeg` with the given argument array. On failure the error carries the tail of
/// stderr; on success stderr is discarded.
pub fn run(args: &[String]) -> Result<()> {
    let out = Command::new(ffmpeg_exe())
        .args(args)
        .output()
        .map_err(|e| Error::Ffmpeg {
            stderr: format!("failed to spawn ffmpeg: {e}"),
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail: Vec<&str> = stderr.lines().rev().take(10).collect();
        let tail: String = tail.into_iter().rev().collect::<Vec<_>>().join("\n");
        return Err(Error::Ffmpeg { stderr: tail });
    }
    Ok(())
}

/// ffmpeg version token parsed from the first line of `ffmpeg -version`, e.g.
/// `8.1.1-full_build-www.gyan.dev`. Part of the render input fingerprint
/// (PRD §6.6.1: render 指纹含 ffmpeg 版本).
pub fn version() -> Result<String> {
    let out = Command::new(ffmpeg_exe())
        .arg("-version")
        .output()
        .map_err(|e| Error::Ffmpeg {
            stderr: format!("failed to spawn ffmpeg: {e}"),
        })?;
    if !out.status.success() {
        return Err(Error::Ffmpeg {
            stderr: "ffmpeg -version failed".into(),
        });
    }
    let first = String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    let tokens: Vec<&str> = first.split_whitespace().collect();
    if tokens.len() > 2 && tokens[0] == "ffmpeg" && tokens[1] == "version" {
        Ok(tokens[2].to_string())
    } else {
        Ok(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CC_FFMPEG pins the spawned binary: a nonexistent path surfaces the path in
    /// the spawn error — packaged builds rely on this seam (ticket 14).
    #[test]
    fn cc_ffmpeg_env_pins_the_binary() {
        std::env::set_var("CC_FFMPEG", "Z:/definitely/not/ffmpeg.exe");
        let err = run(&["-version".to_string()]).unwrap_err();
        std::env::remove_var("CC_FFMPEG");
        assert!(err.to_string().contains("failed to spawn"), "{err}"); // 到达 Err 即证明缝生效：PATH 里的真 ffmpeg 会返回 Ok
    }
}
