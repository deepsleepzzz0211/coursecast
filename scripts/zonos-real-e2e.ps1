#requires -Version 7.0
<#
.SYNOPSIS
Real-model CLI end-to-end run for local ZONOS3-Mini TTS (ticket 09).

.DESCRIPTION
Runs the real CLI against the local GGUF model cache via CC_ZONOS_MODEL_DIR (never
downloads from hf-mirror) and the local zonos3-server.exe via CC_ZONOS_SERVER:

  project create -> slide_render -> script_set -> voice_configure (preset + clone)
  -> voice_synthesize (short/long Chinese, English, clone, idempotent rerun, page edit,
     ZONOS failure -> offline SAPI only) -> timeline -> person card fallback -> render
  -> faster-whisper small ASR/CER/WER playback check.

All generated data, logs and reports stay under -OutDir (default: data/zonos-e2e, which
is gitignored). The script never calls zonos_model_prepare and points the mirror seam
at a dead local port.

.PARAMETER Cli
Path to cc-cli.exe (default: target/debug/cc-cli.exe).

.PARAMETER ModelDir
Directory containing gguf/ (default: D:\project\zonos3-mini-test\ZONOS3\servers\ggml).

.PARAMETER Server
Path to zonos3-server.exe.

.PARAMETER LongText
Long Chinese reference script (default: D:\project\zonos3-mini-test\long_zh.txt).

.PARAMETER ReferenceAudio
Reference recording for clone mode.

.PARAMETER AsrPython
Python with faster-whisper installed.

.PARAMETER WhisperDir
Local faster-whisper cache directory.

.PARAMETER OutDir
Untracked output root (must be under repo data/ or the system temp directory).
#>
param(
    [string]$Cli = '',
    [string]$ModelDir = '',
    [string]$Server = '',
    [string]$LongText = '',
    [string]$ReferenceAudio = '',
    [string]$AsrPython = '',
    [string]$WhisperDir = '',
    [string]$OutDir = ''
)

$ErrorActionPreference = 'Stop'
if (Get-Variable -Name PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
# Native child output is UTF-8 JSON; without this Windows PowerShell decodes it with
# the OEM code page and corrupts Chinese text before ConvertFrom-Json.
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
$OutputEncoding = [Console]::OutputEncoding

$RepoRoot = Split-Path -Parent $PSScriptRoot
$LocalRoot = 'D:\project\zonos3-mini-test'
if (-not $Cli) {
    $Cli = Join-Path $RepoRoot 'target\debug\cc-cli.exe'
}
if (-not $ModelDir) {
    $ModelDir = Join-Path $LocalRoot 'ZONOS3\servers\ggml'
}
if (-not $Server) {
    $Server = Join-Path $ModelDir 'build\Release\zonos3-server.exe'
}
if (-not $LongText) {
    $LongText = Join-Path $LocalRoot 'long_zh.txt'
}
if (-not $ReferenceAudio) {
    $ReferenceAudio = Join-Path $ModelDir 'gguf\voices\Mandarin Chinese\Meilin_zh-energetic_F_1.wav'
}
if (-not $AsrPython) {
    $AsrPython = Join-Path $LocalRoot '.venv\Scripts\python.exe'
}
if (-not $WhisperDir) {
    $WhisperDir = Join-Path $LocalRoot 'models\whisper'
}
if (-not $OutDir) {
    $OutDir = Join-Path $RepoRoot 'data\zonos-e2e'
}
$OutDir = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutDir)

# Safety: only clear an output root under data/ or temp.
if (Test-Path -LiteralPath $OutDir) {
    $resolvedOut = (Resolve-Path -LiteralPath $OutDir).Path
    $dataRoot = Join-Path $RepoRoot 'data'
    $tempRoot = [IO.Path]::GetTempPath()
    $allowed = $resolvedOut.StartsWith($dataRoot, [StringComparison]::OrdinalIgnoreCase) -or
        $resolvedOut.StartsWith($tempRoot, [StringComparison]::OrdinalIgnoreCase)
    if (-not $allowed) {
        throw "OutDir must live under $dataRoot or $tempRoot (got $resolvedOut)"
    }
    Remove-Item -LiteralPath $resolvedOut -Recurse -Force
}

$DataDir = Join-Path $OutDir 'data'
$CliDir = Join-Path $OutDir 'cli'
$DeckRoot = Join-Path $OutDir 'decks'
$LogDir = Join-Path $OutDir 'logs'
foreach ($dir in @($OutDir, $DataDir, $CliDir, $DeckRoot, $LogDir)) {
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
}

$script:CommandLog = [System.Collections.Generic.List[object]]::new()
$script:Assertions = [System.Collections.Generic.List[object]]::new()
$script:Started = Get-Date

function Assert-True {
    param(
        [bool]$Condition,
        [string]$Name,
        [string]$Detail = ''
    )
    $script:Assertions.Add([ordered]@{ name = $Name; passed = $Condition; detail = $Detail })
    if (-not $Condition) {
        throw "ASSERTION FAILED: $Name ($Detail)"
    }
}

function Get-DeadPort {
    $listener = [System.Net.Sockets.TcpListener]::new([System.Net.IPAddress]::Loopback, 0)
    $listener.Start()
    try {
        return ([System.Net.IPEndPoint]$listener.LocalEndpoint).Port
    } finally {
        $listener.Stop()
    }
}

