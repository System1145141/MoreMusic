# Changelog

All notable changes to MoreMusic are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- 扫描结束后按 `F7` 或在首页打开「查看最近扫描报告」，查看新增、更新、移除数量和各类跳过、失败原因。
  `--scan` 也会列出分类统计和示例。首次添加目录时会说明当前设置的最短时长。
- 本地搜索结果支持 `z/Z` 评分、`a/A` 入队或插播。点击结果后可直接使用快捷键。

### Fixed

- 缓解 CPU 繁忙时的播放卡顿。短暂供音不足时保留当前设备和播放进度，临时增加预缓冲。
  设备断开或持续无法输出时仍会切换到默认设备。
- 修复暂停后切歌、跳转时可能丢失开头音频，以及曲尾暂停后继续播放可能从头重播的问题。
- 收藏和评分使用当前窗口选中的曲目。普通曲库页按 `d` 不再影响首个歌单。
  移出曲目时会显示目标歌单名，离开歌单详情后 `J/K` 不再调整后台歌单的顺序。
- 重扫后曲目编号被复用时，旧搜索结果、队列和歌单确认框会提示重新选择，避免误改新曲目的收藏、评分或歌单归属。
- 目录暂时无法访问、CUE 解析失败或替换的镜像无法读取时，扫描保留受影响的曲目及其收藏、歌单关联和播放历史。
  扫描异常结束后进度会清除，可查看错误并重试。
- 修复云盘列表请求被酷狗返回 `20010` 参数错误的问题：按上游 `user_cloud.js`/`rsaEncrypt2`
  协议对齐——概念版（lite）平台改用 `publicLiteRasKey` 做 PKCS#1 v1.5 RSA 加密，`p` 明文中的
  `uid` 改为字符串，云盘 POST 补齐 `dfid`/`mid`/`clienttime`/`kg-*` 请求头与表单 Content-Type；
  同时让云盘列表解析支持 `list_count` 与 `audio_info`/`album_info` 嵌套字段，避免修复后
  列表数量/元数据缺失。
- 修复均衡器「频段」页的预设行无法点击：为内置预设与自定义预设 chip 补齐鼠标命中区
  （`Target::EqPreset` / `Target::EqCustomPreset`），点击即应用对应预设（内置预设推送
  `ApplyEq`，自定义预设走既有 `ApplyCustomPreset` 链路），并补充命中区仅在频段页生效的回归测试。
- 修复均衡器预设行在窄终端下不随选中预设滚动的问题：内置预设行与自定义预设行改为围绕当前
  光标项的自适应窗口（渲染与鼠标命中区共用同一布局），按 `p`/`P` 或 `,`/`.` 移动时整行滚动
  保持选中 chip 可见；载入配置或收到 `Eq` 事件时同步预设光标到已应用的内置预设。
- 修复 Windows CI 的 Clippy 失败：`mm-audio` 中仅适用于 Linux ALSA 的硬件设备名测试补加
  `#[cfg(target_os = "linux")]`（避免调用仅 Linux 导出的 `mm_platform::extract_hw_token`），
  `mm-app` 中仅在 Unix 分支使用的 `tz::unix_now_secs` 补加 `#[cfg(unix)]`，恢复 Windows
  `--all-targets -D warnings` 门禁以及后续 Windows 测试和平台集成测试步骤的运行。
- 修复 `mm-app` 两个外部 DSP 重载测试在 Windows 上因 DLL 被系统锁定、`remove_file` 报
  `PermissionDenied` 而失败的问题：改为将 `external_path` 指向不存在的文件路径来模拟
  库文件不可用，保留原有重载失败与音频线程兜底断言。

## [0.7.0] - 2026-12-27

### Added

- **云盘列表与只读播放（S7-01）** — `MusicProvider::cloud_songs` 与 `KugouProvider` 实现：
  `POST https://mcloudservice.kugou.com/v1/get_list`（`signParamsKey` + RSA `p` +
  `playlistAesEncrypt` 二进制请求体，`playlistAesDecrypt` 解密响应）。播放走
  `cloud:<file_id>:<audio_id>:<album_audio_id>:<hash>:<name>` TrackId，经
  `/bsstrackercdngz/v2/query_musicclound_url`（`signCloudKey` 与 `kv_id=file_id`）
  解析并复用现有流缓存。探索发现新增「云盘」栏目：分页（`n`/`p`）、Enter 整列表上下文播放、
  `e` 入队、`h` 红心、评论/MV、`r` 刷新。未登录明确提示登录；不做上传/删除。真账号
  云盘列表成功响应需发布前用真实账号复验（上游游客态 URL 端点实测返回业务码 82003
  而非签名错误，签名链路已被接受）。
- **已购单曲与已购专辑（S7-02）** — `purchased_songs`（`/openapi/copyright/v1/audio/get_goods`）
  与 `purchased_albums`（`/openapi/v1/copyright/get_album_goods`）只读列表；探索发现
  「已购」栏目支持 `w` 切换单曲/专辑、`n`/`p` 翻页、Enter 播放曲目或打开专辑详情。
  未登录返回 `ProviderError::Auth` 并在界面明确提示；登录态真实返回需真账号复验。
- **概念版免费听（S7-03）** — `/concepts/v1/ai/recommend_song`（概念版固定 `appid=3116`、
  `clientver=11621`、6 个公共参数 + 概念版盐 `k=v` 签名，body 数值型 `source=2`/`apiver=2`）。
  探索发现「免费听」栏目支持分页加载与远程上下文队列播放。**游客态实网 spike 通过**
  （返回 `errcode:0` 列表），录制 fixture `fixtures/kugou/free-listen.json`；取流走既有
  `/v5/url` 与交付音质/试听提示链路。
- **刷歌（首页沉浸推荐流，S7-04）** — `/homediscoverrec/v1/client/home_discover_rec`
  （`appid=1005`、`clientver=20809` 绕过低版本空列表静默限制、`only_song`、
  `today_play_num` 递增）。探索发现「刷歌」栏目提供独立推荐会话：复用 `FmState`
  保存并恢复普通队列、不污染普通队列，支持 `Enter`/`r` 开始、`n` 下一首、`h` 红心、
  `Esc` 退出恢复；`x` 跳过当前推荐且如实提示不上报不喜欢（上游该接口无已验证公开不喜欢端点）。
  **游客态实网 spike 通过**并实测返回曲目可经现有取流链路解析出可播放 URL；fixture
  `fixtures/kugou/brush-discover.json`。新增 2 个 `#[ignore]` live 测试。
- **本地歌单导出 `.m3u8` / `.m3u` / `.pls`（PART-10）** — `playlist_export` 模块
  （`#EXTINF` / PLS `FileN`/`TitleN`/`LengthN`，支持相对或绝对路径、远程曲目计数跳过）；
  自建歌单页按 `O` 打开导出对话框（留空写入 `<config>/playlists-export/<歌单>.m3u8`），
  新增 CLI `--export-playlist NAME_OR_ID FILE`；含导入 round-trip 测试并接入 `scripts/smoke.sh`。

### Changed / Fixed（遗留小尾巴收口）

- **CUE `PREGAP`/`INDEX 00` 精确边界（PART-03，SQLite schema v7 → v8）** —
  `tracks` 新增 `segment_pregap_ms`（迁移自动补默认值 0，重扫补全）。同一 FILE 内
  上一轨 `segment_end_ms` 取下一轨 pregap 起点（`INDEX 01 - effective_pregap`，
  `effective_pregap = max(PREGAP, INDEX01 - INDEX00)`），前导间隙归入下一虚拟轨并在
  `mm-audio::Decoder` 中以等长静音帧输出（虚拟轨时间轴 `[0, pregap)` 为静音，可被变速/
  淡变处理，`seek` 相对虚拟轨起点且支持 seek 进静音区）。首轨文件头（HTOA）不塞进首轨，
  语义已在 `cue.rs` 模块文档记录。
- **AIFF 在线渐进播放启用（PART-07 spike 通过）** — 实测 Symphonia 在仅 12 KB AIFF 头部
  字节下即可 probe 并解码，补传剩余字节后完整收齐（`aiff_streams_incrementally_from_growing_file_before_complete`）；
  `streamable_format` 加入 `aiff`。
- **m4a/mp4/aac 渐进播放 spike 结论收口** — 实测确认 Symphonia 非 seek 的 `isomp4` 在
  `moov` 位于尾部（`mdat` 先出现）时于打开阶段报 `missing moov atom` 而拒绝部分字节文件
  （`mp4_without_moov_before_mdat_cannot_stream_while_growing`）；保持整文件下载并文档化。
- **移除 `Config::session` 遗留占位字段** — 会话始终读写 `session.json`；旧 `config.toml`
  的 `[session]` 段由 serde 默认忽略，备份设置不再携带 `session` 键。
- **`scripts/smoke.sh` 兼容仅有 `python3` 的环境**（可用 `PYTHON` 覆盖），smoke 新增
  `--export-playlist` → `--import-playlist` 端到端 round-trip；清理 Cargo manifest 警告
  （未继承的 workspace `authors`/`repository` 字段与 `mm-audio` 误放的常规依赖 `tempfile`）。
- **探索发现在线 Tab 栏自适应窗口** — 11 个子栏目在窄终端（如 80×24 带侧栏）只渲染包含
  当前激活项的一段连续标签，保证当前 tab 与鼠标命中始终准确可见；已购页含「单曲/专辑」子标签。

## [0.6.0] - 2026-12-26

### Added

- **QQ / WeChat login & token-import fallback（M6-01）** — account screen adds 「QQ登录」
  and 「微信登录」 tabs. QQ runs the mobile OAuth `ptqrshow`/`ptqrlogin` flow with an
  isolated cookie jar, `hash33` `ptqrtoken`, PNG QR module-matrix decoding with a
  4-module quiet zone and manual redirect-hop capture of `openid`/`access_token`;
  WeChat runs `sdk/qrconnect` SHA-1 ticket signing (pure-Rust SHA-1 tested against
  standard vectors) and long-poll status mapping (408 wait / 404 scanned / 402 expired /
  403 cancelled / 405 confirmed, long-poll timeouts continue polling). Both exchange
  `access_token`/`openid` at `/v6/login_by_openplat` (`partnerid` 1 / 36) and decrypt
  `secu_params` through the existing `finish_login` helper; explicit `Cancelled`
  state and `c` cancel key. When signing/risk control blocks openplat, the experimental
  **token / Cookie / JSON 文件路径导入** (`i`/`I` on account tabs) accepts JSON or
  `token=...; userid=...` text, verifies online via `profile` (then `refresh` fallback),
  and only persists on success. Live phone QR/openplat responses are **not** claimed
  verified without real accounts (recorded in `docs/login.md` and research notes).
- **Multi-account storage & isolation（M6-02）** — new versioned `accounts.json`
  (`AccountStore`) seals each `AuthMaterial` independently with DPAPI (per-entry
  `dpapi-current-user`/`plain` fallback, Unix `0600`, atomic writes). First load migrates
  v1 `account.json` preserving `account.json.v1.bak` and leaving `account.json` for
  v0.5 rollback; v2 saves never touch legacy files. 「账号列表」 tab manages saved
  accounts (switch `Enter`, remove `d` with confirm, import `i`), and logout offers
  **退出并保留账号** (`l` / `LogoutKeep`, `deactivate`) vs **删除凭据退出** (`L`/`D` /
  `LoginAction::Logout`, also clearing legacy credential files). Removing credentials
  never leaves the deleted token in `accounts.json.bak`. Switching/logging in/out:
  bumps a login `session_epoch` tag on every `LoginEvent`, **replaces** the provider and
  fetch mpsc channels so old background senders are dropped, rebuilds `Arc<KugouProvider>`
  and `StreamCache` (fresh URL cache, fresh FM `cur_mark` and refresh lock), cancels QR
  polls, clears cloud playlists / liked playlist / online details & results / recommendations
  / FM session / remote stream-recovery & resume context, and reloads the new account's
  profile, playlists and likes. Persisted multi-bucket resume stays isolated by existing
  `uid:<userid>` `account_scope`; local library, custom playlists, local `f` favourites,
  ratings and local history remain shared. Token refresh install guards against
  overwriting a different account installed during an in-flight exchange.
