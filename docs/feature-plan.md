# MoreMusic 功能补全计划

> 制定日期：2026-12-24
> 基准：MoreMusic 0.2.0（commit 741d380）/ EchoMusic 2.3.4-beta.3（commit e31b8bff）
> 状态：三轮决策已确认；**v0.2.1、v0.3.0、v0.4.0 已于 2026-12-24 完成，v0.5.0 于 2026-12-25 完成，v0.5.1 整改与 v0.6.0（M6-01…M6-09，含文档化 spike 降级）于 2026-12-26 完成，v0.7.0（S7-01…S7-04 + 遗留小尾巴收口）于 2026-12-27 完成**（v0.4.0 的游客态在线接口已实测，登录态红心写接口未在真实账号验证；v0.5.0 的歌词/音效/播放回归均以离线 fixture 与单元/界面测试覆盖，KRC 在线搜索与真实音频设备听感未在本环境手测；smoke 的 reference-capture 步骤需在具备音频输出的环境复验；Windows WASAPI 独占与 Windows/macOS 动态库加载需真机手测；见 §6、§7、§8 完成记录）；本文件是后续排期、验收与范围裁剪的基线

## 0. 阅读说明

- **优先级**：P0 = 正确性 / 阻塞项 / 可信基线；P1 = 已承诺的功能补全；P2 = 可选 stretch 或 backlog；P3 = 明确不做。
- **规模**：S = 单点改动、少量文件；M = 跨 2–3 个 crate 或需要新测试/小协议；L = 跨多 crate、平台适配或新协议，风险较高。本计划不写虚假的“人日”估算。
- **Must / Nice**：每个里程碑固定 Must-have（阻塞发布）与 Nice-to-have（可顺延）；超时按裁剪规则执行，P0 正确性与回归测试不可降级。
- **证据边界**：本次分析为只读静态源码核对，未运行构建/测试；EchoMusic 的 server 子模块（KuGouMusicApi）在当前工作区未初始化，因此所有依赖在线接口的条目都遵循“spike 先行、录制 fixture、失败降级”的规则，不能仅凭接口文档承诺。

## 1. 目标、原则与约束

### 1.1 目标

1. 以 EchoMusic 2.3.4-beta.3 为功能参照，对 TUI 可行且值得做的差距做**全量清单 + 分级补全**；GUI-only 与形态不允许的能力显式列“不做”。
2. 先把文档、配置与已知行为不一致清理干净（Phase 0），再按四个功能里程碑推进：v0.3.0 → v0.4.0 → v0.5.0 → v0.6.0。
3. 保持 MoreMusic 的差异化定位：**本地曲库 + 31 段 MoeKoe EQ 复刻 + 轻量 TUI**，不把它做成 EchoMusic 的 Electron 等价物。

### 1.2 技术约束

- **平台**：Windows 优先；CI 维持 Windows + Linux；macOS 只保证可编译，不承诺平台专有集成（SMTC / MPRIS / WASAPI / ALSA 独占等）。
- **形态**：保持单可执行文件与纯 TUI，不引入 GUI 依赖；现有 1–9 数字屏与键位不重排。
- **安全边界**：维持各 crate 的 #![forbid(unsafe_code)]；仅 mm-secret（DPAPI）、新增平台适配 crate（如 mm-platform，承载 WASAPI/ALSA/SMTC 等 OS 集成）、DSP 动态库宿主 crate（如 mm-dsp-host）可例外，且例外必须隔离在最小文件面，业务 crate 只调用其安全封装。
- **依赖**：允许新增纯 Rust 依赖（保调变速、OpenCC 数据/转换、D-Bus 等）；不引入 FFmpeg 等大型原生依赖（DSP 动态库除外）。
- **数据**：SQLite schema 与 config.toml 迁移必须向后兼容；新增账号凭据沿用 DPAPI 封装并保留 .bak。
- **扩展**：不做通用插件运行时与插件市场；只把 provider / lyrics 内部 trait 化，为将来替换源留口子。
- **接口**：所有未验证的酷狗接口/第三方平台解析先做时间盒 spike；失败则返回 Unsupported 或降级，并在文档中记录，不阻塞里程碑。

### 1.3 里程碑裁剪规则

- 每个里程碑固定 Must-have 与 Nice-to-have；出现范围超时，优先保证按时发布与质量，Nice-to-have 顺延到下一里程碑。
- Must-have 中的 P0 正确性、回归测试、迁移测试不可降级；若某项因外部接口 spike 失败，降级方案需写入本文件与 CHANGELOG。
- 同一里程碑内按“被依赖项先做”排序；跨里程碑依赖未就绪时，后续里程碑可先做不依赖部分。

### 1.4 每个版本的发布门禁（Definition of Done）

    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    scripts/smoke.sh（Windows 上另跑 scripts/smoke.ps1）

- CHANGELOG.md 存在与 Cargo.toml 版本一致的版本段，且保留 [Unreleased]；changelog CI 通过。
- docs/parity.md 与本文件中该版本任务状态已更新；新增“不做/顺延”项有记录。
- 平台手测清单：Windows 音频输出/独占/媒体键（涉及版本）、80×24 终端布局与鼠标命中回归；Linux 至少完成构建与单测。
- 所有新增 fixture 测试进入仓库，实时网络测试标记 ignored。

## 2. 决策记录（已确认）

| 主题 | 决策 |
| --- | --- |
| 完成标准 | 以 EchoMusic 2.3.4-beta.3 为参照做全量差距清单；P0–P3 分级；Phase 0 先修文档/死设置/已知错误 |
| 形态边界 | 不做：桌面/任务栏歌词、动态壁纸、Mini 窗、毛玻璃/透明、主题中心、托盘、按钮式插件 UI、AirPlay；做：SMTC/MPRIS/媒体键、DLNA 投放、更新检查、真独占输出、单实例 IPC |
| 在线内容 | P0 发现与消费 → P1 账号与数据 → P2 实时与重社交；P2-light 为 v0.7 可选，重实时项进 backlog；不做蝰蛇/在线音效市场/权益绕过 |
| 播放 | 保调变速（纯 Rust 时间伸缩，0.1–5×）；Windows WASAPI 独占先行、Linux ALSA 独占在 P1；纯 Rust 可及格式补齐，其余移出扫描白名单；自然衔接放 P1，节奏融合仅调研；三路同步仅调研/预留 |
| 音效 | 31 段 EQ 为核心 + 本地 WAV/IRS 卷积空间音效 + 内部 trait + 自有极简 C ABI 动态库加载器（独立 unsafe crate，不兼容 EchoMusic ABI） |
| 本地数据 | 标签编辑仅单文件常用字段（不做批量）；CUE 虚拟分轨（不切分文件）；M3U/PLS 导入；备份 = 设置 + 本地用户数据 + 扫描根目录（排除缓存/凭据）；外部歌单 5 平台优先 + Spotify/Apple 条件支持；不做截图 OCR、不做歌曲下载/离线库 |
| 账号 | 概念版扫码/短信 + QQ/微信登录（spike 先行，token 导入兜底）；多账号；本地曲库/歌单/评分/本地历史共享，在线身份/云歌单/我喜欢/统计/续播按账号隔离 |
| 互动 | 评论只读、MV 仅元数据+外链/外部播放器；唯一新增写操作是酷狗红心/取消红心同步；不发评论、不点赞、不关注/私信 |
| 系统集成 | 更新只做检查与提示（不自替换）；全局热键只接系统媒体键（经 SMTC/MPRIS），不注册任意组合键；DLNA 只做投放不做服务器 |
| 歌词 | KRC 音译、OpenCC 6 档（原文+5 转换档）、手动搜索/多版本记忆、每曲偏移、过滤正则、复制/导出、终端主题；不做桌面歌词/壁纸 |
| 插件 | 不做通用运行时；只做内部 provider/lyrics trait 化 |
| 版本列车 | v0.2.1 Phase 0；v0.3.0 播放正确性与本地数据；v0.4.0 在线发现 P0；v0.5.0 歌词、播放体验与音效；v0.6.0 在线 P1 与系统集成；v0.7 可选 stretch |
| 界面导航 | 保留 1–9 屏幕，在线新功能放入「探索发现」子栏目/详情页；评论/歌词选择/MV/标签编辑用弹层承载 |

## 3. 差距与优先级总表

| 领域 | EchoMusic 基线 | MoreMusic 当前 | 目标与落点 | 里程碑 |
| --- | --- | --- | --- | --- |
| 文档/设置一致性 | — | parity 与代码多处不符；write_tags/index_embedded_lyrics/sleep_stop_after_current 存而未接 | 文档真实化、接线/隐藏清理、文案修正 | v0.2.1（Phase 0） |
| 播放正确性 | 保调变速 0.1–5×、独占输出、暂停淡出、HLS live | 变速改音高、独占仅告警、格式与扫描清单不一致、暂停无淡出 | 保调变速、WASAPI 独占、格式矩阵、淡入淡出 | v0.3.0 |
| 本地数据 | 无本地曲库/无下载 | 扫描/标签/封面/FTS5/歌单/收藏/历史/评分/监听/备份 | 标签编辑（单文件）、CUE 虚拟分轨、M3U/PLS、备份 v2、内嵌歌词索引 | v0.3.0 |
| 在线发现 P0 | 搜索多类、歌手/专辑、推荐/每日、FM、评论、MV | 仅单曲搜索/榜单/歌单/账号歌单/专辑详情（tab 隐藏）/我喜欢 | 搜索扩展、歌手/专辑页、推荐与每日、私人 FM、评论只读、MV 外链、红心同步 | v0.4.0 |
| 歌词 | LRC/A2 LRC/KRC、翻译/音译/注音、OpenCC 6 档（原文+5 转换档）、搜选/记忆、桌面/任务栏/壁纸 | LRC/KRC、翻译、简繁两档、全局偏移、在线获取 | 音译、OpenCC 6 档（原文+5 转换档）、手动搜索/多版本、每曲偏移、过滤正则、复制/导出、终端主题 | v0.5.0 |
| 播放体验 | 5 档过渡、缓存恢复、卡死重取、多桶续播、传输 | gapless + 等功率 crossfade、流式渐进播放、会话恢复 | 自然衔接、参数化淡入淡出、缓冲恢复/卡死重取、多桶续播 | v0.5.0 |
| 音效 DSP | 10 段 EQ、LUFS、IR 空间音效、DSP 引擎、音效市场 | 31 段 EQ 复刻、23 效果、35 预设、动态 EQ、真峰值、抖动、参考匹配 | 保持 31 段核心 + 本地 IR 卷积 + 可插拔 C ABI DSP | v0.5.0 |
| 在线账号 P1 | 5 种登录、多账号、统计/排行、外部歌单导入 | 概念版扫码/短信、单账号、无统计、无导入 | QQ/微信登录（兜底 token 导入）、多账号隔离、听歌统计、5 平台歌单导入 | v0.6.0 |
| 系统集成 | SMTC/MPNowPlaying/MPRIS、DLNA/AirPlay、全局快捷键、托盘、更新 | 无系统媒体控制、无投放、无更新检查 | Windows SMTC/媒体键、Linux MPRIS、DLNA 投放、更新检查、Linux ALSA 独占 | v0.6.0 |
| P2-light | 云盘/已购/免费听/刷歌 | 无 | 云盘列表播放、已购、免费听、刷歌（可选） | v0.7（stretch） |
| 重实时/社交 | 一起听、识歌识曲、云盘上传、关注/私信 | 无 | 仅 backlog + 可行性 spike | 不排版本 |

## 4. 版本列车