function Invoke-Cli {
    param(
        [string]$Name,
        [string[]]$CliArgs,
        [bool]$ExpectOk = $true,
        [string]$ExpectedErrorCode = ''
    )
    $fullArgs = @('--data-dir', $DataDir) + $CliArgs
    $stdoutFile = Join-Path $CliDir "$Name.stdout.txt"
    $stderrFile = Join-Path $CliDir "$Name.stderr.txt"
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $raw = & $Cli @fullArgs 2> $stderrFile
    $exit = $LASTEXITCODE
    $sw.Stop()
    $text = ($raw -join "`n").Trim()
    Set-Content -LiteralPath $stdoutFile -Value $text -Encoding utf8
    $parsed = $null
    if ($text) {
        try { $parsed = $text | ConvertFrom-Json } catch { $parsed = $null }
    }
    $script:CommandLog.Add([ordered]@{
            name        = $Name
            args        = $fullArgs
            exit_code   = $exit
            elapsed_sec = [math]::Round($sw.Elapsed.TotalSeconds, 3)
            stdout_file = $stdoutFile
            stderr_file = $stderrFile
        })
    $stderrText = if (Test-Path -LiteralPath $stderrFile) {
        (Get-Content -LiteralPath $stderrFile -Raw -ErrorAction SilentlyContinue)
    } else { '' }
    if ($ExpectOk) {
        if ($exit -ne 0 -or $null -eq $parsed -or $parsed.ok -ne $true) {
            throw "command $Name failed (exit=$exit): $text`n$stderrText"
        }
    } else {
        if ($exit -eq 0 -or $null -eq $parsed -or $parsed.ok -ne $false) {
            throw "command $Name should have failed (exit=$exit): $text`n$stderrText"
        }
        if ($ExpectedErrorCode -and $parsed.error.code -ne $ExpectedErrorCode) {
            throw "command $Name expected error $ExpectedErrorCode, got $($parsed.error.code): $text"
        }
    }
    return $parsed
}

function Get-ProjectDir([string]$ProjectId) {
    return Join-Path (Join-Path $DataDir 'projects') $ProjectId
}

function New-Deck {
    param([string]$Name, [string[]]$Colors)
    $dir = Join-Path $DeckRoot $Name
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    for ($i = 0; $i -lt $Colors.Count; $i++) {
        $path = Join-Path $dir ('slide_{0:D3}.png' -f ($i + 1))
        & ffmpeg -y -v error -f lavfi -i "color=c=$($Colors[$i]):s=640x360" -frames:v 1 $path
        if ($LASTEXITCODE -ne 0) { throw "ffmpeg failed creating slide $path" }
    }
    return $dir
}

function New-CcProject {
    param([string]$Label, [string]$DeckDir, [int]$ExpectedPages)
    $created = Invoke-Cli "$Label.project_create" @(
        'project', 'create', '--name', $Label, '--resolution', '640x360', '--json'
    )
    $id = [string]$created.project_id
    $rendered = Invoke-Cli "$Label.slide_render" @(
        'slide_render', '--project', $id, '--source', $DeckDir, '--json'
    )
    Assert-True ([int]$rendered.page_count -eq $ExpectedPages) "$Label.page_count" `
        "expected $ExpectedPages, got $($rendered.page_count)"
    return @{ id = $id; dir = (Get-ProjectDir $id); created = $created; rendered = $rendered }
}

function Set-PageScript {
    param([string]$Label, [string]$ProjectId, [array]$Pages)
    $json = $Pages | ConvertTo-Json -Depth 5 -Compress -AsArray
    return Invoke-Cli "$Label.script_set" @(
        'script_set', '--project', $ProjectId, '--pages', $json, '--json'
    )
}

function Assert-Wav24k {
    param([string]$Path, [string]$Label)
    Assert-True (Test-Path -LiteralPath $Path) "$Label.exists" $Path
    $raw = & ffprobe -v error -select_streams a:0 `
        -show_entries stream=codec_name,sample_fmt,sample_rate,channels,bits_per_sample,duration `
        -of json $Path | Out-String
    if ($LASTEXITCODE -ne 0) { throw "ffprobe failed on $Path" }
    $probe = $raw | ConvertFrom-Json
    $stream = @($probe.streams)[0]
    $isFormat = ($stream.codec_name -eq 'pcm_s16le') -and
        ([int]$stream.sample_rate -eq 24000) -and
        ([int]$stream.channels -eq 1) -and
        ([int]$stream.bits_per_sample -eq 16)
    Assert-True $isFormat "$Label.wav_24k_mono_s16" `
        "codec=$($stream.codec_name) fmt=$($stream.sample_fmt) sr=$($stream.sample_rate) ch=$($stream.channels) bits=$($stream.bits_per_sample) dur=$($stream.duration)"
    return $stream
}

function Join-List($Value) {
    if ($null -eq $Value) { return '' }
    return (@($Value) -join ',')
}