- **Listening statistics & rankings（M6-03）** — SQLite schema **v6 → v7** migration adds
  account-shared `listening_daily` and `listening_hours` rollup tables (no foreign keys
  to `tracks`/`history`, so pruning missing tracks or the 1 000-row history never loses
  totals). `ListeningTracker` accumulates only real audible wall-clock intervals
  (consecutive playing & non-stalled samples, seek/suspend jumps and frozen positions
  excluded, hour/midnight boundaries split cleanly) and counts an effective play once
  per session when audible time reaches **30 s**; deltas persist on pause/stall/track
  switch and every 15 s while playing, plus on shutdown. `Screen::History` gains a
  `Tab`-switched 「听歌统计」 view: total time/play count, 7-day/all-time top tracks,
  artists and albums (`b` switches board, `←`/`→` switches range), 35-day activity
  heatmap and 24-hour music clock, plus text (`.txt`) and JSON (`.json`) export to
  `<config>/stats-export/` (`x` / `X`).
- **External playlist import first wave（M6-04）** — `Shift+I` on library/playlist
  screens opens the external import modal. Supports public share URLs (short links /
  meta-refresh redirect resolution where applicable) for **网易云** (`playlist/detail`
  JSON), **QQ 音乐** (`getcdinfo_byids` `songlist`), **酷狗** (extracted id via signed
  `provider.playlist`), **酷我** (`kw_token` cookie + `csrf` `playListInfo`) and **汽水**
  (`RENDER_DATA` URL-encoded JSON extraction), plus **纯文本** (`歌名 - 歌手` lines with
  numbering/tab/dash variants) and **文件路径** text import. Kugou matching scores
  normalized title/base-title/artist/duration and applies a conservative acceptance
  threshold so wrong covers/versions become 未匹配 rather than bad matches; worker runs
  with polite 120 ms pacing, one retry per failed search, abort after 5 consecutive
  search failures, cooperative `cancel` flag checked between requests, and sequence/task-id
  isolation on account switch or close. Preview shows matched/unmatched counts, `f`
  filters unmatched only, and supports new playlist (auto-fill from source name) or
  existing playlist target with explicit conflict policy **追加到同名歌单** vs
  **自动重命名新建**. Commit runs one SQLite transaction upserting matched `RemoteTrack`
  rows as `source='remote'` rows (synthetic `kugou:<id>` path, never pruned as local
  missing files) and linking them; remote rows in a playlist play through the online
  queue and can be removed from the playlist with `d`. **Degraded by documented spike
  boundary**: Spotify / Apple Music URLs return an explicit `不支持/需要凭据` message;
  anti-bot / App-only Qishui landing pages return an explicit degraded message pointing
  to plain-text import. Offline fixtures and parsers are tested; external public web
  pages are not claimed verified live in this environment.
- **Windows SMTC & Linux MPRIS media controls（M6-05 / M6-06）** — safe cross-platform
  facade in `mm-platform` (`MediaSession` types, `SmtcSession`, `MprisSession` stubs on
  other OSes) publishing title/artist/album/cover/duration/position/status/volume and
  routing buttons to App commands through `App::on_player_command` (so online queues,
  FM and buffering seek guards stay authoritative). Windows SMTC runs WinRT objects on a
  dedicated MTA thread and shuts down cleanly (console `GetForCurrentView` fallback and
  real hardware still require Windows hand-test). Linux MPRIS uses `zbus 5.19` blocking
  session bus on a background thread with non-blocking interface handlers, full Player
  properties/methods and `Seeked`/property updates; missing D-Bus session returns
  `Ok(None)` with graceful degradation (verified against a real local D-Bus session in
  tests). Settings `Audio` rows `integration.smtc` / `integration.mpris` enable/disable live.
- **DLNA / UPnP casting（M6-07）** — new `mm-app::cast` module: bounded SSDP M-SEARCH
  discovery of MediaRenderers, namespace-tolerant device XML parser resolving `URLBase`
  and relative AVTransport / RenderingControl control URLs, SOAP envelope/action/fault
  handling with XML escaping and DIDL-Lite metadata, and a pure-Rust `std` LAN HTTP media
  relay with 128-bit random capability path tokens, single `Range` (`206`/`Content-Range`/
  `416`) and `HEAD` support, strict token allowlist (only current + previous published
  tokens retained, ≤2), header size cap and clean socket wakeup on `Drop`. `F6` opens the
  cast picker modal (also from Settings action rows); cast transport, volume, seek and
  track-change follow (waiting for online tracks to finish caching, with explicit toast
  for unfinished `.part` or CUE virtual tracks rather than transcoding) run via SOAP on
  background threads; local audio is muted while casting and previous mute state restored
  on disconnect, picker close, or app shutdown. `cast.*` settings rows cover local mute,
  remember device, default volume and discovery timeout; cast volume plays through
  RenderingControl.
- **Update check & `--check-update`（M6-08）** — queries GitHub Releases `latest` with a
  proper `User-Agent`/`Accept`, honours `provider.proxy` and `provider.timeout_secs`,
  parses tags with `semver` (prerelease-aware; older tags never downgrade-prompt),
  rejects drafts/prereleases/non-http URLs and never implements binary self-replacement.
  `--check-update` prints Chinese status and exits **0 = already latest**, **10 = update
  available**, **1 = check failed** (CLI syntax errors remain exit 2). Settings `关于`
  adds `检查更新` action row (result dialog with changelog; release URL copied via OSC52 +
  fallback file, never auto-opens browser unasked) and `启动时自动检查更新` toggle
  (default off; startup failures are silent in logs and never block startup).
- **Linux ALSA `hw` exclusive output（M6-09）** — `mm-platform::alsa` opens `hw:` PCM
  devices directly on a dedicated render thread (safe `alsa` 0.11 wrapper, no unsafe
  needed outside `mm-platform` facade), negotiates stereo S32LE / packed S24_3LE / S16LE
  and candidate rates/buffers, starts stopped with `resume`/`pause`, recovers EPIPE via
  `prepare`, and classifies EBUSY as `Busy` with a clear PulseAudio/PipeWire occupancy
  message. `mm-audio::device` now attempts exclusive on Linux when `audio.exclusive` is
  on and falls back to shared CPAL with `fallback_warning` on failure; `hw` devices are
  listed distinctly and status bar shows `独占`/`共享`. `PLATFORM_SHARED_NOTICE` and
  settings hints updated.

### Changed

- **CI & release toolchain pinned to Rust 1.101.0**: `.github/workflows/ci.yml` (test
  matrix + smoke job) and `release.yml` pass `toolchain: 1.101.0` to
  `dtolnay/rust-toolchain@stable` so a newly released stable Clippy cannot break
  unchanged master CI or tags unexpectedly. Updated `docs/login.md` (v2 multi-account
  layout, corrected backup/clear semantics, QQ/WX/token-import flows) and `docs/settings.md`,
  `docs/research/kugou-capabilities-2026.md` (v0.6 spike/degradation records), `README.md`,
  `docs/parity.md` and `docs/feature-plan.md`.
- `mm-library` schema version is now **7** (`listening_daily` / `listening_hours`);
  `mm-app` calls `mm-platform` directly (`mm-platform` workspace dep added); new `mm-app`
  dependencies `semver` and `url` (no new HTTP server or native heavy dependency).
- Headless `--login-qr` saves into `accounts.json` (active account) and `--logout`
  removes the current saved account's credentials and legacy `account.json`; other
  headless account commands read `AccountStore`'s active account.

### Fixed

- **流式播放重试失败：流式重取缺少曲目标识（user-reported streaming retry bug）** — after
  a progressive download finished (`on_fetch_done` promotion) or failed, both
  `stream_key` and `pending_remote` were cleared while `remote_now` remained `Some`.
  Stall/progress recovery still treated `remote_now.is_some()` as an active stream, then
  `start_stream_refetch` derived its key solely from `pending_remote`/`stream_key`,
  failed preflight with `流式重取缺少曲目标识` and burned all 3 retry attempts into
  `EnterError` (`流式播放重试失败：…`). Fixed by:
  (1) gating both `on_stream_stalled` and `tick_stream_recovery` progress synthesis on an
  actual growing stream (`active_growing_stream`: `stream_key` present and progress
  slot not done/failed, playback `Playing`, plus the 1.5 s near-end guard in both paths);
  (2) deriving refetch key and track from `current_remote_id`/`remote_now`/`now_track`
  via pure helpers (`refetch_key_for_remote`, `refetch_track_for_remote`) that ignore
  stale keys belonging to other tracks and never require pending/stream keys;
  (3) when the track is already a complete local cache file, resuming directly from that
  file (`load_with_seek` + `play`) on refetch and manual retry instead of re-downloading
  a redundant fresh `.part` file or failing when offline;
  (4) clearing `current_remote_id`, stream keys and recovery state on non-remote
  `PlayerEvent::Track` transitions and `leave_remote_playback`, resetting recovery on
  `on_fetch_failed`, and accepting `recovery_target_matches` for the cleared-key state
  only when `pending_remote` and `stream_key` are both `None` and `current_remote_id`
  still matches. Regression unit tests cover key derivation, stale-key filtering,
  fallback track lookup, `.part` vs complete file detection and post-clear target matching.
- **Rust 1.101 Clippy `manual_range_patterns` on master**: `mm-ui/src/keymap.rs` Search
  `screen_owns` pattern `'j' | 'k' | 'i'` is now `'i'..='k'` (fixes the exact lint that
  failed both ubuntu and windows Clippy steps on v0.5.1 tag `v0.5.1` / master CI).


## [0.5.1] - 2026-12-26

### Fixed

- **v0.5.0 remediation P0（FIX-01…FIX-15）** — stream recovery answers carry a
  monotonic `request_id` + captured target and stale answers never clear a newer
  in-flight flag (FIX-01); streaming seek is incremental/non-blocking with exact
  landing and retryable `WouldBlock` classification (FIX-02); recovery timeout is
  checked even while paused/stopped and manual retry exits the error state (FIX-03);
  crossfade prefetch is non-blocking and distinguishes waiting vs EOF, mixing partial
  buffers without consuming the outgoing track (FIX-04); deferred seeks are keyed by
  `(key, attempt)` and passed as initial seek / consumed on whole-file Done (FIX-05);
  lyric line jump stacks global + per-track offset (FIX-06); LRC export round-trips
  offset/translation/romanization (FIX-07); external DSP rejects `flags` without
  `FLAG_REPLACES_MAIN_CHAIN`, unloads old hosts, disables on process failure with
  `ExternalDspFailed`, reloads the host library and resamples the cached spatial IR on
  sample-rate changes while the feeder stays disk-free (FIX-08/09/13); lyric requests
  carry a generation and the search modal stays bound to its track (FIX-10); OSC52 copy
  always writes an atomic fallback file when the terminal rejects the sequence (FIX-11);
  MV external open validates http/https URLs, tokenizes templates without a shell,
  monitors the child for a grace window, falls back to copying and uses
  `rundll32.exe url.dll,FileProtocolHandler` on Windows (FIX-12); spatial preset
  rename/delete/apply are atomic with real I/O errors surfaced (FIX-13); resume hints
  flag a missing saved track and restart at index 0 with mutually exclusive page
  context matching (FIX-14); docs aligned with the fixed behaviour (FIX-15).