| 版本 | 主题 | 范围摘要 | 发布要求 |
| --- | --- | --- | --- |
| **v0.2.1** | 可信基线（Phase 0） | 文档对齐、死设置接线/隐藏、文案与配置修正、基线验证 | ✅ 已完成（2026-12-24）：不加新功能；全门禁通过 |
| **v0.3.0** | 播放正确性与本地数据 | ✅ 已完成（2026-12-24）：保调变速、WASAPI 独占、格式策略、暂停淡出、标签编辑、CUE 虚拟分轨、M3U/PLS、内嵌歌词索引、备份 v2（Windows 真机手测待复验） | 音频与格式 fixture 测试 + Windows 手测 |
| **v0.4.0** | 在线发现 P0 | ✅ 已完成（2026-12-24）：Provider 扩展与 spike、在线导航、分类搜索、歌手/专辑、推荐与每日、私人 FM、评论只读/MV、红心同步（游客态接口实测通过；登录态红心写接口未真机验证；综合搜索降级为分类合并） | 每个接口有 fixture；未登录降级明确 |
| **v0.5.0** | 歌词、播放体验与音效 | ✅ 已完成（2026-12-25）：KRC 音译与增强 LRC、OpenCC 6 档（原文+5 转换档）、歌词搜索/多版本记忆、每曲偏移/过滤正则、复制导出/歌词配色、自然衔接、缓冲恢复与自动重取、多桶续播、IR 空间音效、DSP C ABI 加载器（离线测试通过；真机听感/KRC 在线搜索待手测） | 歌词 fixture、DSP 等价测试、播放回归 |
| **v0.6.0** | 在线 P1 与系统集成 | ✅ 已完成（2026-12-26）：QQ/微信登录与兜底、多账号、听歌统计、外部歌单导入、Windows SMTC、Linux MPRIS、DLNA 投放、更新检查、Linux ALSA 独占 | 平台手测（部分真机项见 parity §9） |
| **v0.7.0** | P2-light 与遗留小尾巴收口 | ✅ 已完成（2026-12-27）：云盘只读列表/播放、已购单曲/专辑、概念版免费听（游客实测）、刷歌独立会话（游客实测）、CUE PREGAP/INDEX 00 精确边界（schema v8）、AIFF 渐进播放、歌单导出（.m3u8/.pls）、移除 `Config::session`、smoke python3 兼容 | 每个能力先 spike（完成记录见 §10.1） |

---

## 5. Phase 0 —— v0.2.1 可信基线

### P0-01 文档与现状对齐（Must · S）—— 已完成（2026-12-24）
- **目标/行为**：重写 docs/parity.md 为真实状态（已实现 / 部分 / 未做 / 存而未接），标注 EchoMusic 基准已从调研时的 2.3.3-beta.4 更新到 2.3.4-beta.3；统一 README 与 parity 的测试数字（以实际运行 cargo test 输出为准）；修正 README/architecture/parity 中“不变调变速”、备份含设置+数据库、全局快捷键、暂停淡出等不实描述；在 docs/research/echomusic-features.md 顶部加过期提示并链接本计划与 parity。
- **涉及/前置**：docs/parity.md、README.md、docs/architecture.md、docs/research/echomusic-features.md、CHANGELOG.md。无前置。
- **验收测试**：逐条审阅“done”项必须附代码或测试路径；repo 内不再出现互相矛盾的测试数字；文档中无旧错误表述。
- **风险 · 规模 · 级别**：文档再次漂移（每次里程碑结束复核）· S · Must。

### P0-02 设置项接线与清理（Must · S）—— 已完成（2026-12-24）
- **目标/行为**：让 playback.sleep_stop_after_current 真正接入睡眠定时“本首结束后停止”行为并补设置行（当前只读无入口）；library.index_embedded_lyrics 与 library.write_tags 在 Phase 0 只做隐藏/禁用与文案清理，真正接线分别落在 M3-08（内嵌歌词索引）与 M3-05（标签编辑器），不在 v0.2.1 提前实现；audio.exclusive 在真独占落地前明确显示“仅共享输出（真独占见 v0.3.0）”；ui.sort / ui.mouse / library.extensions 补设置行或降级为仅 config 文档项。
- **涉及/前置**：crates/mm-app/src/app.rs、crates/mm-ui/src/state.rs、crates/mm-core/src/config.rs、docs。无前置。
- **验收测试**：sleep_stop_after_current 行为单测；设置界面选项测试；维护一份“无死设置”检查表（设置行与 config 消费者一一对应）。
- **风险 · 规模 · 级别**：小行为回归 · S · Must。

### P0-03 已知行为与文案修正（Must · S）—— 已完成（2026-12-24）
- **目标/行为**：设置里的播放速度开放到引擎既有 0.1–5.0× 并如实写“当前变速会改变音高（v0.3.0 改为保调）”；修正 coverMode 选项与 config 注释/默认值不一致（auto / halfblocks / sixel / kitty / iterm2）；修正 README 命令与设置描述不一致处；把已知“文档比代码乐观”的项记入 parity 的“已知偏差”。
- **涉及/前置**：crates/mm-ui/src/state.rs、crates/mm-core/src/config.rs、crates/mm-audio/src/resample.rs（引用常量）、docs/parity.md。无前置。
- **验收测试**：设置值 0.1/5.0 边界保存测试；coverMode 各选项可保存/渲染；文档 grep 无旧表述。
- **风险 · 规模 · 级别**：低 · S · Must。

### P0-04 基线验证与 v0.2.1 发布（Must · S）—— 已完成（2026-12-24；smoke capture 待有音频环境复验）
- **目标/行为**：在干净工作区运行 fmt / clippy / test / smoke，记录真实测试数量并写回 README；按 Keep a Changelog 将 0.2.1 段写入 CHANGELOG，提升 Cargo.toml workspace 版本；确认 changelog CI 与 release workflow 通过。
- **涉及/前置**：CHANGELOG.md、Cargo.toml、README.md、scripts/check.sh。依赖 P0-01 至 P0-03。
- **验收测试**：上述命令全绿；smoke 成功；changelog 版本段与版本一致。
- **风险 · 规模 · 级别**：低 · S · Must。

### v0.2.1 完成记录（2026-12-24）

