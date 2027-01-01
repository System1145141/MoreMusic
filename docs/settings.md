# Settings ↔ config consumers (no dead settings)

Checklist for v0.5.0 (updated from the v0.2.1 Phase 0 baseline). Rule: every row shown
in the Settings window is stored in `config.toml` and read by a live consumer; every
config key without a Settings row is either an alternate control or a documented
config-only option. The two v0.2.1 reserved fields are resolved: `library.indexEmbeddedLyrics`
is wired with a row again (M3-08), and `library.writeTags` was removed in favour of the
tag editor (old config files with `writeTags` only get the unknown-key warning).

- Rows are built in `crates/mm-ui/src/state.rs` (`build_section`), reset in
  `AppState::reset_section`, routed in `crates/mm-ui/src/keymap.rs` (`settings_action`),
  and persisted/live-applied in `crates/mm-app/src/app.rs` (`apply_setting`,
  `reapply_config`).
- Status legend: **wired** = the row edits config and reaches its consumer immediately or
  on the next scan/play; **partial** = wired with a documented limitation (milestone
  named); **hidden** = config field kept for compatibility, no row, no behaviour.

## 1. Settings screen rows (8 sections)

### 1.1 音频 (Audio)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `audio.device` | 输出设备 (Text) | `apply_setting` → `PlayerCommand::SetDevice`; startup `--device` /`restore_session`; "自动" maps to `None` | wired |
| `audio.sampleRate` | 采样率 (Choice) | `apply_setting` ("自动" → `None`) → `SetAudioSettings` → player stream reopen | wired |
| `audio.bufferMs` | 缓冲 (ms) | `apply_setting` (clamp 10–500) → `SetAudioSettings` → output stream reopen. For dropouts under CPU load, try 80 ms instead of the 40 ms default. Larger device buffers can delay playback controls. The player also [adjusts its internal queue](architecture.md#process-and-threads) after underruns without changing this setting. | wired |
| `audio.exclusive` | 独占模式 (Toggle) | `apply_setting` → `SetAudioSettings` → `OutputStream` reopen; `mm-audio/src/device.rs` on Windows tries `mm-platform::open_exclusive` (WASAPI exclusive, PCM 16/24/32-bit) and on Linux tries ALSA `hw:` exclusive (`mm-platform/src/alsa.rs`, packed 16/24.3/32 LE negotiation, busy EBUSY → `ExclusiveErrorKind::Busy`), falling back to shared CPAL with explicit warning (`ExclusiveError::fallback_warning`); status bar shows `设备 · 独占/共享`. macOS/other platforms stay shared-only | wired on Windows & Linux (Windows cross-checked `x86_64-pc-windows-gnu`; real hardware / Pulse-PipeWire hw grab pending hand-test); shared-only elsewhere |
| `audio.crossfadeMs` | 淡入淡出 (ms) | `apply_setting` clamps to the **upper bound 12 000 ms** (`.min(12_000)`; it is a maximum, not a minimum) → `SetAudioSettings` → queue-level crossfade | wired |
| `audio.gapless` | 无缝播放 (Toggle) | `apply_setting` → `SetAudioSettings` → gapless preload | wired |
| `audio.ditherOutput` | 输出抖动 (Toggle) | `apply_setting` → `SetAudioSettings` → DSP chain dither | wired |
| `audio.normalizationGain` | 音量归一 (dB) | `apply_setting` → `SetNormalization` + ReplayGain tag gain | wired |
| `audio.naturalTransition` | 自然衔接 (Toggle, **v0.5.0 M5-06**) | `apply_setting` → `SetAudioSettings` → `Player::set_audio_settings` → `transition_overlap_ms`/`mix_natural_frame` (energy-envelope guided overlap; repeat-one/stop-after-current take priority; no BPM analysis) | wired |
| `audio.naturalTransitionMs` | 自然衔接重叠 (ms, 0–12000) | `apply_setting` clamp 12 000 → `SetAudioSettings`; used when `naturalTransition` is on and `crossfadeMs` is 0 | wired |
| `audio.startFadeMs` | 起播淡入 (ms, 0–2000) | `apply_setting` → `SetAudioSettings` → shared callback `start_fade_ms` (`fade_frames_ms`, 0 = immediate) for new track/stream/replay | wired |
| `audio.pauseFadeMs` | 暂停淡变 (ms, 0–500) | `apply_setting` → `SetAudioSettings` → callback `pause_fade_ms` for pause/resume/stop (replaces built-in 12 ms default) | wired |
| `audio.autoNextOnStreamError` | 缓冲失败自动下一首 (Toggle, **v0.5.0 M5-07**) | `apply_setting` rebuilds `StreamRecovery` config + `SetAudioSettings`; `StreamRecovery::on_stall/on_refetch_result` choose `SkipNextTrack` vs `EnterError` after retries exhausted | wired |
| `spatial.enabled` | 空间音效 (IR 卷积) (Toggle, **v0.5.0 M5-09**) | `apply_setting` → `App::apply_spatial_to_player` → `PlayerCommand::ApplySpatial` → `DspAdapter::apply_spatial` → `Chain::set_spatial`; EQ 「空间音效」tab Enter also toggles it | wired |
| `spatial.wetPercent` | 空间干湿比 (%) | `apply_setting` clamp 0–100 → `ApplySpatial` → `Chain::set_spatial`; EQ tab h/l ±5% | wired |
| `spatial.selected` | 空间预置 (Choice 无 + names) | `apply_setting` resolves selected preset path → `ApplySpatial`; EQ tab j/k cycles it; missing selection falls back to 无 | wired |
| `spatial.import` | 导入 IR 文件 (Text) | `apply_setting` → `mm_dsp::import_spatial_preset(root)` validates WAV/IRS (≤8 s, mono/stereo/4ch), copies to `<root>/spatial-presets/` with collision suffix, appends to `spatial.presets` and selects it; invalid path/file toasts the error | action row (text) |
| `spatial.rename` | 重命名空间预置 (Text) | `apply_setting` → `mm_dsp::rename_spatial_preset` moves the IR file first; only on success does it replace the config entry and update `spatial.selected` (I/O failure keeps the old name/file) | action row (text) |
| `spatial.delete` | 删除当前空间预置 (Toggle→action) | `apply_setting` on true → `mm_dsp::delete_spatial_preset` removes the file first; a real I/O error leaves the config entry untouched; missing files are treated as already gone; success removes the entry and clears `selected` | action row (toggle) |
| `spatial.presets` | — (list managed by rows above) | persisted in `config.toml` `[spatial] presets`; reset audio section resets enabled/wet/selected but keeps user preset files/entries | wired (config storage) |
| `dsp.enabled` | 外部 DSP 引擎 (Toggle, **v0.5.0 M5-10**) | `apply_setting` → `App::apply_external_dsp`: `mm_dsp_host::resolve_provider_path` + `inspect_provider` validation (invalid → toast + auto-disable) → `PlayerCommand::SetExternalDsp` → `DspAdapter` loads `DspHost` and bypasses built-in main-chain EQ/effects while keeping limiter/true-peak/dither. FIX-08/09/13: providers whose ABI `flags` lack `FLAG_REPLACES_MAIN_CHAIN` are rejected (old host unloaded, built-in chain stays bit-exact); a `process` failure disables the provider, falls back to the built-in chain for that and later blocks, and emits `ExternalDspFailed{request_id}`; sample-rate changes reload the host library and resample the cached IR (missing cached IR disables spatial with `SpatialFailed`); failures are persisted as disabled | wired (Linux loader integration tested; Windows/macOS hand-test pending) |
| `dsp.provider` | DSP 插件 (Text) | `apply_setting` trims + resolves name/path inside `<root>/dsp-providers/` → same validation/load path; `--list-dsp-providers` / `--inspect-dsp` diagnose | wired |

### 1.2 播放 (Playback)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `playback.speed` | 播放速度 (Number 0.1–5.0, step 0.05) | `apply_setting` clamp 0.1–5.0 → `SetSpeed` → `Player::set_speed` → `Source`/`TempoStretcher` (WSOLA 0.5–2.0×, phase vocoder outside, 1.0× bypass); hint 不变调变速（0.1–5.0×；1.0× 原样输出；暂停/恢复/停止内置 12ms 平滑淡入淡出） | wired — pitch-preserving (M3-01); speed survives seek/reopen/pause/resume |
| `playback.repeat` | 循环模式 (Choice off/all/one/shuffle) | `apply_setting` → `SetRepeat`; `r` key cycle | wired |
| `playback.shuffle` | 随机播放 (Toggle) | `apply_setting` → `SetShuffle`; `s` key | wired |
| `playback.resumeOnStart` | 启动时继续 (Toggle) | `restore_plan` / `resume_session` (restore queue) | wired |
| `playback.rememberPosition` | 记住进度 (Toggle) | `restore_plan` / `resume_session` (position) | wired |
| `playback.stopAfterQueue` | 队列结束停止 (Toggle) | `apply_setting` / `Action::ToggleStopAfterQueue`: engine-level `SetStopAfterQueue` (`Queue::stop_after_queue`); playback stops at the end of the current pass in every repeat mode without rewriting the repeat setting (Repeat-One stops after the current track, shuffle stops at the end of the shuffled pass, linear stops at the last entry); manual next/prev still wraps; status-bar marker | wired (PART-01 engine stop) |
| `playback.sleepTimerMin` | 定时停止 (分) | `settings_action` → `Action::SetSleepTimer` → `AppState::sleep_deadline_ms`; `enforce_sleep_timer` pauses at deadline; `player_bar`/`status_bar` label; non-zero value is re-armed on startup and `reapply_config` clears the deadline when a reset zeroes it | wired |
| `playback.sleepStopAfterCurrent` | 本首结束后停止 (Toggle, **added in v0.2.1**) | `settings_action` → `apply_setting` → `PlayerCommand::SetStopAfterCurrent`; `Player::check_end` ends the queue after the current track in every repeat mode (preload/crossfade cancelled); `PlayerEvent::Eof` clears the one-shot, toasts 已在曲末停止, saves config; status-bar marker | wired |

### 1.3 音乐库 (Library)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `library.roots` | 音乐目录 (Text, `;`-separated) | `apply_setting` → `sync_library` + `sync_watch`; `AddLibraryRoot` dialog (`R`/Home); CLI `--scan [DIR...]` | wired |
| `library.watch` | 监视目录 (Toggle) | `apply_setting` → `sync_library` + `sync_watch` (restarts `notify` watcher) | wired |
| `library.scanOnStart` | 启动时扫描 (Toggle) | `restore_session` → `library.scan(roots)` | wired |
| `library.followSymlinks` | 跟随符号链接 (Toggle) | `sync_library` → scanner / watcher settings | wired |
| `library.ignoreHidden` | 忽略隐藏文件 (Toggle) | `sync_library` → scanner / watcher settings | wired |
| `library.extensions` | 扫描扩展名 (Text) | `parse_extensions_checked` (lowercase, strip dot, whitespace/,/; split, dedupe, rejected undecodable tokens → toast/log notice, empty accepted list → decodable defaults) → `sync_library` + `sync_watch` → scanner/watch (`normalised_extensions` also filters old configs' ape/dsf/wv/opus). Legacy indexed rows in unsupported formats keep their DB entries but are marked `⚠` in the library list, filterable with `x` (tracks tab); `X` opens the confirm dialog to remove them from the index only (`Library::remove_unsupported_from_index`, files on disk untouched); a one-time startup toast points at them | wired — single source `mm_core::formats::DECODABLE_EXTENSIONS` = mp3/flac/m4a/aac/ogg/wav/aiff (`docs/formats.md`) |
| `library.minDurationSecs` | 最短时长 (秒) | `sync_library` → scanner min-duration filter | wired |
| `library.pruneMissing` | 扫描后清理缺失曲目 (Toggle) | `keymap` mirrors state snapshot; `sync_library` → scanner prune (virtual CUE rows survive while image + `.cue` exist; image/`.cue` existence drives pruning) | wired |
| `library.indexEmbeddedLyrics` | 索引内嵌歌词 (Toggle) | `apply_setting` → config + `sync_library`; scanner/watched ingest extract USLT/UNSYNCEDLYRICS into `track_lyrics` (schema v5) and backfill unchanged files; app `local_lyric_source` reads the cache first when on and reads the tag on demand when off; enabling queues `reindex_embedded_lyrics_async`; reset_section resets the row | wired (M3-08) |
| action.rescan | 立即扫描 (Action) | `Action::Rescan` → scan or first-run add-folder dialog | action row |
| action.backupExport | 导出备份 (Action) | `LibraryAction::ExportBackup` → `Library::export_backup_with(&config)` writes schemaVersion 2 `<config-dir>/backups/moremusic-backup-*.json`: scrubbed settings (no session.json/cookie/proxy/audio device), `libraryRoots`, playlists, favourites, history, ratings; no index/cover cache/EQ | action row (v2; v1 read-compatible) |
| action.backupImport | 恢复备份 (Action) | `DialogState::import_backup` → `LibraryAction::ImportBackup` → `import_backup_with` merges user data transactionally, returns settings/roots; app applies `import_settings` (secret/machine fields preserved), non-empty roots, `reapply_config` + `save_config`, toast counts. PART-12: backup schema v2 still excludes the library index, cover cache, EQ/effects, login/cookie/proxy/device; after restore the toast reminds which machine-local items (library index/cover cache/EQ/DSP/IR paths) must be rebuilt or reconfigured | action row (v2; v1 read-compatible) |

### 1.4 界面 (UI)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `ui.theme` | 主题 (Choice) | `apply_setting` → `AppState::set_theme`; `t` key, `--theme`, `SwitchTheme` | wired |
| `ui.tickMs` | 刷新间隔 (ms) | `AppState::tick_ms` → app loop poll timeout | wired |
| `ui.spectrum` | 频谱显示 (Toggle) | `apply_setting` → `state.show_spectrum` → spectrum widgets | wired |
| `ui.coverMode` | 封面渲染 (Choice: auto/halfblocks/sixel/kitty/iterm2 via `COVER_MODES`) | `settings_action` → `AppState::apply_cover_mode` → image picker protocol; config round-trip tested for every mode | wired |
| `ui.showHints` | 显示快捷键 (Toggle) | `apply_setting` → `state.show_hints` → footer/status hints | wired |
| `ui.sidebar` | 显示侧栏 (Toggle) | `apply_setting` → `state.show_sidebar` → shell layout | wired |
| `ui.scrollLines` | 滚动行数 (Number) | `mouse.rs` wheel handler reads `config.ui.scroll_lines` | wired |
| `ui.restoreScreen` | 恢复上次界面 (Toggle) | `restore_plan` (saved screen) | wired |
| `ui.eqCurve` | EQ 曲线叠加 (Toggle) | `apply_setting` → `state.eq_curve` → spectrum/EQ widgets | wired |
| `ui.startScreen` | 启动界面 (Choice: full-page screens + `nowplaying`; tools excluded by `start_screen_choices`) | `restore_plan` fallback when no screen is restored (unknown/tool keys still sanitize to Home) | wired |
| `ui.sort` | 默认排序 (Choice over `SortKey::ALL`, **added in v0.2.1**) | `settings_action` + `apply_setting` → `config.ui.sort`, `state.library.sort`, `reload_library`; `App::query`/`local_search` use it; `apply_config` syncs startup/reset; `o` cycles temporarily; `modified` compares file mtime (fallback `added_at` for missing files) matching the DB query | wired |
| `ui.mouse` | 鼠标操作 (Toggle, **added in v0.2.1**) | `apply_setting` → `term::set_mouse_capture` live toggle; `reapply_config` re-applies it after Reset/ResetSection; startup `TermGuard::enter(config.ui.mouse)`; `--no-mouse` override | wired |

### 1.5 歌词 (Lyrics)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `lyrics.offsetMs` | 歌词偏移 (ms) | `settings_action` + `apply_setting` → `apply_lyrics_settings` re-derives view | wired |
| `lyrics.script` | 歌词字形 (Choice original/simplified/traditional/traditionalvariants/traditionaltw/traditionalhk) | `apply_setting` → `parse_script` → `apply_lyrics_settings` re-derives from untouched source via OpenCC 6 profiles (原文/简体/繁体/异体繁体/台湾正体/香港正体) | wired (v0.5.0 M5-02 OpenCC) |
| `lyrics.showTranslation` | 显示翻译 (Toggle) | `apply_setting` → `state.show_translation`; `t` key on lyrics page | wired |
| `lyrics.showRomanization` | 显示音译 (Toggle, **v0.5.0 M5-01**) | `apply_setting` → `state.show_romanization`; lyrics pane (incl. merged now-playing) and legacy player karaoke render `LyricLine.romanization` rows when present | wired |
| `lyrics.filterRegex` | 歌词过滤正则 (Text, **v0.5.0 M5-04**) | `apply_setting` validates with `mm_lyrics::compile_filter_regex` (empty = off, ≤256 chars, invalid rejected with toast + old kept) → `apply_lyrics_settings` → `lyric_view` applies `filter_lyrics` | wired |
| `lyrics.theme` | 歌词配色 (Choice theme/high-contrast/warm/mono, **v0.5.0 M5-05**) | `apply_setting` → `config.lyrics.theme`; `screens/lyrics.rs` `LyricPalette::for_key` colours active/cursor/inactive/translation/romanization rows | wired |
| `lyrics.karaoke` | 逐字高亮 (Toggle) | lyrics/player screens read `config.lyrics.karaoke` | wired |
| `lyrics.preferEmbedded` | 优先内嵌歌词 (Toggle) | `mm_lyrics::find_lyrics` selection order | wired |
| `lyrics.scanSidecar` | 扫描同目录歌词 (Toggle) | `mm_lyrics::find_lyrics` sidecar lookup | wired |
| `lyrics.fetchOnline` | 在线获取歌词 (Toggle) | `maybe_fetch_online_lyrics` / `refresh_lyrics` gate | wired |
| `lyrics.saveOnline` | 回写歌词文件 (Toggle) | online lyric write-behind next to audio file (never overwrite) | wired |

### 1.6 在线服务 (Provider)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `provider.enabled` | 启用在线音乐 (Toggle) | `sync_provider` rebuilds/drops provider, login client and stream cache | wired |
| `provider.quality` | 音质 (Choice) | `parse_quality` in `play_remote` / provider request | wired |
| `provider.pageSize` | 每页数量 (Number) | `CategorySearchRequest.page_size` in `provider_search` (single-song search uses the same value) | wired |
| `provider.timeoutSecs` | 超时 (秒) | `sync_provider` → `KugouClient` HTTP timeout + `StreamCache::with_provider` | wired |
| `provider.streamCacheSecs` | 流缓存 (秒) | `sync_provider` → provider URL cache window | wired |
| `provider.cookie` | Cookie (Text) | `sync_provider` rebuilds provider/login/cache with the header | wired |
| `provider.proxy` | 代理 (Text) | `sync_provider` rebuilds HTTP agents (provider, login, download cache) with proxy | wired |

### 1.7 快捷键 (Keys)

Every rebindable action id (`DEFAULT_BINDINGS` in `crates/mm-ui/src/keymap.rs`) is a
`SettingsKey::Key(id)` row; `apply_setting` inserts `config.keys[id]`, rebuilds
`Keymap::from_config` and updates the Help/Home labels. Status: wired. PART-02: the Keys
section renders the full `DEFAULT_BINDINGS` set with each action's effective binding
(override or default) and a `全局 · 默认 X` hint; editing a row writes the override,
leaving it empty removes the override (restores default), `reset_section(Keys)` clears
all overrides; invalid chords and same-context conflicts are rejected with a toast
naming the conflicting action; read-only info rows reject edits.

## 2. Alternate control (consumed, deliberately no Settings row)

| Config key | Control | Consumer | Status |
| --- | --- | --- | --- |
| `audio.volume` | `+`/`-` keys, player-bar volume drag; saved in config/session; Settings shows a read-only `audio.volume` info row (PART-11) | `on_player_command(SetVolume)` updates config + `PlayerCommand::SetVolume`; `restore_session` restores | wired (read-only row, not editable in Settings) |
| per-track lyric offset & manual choice | Lyrics/NowPlaying: `,`/`.` nudge ±100 ms, `0` reset; modal `s` search/apply, `Ctrl+R` restore auto; `Shift+C` resume detail bucket | `Action::LyricsTrackOffset` → `LibraryHandle::{set,clear}_track_lyric_offset` kv `lyrics:offset:` + `apply_lyrics_settings`; `ProviderAction::{SearchLyrics,PreviewLyrics,ApplyLyricChoice,RestoreAutoLyrics}` → provider + kv `lyrics:choice:`; `ProviderAction::ResumeBucket` → `play_remote_queue`/`PlayQueue` + seek | wired (v0.5.0 M5-03/M5-04/M5-08) |
| lyric copy/export & EQ spatial tab | Lyrics/NowPlaying `y`/`Y` copy (OSC52, file fallback), `e` export `.lrc`/`.txt`; EQ 「空间音效」tab Enter/j/k/h/l | `ProviderAction::CopyText` → `App::copy_text`; `Action::ExportLyrics` → `write_lyrics_exports`; `eq_spatial_key` → `SettingsEdit::Set(SpatialEnabled/SpatialPreset/SpatialWetPercent)` | wired (v0.5.0 M5-05/M5-09) |

## 3. Config-only / internal (documented, no Settings row by design)

| Config key | Where set | Consumer | Status |
| --- | --- | --- | --- |
| `provider.platform` | `config.toml` (advanced; default `lite` concept app); Settings shows a read-only `provider.platform` info row (PART-11) | `KugouClient::new` → `appid`/`clientver`/`pid`/`page_id`/signing salt | wired, config-only (read-only row) |
| `provider.mvOpener` | `config.toml` (optional string; e.g. "mpv --fs {url}" or "firefox") | `open_url` → `spawn_external_opener` for MV web links; `{url}` is replaced when present, otherwise the URL is appended; templates are tokenized without a shell (quotes/backslash escapes), only http/https URLs are accepted; empty uses `xdg-open` (Linux) / `open` (macOS) / `rundll32.exe url.dll,FileProtocolHandler <url>` (Windows); failures fall back to copying the link | wired, config-only |
| `keys.*` | `config.toml` `[keys]` or Settings 快捷键 section | `Keymap::from_config` | wired (rows exist in Keys section) |
| ~~`session.*`~~ | removed in v0.7.0 (`Config::session` deleted; sessions always use `session.json`); any legacy `[session]` section in an old `config.toml` is ignored by serde | session.json (`session.rs`) | removed |
| `eq_preset` | `persist_eq` | EQ preset identity mirror of `eq.json` | internal state |

## 4. Removed legacy key (v0.3.0)

| Config key | Default | UI | Reality |
| --- | --- | --- | --- |
| `library.writeTags` | (removed) | no row | Replaced by the single-file tag editor modal (`E` → `Library::edit_track_tags`, M3-05). Old `config.toml` files carrying `writeTags` load fine; the key is reported by `Config::unknown_keys` and ignored. |

`library.indexEmbeddedLyrics` is no longer hidden: its Settings row is back and
`reset_section(Library)` resets it to the default (`true`).

## 5. Known limitations tracked elsewhere (v0.3.0)

- `audio.exclusive` is real WASAPI exclusive on Windows only (cross-checked, not
  hardware-verified); Linux ALSA exclusive is v0.6.0, other platforms stay shared.
- `library.extensions` accepts only `mm_core::formats::DECODABLE_EXTENSIONS`;
  APE/DSF/WV/Opus tokens from old configs are ignored with a warning.
- Backup v2 still excludes the library index, cover cache and EQ state; restored
  settings keep the current session/cookie/proxy/audio device/roots-if-empty.
- CUE virtual tracks cannot be tag-edited (edit the image or the `.cue` sheet);
  `PREGAP`/`INDEX 00` exact pre-gap silence is played by `mm-audio` before INDEX 01
  since v0.7.0 (PART-03, schema v8 `segment_pregap_ms`); non-UTF-8 cue text tries GB18030/Shift-JIS
  and falls back to lossy UTF-8 with a scan warning.
- Tag editing is single-file only (no batch), MP3/FLAC/M4A/OGG, PNG/JPEG covers
  ≤8 MB / ≤8192 px.

See `docs/parity.md` ("Known deviations") for the full docs-vs-code list.

## 6. Guard tests

- `mm-ui/src/state.rs`: `settings_rows_cover_previously_unwired_controls` (new rows,
  hidden indexEmbeddedLyrics, exclusive/speed hints, choice options),
  `speed_setting_cycles_within_engine_bounds`, `parse_extensions_normalises_and_falls_back`,
  `reset_section_only_touches_the_rows_it_owns`, `start_screen_choices_are_restorable_pages_only`,
  `modified_sort_uses_file_mtime`.
- `mm-ui/src/keymap.rs`: `cover_mode_setting_reaches_the_state` (all five modes),
  `sleep_stop_after_current_row_toggles_config`, `sort_row_cycles_options_and_applies_to_the_library`.
- `mm-ui/src/screens/settings.rs`: `focused_row_hint_is_drawn_in_the_settings_pane`,
  `every_cover_mode_renders_the_settings_screen`.
- `mm-ui/src/widgets/status_bar.rs`: `status_bar_shows_sleep_timer_and_stop_after_queue`
  (also asserts the stop-after-current marker).
- `mm-core/src/config.rs`: `speed_bounds_roundtrip_through_toml`,
  `every_cover_mode_roundtrips_through_toml`.
- `mm-audio/src/player.rs`: `stop_after_current_cancels_preload_and_stops_at_track_end`,
  `stop_after_current_can_be_toggled_off_again`; v0.3.0 fade gate/FadeEnvelope tests,
  `decode::tests::cue_segment_reads_only_its_window_and_seeks_relative`.
- `mm-audio/src/tempo.rs`: 9 pitch-preserving stretch tests; `mm-platform` pure-logic
  tests + `device::tests` exclusive/fallback decisions.
- `mm-library`: `tags::tests` + `tests/tags_it.rs`, `cue::tests` + `tests/cue_it.rs` +
  `tests/cue_library_it.rs`, `playlist_import::tests` + `tests/playlist_import_it.rs`,
  `lyrics_index::tests`, `tests/backup_it.rs`, schema v4→v6 migration tests.
- `mm-ui`: `widgets::tag_editor::tests`, `keymap::tests::tag_editor_*`,
  `playlists_i_opens_import_dialog_and_confirm_emits_the_path`,
  `mouse::tests::tag_editor_mouse_selects_rows_and_clicks_save_or_cancel`,
  `state::tests::settings_rows_cover_previously_unwired_controls` (new copy, embedded
  lyrics row, extensions rejection).

## v0.6.0 新增设置行与配置键（M6-05…M6-09）

| Config key | 位置 / 控件 | 消费者 | 状态 |
| --- | --- | --- | --- |
| `integration.smtc` | 音频 · Windows SMTC 媒体控制 (Toggle) | `App::apply_setting` → `sync_media_sessions` 启停 `mm_platform::SmtcSession`（非 Windows 为无操作） | wired（Windows 行为需真机验证） |
| `integration.mpris` | 音频 · Linux MPRIS 媒体控制 (Toggle) | `App::apply_setting` → `sync_media_sessions` 启停 `mm_platform::MprisSession`（非 Linux 或无 D-Bus 会话返回 `Ok(None)` 静默降级） | wired（无 D-Bus 环境降级已测） |
| `cast.muteLocal` | 音频 · 投放时本机静音 (Toggle) | `App` 投放连接时 `player.set_muted(true)`（先保存 `cast_prev_muted`），断开/退出时恢复原静音状态 | wired（局域网设备手测待补） |
| `cast.rememberDevice` | 音频 · 记忆上次投放设备 (Toggle) | `App` 连接成功后写入 `cast.lastDeviceId` / `cast.lastDeviceName` | wired |
| `cast.defaultVolume` | 音频 · 投放默认音量 (Number 0–100, step 5) | `App` 连接投放器时经 RenderingControl `SetVolume` 推送；`CastAction::SetVolume` 同步更新 | wired |
| `cast.discoverTimeoutSecs` | 音频 · 投放设备搜索超时秒 (Number 1–15, step 1) | `App` 后台调用 `cast::discover(Duration::from_secs(...), 32)` 的 SSDP 超时 | wired |
| —（动作行） | 音频 · 扫描并选择投放设备 / 断开当前投放 (`Key("action.castScan")` / `Key("action.castDisconnect")`) | `settings_action_row` → `Action::Cast(OpenPicker)` / `CastAction::Disconnect` | action row |
| `integration.updateCheckOnStart` | 关于 · 启动时自动检查更新 (Toggle) | `App::new` 记录标记，首帧后后台调用 `update::check_latest`（失败只提示不阻断启动；不下载/替换二进制） | wired |
| —（动作行） | 关于 · 检查更新 (`Key("action.checkUpdate")`) | `settings_action_row` → `Action::CheckUpdate` → 后台查询 GitHub `releases/latest`，结果弹窗展示版本与更新日志，支持打开 Release 页（OSC52 复制回退沿用既有 opener） | action row |

配置备份恢复（`config_export.rs`）：`cast.defaultVolume` 限幅 0–100，`cast.discoverTimeoutSecs` 限幅
1–15；`cast.lastDeviceId` / `cast.lastDeviceName` 属本机局域网设备状态，导出时清除、导入时保留本机原值。