- **Online write-ack validation & newest-comments HTTPS (PART-06)** — `add_song`,
  `delete_songs` and FM feedback acknowledgements now map business failures
  (`status`/`error_code`/`error`, including `status:1` with non-empty `error` or missing
  success markers) to errors so optimistic hearts roll back; failure fixtures, a mock
  HTTP integration test and an env-gated live account test
  (`MOREMUSIC_KUGOU_TOKEN`/`MOREMUSIC_KUGOU_USERID`, early-return when unset) added.
  Newest comments try HTTPS first and fall back to plaintext HTTP with an explicit
  `未加密` modal label; errors stay visible instead of becoming an empty list.

### Added

- **stopAfterQueue engine-level stop（PART-01）** — `Queue::stop_after_queue` /
  `SetStopAfterQueue` stop at the end of the current pass in every repeat mode
  (Repeat-One stops after the current track, shuffle at the pass end, linear at the
  last entry) without rewriting the repeat setting; manual next/prev still wraps.
- **Keys settings full bindings & conflict validation（PART-02）** — the Keys section
  lists every `DEFAULT_BINDINGS` action with its effective value and default hint;
  editing writes the override, empty restores the default, section reset clears
  overrides, invalid chords/conflicts are rejected with a toast naming the conflict.
- **CUE legacy encoding fallback（PART-04）** — non-UTF-8 cue files are decoded with
  GB18030/Shift-JIS (plausibility-scored, error-free) before falling back to lossy
  UTF-8; `CueSheet::legacy_encoding` / `decoding_warning` surface scan warnings
  (`ScanReport::warnings`, scan toast/CLI output); GBK/Shift-JIS fixtures and tests.
- **Merged search semantics（PART-05）** — 综合 results round-robin interleave the five
  category endpoints at up to 4 hits per category and dedupe by `(kind, id)` before
  capping; `CategorySearchPage.category_totals` records per-category totals, `total`
  is their sum, `has_more` matches real paging, and the header shows the breakdown.
- **Legacy unsupported-format rows（PART-07）** — old APE/DSF/WV/Opus rows carry a `⚠`
  marker and detail reason, `x` filters to them, `X` opens a confirm dialog to remove
  them from the library index only (`Library::remove_unsupported_from_index`, files
  untouched), and a one-time startup toast points them out.
- **Read-only settings rows（PART-11）** — `audio.volume` and `provider.platform` are
  shown as read-only info rows; dead `Screen::Scan` variant/screen/widget removed.
- **Headless smoke & Windows CI gates（PART-09）** — `scripts/smoke.sh`/`smoke.ps1`
  generate WAV fixtures without ffmpeg and skip reference capture unless
  `MOREMUSIC_SMOKE_AUDIO=1`; CI adds a headless smoke job and explicit Windows
  integration steps for tag-edit rollback, DSP DLL loading and platform logic.
- **Backup scope & docs（PART-12/FIX-15）** — documented v2 backup boundaries and
  restore reminders; `docs/formats.md`, `docs/settings.md`, `docs/parity.md`,
  `docs/feature-plan.md`, `docs/dsp-provider-abi.md` and README updated.

### Changed

- `docs/settings.md` `audio.crossfadeMs` now states the 12 000 ms **upper bound**
  (`.min(12_000)`, not a minimum); OpenCC is documented as 原文 + 5 conversion
  profiles (6 total) across docs.
- Deferred with documented limits: CUE `PREGAP`/`INDEX 00` exact boundaries (schema
  change, v0.6 PART-03), AIFF progressive playback (spike), m4a/mp4/aac progressive
  (backlog), playlist export (optional v0.6 PART-10), `/v6/search/complex` login
  retry (spike).

## [0.5.0] - 2026-12-25

### Added

- **KRC 音译与增强 LRC（M5-01）** — KRC `[language:...]` blocks dispatch by `type`
  (1 translation, 0 romanization) into a new `LyricLine.romanization` sub-line; legacy
  shapes and missing language blocks fall back cleanly. Enhanced LRC word timings and
  translation sub-lines are covered by fixtures/tests. New `lyrics.showRomanization`
  setting plus romanization rows on the lyrics page, merged now-playing page and legacy
  player karaoke block; script conversion converts text/words/translation/romanization
  and clears word timings when a phrase changes character count so highlighting stays
  aligned. Restoring 原始 (or switching script) still restores the untouched source.
- **OpenCC 6-variant conversion（M5-02）** — `mm-lyrics::script` now uses
  `opencc-fmmseg 0.12` with a serial lazily-initialised converter (bundled dictionary,
  old char tables kept as load-failure fallback) and overrides `TWVariantsRev` /
  `TWVariantsRevPhrases` with upstream OpenCC Apache-2.0 dictionaries (bundled under
  `crates/mm-lyrics/data/` with license) to implement 异体繁体 (`s2t`→`tw2t`), 台湾正体
  (`s2tw`) and 香港正体 (`s2hk`) along with 原文/简体/繁体. `ScriptVariant` has six
  variants everywhere (config, settings dropdown, parser, lyric view, copy/export);
  views are always derived from the original document. Binary size impact (~598 KB
  compressed dictionary, several MB RAM after loading) is documented in `script.rs` and
  `data/README.md`. Tests cover the six-profile word matrix, variants/regional words,
  char-count preservation, restore-to-original and a 100-line performance bound.
- **Manual lyric search & multi-version memory（M5-03）** — `MusicProvider` gains
  `search_lyrics` / `lyric_by_candidate` (default Unsupported); Kugou implements candidate
  search and candidate download (requested format first, LRC fallback when KRC is not
  published). A centered lyrics-search modal (`s` on lyrics/now-playing): editable
  title/artist, Tab between fields/candidates, ↑/↓ selection with live preview, Enter to
  search or apply, Ctrl+R to restore automatic matching, Esc to close, candidate
  duration delta/format/source columns and loading/empty/error states. Chosen candidates
  persist in the library kv store keyed by `lyric_identity_key` (online provider+hash,
  local path+size+mtime, CUE segment); stale search/preview answers are dropped by
  sequence number; saved choices are used by the auto-fetch pipeline until cleared.
- **Per-track lyric offset & filter regex（M5-04）** — per-track offsets (ms, ±60 s,
  persisted in kv `lyrics:offset:`), adjusted on the lyrics page with `,`/`.` (±100 ms) and
  reset with `0`; footer shows `单曲±Nms`; global offset and per-track offset stack for
  line lookup/highlighting. `mm-lyrics::filter` compiles an optional regex (`regex` crate,
  length ≤256, program/dFA size limits, linear-time) used to hide matching lyric lines;
  the `lyrics.filterRegex` Settings row validates on save and rejects invalid patterns
  with a toast while keeping the old pattern.
- **Lyric copy/export & colour themes（M5-05）** — `y` copies the current line and `Y`
  copies the whole visible lyrics (translation/romanization follow display toggles) via
  OSC52 (`osc52_sequence` pure helper tested), falling back to writing
  `<root>/clipboard-fallback.txt` with the path in a toast when the terminal rejects the
  sequence. `e` exports `lyrics-export/<title>.lrc` (standard LRC; translation/romanization
  as same-stamp lines, round-trips through `parse_lrc`) and `<title>.txt`
  (`format_plain_text_with`). `lyrics.theme` offers 跟随主题/高对比/暖色/单色 lyric palettes
  rendered identically across lyrics and now-playing panes at 80×24.
- **Natural transition & parameterised fades（M5-06）** — new `AudioSettings` fields
  `naturalTransition` (default off), `naturalTransitionMs` (default 2000, cap 12 s),
  `startFadeMs` (default 12, 0–2000), `pauseFadeMs` (default 12, 0–500) and
  `autoNextOnStreamError` (default off). `transition_overlap_ms` defines priority (explicit
  crossfadeMs first, else naturalTransitionMs; off = crossfadeMs only; repeat-one and
  stop-after-current still win); `mix_natural_frame` uses smoothed energy envelopes to
  bias the equal-power curve toward fading the louder side sooner (anchored endpoints,
  collapses to equal-power for equal energy) with a per-frame peak guard against clipping.
  Callback fades use configured frame counts (0 = immediate) for pause/resume/stop vs
  start-of-track; settings apply live via `SetAudioSettings` without reopening the device,
  and changing transition fields drops stale preloads. Tests cover frame counts, callback
  fades, overlap priorities, natural frame mixing, a dual-tone offline integration
  (440→660 Hz order, overlap length, peak ≤1, track switch) and existing gapless/crossfade/
  stop-after-current regressions.
- **Stream buffering recovery & stall refetch（M5-07）** — `GrowableFile` stalls default to
  10 s (configurable, short in tests) and report `TimedOut` without advancing the read
  position; `decode` keeps that as `MError::Io` instead of a fatal decode error; the player
  keeps the source/position, emits `PlayerEvent::StreamStalled` once and resumes exactly
  when bytes arrive (no skipped frames); `GrowableFile::seek` waits for a growing stream to
  publish the target offset (bounded by the stall timeout) so refetched playback can seek
  back to the saved position. New `StallDetector` and `mm-app::stream_recovery` state
  machine (3 retries, exponential backoff 500 ms→5 s cap, `bypass_cache: true`, attempt
  counter reset only on real progress, terminal error or auto-next according to
  `autoNextOnStreamError`); provider `stream_fresh` invalidates only the target
  `(id,quality)` URL cache key. App handles `StreamStalled`, progress/bytes ticks and
  backoff ticks, resolves a fresh URL on refetch, starts a new download attempt and applies
  the deferred seek when ready. Tests: stall detector clock logic, GrowableFile timeout
  resume/forward-seek wait, decoder starvation→resume continuity without loss/duplication,
  recovery backoff/max-retry/skip tests, provider cache isolation, existing progressive
  playback regression.
- **Multi-bucket resume（M5-08）** — `mm-library::resume` stores a JSON bucket map in kv
  `resume:buckets:v1` (500-bucket cap evicting oldest, 90-day prune, corrupt JSON → empty);
  `mm-app::resume_buckets` pure `ResumeTracker` applies the 30 s real-playback threshold,
  5 s rewind, ignores paused/seek time, caps each tick at 1 s, isolates same song across
  contexts and online buckets by `account_scope`. App records contexts from online album/
  playlist/artist details and local playlists, saves buckets while playing, and shows a
  non-preemptive detail hint `↻ 继续播放：曲名 mm:ss · 按 C 继续播放`; `Shift+C` resumes from the
  saved index/position (online via a deferred seek after streaming ready, local via
  PlayQueue+seek). Global `session.json` restore is unchanged. Tests cover threshold/rewind
  boundaries, pause/seek accounting, independent/account-isolated buckets, expiry, cap,
  corrupt storage, keymap `C` and hint rendering, and session restore regression.
- **Local IR convolution spatial effect（M5-09）** — `mm-dsp::spatial` parses WAV/IRS RIFF
  containers in pure Rust (PCM 16/24/32, float32, extensible fmt, odd-byte padding, unknown
  chunks; mono/stereo/4-channel true-stereo; >8 s and non-WAV rejected; linear resampling to
  chain rate), using a zero-latency hybrid convolver (512-tap time-domain head + shifted
  partitioned FFT tail). `Chain` inserts the stage after loudness maximizer and before the
  master limiter; disabled/wet=0 is a pure bypass bit-exact with the old chain (chain-level
  bit-exact tests plus the existing plugin parity suite), while enabled output stays bounded
  by the limiter/true-peak/dither tail. Preset helpers import (validate+copy, `-2` collision
  suffix), rename (moves file) and delete; settings rows `spatial.enabled/wetPercent/
  selected/import/rename/delete` and a new EQ 「空间音效」 tab (Enter toggle, j/k preset,
  h/l wet ±5%; reachable by Tab/mouse, digits 4–9 stay screen shortcuts). `SpatialSettings`
  lives on `Config` (not `EqSettings`) to keep MoeKoe plugin JSON/share codes compatible.