- 门禁：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace`（865 passed / 0 failed / 2 ignored）、`python3 scripts/changelog.py check`
  （workspace version 0.2.1）与 `scripts/changelog.py notes v0.2.1` 通过。`scripts/smoke.sh`：
  本机为无 ffmpeg/python、无可用音频输出设备的 Linux/WSL 环境；用临时 shim 生成合法 WAV/FLAC
  后 version+selftest、scan（indexed 2）与 EQ JSON 往返通过，reference capture 步骤因无音频设备
  失败（`no reference captured`），list devices 未执行——需在带音频输出的环境（Windows 优先）
  复验完整 smoke 门禁。
- 落地范围：重写 `docs/parity.md` / `README.md` / `docs/architecture.md` 并标注 EchoMusic 基准
  2.3.4-beta.3；新增 `docs/settings.md` 无死设置检查表与设置聚焦行提示；`sleepStopAfterCurrent`
  在播放器内真正实现（任意循环模式下曲末停止，取消预载/淡入淡出）并补设置行与状态栏标记；
  隐藏 `library.indexEmbeddedLyrics` 行；`audio.exclusive` 文案、播放速度 0.1–5.0 与变调文案、
  `coverMode` 选项/默认值/配置注释统一；`ui.sort`、`ui.mouse`、`library.extensions` 设置行；
  已知偏差记录与测试数量统一。
- 额外补齐的基线一致性：`ui.startScreen` 选项仅保留可恢复整页；`ui.sort=modified` 使用文件
  mtime；Settings 的 Repeat 与「队列结束即停」互斥双向生效；睡眠定时启动恢复/重置清零；
  鼠标捕获重置后重新应用；备份恢复弹窗文案修正。
- 未提前实现（按计划留待后续里程碑）：`library.writeTags` 接线（M3-05 标签编辑器取代）、
  `library.indexEmbeddedLyrics` 索引（M3-08）、保调变速/真独占/暂停淡出等 v0.3.0 范围。

---

## 6. v0.3.0 —— 播放正确性与本地数据

### M3-01 保调变速（Must · L）—— 已完成（2026-12-24）
- **目标/行为**：把播放速度从重采样倍率中分离；新增纯 Rust 时间伸缩模块（常用区间 WSOLA、极端区间 spectral 相位声码器，覆盖 0.1–5.0×），rubato 重采样只负责采样率转换；seek、单曲循环、暂停恢复、设备重开后保持当前速度；UI 设置范围统一 0.1–5.0×，文案改为“不变调变速”。
- **涉及/前置**：crates/mm-audio/src/resample.rs（拆分）、新增 tempo/时间伸缩模块、player.rs、crates/mm-audio/Cargo.toml；crates/mm-core/src/config.rs；crates/mm-ui/src/state.rs。需先做依赖选型 spike（质量/延迟/CPU/许可）。
- **验收测试**：离线正弦与扫频 fixture 验证 0.5/2.0/5.0× 输出基频不变、时长按倍速变化；seek/重开/暂停恢复后速度不丢；伸缩模式切换与延迟补偿单测；真实设备手测无明显杂音。
- **风险 · 规模 · 级别**：伸缩算法音质/延迟/CPU；引擎切换杂音；新依赖维护 · L · Must。

### M3-02 Windows WASAPI 独占输出（Must · M）—— 已完成（2026-12-24；真机手测待复验）
- **目标/行为**：在 Windows 实现真正的 WASAPI 独占打开与采样率/格式协商；设备忙或不支持时明确提示并回退共享输出（设置/状态栏显示当前“独占/共享”）；audio.exclusive 真正生效；切换设备或采样率时安全重开并保留播放位置；非 Windows 保持共享并显示平台说明。
- **涉及/前置**：新增平台适配 crate（如 mm-platform，唯一承载 WASAPI 的 unsafe/OS 调用并暴露安全封装）、crates/mm-audio/src/device.rs（安全抽象与回退）、Cargo target cfg windows、crates/mm-core/src/config.rs、crates/mm-ui/src/state.rs / 状态栏。前置：无；Linux ALSA 独占见 M6-09。
- **验收测试**：Windows 手测共享/独占切换、被占用报错与回退；回退/重开路径单测；非 Windows 构建与 clippy 不回归；smoke 覆盖 --list-devices。
- **风险 · 规模 · 级别**：WASAPI COM 与格式协商兼容性；静默回退误导用户 · M · Must。

### M3-03 解码格式策略与扫描白名单一致（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：定义“可解码格式”唯一事实源；评估并启用 symphonia 纯 Rust 可可靠支持的补齐（如 opus；aiff 视能力）；symphonia 不能可靠解码的 APE/DSF/WV 等从默认扫描 extensions 移除，自定义扩展被拒绝时给出明确提示；docs 记录格式支持矩阵（解码 / 扫描 / 播放）。
- **涉及/前置**：crates/mm-audio/src/decode.rs、crates/mm-audio/Cargo.toml features、crates/mm-core/src/config.rs、crates/mm-library/src/scanner.rs、crates/mm-ui/src/state.rs、fixtures。前置：格式能力 spike。
- **验收测试**：每种格式 fixture 的“可解码 / 被拒绝”行为一致；默认 extensions 不含不可解码项；自定义扩展被拒绝并提示；扫描相关测试更新。
- **风险 · 规模 · 级别**：symphonia 特性可用性不确定；已有库含 APE 等文件的报错体验 · M · Must。

### M3-04 暂停/恢复/停止淡入淡出（Must · S）—— 已完成（2026-12-24）
- **目标/行为**：为 pause、resume、stop、play 加短淡出/淡入（音频线程平滑增益斜坡，避免爆音）；默认时长内置合理值（如 5–20 ms，需要时进 config）；不拖慢界面响应，不破坏现有 crossfade/gapless 状态机。
- **涉及/前置**：crates/mm-audio/src/player.rs 与输出增益平滑；crates/mm-core/src/config.rs、mm-ui 设置（若可配）。前置：无。
- **验收测试**：离线测试检查起止斜坡包络与非有限值保护；暂停→恢复无跳变；speed/seek/设备重开组合不产生 NaN 或爆音；现有 crossfade 测试回归。
- **风险 · 规模 · 级别**：与过渡状态机交互 · S · Must。

### M3-05 标签编辑（单文件）（Must · L）—— 已完成（2026-12-24）
- **目标/行为**：本地曲库为选中曲目提供编辑弹层：标题、歌手、专辑、专辑艺术家、音轨号、年份、流派、封面、内嵌歌词；支持 MP3 / FLAC / M4A / OGG 写回（lofty）；原子写入（临时文件 + 替换），失败保留原文件并给出清晰错误；保存后刷新数据库索引与界面；不做批量编辑与批量重命名；用该能力取代 library.write_tags 配置。
- **涉及/前置**：crates/mm-library/src（元数据/写标签模块、scanner.rs、library.rs）、crates/mm-core/src/types.rs、crates/mm-app/src/app.rs（worker 与 actions）、crates/mm-ui/src/screens/library.rs + 弹层组件、mouse.rs/keymap.rs。前置：无（与 M3-03 共享格式矩阵）。
- **验收测试**：每个格式 fixture 读写 round-trip；只读文件/损坏文件失败且不破坏原文件；封面替换与数据库更新；弹层键鼠命中测试。
- **风险 · 规模 · 级别**：lofty 各格式写回差异、封面尺寸限制；写坏文件风险（必须原子+备份策略）· L · Must。

### M3-06 CUE 虚拟分轨（Must · L）—— 已完成（2026-12-24）
- **目标/行为**：解析 .cue（FILE / TRACK / TITLE / PERFORMER / INDEX 00/01、REM、PREGAP 基础支持）；扫描时识别同目录 CUE 与音频镜像并生成虚拟曲目（不切分文件，含起始偏移/结束边界、标题、歌手、专辑）；播放从虚拟曲目区间起播、seek 相对区间、结束后接下一轨，队列/gapless 正常工作；镜像整轨不再重复作为单曲展示（或提供明确规则）；不支持的镜像格式按 M3-03 提示。
- **涉及/前置**：crates/mm-library/src（schema、scanner、cue 解析模块）、crates/mm-core/src/types.rs（Track 虚拟标识/边界字段）、crates/mm-audio/src/player.rs（起止区间）、crates/mm-app/src/app.rs、crates/mm-ui/src（track list 展示、详情/状态）。前置：M3-03。
- **验收测试**：CUE fixture（FLAC + WAV）字段与偏移解析；虚拟轨起播/seek/结束/切歌单测；重扫不重复；无 CUE 行为回归；数据库迁移测试。
- **风险 · 规模 · 级别**：CUE 方言多；虚拟轨对队列、续播、封面、外键影响面大 · L · Must。

### M3-07 M3U / PLS 导入（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：从文件选择、路径或 CLI 导入 .m3u / .m3u8 / .pls 为本地歌单；支持相对/绝对路径、UTF-8 BOM、注释与扩展标签；缺失文件与重复条目报告；导入完成 toast 与结果摘要；不实现导出。
- **涉及/前置**：crates/mm-library/src（新 playlist_import 模块 + playlists.rs）、crates/mm-app/src（action/CLI）、crates/mm-ui/src/screens（歌单页导入入口/弹层）、dialog。前置：无。
- **验收测试**：m3u / m3u8 / pls fixture 解析（相对基准目录、BOM、缺失、重复）；导入结果数据库测试；UI 入口键鼠测试。
- **风险 · 规模 · 级别**：编码与相对路径基准 · M · Must。

### M3-08 内嵌歌词索引接线（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：实现 library.index_embedded_lyrics：扫描时提取内嵌歌词（USLT / UNSYNCEDLYRICS 等）写入曲库缓存/表，歌词加载优先查库并在文件变化时更新；开关实时作用于后续扫描与读取；旧库迁移。
- **涉及/前置**：crates/mm-library/src（schema、scanner、library）、crates/mm-lyrics/src（内嵌解析）、crates/mm-app/src（歌词加载）、crates/mm-ui/src/state.rs（设置行重新显示）。前置：无。
- **验收测试**：带内嵌歌词 fixture 扫描后可查询；开关 off 不索引并回退按需读取；schema 迁移测试；歌词显示回归测试。
- **风险 · 规模 · 级别**：schema 迁移与文件变化一致性 · M · Must。

### M3-09 备份 v2（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：备份格式升级 schemaVersion 2：设置（排除登录态、账号凭据、会话状态、窗口布局、设备身份等敏感/机器相关项）+ 本地用户数据（歌单、收藏、历史、评分）+ library.roots；不备份曲目索引缓存与封面缓存；保持读取 v1 备份并迁移；恢复保持现有合并语义并在 RestoreReport 中报告跳过/缺失。
- **涉及/前置**：crates/mm-library/src/backup.rs、library.rs；crates/mm-core/src/config.rs（可导出的设置子集）；crates/mm-app/src（ExportBackup / ImportBackup / CLI）；crates/mm-ui/src/screens/settings.rs 文案。前置：无。
- **验收测试**：v1 与 v2 读兼容；设置 round-trip 且断言不含 token/account/session；合并语义与报告单测；导入事务失败回滚。
- **风险 · 规模 · 级别**：隐私字段遗漏；机器相关字段移植后无效 · M · Must。

---

### v0.3.0 完成记录（2026-12-24）

- **落地范围（全部 Must）**：
  - M3-01 保调变速：`mm-audio::tempo`（WSOLA 0.5–2.0× / 相位声码器 0.1–0.5× 与 2.0–5.0× /
    1.0× bit-exact 旁路 / flush 与延迟补偿 / 模式切换 12ms 淡变）；`Resampler` 只做采样率转换；
    seek/单曲循环/暂停恢复/设备重开保持速度；设置 0.1–5.0× 文案“不变调变速”。
  - M3-02 WASAPI 独占：新增 `mm-platform`（unsafe 隔离 `windows.rs`），WASAPI 独占 PCM 16/24/32-bit
    立体声协商，设备忙/格式不支持明确中文告警并回退共享；状态栏显示 `设备 · 独占/共享`；
    非 Windows 共享并提示平台说明。交叉 `x86_64-pc-windows-gnu` check/clippy 通过。
  - M3-03 格式矩阵：`mm_core::formats` 唯一事实源 `mp3/flac/m4a/aac/ogg/wav/aiff`；启用 symphonia
    `aiff`（程序化 AIFF 解码测试）；APE/DSF/WV/Opus 移出默认、扫描时过滤、设置拒绝并 toast；
    新增 `docs/formats.md`。（symphonia 0.6.1 无 Opus 解码器，按计划降级为不支持并记录。）
  - M3-04 淡入淡出：内置 12ms（`FADE_MS`/`FadeEnvelope`）在回调门控路径处理
    pause/resume/stop/play/新曲/reopen；暂停静音不消费 ring、不漂移时钟、不计 underrun；NaN 保护。
  - M3-05 标签编辑：`E` 打开单文件弹层（键盘+鼠标），MP3/FLAC/M4A/OGG 原子写回（临时文件+替换，
    Windows .bak 回滚；DB 失败恢复原文件），封面校验/JPEG 缓存、内嵌歌词写回；曲库/FTS/视图刷新；
    `Library::edit_track_tags`；`library.writeTags` 配置删除（旧键仅未知键告警）；CUE 虚拟/在线曲目拒绝。
  - M3-06 CUE 虚拟分轨：解析器（FILE/TRACK/TITLE/PERFORMER/INDEX 00/01/PREGAP/REM/CATALOG/ISRC、
    多 FILE、BOM/CRLF、行号错误）；schema v6（`audio_path`/`cue_path`/`segment_start_ms`/
    `segment_end_ms`）；扫描以 `image#cue=NN` 行替代镜像单曲，重扫/监听更新不重复并清理过期行；
    Decoder/Player 按区间播放、相对 seek、到下一 INDEX 01 结束并保持预载/gapless；不支持镜像格式按
    M3-03 提示；详情显示 `[CUE start–end]`。限制：PREGAP 仅记录不补静音（PART-03 留 v0.6）；非 UTF-8 文本 v0.5.0 起先尝试 GB18030/Shift-JIS，仍失败才 lossy 并给扫描警告。
  - M3-07 M3U/PLS 导入：解析（BOM/CRLF、EXTINF/注释、相对路径、PLS 乱序、重复/缺失/非法统计）+
    事务式 `Library::import_playlist_file`（重名生成 `name (2)`，失败回滚）；`i` 弹层 +
    `--import-playlist FILE`；fixtures/playlist_import_it 覆盖。
  - M3-08 内嵌歌词索引：schema v5 `track_lyrics`（级联删除）；扫描/监听提取 USLT/UNSYNCEDLYRICS
    （空行表示“已索引无歌词”），未变文件按缺行回填，关闭时读取忽略缓存且变更文件删除旧行；
    设置行恢复并可重置，开启入队后台重建；标签写回使缓存行失效，应用在开关开时刷新；真实 MP3
    标签 fixture 测试覆盖。
  - M3-09 备份 v2：schemaVersion 2 = 设置子集（去 session/cookie/proxy/audio.device）+
    `libraryRoots` + 用户数据；v1 兼容；事务合并与回滚测试；应用恢复设置（保留本机敏感/机器字段）
    与非空 roots 后 reapply/save；设置页/弹窗文案更新。
- **门禁**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、
  `cargo test --workspace` 与 changelog 版本段检查最终结果见 `docs/parity.md §4` / `CHANGELOG.md`。
  `scripts/smoke.sh` 在本机（WSL，无系统 ffmpeg 与 `python` 别名）使用临时 shim（`ffmpeg` 经
  Python wave + `flac` 生成 14s WAV / 6s FLAC；`python`→`python3`）后**全流程通过**（selftest、
  scan indexed 2、EQ JSON 往返、`--list-devices`、reference capture 1024 bins @ 48 kHz，
  `smoke test ok`）；真实 ffmpeg/python + 有声卡环境的复验仍是发布前手测项。
- **未验证/顺延**：
  - Windows 真机 WASAPI 独占（设备占用回退、格式协商、事件驱动渲染）与主观音质/淡变听感未真机验证；
  - CUE `PREGAP` 虚拟静音未播（PART-03 留 v0.6）；非 UTF-8 CUE 文本已支持 GB18030/Shift-JIS 回退与 lossy 警告（不承诺覆盖所有编码）；
  - 在线 `m4a`/`aac`/`aiff` 仍整文件下载（渐进策略未扩展）。

---

## 7. v0.4.0 —— 在线发现 P0

> v0.4.0 的每个在线能力都依赖 M4-01 的 spike 结论；如果某接口 spike 失败，按 Q4 的裁剪顺序保留（搜索与详情优先 → 推荐/FM → 评论/MV），失败项在 parity 与 CHANGELOG 记录为 blocked/degraded。

### M4-01 Provider 扩展框架与接口 spike（Must · L）—— 已完成（2026-12-24）
- **目标/行为**：为 MusicProvider 增加可选方法（默认返回 Unsupported，不破坏现有实现）：分类搜索（歌单/专辑/歌手/MV/综合）、歌手详情/专辑/歌曲、专辑列表来源、推荐歌单/歌曲、每日推荐、私人 FM（next / trash / like）、评论与回复、MV 详情/链接、like / unlike、曲目喜欢状态等；为每个候选酷狗接口做时间盒 spike（签名、游客/登录可用性、风控、分页），把结论写入 docs/research/kugou-capabilities-2026.md 并录制 fixtures；只把验证通过的接口交给后续任务。
- **涉及/前置**：crates/mm-core/src/provider.rs；crates/mm-provider/src（kugou.rs、signing.rs、client.rs、models.rs）；fixtures/kugou/。前置：无（v0.4 阻塞项）。
- **验收测试**：扩展 trait 编译与默认降级；每个承诺接口有 fixture 映射测试；未支持能力返回 Unsupported 且界面显示降级文案；live 网络测试标记 ignored。
- **风险 · 规模 · 级别**：私有接口签名变化/风控/权益限制 · L · Must。

### M4-02 在线导航框架扩展（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：保留 1–9 数字屏不变；在「探索发现」内提供二级栏目（排行榜 / 歌单 / 歌手 / 专辑 / 推荐 / 每日 / FM 等，按可用性显示），栏目过多时使用二级切换条或层级导航；统一下级详情页的进入/返回/加载/错误态；评论、歌词选择、MV 外链、标签编辑复用通用弹层组件；保证 80×24 布局与鼠标命中区。
- **涉及/前置**：crates/mm-ui/src/state.rs、screens/online.rs、widgets/tabs.rs、window.rs、widgets/dialog.rs、mouse.rs、keymap.rs；crates/mm-app/src/app.rs 事件路由。前置：可与 M4-01 并行，先搭壳。
- **验收测试**：导航状态机单测与 80×24 渲染快照；鼠标点击/双击/返回/滚轮回归；现有排行榜与我的歌单功能不回归。
- **风险 · 规模 · 级别**：TUI 信息密度与键位冲突 · M · Must。

