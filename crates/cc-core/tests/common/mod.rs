//! Shared integration-test helpers.

use std::sync::OnceLock;

/// SAPI synthesizes with the system default installed voice. GitHub's Windows runner
/// only ships an en-US voice, where Chinese text yields a header-only (silent) wav;
/// pick text the default voice can actually pronounce.
pub(crate) fn sapi_text(zh_text: &'static str, en_text: &'static str) -> &'static str {
    static DEFAULT_VOICE_IS_ZH: OnceLock<bool> = OnceLock::new();
    let default_is_zh = *DEFAULT_VOICE_IS_ZH.get_or_init(|| {
        let output = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "Add-Type -AssemblyName System.Speech; (New-Object System.Speech.Synthesis.SpeechSynthesizer).Voice.Culture.Name",
            ])
            .output();
        output.is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .trim()
                    .to_ascii_lowercase()
                    .starts_with("zh")
        })
    });
    if default_is_zh {
        zh_text
    } else {
        en_text
    }
}
