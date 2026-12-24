# Settings ↔ config consumers (no dead settings)

Checklist for v0.3.0 (updated from the v0.2.1 Phase 0 baseline). Rule: every row shown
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
| `audio.bufferMs` | 缓冲 (ms) | `apply_setting` (clamp 10–500) → `SetAudioSettings` | wired |
| `audio.exclusive` | 独占模式 (Toggle) | `apply_setting` → `SetAudioSettings` → `OutputStream` reopen; on Windows `mm-audio/src/device.rs` tries `mm-platform::open_exclusive` (WASAPI exclusive, PCM 16/24/32-bit negotiation) and falls back to shared with an explicit warning (`ExclusiveError::fallback_warning`); status bar shows `设备 · 独占/共享` (player `Device` label). Non-Windows hint states current platform is shared-only (Windows WASAPI exclusive, Linux ALSA planned v0.6.0) | wired on Windows (cross-checked `x86_64-pc-windows-gnu`, not verified on real hardware); shared-only else |
| `audio.crossfadeMs` | 淡入淡出 (ms) | `apply_setting` (min 12 000) → `SetAudioSettings` → queue-level crossfade | wired |
| `audio.gapless` | 无缝播放 (Toggle) | `apply_setting` → `SetAudioSettings` → gapless preload | wired |
| `audio.ditherOutput` | 输出抖动 (Toggle) | `apply_setting` → `SetAudioSettings` → DSP chain dither | wired |
| `audio.normalizationGain` | 音量归一 (dB) | `apply_setting` → `SetNormalization` + ReplayGain tag gain | wired |

### 1.2 播放 (Playback)

| Config key | Row | Consumer | Status |
| --- | --- | --- | --- |
| `playback.speed` | 播放速度 (Number 0.1–5.0, step 0.05) | `apply_setting` clamp 0.1–5.0 → `SetSpeed` → `Player::set_speed` → `Source`/`TempoStretcher` (WSOLA 0.5–2.0×, phase vocoder outside, 1.0× bypass); hint 不变调变速（0.1–5.0×；1.0× 原样输出；暂停/恢复/停止内置 12ms 平滑淡入淡出） | wired — pitch-preserving (M3-01); speed survives seek/reopen/pause/resume |
| `playback.repeat` | 循环模式 (Choice off/all/one/shuffle) | `apply_setting` → `SetRepeat`; `r` key cycle | wired |
| `playback.shuffle` | 随机播放 (Toggle) | `apply_setting` → `SetShuffle`; `s` key | wired |
| `playback.resumeOnStart` | 启动时继续 (Toggle) | `restore_plan` / `resume_session` (restore queue) | wired |
| `playback.rememberPosition` | 记住进度 (Toggle) | `restore_plan` / `resume_session` (position) | wired |
| `playback.stopAfterQueue` | 队列结束停止 (Toggle) | `apply_setting` / `Action::ToggleStopAfterQueue`: switches repeat to Off and shows the status-bar marker; the Settings Repeat row and the `r`/player-bar repeat paths both keep the two mutually exclusive; natural EOF ends playback | wired (semantics: repeat-off guard + indicator, not a separate engine stop) |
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
| `library.extensions` | 扫描扩展名 (Text) | `parse_extensions_checked` (lowercase, strip dot, whitespace/,/; split, dedupe, rejected undecodable tokens → toast/log notice, empty accepted list → decodable defaults) → `sync_library` + `sync_watch` → scanner/watch (`normalised_extensions` also filters old configs' ape/dsf/wv/opus) | wired — single source `mm_core::formats::DECODABLE_EXTENSIONS` = mp3/flac/m4a/aac/ogg/wav/aiff (`docs/formats.md`) |
| `library.minDurationSecs` | 最短时长 (秒) | `sync_library` → scanner min-duration filter | wired |
| `library.pruneMissing` | 扫描后清理缺失曲目 (Toggle) | `keymap` mirrors state snapshot; `sync_library` → scanner prune (virtual CUE rows survive while image + `.cue` exist; image/`.cue` existence drives pruning) | wired |
| `library.indexEmbeddedLyrics` | 索引内嵌歌词 (Toggle) | `apply_setting` → config + `sync_library`; scanner/watched ingest extract USLT/UNSYNCEDLYRICS into `track_lyrics` (schema v5) and backfill unchanged files; app `local_lyric_source` reads the cache first when on and reads the tag on demand when off; enabling queues `reindex_embedded_lyrics_async`; reset_section resets the row | wired (M3-08) |
| action.rescan | 立即扫描 (Action) | `Action::Rescan` → scan or first-run add-folder dialog | action row |
| action.backupExport | 导出备份 (Action) | `LibraryAction::ExportBackup` → `Library::export_backup_with(&config)` writes schemaVersion 2 `<config-dir>/backups/moremusic-backup-*.json`: scrubbed settings (no session/cookie/proxy/audio device), `libraryRoots`, playlists, favourites, history, ratings; no index/cover cache/EQ | action row (v2; v1 read-compatible) |
| action.backupImport | 恢复备份 (Action) | `DialogState::import_backup` → `LibraryAction::ImportBackup` → `import_backup_with` merges user data transactionally, returns settings/roots; app applies `import_settings` (secret/machine fields preserved), non-empty roots, `reapply_config` + `save_config`, toast counts | action row |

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
| `lyrics.script` | 歌词字形 (Choice original/simplified/traditional) | `apply_setting` → `apply_lyrics_settings` re-derives from untouched source | wired (3 variants; OpenCC 5-tier conversion is v0.5.0 M5-02) |
| `lyrics.showTranslation` | 显示翻译 (Toggle) | `apply_setting` → `state.show_translation`; `t` key on lyrics page | wired |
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
`Keymap::from_config` and updates the Help/Home labels. Status: wired. Limitation: the
Keys section renders the overrides currently present in `config.keys`; to rebind a
default that has no override yet, add it under `[keys]` in `config.toml` first (then it
appears as an editable row).

## 2. Alternate control (consumed, deliberately no Settings row)

| Config key | Control | Consumer | Status |
| --- | --- | --- | --- |
| `audio.volume` | `+`/`-` keys, player-bar volume drag; saved in config/session | `on_player_command(SetVolume)` updates config + `PlayerCommand::SetVolume`; `restore_session` restores | wired (not duplicated as a Settings row) |

## 3. Config-only / internal (documented, no Settings row by design)

| Config key | Where set | Consumer | Status |
| --- | --- | --- | --- |
| `provider.platform` | `config.toml` (advanced; default `lite` concept app) | `KugouClient::new` → `appid`/`clientver`/`pid`/`page_id`/signing salt | wired, config-only |
| `provider.mvOpener` | `config.toml` (optional string; e.g. "mpv --fs {url}" or "firefox") | `open_url` → `spawn_external_opener` for MV web links; `{url}` is replaced when present, otherwise the URL is appended; empty uses xdg-open (Linux) / open (macOS) / cmd start (Windows) | wired, config-only |
| `keys.*` | `config.toml` `[keys]` or Settings 快捷键 section | `Keymap::from_config` | wired (rows exist in Keys section) |
| `session.*` | legacy config placeholder (kept for `config.toml` schema compatibility) | nothing reads it; real sessions are saved/restored through `session.json` (`session.rs`, `persist_session` / `resume_session`) | legacy placeholder (unused) |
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
  `PREGAP` is recorded but not played as extra silence; non-UTF-8 cue text is lossy.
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