### M4-03 分类搜索扩展（Must · L）—— 已完成（2026-12-24）
- **目标/行为**：在线搜索支持综合 / 单曲 / 歌单 / 专辑 / 歌手 / MV 分类切换与分页（n/p 翻页），保留本地搜索 tab；按类型进入详情或播放/入队；忽略过期响应，显示加载/空/错误态；header 显示类型与页码；不纳入“歌词/译名/有声”分类（列 backlog）。
- **涉及/前置**：crates/mm-provider（搜索接口）、crates/mm-core/src/provider.rs 模型、crates/mm-app/src/app.rs 搜索处理、crates/mm-ui/src/screens/search.rs。前置：M4-01、M4-02。
- **验收测试**：各分类 fixture 映射与分页测试；请求竞态（旧响应不覆盖新查询）；分类切换键鼠与键盘测试。
- **风险 · 规模 · 级别**：接口字段/分页差异 · L · Must。

### M4-04 歌手与专辑浏览/详情（Must · L）—— 已完成（2026-12-24）
- **目标/行为**：歌手详情（基本信息、热门歌曲、专辑列表）；专辑列表入口（探索中的专辑/新碟或由歌手进入，重新启用隐藏的专辑 tab 前必须有真实列表源）；专辑详情（既有 album 接口 + 完整分页曲目）；所有曲目可播放、入队、加入歌单；未登录可看公开数据。
- **涉及/前置**：crates/mm-provider（artist / albums / audios / album songs）、crates/mm-app/src/app.rs（LoadArtist / LoadAlbum 等动作）、crates/mm-ui/src/screens/online.rs 或同目录详情视图。前置：M4-01、M4-02。
- **验收测试**：fixture 映射；分页走到 total；播放/入队/加歌单动作；错误态；80×24 布局快照。
- **风险 · 规模 · 级别**：接口签名与数据形态；长列表渲染性能 · L · Must。

### M4-05 推荐流与每日推荐（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：探索发现提供推荐歌单 / 推荐歌曲 / 每日推荐入口；需登录的接口在未登录时显示登录引导（打开账号弹窗）而不是报错；加载/空/错误态完整；播放、入队、收藏与现有队列一致。
- **涉及/前置**：crates/mm-provider（推荐/每日接口）、crates/mm-app/src/app.rs、crates/mm-ui/src/screens/online.rs 与状态。前置：M4-01、M4-02。
- **验收测试**：fixture 映射；未登录与登录态分支单测；UI 操作测试。
- **风险 · 规模 · 级别**：推荐接口风控/登录依赖 · M · Must（spike 失败时降级为已可用的公开推荐并在文档记录）。

### M4-06 私人 FM（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：启动/恢复 FM 会话，播放当前曲目，下一首请求新曲；喜欢/不喜欢（垃圾箱）动作映射接口并同步 UI；FM 作为独立播放来源，不污染普通队列；切歌/结束/错误状态处理；可退出 FM 回到普通队列。
- **涉及/前置**：crates/mm-provider（FM 接口）、crates/mm-app/src（播放来源/队列状态、持久化可选）、crates/mm-ui/src（FM 状态与操作键）。前置：M4-01、M4-02。
- **验收测试**：FM 状态机单测（next / 拒绝 / 错误 / 退出）；fixture 映射；普通队列回归测试。
- **风险 · 规模 · 级别**：FM 会话接口风控；与队列/gapless 状态机交互 · M · Must（spike 失败则降级为按歌单生成电台并记录）。

### M4-07 评论只读与 MV 元数据/外链（Nice · M）—— 已完成（2026-12-24）
- **目标/行为**：在线歌曲可查看评论（热门/最新排序、楼层回复、分页、复制文本），不发评论/回复/点赞；MV 提供列表与详情元数据、复制链接、调用系统外部播放器打开（可配置命令，失败提示手动复制）；终端内不播放视频。
- **涉及/前置**：crates/mm-provider（comments / replies / MV 接口）、crates/mm-app/src、crates/mm-ui/src（评论弹层、MV 详情与外链打开）、平台命令调用。前置：M4-01、M4-02。
- **验收测试**：评论 fixture 映射/分页/空态；MV 外链构造与 opener 命令拼装单测（不实际执行）；弹层键鼠测试。
- **风险 · 规模 · 级别**：评论接口登录/风控；外部 opener 平台差异 · M · Nice（P0 内最后顺延）。

### M4-08 酷狗红心同步（Must · M）—— 已完成（2026-12-24）
- **目标/行为**：登录状态下对在线曲目执行“红心/取消红心”，调用酷狗“我喜欢”写接口并刷新「我最喜爱」与列表红心状态；与本地收藏 f 键分离（本地收藏保持本地，在线红心用明确按键/操作并写入帮助与文档）；未登录提示登录；失败回滚并提示。
- **涉及/前置**：crates/mm-provider（like / unlike / 状态查询）、crates/mm-app/src/app.rs、crates/mm-ui/src（track list 标记、帮助、keymap）、docs。前置：M4-01。
- **验收测试**：fixture 请求/响应与错误回滚；红心状态刷新；未登录分支；本地收藏回归测试。
- **风险 · 规模 · 级别**：写接口鉴权/风控；与“我喜欢”歌单缓存一致性 · M · Must。

### v0.4.0 完成记录（2026-12-24）

- **落地范围（M4-01…M4-08 全部）**：
  - M4-01 Provider 扩展与接口 spike：mm-core MusicProvider 增加默认返回 Unsupported 的可选方法（分类搜索、
    歌手详情/列表、新碟/推荐专辑、推荐歌单/歌曲、每日推荐、FM 重置/下一批/反馈、评论/楼层、歌曲 MV/MV 详情、
    红心同步/喜欢状态）；mm-provider 新增对应模型与酷狗实现（含平台盐 signParamsKey）；新增 20 个录制/裁剪
    fixtures 与映射测试、请求体单测、ignored 实时冒烟测试；结论写入 docs/research/kugou-capabilities-2026.md。
    降级：/v6/search/complex 游客态返回 error_code 152，综合搜索改为合并 5 个分类接口（每类最多 4 条，round-robin 交错并按 (kind,id) 去重；total 为各类 total 之和并在 `category_totals` 保留明细，header 标注“各类合计/每类最多 4 条”，has_more 为任一分类还有下一页）。
  - M4-02 导航框架：在线屏扩展为 排行榜/我的歌单/推荐/每日/FM/歌手/专辑 七栏（自适应标签宽度，80×24 含侧栏
    仍完整可见）；推荐栏二级切换条（推荐歌单/推荐歌曲，w 或鼠标）；详情支持歌手-专辑返回栈、统一 loading/
    错误/空态；评论与 MV 复用居中弹层组件（widgets/online_modal.rs）并带鼠标遮罩。
  - M4-03 分类搜索：SearchCategory 六类（综合/单曲/歌单/专辑/歌手/MV）；在线搜索增加可点击分类条与
    header 类型/页码；←/→ 切类并重发查询；n/p 翻页；按命中类型播放或打开歌手/专辑/歌单/MV 详情；请求序号
    丢弃过期响应；本地搜索页不变。
  - M4-04 歌手与专辑：艺术家列表/详情（简介、热门歌曲、专辑列表，Tab 切换列表焦点）、新碟/推荐专辑列表入口
    （重新启用专辑栏）、专辑详情完整分页；曲目 Enter 播放整列表上下文队列（活动在线播放时同步镜像到普通
    队列视图，next/prev/队列跳转与入队一致）、e 入队；在线“加入歌单”按决策
    通过 h 红心同步进「我喜欢」（唯一新增写操作，不写任意云歌单，本地歌单仍只含本地文件）。
  - M4-05 推荐与每日：推荐歌单（/v2/special_recommend）、推荐歌曲（/musicadservice/container/v1/newsong_publish）
    与每日推荐（/everyday_song_recommend）游客态可用；加载/空/错误态；r 刷新当前子列表。
  - M4-06 私人 FM：mm-app/src/fm.rs 纯状态机（启动保存普通队列、缓冲下一首、空响应拒绝、错误保留会话、
    退出恢复原队列、abandon 不恢复）及单测；FM 独立播放来源不写普通队列；n/Enter 下一首、x 垃圾箱、h 喜欢
    （红心 + FM click_red）、Esc 退出 FM 恢复普通队列（暂停）；曲末自动续播；播放/下载失败保留 FM 并提示。
  - M4-07 评论与 MV：评论只读弹层（热门/最新排序、楼层回复、分页、复制文本 OSC52、鼠标/键盘操作）；MV 弹层
    （歌曲关联 MV 列表、详情元数据、复制链接、系统外部打开）；provider.mvOpener 可配置命令模板（支持 {url}，
    默认 Linux xdg-open / macOS open / Windows cmd start），打开失败复制链接并提示手动复制；终端内不播放视频。
  - M4-08 酷狗红心同步：h 对在线曲目红心/取消红心（与本地收藏 f 分离）；未登录提示登录不改变状态；乐观更新 +
    pending 防重入，provider 失败回滚并 toast；成功刷新「我最喜爱」与列表 ♥ 标记；请求体与成功信封 fixtures
    与单测；本地收藏回归测试保持通过。
- **验证边界**：2026-12-24 实测 live_discovery_and_comments_smoke 与 live_personal_fm_smoke 通过（覆盖分类搜索、
  歌手/专辑、推荐/每日、FM next、评论热门/最新/楼层、歌曲 MV/MV 详情）；红心 add_song/delete_songs 与 FM 反馈
  的登录态成功响应未在真实账号验证，仅验证请求构造/签名形态/响应信封与回滚逻辑。最新评论依赖 http 评论域名。
- **测试**：新增 provider 模型映射/请求体/live ignored 测试、UI 渲染/键盘/鼠标/弹层测试、FM 状态机测试、
  外部 opener 命令与红心回滚测试；全量测试数字见 README。

---

## 8. v0.5.0 —— 歌词、播放体验与音效

### M5-01 KRC 音译与增强 LRC（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：解析并显示 KRC language type 0 音译（与翻译并存/切换），保留增强 LRC 行内逐字时间与翻译；新增设置“显示音译”；歌词数据模型支持副行多轨；歌词页与合并正在播放页一致显示。
- **涉及/前置**：crates/mm-lyrics/src（krc.rs、lrc.rs、view.rs）、crates/mm-core/src/lyrics.rs + config.rs、crates/mm-app/src、crates/mm-ui/src/screens/lyrics.rs + now_playing.rs + state.rs。前置：无。
- **验收测试**：KRC fixture 音译配对/语言字段顺序测试；无音译回退；开关渲染测试。
- **风险 · 规模 · 级别**：KRC 变体与语言字段顺序 · M · Must。

### M5-02 OpenCC 6 档（原文+5 转换档）简繁转换（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：ScriptVariant 扩展为原文 / 简体 / 繁体 / 异体繁体 / 台湾正体 / 香港正体；引入 OpenCC 字典数据或纯 Rust 转换实现，替换/适配现有简繁表；歌词页、在线歌词缓存、复制/导出均按设置转换且不丢原文；文档注明二进制体积影响。
- **涉及/前置**：crates/mm-lyrics/src/script.rs（新 converter）、crates/mm-core/src/lyrics.rs + config.rs、crates/mm-ui/src/screens（歌词/设置）、Cargo 依赖。前置：无。
- **验收测试**：每档转换 fixture 对照（常用字/异体/台湾/香港用词）；切换后恢复原文；转换性能与内存粗测。
- **风险 · 规模 · 级别**：OpenCC 数据许可/体积；转换性能 · M · Must。

### M5-03 歌词手动搜索与多版本记忆（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：歌词页/正在播放页提供搜索歌词弹层：可改歌名/歌手搜索、候选列表（格式、时长差、来源）、实时预览、应用并记住当前曲选择；无结果/失败提示；可恢复自动匹配；按曲身份持久化（在线 hash；本地文件路径 + size/mtime 或内容哈希），切歌不串。
- **涉及/前置**：crates/mm-provider（歌词搜索候选，内部方法 trait 化）、crates/mm-app/src、crates/mm-library（kv 或新表）、crates/mm-ui/src（弹层 + lyrics screen + mouse/keymap）。前置：M4-01 的 trait 扩展可复用；无强依赖。
- **验收测试**：候选解析 fixture；选择持久化/恢复自动；预览与取消不改变当前；切歌后过期响应不覆盖。
- **风险 · 规模 · 级别**：候选字段/接口变化；持久化键冲突 · M · Must。

