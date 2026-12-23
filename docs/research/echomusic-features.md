# EchoMusic 2.3.3-beta.4 功能清单（只读审计，用于 TUI 复刻）

> **过期提示（2026-12-24）**：本文是 2026-12 对 **EchoMusic 2.3.3-beta.4** 的只读调研快照；当前 EchoMusic 基准已更新为 **2.3.4-beta.3**，差距分级、里程碑排期与 MoreMusic 的实际实现状态请以 [feature-plan.md](../feature-plan.md) 与 [parity.md](../parity.md) 为准。本文保留作为历史证据，不再作为“已对齐/待实现”的当前状态依据。

审计对象：EchoMusic 2.3.3-beta.4（Electron，Windows 安装版）。方法：解包 ASAR 后静态扫描
渲染层 4.6MB、主进程 1.16MB、preload 40KB 的字符串与符号，读后端 237 个 API 模块与 CHANGELOG 全文，
读本地 SQLite 页内 schema。**未运行程序、未修改任何文件。**

## 0. 三条必须先看的硬结论

- **曲库后端是酷狗（Kugou），不是网易云。** UI 是网易云风格，接口全是酷狗：
  server\module\song_url.js 走 /v5/url + x-router: trackercdn.kugou.com；lyric.js 走 lyrics.kugou.com/download，fmt 默认 **krc**；
  effects_match.js 走 mobilecdngz.kugou.com/api/v5/earphone/match；util 导出 decodeLyrics（KRC 解码）/publicRasKey/signParamsKey。
  音质档含 **magic_piano/magic_acappella/magic_subwoofer/magic_ancient/magic_dj/magic_surnay**；
  isLite=process.env.platform==='lite' 切“概念版”（page_id 967177915/pid 411 ↔ 151369488/pid 2）。
  → TUI 复刻必须自带酷狗 API 适配层（或替换为其它源），网易云接口一个都不适用。
- **没有本地曲库。** 渲染层全量短语扫描：本地音乐=NONE、打开文件=NONE、扫描=仅 Login/PluginManagement。
  本地 SQLite（%APPDATA%\echo-music\echomusic.sqlite，7.15MB）只有 5 张表：songs / playback_queues / queue_items / play_history / app_kv。
  **无 folders、无 tags、无 album_art、无 dedupe 字段**；songs 是“在线歌曲元数据+payload_json 缓存”，不是本地文件索引。
  本地播放只发生在“播放单个文件 → 读内嵌元数据（player:get-embedded-metadata）”。
- **没有歌曲下载/离线库。** 下载歌曲=NONE、缓存目录=NONE、downloadSong=NONE；“离线”仅 1 处样式类。
  只有流式网络缓存（播放引擎 packet cache）+ 插件下载能力（plugins:resources:download）。所有播放都是在线拉流。

## 1. 库与本地音乐

**存在**
- 播放队列持久化：storage:playback:get-queue|replace-queue|append-items|remove-item|reorder-items|set-current-track|set-active-queue|update-queue-meta|clear-queue|get-snapshot。
- 表结构（逐字）：playback_queues(id, title, subtitle, cover_url, type, active, last_non_fm, current_track_id, filtered_invalid_count)、
  queue_items(queue_id, song_key, position, added_at)、play_history(song_key PK, history_key UNIQUE, last_played_at, play_count)、
  songs(song_key PK, source_id, hash, title, artist, album, cover_url, duration, payload_json, updated_at)、app_kv(key PK, value_json, updated_at)。
- 单文件播放 + 内嵌元数据/内嵌歌词读取：player:load 接本地路径，player:get-embedded-metadata 返回歌名/歌手/专辑/封面 + 内嵌歌词候选（2.3.2）。
- 队列类型 type/active/last_non_fm + filtered_invalid_count（过滤失效歌曲计数）——说明有“队列有效性过滤”。
- 云盘上传：cloud:pick-upload-files / read-upload-file-data / clear-upload-files + 后端 user_cloud_upload|_del|_match|_url。

**不存在（必须写进设计）**：文件夹扫描、监听目录、标签编辑、封面提取写回、去重、格式转码、CUE/整轨、本地库 SQLite 索引、下载管理。