- **C-ABI DSP provider host（M5-10）** — new `crates/mm-dsp-host` is the only workspace crate
  allowed `unsafe` (confined to loader/host), defining ABI v1: exported
  `moremusic_dsp_entry_v1` returning `MmDspPluginApi` (abi_version, struct_size, info,
  create/destroy/process/set_parameter/get_parameter/latency_frames/reset), with version/
  struct-size/required-symbol/UTF-8/no-null metadata/max_channels validation. Safe
  `DspHost` wrapper (destroy before library unload in Drop, `Send` not `Sync`, process
  failure marks Disabled, parameter errors do not poison audio), `inspect_provider`,
  `scan_providers`, `resolve_provider_path`, C header `moremusic_dsp.h` and
  `docs/dsp-provider-abi.md`, fixture cdylib plugins and real-build loader integration
  tests (load/params/process/failure disable/reload ×10/scan/resolve/bad ABI/garbage
  rejection). `DspAdapter` runs an enabled external provider before the chain's safety
  tail (bypassing built-in main-chain EQ/effects, preserving limiter/true-peak/dither),
  falls back to the built-in chain on processing failure, reports combined latency and
  resets the plugin with the chain. New `ApplySpatial` / `SetExternalDsp` player commands
  and `AudioChain` default hooks; Settings rows `dsp.enabled/provider` validate via
  `inspect_provider` before loading (invalid provider disables the setting with a toast);
  CLI `--list-dsp-providers` and `--inspect-dsp <name|path>`.

### Changed

- `ScriptVariant` expanded to six profiles; `lyrics.script` settings dropdown now offers
  原始/简体/繁体/异体繁体/台湾正体/香港正体 and `parse_script` accepts their config tokens.
- Lyrics views derive from the untouched source with global + per-track offsets and regex
  filtering; copy/export always use the visible converted document.
- `AudioSettings` serialization adds the new playback fields with defaults (old config
  files load unchanged); player `SetAudioSettings` applies all of them live.
- `PlayerEvent` gains `StreamStalled { position_ms, duration_ms }`; app/UI handle it as a
  buffering status/toast. Streaming seek while downloading now waits for the target offset
  instead of failing immediately.
- Workspace members now include `mm-dsp-host` (unsafe-isolated host); `mm-app` depends on
  it. `Cargo.toml` version 0.5.0.
- Docs: CHANGELOG, README, `docs/parity.md`, `docs/settings.md`, `docs/feature-plan.md`
  (v0.5.0 completion record), new `docs/dsp-provider-abi.md` and
  `crates/mm-lyrics/data/README.md` (OpenCC dictionary license/derivation).

### Known limitations / verification boundaries

- KRC manual online lyric search/candidate download was verified with fixtures, request
  mapping and an ignored live test only (no real account/network run in this environment).
- Spatial effect / external DSP listening quality and Windows/macOS dynamic-library
  loading need real-device hand checks (Linux loader integration tests build and load real
  fixture cdylibs). Windows WASAPI exclusive and smoke reference capture remain unverified
  on real audio hardware here.
- External DSP providers run in-process: a crashing plugin cannot be caught (documented
  in the ABI doc); only trusted libraries belong in `dsp-providers/`.
- No BPM/beat alignment, skin system or plugin marketplace is introduced.

## [0.4.0] - 2026-12-24

### Added

- **在线能力框架与接口 spike（M4-01）** — MusicProvider gains optional methods that
  default to Unsupported (categorized search, artist detail/list, new/recommended albums,
  recommended playlists/songs, daily songs, personal FM reset/next/feedback, comments and
  floor replies, track MVs and MV detail, online like/unlike and liked status). Kugou
  implements every capability with fixture-backed models, request-body tests and ignored
  live smoke tests; the spike report lives in docs/research/kugou-capabilities-2026.md.
  Degradation: /v6/search/complex returns error_code 152 for guest sessions, so the 综合
  search merges the five category endpoints locally (4 hits per category).
- **在线导航七栏目与二级条（M4-02）** — 探索发现 now has 排行榜 / 我的歌单 / 推荐 / 每日 /
  FM / 歌手 / 专辑 tabs with an adaptive 80×24 tab strip (sidebar included), a Recommend
  sub-strip (推荐歌单/推荐歌曲, key w or mouse), detail return stack (artist → album → back),
  unified loading/empty/error states, and generic centered overlays for comments and MV.
- **分类搜索（M4-03）** — 综合/单曲/歌单/专辑/歌手/MV category strip in the search window,
  clickable with the mouse and cycled with ←/→ (re-runs the query), n/p paging, header with
  category and page, type-aware Enter (play track, open playlist/album/artist/MV), enqueue
  (e), heart (h), comments (c), MV (v), loading/empty/error states and sequence guards that
  drop stale responses. Local search tab is unchanged.
- **歌手与专辑浏览（M4-04）** — artist list / detail (profile, hot songs, album list with
  Tab focus switch and album open), new-album list source (re-enabling the 专辑 tab), album
  detail with full pagination; every track can play as a whole-list remote context queue
  (Enter; mirrored into the normal queue view so next/prev/jump/enqueue stay consistent
  while online playback is active), enqueue (e), or join 我喜欢 (h). FM keeps its own
  independent source; queue jumps restore the saved ordinary queue. Unauthenticated guest
  browsing is verified live.
- **推荐与每日推荐（M4-05）** — 推荐歌单, 推荐歌曲 and 每日 tabs backed by
  /v2/special_recommend, /musicadservice/container/v1/newsong_publish and
  /everyday_song_recommend (all guest-accessible); r refreshes the active sub-list.
- **私人 FM（M4-06）** — /v2/personal_recommend play/click_red/cancel_red/garbage with
  platform-salted signParamsKey; pure FM state machine saves the ordinary queue, buffers
  tracks, handles empty responses/errors, and restores the saved queue paused on exit. FM
  is an independent playback source that never writes into the ordinary queue; Enter/r
  start, n next, h like, x trash, Esc exits FM; Eof auto-advance and error states covered.
- **评论只读与 MV 元数据/外链（M4-07，Nice 已交付）** — comments modal with hot/newest sort,
  floor replies, paging, OSC52 copy and mouse/keyboard rows (no write actions); MV modal
  with song-associated MV list, detail metadata, copy link and external opening through
  configurable provider.mvOpener (default xdg-open / open / cmd start; falls back to
  copying the link when opening fails); terminal never plays video.
- **酷狗红心同步（M4-08）** — h on online tracks optimistic-heart toggle with pending guard;
  calls /cloudlist.service/v6/add_song or /v4/delete_songs against the account's 我喜欢 list
  (located via is_def=2 or exact name). Unauthenticated shows a login prompt, failures roll
  back the heart and toast, success refreshes 我最喜爱 and list ♥ markers; local favourite f
  is untouched. Request bodies, success envelope fixture, optimistic toggle and rollback
  are covered by tests; **the logged-in write path was not verified with a real account**.

### Changed

- Online search requests use the categorized provider API; SearchRequest stays for the
  single-song endpoint. provider.pageSize still caps search pages.
- Online screens and search gained keyboard/mouse actions documented in README and
  docs/mouse.md; provider.mvOpener is a documented config-only option in docs/settings.md.
- Docs: rewritten parity online tables, feature-plan v0.4.0 completion record, capability
  report, settings checklist, mouse/help text; CHANGELOG/workspace version 0.4.0.

### Known limitations

- Live-network checks in this environment cover guest endpoints only; red-heart and FM
  feedback write responses remain unverified against a real signed-in account (failure
  handling is tested).
- Newest comments use the upstream http comment-service host; networks blocking plain HTTP
  will fail that sort while hot comments still use gateway HTTPS.
- "加入歌单" for online tracks is implemented as heart sync into 我喜欢 (the only new write
  operation); arbitrary cloud playlist writes and remote tracks in local playlists are not
  added.

## [0.3.0] - 2026-12-24

### Added

- **保调变速（M3-01）** — playback speed is now time-stretched instead of resampling
  faster/slower: new pure-Rust `mm-audio::tempo` engine (WSOLA for 0.5–2.0×, phase
  vocoder with `rustfft` for 0.1–0.5× and 2.0–5.0×, 1.0× bit-exact bypass, 12 ms
  cross-faded mode/speed changes, arbitrary chunk sizes, flush/latency compensation).
  `rubato` now only converts sample rates. Seek, repeat-one, pause/resume and device
  reopen keep the current speed; sine/multi-tone fixtures verify the fundamental stays
  at 440 Hz and duration scales by 1/speed at 0.5/2.0/5.0× (and 0.1× stays finite).
  Settings range 0.1–5.0× with the hint 不变调变速.
- **WASAPI 独占输出（M3-02）** — new `mm-platform` crate (the only other unsafe-code
  exception, isolated to `src/windows.rs`) opens Windows WASAPI streams in exclusive
  mode with PCM 16/24/32-bit stereo format negotiation. Busy/unsupported devices fall
  back to shared output with an explicit warning; the status bar shows
  `设备 · 独占/共享`; non-Windows stays shared with a platform notice (Linux ALSA
  exclusive is v0.6.0). Cross-checked with `cargo check/clippy --target
  x86_64-pc-windows-gnu`; **not verified on a real Windows audio device**.
- **短淡入淡出（M3-04）** — pause, resume, stop and start apply a built-in 12 ms
  smoothed fade (`FadeEnvelope` in the realtime callback) instead of hard cuts; a
  paused gate stops consuming the ring without drifting the position clock and never
  counts silence as an underrun. Non-finite samples/gains are sanitised.
- **格式矩阵唯一事实源（M3-03）** — `mm_core::formats` defines
  `DECODABLE_EXTENSIONS = mp3, flac, m4a, aac, ogg, wav, aiff` (symphonia `aiff`
  feature enabled and covered by a generated-AIFF test). APE/DSF/WV/Opus are removed
  from the default scan list, filtered at scan time and rejected in Settings with a
  toast; `docs/formats.md` records the decode/scan/play matrix.
- **单文件标签编辑（M3-05）** — `E` on a local track opens a modal editor (标题/歌手/
  专辑/专辑艺术家/音轨号/年份/流派/封面/内嵌歌词) with keyboard and mouse navigation,
  validation and inline errors. MP3/FLAC/M4A/OGG write back through lofty; the original
  is kept until the DB commit succeeds (temp file + atomic replace, `.bak` rollback on
  Windows), covers are validated/re-encoded into the JPEG cache, and title/artist/
  album search, albums/artists and every view copy refresh immediately. Synthesised
  fixture files cover all four formats; read-only/corrupt/DB-failure rollback tests
  prove the original bytes stay intact. `library.writeTags` is removed (old config
  key is ignored with the unknown-key warning).
- **CUE 虚拟分轨（M3-06）** — `.cue` parser (`FILE/TRACK/TITLE/PERFORMER/INDEX 00/01/
  PREGAP/REM/CATALOG/ISRC`, UTF-8 BOM/CRLF, multi-FILE, data-track skipping with
  validation errors carrying line numbers). Schema **v6** adds `audio_path`,
  `cue_path`, `segment_start_ms`, `segment_end_ms`; the scanner indexes virtual
  tracks under synthetic `image#cue=NN` keys, hides the referenced image as a
  standalone single, refreshes/cleans stale rows on rescan and on watched cue/image
  changes, and rejects unsupported image formats with the M3-03 reason. `Decoder/
  Player` play only the `[INDEX 01, next INDEX 01)` window, seek relative to the
  segment, stop at its end and still preload/gapless into the next track; the library
  detail pane shows `[CUE start–end]`.
