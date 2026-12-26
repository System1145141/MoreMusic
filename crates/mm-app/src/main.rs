//! moremusic - a terminal music player with a 31-band parametric equalizer.
#![forbid(unsafe_code)]

mod app;
pub(crate) mod cast;
mod cli;
mod external;
mod fm;
mod ipc;
mod logging;
mod login;
mod resume_buckets;
mod session;
mod stream_cache;
mod stream_recovery;
mod term;
mod tz;
pub(crate) mod update;
mod v060_pure;
mod view_map;

use std::process::ExitCode;

use mm_core::{AppPaths, Config};

fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("moremusic: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> anyhow::Result<ExitCode> {
    let cli = match cli::parse(std::env::args().skip(1)) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("moremusic: {e}");
            return Ok(ExitCode::from(2));
        }
    };

    if cli.help {
        print!("{}", cli::HELP);
        return Ok(ExitCode::SUCCESS);
    }
    if cli.version {
        println!("moremusic {}", env!("CARGO_PKG_VERSION"));
        return Ok(ExitCode::SUCCESS);
    }

    let paths = match &cli.config_dir {
        Some(dir) => AppPaths::at(dir),
        None => AppPaths::discover(),
    };
    paths.ensure()?;
    if let Err(err) = logging::init(&paths.logs_dir(), cli.log_level.as_deref()) {
        eprintln!("warning: cannot open log file: {err}");
    }
    let (mut config, cfg_err) = Config::load_or_default(&paths);
    if let Some(e) = cfg_err {
        eprintln!("warning: {e}; using defaults");
    }
    session::apply_overrides(&mut config, &cli);

    if cli.check_update {
        let result = update::check_latest(
            env!("CARGO_PKG_VERSION"),
            config.provider.proxy.as_deref(),
            config.provider.timeout_secs,
        );
        match &result {
            Ok(status) => println!("{}", update::format_update_message(status)),
            Err(err) => eprintln!("检查更新失败：{err}"),
        }
        return Ok(ExitCode::from(update::exit_code_u8(&result)));
    }

    if cli.selftest {
        return selftest(&paths, &config, &cli);
    }
    if let Some(file) = &cli.export_eq {
        let eq = match paths.eq_file().exists() {
            true => session::load_eq(&paths.eq_file())?,
            false => mm_core::EqSettings::default(),
        };
        session::save_eq(file, &eq)?;
        println!("exported EQ settings to {}", file.display());
        return Ok(ExitCode::SUCCESS);
    }
    if let Some(file) = &cli.import_eq {
        let eq = session::load_eq(file)?;
        session::save_eq(&paths.eq_file(), &eq)?;
        println!("imported EQ settings from {}", file.display());
        return Ok(ExitCode::SUCCESS);
    }

    if cli.list_dsp_providers {
        return list_dsp_providers(&paths, &config);
    }
    if let Some(target) = &cli.inspect_dsp {
        return inspect_dsp(&paths, &config, target);
    }

    if cli.list_devices {
        let default = mm_audio::device::default_device_name();
        for device in mm_audio::device::list_output_devices() {
            let mark = if Some(&device.name) == default.as_ref() {
                "*"
            } else {
                " "
            };
            println!("{mark} {}", device.name);
        }
        return Ok(ExitCode::SUCCESS);
    }

    if cli.scan {
        return scan_only(&paths, &config, &cli);
    }

    if !cli.import_playlists.is_empty() {
        return import_playlists_only(&paths, &config, &cli.import_playlists);
    }

    if !cli.export_playlists.is_empty() {
        return export_playlists_only(&paths, &config, &cli.export_playlists);
    }

    if cli.capture {
        return capture_only(&paths, &config, &cli);
    }

    if let Some(query) = cli.play_online.clone() {
        return play_online(&paths, &config, &cli, &query);
    }

    if let Some(query) = cli.fetch_lyric.clone() {
        return fetch_lyric_only(&paths, &config, &query);
    }

    if cli.logout {
        return logout_only(&paths);
    }
    if cli.user_playlists {
        return user_playlists_only(&paths, &config);
    }
    if let Some(selector) = cli.playlist_songs.clone() {
        return playlist_songs_only(&paths, &config, &selector);
    }
    if cli.login_status {
        return login_status(&paths, &config);
    }
    if cli.login_qr {
        return login_qr(&paths, &config);
    }

    app::run(cli)?;
    Ok(ExitCode::SUCCESS)
}