### M5-04 每曲偏移微调与过滤正则（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：在全局 lyrics.offset_ms 之外新增每曲偏移（毫秒步进，可在歌词界面调节并持久化，可重置）；支持歌词过滤正则（隐藏制作/版权等行），设置内校验正则并显示错误；全局与单曲偏移叠加用于显示和歌词行跳转。
- **涉及/前置**：crates/mm-core/src/lyrics.rs + config.rs、crates/mm-lyrics/src（view/filter）、crates/mm-library（kv 存储）、crates/mm-app/src、crates/mm-ui/src。前置：无。
- **验收测试**：偏移叠加与边界测试；正则校验与过滤行数测试；持久化/重置；损坏数据回退。
- **风险 · 规模 · 级别**：正则性能/回溯（限长度与复杂度）· M · Must。

### M5-05 歌词复制/导出与终端主题（Must · S；配色主题可顺延） —— 已完成（2026-12-25）
- **目标/行为**：复制当前行/全文（按开关包含翻译、音译）到剪贴板：优先终端 OSC52，失败则写入文件并提示路径；导出 .lrc / .txt 到指定文件；提供少量歌词页终端配色选项（跟随主题/高对比/自定义），不做皮肤系统与动画。
- **涉及/前置**：crates/mm-ui/src/screens/lyrics.rs、theme.rs；crates/mm-app/src（导出/CLI）。前置：无。
- **验收测试**：OSC52 序列生成单测、文件导出 round-trip；主题渲染快照；80×24 布局不回归。
- **风险 · 规模 · 级别**：终端剪贴板兼容 · S · Must（配色主题为 Nice）。

### M5-06 自然衔接与参数化淡入淡出（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：在 gapless / crossfade 之上新增“自然衔接”（利用尾部/首部能量包络重叠或交叉淡化，不依赖 BPM/节拍分析）；淡入淡出时长可配（含 0 与上限），新增起播淡入；明确与 gapless、单曲循环、自然结束的优先级；设置项与说明；不承诺节拍对齐/节奏融合。
- **涉及/前置**：crates/mm-audio/src（queue.rs、player.rs 过渡状态机）、crates/mm-core/src/config.rs、crates/mm-ui/src/state.rs。前置：M3-01、M3-04。
- **验收测试**：离线双轨 fixture 验证重叠/包络无削波、顺序正确、总时长合理；gapless 回归；设置即时生效测试。
- **风险 · 规模 · 级别**：过渡状态机复杂、与预载源竞争 · M · Must。

### M5-07 缓冲耗尽恢复与卡死自动重取（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：流式播放缓冲耗尽时暂停等待恢复（而非跳帧/直接报错），恢复后从准确位置继续；检测“位置长时间不前进/下载停滞”触发自动重取（绕过 URL 缓存重新解析并重试，最大次数与退避），失败后进入明确错误态并可自动下一首（可配/默认行为写文档）；记录日志。
- **涉及/前置**：crates/mm-app/src/stream_cache.rs、app.rs；crates/mm-audio/src/stream_source.rs、player.rs；crates/mm-provider/src/kugou.rs（过期 URL 刷新）。前置：无强依赖；与 M3-01/03 同期测试。
- **验收测试**：模拟慢/断 reader 与停滞计时单测；重试次数与缓存 key 隔离；成功恢复后位置连续；现有渐进播放测试回归。
- **风险 · 规模 · 级别**：重试风暴/状态机死锁 · M · Must。

### M5-08 多桶续播（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：为专辑 / 歌单 / 歌手（及后续有声，若存在）上下文记录独立续播位置（播放 ≥30 秒才记录，回退少量秒），同曲不同上下文互不影响；打开对应详情页时提供“继续播放”入口/提示，不自动抢占当前播放；在线上下文按账号 scope 预留隔离键；与全局会话恢复共存。
- **涉及/前置**：crates/mm-library（新表/kv）、crates/mm-core 模型、crates/mm-app/src（详情动作与播放启动）、crates/mm-ui/src（详情页提示）。前置：M4-04（歌手/专辑详情）；M3-06 虚拟轨兼容。
- **验收测试**：多桶独立/优先级/阈值/过期清理单测；详情页续播动作；会话恢复回归。
- **风险 · 规模 · 级别**：键设计与数据膨胀 · M · Must。

### M5-09 本地 IR 卷积空间音效（Must · M） —— 已完成（2026-12-25）
- **目标/行为**：导入本地 WAV / IRS 脉冲响应（单声道/立体声/真立体声，时长≤8 秒，超限拒绝）；空间音效开关、干湿比、预置管理（导入/重命名/删除）；未启用时 DSP 链必须与现有 MoeKoe 31 段链 bit-exact 等价，启用时在定义位置插入卷积 stage 并保持限幅/防爆音；UI 放在 EQ 窗口新增“空间” tab 或 Effects 内。
- **涉及/前置**：crates/mm-dsp/src（convolver.rs、chain.rs、新 spatial 模块）、crates/mm-core/src/eq/config（设置/预置）、mm-app 文件导入、crates/mm-ui/src/widgets/eq_panel.rs + state.rs、fixtures/audio。前置：无强依赖。
- **验收测试**：IR fixture 卷积能量/干湿比/声道测试；disabled 时与旧链输出 bit-exact；非法/过长 IR 拒绝；UI 与持久化测试。
- **风险 · 规模 · 级别**：链序影响插件 parity（禁用时必须等价）、CPU · M · Must。

### M5-10 DSP 扩展接口与加载器（Must · L） —— 已完成（2026-12-25）
- **目标/行为**：定义并文档化 MoreMusic 极简 C ABI（版本、init/destroy、process、参数读写、延迟查询；头文件 + 示例）；新增隔离 crate 作为唯一允许 unsafe 的 DSP 宿主，从配置目录 dsp-providers/ 加载 .dll/.so/.dylib，校验版本/元数据；设置中可选择/启用/停用；启用外部引擎时按约定替代内置 EQ/效果链（保留主限制/抖动/真峰值安全尾链），加载或处理失败自动禁用并 toast + 日志；提供 --list-dsp-providers / --inspect-dsp 诊断。
- **涉及/前置**：新增 crate（如 mm-dsp-host）、workspace Cargo.toml、crates/mm-audio + mm-dsp 接入、crates/mm-core（provider 记录/配置）、crates/mm-app/src（CLI/设置接线）、crates/mm-ui/src/state.rs、docs/dsp-provider-abi.md、fixtures 测试 cdylib。前置：M5-09 的链插入点设计。
- **验收测试**：测试用动态库在 CI 可构建平台加载/参数/处理/卸载；错误版本/坏库/处理失败回退；禁用时主链等价测试；#![forbid(unsafe_code)] 仅该 crate 例外。
- **风险 · 规模 · 级别**：进程内动态库崩溃不可恢复、ABI 兼容、跨平台加载；若 CI 动态库测试不稳定可降为 Nice 并后置文档 ABI · L · Must。

---

### v0.5.0 完成记录（2026-12-25）

