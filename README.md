# 课影 CourseCast

把 PPT/PDF、逐字稿和一段出镜视频，自动合成为带讲解音轨、翻页对齐、人像画中画的课程视频。

![平台](https://img.shields.io/badge/平台-Windows%2010%2F11%20x64-0078D4)
![许可](https://img.shields.io/badge/许可-MIT-blue)
[![Release](https://github.com/deepsleepzzz0211/coursecast/actions/workflows/release.yml/badge.svg)](https://github.com/deepsleepzzz0211/coursecast/actions/workflows/release.yml)

课影是一个 Windows 桌面应用：选择课件、填入每页讲解稿、配置配音和出镜人像，就能在本地生成一门可以直接播放的微课视频。项目数据保存在本机，不依赖云端项目空间。

## 界面

> 截图取自真实 Tauri 窗口，使用合成演示课件与 Edge 音色，不含真实课程或声纹数据。

| 项目列表与新建项目 | 课件解析 |
|---|---|
| ![项目列表与新建项目](screenshots/home.png) | ![课件解析](screenshots/deck.png) |
| **配音配置** | **生成与自由版式** |
| ![配音配置](screenshots/voice.png) | ![生成与自由版式](screenshots/generate.png) |

## 功能

- **六步向导**：新建项目 → 上传课件 → 逐字稿 → 配置声音 → 出镜视频 → 生成。
- **课件解析**：支持 PPT/PDF 或图片文件夹，自动渲染每页画面。
- **逐字稿**：直接粘贴并按页分隔，或导入 PPT 讲解备注。
- **四种配音路径**（新项目默认本地 ZONOS）：
  - 本地 ZONOS3-Mini：新项目默认首选，支持 12 个中英文预置音色与本地声音克隆；模型准备好后在本机 CPU 离线合成；
  - MiMo 声音克隆：上传参考音频并确认授权，使用你本人的音色；
  - Edge 朗读：免 Key，直接选择晓晓/云希等预置音色；
  - Windows SAPI：离线兜底，ZONOS 服务不可用或 Edge 被限制时自动降级。
- **人像画中画**：RVM 抠像生成透明人像；也可以跳过抠像，使用白卡圆角卡片包住原视频。
- **自由版式**：拖动人像、调整位置和宽度，支持圆角/圆形与翻页动效。
- **可恢复生成**：课件、配音、时间轴、抠像、渲染分阶段执行；中断后只补未完成部分。
- **本地优先**：项目文件、素材和成片保存在本机；只有使用云配音时才会发送对应文本/参考音频。

## 项目状态

当前为 MVP：六步向导、本地出片、自由版式和人像兜底已可用；安装包通过 Releases 自动发布，尚未代码签名，欢迎通过 issue/PR 反馈问题。

## 环境要求

| 项目 | 要求 |
|---|---|
| 操作系统 | Windows 10 / 11 x64 |
| WebView2 | 通常随 Windows 自带；缺失时安装 Microsoft Edge WebView2 Runtime |
| 磁盘空间 | 建议预留数 GB（课件、视频、模型与临时文件）；ZONOS 模型缓存约 1.2 GB（39 个文件） |
| 内存 | 建议 8 GB 以上，抠像与渲染更吃 CPU/内存 |
| CPU | ZONOS 语音合成与抠像均为 CPU 推理，无需独立显卡；长页合成按分钟计 |
| 配音网络 | ZONOS 首次准备模型需联网从 hf-mirror.com 下载，准备完成后合成离线；MiMo 需要 API Key 与联网；Edge 朗读需要联网；SAPI 可离线 |
| 出镜视频 | MP4 / MOV，必选一段 30–60 秒半身出镜；背景不干净时可用白卡圆角兜底 |

## 安装

从 [Releases](https://github.com/deepsleepzzz0211/coursecast/releases) 下载最新的 `CourseCast_*-setup.exe` 并运行。安装包未签名，Windows SmartScreen 可能提示风险；发布页同时提供 SHA-256 校验文件。

如果还没有可用发布，也可以从源码运行或构建：

1. **从源码运行**：适合体验和开发，见下方“从源码运行”。
2. **构建 NSIS 安装包**：运行 `bash packaging/build-installer.sh`，产物位于 `target/release/bundle/nsis/CourseCast_*-setup.exe`。

## 快速开始

1. 启动 CourseCast，在首页点击“新建项目”，填写项目名称并选择输出分辨率。
2. 上传 PPT/PDF 或图片文件夹，等待课件页渲染完成。
3. 填写逐字稿：每页之间用 `---` 分隔，或从 PPT 备注导入。
4. 配置声音：
   - **本地 ZONOS（默认）**：在 Step4 点击下载模型（或运行 `cc-cli zonos_model_prepare --json`），选择中英文预置音色；切换到声音克隆时上传参考音频并勾选《声音授权确认》；
   - **MiMo 克隆**：粘贴 API Key、上传参考音频、勾选《声音授权确认》；
   - **Edge 朗读**：选择晓晓/云希，无需 Key 和声音授权。
5. 上传出镜视频；直接继续会使用白卡画中画，也可以先做抠像。
6. 在生成页调整人像位置/宽度和翻页动效，点击生成；成片在项目目录的 `output/final.mp4`。

## 从源码运行

### 前置工具

- Rust stable（MSVC toolchain）
- Node.js 20+ 与 npm
- Git Bash
- 完整 ffmpeg（含 `ffprobe`）在 PATH；开发/测试脚本会用到
- Windows 10/11 与 WebView2 Runtime

### 桌面开发

```bash
npm --prefix web ci
npm --prefix web run dev
cargo run -p cc-app
```

### CLI

```bash
cargo build --release -p cc-cli
./target/release/cc-cli.exe --help
```

CLI、MCP 与桌面应用共用 `cc-core` 的命令层，适合脚本或 AI 工具调用。

#### 本地 ZONOS 模型

```bash
cc-cli zonos_model_status --json
cc-cli zonos_model_prepare --json   # 下载/校验进度输出到 stderr，最终结果 JSON 输出到 stdout
```

- 模型文件固定为 39 个（3 个 GGUF 权重 + 12 个中英文音色的 audio/embedding/codes 文件），带固定大小与 SHA-256，只从 `hf-mirror.com` 下载，支持断点续传与原子落盘；约 1.2 GB。
- 默认缓存在用户级共享目录 `dirs::cache_dir()/coursecast/models/zonos3-mini`（Windows 为 `%LOCALAPPDATA%\coursecast\models\zonos3-mini`），App、CLI、MCP 共用一份；可用 `CC_ZONOS_MODEL_DIR` 覆盖（需指向包含 `gguf/` 的目录）。
- 模型未就绪时合成与试听返回 `model_not_ready` 并附准备指引，不会静默下载。
- 环境变量：`CC_ZONOS_BASE_URL` 指定外部 ZONOS 服务（按原样使用、不健康探测也不终止）；未设置时复用健康的 `127.0.0.1:1919`，否则自动在随机回环端口拉起 `zonos3-server.exe`（可用 `CC_ZONOS_SERVER` 覆盖路径）并在命令结束时回收。外部服务不会被终止。

### 构建安装包

```bash
bash packaging/build-installer.sh
```

构建前置：

- Git Bash + winlibs MinGW（gcc / nasm / mingw32-make），用 `MINGW_BIN` 指向 MinGW 的 `bin` 目录或加入 PATH；
- 首次构建会联网下载 zlib/x264/ffmpeg 源码，并按脚本内钉死的 SHA-256 校验；
- 还需要 `vendor/` 下的 RVM 模型、pdfium，以及 `.venv` 中的 onnxruntime.dll（这些大文件不随仓库分发，路径见 `packaging/stage-resources.sh`）；
- 安装包会打入 `zonos3-server.exe`、全部 `ggml*.dll` 与 ZONOS3 许可文件，但不包含 ZONOS3-Mini 模型权重；发布构建需提供 `ZONOS3_SOURCE`（默认指向本地 `zonos3-mini-test/ZONOS3` 源码目录）或 `ZONOS_SERVER_DIR`（指向包含 `zonos3-server.exe` 与 `ggml*.dll` 的 Release 目录），缺失时会明确失败。

可先自检工具链：

```bash
bash packaging/build-ffmpeg.sh --check
```

### 测试

```bash
cargo test --workspace
```

低内存机器建议串行运行：

```bash
cargo test --workspace -j 1 -- --test-threads=1
```

前端类型检查与构建：

```bash
cd web
npx vue-tsc --noEmit
npm run build
```

## 数据与隐私

- 项目、素材和成片默认保存在本机应用数据目录；开发/测试可用 `CC_DATA_DIR` 指定其他目录。
- ZONOS3-Mini 的模型缓存与推理全部在本机用户缓存目录，只有首次 `zonos_model_prepare` / Step4 下载会从 `hf-mirror.com` 获取权重；逐字稿与参考音频不会离开本机。
- MiMo API Key 存入 Windows 凭据管理器，不写进项目文件或日志。
- 使用 **MiMo 克隆** 时，逐字稿文本和参考音频会发送给小米 MiMo API；使用 **Edge 朗读** 时，逐字稿会发送给微软 Edge 服务；**ZONOS 与 SAPI** 为本地合成。
- 克隆音色（ZONOS 克隆与 MiMo）需要用户确认《声音授权确认》；ZONOS 预置音色不需要授权。
- **降级边界**：ZONOS 模型未就绪时直接报 `model_not_ready`，不降级；模型就绪但本地服务不可用或生成失败时，合成仅降级到离线 SAPI 并在 `project.json` 与合成报告中记录 `zonos → sapi` 的 fallback 事件，不会降级到 Edge；ZONOS 试听失败不会自动换成其他音色。
- 出镜视频、课件和成片不会上传到配音服务。

## 常见问题

| 问题 | 处理 |
|---|---|
| ZONOS 提示 `model_not_ready` | 模型未准备或校验失败：在 Step4 点击下载模型，或运行 `cc-cli zonos_model_prepare --json`；用 `cc-cli zonos_model_status --json` 确认 `ready=true`。 |
| ZONOS 合成自动变成系统音色 | 模型已就绪但本地服务启动/生成失败时会自动降级到 SAPI，并在 `project.json` 的 `fallbacks` 记录 `zonos → sapi`；检查 `CC_ZONOS_BASE_URL` / `CC_ZONOS_SERVER` 或端口占用后重跑该页。不会降级到 Edge。 |
| ZONOS 合成很慢或 CPU 占用高 | ZONOS 使用 CPU 推理（无需独立显卡），单页文本按约 250 字切段串行合成，长页耗时可达数分钟；请耐心等待并保持磁盘空间充足。 |
| ZONOS 克隆被拒绝 | 先让用户确认授权（`cc-cli voice_consent --project <id> --grant` 或界面勾选《声音授权确认》），并确认已用 `voice_configure` 上传参考音频。 |
| MiMo 无法开始克隆 | 确认 API Key 已保存、参考音频已上传，并勾选《声音授权确认》。 |
| Edge 朗读失败 | Edge 使用非官方接口，可能临时被限制；检查网络，或改用本地 ZONOS/MiMo/SAPI。 |
| 生成时抠像很久 | 抠像是 CPU 推理，长视频较慢；可在第 5 步跳过抠像，使用白卡画中画。 |
| 安装包被 SmartScreen 拦截 | 当前安装包未签名，属于预期行为；只运行可信来源的构建产物。 |
| 页面图片不显示 | 检查项目数据目录权限；开发模式下项目需位于应用数据目录，assetProtocol 才能读取预览图。 |

## 已知限制

- 仅支持 Windows x64。
- 抠像和渲染依赖 CPU，性能取决于机器配置与素材长度。
- ZONOS 仅支持中文/英文两种项目语言与 12 个固定预置音色；模型缓存约 1.2 GB，首次准备依赖 hf-mirror.com 网络；CPU 推理速度取决于机器配置（长页按分钟计）。
- Edge 朗读依赖非官方接口，随时可能失效并自动降级到 SAPI。
- 当前没有公开的签名安装包；从源码构建的安装包未签名。
- 真人与克隆音色的效果取决于参考音频质量、授权和 TTS 服务稳定性。

## 参与开发

```text
crates/cc-core   共享命令层、阶段、指纹与领域逻辑
crates/cc-cli    命令行外壳
crates/cc-mcp    MCP 工具面
crates/cc-app    Tauri 2 + Vue 3 桌面壳
web/             Vue 3 六步向导
packaging/       最小 ffmpeg、资源汇编与 NSIS 安装包
screenshots/     README 界面截图
```

- 代码结构与协作约定见 `AGENTS.md`，领域术语见 `GLOSSARY.md`。
- 提交前建议运行：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets`、`cargo test --workspace`，以及 `cd web && npx vue-tsc --noEmit && npm run build`。

## 许可

本项目原创代码以 **MIT** 发布，见根目录 `LICENSE`。安装包内包含的第三方组件仍按各自许可分发：

| 组件 | 许可 | 说明 |
|---|---|---|
| RVM 抠像模型 | GPL-3.0（权重同许可） | 分发含该模型的安装包时，按 GPL-3.0 提供源码或书面要约 |
| ffmpeg（含 libx264） | GPL-3.0 | 以独立进程调用，义务落在随包 ffmpeg 二进制 |
| pdfium / ONNX Runtime / Rust crates | Apache-2.0 / MIT / BSD 系 | 许可信息见 `packaging/SOURCE-OFFER.txt` |
| ZONOS3-Mini（含 `zonos3-server.exe`、`ggml*.dll`） | MIT | 权重按需从 hf-mirror 下载，不随仓库或安装包分发；安装包附 ZONOS3 LICENSE/NOTICE 与第三方许可 |
| MiMo TTS | 云服务 | 走服务条款，不构成代码依赖 |
| Edge 朗读 | 非官方接口 | 可能随时被限制；失败时降级到 SAPI |

当前仓库只分发源码，不发布安装包二进制。若将来分发安装包，需要同时满足 GPL 第三方组件的源码/要约义务，并补齐发行方信息与第三方声明。