/// `--import-playlist FILE...`: import M3U/M3U8/PLS files as local playlists.
///
/// The headless counterpart of the 自建歌单 screen's `i` dialog. Every file is
/// processed even when an earlier one fails; the exit code is nonzero when at
/// least one import failed. Missing and duplicate entries are reported by the
/// library's summary line.
fn import_playlists_only(
    paths: &AppPaths,
    config: &Config,
    files: &[std::path::PathBuf],
) -> anyhow::Result<ExitCode> {
    let mut lib = mm_library::Library::open(paths)?;
    lib.set_settings(config.library.clone());
    let mut failed = 0usize;
    for file in files {
        match lib.import_playlist_file(file) {
            Ok(report) => println!("{}", report.summary()),
            Err(err) => {
                eprintln!("导入 {} 失败：{err}", file.display());
                failed += 1;
            }
        }
    }
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn export_playlists_only(
    paths: &AppPaths,
    config: &Config,
    items: &[(String, std::path::PathBuf)],
) -> anyhow::Result<ExitCode> {
    let mut lib = mm_library::Library::open(paths)?;
    lib.set_settings(config.library.clone());
    let mut failed = 0usize;
    for (selector, file) in items {
        let found = match lib.playlist_by_name(selector)? {
            Some(pl) => Some(pl),
            None => selector
                .parse::<i64>()
                .ok()
                .and_then(|id| lib.playlist(id).ok().flatten()),
        };
        let Some(pl) = found else {
            eprintln!("找不到歌单「{selector}」");
            failed += 1;
            continue;
        };
        match lib.export_playlist_file(pl.id, file, false) {
            Ok(report) => println!("{}", report.summary()),
            Err(err) => {
                eprintln!("导出歌单「{}」到 {} 失败：{err}", pl.name, file.display());
                failed += 1;
            }
        }
    }
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn logout_only(paths: &AppPaths) -> anyhow::Result<ExitCode> {
    let mut store = mm_core::AccountStore::load(paths)?;
    if let Some(uid) = store.current_userid() {
        store.remove(uid, false)?;
    }
    // Also remove the legacy v0.5 credential file so rolling back to v0.5.x
    // cannot silently sign the user back in after an explicit `--logout`.
    mm_core::AccountFile::clear(paths)?;
    println!("已退出当前账号并清除其已保存凭据");
    Ok(ExitCode::SUCCESS)
}

/// Print the signed-in account's playlists (云歌单) and exit.
///
/// This is the headless counterpart of the online screen's 我的歌单 tab: it
/// reads the stored login, asks the provider, and prints one line per playlist.
/// Whether the concept-version server accepts a refreshed token is still
/// unverified (see docs/login.md).
fn user_playlists_only(paths: &AppPaths, config: &Config) -> anyhow::Result<ExitCode> {
    use mm_core::MusicProvider as _;

    let Some(auth) = mm_core::AccountStore::load(paths)?.current_auth() else {
        println!("未登录");
        return Ok(ExitCode::SUCCESS);
    };
    let provider = mm_provider::kugou(&config.provider);
    provider.set_auth(Some(auth));
    match provider.user_playlists() {
        Ok(playlists) => {
            println!("账号歌单 {} 个", playlists.len());
            for (index, list) in playlists.iter().enumerate() {
                let creator = if list.creator.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", list.creator)
                };
                println!(
                    "{:>2}. {} · {} 曲{}",
                    index + 1,
                    list.name,
                    list.count,
                    creator
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("获取账号歌单失败：{err}");
            Ok(ExitCode::FAILURE)
        }
    }
}

/// Print the songs of one account playlist and exit.
///
/// `selector` is either the 1-based position printed by `--user-playlists` or a
/// provider playlist id. This is the headless counterpart of opening a row in
/// the online screen's 我的歌单 tab.
fn playlist_songs_only(
    paths: &AppPaths,
    config: &Config,
    selector: &str,
) -> anyhow::Result<ExitCode> {
    use mm_core::MusicProvider as _;

    let Some(auth) = mm_core::AccountStore::load(paths)?.current_auth() else {
        println!("未登录");
        return Ok(ExitCode::SUCCESS);
    };
    let provider = mm_provider::kugou(&config.provider);
    provider.set_auth(Some(auth));
    let selector = selector.trim();
    let id = match selector.parse::<usize>() {
        Ok(index) => match provider.user_playlists() {
            Ok(lists) if (1..=lists.len()).contains(&index) => lists[index - 1].id.clone(),
            Ok(lists) => {
                eprintln!(
                    "歌单序号 {index} 超出范围（共 {} 个）· 先运行 --user-playlists",
                    lists.len()
                );
                return Ok(ExitCode::FAILURE);
            }
            Err(err) => {
                eprintln!("获取账号歌单失败：{err}");
                return Ok(ExitCode::FAILURE);
            }
        },
        Err(_) => selector.to_string(),
    };
    match provider.playlist(&id) {
        Ok(detail) => {
            let creator = if detail.creator.is_empty() {
                String::new()
            } else {
                format!(" · {}", detail.creator)
            };
            println!("{}{} · {} 首", detail.name, creator, detail.tracks.len());
            for (index, track) in detail.tracks.iter().enumerate() {
                let mut meta = String::new();
                if !track.artist.is_empty() {
                    meta.push_str(" · ");
                    meta.push_str(&track.artist);
                }
                if track.duration_ms > 0 {
                    let secs = track.duration_ms / 1000;
                    meta.push_str(&format!(" · {:02}:{:02}", secs / 60, secs % 60));
                }
                println!("{:>2}. {}{meta}", index + 1, track.title);
            }
            Ok(ExitCode::SUCCESS)
        }
        Err(err) => {
            eprintln!("歌单歌曲加载失败：{err}");
            Ok(ExitCode::FAILURE)
        }
    }
}

fn login_status(paths: &AppPaths, config: &Config) -> anyhow::Result<ExitCode> {
    use mm_provider::auth::LoginClient;

    let Some(auth) = mm_core::AccountStore::load(paths)?.current_auth() else {
        println!("未登录");
        return Ok(ExitCode::SUCCESS);
    };
    println!("平台: {}", auth.platform.label());
    println!("用户: {}", auth.userid);
    println!("会员: {}", auth.vip_label());
    println!("令牌: {}", auth.token_hint());
    let client = LoginClient::new(&config.provider, auth.device.clone());
    match client.profile(&auth) {
        Ok(profile) => {
            println!(
                "昵称: {}",
                profile
                    .nickname
                    .clone()
                    .unwrap_or_else(|| "（未知）".into())
            );
            println!("在线会员: {}", if profile.vip { "是" } else { "否" });
        }
        Err(err) => eprintln!("warning: 读取在线资料失败：{err}"),
    }
    Ok(ExitCode::SUCCESS)
}

fn login_qr(paths: &AppPaths, config: &Config) -> anyhow::Result<ExitCode> {
    use mm_core::DeviceIdentity;
    use mm_provider::auth::{LoginClient, QrStatus};

    let device = DeviceIdentity::load_or_create(paths).unwrap_or_else(|err| {
        eprintln!("warning: {err}");
        DeviceIdentity::generate()
    });
    let client = LoginClient::new(&config.provider, device);
    let ticket = match client.qr_ticket() {
        Ok(ticket) => ticket,
        Err(err) => {
            eprintln!("获取二维码失败：{err}");
            return Ok(ExitCode::FAILURE);
        }
    };
    println!(
        "请用酷狗概念版 App 扫码登录（{} 秒内有效）",
        ticket.expires_in_secs
    );
    if let Some(view) = mm_ui::widgets::qr::build_qr(&ticket.url) {
        for line in mm_ui::widgets::qr::matrix_to_lines(&view.modules) {
            println!("{line}");
        }
    }
    println!("{}", ticket.url);
    // Bound the poll loop by the ticket TTL: a server that keeps answering
    // Waiting after expiry must not make the CLI hang forever.
    let deadline =
        std::time::Instant::now() + std::time::Duration::from_secs(ticket.expires_in_secs.max(1));
    let mut stage = "";
    loop {
        if std::time::Instant::now() >= deadline {
            eprintln!("二维码已过期，请重新运行 --login-qr");
            return Ok(ExitCode::FAILURE);
        }
        std::thread::sleep(std::time::Duration::from_millis(1_500));
        match client.qr_status(&ticket.key) {
            Ok(QrStatus::Waiting) => {
                if stage != "waiting" {
                    println!("等待扫码…");
                    stage = "waiting";
                }
            }
            Ok(QrStatus::Scanned) => {
                if stage != "scanned" {
                    println!("已扫码，请在手机上确认登录");
                    stage = "scanned";
                }
            }
            Ok(QrStatus::Confirmed(auth)) => {
                let mut store = mm_core::AccountStore::load(paths)?;
                store.save_account(auth.as_ref(), true)?;
                let name = client
                    .profile(auth.as_ref())
                    .ok()
                    .and_then(|profile| profile.nickname)
                    .or_else(|| auth.nickname.clone());
                println!(
                    "登录成功：{}（用户 {}）",
                    name.unwrap_or_else(|| "酷狗用户".into()),
                    auth.userid
                );
                println!("{}", auth.vip_label());
                return Ok(ExitCode::SUCCESS);
            }
            Ok(QrStatus::Expired) => {
                eprintln!("二维码已过期，请重新运行 --login-qr");
                return Ok(ExitCode::FAILURE);
            }
            Err(err) => {
                eprintln!("二维码状态查询失败：{err}");
                return Ok(ExitCode::FAILURE);
            }
        }
    }
}

fn play_online(
    paths: &AppPaths,
    config: &Config,
    cli: &cli::Cli,
    query: &str,
) -> anyhow::Result<ExitCode> {
    use mm_core::{AudioQuality, MusicProvider, PlayerEvent, SearchRequest, Track};

    let provider = mm_provider::kugou(&config.provider);
    // Use the stored account like the TUI does; otherwise a signed-in member
    // probing the command line was served the anonymous 128 kbps / trial tier.
    if let Some(auth) = mm_core::AccountStore::load(paths)?.current_auth() {
        provider.set_auth(Some(auth));
    }
    let request = SearchRequest {
        query: query.to_string(),
        page: 1,
        page_size: 5,
    };
    let bare_hash = query.len() == 32 && query.chars().all(|c| c.is_ascii_hexdigit());
    let remote = if bare_hash {
        mm_core::RemoteTrack {
            id: query.to_ascii_lowercase(),
            title: format!("hash {query}"),
            artist: String::new(),
            duration_ms: 0,
            ..Default::default()
        }
    } else {
        let page = provider.search(&request)?;
        let Some(remote) = page.items.first().cloned() else {
            eprintln!("no online results for {query}");
            return Ok(ExitCode::FAILURE);
        };
        println!(
            "found: {} — {} ({} ms, id {})",
            remote.title, remote.artist, remote.duration_ms, remote.id
        );
        remote
    };
    let mut stream = None;
    for quality in [
        AudioQuality::HiRes,
        AudioQuality::Lossless,
        AudioQuality::High,
        AudioQuality::Standard,
    ] {
        match provider.stream(&remote.id, quality) {
            Ok(info) => {
                println!(
                    "stream: requested {quality:?} · delivered {:?} {} kbps {} {}",
                    info.quality, info.bitrate_kbps, info.format, info.url
                );
                stream = Some(info);
                break;
            }
            Err(e) => println!("  {quality:?} unavailable: {e}"),
        }
    }
    let Some(info) = stream else {
        eprintln!("no playable stream for {}", remote.title);
        return Ok(ExitCode::FAILURE);
    };

    let cache = std::sync::Arc::new(stream_cache::StreamCache::with_provider(
        paths,
        &config.provider,
    ));
    let key = format!("{}-probe", remote.id);
    println!("mode: {}", probe_mode(&info));
    let started = std::time::Instant::now();
    let source = match probe_source(&cache, &key, &info) {
        Ok(source) => source,
        Err(e) => {
            eprintln!("{e}");
            return Ok(ExitCode::FAILURE);
        }
    };
    match source.progress.as_ref() {
        Some(progress) => println!(
            "streaming: {} bytes on disk after {} ms -> {}",
            progress.len(),
            source.ready_ms,
            source.path.display()
        ),
        None => println!(
            "cached: {} ({} bytes, whole file, {} ms)",
            source.path.display(),
            std::fs::metadata(&source.path)
                .map(|m| m.len())
                .unwrap_or(0),
            started.elapsed().as_millis()
        ),
    }

    let eq = session::load_eq_or_default(paths);
    // Same master chain the TUI runs, so the probe exercises the EQ, dynamics,
    // limiter and dither instead of a passthrough (and can expose the post-EQ
    // analyser for reference capture).
    let (player, events) = crate::app::spawn_player(paths.clone(), &config.audio, eq);
    let mut track = Track::local(source.path.clone());
    track.title = remote.title.clone();
    track.artist = remote.artist.clone();
    track.duration_ms = remote.duration_ms;
    match source.progress.as_ref() {
        // The `.part` file is still growing: hand the same progress slot to the
        // decoder so it waits for bytes instead of seeing an early end of stream.
        Some(progress) => {
            player.load_stream(track, std::sync::Arc::clone(progress), None);
        }
        None => {
            player.load(track);
        }
    }
    player.play();

    let seconds = cli.seconds.unwrap_or(8);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(u64::from(seconds));
    let mut spectra = 0u32;
    let mut last_pos = 0u64;
    let mut peak = 0f32;
    let mut first_audio_ms: Option<u128> = None;
    while std::time::Instant::now() < deadline {
        match events.recv_timeout(std::time::Duration::from_millis(250)) {
            Ok(PlayerEvent::Position { position_ms, .. }) => {
                last_pos = position_ms;
                if position_ms > 0 && first_audio_ms.is_none() {
                    first_audio_ms = Some(started.elapsed().as_millis());
                }
            }
            Ok(PlayerEvent::Spectrum(frame)) => {
                spectra += 1;
                if first_audio_ms.is_none() {
                    first_audio_ms = Some(started.elapsed().as_millis());
                }
                for value in frame.output.iter() {
                    peak = peak.max(*value);
                }
            }
            Ok(PlayerEvent::State(state)) => println!("state: {state:?}"),
            Ok(PlayerEvent::Error(e)) => eprintln!("audio error: {e}"),
            Ok(PlayerEvent::Warning(w)) => println!("warning: {w}"),
            Ok(PlayerEvent::ExternalDspLoaded {
                path,
                request_id,
                name,
                version,
                replaces_main_chain,
            }) => println!(
                "external dsp loaded: {name} {version} ({}) request {request_id} replaces_main_chain={replaces_main_chain}",
                path.display()
            ),
            Ok(PlayerEvent::ExternalDspFailed {
                path,
                request_id,
                reason,
            }) => eprintln!(
                "external dsp failed: {} request {request_id}: {reason}",
                path.display()
            ),
            Ok(PlayerEvent::SpatialFailed { reason }) => {
                eprintln!("spatial audio disabled: {reason}")
            }
            Ok(PlayerEvent::StreamSeeking { target_ms }) => {
                println!("stream seeking to {target_ms} ms")
            }
            Ok(PlayerEvent::StreamStalled {
                position_ms,
                duration_ms,
            }) => println!("stream stalled at {position_ms}/{duration_ms} ms"),
            Ok(_) => {}
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
    println!(
        "played {seconds}s · position {last_pos} ms · {spectra} spectrum frames · spectrum peak {peak:.3} · underruns {}",
        player.underruns()
    );
    match first_audio_ms {
        Some(ms) => println!("first audio after {ms} ms (download start -> first decoded frame)"),
        None => println!("first audio: never (no frame decoded within {seconds}s)"),
    }
    player.shutdown();
    Ok(ExitCode::SUCCESS)
}

/// `--fetch-lyric <QUERY|HASH>`: resolve one track's lyrics online and print
/// them without starting the interface.
///
/// The query is a TrackId wire form (a bare 32-hex hash, or the full
/// `album_audio_id|h128|...` string) when it decodes to a rendition hash;
/// anything else is searched and the first hit is used, so a title works as
/// well as a hash.
fn fetch_lyric_only(paths: &AppPaths, config: &Config, query: &str) -> anyhow::Result<ExitCode> {
    use mm_core::MusicProvider as _;
    use mm_core::provider::LyricRequest;

    let provider = mm_provider::kugou(&config.provider);
    if let Some(auth) = mm_core::AccountStore::load(paths)?.current_auth() {
        provider.set_auth(Some(auth));
    }
    let decoded = mm_provider::TrackId::decode(query)
        .and_then(|id| id.playback_hash().map(str::to_string))
        .filter(|hash| !hash.is_empty());

    let (request, matched_from_search) = match decoded {
        Some(hash) => (
            LyricRequest {
                hash: Some(hash),
                ..LyricRequest::default()
            },
            None,
        ),
        None => {
            let page = provider.search(&mm_core::SearchRequest::new(query))?;
            let Some(hit) = page.items.first().cloned() else {
                println!("未找到歌词: 搜索无结果：{query}");
                return Ok(ExitCode::from(1));
            };
            println!("匹配曲目: {} — {}", hit.title, hit.artist);
            (
                LyricRequest {
                    hash: mm_provider::TrackId::decode(&hit.id)
                        .and_then(|id| id.playback_hash().map(str::to_string)),
                    title: hit.title.clone(),
                    artist: hit.artist.clone(),
                    duration_ms: hit.duration_ms,
                },
                Some(hit),
            )
        }
    };

    let remote = match provider.with_auth_retry(|| provider.lyric_for(&request)) {
        Ok(remote) => remote,
        Err(err) => {
            println!("未找到歌词: {err}");
            return Ok(ExitCode::from(1));
        }
    };
    let Some(mut lyrics) = mm_lyrics::parse_online(remote.krc.as_deref(), remote.lrc.as_deref())
    else {
        println!("未找到歌词: 歌词内容为空");
        return Ok(ExitCode::from(1));
    };
    mm_lyrics::apply_settings(&mut lyrics, &config.lyrics);

    let kind = if lyrics.format.eq_ignore_ascii_case("krc") {
        "KRC"
    } else {
        "LRC"
    };
    let title = remote
        .matched_title
        .clone()
        .or_else(|| matched_from_search.as_ref().map(|hit| hit.title.clone()))
        .unwrap_or_default();
    let artist = remote
        .matched_artist
        .clone()
        .or_else(|| matched_from_search.as_ref().map(|hit| hit.artist.clone()))
        .unwrap_or_default();
    let matched_ms = remote.matched_duration_ms.unwrap_or(lyrics_end_ms(&lyrics));
    let requested_ms = if request.duration_ms > 0 {
        request.duration_ms
    } else {
        matched_from_search
            .as_ref()
            .map(|hit| hit.duration_ms)
            .unwrap_or(0)
    };
    let mut head = format!("来源: {kind} · {title} · {artist} ({}s", matched_ms / 1000);
    if requested_ms > 0 && matched_ms > 0 {
        let diff = matched_ms as i64 - requested_ms as i64;
        head.push_str(&format!(", 差 {:+.0}s", diff as f64 / 1000.0));
    }
    head.push(')');
    println!("{head}");
    println!(
        "行数: {} (逐字: {})",
        lyrics.lines.len(),
        if lyrics.lines.iter().any(|line| !line.words.is_empty()) {
            "是"
        } else {
            "否"
        }
    );
    for line in mm_lyrics::to_plain_text(&lyrics).lines().take(20) {
        println!("{line}");
    }
    Ok(ExitCode::SUCCESS)
}

/// End of the last timed line, used when the provider did not report a length.
fn lyrics_end_ms(lyrics: &mm_core::Lyrics) -> u64 {
    lyrics.lines.last().map(|line| line.end_ms).unwrap_or(0)
}

/// One line saying which route the probe will take, and why.
fn probe_mode(info: &mm_core::StreamInfo) -> String {
    let route = if !stream_cache::streaming_enabled() {
        format!(
            "whole file ({}: MOREMUSIC_NO_STREAMING is set)",
            info.format
        )
    } else if !stream_cache::streamable(info) {
        format!(
            "whole file ({}: the index usually sits at the end)",
            info.format
        )
    } else {
        format!("streaming ({}), playback starts at 384 KiB", info.format)
    };
    match info.audition_secs {
        Some(secs) if secs > 0 => {
            format!("{route} · 试听片段 {secs} 秒（服务端按账号权限下发，完整版需要会员）")
        }
        _ => route,
    }
}

/// Where a `--play-online` probe reads its audio from.
struct ProbeSource {
    /// The file to hand the decoder: the growing `.part` when streaming, else
    /// the complete cache file.
    path: std::path::PathBuf,
    /// Present only when the file is still being downloaded; the decoder needs
    /// this exact slot to wait for bytes.
    progress: Option<std::sync::Arc<mm_audio::StreamProgress>>,
    /// Milliseconds until enough bytes were on disk (0 for a whole-file fetch).
    ready_ms: u128,
}

/// Resolve the audio for the command line probe, progressively when allowed.
///
/// Mirrors the TUI: same `MOREMUSIC_NO_STREAMING` switch and the same format
/// policy (`stream_cache::streamable`), so `--play-online` is a fair measurement
/// of what the interface does. Formats that cannot stream, and downloads that
/// fail before the threshold, fall back to the whole file.
fn probe_source(
    cache: &std::sync::Arc<stream_cache::StreamCache>,
    key: &str,
    info: &mm_core::StreamInfo,
) -> Result<ProbeSource, String> {
    // A trial clip is stored under its own key, exactly like the TUI does.
    let store_key = stream_cache::cache_key(key, info);
    if !stream_cache::streaming_enabled() || !stream_cache::streamable(info) {
        let path = cache.fetch(&store_key, info)?;
        return Ok(ProbeSource {
            path,
            progress: None,
            ready_ms: 0,
        });
    }

    // A cached copy would come back before the threshold and the probe would
    // report a "download" that never happened (40 ms for a 1 MB file), which is
    // exactly the measurement this command exists to take. Drop it and fetch
    // again; the probe key is never used by the player, so nothing else is lost.
    if let Some(hit) = cache.cached(&store_key) {
        println!("note: dropping cached copy to measure a real download");
        let _ = std::fs::remove_file(&hit);
    }

    let progress = mm_audio::StreamProgress::new();
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<std::path::PathBuf>();
    let (done_tx, done_rx) = std::sync::mpsc::channel::<Result<std::path::PathBuf, String>>();
    let thread_cache = std::sync::Arc::clone(cache);
    let thread_key = store_key.clone();
    let thread_info = info.clone();
    let thread_progress = std::sync::Arc::clone(&progress);
    let started = std::time::Instant::now();
    std::thread::spawn(move || {
        let result = thread_cache.fetch_streaming(
            &thread_key,
            &thread_info,
            std::sync::Arc::clone(&thread_progress),
            &mut |_, _| {},
            &mut |part| {
                let _ = ready_tx.send(part.to_path_buf());
            },
        );
        let _ = done_tx.send(result);
    });

    // Generous: the threshold is 384 KiB, so even a slow line gets there quickly;
    // this only guards against a server that stalls before the first buffer.
    match ready_rx.recv_timeout(std::time::Duration::from_secs(30)) {
        Ok(path) => Ok(ProbeSource {
            path,
            progress: Some(progress),
            ready_ms: started.elapsed().as_millis(),
        }),
        Err(_) => match done_rx.recv_timeout(std::time::Duration::from_secs(600)) {
            Ok(Ok(path)) => Ok(ProbeSource {
                path,
                progress: None,
                ready_ms: 0,
            }),
            Ok(Err(message)) => Err(message),
            Err(_) => Err("下载超时".to_string()),
        },
    }
}

fn scan_only(paths: &AppPaths, config: &Config, cli: &cli::Cli) -> anyhow::Result<ExitCode> {
    let mut library = mm_library::Library::open(paths)?;
    library.set_settings(config.library.clone());
    let roots = if cli.paths.is_empty() {
        config.library.roots.clone()
    } else {
        cli.paths.clone()
    };
    if roots.is_empty() {
        println!("no roots configured; pass directories or set library.roots in config");
        return Ok(ExitCode::from(2));
    }
    println!("scanning {} root(s)", roots.len());
    let report = library.scan(&roots, &|progress: mm_library::ScanProgress| {
        if let Some(current) = &progress.current {
            print!("\r{} ", current.display());
            use std::io::Write;
            let _ = std::io::stdout().flush();
        }
    })?;
    println!();
    println!(
        "indexed {} · skipped {} · seen {} · errors {} · {} ms",
        report.indexed,
        report.skipped,
        report.seen,
        report.errors.len(),
        mm_library::now_ms().saturating_sub(report.started_at)
    );
    for error in report.errors.iter().take(10) {
        println!("  ! {error:?}");
    }
    for warning in report.warnings.iter().take(10) {
        println!("  ~ {warning:?}");
    }
    println!("library now holds {} tracks", library.count_tracks()?);
    Ok(ExitCode::SUCCESS)
}

fn capture_only(paths: &AppPaths, config: &Config, cli: &cli::Cli) -> anyhow::Result<ExitCode> {
    use mm_core::{PlayerEvent, Track};
    use std::time::{Duration, Instant};

    let Some(source) = cli.paths.first() else {
        println!("--capture 需要一个音频文件路径");
        return Ok(ExitCode::from(2));
    };
    let eq = match paths.eq_file().exists() {
        true => session::load_eq(&paths.eq_file())?,
        false => mm_core::EqSettings::default(),
    };
    // The passthrough chain from `mm_audio::spawn` has no post-EQ analyser,
    // so capture always warned that no spectrum was available; use the same
    // master-chain player as the TUI and `--play-online`.
    let (player, events) = crate::app::spawn_player(paths.clone(), &config.audio, eq);
    player.load(Track::local(source.clone()));
    player.play();
    println!("capturing a reference spectrum from {}", source.display());

    // 250 fresh 2048-frame windows take ~11.6 s at 44.1 kHz after the 0.8 s
    // warm-up, so the old 12 s deadline could expire right as capture finished.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut requested = false;
    let mut latest_eq: Option<mm_core::EqSettings> = None;
    let mut saved: Option<mm_core::EqSettings> = None;
    while Instant::now() < deadline && saved.is_none() {
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(PlayerEvent::Position { position_ms, .. }) => {
                if !requested && position_ms >= 800 {
                    requested = true;
                    player.capture_reference();
                }
            }
            Ok(PlayerEvent::ReferenceCaptured) => {
                if requested {
                    // The capture publishes its Eq snapshot immediately before
                    // this event; saving only on ReferenceCaptured cannot pick
                    // up an unrelated earlier Eq event.
                    saved = latest_eq.take();
                }
            }
            Ok(PlayerEvent::Eq(settings)) => latest_eq = Some(*settings),
            Ok(PlayerEvent::Warning(message)) => eprintln!("warning: {message}"),
            Ok(PlayerEvent::ExternalDspLoaded { name, version, .. }) => {
                println!("external dsp loaded: {name} {version}")
            }
            Ok(PlayerEvent::ExternalDspFailed { reason, .. }) => {
                eprintln!("external dsp failed: {reason}")
            }
            Ok(PlayerEvent::SpatialFailed { reason }) => {
                eprintln!("spatial audio disabled: {reason}")
            }
            Ok(_) => {}
            Err(_) => {}
        }
    }
    let _ = player.shutdown();
    match saved {
        Some(settings) => {
            session::save_eq(&paths.eq_file(), &settings)?;
            let profile = settings.reference_profile.as_ref();
            println!(
                "captured {} bins at {} Hz (fft {}) -> {}",
                profile.map(|p| p.frequency_data.len()).unwrap_or(0),
                profile.map(|p| p.sample_rate).unwrap_or(0),
                profile.map(|p| p.fft_size).unwrap_or(0),
                paths.eq_file().display()
            );
            if let Some(file) = &cli.capture_file {
                write_spectrum(file, profile)?;
            }
            Ok(ExitCode::SUCCESS)
        }
        None => {
            println!("no reference captured (is audio playing? try a longer file)");
            Ok(ExitCode::from(1))
        }
    }
}

/// `--list-dsp-providers`: list every library in `<config-dir>/dsp-providers/`.
fn list_dsp_providers(paths: &AppPaths, config: &Config) -> anyhow::Result<ExitCode> {
    let dir = mm_dsp_host::providers_dir(paths.root());
    println!(
        "DSP providers directory: {}{}{}",
        dir.display(),
        if config.dsp.enabled {
            " (configured: enabled)"
        } else {
            " (configured: disabled)"
        },
        if config.dsp.provider.trim().is_empty() {
            String::new()
        } else {
            format!(" provider={}", config.dsp.provider)
        }
    );
    let listed = mm_dsp_host::scan_providers(&dir);
    if listed.is_empty() {
        println!("no .dll/.so/.dylib libraries found");
        return Ok(ExitCode::SUCCESS);
    }
    for entry in &listed {
        if entry.ok {
            println!(
                "[ok] {} {} ({}) abi={} max_channels={} flags=0x{:x}  {}",
                entry.name,
                entry.version,
                if entry.vendor.is_empty() {
                    "-"
                } else {
                    &entry.vendor
                },
                entry.abi_version,
                entry.max_channels,
                entry.flags,
                entry.path.display()
            );
        } else {
            println!(
                "[失败] {}: {}",
                entry.path.display(),
                entry.error.as_deref().unwrap_or("未知错误")
            );
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// `--inspect-dsp NAME|PATH`: validate one external DSP provider.
fn inspect_dsp(paths: &AppPaths, config: &Config, target: &str) -> anyhow::Result<ExitCode> {
    let direct = std::path::PathBuf::from(target);
    let path = if direct.exists() {
        direct
    } else {
        mm_dsp_host::resolve_provider_path(paths.root(), target)
    };
    let inspection = mm_dsp_host::inspect_provider(&path);
    if inspection.ok {
        println!(
            "ok: {} {} by {} (abi={}, max_channels={}, flags=0x{:x})
path: {}
configured provider: {}",
            inspection.name,
            inspection.version,
            if inspection.vendor.is_empty() {
                "-"
            } else {
                &inspection.vendor
            },
            inspection.abi_version,
            inspection.max_channels,
            inspection.flags,
            inspection.path.display(),
            if config.dsp.provider.trim().is_empty() {
                "(none)"
            } else {
                &config.dsp.provider
            }
        );
        Ok(ExitCode::SUCCESS)
    } else {
        eprintln!(
            "invalid DSP provider {}: {}",
            inspection.path.display(),
            inspection.error.as_deref().unwrap_or("未知错误")
        );
        Ok(ExitCode::FAILURE)
    }
}

fn selftest(paths: &AppPaths, config: &Config, cli: &cli::Cli) -> anyhow::Result<ExitCode> {
    println!("moremusic {}", env!("CARGO_PKG_VERSION"));
    println!("config dir: {}", paths.root().display());
    println!("database:   {}", paths.db_file().display());
    println!("theme:      {}", config.ui.theme);
    println!("crates:     {}", linked_crates().join(", "));
    println!("eq presets: {}", mm_core::BUILTIN_PRESETS.len());
    println!("eq bands:   {}", mm_core::EQ_BAND_COUNT);
    println!("effects:    {}", mm_core::EFFECT_DEFS.len());
    println!("inputs:     {}", cli.paths.len());
    Ok(ExitCode::SUCCESS)
}

/// Every workspace crate linked into this binary.
///
/// `mm_core::WORKSPACE_CRATES` names the crates mm-app calls directly;
/// `mm-secret` reaches the binary through `mm-core` (it owns the DPAPI /
/// AES-GCM helpers behind `AccountFile`), so `--selftest` has to count it too.
fn linked_crates() -> Vec<&'static str> {
    let mut crates = mm_core::WORKSPACE_CRATES.to_vec();
    if !crates.contains(&"mm-secret") {
        crates.push("mm-secret");
    }
    crates
}

/// Write the captured reference profile as JSON (`--capture FILE`).
fn write_spectrum(
    file: &std::path::Path,
    profile: Option<&mm_core::eq::ReferenceProfile>,
) -> anyhow::Result<()> {
    let profile = profile.ok_or_else(|| anyhow::anyhow!("没有可写出的参考频谱"))?;
    let bins = &profile.frequency_data;
    let payload = serde_json::json!({
        "sampleRate": profile.sample_rate,
        "fftSize": profile.fft_size,
        "frameCount": profile.frame_count,
        "bins": bins,
    });
    let text = serde_json::to_vec_pretty(&payload)?;
    mm_core::config::write_atomic(file, &text)?;
    println!("wrote {} bins to {}", bins.len(), file.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selftest_names_every_linked_crate() {
        let crates = linked_crates();
        assert_eq!(
            crates.len(),
            9,
            "expected nine workspace crates: {crates:?}"
        );
        assert!(crates.contains(&"mm-secret"));
        assert!(crates.contains(&"mm-app"));
    }
}