- **落地范围（M5-01…M5-10 全部 Must）**：
  - M5-01 KRC 音译与增强 LRC：`mm-lyrics::krc` 按 `[language:]` 的 `type` 字段分发翻译（type 1）与音译（type 0）到 `LyricLine.romanization`（兼容旧结构与缺失语言块）；`lrc.rs` 覆盖增强逐字与翻译副行合并；`set_script`/`LyricsView` 同步转换 text/words/translation/romanization，字符数变化时清空 words 防错位；新增 `lyrics.showRomanization` 设置行与歌词页/合并正在播放页音译副行（`lyrics_key` 的 `t` 切换翻译，设置控制音译；Player 旧页 karaoke 同步显示）。测试：`mm-lyrics` KRC/增强 LRC/视图转回原文；`screens::lyrics::v050_*`。
  - M5-02 OpenCC 6 档（原文+5 转换档）：`mm-lyrics::script` 接入 `opencc-fmmseg 0.12`（`set_parallel(false)` 惰性单例，词典加载失败回退旧字表），以 OpenCC 上游 Apache-2.0 反向异体词典覆盖 `TWVariantsRev`/`TWVariantsRevPhrases` slot（`crates/mm-lyrics/data/`，附许可）实现 异体繁体（s2t→tw2t）、台湾正体（s2tw）、香港正体（s2hk）；`ScriptVariant` 扩展为 6 变体并贯穿 app `parse_script`、设置下拉、歌词页/复制/导出（始终从原始文档派生，不丢原文）。二进制体积影响（内置 zstd 词典约 598 KB 压缩 + 解压后数 MB 内存）记录在 `script.rs` 模块文档与 `data/README.md`。测试：6 档特征词/异体/港台用词矩阵、字符数保持、切换恢复原文、600 次转换性能边界。
  - M5-03 歌词手动搜索与多版本记忆：`MusicProvider::search_lyrics`/`lyric_by_candidate` 默认 Unsupported，酷狗实现候选搜索与按 id/accesskey 下载（优先请求格式，KRC 不可用回退 LRC）；`LyricsSearchModal`（歌名/歌手可改、Tab 字段/候选、↑↓ 选候选实时预览、Enter 应用、Ctrl+R 恢复自动匹配、Esc 关闭，80×24 居中弹层）；`ProviderEvent::{LyricSearch,LyricPreview}` 序号丢弃过期响应；`Library` kv 按 `lyric_identity_key` 持久化 `LyricChoiceRecord`（`lyrics:choice:`，在线 hash/本地 path+size+mtime/CUE 段隔离），手动选择在 `maybe_fetch_online_lyrics` 中优先/回退 auto；测试：provider 映射/下载封装/ignored live、库偏好隔离/损坏回退、keymap 弹层交互、widget 渲染。
  - M5-04 每曲偏移与过滤正则：`Library` kv `lyrics:offset:`（±60 s，损坏回退/隔离/重置），歌词页 `,`/`.` 步进 ±100 ms、`0` 重置，页脚显示 `单曲±Nms`，与全局 `lyrics.offsetMs` 叠加后用于行选择与高亮；`mm-lyrics::filter` 基于 Linetime `regex`（长度≤256、program size 限制，无回溯）编译/过滤，`lyrics.filterRegex` 设置行非法正则保存拒绝并提示、有效则实时重新派生视图。测试：偏移叠加/边界、过滤行数与时间顺序、非法/超长拒绝、library kv 隔离。
  - M5-05 歌词复制/导出与配色：歌词页/正在播放页 `y` 复制当前行、`Y` 复制全文（按显示开关含翻译/音译），走既有 OSC52 序列（抽取 `osc52_sequence` 纯函数单测），终端写失败回退写入 `<root>/clipboard-fallback.txt` 并提示路径；`e` 导出 `lyrics-export/<曲名>.lrc`（标准 LRC，翻译/音译同时间戳行，可 round-trip）与 `.txt`（`format_plain_text_with`）；`lyrics.theme` 四档（跟随主题/高对比/暖色/单色）在歌词渲染与设置行生效；80×24 四主题渲染无布局异常。测试：`mm-lyrics::export_tests`、app `osc52_sequence`/导出文件 round-trip、widget/屏幕渲染与配色。
  - M5-06 自然衔接与参数化淡变：`AudioSettings` 新增 `naturalTransition`（默认关）、`naturalTransitionMs`（默认 2000，封顶 12000）、`startFadeMs`（默认 12，0–2000）、`pauseFadeMs`（默认 12，0–500）、`autoNextOnStreamError`（默认关）；`transition_overlap_ms` 优先级（natural 时显式 crossfadeMs 优先、否则 naturalTransitionMs，关闭时仅 crossfadeMs）与单曲循环/`stopAfterCurrent` 优先；`mix_natural_frame` 以平滑能量包络偏置等功率曲线（`t_eff = t + 0.15*max(bias,0)*sin(πt)`，端点 0/1 锚定，相等能量退化为普通等功率）并逐帧峰值保护防削波；回调淡变按 pause/start 配置帧数（0=立即，起播用 start、暂停/恢复用 pause）；设置行/`apply_setting`/`set_audio_settings` 即时热更新（不再重开设备），变更过渡参数丢弃陈旧预载。测试：`fade_frames_ms`/回调帧数、`transition_overlap_ms`、自然单帧混合、双轨离线集成（顺序 440→660Hz、总重叠帧、峰值≤1、切换曲目）、`set_audio_settings` 更新与预载丢弃；既有 gapless/crossfade/stop-after-current 回归通过。
  - M5-07 缓冲耗尽恢复与卡死自动重取：`GrowableFile` 停滞超时默认 10 s（可设、测试用短超时）返回 `TimedOut` 且不推进读位置；`decode` 将 `TimedOut` 保留为 `MError::Io` 而非致命解码错误；Player `fill_block`/`mix_crossfade` 遇到流式饥饿保持源与精确位置、发一次 `PlayerEvent::StreamStalled`、恢复后清除并继续，不跳帧不失败；`GrowableFile::seek` 对仍在下载的流允许向前等待目标字节（受停滞超时约束）以支持重取后回定位；`StallDetector` 纯结构（显式时钟）；`mm-app::stream_recovery` 状态机（默认 3 次重试、500ms 起指数退避封顶 5s、每轮重取 `bypass_cache: true`、仅真实前进才清零计数、耗尽后 EnterError 或 autoNextOnStreamError 时 SkipNextTrack）；provider 新增 `stream_fresh` 与酷狗 URL 缓存按 `(id,quality)` 失效（其他 key 保留）；app 处理 `StreamStalled`/位置与字节进度/退避 tick，重取成功用新 attempt 重新拉流、延迟 seek 到保存位置，失败按状态机重试/报错/自动下一首并日志。测试：`StallDetector`、`GrowableFile` 超时后同位置续读与向前 seek 等待、解码层饥饿→补字节恢复无丢失/重复、`stream_recovery` 退避/上限/重复事件/auto-next、provider 缓存隔离；既有渐进播放/交叉淡化回归。
  - M5-08 多桶续播：`mm-library::resume` 用 kv `resume:buckets:v1` 存 JSON map（上限 500 桶淘汰最旧、90 天过期清理、损坏回退空表）与 `ResumeBucket`；`mm-app::resume_buckets` 纯 `ResumeTracker`（30 s 实播阈值、5 s 回退、暂停/seek 不计时、1 s tick 上限、tick 仅播放中累计、同曲不同上下文独立、在线桶 `account_scope` 键隔离）；app 在线专辑/歌单/歌手详情与本地歌单打开时生成 bucket 提示（`ResumeHint`，不自动抢占播放/不改全局 `session.json` 恢复），详情页底部显示「↻ 继续播放：曲名 时间 · 按 C 继续播放」，`Shift+C` 触发 `ResumeBucket` 从索引/位置恢复（在线通过 `pending_play_seek_ms` 在流 ready 后 seek，本地 PlayQueue+seek）。测试：阈值边界/回退、暂停与 seek 不计时、多桶互不覆盖、账号 scope 隔离、90 天清理、损坏回退、500 上限淘汰、keymap `C` 动作与提示渲染、会话恢复回归。
  - M5-09 本地 IR 卷积空间音效：`mm-dsp::spatial` 纯 Rust WAV 解析（PCM 16/24/32、float32、扩展 fmt、奇数字节填充、未知 chunk；`.irs` 按 WAV 容器；单声道/立体声/4 声道真立体声，>8 秒拒绝，采样率线性重采样），零算法延迟混合卷积（前 512 tap 时域 + 分区 FFT 尾部补偿），`Chain` 在 loudness_max 之后、limiter 之前逐样本插入；禁用或 wet=0 完全绕过并逐位保持旧链输出（`disabled_or_wet_zero_spatial_chain_is_bit_exact_to_plain_chain` 等 4 项链级测试）；启用后仍经 limiter/true-peak/dither 安全尾链限幅；预置导入（校验复制/重名 `-2` 后缀）/重命名/删除（`crates/mm-dsp::spatial` 辅助 + 测试）；设置行 `spatial.enabled/wetPercent/selected/import/rename/delete` 与 EQ 窗口新增「空间音效」tab（Enter 开关、j/k 切预置、h/l 调干湿比 ±5%，Tab 循环可达；数字 4–9 仍为屏幕快捷键不重排），`SpatialSettings` 独立于 `EqSettings` 保持插件 JSON 兼容。测试：卷积参考对齐/干湿比/真立体声、禁用 bit-exact、WAV 解析/非法/过长、预置管理、EQ tab 渲染与键。
  - M5-10 DSP 扩展接口与加载器：新增 `crates/mm-dsp-host`（workspace 中唯一允许 `unsafe` 的 crate，unsafe 仅限 `loader.rs`/`host.rs`，其余保持 forbid）；ABI v1：导出符号 `moremusic_dsp_entry_v1` 返回 `MmDspPluginApi`（`abi_version`、`struct_size`、`info`、create/destroy/process/set_parameter/get_parameter/latency_frames/reset），加载时校验版本/结构大小/必需函数指针/UTF-8 元数据/max_channels；`inspect_provider`/`scan_providers`/`resolve_provider_path`、`DspHost` 安全封装（Drop 先 destroy 后卸载、process 失败标记 Disabled、参数错误仅返回错误、Send 非 Sync）；C 头文件 `moremusic_dsp.h` 与 `docs/dsp-provider-abi.md`（契约/线程/示例/版本规则）；独立 cdylib 测试插件（gain/fail_next/64 帧延迟）与坏 ABI 插件，CI 集成测试真实构建加载/参数/处理/失败禁用/卸载重载 10 次/坏库拒绝/扫描；`DspAdapter` 在外部引擎启用时先跑 `DspHost::process` 再经 `Chain` 的安全尾链（旁路内置 EQ/效果快照，保留 limiter/tp/dither），处理失败自动禁用并回退内置链、延迟叠加报告；`PlayerCommand::{ApplySpatial,SetExternalDsp}` 与 `AudioChain` 默认方法；设置行 `dsp.enabled/provider`（启用前 `inspect_provider` 校验，失败禁用并 toast），CLI `--list-dsp-providers` / `--inspect-dsp <name|path>` 与 cli 测试。
- **验证边界与备注**：
  - 全 workspace 离线测试/界面测试覆盖上述验收项（最终数字见 `docs/parity.md §4` / `README.md`）。
  - 未在真实设备/真实账号手测：KRC 在线手动搜索与候选下载仅覆盖 fixture/请求映射与 ignored live 测试（本环境无真实账号）；空间音效 IR/外部 DSP 的听感与 Windows/macOS 动态库加载需真机手测（Linux 集成测试已真实加载测试 cdylib）；Windows WASAPI 独占、smoke reference capture 仍需有音频输出环境复验。
  - 非目标未引入：不做皮肤系统/动画、不做 BPM/节拍对齐、不做通用插件市场；外部 DSP 为可信本地动态库（进程内崩溃不可捕获，已在 ABI 文档声明），仅替代主链并保留安全尾链。
  - 版本发布：`Cargo.toml` workspace 0.5.0、`CHANGELOG.md [0.5.0]`、README/parity/settings/feature-plan 同步更新。
  - **v0.5.0 remediation（FIX-01…15 / PART-01…12）**：完成 P0 正确性修复（流恢复请求身份/非阻塞 seek/恢复状态机/交叉淡化预取/延迟 seek、歌词偏移与导出、DSP flags/采样率重建/空间预置原子性、歌词代际、OSC52 原子回退、外部打开器宽限期与 Windows rundll32、多桶续播缺失曲目提示）及 P1 口径/体验修正（stopAfterQueue 引擎级停止、Keys 全量绑定与冲突校验、CUE GB18030/Shift-JIS 回退与扫描警告、综合搜索交错/去重/分页口径、写接口业务失败校验与 HTTPS 评论回退标注、旧库不支持格式标记/过滤/仅移出索引、Windows CI 集成步骤与无 ffmpeg headless smoke、只读设置行与移除 `Screen::Scan`、备份范围文档）；PART-03 精确 PREGAP/INDEX 00 留 v0.6，AIFF 渐进播放为 spike，歌单导出降为可选 v0.6；详见 `docs/parity.md` §8 与 `CHANGELOG.md`。
  - **v0.5.1 发布（2026-12-26）**：上述整改归档为 `CHANGELOG.md [0.5.1]`，`Cargo.toml` workspace 0.5.1，README 徽章与 `docs/parity.md` §4 版本口径同步；功能范围与 v0.5.0 相同，发布 tag `v0.5.1`。

---

## 9. v0.6.0 —— 在线 P1 与系统集成

### M6-01 QQ / 微信登录与 token 导入兜底（Must · M/L） —— 已完成（含 token 导入兜底与扫码降级记录，2026-12-26）
- **目标/行为**：账号弹窗新增 QQ / 微信扫码登录 tab（依据 M4-01 spike 结论）；登录后换取并持久化酷狗概念版 token；若签名/风控不可用，提供“导入 token/userid JSON”实验性兜底并明确文案；二维码过期/取消/风控错误态清晰。
- **涉及/前置**：crates/mm-provider/src（auth.rs、signing.rs、kugou.rs）、crates/mm-core/src/account.rs、crates/mm-app/src/login.rs、crates/mm-ui/src/screens/account.rs。前置：M4-01 spike；与 M6-02 并行但复用其多账号存储接口。
- **验收测试**：登录流程 fixture/状态机测试；token 导入校验与存储测试；过期二维码/取消提示；DPAPI 落盘回归。
- **风险 · 规模 · 级别**：第三方登录风控/接口下线（失败则只交付 token 导入并标 blocked）· M · Must。

### M6-02 多账号与数据隔离（Must · L） —— 已完成（2026-12-26）
- **目标/行为**：凭据存储支持多账号列表/当前账号/按账号 DPAPI 加密，旧单账号文件迁移并保留 .bak；切换账号刷新在线身份、云歌单、「我喜欢」、在线历史统计与续播 scope，清空在线 URL 缓存与在途请求；本地曲库/自建歌单/本地评分/本地历史保持共享；退出登录可选保留账号数据；账号弹窗管理账号列表。
- **涉及/前置**：crates/mm-secret 或 account 存储、crates/mm-provider/src（client/auth 缓存）、crates/mm-app/src（account/session）、crates/mm-library（kv scope）、crates/mm-ui/src/screens/account.rs、docs/login.md。前置：现有单账号实现。
- **验收测试**：迁移测试；切换账号缓存/请求隔离测试；本地数据不变测试；退出保留/删除分支；非 Windows 明文回退告警。
- **风险 · 规模 · 级别**：凭据迁移/账号串数据；在途请求污染 · L · Must。

### M6-03 听歌统计与排行（Must · L） —— 已完成（本地统计交付；在线排行未做降级说明见下，2026-12-26）
- **目标/行为**：本地实听时长累计（暂停、seek、卡顿不计时；播放中周期结算）与历史统计视图：总时长/播放次数、最近 7 天与全部时间常听歌曲/歌手/专辑、35 天活动热力图（终端日历）、24 小时音乐时钟（终端柱/表）；本地统计账本与本地历史保持**账号间共享**（未登录也记录，符合“本地数据共享”决策）；仅在线听歌历史/排行等云端数据按账号 scope 隔离；支持文本/JSON 导出（不做图片分享）；在线听歌排行仅当 spike 通过时提供只读页签。
- **涉及/前置**：crates/mm-library（共享 listening ledger/统计聚合、schema 迁移）、crates/mm-app/src（播放事件结算）、crates/mm-ui/src/screens（History 统计子页）、crates/mm-provider（可选在线排行，账号 scope）。前置：无强依赖；在线排行需 M4-01 spike 与 M6-02 账号 scope。
- **验收测试**：计时规则单测（暂停/seek/卡顿不计）；聚合与历史裁剪不丢累计；热力图/时钟渲染测试；导出格式测试。
- **风险 · 规模 · 级别**：播放事件边界/双计；schema 迁移 · L · Must。

### M6-04 外部歌单导入第一波（Must · L） —— 已完成（Spotify/Apple 凭据降级与汽水反爬降级已记录，2026-12-26）
- **目标/行为**：导入弹窗/命令支持网易云、QQ 音乐、酷狗、酷我、汽水的公开分享链接及纯文本（“歌名 - 歌手”行）→ 解析曲目 → 酷狗搜索匹配 → 预览匹配/未匹配列表 → 新建歌单或添加到已有歌单（同名确认）；后台任务进度与取消；Spotify / Apple Music 仅在无需账号凭据可取公开元数据时实现，否则明确显示“不支持/需要凭据”；不做截图 OCR。
- **涉及/前置**：crates/mm-app/src（新 external 模块）、crates/mm-provider（搜索）、crates/mm-library/src/playlists.rs、crates/mm-ui/src（导入弹层与歌单页）、fixtures。前置：M4-01、M4-03（provider 搜索稳定）。
- **验收测试**：5 平台链接/文本 fixture 解析；匹配与未匹配报告；歌单写入与重名确认；取消/失败隔离；网络错误提示。
- **风险 · 规模 · 级别**：平台分享页结构变化/反爬 · L · Must（逐平台 spike 先行）。