**TUI 评级：B**（本地库本体是空缺，不是移植问题；终端读 taglib 可行，需自建。云端上传可平移为命令）
**账号依赖**：云盘上传需登录；songs/queue 缓存本地无账号也能存。

## 2. 播放引擎

**存在（原生 echo-audio-player.node，12.6MB）**，player:* 通道 60+：
- 传输：load、load-mkv-track、play、play-with-fade、pause、pause-with-fade、fade、cancel-fade、seek、seeked、restart、stop、switch-source。
- 预加载/无缝：prepare-next-source、begin-next-source-preparation、commit-prepared-next-source、clear-prepared-next-source、cancel-next-source-preparation。
- 过渡引擎枚举（main 内数组逐字）：`none`,`gapless`,`fade`,`automix-basic`,`automix-pro`；
  set-transition-settings {mode, fadeSecs, matchTempo}，get-transition-diagnostics。
- 变速：set-speed 0.1–5x（CHANGELOG 2.3.2：spectral 相位声码器）。
- 增益：set-volume、set-equalizer（10 段）、set-normalization-gain（音量均衡，参考响度；无响度信息则不动）。
- 输出：set-audio-output、get-audio-devices、独占模式、音频声道（单声道/立体声/安全自动）、采样率（自动=对齐设备）、输出采样格式（仅独占生效）、设备缓冲。
- 缓存：set-stall-timeout、packet-cache-stats；参数=网络缓存模式、普通预读时长、前向缓存上限、回退缓存上限、缓存恢复等待、网络缓存时长上限（默认 3600000 秒≈不限）。
- 恢复：播放卡死自动恢复（进度无推进秒数 + 最大次数）、播放恢复超时（0 禁用）、set-pause-on-device-disconnect。
- 事件：time-update、duration-change、file-loaded、stall、error、playback-end、playback-restart、core-state-change、ao-state-change、audio-graph-change、audio-device-list-changed。
- 播放模式 4 种（style-*.js）：sequential 顺序、list 列表循环、random 随机、single 单曲循环；FM 队列单独 type。
- 倍速弹层 SpeedPopover（重置为 1.0x）；定时关闭 SleepTimerPopover（分钟/小时 + 到时动作 停止|退出|关机 + 本首结束后）。

**TUI 评级：A（控制面）/ B（引擎本体）**
控制面（状态机、队列、seek、speed、模式、事件）在终端 1:1 可做；
gapless/crossfade/独占输出/DSP 需绑定原生后端（mpv/libmpv、GStreamer 或复用其 .node）。
**账号依赖**：拉流直链需 token（song_url 返回的 URL 有时效与鉴权）。

## 3. 音效 / 蝰蛇音效

**存在（EffectPopover 123 条文案 + SpatialAudio 49 + audioEffect 10 + EffectPlaza 41）**
- 均衡器：10 段 31/62/125/250/500/1k/2k/4k/8k/16k Hz，8 预设逐字：
  默认[0×10]、流行[3,3,2.3,.7,-1.4,-4,-4,-3.2,-1.2,3]、摇滚[5,5,4.3,3.4,.8,-1,-1,-.6,1.2,5]、
  古典[4,4,3.3,2.4,1.3,0,0,.4,1.4,4]、爵士[3,3,2.3,1.4,1.7,-1,-1,-.6,.4,3]、
  电子[6,6,5.3,1.8,-1.4,-4,-1.5,.8,2.8,6]、重金属[4,4.1,5.4,4.7,1.1,-2,-.7,.8,3.2,4]、民谣[2,2,1.3,.4,.7,2,2,1.6,.6,2]。
- 分类（EffectPopover id）：local 本地音效 / artist 歌手音效 / headphone 耳机音效 / market 音效市场；
  类型含 组合音效、参数音效、卷积音效（脉冲响应）；音效强度=原声↔当前音效混合比。
- 蝰蛇内置：蝰蛇超清.viper、蝰蛇全景声.viper、品质.蝰蛇母带.母带音质.viper（3 档音质与之绑定）。
- 在线调校（需账号）：effects_brand=earphone/get_brand、effects_brand_detail=earphone/get_model、effects_match=earphone/match → mobilecdngz.kugou.com；
  汽车 effects_car_brand=car_sound/get_brand；明星音效 effects_artist=/api/v3/sound/list。