# ---------------------------------------------------------------------------
# 0. Preconditions: binaries/assets exist and the local model cache is ready
# ---------------------------------------------------------------------------
Assert-True (Test-Path -LiteralPath $Cli) 'preflight.cli' $Cli
Assert-True (Test-Path -LiteralPath $Server) 'preflight.zonos_server' $Server
Assert-True (Test-Path -LiteralPath $LongText) 'preflight.long_text' $LongText
Assert-True (Test-Path -LiteralPath $ReferenceAudio) 'preflight.reference_audio' $ReferenceAudio
Assert-True (Test-Path -LiteralPath $AsrPython) 'preflight.asr_python' $AsrPython
Assert-True (Test-Path -LiteralPath $WhisperDir) 'preflight.whisper_dir' $WhisperDir
foreach ($tool in @('ffmpeg', 'ffprobe')) {
    Assert-True ($null -ne (Get-Command $tool -ErrorAction SilentlyContinue)) "preflight.$tool" $tool
}

$deadPort = Get-DeadPort
$env:CC_ZONOS_MODEL_DIR = $ModelDir
$env:CC_ZONOS_SERVER = $Server
$env:CC_ZONOS_EXTERNAL_PORT = "$deadPort"
$env:CC_ZONOS_MIRROR_BASE_URL = 'http://127.0.0.1:9'
foreach ($name in @('CC_ZONOS_BASE_URL', 'CC_ZONOS_TEST_MODEL_READY', 'CC_TTS_ENGINE', 'CC_FAKE_TTS_DELAY_MS')) {
    Remove-Item -Path "Env:$name" -ErrorAction SilentlyContinue
}

$serverProcessesBefore = @(Get-Process -Name 'zonos3-server' -ErrorAction SilentlyContinue).Count

$status = Invoke-Cli 'zonos_model_status' @('zonos_model_status', '--json')
Assert-True ($status.ready -eq $true) 'model_status.ready' "ready=$($status.ready)"
Assert-True ([int]$status.file_count -eq 39) 'model_status.file_count' "file_count=$($status.file_count)"
Assert-True ([int]$status.missing.Count -eq 0 -and [int]$status.corrupt.Count -eq 0) 'model_status.clean' `
    "missing=$($status.missing.Count) corrupt=$($status.corrupt.Count)"

$zhShort = '大家好，这里是语音合成模型，正在这台笔记本电脑的处理器上本地运行。'
$zhLong = (Get-Content -LiteralPath $LongText -Raw -Encoding utf8).Trim()
$zhExtra = '第三页用来验证局部重合成，只有改动过的页面才需要重新生成。'
$zhExtraEdited = '第三页内容已经修改，只需要重新合成这一页。'
$enText = 'Hello everyone, this is a test of local speech synthesis on this laptop.'
Assert-True ($zhLong.Length -gt 2000) 'fixture.long_text_length' "chars=$($zhLong.Length)"

# ---------------------------------------------------------------------------
# 1. Main Chinese preset project: short + long chunked + extra page
# ---------------------------------------------------------------------------
$mainDeck = New-Deck 'main' @('0x1f3a5f', '0x3f2f5f', '0x4f2f3f')
$main = New-CcProject 'main' $mainDeck 3
$mainId = $main.id
$mainDir = $main.dir

$scripted = Set-PageScript 'main' $mainId @(
    @{ page = 1; text = $zhShort },
    @{ page = 2; text = $zhLong },
    @{ page = 3; text = $zhExtra }
)
Assert-True ([int]$scripted.page_count -eq 3) 'main.script_set.page_count' "pages=$($scripted.page_count)"

$cfgMain = Invoke-Cli 'main.voice_configure' @(
    'voice_configure', '--project', $mainId, '--engine', 'zonos',
    '--zonos-mode', 'preset', '--zonos-voice', 'meilin', '--zonos-language', 'zh', '--json'
)
Assert-True ($cfgMain.tts.engine -eq 'zonos' -and $cfgMain.tts.zonos_mode -eq 'preset' -and
    $cfgMain.tts.zonos_voice -eq 'meilin' -and $cfgMain.tts.zonos_language -eq 'zh') `
    'main.voice_configure.preset_zh' (ConvertTo-Json $cfgMain.tts -Compress)

$mainSynth = Invoke-Cli 'main.voice_synthesize.initial' @(
    'voice_synthesize', '--project', $mainId, '--engine', 'zonos', '--json'
)
Assert-True ((Join-List $mainSynth.generated) -eq '1,2,3') 'main.synth.generated' (Join-List $mainSynth.generated)
Assert-True (@($mainSynth.failed_pages).Count -eq 0) 'main.synth.no_failures' (ConvertTo-Json $mainSynth.failed_pages -Compress)
Assert-True (@($mainSynth.fallbacks).Count -eq 0) 'main.synth.no_fallbacks' (ConvertTo-Json $mainSynth.fallbacks -Compress)
Assert-True ($mainSynth.stage -eq 'tts_done') 'main.synth.stage' ([string]$mainSynth.stage)