### M6-05 Windows SMTC 与媒体键（Must · L） —— 已完成（真机浮层/媒体键手测列入发布手测，2026-12-26）
- **目标/行为**：Windows 注册 SystemMediaTransportControls，同步标题/歌手/专辑/封面/播放状态/时间轴；响应媒体键与按钮的播放/暂停/上一首/下一首/seek 事件，保持与 TUI 状态一致；可配置启用/禁用；非 Windows 不编译该模块。
- **涉及/前置**：平台适配 crate（如 mm-platform）的 Windows 模块（windows crate，unsafe 例外，对外暴露安全事件接口）、crates/mm-app/src（事件循环与 player 命令）、Cargo target cfg、crates/mm-ui/src/state.rs、docs。前置：播放事件模型稳定。
- **验收测试**：Windows 手测媒体浮层/键盘媒体键；事件映射单测；非 Windows 构建不回归。
- **风险 · 规模 · 级别**：WinRT COM 线程模型；封面/时间轴更新频率 · L · Must。

### M6-06 Linux MPRIS 与媒体键（Must · M/L） —— 已完成（2026-12-26）
- **目标/行为**：Linux 通过 D-Bus 实现 org.mpris.MediaPlayer2 与 Player 接口（元数据、播放态、位置、Seek/Next/Prev/PlayPause、封面），经桌面环境响应媒体键；服务随播放器启动并正确释放；可禁用；无 D-Bus 会话时降级不报错。
- **涉及/前置**：纯 Rust D-Bus 依赖（如 zbus）、独立平台模块、crates/mm-app/src、crates/mm-ui/src/state.rs。前置：无（可与 M6-05 并行）。
- **验收测试**：MPRIS 属性/方法映射单测；本地会话集成测试（可 ignore）；媒体键事件转发测试；非 Linux 构建不回归。
- **风险 · 规模 · 级别**：桌面环境差异；D-Bus 会话缺失降级 · M · Must。

### M6-07 DLNA / UPnP 投放（Must · L） —— 已完成（真机设备手测列入发布手测，2026-12-26）
- **目标/行为**：SSDP M-SEARCH 发现 MediaRenderer（设备数/超时限制），解析设备描述与 AVTransport/RenderingControl；投放当前队列到设备：本机 LAN HTTP 中转（路径 token 防越权、支持 Range、仅暴露当前与必要下一首、不转码），本地文件与已完成缓存的在线曲可投放（未完成缓存提示或等待）；推送/暂停/恢复/停止/seek/音量、队列切歌、断开恢复本机输出；设备记忆与音量；UI 目标选择/状态；不做 DLNA 服务器。
- **涉及/前置**：新 mm-app cast 模块（SSDP/SOAP/HTTP 服务）、crates/mm-audio/src（输出路由与本机静音/恢复）、stream cache、crates/mm-ui/src（投放弹层/状态）、Cargo 依赖、fixtures XML。前置：M5-07 缓存策略、M3 播放状态。
- **验收测试**：SSDP/SOAP 报文 fixture 解析；本地 HTTP Range/token 单测；投放状态机单测；live 设备测试 ignored；无设备/发现失败提示。
- **风险 · 规模 · 级别**：局域网设备兼容、防火墙/绑定地址、签名 URL 过期 · L · Must。

### M6-08 更新检查与 --check-update（Must · S） —— 已完成（2026-12-26）
- **目标/行为**：查询 GitHub Releases latest（走既有代理/超时配置，失败不影响启动），语义比较版本，提示新版本、Release 链接与更新日志；--check-update 无头输出（退出码区分有更新/无更新/失败）；设置页提供“检查更新”；不做下载与自替换。
- **涉及/前置**：crates/mm-app/src（cli.rs、main.rs、新 update 模块）、ureq、crates/mm-ui/src/state.rs、docs。前置：无。
- **验收测试**：Release JSON fixture 与 semver 比较（含预发布）；网络失败提示；CLI 退出码测试。
- **风险 · 规模 · 级别**：GitHub 访问受限（走代理配置）· S · Must。

### M6-09 Linux ALSA 独占输出（Must · M） —— 已完成（真机 hw 独占手测列入发布手测，2026-12-26）
- **目标/行为**：Linux 通过 ALSA hw 设备实现独占输出与采样率/格式协商，设备占用返回明确错误；与共享输出设备在列表/标注上区分；无 ALSA hw 设备的环境保留共享并说明；macOS 不承诺。
- **涉及/前置**：平台适配 crate（如 mm-platform）的 Linux ALSA 模块（unsafe/OS 调用例外，暴露安全封装）、crates/mm-audio/src（安全抽象与回退）、crates/mm-core/src/config.rs、crates/mm-ui/src/state.rs。前置：M3-02 的平台输出抽象。
- **验收测试**：构建与静态测试；有 ALSA 设备时手测；共享回退单测；设备忙错误路径。
- **风险 · 规模 · 级别**：Pulse/PipeWire 环境无 hw 设备（环境不具备可顺延并标注）· M · Must。

---

### v0.6.0 完成记录（2026-12-26）

- **M6-01 QQ/微信登录 + token 导入**：`auth` 模块实现 `/v6/login_by_openplat`（lite `t1/t2`、
  `params`/`pk` 加密、`secu_params` 解密复用 `finish_login`）、QQ 扫码四步流（独立 Cookie/UA、
  `hash33`、`ptqrshow` PNG 模块矩阵解码 + 4 模块静区、手动最多 10 跳重定向抓 `openid`/`access_token`）、
  微信扫码（纯 Rust SHA-1 签名、毫秒时间戳、`qrconnect` 长轮询与 408 续等、402/403 区分过期/取消），
  均支持显式取消与「已取消」状态。token/Cookie/JSON 文件导入先经 `profile`（失败再 `refresh`）在线
  校验才落盘。**spike/降级结论**：本环境无真实 QQ/微信手机账号，openplat 线上返回与风控行为未实测，
  已在 `docs/login.md` 与 `docs/research/kugou-capabilities-2026.md` 记录；遇到风控明确引导 token 导入兜底。
- **M6-02 多账号与数据隔离**：`accounts.json` v2 每个账号独立 DPAPI/plain 封装，首次从 `account.json`
  自动迁移并保留 `account.json.v1.bak` 与原文件（v2 保存不写旧文件）；「账号列表」支持切换、删除、导入；
  退出区分「保留账号退出」（`deactivate` 置 guest）与「删除凭据退出」（同时清遗留 `account.json`），
  删除时不写含被删 token 的 `.bak`。切换/登录/退出采用**双代际**（QR `qr_seq` + 账号 `session_seq`）
  并**整体更换** provider/fetch channel（旧后台发送端全部失效），重建 `Arc<KugouProvider>` 与缓存 agent，
  清空云歌单/我喜欢/详情/搜索结果/推荐/FM/流恢复与续播上下文，本地曲库、自建歌单、本地 `f` 收藏、评分、
  本地历史与按 `uid` scope 的续播桶保持原有共享/隔离语义；provider 刷新安装增加并发换号守卫。
- **M6-03 听歌统计与排行**：schema v6→v7 新增无外键级联的 `listening_daily` / `listening_hours`
  汇总表（曲库清理与 1000 条历史上限不影响累计），本地统计**账号间共享**。`ListeningTracker` 仅累计
  前后采样均 `Playing` 且非 stall、position 正常前进（排除暂停、卡顿冻结、seek 与休眠跳变）的真实墙钟
  时长，跨小时/午夜正确切分；单次会话实听满 **30 s** 计 1 次有效播放（只计一次）。History 页 `Tab`
  进入统计子页，展示总时长/播放次数、7 天与全部 Top 曲目/歌手/专辑、35 天热力图与 24 小时音乐时钟，
  支持文本与 JSON 导出至 `stats-export/`。**降级说明**：云端在线听歌排行仅做只读 spike 预留，未纳入
  本次交付（计划原文即“仅当 spike 通过时提供”）；本地统计账本按规格完整交付。
- **M6-04 外部歌单导入第一波**：`mm-app::external` + `Shift+I` 弹窗实现网易云、QQ 音乐、酷狗（复用
  已签名 provider 歌单接口）、酷我（`kw_token`+`csrf`）、汽水（`RENDER_DATA`）公开链接与纯文本/文本
  文件解析；标题/歌手/时长打分阈值匹配、后台进度、120 ms 限速、单次失败重试、连续 5 次失败中止、
  协作取消、同名冲突策略（追加到同名 / 自动重命名新建），确认后单事务写入远程 `Track` 行并可在线
  队列播放与 `d` 移出歌单。**spike 降级**：Spotify / Apple Music 明确返回“不支持/需要凭据”（按
  计划降级规则标 blocked），汽水命中反爬/App-only 落地页时返回明确降级提示并建议纯文本导入；
  外站真实在线分享页未在本环境声明线上实测，全部由离线 fixtures 覆盖。
- **M6-05 / M6-06 SMTC 与 MPRIS**：`mm-platform` 统一安全 facade `MediaCommand`/`MediaSnapshot` +
  `SmtcSession` / `MprisSession`（非目标平台 stub）。SMTC 在专用 MTA 线程更新元数据/封面/时间轴并回传
  媒体按钮与进度跳转；MPRIS 用 `zbus` 5.19 blocking session bus，接口方法只发 channel 与读快照（无
  blocking-sandwich 死锁），无 D-Bus 会话返回 `Ok(None)` 静默降级。外部媒体命令统一走
  `App::on_player_command`（保留在线队列/FM/缓冲 seek 拦截规则），Settings 开关实时启停。
  MPRIS 已在真实本地 D-Bus 会话集成测试通过；Windows SMTC 通过 `x86_64-pc-windows-gnu` 交叉
  check/clippy，Windows 真机浮层与媒体键列入手测清单。
- **M6-07 DLNA 投放**：`mm-app::cast` 纯 Rust 实现 SSDP 发现、XML 服务 URL 解析、SOAP/UPnP fault、
  DIDL-Lite 与本地 HTTP Range + 128-bit token 媒体中转（仅保留当前与前一曲 ≤2 个 token，杜绝越权路径），
  `MediaRelay` 回环 socket 实测 200/206/416/405/404 与干净退出。`F6` 弹窗与 Settings 行支持连接、
  断开、重搜、音量；投放时本机静音并在断开/退出恢复原静音状态，未缓存完整在线曲与 CUE 分轨给出明确
  提示不强行转码。真实 DLNA 音箱/电视手测列入手测清单。
- **M6-08 更新检查**：`--check-update` 与设置「关于 → 检查更新」实现（退出码 0 已最新 / 10 有新版 /
  1 失败），semver 比较、代理与超时继承、结果弹窗并复制发布页 URL；启动自动检查默认关闭、失败静默
  不影响启动；不做下载或自替换。
- **M6-09 Linux ALSA 独占**：`mm-platform::alsa` 用安全 `alsa` crate 打开 `hw:` PCM（专用渲染线程），
  S32LE/S24_3LE/S16LE 与多采样率候选协商、EBUSY 归类与中文占用提示、EPIPE `prepare` 恢复；`mm-audio`
  在 Linux `audio.exclusive=true` 时优先尝试并失败回退 CPAL 共享，`hw` 设备在列表中区分标注，状态栏
  显示独占/共享。真实 PulseAudio/PipeWire `hw` 抓取与环境限制（无独占声卡环境可顺延手测）按计划在
  发布手测中记录。