- 音效广场：推荐/最热/最新、按品牌查找、搜作者标签；“手动应用于播放，不会按歌曲歌手自动切换”；下载后进“我的音效”。
- 本地落盘：%APPDATA%echo-musicaudio-effectscommunity-effect-<id>impulse-response.wav（卷积 IR）；
  audio:import-impulse-response / download-community-audio-effect / delete-audio-effect / reconcile-audio-effects / resolve-community-effect-duration。
- 第三方引擎：DSP provider，路径必须位于 userDatadsp-providers 且真实文件（“Provider 不在受信任的目录中”）；
  元数据 providerId(≤256、禁控制字符)/providerVersion/latencyFrames/preferredBlockFrames/maxChannels/manifestJson/state；VPF 文件；热插拔。
- 音频图：player:get-audio-graph|set-audio-graph-plan|set-audio-graph-parameter（节点图，供音效链/插件接管）。
- 频谱：audio-spectrum:* + configureSpectrum({bands, fps≤60, minFrequency, maxFrequency, smoothing, includeWaveform})。

**TUI 评级：A（EQ/预设/强度）/ B（IR 卷积）/ C（蝰蛇与音效广场）**
终端侧 EQ 用 libmpv equalizer 或 sox/ffmpeg biquad 即可；IR 卷积需 native（无 ffmpeg 滤镜可用时）。
蝰蛇 .viper 是私有二进制格式，无解；音效广场依赖酷狗账号与商业音效授权。
**账号依赖**：耳机/歌手/汽车/广场音效与蝰蛇超清/母带/全景声均需酷狗账号+权益。

## 4. 歌词

**存在**
- 解析：后端 decodeLyrics（KRC 逐字）与 base64 LRC 双路；krc 含逐字时间戳 + 行时间；fmt 默认 krc（lyric.js）。
- 数据源：lyric.js（hash 直取）、search_lyric.js（lyrics.kugou.com/v1/search，keyword/hash/duration/album_audio_id/lrctxt=1/man）；
  手动搜索弹窗（2.3.2：改歌名/歌手查找、记住所选版本）；匹配顺序 hash → 歌手+歌名 → 内嵌标签。
- 显示项（LyricSettingsSection 99 条，5 套作用域：通用/播放页/桌面/Mini/任务栏）：翻译、音译（含注音样式）、逐字高亮、
  已播/未播字色（可跟随封面取色）、字号/字重/行间距/对齐（左中右）/最大宽度、下一行预览（无翻译音译才显示）、
  歌词过滤正则（隐藏制作/版权行）、背景律动（模糊封面流动）、封面模糊、页面歌词换肤（2.3.2）。
- 时间轴：全局歌词偏移（正数提前/负数延后）+ 单曲微调步长（播放页与桌面歌词前进/后退按钮步长）。
- 文字转换：原文/转简体/转繁体/转异体繁体/转台湾正体/转香港繁体（6 档），opencc:convert-batch + echo-opencc.node。
- AMLL 模式：AmllSkinSettings 25 条（弹簧动画、模糊律动、缩放律动、隐藏已播、渐变宽度、高刷上限 60fps、动态专辑封面）；
  另有 歌词写真模式、AMLL 皮肤、页面歌词换肤。
- 多窗口歌词：desktop-lyric:*（20+ 通道，含 drag/resize/lock/ignore-mouse/snapshot/unlock-button-bounds）、
  mini-player:lyric-visibility、taskbar-player:*（Windows 任务栏歌词，2.3.2）。

**TUI 评级：A（解析/偏移/转换/滚动）/ C（AMLL、桌面歌词、任务栏歌词）**
行级+逐字级渲染在终端完全可做（底栏行 = 当前行，颜色区分已播）。AMLL 弹簧动画、透明置顶窗、穿透鼠标无终端等价物。
**账号依赖**：歌词来自酷狗接口（无 token 只能拿公开 LRC，KRC 逐字需鉴权）。