$mainAudio1 = Join-Path $mainDir 'work\audio\slide_001.wav'
$mainAudio2 = Join-Path $mainDir 'work\audio\slide_002.wav'
$mainAudio3 = Join-Path $mainDir 'work\audio\slide_003.wav'
$wMain1 = Assert-Wav24k $mainAudio1 'main.page1'
$wMain2 = Assert-Wav24k $mainAudio2 'main.page2'
$wMain3 = Assert-Wav24k $mainAudio3 'main.page3'
$longDuration = [double]$wMain2.duration
$shortDuration = [double]$wMain1.duration
Assert-True ($longDuration -gt 60.0) 'main.long_audio_duration' "duration=$longDuration"
Assert-True ($longDuration -gt ($shortDuration * 10)) 'main.long_vs_short_duration' `
    "short=$shortDuration long=$longDuration"

# Idempotent rerun: every unchanged page is skipped.
$mainRerun = Invoke-Cli 'main.voice_synthesize.rerun' @(
    'voice_synthesize', '--project', $mainId, '--engine', 'zonos', '--json'
)
Assert-True ((Join-List $mainRerun.generated) -eq '') 'main.rerun.generated_empty' (Join-List $mainRerun.generated)
Assert-True ((Join-List $mainRerun.skipped) -eq '1,2,3') 'main.rerun.skipped_all' (Join-List $mainRerun.skipped)
Assert-True (@($mainRerun.failed_pages).Count -eq 0) 'main.rerun.no_failures' ''

# Editing one page regenerates only that page (unchanged pages stay skipped).
$edited = Set-PageScript 'main.edit' $mainId @(@{ page = 3; text = $zhExtraEdited })
Assert-True ([int]$edited.page_count -eq 3) 'main.edit.page_count' "pages=$($edited.page_count)"
$mainEdit = Invoke-Cli 'main.voice_synthesize.edit' @(
    'voice_synthesize', '--project', $mainId, '--engine', 'zonos', '--json'
)
Assert-True ((Join-List $mainEdit.generated) -eq '3') 'main.edit.generated_only_3' (Join-List $mainEdit.generated)
Assert-True ((Join-List $mainEdit.skipped) -eq '1,2') 'main.edit.skipped_unchanged' (Join-List $mainEdit.skipped)
$wMain3 = Assert-Wav24k $mainAudio3 'main.page3.edited'

# ---------------------------------------------------------------------------
# 2. English preset project (Imogen)
# ---------------------------------------------------------------------------
$enDeck = New-Deck 'en' @('0x225533')
$en = New-CcProject 'en' $enDeck 1
$enId = $en.id
$enDir = $en.dir
$null = Set-PageScript 'en' $enId @(@{ page = 1; text = $enText })
$cfgEn = Invoke-Cli 'en.voice_configure' @(
    'voice_configure', '--project', $enId, '--engine', 'zonos',
    '--zonos-mode', 'preset', '--zonos-voice', 'imogen', '--zonos-language', 'en', '--json'
)
Assert-True ($cfgEn.tts.zonos_voice -eq 'imogen' -and $cfgEn.tts.zonos_language -eq 'en') `
    'en.voice_configure.preset_en' (ConvertTo-Json $cfgEn.tts -Compress)
$enSynth = Invoke-Cli 'en.voice_synthesize' @(
    'voice_synthesize', '--project', $enId, '--engine', 'zonos', '--json'
)
Assert-True ((Join-List $enSynth.generated) -eq '1') 'en.synth.generated' (Join-List $enSynth.generated)
Assert-True (@($enSynth.fallbacks).Count -eq 0) 'en.synth.no_fallbacks' ''
$enAudio = Join-Path $enDir 'work\audio\slide_001.wav'
$wEn = Assert-Wav24k $enAudio 'en.page1'

# ---------------------------------------------------------------------------
# 3. Clone project: reference audio + consent gate + embedding synthesis
# ---------------------------------------------------------------------------
$cloneDeck = New-Deck 'clone' @('0x553322')
$clone = New-CcProject 'clone' $cloneDeck 1
$cloneId = $clone.id
$cloneDir = $clone.dir
$null = Set-PageScript 'clone' $cloneId @(@{ page = 1; text = $zhShort })
$cfgClone = Invoke-Cli 'clone.voice_configure' @(
    'voice_configure', '--project', $cloneId, '--audio', $ReferenceAudio, '--engine', 'zonos',
    '--zonos-mode', 'clone', '--zonos-language', 'zh', '--json'
)
Assert-True ($cfgClone.tts.zonos_mode -eq 'clone' -and $cfgClone.tts.zonos_language -eq 'zh') `
    'clone.voice_configure.mode' (ConvertTo-Json $cfgClone.tts -Compress)
Assert-True ($cfgClone.audio.path -eq 'source/voice_ref.wav' -and
    [int]$cfgClone.audio.sample_rate -eq 24000 -and [int]$cfgClone.audio.channels -eq 1) `
    'clone.voice_configure.reference_24k_mono' (ConvertTo-Json $cfgClone.audio -Compress)