- **M3U / M3U8 / PLS 导入（M3-07）** — parser (BOM/CRLF, #EXTINF/comments, relative
  paths resolved against the playlist directory, PLS `FileN/TitleN/LengthN`, Windows
  separators) and a transactional `Library::import_playlist_file` that reuses or
  ingests tracks, creates a uniquely named local playlist, skips nothing silently and
  reports missing/duplicate entries. `i` on library/playlists screens opens a path
  dialog; `--import-playlist FILE` (repeatable) is the headless counterpart.
- **内嵌歌词索引（M3-08）** — schema **v5** adds `track_lyrics` (cascade delete).
  With `library.indexEmbeddedLyrics` on, scans and watched-path ingests extract
  USLT/UNSYNCEDLYRICS (empty marker records "indexed, none"), unchanged files are
  backfilled once, and the lyrics pipeline reads the cache first and only re-reads the
  file when no row exists. The Settings row 索引内嵌歌词 is visible again, toggling it
  switches reads between cache and on-demand and queues a background reindex. Tag edits
  invalidate the row so stale lyrics are never served.
- **备份 v2（M3-09）** — backup `schemaVersion 2` now contains a scrubbed settings
  snapshot (no login state, cookie, proxy, audio device or session/window layout),
  `libraryRoots` and the user data (playlists, favourites, history, ratings); the
  library index/cover cache are excluded. v1 backups still import (user data only),
  restore keeps merge semantics inside a transaction with rollback tests, and the app
  applies restored settings (machine/secret fields preserved) and non-empty roots, then
  reapplies/saves config. Settings dialog/hints describe the new scope.
- **文档与测试** — `docs/formats.md`, new fixtures (`fixtures/cue`, `fixtures/tags`,
  `fixtures/playlists`), updated settings/parity/architecture/README.

### Changed

- `audio.exclusive` now means real exclusive on Windows (fallback warning) and stays
  shared on other platforms with explicit copy; speed hint says 不变调变速.
- Default `library.extensions` is the decodable matrix; `library.indexEmbeddedLyrics`
  is wired and resettable in its section; schema version is **6** (v5 lyrics cache,
  v6 CUE columns).
- `scripts/smoke.sh` lists output devices before the audio-device-dependent reference
  capture so the `--list-devices` check also runs on headless hosts.

### Fixed

- **Windows CI fixes** — `playlist_import::is_absolute_entry` now satisfies
  `clippy::needless_bool` on the Windows cfg. `remove_under` had built the
  backslash pattern as a single escaped `%` literal, so removed or renamed watched
  folders never dropped their track rows on Windows (the three `features_it`
  directory-watcher tests); it now escapes the `\\` separator correctly and has a
  unit test covering both separator styles.
- `history_entries` read `played_at` at the old fixed index 23, which collided with
  the new `audio_path` column after `TRACK_COLUMNS` grew; appended columns now start
  at `TRACK_COLUMN_COUNT`.
- Editing an embedded-lyrics tag with the index off could leave a stale cache row that
  would be served after re-enabling; tag saves drop the row and the app refreshes it
  when indexing is on.

## [0.2.1] - 2026-12-24

### Changed

- **Phase 0 可信基线（文档与现状对齐）** — rewrote `docs/parity.md` with honest
  done / partial / stored-but-unwired / not-done statuses against the updated
  **EchoMusic 2.3.4-beta.3** baseline and recorded the known docs-vs-code deviations;
  corrected README, `docs/architecture.md` and UI copy that overstated behaviour
  (pitch-changing speed vs "不变调", backup scope, in-app keymap vs global shortcuts,
  pause fades, exclusive mode, embedded lyrics); added the stale-snapshot notice to
  `docs/research/echomusic-features.md`; added `docs/settings.md`, the config ↔
  Settings row / control ↔ consumer checklist; unified the test counts in README and
  parity to the measured run; documented the extra CLI flags/keys (`-h/--help`,
  `-V/--version`, `n`, `y`, `.json` capture output) and the `--scan [DIR...]` help text.
- **Settings wiring and cleanup** — `playback.sleepStopAfterCurrent` is now a real
  one-shot action with a Settings row (本首结束后停止) and a status-bar marker: the
  player drops any preloaded next track / crossfade, ends the current track in every
  repeat mode and emits `Eof` once; the app clears the flag, saves config and toasts
  已在曲末停止. Added wired Settings rows for `ui.sort` (all `SortKey` values),
  `ui.mouse` (live capture toggle) and `library.extensions` (normalised lowercase
  list; empty restores defaults). Settings now draws the focused row's hint line.
  Hid the unwired 索引内嵌歌词 row (`library.indexEmbeddedLyrics` stays in the config
  for v0.3.0 M3-08; `library.writeTags` stays field-only for v0.3.0 M3-05).
- **Playback speed setting** — the Settings row now exposes the engine's full
  **0.1–5.0×** range and states that speed currently changes pitch
  (当前变速会改变音高（v0.3.0 改为保调）); 0.1 / 5.0 boundary round-trips are tested.
- **Exclusive-mode copy** — the 独占模式 row now states 当前仅共享输出（真独占见 v0.3.0）
  alongside the existing shared-output warning/fallback.
- **Cover-mode consistency** — `ui.coverMode` accepts exactly
  `auto / halfblocks / sixel / kitty / iterm2` (`COVER_MODES`, config comment and
  Settings choice now agree; all five options are tested for application, rendering and
  config round-trip); `--capture [TRACK] [FILE.json]` is documented consistently.

### Fixed

- **Stop after current track actually stops after the current track** — the old flag
  was only cleared on queue-end `Eof`; it is now enforced inside the player
  (`PlayerCommand::SetStopAfterCurrent`) with preload/crossfade cancelled.
- **Settings/startup consistency** — `ui.startScreen` choices now list only
  restorable full-page screens (+ `nowplaying`) instead of tool windows that were
  forced back to Home; Settings Repeat / 队列结束即停 keep their mutual exclusion on
  the Settings path too; the sleep timer re-arms from a non-zero value on startup and
  clears on reset; mouse capture re-applies after config reset; `ui.sort = modified`
  compares file mtime in the in-memory sort like the database query.
- **Backup copy** — the import dialog and Settings row text no longer claim that
  settings are merged: backups contain playlists, favourites, history and ratings only.