## 5. 在线内容（237 个后端模块）

- 搜索：search / search_complex（综合）/ search_default / search_hot / search_suggest / search_mixed / search_lyric。
- 推荐：recommend_songs、everyday_recommend|history|style_recommend|friend（每日推荐+历史回看+风格）、fm_recommend|fm_songs|fm_class|fm_image（私人 FM）、
  brush（刷歌，/genesisapi/v1/newepoch_song_rec/feed，personal_recommend_params 含 fakem/clientver 11850/vip_flags:3）。
- 榜单：rank_list/rank_info/rank_audio/rank_top/rank_vol、song_ranking(_filter)、top_song|album|playlist|ip|tag_card_youth。
- 歌单/乐库：sheet_explore|detail|song|tags|rank|collection、yueku(_banner/_fm)、theme_music/theme_playlist、scene_*、ip_zone/ip_playlist/ip_dateil。
- 专辑/歌手：album(_detail/_songs/_dycover/_shop)、artist_detail|albums|audios|videos|follow|honour|lists。
- MV/视频：mv_collect、video_url、video_detail、video_privilege、video_barrage(_send)、song_barrage(_send)、
  mv/:id 路由 + MvDetail（H.264 多清晰度、MV 音量默认 50%、MV 音频兜底播放、load-mkv-track 取音轨）。
- 评论：comment_music|playlist|album(_send)、comment_floor(_send 楼层回复)、comment_count、comment_music_hotword（热词）、comment_music_classify。
- 电台/长音频：pc_diantai、longaudio_*（album/audios/detail/list/daily_recommend/rank_recommend/search/tag_list/vip_recommend/week_recommend）、kmr_audio_mv/krm_audio。
  **注意：后端有 longaudio 全族接口，但渲染层无“长音频/播客”路由与页面（NONE）→ 已实现接口、未实现 UI。**
- 云盘：user_cloud(_upload/_del/_match/_url)；已购：purchased_songs/purchased_albums。
- 青春/概念版：youth_*（日/月/联合 VIP）、FreeListen（概念版免费听）。

**TUI 评级：A**（搜索/榜单/每日推荐/FM/歌单/专辑/歌手/评论一律纯 HTTP + 文本渲染，收益最高的一块）
MV 视频播放 B（需外部播放器或 ffmpeg 抽帧/终端无视频），弹幕 B。
**账号依赖**：推荐/每日/FM/刷歌/云盘/已购/评论发送/高音质全部需登录；搜索与榜单公开可读。

## 6. 用户与社交

- 登录：login_cellphone（手机号）、login_qr_create|check|key|authorize（酷狗扫码）、login_qq_qr_create|check、login_wx_create|check、login_openplat、login_token 复用；
  captcha_sent、get_verify_info/verify_user_info；多账号切换（2.3.2）、设备管理 login_device/login_device_kick、退出可选保留账号数据。