Assert-True (Test-Path -LiteralPath (Join-Path $cloneDir 'source\voice_ref.wav')) `
    'clone.reference_file_exists' 'source/voice_ref.wav'

$consentGate = Invoke-Cli 'clone.voice_synthesize.unconsented' @(
    'voice_synthesize', '--project', $cloneId, '--engine', 'zonos', '--json'
) -ExpectOk $false -ExpectedErrorCode 'invalid_argument'
$cloneAudio = Join-Path $cloneDir 'work\audio\slide_001.wav'
Assert-True (-not (Test-Path -LiteralPath $cloneAudio)) 'clone.consent_gate.no_artifact' $cloneAudio

$consent = Invoke-Cli 'clone.voice_consent.grant' @(
    'voice_consent', '--project', $cloneId, '--grant', '--json'
)
Assert-True ($consent.granted -eq $true) 'clone.voice_consent.granted' 'granted=true'
$cloneSynth = Invoke-Cli 'clone.voice_synthesize' @(
    'voice_synthesize', '--project', $cloneId, '--engine', 'zonos', '--json'
)
Assert-True ((Join-List $cloneSynth.generated) -eq '1') 'clone.synth.generated' (Join-List $cloneSynth.generated)
Assert-True (@($cloneSynth.fallbacks).Count -eq 0) 'clone.synth.no_fallbacks' ''
$wClone = Assert-Wav24k $cloneAudio 'clone.page1'

# ---------------------------------------------------------------------------
# 4. Fault injection: ready model + dead explicit service -> offline SAPI only
# ---------------------------------------------------------------------------
$failDeck = New-Deck 'failover' @('0x553355')
$fail = New-CcProject 'failover' $failDeck 1
$failId = $fail.id
$failDir = $fail.dir
$null = Set-PageScript 'failover' $failId @(@{ page = 1; text = $zhShort })
$cfgFail = Invoke-Cli 'failover.voice_configure' @(
    'voice_configure', '--project', $failId, '--engine', 'zonos',
    '--zonos-mode', 'preset', '--zonos-voice', 'meilin', '--zonos-language', 'zh', '--json'
)
Assert-True ($cfgFail.tts.engine -eq 'zonos') 'failover.voice_configure.zonos' ''
$deadBaseUrl = "http://127.0.0.1:$(Get-DeadPort)"
$env:CC_ZONOS_BASE_URL = $deadBaseUrl
try {
    $failSynth = Invoke-Cli 'failover.voice_synthesize' @(
        'voice_synthesize', '--project', $failId, '--engine', 'zonos', '--json'
    )
} finally {
    Remove-Item -Path 'Env:CC_ZONOS_BASE_URL' -ErrorAction SilentlyContinue
}
Assert-True ((Join-List $failSynth.generated) -eq '1') 'failover.synth.generated' (Join-List $failSynth.generated)
Assert-True (@($failSynth.failed_pages).Count -eq 0) 'failover.synth.no_failed_pages' ''
$failFallbacks = @($failSynth.fallbacks)
Assert-True ($failFallbacks.Count -eq 1) 'failover.synth.one_fallback' (ConvertTo-Json $failFallbacks -Compress)
Assert-True ($failFallbacks[0].from -eq 'zonos' -and $failFallbacks[0].to -eq 'sapi') `
    'failover.synth.fallback_zonos_to_sapi' (ConvertTo-Json $failFallbacks[0] -Compress)
Assert-True (-not [string]::IsNullOrWhiteSpace([string]$failFallbacks[0].reason)) `
    'failover.synth.fallback_reason' ([string]$failFallbacks[0].reason)
$failPj = Get-Content -LiteralPath (Join-Path $failDir 'project.json') -Raw -Encoding utf8 | ConvertFrom-Json
$pjFallbacks = @($failPj.fallbacks)
Assert-True ($pjFallbacks.Count -eq 1 -and $pjFallbacks[0].from -eq 'zonos' -and $pjFallbacks[0].to -eq 'sapi') `
    'failover.project_json.fallback_persisted' (ConvertTo-Json $pjFallbacks -Compress)
$failToolVersion = [string]$failPj.stages.'tts:1'.tool_version
Assert-True ($failToolVersion.StartsWith('tts-sapi/')) 'failover.project_json.sapi_tool_version' $failToolVersion
$failAudio = Join-Path $failDir 'work\audio\slide_001.wav'
$wFail = Assert-Wav24k $failAudio 'failover.page1.sapi'

# ---------------------------------------------------------------------------
# 5. Timeline -> person card fallback -> render final MP4
# ---------------------------------------------------------------------------
$timeline = Invoke-Cli 'main.timeline' @('timeline', '--project', $mainId, '--json')
Assert-True (@($timeline.pages).Count -eq 3) 'main.timeline.page_count' "pages=$(@($timeline.pages).Count)"
Assert-True ([double]$timeline.total_sec -gt 60.0) 'main.timeline.total_sec' "total=$($timeline.total_sec)"
Assert-True (Test-Path -LiteralPath (Join-Path $mainDir 'work\audio\voice_full.wav')) `
    'main.timeline.voice_full_exists' 'work/audio/voice_full.wav'
$timelineTotal = [double]$timeline.total_sec

$personClip = Join-Path $OutDir 'person-testsrc.mp4'
& ffmpeg -y -v error -f lavfi -i 'testsrc2=size=320x240:rate=10:duration=1' `
    -pix_fmt yuv420p -c:v libx264 $personClip
if ($LASTEXITCODE -ne 0) { throw 'ffmpeg failed creating synthetic person clip' }
$personSet = Invoke-Cli 'main.person_video_set' @(
    'person_video_set', '--project', $mainId, '--source', $personClip, '--json'
)
Assert-True ($personSet.path -eq 'source/person.mp4') 'main.person_video_set.path' ([string]$personSet.path)
$matteSkip = Invoke-Cli 'main.person_matte_skip' @(
    'person_matte_skip', '--project', $mainId, '--json'
)
Assert-True ($matteSkip.matte_done -eq $false) 'main.person_matte_skip.card_fallback' 'matte_done=false'