- **README/architecture keymap drift** — `p` is a playlist picker (not "add to the
  first playlist"), `o` cycles sort rather than opening a menu, `R` adds a folder
  when no roots exist, and `n` / `y` are listed.

### Removed

- **Unwired Settings row** — the 索引内嵌歌词 toggle no longer appears in Settings in
  v0.2.1; the config field is retained and hidden until M3-08.

## [0.2.0] - 2026-12-22

### Added

- **First-run folder setup** — with no library folders configured, `R` (or the Home
  扫描快捷操作) opens an 添加音乐目录 dialog and reopens it with the typed text on a
  missing path; confirming saves, watches and scans the folders immediately. Empty
  Home and Library states point at this flow instead of reporting a zero-file scan.
- **Playlist picker** — `p` on a track opens a chooser listing every local playlist
  (↑↓ / j/k, Enter, mouse-clickable options + 添加) instead of always adding to the
  first playlist; the toast names the destination playlist.
- **Search paging controls** — online search gains `p` for the previous page (the
  online tab claims `n`/`p`; on the local tab they remain next/prev track), and a
  truncated local search (200-row cap) now says so in the header and toast.
- **Local playlist browser** — `Enter` on a playlist in 自建歌单 (or a double-click on
  its row) loads its tracks onto the same screen: `j`/`k` select, `Enter` plays, `d`
  removes the track from that playlist (with confirmation), `p` adds it to another
  playlist, and `Esc`/`Left` returns to the playlist list at the row that was opened.
- **Playlist rename** — `F2` on 自建歌单 opens a rename dialog prefilled with the
  current name; duplicate and empty names are rejected with the library's own error.
- **Playlist track reordering** — while browsing a local playlist (`Enter` on 自建歌单),
  `J` / `K` move the selected track down / up through `move_playlist_item`; the view
  updates immediately and reloads the persisted order from SQLite (or rolls back on
  failure), matching the queue's `J` / `K` reorder keys.
- **我最喜爱歌单** — the 我最喜爱 section now loads the signed-in Kugou account's
  「我喜欢」 playlist, shows its songs in the title / artist / album table, streams
  the selected track on Enter or double-click, and reloads the playlist with `r`.
- **探索发现分屏与歌单表格** — the divider between the 我的歌单 list and 详情 pane
  can be dragged with the mouse while keeping both panes usable, and playlist
  detail songs use the same title / artist / album table as 我喜欢.
- **浮动工具窗口** — the six sidebar tools (搜索 / 队列 / 均衡 / 设置 / 账号 / 帮助)
  now open as floating windows over the content area instead of replacing the page:
  they never cover the sidebar or player bar and several can stay open at once, the
  focused window owns the keyboard, triggering the focused tool again closes it, an
  open-but-unfocused one is raised and focused, the title bar drags the window, `✕`
  or `Esc` closes it, clicking elsewhere only blurs it, and each tool's last
  `{x, y, width, height}` is saved in `session.windows` and restored on launch (tool
  screens are no longer start-up pages).
- **在线封面下载** — playing a Kugou track now downloads its `cover_url` in the
  background (the `{size}` template is resolved to 400 px), normalises it to JPEG and
  caches it as `covers/online-<sha1(url)>.jpg` under `covers/`, then paints it in the
  big now-playing cover and the player-bar thumbnail; replays and later launches read
  the disk cache, and a late download for a track the user already left is discarded
  instead of replacing the current art.

### Changed

- **Home shelves** — 最近播放 now reads the play history, de-duplicates repeated plays
  and updates live when a local track starts; 我的收藏 mirrors the favourites table
  instead of `rating >= 4`. 快捷操作 rows show the real (rebindable) key labels and
  can be clicked.
- **Online screen** — `s` / `/` opens the Search screen's 在线 tab with the query box
  focused (the old hidden `online.editing` input never rendered); the empty 专辑 tab
  is hidden; footer hints say `Tab 切换`; online pagination ignores `has_more = false`
  and in-flight requests, and the search header shows 加载中.
- **Settings & queue** — `1`-`8` jump between settings sections; rebinding a key
  updates the Help overlay and Home quick-action labels immediately; `d` in the queue
  now asks for confirmation like playlist removal; `Shift-Z` steps a rating down.
- **Narrow terminals** — 80×24 keeps the player-bar thumbnail and a 24-cell cover on
  the now-playing page (previously no cover appeared below 80 content columns / 26 rows).
- **Online reliability** — album, playlist, rank, rank-song and account-playlist
  requests now retry once after a token refresh, like search and streaming; the rank
  walk reports a failure instead of leaving the screen without an event, and a late
  search answer (or failure) from an older query is ignored so it cannot overwrite
  the results the user asked for last. A token exchanged by any of these background
  requests is now persisted to `account.json` and reflected in the account view, not
  just kept in provider memory until the next launch.
- **Download cache** — stream cache filenames are hashed from the whole key (quality,
  trial and probe suffixes no longer get truncated away), and downloads follow the
  configured provider proxy and per-read/connect timeout instead of hanging forever
  when a CDN stops sending bytes.
- **Playback correctness** — the DSP chain is rebuilt at the real output sample rate
  (44.1/96 kHz no longer run the EQ and effects at a 48 kHz time base); a failed track
  load unloads the previous source; switching to a local track or queue forgets any
  in-flight online resolve/download; and directory-watch rename/move events remove the
  stale old path instead of leaving a dead entry in the library.

### Fixed

- **歌词字形 setting did nothing** — choosing 原始 / 简体 / 繁体 in Settings never
  converted the lyrics on screen: `keymap` pre-set `state.lyrics.script` to the new
  value, so the app's `apply_settings` saw the script as already applied and
  short-circuited. The untouched document is now kept (`App::lyrics_source`) and the
  visible text is re-derived from it, so 繁体 converts, switching back to 原始 restores
  the exact source characters, a settings change does not reset the reading position or
  the 在线 KRC footer, and resetting the Lyrics section re-derives the view too.
- **在线服务 settings only applied after a restart** — toggling 启用在线音乐 off left the
  running session online, and turning it back on built a provider without the stored
  login (silently dropping to the guest/trial tier) and without updating the status
  bar. Proxy, timeout and cookie changes also never reached the live provider's HTTP
  agent or the stream-cache downloader. Those rows now rebuild the provider (with the
  signed-in session carried over), the login service and the download cache, and
  `provider.*` section resets take effect immediately as well.
- **启动界面 setting ignored** — `ui.startScreen` was offered in Settings and saved,
  but nothing read it at startup: the app always opened Home (or the saved screen).
  `restore_plan` now falls back to `ui.startScreen` when no screen is restored
  (`restoreScreen` off, first run, or `--no-restore`).
- **逐字高亮 setting ignored** — `lyrics.karaoke` was saved and shown in Settings, but
  both the lyrics screen and the player screen always drew the per-character karaoke
  highlight. Switching it off now shows the active line in one accent style instead.
- **循环模式 setting could not select 随机播放** — the 播放 section offered only
  off / all / one, so a config in `RepeatMode::Shuffle` showed a value that was not in
  the choice list and cycling from it jumped to 列表循环 instead of wrapping. The
  fourth mode is now a choice like the `r` key cycle.
- **音频 output settings only applied after a restart** — 采样率、缓冲、独占模式、
  淡入淡出 and 无缝播放 were saved to config.toml but never reached the running
  player. They now go through a new `PlayerCommand::SetAudioSettings`: queue-level
  fields (crossfade, gapless) apply immediately, stream-shaping fields (sample rate,
  buffer, exclusive mode) reopen the output keeping the audible position and play
  state. Choosing 自动 for 采样率 also used to store a 48 000 Hz override because
  "自动" was parsed as a number and fell back; it now stores `None` (follow the
  device).
- **Real KRC lyrics parsed to nothing** — Kugou KRC line stamps are
  `[start_ms,duration_ms]` (the bundled fixture opens with `[0,4410]<0,630,0>周…`), but
  `parse_krc` only accepted the legacy `[mm:ss,mmm]` form, so every real online KRC
  (and `.krc` sidecar) produced zero lines and the app fell back to LRC. The parser now
  reads both stamps, keeps the line duration, decodes the real
  `[language:{"content":[{"type":1,…}]}]` schema (type 1 = translation, type 0 =
  romanization), and assigns translations by document order instead of the sorted index.
- **Album / rank durations were 1000× too long** — `audio_info.duration` on the album
  and chart endpoints is already milliseconds (`album-songs.json` has 226873 for a 3:47
  track), but both mappers multiplied it by 1000 again; they now use it as-is like the
  playlist and cloud mappers do.
- **Member accounts tried 128 kbps before FLAC** — `pick_candidate` ranked lower tiers
  with `100 + diff` on a `u8` bucket, so a request for HiRes ordered the candidates
  `[Standard, High, Lossless]` (farthest first) and the first `/v5/url` attempt asked
  for the 128k hash. The bucket now grows away from the requested tier
  (`100 + |diff|`), closest lower tier first.
- **专辑 / 榜单 stopped at page 1** — `album_tracks` and `rank_songs` sent a fixed
  `page: 1`, so a TOP500 chart returned only `page_size` (30) entries; both now walk
  pages until the reported `total` is reached. Search `has_more` now uses the
  server-reported `pagesize` rather than the requested one, and the search hit's
  `trans_param` (snake_case in the payload) deserializes again instead of being dropped
  by the PascalCase rename.
- **音乐库 settings only applied after a restart** — `library.*` rows (忽略隐藏文件、
  跟随符号链接、最短时长、扫描后清理缺失、索引内嵌歌词) never reached the running library
  worker; they are now pushed through `LibraryHandle::set_settings` and take effect on
  the next scan/watch ingest, including after a section reset. The watcher also receives
  normalised extensions (dot/uppercase config entries used to silence watch events), skips
  dot-files like a scan does when 忽略隐藏文件 is on, and a removed/renamed folder drops the
  rows of every file that lived under it. Deleting a track prunes orphan album/artist rows;
  the artist browser now counts and lists `album_artist` credits (it used to show them with
  0 tracks); `reorder_playlist` renumbers unlisted rows after the listed ones instead of
  leaving duplicate positions; and backup restore counts unknown favourite/history/rating
  paths in `missing` and only counts rows it actually changed or inserted.
- **Equalizer reset left independent / mid-side bands and Q values behind** —
  `EqSettings::reset_bands` cleared only the stereo `gains`; it now resets
  `left/right/mid/side` gains and all Q arrays to their defaults.
- **One NaN poisoned the whole DSP chain** — a single non-finite sample (or a state that
  had already gone non-finite) turned the DC/EQ biquad `z1`/`z2` into NaN, silencing
  every following block until the next seek; `Biquad::process` now sanitises non-finite
  input and recovers a non-finite state. `Chain::reset` now also drops the partial
  spectrum accumulator and the analysers' last window (a seek used to mix the previous
  track into the next 2048-frame FFT), `EffectsBus::reset` resets the multiband
  crossover filters, peak meters measure the final output instead of the pre-EQ input,
  and `SpectrumAnalyser::analyse` zero-pads short slices instead of returning -120 dB.
- **LRC timestamp overflow** — a malformed huge stamp (`[307445734561826:00.00]x`)
  panicked in debug builds; `parse_stamp` now rejects stamps whose millisecond value
  does not fit in `u64`.
- **Playback speed silently dropped to 1× after Seek** — `Resampler::reset` called
  rubato's `reset()`, which restores the construction ratio and discards a non-1.0
  speed; the ratio is now re-applied after reset, so 2× stays 2× across seek, replay and
  device reopen.
- **Stop while paused stalled 500 ms and replayed stale audio** — a paused CPAL stream
  never acknowledged the flush epoch, so the next track waited out `FLUSH_TIMEOUT` and
  pushed on top of the un-drained ring; `request_flush` now wakes a paused stream just
  long enough to drain and acknowledge. Long crossfades (> 2 s at 48 kHz) are no longer
  clamped to the ring size (the tail was cut off), a manual Next in 单曲循环 advances
  instead of restarting the same track, `Shutdown` actually exits the player thread even
  while a handle lives, `fail()` pauses/unloads the stream, and leaving 随机播放 clears
  the shuffle flag so 顺序/列表循环 really play in order.
- **Home data sources** — 最近播放 was the tail of the sorted library and 我的收藏 was
  rating-filtered, so both disagreed with the library views.
- **Rank boards opened as playlists** — `Enter` on 排行榜 passed the composite rank id
  (`rankid|rank_cid`) to the playlist endpoint, which knows nothing about it; the
  dedicated `LoadRank` action now calls `rank_songs` (`/kmr/v2/rank/audio`) and builds
  a 榜单 detail view. Double-clicking a rank in the online list does the same.
- **Online search page number** — the page header added 1 to a page counter that is
  already 1-based, so the first result page read 第 2 页.
- **Album and rank loading state** — a successful album detail never cleared
  `online.loading`, and a failed rank request never cleared it either; both now do.
- **Local playlists were unopenable** — the playlist screen advertised `Enter 打开`,
  but `Enter` looked for a track and the playlist tab never yields one, so a saved
  playlist could not be viewed or played.