- 资料：user_detail|info|update|update_avatar|verify、user_grade_info（等级/经验进度/升级差额）、user_vip_detail、user_batch_union_vipinfo。
- 关系：user_follow|fans|friends|visitors、user_follow_chat|follow_message（文本私信）、blacklist(_list)、playhistory_upload/user_listen(_report)。
- 偏好：user_preference(_update)、listeningPreferences（听歌偏好）、乐龄。
- 个人中心统计（Profile 页）：单曲循环次数、最常听专辑黑胶插画、35 天听歌足迹热力日历、24 小时音乐时钟、偏爱歌手榜、私人重播册、分享图复制；历史上限 1000 条。
- 一起听：listen_together_room|chat|discovery|music|study + _listen_together_common；
  Kugou RMS 网关 /rmservice/v1/group/*，biz=MUSIC_ROOM_BIZ 或 SELF_STUDY_BIZ（自习室），room_privacy 1 公开/3 私密，capacity 默认 5，
  pass_through_data 含 room_bg_content{bg_img,room_bg_type:2} 与 lyric_switch；房间列表/聊天/队列同步。
- 听歌识曲：recognize:start|stop|cancel-audio-capture + list-input-devices（原生 echo-audio-capture，PCM，来源 system|mic），
  后端 audio_match / POST /fingerprint.service/v1/music_trackid_mulit（octet-stream、multi_result=1、include_unpublish=1、UA KuGou/11490 Android）。

**TUI 评级：A（登录令牌/资料/关注/私信文本/统计）/ B（一起听房间=长连接+队列同步）/ C（识曲若不做原生采集）**
识曲在终端可做但要抓取系统/麦克风 PCM（sounddevice/arecord）→ B。
**账号依赖**：几乎全部（除榜单/搜索）。token+userid 可直接复用登录态（实验性设置里“导入用户信息/复制鉴权头”就是 userid+token JSON）。

## 7. 下载与导入导出

- **无下载**（见 §0）：无下载质量选择、无下载队列、无离线库。（“音质档”只影响在线播放。）
- 外部歌单导入（ImportPlaylistDialog 114 条）：支持 **网易云 / QQ音乐 / 酷我 / 汽水 / 酷狗**（“酷狗云端暂不支持该歌单链接”）；
  链接导入 + **截图导入**（一次最多 9 张、单张 ≤10MB，OCR 识别后匹配歌曲，“未识别歌曲”列表）；
  后台任务（标题栏任务中心），可“停止查看（任务继续）/停止导入（保留已提交内容）”；目标=新建歌单/选择歌单，同名需确认。
- 备份与恢复（settings-backup:export|import|inspect）：创建备份=应用设置+已安装插件+插件数据（明确不含账号登录态/设备身份/本机路径）；
  从备份恢复→重启；备份版本标记 EchoMusic；远端备份由**插件存储提供方**（ctx.backups.registerProvider，需 list/load/save；
  未声明“备份与恢复能力”则拒绝），“备份存储提供方已停用，已切换到本地文件”。
- 其他导出：share:copy|open|read-clipboard（分享图/文本）、打开本地日志目录、清除应用数据（storage:reset-all）。

**TUI 评级：A（备份/恢复 JSON、歌单链接导入）/ B（截图 OCR 导入需外部 OCR）**

## 8. 设备与投放

- output:*：list-targets / connect / disconnect / refresh / set-enabled / set-browsing / set-track-meta / get-session / clear-records / event。
- DLNA/UPnP：echo-upnp.node + ssdp:discover/ssdp:all；
  服务串 urn:schemas-upnp-org:device:MediaRenderer:1|2、service:AVTransport:1、service:RenderingControl:1；
  扫描 maxDevices 64、defaultMaxAge 1800s、拒绝非本机回环 Location。
- AirPlay：echo-airplay.node + mDNS _airplay._tcp / _raop._tcp / _airplay-p2p._tcp（发现节流 5s/20s）；
  RAOP 支持 supportsRaop / supportsAirplay2，native setAirplayTap/setAirplayEpoch（音画同步基准）。
- 设备侧：audioDevice 设置（输出/输入/独占/断开暂停）；Windows SMTC、macOS Now Playing、Linux MPRIS（media-control:* + echo-media-controls.node）。

**TUI 评级：C（AirPlay 需原生）/ B（DLNA 可用 SSDP+AVTransport SOAP 在终端直做）**
**账号依赖**：无（纯局域网）。

## 9. 插件 / 扩展

- 市场与源：plugins:marketplace:list|install、sources:list|add|patch|remove（官方源可停用不可删）、本地安装(.zip/文件夹)。
- 生命周期：list/install-local/uninstall/set-enabled/set-safe-mode（安全模式）、runtime-reload、startup:mark|clear、
  active-session:set、failure:report|clear（错误类型/信息/调用栈/渲染进程无响应|异常退出/最近一次故障恢复）、更新全部。
- 兼容：version 校验（“插件与当前主程序版本不兼容”）、requires.platforms（windows/macos/linux，≤3 且不得重复）。
- 能力声明（逐字文案）：音频频谱 / 音源解析 / 原生网络 / 桌面歌词 / 歌词解析 / 歌词动效 / 歌词页界面 / 插件浮窗 / 文件下载 / 请求拦截 / 酷狗验证 / 备份与恢复。
- 上下文 API：歌词快照、播放器快照、桌面歌词快照、外观快照、音频频谱、任务面板操作；
  拒绝串逐字：“插件未声明音频频谱能力/音源解析能力/歌词解析能力/歌词动效能力/酷狗安全验证能力/备份与恢复能力/插件不能注册保留任务 ID”。
- 运行时能力（IPC 面极大）：plugins:net:request|cancel（Axios Node adapter）、tcp:connect|write|read|end|close、
  web-server:listen|close|status|request|respond|upgrade|ws-open|ws-message|ws-send|ws-close（**插件可注册本地 WebSocket 服务**，CHANGELOG 2.3.1）、
  sqlite:open|close|exec|run|get|all|list|delete|transaction、process:launch|terminate、dialog:select-files|select-directory、
  fs:list-files|list-image-files|read-text-file|read-file-bytes|read-audio-metadata|write-file|delete-file|get-file-url（授权目录 + 流式下载）、
  window:show|hide|close|move|resize|start|end-drag|resize|set-ignore-mouse-events|get-context、resources:call|download|grants|subscribe、
  icons:refresh|set-runtime-window-icon|restore-default-*、host:show-on-top、data:get|set|delete、backups:create|inspect|restore。
- 插件浮窗与分享：plugin-share / PluginShareResolve 路由（插件分享链接可打开后安装）。
- 插件全局快捷键：shortcuts:register-plugin-global|unregister-plugin-global。

**TUI 评级：B**（Node 插件宿主 + 权限 + sqlite + net + ws 都可平移到 CLI/TUI 进程；浮窗/GPU/WebGPU 为 C）
**账号依赖**：插件可调用“酷狗验证”能力做接口鉴权，说明部分插件依赖登录态。

## 10. 设置与外观

- 分区（Settings registry 逐字 id:label）：interface 界面与外观、window 窗口与系统、font 字体设置@200、playback 播放体验@300、
  spatialAudio 音效管理@350、lyric 歌词设置@500、shortcuts 快捷键@700、audioDevice 音频设备@800、cast 投放@850、
  plugins 插件@1、data 数据与安全@1100、network 网络设置@1125、experimental 实验性功能@1150、about 关于@1200；
  页内子分区：pageLyric/desktopLyric/miniLyric/taskbarLyric。带设置搜索（aria-label=设置分类）与“备份与恢复/创建备份”关键词。
- 主题中心（ThemeCenter 87 条）：纯色/动态/静态背景、自定义背景图（JPG/PNG/WebP ≤20MB、≤1 亿像素、可裁切取色）、
  遮罩与强度、背景氛围（范围/强度/四角）、渐变、强调色来源（跟随主题/封面取色/自选）、强调色板、文字色、皮肤透明度、
  窗口毛玻璃（失焦保持）、弹层毛玻璃、分区遮罩（右侧面板/内容区+播放器/菜单抽屉）、插件主题回退、Apple Music 皮肤、AMLL 皮肤。
- 窗口与系统：window:zoom-get|zoom-set(0.5–2.0)、fullscreen-changed、frame-state-changed、window-background:get|set|diagnostics、
  透明+毛玻璃、高 DPI 缩放因子 0.5–2.0、禁用 GPU 加速、页面缓存最大页面数、tray/thumbar。
- 快捷键 14 条（逐字 command=title）：togglePlayback 播放/暂停、previousTrack 上一首、nextTrack 下一首、seekBackward 快退、seekForward 快进、
  volumeUp/down 音量、toggleMute 静音、toggleFavorite 收藏、togglePlayMode 切模式、toggleMiniPlayer Mini、toggleSidebar 侧边栏、
  toggleMainLyric 播放页歌词、toggleDesktopLyric 桌面歌词；全局/局部两类，Esc 清除。
- 网络（49 条）：代理模式 跟随系统/直接连接/自动检测 WPAD/PAC(HTTP|HTTPS|file://)/手动 proxyRules（direct:// 回退、不代理地址、保护本机）；
  代理认证（SOCKS5 仅原生音频）；三套 UA（全局=窗口/插件/下载；酷狗 API UA；播放器 UA=原生拉流，仅 ASCII ≤1024）；
  超时（酷狗 API / 播放器直链打开）；GitHub 加速地址（失败回退原始 GitHub）。
- 实验性（80 条）：开发者模式 CDP 调试端口、日志级别 5 档、响应体日志（裁剪脱敏）、临时诊断日志/启动诊断、
  导入用户信息/复制鉴权头（userid+token）、重置设备身份（清 guid/mid/dfid）、清除持久化数据。
- 更新：update:get-state|download|cancel-download|install、app:get-changelog|relaunch；日志：logging:get|update-settings、diagnostics:get-app-memory。

**TUI 评级：A**（分区/快捷键/网络/日志/更新/备份全是配置项）/ C（主题中心、毛玻璃、透明、高 DPI、tray）

## 11. 证据索引（文件 → 结论）

| 证据文件 | 说明什么 |
|---|---|
| dist-electron\main\index.js（1,158,479 B） | 335 个 IPC 通道名、过渡引擎枚举 yR、DSP provider 校验、SSDP/AirPlay 参数 |
| dist-electron\preload\index.js（40,041 B） | window.echo 暴露 **130 个** 方法（load/playWithFade/prepareNextSource/setAudioOutput/listDspProviders/…） |
| dist\assets\router-*.js | 31 条路由（/main /settings /listen-together /recognize /cloud /purchased /mv/:id /plugin/:pluginId/:pageId …） |
| dist\assets\Settings-*.js | 13 个设置分区 + 14 条快捷键 command 表 + 蝰蛇 .viper 文件名 |
| dist\assets\EffectPopover-*.js | 10 段 EQ 频点与 8 预设 gains、我的音效 4 分类、音效强度 |
| dist\assets\LyricSettingsSection-*.js（99 条） | 5 套歌词作用域、6 档简繁转换、全局偏移+单曲步长、过滤正则 |
| dist\assets\ImportPlaylistDialog-*.js（114 条） | 5 平台链接导入、截图导入 9 张/10MB、后台任务与同名确认 |
| dist\assets\DataSettingsSection-*.js（60 条） | 备份内容边界（不含登录态/设备身份/路径）、插件存储提供方 |
| dist\assets\NetworkSettingsSection-*.js（49 条） | 5 种代理模式、三套 UA、双超时、GitHub 加速回退 |
| dist\assets\ExperimentalSettingsSection-*.js（80 条） | CDP 端口、5 档日志、导入 userid+token、重置 guid/mid/dfid |
| server\module\song_url.js / lyric.js / effects_match.js | 酷狗域名 + magic_* 音质 + KRC + 耳机音效匹配 |
| server\module\listen_together_room.js | RMS 网关 /rmservice/v1/group/*、room_privacy 1|3、capacity 5 |
| server\module\brush.js | /genesisapi/v1/newepoch_song_rec/feed + personal_recommend_params |
| %APPDATA%\echo-music\echomusic.sqlite | 5 张表：songs/playback_queues/queue_items/play_history/app_kv（无本地曲库表） |
| resources\CHANGELOG.md（25,137 B） | 2.3.1–2.3.3 全部特性：DSP 热插拔、插件 ws API、对齐节拍、任务栏歌词等 |
| resources\native\*.node（8 个） | 音频引擎/AirPlay/UPnP/SMTC/OpenCC/SQLite/AAC 采集/平台适配 |

## 12. 账号依赖速查

- **必须登录（酷狗账号）**：每日推荐、私人 FM、刷歌、云盘、已购、评论发送、私信、关注/粉丝、一起听、等级/乐龄、蝰蛇超清/母带/全景声、耳机/歌手/汽车音效与音效广场。
- **公开可读（无 token）**：搜索、搜索热词/建议、榜单、歌单/专辑/歌手详情、MV 列表、公开评论列表、LRC（非逐字）。
- **完全离线**：队列/历史/偏好/主题/快捷键/网络/日志/备份导出、单文件播放与内嵌元数据、EQ 与本地 IR 音效、DLNA 局域网投放。

## 13. 评级汇总

| 域 | 评级 | 理由一句话 |
|---|---|---|
| 1 库与本地音乐 | B | 本地库为空缺，需自建 taglib 索引；云端上传可平移 |
| 2 播放引擎 | A 控制面 / B 引擎 | 状态机与队列 1:1；gapless/独占/DSP 需原生后端 |
| 3 音效 | A EQ / B IR / C 蝰蛇 | 10 段 EQ+8 预设可直出；.viper 与广场锁死酷狗 |
| 4 歌词 | A 解析 / C 呈现 | KRC/LRC、偏移、简繁全可做；AMLL/桌面/任务栏不可 |
| 5 在线内容 | A | 237 接口纯 HTTP，搜索/推荐/榜单收益最大 |
| 6 用户与社交 | A 账号·资料 / B 一起听·识曲 | token 复用即可；房间需长连接，识曲需 PCM |
| 7 下载与导入导出 | A 备份/链接导入 / B 截图 OCR | 无下载功能可复刻；OCR 依赖外部 |
| 8 设备与投放 | B DLNA / C AirPlay | SSDP+AVTransport 终端可做；RAOP 需原生 |
| 9 插件 | B | Node 宿主+权限+sqlite+ws 可平移；浮窗/GPU 不可 |
| 10 设置与外观 | A 配置 / C 主题 | 配置项全是文本；毛玻璃与主题中心不可 |

## 14. TUI 必须复现的 10 个行为

1. **队列 + 播放状态机**：4 模式（sequential/list/random/single）、current_track、active queue、FM 队列独立、失效歌曲过滤计数；
   持久化到 sqlite（playback_queues/queue_items），重启恢复上次会话并可自动播放。
2. **无缝/淡入淡出过渡**：none/gapless/fade 三档 + fadeSecs + matchTempo + 淡入时长；预加载下一首（prepare→commit）。
3. **音质档 + 直链协商 + 失败回退**：标准/高品质/无损（+蝰蛇档），song_url 取直链，失败按“智能兼容模式”回退 MV 音轨并提示时间轴可能不同。
4. **KRC/LRC 歌词全链路**：hash→歌手+歌名→内嵌标签的匹配顺序、逐字时间戳、翻译/音译、全局偏移+单曲微调、简繁 6 档转换、正则过滤行。
5. **10 段均衡器 + 8 预设 + 音效强度混合比**，且 EQ 状态随音效切换（立体声需求触发“安全自动”升双声道）。
6. **搜索 + 每日推荐 + 私人 FM + 榜单 + 歌单/专辑/歌手页**：搜索建议/热词/分类（综合/单曲/歌单/歌手/专辑/MV/歌词）。
7. **登录态持久化**：手机号/扫码/QQ/微信 + token 复用（userid+token）+ 多账号 + 设备身份（guid/mid/dfid）+ 退出可选保留数据。
8. **历史与统计**：play_history（play_count/last_played_at，上限 1000 条）、听歌足迹/音乐时钟/偏爱歌手榜（终端可用 sparkline 代替热力图）。
9. **媒体键与系统集成**：SMTC/MPRIS 元数据+播放态+进度（media-control:update-metadata|state|timeline）+ 全局快捷键 14 条。
10. **设置备份导出/导入 + 外部歌单导入**：JSON 备份（设置+插件+插件数据，排除登录态）、链接导入→匹配→写入歌单（含同名确认）。

## 15. 复刻时的坑（实证）

- 所有音质/音效/推荐接口都要酷狗签名（signParamsKey / publicRasKey / rsaEncrypt2 / playlistAesEncrypt），TUI 必须实现签名层，否则只有公开搜索可用。
- song_url 的 isLite 分支决定 page_id/pid，概念版与正式版是两套凭据；MV 音轨走 load-mkv-track，不是普通音频拉流。
- 播放引擎参数分“重启生效”与“即时生效”两类（音频输出/缓冲类重启生效），TUI 配置界面要标注。
- 歌词“逐字高亮”依赖 KRC（contenttype!=0），纯 LRC 只能行级；无 token 时降级为行级。
- 插件权限是“声明式能力 + 运行时校验”双闸，TUI 若做插件必须同样在 IPC 边界校验，不能只在 UI 隐藏。
- 网络设置有三套 UA 与分模块超时，代理规则要支持 direct:// 回退，否则内网/加速站会断。