$render = Invoke-Cli 'main.render' @('render', '--project', $mainId, '--json')
Assert-True ($render.output_path -eq 'output/final.mp4') 'main.render.output_path' ([string]$render.output_path)
Assert-True ($render.pip.source -eq 'card') 'main.render.card_pip' ([string]$render.pip.source)
$final = Join-Path $mainDir 'output\final.mp4'
Assert-True (Test-Path -LiteralPath $final) 'main.final_mp4.exists' $final
$finalVideo = Invoke-Cli 'main.final_video' @('final_video', '--project', $mainId, '--json')
Assert-True ($finalVideo.done -eq $true) 'main.final_video.done' 'done=true'

$probeRaw = & ffprobe -v error -show_entries `
    format=duration,size:stream=codec_type,codec_name,width,height,sample_rate,channels `
    -of json $final | Out-String
if ($LASTEXITCODE -ne 0) { throw "ffprobe failed on $final" }
$finalProbe = $probeRaw | ConvertFrom-Json
$videoStreams = @($finalProbe.streams | Where-Object { $_.codec_type -eq 'video' })
$audioStreams = @($finalProbe.streams | Where-Object { $_.codec_type -eq 'audio' })
Assert-True ($videoStreams.Count -eq 1 -and $audioStreams.Count -eq 1) 'main.final_mp4.streams' `
    "video=$($videoStreams.Count) audio=$($audioStreams.Count)"
$finalDuration = [double]$finalProbe.format.duration
Assert-True ([Math]::Abs($finalDuration - $timelineTotal) -lt 1.0) 'main.final_mp4.duration_matches_timeline' `
    "final=$finalDuration timeline=$timelineTotal"
$decodeErrFile = Join-Path $LogDir 'final-decode.err.txt'
$null = & ffmpeg -v error -i $final -f null - 2> $decodeErrFile
$decodeExit = $LASTEXITCODE
$decodeErr = ''
$decodeErrRaw = Get-Content -LiteralPath $decodeErrFile -Raw -ErrorAction SilentlyContinue
if ($null -ne $decodeErrRaw) {
    $decodeErr = ([string]$decodeErrRaw).Trim()
}
Assert-True ($decodeExit -eq 0 -and $decodeErr -eq '') 'main.final_mp4.decodes_cleanly' `
    "exit=$decodeExit stderr=$decodeErr"

# ---------------------------------------------------------------------------
# 6. ASR playback with local faster-whisper small (no network)
# ---------------------------------------------------------------------------
$asrCases = @(
    [ordered]@{ label = 'zh_short'; lang = 'zh'; audio = $mainAudio1; expected_text = $zhShort },
    [ordered]@{ label = 'zh_long_chunked'; lang = 'zh'; audio = $mainAudio2; expected_text = $zhLong },
    [ordered]@{ label = 'en_short'; lang = 'en'; audio = $enAudio; expected_text = $enText },
    [ordered]@{ label = 'clone_zh'; lang = 'zh'; audio = $cloneAudio; expected_text = $zhShort }
)
$asrCasesPath = Join-Path $OutDir 'asr-cases.json'
$asrCases | ConvertTo-Json -Depth 6 -AsArray |
    Set-Content -LiteralPath $asrCasesPath -Encoding utf8
$asrOutPath = Join-Path $OutDir 'asr.json'
$asrScript = Join-Path $RepoRoot 'scripts\zonos-asr.py'
$asrSw = [System.Diagnostics.Stopwatch]::StartNew()
$asrLog = & $AsrPython $asrScript --cases $asrCasesPath --whisper-dir $WhisperDir --out $asrOutPath 2>&1
$asrExit = $LASTEXITCODE
$asrSw.Stop()
Set-Content -LiteralPath (Join-Path $LogDir 'asr.log') -Value ($asrLog | Out-String) -Encoding utf8
$script:CommandLog.Add([ordered]@{
        name        = 'asr'
        args        = @($AsrPython, $asrScript, '--cases', $asrCasesPath, '--whisper-dir', $WhisperDir, '--out', $asrOutPath)
        exit_code   = $asrExit
        elapsed_sec = [math]::Round($asrSw.Elapsed.TotalSeconds, 3)
        stdout_file = (Join-Path $LogDir 'asr.log')
        stderr_file = ''
    })
Assert-True ($asrExit -eq 0 -and (Test-Path -LiteralPath $asrOutPath)) 'asr.completed' `
    "exit=$asrExit log=$($asrLog | Out-String)"
$asr = Get-Content -LiteralPath $asrOutPath -Raw -Encoding utf8 | ConvertFrom-Json
$asrByLabel = @{}
foreach ($case in @($asr.cases)) {
    $asrByLabel[[string]$case.label] = $case
    Assert-True ([int]$case.sample_rate -eq 24000 -and [int]$case.channels -eq 1 -and
        [int]$case.bits_per_sample -eq 16) "asr.$($case.label).audio_format" `
        "sr=$($case.sample_rate) ch=$($case.channels) bits=$($case.bits_per_sample)"
    Assert-True ($case.non_empty -eq $true) "asr.$($case.label).non_empty" `
        "peak=$($case.peak_dbfs) rms=$($case.rms_dbfs) dur=$($case.duration_s)"
}

