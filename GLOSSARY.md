# 课影 CourseCast 术语表

单上下文（single-context）仓库。实现与文档中的领域术语以本表为准。

- **Project（项目）**：一次课程视频制作单元，由项目 ID、课件、逐字稿、配音、出镜视频、版式与产物组成；以文件为真相存放在数据目录中。
- **Deck（课件）**：用户提供的 PPT/PDF 源文件。
- **Slide（幻灯片）**：课件渲染出的单页图片，是画面与翻页的最小单位。
- **Script（逐字稿）**：按页对应的讲解文本；用 `---` 或页标记分页，缺页保留为空稿。
- **Page（页）**：一张幻灯片与它对应的逐字稿/音频的逻辑组合。
- **Timeline（时间轴）**：把逐页音频与页间静音拼成整条音轨，并记录每页时长与翻页点。
- **TTS（语音合成）**：把逐字稿变成逐页音频。引擎包括 `zonos`（本地 ZONOS3-Mini，新项目默认首选，支持预置音色与声音克隆）、`fake`（确定性测试）、`mimo`（云端克隆音色）、`edge`（在线预置音色）与 `sapi`（本机离线兜底）。项目偏好保存在 `tts` 字段（`engine`、`edge_voice`、`zonos_mode`/`zonos_voice`/`zonos_language`）。
- **Local ZONOS engine（本地 ZONOS 引擎）**：`zonos` 引擎，通过随包的 `zonos3-server.exe` 在本机 CPU 上运行 ZONOS3-Mini GGUF 模型；`zonos_mode` 为 `preset` 或 `clone`。新项目默认 `zonos`/`preset`/`meilin`/`zh`；旧项目已有的 `tts` 偏好保持原行为。
- **ZONOS preset voice（预置音色）**：ZONOS 固定的 12 个中英文音色：中文 `meilin`、`haoran`；英文 `cillian`、`imogen`、`jett`、`morgana`、`rupert`、`sakura`、`savannah`、`thaddeus`、`willow`、`wyatt`。请求使用音色的 `speaker_embedding_id` 与固定 `seed=42`，不需要声音授权。
- **Voice clone（声音克隆）**：用用户参考音频（入库为 `source/voice_ref.wav`，24kHz 单声道 pcm_s16le）合成目标音色；ZONOS 克隆以 `speaker_mode:"embedding"` + `speaker_audio_base64` 发送参考音频（依赖 `spk-encoder.gguf`），MiMo 克隆走云端 API。克隆模式缺少参考音频会直接拒绝，不请求服务端。
- **Voice consent（声音授权）**：使用真人参考音频做克隆（`mimo` 或 `zonos` 克隆模式）前的确认门；通过 `voice_consent --grant`（MCP `voice_configure consent:true`）记录，未授权不得调用克隆引擎。
- **Model prepare（模型准备）**：显式下载并校验 ZONOS3-Mini 共享模型缓存的动作（App Step4 下载按钮或 `cc-cli zonos_model_prepare --json`；只读状态用 `zonos_model_status --json`）。固定 39 个文件（3 个 GGUF 权重 + 12 个中英文音色的 audio/embedding/codes 文件）均带固定大小与 SHA-256，仅从 `hf-mirror.com` 获取，支持逐文件 Range 续传、`.part` 原子落盘与校验；合成/试听绝不隐式下载。默认用户级缓存目录为 `dirs::cache_dir()/coursecast/models/zonos3-mini`，`CC_ZONOS_MODEL_DIR` 可覆盖。
- **Model readiness（模型就绪）**：共享缓存中 39 个清单文件全部存在且通过大小与 SHA-256 校验的状态；未就绪、缺文件或校验失败时 ZONOS 合成与试听返回带准备指引的 `model_not_ready`，不静默下载、不降级。
- **Chunking（切段）**：ZONOS 长页按句子边界切成目标约 250 字的段（超长句硬切，不丢字符），同页各段复用同一音色与 seed；策略版本 `sentence-250-v1` 计入动态模型标识与输入指纹。服务返回的 44.1kHz WAV 经 ffmpeg 归一化为 24kHz 单声道 pcm_s16le 后拼接，单段失败不落盘。
- **Fallback event（降级事件）**：记录合成降级的 `{from, to, reason}`，同时写入 `project.json` 与合成报告。ZONOS 模型就绪但服务启动/健康检查/生成失败或重试耗尽时，合成只降级到离线 `sapi`（`zonos → sapi`，绝不滑向在线 Edge）；ZONOS 试听不降级，模型未就绪也不降级。
- **Project language scope（项目语言范围）**：ZONOS 项目仅支持中文 `zh` 与英文 `en` 两种语言；请求中分别映射为 `cmn` 与 `en_us`，音色与语言对应，切换语言未指定音色时使用该语言默认音色。
- **Service lifecycle（服务端生命周期）**：ZONOS 服务解析顺序为 `CC_ZONOS_BASE_URL`（外部服务，不健康探测也不终止）→ 健康的 `127.0.0.1:1919`（复用不终止）→ 在随机空闲回环端口拉起 `zonos3-server.exe`（`CC_ZONOS_SERVER` 可覆盖）。CLI/MCP 命令结束或失败时回收自己拉起的进程，App 维持单一受管子进程并在退出时终止。
- **Person（人像）**：用户提供的出镜视频。
- **Matte（抠像）**：从出镜视频提取 alpha 的独立阶段；失败或跳过时使用白卡圆角兜底。
- **Layout（版式）**：人像在画面中的位置、尺寸、形状与转场；自由版式字段为 `x_pct`/`y_pct`/`width_pct`，具体范围与校验以 AGENTS.md 和布局命令为准。
- **Stage（阶段）**：流水线中的一次可续跑步骤（课件解析、配音、时间轴、抠像、渲染等），记录输入指纹、产物与依赖。
- **Fingerprint（输入指纹）**：阶段输入的哈希；输入或上游依赖变化时使下游失效，避免误用旧产物。
- **Artifact（产物）**：阶段落盘的结果文件（PNG、WAV、alpha、MP4 等），由阶段记录引用并校验哈希。
- **Project lock（项目锁）**：同一项目同一时间只允许一个写命令；阶段 runner 假定调用方已持锁。
- **Command layer（命令层）**：`cc-core` 中共享的业务命令层；负责校验、授权门、锁、顺序与统一返回信封，边界见 AGENTS.md。
- **Generate（生成）**：一次串行跑完课件解析、配音、时间轴、渲染四段；抠像作为可选前置阶段。
- **Render（渲染）**：把幻灯片、人像/alpha、版式与整轨音频合成为最终 MP4。
- **Data directory（数据目录）**：项目与产物的根目录；App 使用系统应用数据目录，测试/CLI 可通过 `CC_DATA_DIR` 覆盖。