- **Equalizer reverb** — the 2 s convolution impulse is now scaled by Web Audio's
  `ConvolverNode` equal-power normalisation (`normalize = true`, which the plugin never
  disables). Without it the wet branch ran at the raw impulse energy (~+30 dB broadband and
  far higher on the impulse's 1.5 kHz comb peaks), and the master limiter turned enabling the
  reverb slider into the reported piercing squeal.

- **Lyrics after a loop** — a repeat (single-track, a list wrap or a gapless restart)
  re-emits the track, and that `Track` event cleared the lyric pane while the
  remembered lookup stopped a second online request, so the lyrics never came back.
  Resolved online documents are now remembered per track (bounded, oldest evicted)
  and restored instantly on a restart; only a failed lookup stays unretried.
- **Lyrics offset highlight** — the user offset shifted the active line but not the
  karaoke highlight; both now use the same adjusted clock.
- **Stream reader stall** — `GrowableFile::read` spin-waited forever when the published
  length was ahead of the file and a read returned 0, ignoring failure and timeout
  checks; that branch now reports failure, EOF or timeout like the rest of the reader.
- **Online URL cache across accounts** — signing in, out, switching accounts or
  refreshing a token now clears the provider's resolved-URL cache, so a cached trial
  URL from a guest session cannot be replayed after signing in and a member URL cannot
  leak after signing out.
- **Session restore cursor** — restoring a saved queue located the current track by
  its old index after filtering deleted files, so a missing track before the cursor
  moved playback to another song and seeked the saved position onto it; it now follows
  the current track id (falling back to the nearest earlier survivor).
- **CLI used the guest tier** — `--play-online` and `--fetch-lyric` now load the stored
  account session like the TUI, instead of always asking anonymously.
- **Startup with a large library** — the startup scan is queued after the watcher and
  session-restore reads so a long inline scan cannot time them out after 30 seconds.
- **First play / device switch delay** — an empty ring no longer waits 500 ms for a
  flush acknowledgement from a paused audio callback.
- **Inline editors leaked across screens** — navigating away from Search or Settings
  now closes the hidden search box / settings field so keys are not swallowed on the
  new screen. Text dialogs start focused on their confirming button, and Enter on a
  focused 取消 (including in 新建播放列表 / 导入备份 / 添加音乐目录) cancels.
- **Mouse/branch consistency** — clicking the player-bar cover/title opens 正在播放;
  double-clicking a settings section only switches sections (no longer runs its first
  row); Enter on albums/artists/folders plays their first track like double-click;
  `频谱显示` / `显示快捷键` / `EQ 曲线叠加` / `歌词翻译` settings apply immediately.
- **CJK row alignment** — the Home recent list and Help overlay pad by display width,
  so Chinese/Japanese titles no longer push the duration or next column off-screen.
- **EQ channel modes edited the wrong array** — in 仅左声道 / 仅右声道 the band slider wrote
  `left_gains`/`right_gains` while the DSP (and the drawn slider) read the stereo `gains`,
  so the slider never moved and the edit was inaudible; in 独立左右 both the slider and the
  info line always read the left set even when 编辑右声道 was active. Editing now matches
  the array each mode actually runs (`gains` for stereo/left/right, `left_gains`/
  `right_gains` for independent), the info line names the edited channel, and switching
  channels resets the slider display to the newly selected set.
- **Share-code import dialog lost the typed code on Enter** — `DialogState::share_code(true)`
  started with 取消 focused, so pressing Enter (as the message instructed) cancelled and
  discarded the buffer; it now focuses 导入 like every other input dialog.
- **Grouped library mouse rows were off by one** — the hit map ignored the `共 N 项` header
  line that 专辑 / 艺术家 / 播放列表 / 文件夹 draw above the list, so clicking visual row k
  selected row k+1, clicking the header selected row 0, the last visible row was
  unclickable and scrolled clicks drifted.
- **Library tab keys** — Esc on 我最喜爱 / 播放历史 / 自建歌单 silently swapped the body to
  曲目 while the screen title stayed; it now goes back like every other screen. `Left` /
  `Right` / `h` / `BackTab` now cycle the four 本地音乐 tabs without crossing into
  another screen's tab, write `local_tab` so the strip and the body agree, and reset the
  selection/offset like Tab.
- **Lyrics page aliases** — following and `r` (refresh lyrics) only worked on the merged
  NowPlaying screen; the 歌词 screen (`l`) and the legacy Player alias never advanced the
  cursor or refreshed lyrics. All three aliases now share the lyric behaviour, Enter seeks
  the highlighted active line in follow mode instead of the stale manual selection, and
  `←` / `→` (`h` also seeks back) seek ±5 s (Shift ±30 s) on the now-playing page as
  documented.
- **EQ tabs / Account digits from Help** — `1/2/3` on the EQ screen switched screens
  (Home / Online / Favorites) instead of the 均衡器 / 音效增强 / 高级功能 tabs advertised by
  Help, `BackTab` was missing on EQ, and digits on the Account QR/Info tabs were swallowed
  instead of navigating (only the Phone tab is a text field). Digits 4–9 on EQ stay global
  screen shortcuts.
- **Settings inline editor caret** — the caret was always drawn at the end of the buffer
  even though Left/Right/Delete work on `edit.cursor`; the field now renders a reverse-video
  caret at the cursor and scrolls it into view.

- **音乐库分组忽略专辑艺术家** — UI 的 艺术家 / 专辑 浏览与首页统计只按 track artist 分组，
  与数据库的 artists 表（把 album_artist 作为署名）不一致：合辑/feat. 的专辑艺术家不出现，
  专辑按 album_artist 分组后 Enter 却用 track artist 找曲目导致选不中。两处现在都用
  album_artist 署名，选中曲目也只在当前筛选结果里查找（筛选下不会再选中隐藏曲目）。
  目录监视批量移除时 `IncrementalReport.removed` 也只按目录记 1 而不是实际行数，已修正。

- **CLI overrides became permanent settings** — `--theme`, `--device` and `--no-mouse`
  were written into config.toml on the next normal exit, so a one-off `--no-mouse` disabled
  mouse input forever. The override now applies to the run only; saving restores the file's
  value unless the field was changed in Settings during the session.
- **Invalid config.toml silently lost** — a parse error loaded defaults and the exit save then
  overwrote the user's file; the unreadable file is now copied to `config.toml.bak` before the
  fallback defaults are used.
- **CLI value options swallowed the next flag** — `--theme --no-mouse` took `--no-mouse` as
  the theme instead of reporting a missing value, and `--` could not end option parsing; both
  are handled now.
- **Logout left plaintext credentials in `account.json.bak`** — on platforms without DPAPI the
  backup copy still held the session; `AccountFile::clear` now removes the backup too.
- **`write_atomic` clobbered sibling `*.tmp` files and reset permissions** — exporting
  `out.json` overwrote an unrelated `out.tmp`, and a 0600 config became world-readable after a
  save; temp files are now hidden/unique, cleaned on failure, and inherit the destination mode
  (0600 for new files).
- **`ui.scrollLines` was a dead setting** — the mouse wheel always moved 3 rows; it now uses
  the configured 滚动行数.
- **Failed online resolve stuck on “正在加载中”** — a provider error during resolve/stream setup
  never cleared `pending_remote`, so clicking the same track again was refused until another
  track played. Resolve failures now release the guard (keyed, so late answers for a track the
  user left are ignored), and the 音质 / 试听片段 events are keyed as well.
- **Volume not persisted and lost with 启动时继续 off** — `SetVolume` never updated
  `config.audio.volume`, and `restore_plan` dropped the saved volume whenever
  `resumeOnStart` was off; both now keep the user's volume. 刷新间隔 (`ui.tickMs`) also applies
  live instead of after a restart.
- **Restored Online / Search screens opened empty** — session restore called
  `AppState::navigate` without the loaders `on_navigate` runs, so a saved 探索发现 or 搜索 screen
  showed no ranks/playlists/results until the user left and returned; the restored screen now
  populates like a fresh navigation.
- **QR login refresh clobbered by older polls and leaked threads** — every `r` refresh spawned
  another poller whose events were untagged, so an expired old ticket could mark the new QR
  expired or a late confirmation could log in. QR flows now carry a generation, stale polls
  stop at their next step, and logout cancels the active flow.
- **Logout undone by in-flight auth refresh / profile** — a late `AuthRefreshed`, `Refreshed`
  or `Profile` event recreated `account.json` and marked the UI signed in again after logout.
  Refreshed tokens are now persisted on the UI thread and ignored when the account signed out
  or changed in the meantime.
- **Single-instance IPC** — a stalled client (or a read timeout) could make the client delete
  the running instance's `ipc.json` and launch a second full player; the server now accepts
  connections concurrently, the discovery file is only removed on a refused connection, and a
  full request queue replies busy instead of acknowledging a dropped request.

- **Concurrent downloads of one online track corrupted the cache** — leaving a track
  mid-download and clicking it again started a second fetch that truncated and renamed the
  same `.part` file. Growing files are now unique per download, and every fetch / resolve /
  quality / audition event carries an attempt number so a late `Ready`/`Done`/`Failed` from
  the abandoned download can no longer be mistaken for the new one.
- **Online detail requests could overwrite newer views** — album, playlist and rank detail
  requests are now sequenced: a slower answer (or failure) for the previously selected row is
  dropped instead of replacing the detail the user picked last.

- **数据库的专辑表仍按曲目艺术家归类** — `albums` 表用 `tracks.artist` 建键，合辑和
  feat. 曲目会按歌手拆成多张“专辑”，与界面专辑页（按 `album_artist`）不一致。建表/查询/
  清理现在都使用专辑艺术家署名，并新增 schema v4 迁移在打开旧库时重建专辑行（增量扫描会
  跳过未改动文件，旧行不能等下次扫描修正）。

- **空搜索框进入编辑时没有光标** — 在搜索页按 `/` 或 `i` 开始编辑但尚未输入时，占位提示
  处没有光标反馈；现在空框编辑会显示光标。

- **Applying a preset kept the old effects matrix** — `EqSettings::apply_preset` left
  previous effects values behind when a preset omitted them and kept `effects_enabled` as
  it was; it now resets the effect sliders (including output gain and stereo balance) to
  defaults, merges the preset's own effects over them, and enables the bus only when the
  preset turns effects on, matching the MoeKoe spec §12.1.
- **Turning reverb off kept its buffered tail ringing** — the effects bus muted the wet mix
  but never cleared the convolver state, so re-enabling reverb replayed old audio; setting
  reverb to zero (or resetting the bus) now clears its 2 s impulse tail.
- **Dynamic EQ switched off in mid/side mode** — the gate tested the raw linear-phase flag
  instead of the active path, so choosing 中侧声道 (which refuses linear phase and runs the
  normal biquads) also disabled dynamic EQ; the gate now follows the EQ processor's active
  path.
- **Reference capture/match survived seeks and track changes** — an in-flight reference task
  kept averaging spectrum windows across a jump, mixing the old and new position; seeks,
  track changes, aborts and device reopens now cancel it with a warning.
- **LP/HP filters ignored WebAudio's dB quality rule** — the DC filter, surround HP,
  sub-harmonic LP, exciter HP, multiband crossover and crossfade LP treated Q as a linear
  factor although WebAudio's `BiquadFilterNode` reads low/high-pass Q in dB
  (`Q_linear = 10^(Q_db/20)`); they now go through `Biquad::new_webaudio` /
  `set_params_webaudio` (the golden impulse hash is regenerated for this intentional sound
  change).
- **输出抖动 setting never reached the audio chain** — `AudioSettings.dither_output` was
  saved to config.toml but the chain always followed the EQ document's dither block; the
  Settings switch now overrides the dither stage live, survives later EQ snapshots, and is
  replayed when a device sample-rate change rebuilds the chain.
- **A failed output switch left the player “Playing” over silence** — `SetDevice` /
  `SetAudioSettings` did not retry the previous device when the new one failed, could
  leave the old source attached with no stream, and ignored a failed track reopen; they now
  reopen the previous device, stop when no output exists, and report through `fail()` if
  reopening the track errors.
- **Changing playback speed jumped the clock** — frames already queued in the ring were
  produced at the old speed, but the position clock converted them with the new speed; the
  clock anchor now compensates for the queued frames' old-rate duration before the new speed
  takes over.

- **A long library scan blocked the whole UI** — scans ran inline on the library worker, so
  any track/album/playlist read queued behind a large folder tree and timed out after 30 s;
  scans now run on their own thread and SQLite connection (with the busy timeout set before
  the WAL pragma so the second handle waits instead of failing), a scan requested while one
  is running is remembered and starts when the current one finishes, and the worker keeps
  serving queries and watch batches throughout.
- **`--log-level` did nothing and config typos were silent** — no tracing subscriber was
  installed, so every `tracing` warning was dropped and the documented `--log-level` flag
  was dead. Logs now append to `<config-dir>/logs/moremusic.log` filtered by the chosen
  level (default warn, rotating to `.log.1` past 2 MiB), and `Config::load` warns about
  unknown `config.toml` keys (such as a typo in `[audio]`) while keeping `[keys]`
  free-form for rebinding.

- **输出抖动 toggle only took effect after a restart** — the Settings row updated
  `config.audio.dither_output` but never pushed the snapshot to the player, so the DSP
  chain kept the old dither setting until the next launch; it now calls
  `set_audio_settings` like the other Audio rows.
- **Failed terminal setup left the shell in raw mode** — `TermGuard::enter` enabled raw
  mode before entering the alternate screen and building the ratatui terminal, so an
  error in either step returned without restoring the console. Any setup failure now
  leaves the alternate screen, disables mouse capture/raw mode and shows the cursor.
- **Custom presets ignored file safety and kept old effects** — `eq-presets.json` was
  written through the old non-atomic `.tmp` rename instead of `write_atomic`, a malformed
  file was silently overwritten by the next save with no `.bak` copy, and applying a
  custom preset without an effects snapshot left the previous reverb/delay/shapers
  enabled instead of resetting effects and switching the bus off like the plugin's
  preset semantics.

- **内嵌歌词读不到 USLT / UNSYNCEDLYRICS** — `embedded_lyrics` 只检查了
  `ItemKey::Lyrics`，但 lofty 把 ID3v2 `USLT` 与 Vorbis `UNSYNCEDLYRICS` 映射到
  `ItemKey::UnsyncLyrics`，常见的 MP3/FLAC 内嵌歌词因此完全找不到；现在会遍历每个
  标签并同时检查这两个键。
- **增强 LRC 逐字高亮错位** — 解析单词时删掉了尾随空格，而整行文本保留空格，逐字
  高亮的字数求和在 `Hello world!` 这类行上始终少一格，导致高亮整体左移、末尾字符永远
  点不亮；单词现在保留原空格，逐字区间与整行文本严格对齐。
- **KRC 偏移标签被忽略** — KRC 文档里的 `[offset:...]` 以前被当作未知元数据跳过，
  现在和 LRC 一样把偏移烘焙进行与逐字时间戳。
- **KRC 空正文行导致翻译错位** — `[language:]` 的翻译按时间行在文档中的顺序索引，
  以前空正文的时间行被提前丢弃，导致后续歌词拿到上一行翻译；现在每个带时间戳的行都
  占用自己的翻译行号。
- **KRC 歌词中的字面 `<` 破坏逐字区间** — `split_segments` 以前遇到任意 `<` 就截断
  当前单词，`I <3 you` 这类歌词的逐字字数与整行不符；现在只有完整的
  `<offset,duration,flag>` 三元组才开启新单词。
- **LRC 偏移标签在 UTF-8 BOM 后失效** — `read_offset_tag` 现在跳过首行 BOM，
  `\u{feff}[offset:+500]` 不再被忽略。
- **LRC 时间戳后的方括号歌词被丢弃** — `[00:01.00][Chorus] Hello` 与
  `[00:01.00][笑]` 以前会把时间戳后的 `[...]` 当元数据吞掉（只剩括号时整行消失）；
  现在首个时间戳之后的方括号文本保留为歌词正文，时间戳之前的标签仍按元数据处理。
- **非 UTF-8 文件名找不到同目录歌词** — `sidecar_lyrics` 用 `to_string_lossy` 构造
  候选路径，无法命中真实文件名（而 `save_alongside` 能写出却读不回）；现在与写入端
  一样保留 `OsStr` 文件名词干。

- **`--capture` 永远捕获不到参考频谱** — 该命令还在用 `mm_audio::spawn` 生成的
  PassthroughChain（没有 EQ 后的分析器），`capture_reference` 每次只会提示“当前 DSP 链
  没有提供 EQ 之后的频谱”并等到超时，`eq.json` 里永远没有 referenceProfile。现在它和
  TUI / `--play-online` 共用新的 `spawn_player`（DspAdapter），等待 0.8 秒预热后再捕获、
  只在 `ReferenceCaptured` 事件到达时保存 Eq 快照，超时延长到 20 秒；`scripts/smoke.sh`
  / `smoke.ps1` 的正弦测试音频改为 14 秒，并严格匹配 `captured N bins`（旧 grep 会把
  “no reference captured”误判成成功）。
- **QR 登录轮询不按票面有效期结束** — TUI 固定轮询 120×1.5 秒（180 秒），服务端下发
  60 秒票时多轮询两分钟、下发 300 秒票时提前三分钟显示过期；无头 `--login-qr` 更是
  没有截止时间。两处现在都按 `ticket.expires_in_secs` 结束并提示过期。
- **代理警告会泄露 URL 凭据** — 新增文件日志后，provider 与下载缓存的两处无效代理警告
  会把完整代理 URL 写入 `logs/moremusic.log`（代理可能内嵌 `user:password`）；日志现在
  只保留解析错误，不再记录代理地址本身。

- **输出设备「自动」被存成同名真实设备** — Settings 把 `device = None` 显示为可编辑文本
  `自动`，进入编辑后原样回车会把 `Some("自动")` 写入 config 并调用 `set_device`，导致关闭
  输出、重开失败并提示恢复上一设备；现在空白 / `自动` / `auto` 都按系统默认设备处理。
  同时修正两处行范围与 app 钳制不一致：缓冲下限从 5 改为 10 ms、滚动行数下限从 0 改为 1。
- **EQ 高级「响度补偿」实际切的是音效总线** — 该行以前显示并切换 `effects_enabled`，与
  「音效段开关」重复而真正的 `loudnessCompensation` 滑块从未被它控制；现在按 0–100、
  每步 5 显示和调整该效果值，并像音效标签页一样启用效果段。
- **EQ 分享码弹层可穿透点击并残留** — 弹层没有进入鼠标命中图，点击/拖拽会改到背后的
  EQ 滑块或侧栏，离开页面后 `share_buffer` 仍留下旧弹层；现在整屏拦截背后目标，点击弹层
  外部可关闭，离开 EQ 页面也会清理。
- **设置页行缓存过期** — Settings 只渲染进入分区时生成的 `items` 快照，离开后按全局快捷键
  切主题、切循环模式/随机，或点击播放条循环按钮、触发“队列结束即停”后返回，行值仍是旧的；
  现在导航进入 Settings、返回以及外部配置变更（主题/循环/随机/队列即停）都会重建行。
- **中文标签按字符数补齐导致列错位** — 曲目详情、首页资料库、账号信息使用 `{:<10}` /
  `{:<8}` 按字符补齐，中文标签实际占两倍单元格并挤出或裁掉值；曲目列表表头的 `时长`
  同样按字符右对齐导致后面列右移两格。现在统一用 `text::pad_right` / `pad_left` 按终端宽度
  补齐并同步扣减值区域宽度。
- **删除自定义预设 / 重置 EQ 没有确认** — `F4` 直接删除持久化的自定义预设，EQ 高级页
  `r` 与「全部重置」直接清空整个均衡器；现在都先弹确认对话框（鼠标双击「全部重置」同样
  确认），确认后才发出 DeleteCustomPreset / ApplyEq 默认设置。
- **列表缩短后选择索引越界** — 收藏或歌单变短后 `library.selection` 仍停在旧位置，界面把
  高亮钳到最后一行，但 Enter / F2 / d 仍按越界索引查找导致“无选中曲目/请先选择歌单”；
  曲目/专辑/艺术家/文件夹/歌单的选中查询、列表渲染以及 app 重载收藏与歌单后都会钳制索引。
- **切歌会把帮助页滚回顶部** — `set_now_track`、`set_lyrics` 与 `Track` 事件都会把无关的
  `help_offset` 清零；现在切歌/歌词变更只重置歌词光标与跟随状态，Help 滚动位置保持不变
  （仅在关闭 Help 时归零）。
- **损坏的 `eq.json` / `session.json` 会被默认值覆盖** — 启动时解析失败的 EQ 或会话文件
  会静默退回默认值，退出保存随即覆盖用户唯一的文件；现在解析前先复制为 `.bak`（TUI 启动与
  `--play-online` 的 EQ 加载共用 `load_eq_or_default`），再使用默认值，备份保留不被后续保存破坏。
- **损坏的 `device.json` 让每次启动都换设备身份** — 解析失败时 `load_or_create` 返回错误，
  TUI 只能临时 `generate()` 一个新身份且不落盘；现在先备份 `device.json.bak`，再生成并保存
  新的稳定设备身份，后续启动保持一致。
- **库备份导出仍用旧式 `.tmp` 写入** — `backup()` 仍通过固定的 `*.json.tmp` 再重命名，
  同一秒内的两次导出或同名残留会冲突且失败时留下临时文件；现在改用 `write_atomic`。

- **动态 EQ 衰减被限到 ±6 dB** — `EqBandChain::set_dynamic_gains` 复用了静态滑杆的 ±6 dB
  钳制，而规范允许最大衰减到 −40 dB，真实响度下动态 EQ 几乎不起作用；动态目标现在钳到
  −40..+6 dB。切歌/Seek 时 `Chain::reset` 也会把基准增益重新写回均衡器，避免旧动态衰减
  在新曲安静段落一直粘住。
- **环绕声道延迟不对称被抹平** — surround 原来把左右声道都送进两条延迟支路再全部混回
  左右输出，每声道得到两个回声且失去声道间延迟差；现在左声道仅走 25 ms、右声道仅走
  45 ms 的独立支路。
- **关闭效果继电器后重开回放旧尾音** — 继电器关闭时 `Chain::process` 跳过效果总线，混响/
  延迟状态被冻结，重新启用时回放关闭前的音频；继电器从开启切到关闭时会清空效果总线状态。
- **自定义预设套用后丢失身份** — `PresetStore::apply` 把显示名字写进 `EqSettings.preset`，
  而 UI 与分享码按 `custom_<id>` 识别当前自定义预设，导致预设 chip 不高亮、同名内置预设被
  误高亮；现在保存稳定 ID，提示与 eq.json 镜像也使用正确名称/标识。
- **空分享码载荷 `Q===` 被误报为 JSON 错误** — LZString 解压空串返回 `Some("")`，
  `decode` 现在要求解压结果非空并返回 `分享码解压失败（数据损坏）`，与规范一致。
- **NaN 滑杆值绕过钳制并毒化 DSP** — core 的 `EffectsSettings::set`、`quantise_gain`/
  `quantise_q` 以及 dsp 的 `dynamic_enhance_params` / `multiband_params` /
  `loudness_maximizer_params` / `widener_matrix` 遇到 NaN/Infinity 会传播非有限值；
  非有限输入现在分别回落 0 dB/Q 默认/0 档位，效果总线保持有限输出。
- **无效 UTF-8 预设文件未备份就被覆盖** — `PresetStore::load` 只在 JSON 解析失败时备份，
  读取到非 UTF-8 字节时直接当空 store，下一次保存会覆盖原文件且没有 `.bak`；现在所有
  非 NotFound 的读取失败都会先备份为 `eq-presets.json.bak`。

## [0.1.0] - 2026-12-18

First public release: milestones M0–M5 are complete.

### Added

- **Playback** — local library and Kugou online playback via `cpal` and `symphonia`
  (mp3, flac, ogg/vorbis, wav, m4a/mp4/aac, alac), gapless transitions, equal-power
  crossfade, seek, 0.1–5x speed, four repeat modes (off / all / one / shuffle) with shuffle
  history, ReplayGain-style loudness normalization (pre-gain plus track/album gain tags) and
  output device selection.
- **Progressive online playback** — mp3/flac/ogg/wav start playing from the growing cache
  file once 384 KiB have arrived; m4a/mp4/aac still download in full because their index sits
  at the end (`MOREMUSIC_NO_STREAMING=1` disables progressive playback).
- **31-band equalizer** — MoeKoe plugin parity: 31 peaking bands (20 Hz–20 kHz, ±6 dB,
  Q 0.1–18), stereo / left / right / independent / mid-side channel modes, linear-phase mode,
  dynamic EQ, 23 effect sliders (21 audible plus output gain and stereo balance), 35 presets,
  custom presets, MEQ share codes and the plugin's 21-key EQ JSON import/export.
- **Master chain** — DC high-pass → 31-band EQ → dynamic EQ → effects bus → loudness
  maximizer → master limiter → 4x true-peak limiter → ceiling → pan → TPDF dither.
- **Library** — recursive scan with tag reading and cover extraction, incremental rescan,
  folder watching, SQLite FTS5 search (including CJK), albums / artists / playlists,
  favourites, ratings, history (1000 plays), prune-missing and backup/restore.
- **Lyrics** — LRC and KRC (word-level karaoke), sidecar or embedded, translation, offset,
  Simplified/Traditional conversion, and online Kugou lookup (rendition hash or
  artist + title + duration; KRC preferred; optional save alongside the file) with `r` to
  re-fetch.
- **Online** — Kugou search, albums, playlists, ranks, stream URL resolution with quality
  selection, and account playlists (云歌单) with public-original fallback for collected copies.
- **Account** — Kugou concept-version login via QR code or phone + SMS, DPAPI-protected
  credentials, profile/VIP display and token refresh.
- **TUI** — EchoMusic-style shell (sidebar, main content, three-row player bar), nine
  destinations on number keys, merged now-playing page with cover, lyrics and spectrum,
  keyboard and mouse input, sixel/kitty/iTerm2/halfblock cover art, EQ curve, themes and a
  configurable keymap.
- **CLI** — `--scan`, `--play-online`, `--fetch-lyric`, `--capture`, `--export-eq`,
  `--import-eq`, `--login-qr`, `--login-status`, `--whoami`, `--logout`, `--user-playlists`,
  `--playlist-songs`, `--list-devices`, `--selftest` and configuration overrides.
- **Tooling and docs** — GitHub Actions CI (fmt, clippy and tests on Windows and Linux),
  tag-triggered release workflow with prebuilt Windows/Linux binaries, changelog-driven
  release notes, and architecture, contract, parity, mouse and login documentation.

[Unreleased]: https://github.com/System1145141/MoreMusic/compare/v0.6.0...HEAD
[0.6.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.6.0
[0.5.1]: https://github.com/System1145141/MoreMusic/releases/tag/v0.5.1
[0.5.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.5.0
[0.4.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.4.0
[0.3.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.3.0
[0.2.1]: https://github.com/System1145141/MoreMusic/releases/tag/v0.2.1
[0.2.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.2.0
[0.1.0]: https://github.com/System1145141/MoreMusic/releases/tag/v0.1.0