$zhShortAsr = $asrByLabel['zh_short']
$zhLongAsr = $asrByLabel['zh_long_chunked']
$enShortAsr = $asrByLabel['en_short']
$cloneAsr = $asrByLabel['clone_zh']
Assert-True ($zhShortAsr.metric -eq 'CER' -and $enShortAsr.metric -eq 'WER' -and
    $cloneAsr.metric -eq 'CER') 'asr.metric_kinds' `
    "zh=$($zhShortAsr.metric) en=$($enShortAsr.metric) clone=$($cloneAsr.metric)"

$zhShortBaseline = 0.0
$zhLongBaseline = 0.0767
$zhShortRate = [double]$zhShortAsr.error_rate
$zhLongRate = [double]$zhLongAsr.error_rate
$enShortRate = [double]$enShortAsr.error_rate
$cloneRate = [double]$cloneAsr.error_rate

Assert-True ($zhShortRate -le $zhShortBaseline) 'asr.zh_short_no_regression' `
    "CER=$zhShortRate baseline=$zhShortBaseline"
Assert-True ($zhLongRate -lt $zhLongBaseline) 'asr.zh_long_better_than_unchunked' `
    "CER=$zhLongRate baseline=$zhLongBaseline"
Assert-True ($zhLongRate -le ($zhLongBaseline * 0.65)) 'asr.zh_long_clearly_better_than_unchunked' `
    "CER=$zhLongRate vs baseline=$zhLongBaseline (at least 35% relative reduction)"