- **发布期额外修复与门禁**：
  - 修复用户反馈 **「流式播放重试失败：流式重取缺少曲目标识」**：整曲缓存完成或下载失败后
    `stream_key`/`pending_remote` 已清空而恢复逻辑仍用 `remote_now` 判定活跃流并仅靠这两个字段取键，
    导致空键空转 3 次重试进入错误。现改为仅对真实进行中的增长流（`active_growing_stream`）启动卡顿
    恢复，refetch 键与目标曲目按 `remote_id` 纯函数推导并忽略陈旧异曲键，已完整落盘缓存曲目直接本地
    恢复不重复下载，离开在线/切本地曲目彻底清理 `current_remote_id` 与恢复状态，附回归单测。
  - 修复 v0.5.1 master CI 在 Rust 1.101 上双平台失败的 `manual_range_patterns` lint
    （`mm-ui/src/keymap.rs` `'j' | 'k' | 'i'` → `'i'..='k'`）；CI 与 Release workflow 固定
    `toolchain: 1.101.0` 避免 stable 漂移再次无预警打断发布。
  - **实测门禁（2026-12-26）**：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets
    -- -D warnings` 在 Rust 1.100.1 与 1.101.0 均通过；`cargo test --workspace` 在两种工具链上均为
    **1311 passed / 0 failed / 5 ignored**（ignored 数与 v0.5.1 持平，未新增默认跳过测试）；
    `scripts/smoke.sh` headless 通过；`mm-platform`/`mm-core`/`mm-ui` 的 `x86_64-pc-windows-gnu`
    交叉检查通过（完整 mm-app 交叉链接因沙箱缺 `x86_64-w64-mingw32-gcc` 不能在本机跑 `cc-rs` 依赖，
    由 GitHub `windows-latest` MSVC CI 原生验证）。
- **仍未关闭的手测/后续事项**：见 `docs/parity.md` §9 与 `docs/login.md`「已验证与未验证边界」；
  PART-03 CUE `PREGAP`/`INDEX 00` 精确边界（涉及独立 schema 语义）本次未强行并入，继续保留在
  v0.6.x/v0.7 独立迁移决策中。

---

## 10. v0.7 可选 stretch 与 backlog

### 10.1 v0.7.0（P2-light + 遗留小尾巴，已完成 2026-12-27）

| ID | 能力 | 状态与实测结论 | 验证边界 |
| --- | --- | --- | --- |
| S7-01 | 云盘列表与播放 | ✅ 已实现（只读，不含上传/删除）：AES/RSA `/v1/get_list` + `musicclound` tracker 取流 + 云盘/流缓存接入，探索发现「云盘」栏目分页/播放/入队/红心；未登录明确提示登录 | 上游云盘 tracker 对公共 hash 实测返回业务码 `82003` 而非 `20006` 签名错误（签名已被接受）；真账号云盘列表和自有文件 URL 需登录账号手测复验 |
| S7-02 | 已购歌曲/专辑 | ✅ 已实现（只读）：`get_goods` / `get_album_goods`，「已购」栏目 `w` 切单曲/专辑、`n`/`p` 翻页、Enter 播放或打开专辑详情；未登录明确提示 | 登录态成功响应需有购买记录的账号真机复验（已测未登录错误路径与契约 fixture 解析） |
| S7-03 | 概念版免费听 | ✅ 已完成并游客实测通过：`/concepts/v1/ai/recommend_song`（`clientver=11621`、6 公共参数概念盐签名、数值型 body）；fixture `fixtures/kugou/free-listen.json`；实测曲目可经现有 `stream` 解析可播放 URL | 会员/试听权益不绕过，按交付音质与试听片段提示如实显示 |
| S7-04 | 刷歌 | ✅ 已完成并游客实测通过：`gateway.kugou.com/homediscoverrec/v1/client/home_discover_rec`（`papi.kugou.com` 实测 404 已弃用；`clientver=20809` 避免静默空列表）；fixture `brush-discover.json`；独立 `FmState` 会话保存/恢复普通队列，支持 `n`/`h`/EOF 连播与 `Esc` 恢复；`x` 跳过当前首并明确提示不上报（无已验证公开不喜欢接口） | 不涉及登录态权益绕过；无公开 dislike 上报端点已文档化 |

遗留小尾巴收口（同日完成）：
- **PART-03 CUE 精确边界**：schema v7 → v8 新增 `segment_pregap_ms`；上一轨 `end_ms` 为下一轨 pregap 起点，有效前导 `max(PREGAP, INDEX01-INDEX00)` 在解码器中以静音帧先播（虚拟轨时间轴 `[0, pregap)`，可变速/可 seek 进静音区），首轨 HTOA 不塞进首轨；含 v7→v8 迁移测试、重扫持久化测试与 pregap 解码测试。
- **PART-07 渐进播放**：AIFF spike 通过（仅 12 KB 头部可 probe 解码并续传完整）并加入 `streamable_format`；m4a/mp4 实测非 seek `isomp4` 在 `moov` 后置时报 `missing moov atom`，保持整文件下载并有测试佐证。
- **PART-10 歌单导出**：`playlist_export` 支持 `.m3u8`/`.m3u`/`.pls`（相对/绝对路径、远程行跳过计数），TUI `O` 对话框 + CLI `--export-playlist NAME_OR_ID FILE`；导入 round-trip 与 smoke 端到端覆盖。
- **工程清理**：移除遗留占位字段 `Config::session`（旧 `config.toml` `[session]` 兼容忽略）；`scripts/smoke.sh` 支持 `python3` 回退与 `PYTHON` 覆盖；清理全部 Cargo manifest 警告。
- **门禁实测（2026-12-27，Rust 1.100.1）**：`fmt --check` 与 `clippy --workspace --all-targets -D warnings` 零警告通过；`cargo test --workspace` **1326 passed / 0 failed / 7 ignored**（2 个新增 ignored live spike 手动运行均通过）；`scripts/smoke.sh`（含新歌单导出→导入步骤）通过；`python3 scripts/changelog.py check` 通过。

### 10.2 Backlog（不排版本，仅能力级 + 可行性 spike）

| 项目 | 暂不排期理由 / 启动条件 |
| --- | --- |
| 一起听（长连接房间、聊天、队列同步） | 需要 RMS 长连接与房间协议，成本高；启动条件：P0/P1 完成且独立 spike 通过 |
| 听歌识曲（麦克风/系统音频采集 + 指纹） | 需要平台原生采集与指纹接口；启动条件：Windows 采集 spike 与隐私评估 |
| 云盘上传（分片、秒传、匹配、安全验证） | 分片上传与风控复杂；启动条件：上传协议 spike + 安全评审 |
| 关注 / 粉丝 / 访客 / 私信 | 社交写操作与账号风险；若启动需单独决策 |
| 节奏融合 / 节拍对齐 | BPM/节拍/段落分析成本高、TUI 收益有限；列为 v0.5 后的独立研究项 |
| 三路同步混音 / 人声伴奏切换 | 依赖多轨音源可得性与授权；只做引擎内部预留与调研，不做承诺 |
| m4a / mp4 / aac 渐进播放 | 已做 PART-07 spike：非 seek `isomp4` 在 moov 后置时于 mdat 处拒绝 probe（有测试）；保持整文件下载 |
| 有声内容搜索 / 长音频 | 接口存在但 EchoMusic 亦无完整页面；等在线 P0 稳定后再评估 |
| 歌词/译名搜索分类、插件歌词源 | 本轮优先级低于主搜索分类；trait 已预留 |
| 云歌单管理（创建/编辑/收藏他人歌单） | 写操作风险与需求未确认；只保留读取与红心 |

## 11. 明确不做清单（P3）

- GUI-only：桌面歌词、Windows 任务栏歌词、动态歌词壁纸、Mini 独立窗、毛玻璃/透明、主题中心/皮肤系统、系统托盘、按钮式插件 UI。
- AirPlay（RAOP/ALAC）投放。
- 通用插件运行时、插件市场与插件签名体系（只保留内部 provider/lyrics trait）。
- 在线音效市场、蝰蛇音效/蝰蛇音质档、10 段 EQ 复刻。
- 评论发送/回复/点赞、关注/粉丝/私信写操作（评论只读，红心是唯一新增写操作）。
- 外部歌单截图 OCR 导入；歌曲下载/离线曲库。
- 自动替换二进制更新；任意组合键全局热键注册。
- DLNA 媒体服务器（只做投放）。
- 声明的“完整 EchoMusic 对齐”：不以 Electron 桌面功能数量为目标。

## 12. 依赖与关键路径

- **v0.4 关键链**：M4-01（Provider 扩展 + spike）→ M4-02 导航壳可并行 → M4-03 搜索 / M4-04 歌手专辑 / M4-05 推荐 / M4-06 FM；M4-08 红心依赖 M4-01。
- **v0.5 关键链**：M3-01/M3-04 → M5-06 自然衔接；M4-04 → M5-08 多桶续播（歌手/专辑桶）；M5-09 链插入点 → M5-10 DSP 加载器；M5-01/02 可并行于播放任务。
- **v0.6 关键链**：M3-02 平台输出抽象 → M6-09 Linux ALSA 独占；M5-07 缓存策略 → M6-07 DLNA 投放；M6-02 账号存储 → M6-01 登录与 M6-03 统计 scope；M6-05 与 M6-06 可并行。
- **可并行轨道**：平台集成（Windows SMTC / Linux MPRIS）与在线 Provider 独立；歌词/OpenCC 与播放引擎独立；标签编辑/CUE 与在线任务独立。
- **阻塞规则**：spike 失败不阻塞里程碑，只把对应任务降级/顺延并记录；Must 中的正确性项失败（例如保调变速或链等价测试）阻塞发布。

## 13. 风险登记

| 风险 | 影响 | 缓解 | 触发后的动作 |
| --- | --- | --- | --- |
| 酷狗私有接口签名/风控/权益变化 | 在线 P0/P1 功能不可用 | 每个接口先 spike + 录制 fixtures；trait 默认 Unsupported；live 测试 ignored | 降级为公开接口或标记 blocked，更新 parity；不阻塞其他任务 |
| 时间伸缩算法音质/延迟/CPU 不达标 | v0.3 核心体验 | 依赖选型 spike + 离线谱分析测试 + 延迟补偿；可调缓冲 | 缩短期望范围、切换备选纯 Rust 实现；仍须不改音高 |
| WASAPI / ALSA 独占设备兼容 | 输出失败或无声 | 明确回退共享+错误提示；Windows 手测矩阵；平台隔离 | 回退共享并提示，记录设备差异 |
| 动态 DSP 库导致进程崩溃 | 播放器崩溃 | 独立 unsafe crate、版本/元数据校验、失败禁用、文档说明；ABI 简单 | 默认关闭；必要时把 M5-10 降为 Nice 仅交 ABI 文档 |
| 80×24 终端布局与键位过载 | 可用性下降 | 保留 1–9 屏幕，子栏目/弹层；布局快照测试 | 拆分二级栏目/折叠低频操作 |
| OpenCC 数据体积/许可 | 二进制增大、合规 | 记录体积增量；只引入所需词典并保留许可声明 | 用精简词典或按 feature 维护 |
| 多账号迁移/串数据 | 用户数据错乱 | 迁移测试、账号 scope 键、切换时清缓存与在途请求 | 回滚到单账号存储并提供修复脚本 |
| 流式缓冲/重连状态机死锁 | 卡顿无法恢复 | 状态机单测、重试上限与退避、日志 | 禁用自动重取，回退手动 r 重试 |
| 范围蔓延（P2 重功能被提前拉入） | 里程碑延期 | P2 仅 backlog + spike；裁剪规则 Must/Nice | 新需求先进 backlog，更新本文件后再排期 |
| EchoMusic 参照持续演进 | 差距清单过期 | 每里程碑结束复核 EchoMusic CHANGELOG/源码；本文件记录基准版本 | 更新差距总表，不追溯扩大当前里程碑 |

## 14. 计划维护规则

1. 本文件与 docs/parity.md 同步维护：任务开始改为“进行中”，完成改为“已完成”，顺延/降级写明原因与去向。
2. 每次版本发布：更新 CHANGELOG.md、Cargo.toml 版本、README 测试数量与 parity 状态；在本文件“版本列车”旁记录实际发布内容。
3. 新增或变更范围：先改本文件的决策记录/差距表/任务字段，再改代码；接口 spike 结论写入 docs/research/kugou-capabilities-2026.md。
4. EchoMusic 参照升级时，只更新差距表与优先级，不自动纳入当前里程碑承诺。
5. “不做清单”中的项若被重新提出，先在 backlog 立项并单独做一轮决策，不直接插入 Must。

---

*本计划基于 2026-12-24 的 MoreMusic 0.2.0 与 EchoMusic 2.3.4-beta.3 源码盘点；所有功能边界与取舍来自三轮确认。*