# ---------------------------------------------------------------------------
# 7. Evidence report (all local, untracked)
# ---------------------------------------------------------------------------
$serverProcessesAfter = @(Get-Process -Name 'zonos3-server' -ErrorAction SilentlyContinue).Count
Assert-True ($serverProcessesAfter -eq $serverProcessesBefore) 'lifecycle.no_orphan_zonos_server' `
    "before=$serverProcessesBefore after=$serverProcessesAfter"

$report = [ordered]@{
    ok                = $true
    generated_at      = (Get-Date).ToString('o')
    duration_sec      = [math]::Round(((Get-Date) - $script:Started).TotalSeconds, 1)
    environment       = [ordered]@{
        repo_root           = $RepoRoot
        cli                 = $Cli
        model_dir           = $ModelDir
        server              = $Server
        long_text           = $LongText
        reference_audio     = $ReferenceAudio
        asr_python          = $AsrPython
        whisper_dir         = $WhisperDir
        out_dir             = $OutDir
        external_probe_port = $deadPort
        mirror_base_url     = 'http://127.0.0.1:9'
    }
    model_status      = [ordered]@{
        ready      = $status.ready
        file_count = $status.file_count
        model_dir  = $status.model_dir
    }
    projects          = [ordered]@{
        main     = $mainId
        en       = $enId
        clone    = $cloneId
        failover = $failId
    }
    synthesis         = [ordered]@{
        main_initial = [ordered]@{
            generated = $mainSynth.generated
            skipped   = $mainSynth.skipped
            fallbacks = $mainSynth.fallbacks
        }
        main_rerun   = [ordered]@{
            generated = $mainRerun.generated
            skipped   = $mainRerun.skipped
        }
        main_edit_page3 = [ordered]@{
            generated = $mainEdit.generated
            skipped   = $mainEdit.skipped
        }
        en           = [ordered]@{ generated = $enSynth.generated; fallbacks = $enSynth.fallbacks }
        clone        = [ordered]@{
            before_consent_error = $consentGate.error.code
            generated            = $cloneSynth.generated
            fallbacks            = $cloneSynth.fallbacks
        }
        failover     = [ordered]@{
            generated = $failSynth.generated
            fallbacks = $failSynth.fallbacks
            tool_version = $failToolVersion
        }
    }
    audio             = [ordered]@{
        zh_short      = $wMain1
        zh_long       = $wMain2
        zh_extra      = $wMain3
        en_short      = $wEn
        clone_zh      = $wClone
        failover_sapi = $wFail
    }
    timeline          = [ordered]@{
        total_sec = $timelineTotal
        pages     = $timeline.pages
    }
    final_video       = [ordered]@{
        path               = $final
        probe              = $finalProbe
        decoded_cleanly    = $true
        size_bytes         = (Get-Item -LiteralPath $final).Length
        card_fallback      = ($render.pip.source -eq 'card')
        render_total_sec   = $render.total_sec
    }
    asr               = $asr
    comparisons       = [ordered]@{
        zh_short_cer           = [ordered]@{ actual = $zhShortRate; baseline = $zhShortBaseline; passed = ($zhShortRate -le $zhShortBaseline) }
        zh_long_chunked_cer    = [ordered]@{ actual = $zhLongRate; baseline_unchunked = $zhLongBaseline; relative_reduction = [math]::Round((1 - ($zhLongRate / $zhLongBaseline)), 4) }
        en_short_wer           = [ordered]@{ actual = $enShortRate }
        clone_zh_cer           = [ordered]@{ actual = $cloneRate }
    }
    commands          = $script:CommandLog
    assertions        = $script:Assertions
}
$reportPath = Join-Path $OutDir 'report.json'
ConvertTo-Json -InputObject $report -Depth 12 |
    Set-Content -LiteralPath $reportPath -Encoding utf8

$md = [System.Collections.Generic.List[string]]::new()
$md.Add('# ZONOS real-model CLI e2e report')
$md.Add('')
$md.Add("- Generated: $($report.generated_at)")
$md.Add("- Duration: $($report.duration_sec) s")
$md.Add("- CLI: ``$Cli``")
$md.Add("- Model dir (CC_ZONOS_MODEL_DIR): ``$ModelDir``")
$md.Add("- Server (CC_ZONOS_SERVER): ``$Server``")
$md.Add("- Model status: ready=$($status.ready), files=$($status.file_count)")
$md.Add("- Projects: main=``$mainId``, en=``$enId``, clone=``$cloneId``, failover=``$failId``")
$md.Add('')
$md.Add('## Synthesis checks')
$md.Add('')
$md.Add("- main initial: generated=[$(Join-List $mainSynth.generated)], skipped=[$(Join-List $mainSynth.skipped)]")
$md.Add("- main idempotent rerun: generated=[$(Join-List $mainRerun.generated)], skipped=[$(Join-List $mainRerun.skipped)]")
$md.Add("- main edit page 3: generated=[$(Join-List $mainEdit.generated)], skipped=[$(Join-List $mainEdit.skipped)]")
$md.Add("- English preset (imogen): generated=[$(Join-List $enSynth.generated)]")
$md.Add("- Clone: unconsented error=``$($consentGate.error.code)``, after grant generated=[$(Join-List $cloneSynth.generated)]")
$md.Add("- Fault injection: generated=[$(Join-List $failSynth.generated)], fallback=``$($failFallbacks[0].from) -> $($failFallbacks[0].to)``, reason=``$($failFallbacks[0].reason)``")
$md.Add('')
$md.Add('## Output audio (24kHz mono pcm_s16le WAV)')
$md.Add('')
$md.Add('| label | duration_s | codec | sample_rate | channels | bits |')
$md.Add('|---|---:|---|---:|---:|---:|')
foreach ($row in @(
        @('zh_short', $wMain1), @('zh_long_chunked', $wMain2), @('zh_extra', $wMain3),
        @('en_short', $wEn), @('clone_zh', $wClone), @('failover_sapi', $wFail))) {
    $info = $row[1]
    $md.Add("| $($row[0]) | $($info.duration) | $($info.codec_name) | $($info.sample_rate) | $($info.channels) | $($info.bits_per_sample) |")
}
$md.Add('')
$md.Add('## ASR playback (faster-whisper small, CPU int8, local cache)')
$md.Add('')
$md.Add('| label | metric | edits/ref | error_rate | asr_seconds | audio_s | asr_text |')
$md.Add('|---|---|---:|---:|---:|---:|---|')
foreach ($case in @($zhShortAsr, $zhLongAsr, $enShortAsr, $cloneAsr)) {
    $pretty = ([double]$case.error_rate).ToString('P2')
    $text = ([string]$case.asr_text).Replace('|', '\|').Replace("`n", ' ')
    $md.Add("| $($case.label) | $($case.metric) | $($case.edit_distance)/$($case.ref_len) | $($case.error_rate) ($pretty) | $($case.asr_seconds) | $($case.duration_s) | $text |")
}
$md.Add('')
$md.Add("- zh_short CER $zhShortRate vs baseline $zhShortBaseline (must not regress)")
$md.Add("- zh_long_chunked CER $zhLongRate vs unchunked baseline $zhLongBaseline (relative reduction $( [math]::Round((1 - ($zhLongRate / $zhLongBaseline)), 4) * 100 )%)")
$md.Add("- en_short WER $enShortRate")
$md.Add("- clone_zh CER $cloneRate")
$md.Add('')
$md.Add('## Final film')
$md.Add('')
$md.Add("- Timeline total: $timelineTotal s; render total: $($render.total_sec) s; pip source: card")
$md.Add("- output/final.mp4: $((Get-Item -LiteralPath $final).Length) bytes, format duration $finalDuration s, video=$($videoStreams[0].codec_name) $($videoStreams[0].width)x$($videoStreams[0].height), audio=$($audioStreams[0].codec_name) $($audioStreams[0].sample_rate)Hz/$($audioStreams[0].channels)ch")
$md.Add("- Decoded cleanly with ffmpeg; final_video done=true; no orphan zonos3-server processes (before=$serverProcessesBefore after=$serverProcessesAfter)")
$md.Add('')
$md.Add("Assertions: $($script:Assertions.Count) passed. Raw CLI outputs: ``$CliDir``. Detailed JSON: ``$reportPath``.")
$mdPath = Join-Path $OutDir 'report.md'
Set-Content -LiteralPath $mdPath -Value ($md -join "`n") -Encoding utf8

Write-Output "zonos-real-e2e ok: $($script:Assertions.Count) assertions passed in $($report.duration_sec)s"
Write-Output "report: $reportPath"
Write-Output "markdown: $mdPath"
