//! Command line parsing. Hand-rolled so help/version work before any subsystem loads.

use std::path::PathBuf;

/// What the user asked moremusic to do.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Cli {
    /// Files or directories to open/enqueue at startup.
    pub paths: Vec<PathBuf>,
    /// Override the config/data directory.
    pub config_dir: Option<PathBuf>,
    /// Ignore the saved session.
    pub no_restore: bool,
    /// Override the theme.
    pub theme: Option<String>,
    /// Override the audio device name.
    pub device: Option<String>,
    /// Print the available output devices and exit.
    pub list_devices: bool,
    /// List external DSP provider libraries in `<config-dir>/dsp-providers/` (M5-10).
    pub list_dsp_providers: bool,
    /// Inspect one external DSP provider by name or path and exit (M5-10).
    pub inspect_dsp: Option<String>,
    /// Scan library roots then exit.
    pub scan: bool,
    /// Export EQ settings to this file then exit.
    pub export_eq: Option<PathBuf>,
    /// Import EQ settings from this file then exit.
    pub import_eq: Option<PathBuf>,
    /// Capture a reference spectrum then exit.
    pub capture: bool,
    /// Also write the captured 64-bin spectrum to this JSON file (`--capture FILE`).
    pub capture_file: Option<PathBuf>,
    /// Run headless diagnostics and exit.
    pub selftest: bool,
    /// Search the online provider, play the first hit headlessly, then exit.
    pub play_online: Option<String>,
    /// Look up the lyrics of `<QUERY|HASH>` online, print them, then exit.
    pub fetch_lyric: Option<String>,
    /// Disable mouse capture (terminal-native selection keeps working).
    pub no_mouse: bool,
    /// Run the QR login flow in the terminal, then exit.
    pub login_qr: bool,
    /// Print the stored account profile, then exit.
    pub login_status: bool,
    /// Forget the stored account, then exit.
    pub logout: bool,
    /// Print the signed-in account's playlists (云歌单), then exit.
    pub user_playlists: bool,
    /// Print the songs of one account playlist (1-based index or id), then exit.
    pub playlist_songs: Option<String>,
    /// Import M3U/M3U8/PLS playlist files into the local library, then exit.
    pub import_playlists: Vec<PathBuf>,
    /// Export local playlists (`(name_or_id, file)` pairs) and exit (PART-10).
    pub export_playlists: Vec<(String, PathBuf)>,
    /// Seconds to keep the headless online probe running (default 8).
    pub seconds: Option<u32>,
    /// Log level (error|warn|info|debug|trace).
    pub log_level: Option<String>,
    /// Print help.
    pub help: bool,
    /// Print version.
    pub version: bool,
    /// Check GitHub Releases for a newer version, print the result, then exit.
    pub check_update: bool,
}

/// CLI parse failure.
#[derive(Debug, Clone, PartialEq)]
pub enum CliError {
    /// Unknown option.
    UnknownOption(String),
    /// Option needs a value but none followed.
    MissingValue(String),
    /// Value is not acceptable.
    InvalidValue {
        /// Option name.
        option: String,
        /// Rejected value.
        value: String,
    },
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownOption(o) => write!(f, "unknown option '{o}' (try --help)"),
            Self::MissingValue(o) => write!(f, "option '{o}' needs a value"),
            Self::InvalidValue { option, value } => {
                write!(f, "invalid value '{value}' for '{option}'")
            }
        }
    }
}

impl std::error::Error for CliError {}

fn value<I: Iterator<Item = String>>(it: &mut I, option: &str) -> Result<String, CliError> {
    match it.next() {
        // `--theme --no-mouse` is a missing value, not a theme named
        // "--no-mouse": flags must not be swallowed as option values.
        Some(value) if value.starts_with('-') && value.len() > 1 => {
            Err(CliError::MissingValue(option.to_string()))
        }
        Some(value) => Ok(value),
        None => Err(CliError::MissingValue(option.to_string())),
    }
}

/// True when the token can only be the `--capture` output file: a plain name
/// ending in `.json` (audio files never do).
fn is_json_path(arg: &str) -> bool {
    !arg.starts_with('-')
        && std::path::Path::new(arg)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

/// Parse command line arguments (without the program name).
pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Cli, CliError> {
    let mut cli = Cli::default();
    let mut it = args.into_iter().peekable();
    let mut end_of_options = false;
    while let Some(arg) = it.next() {
        if end_of_options {
            cli.paths.push(PathBuf::from(arg));
            continue;
        }
        match arg.as_str() {
            "--" => end_of_options = true,
            "-h" | "--help" => cli.help = true,
            "-V" | "--version" => cli.version = true,
            "--selftest" => cli.selftest = true,
            "--check-update" => cli.check_update = true,
            "--no-restore" => cli.no_restore = true,
            "--scan" => cli.scan = true,
            "--capture" => {
                cli.capture = true;
                // `--capture FILE.json` also drops the raw 64-bin spectrum.
                // Only a `.json` token is taken as the output, so the documented
                // `--capture song.flac` (source file) keeps working.
                if it.peek().is_some_and(|next| is_json_path(next)) {
                    cli.capture_file = Some(PathBuf::from(value(&mut it, "--capture")?));
                }
            }
            "--no-mouse" => cli.no_mouse = true,
            "--login-qr" => cli.login_qr = true,
            "--login-status" | "--whoami" => cli.login_status = true,
            "--logout" => cli.logout = true,
            "--user-playlists" => cli.user_playlists = true,
            "--playlist-songs" => {
                cli.playlist_songs = Some(value(&mut it, "--playlist-songs")?);
            }
            "--import-playlist" => {
                cli.import_playlists
                    .push(PathBuf::from(value(&mut it, "--import-playlist")?));
            }
            "--export-playlist" => {
                let name = value(&mut it, "--export-playlist")?;
                let file = PathBuf::from(value(&mut it, "--export-playlist")?);
                cli.export_playlists.push((name, file));
            }
            "--play-online" => {
                cli.play_online = Some(value(&mut it, "--play-online")?);
            }
            "--fetch-lyric" => {
                cli.fetch_lyric = Some(value(&mut it, "--fetch-lyric")?);
            }
            "--seconds" => {
                let v = value(&mut it, "--seconds")?;
                match v.parse::<u32>() {
                    Ok(n) if (1..=600).contains(&n) => cli.seconds = Some(n),
                    _ => {
                        return Err(CliError::InvalidValue {
                            option: "--seconds".into(),
                            value: v,
                        });
                    }
                }
            }
            "--list-devices" => cli.list_devices = true,
            "--list-dsp-providers" => cli.list_dsp_providers = true,
            "--inspect-dsp" => {
                cli.inspect_dsp = Some(value(&mut it, "--inspect-dsp")?);
            }
            "--config-dir" => {
                cli.config_dir = Some(PathBuf::from(value(&mut it, "--config-dir")?));
            }
            "--theme" => cli.theme = Some(value(&mut it, "--theme")?),
            "--device" => cli.device = Some(value(&mut it, "--device")?),
            "--export-eq" => cli.export_eq = Some(PathBuf::from(value(&mut it, "--export-eq")?)),
            "--import-eq" => cli.import_eq = Some(PathBuf::from(value(&mut it, "--import-eq")?)),
            "--log-level" => {
                let v = value(&mut it, "--log-level")?;
                match v.as_str() {
                    "error" | "warn" | "info" | "debug" | "trace" => cli.log_level = Some(v),
                    _ => {
                        return Err(CliError::InvalidValue {
                            option: "--log-level".into(),
                            value: v,
                        });
                    }
                }
            }
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(CliError::UnknownOption(other.to_string()));
            }
            other => cli.paths.push(PathBuf::from(other)),
        }
    }
    Ok(cli)
}

/// Help text printed for --help.
pub const HELP: &str = "\
moremusic - a terminal music player with a 31-band parametric equalizer

USAGE:
    moremusic [OPTIONS] [FILES_OR_DIRS...]

OPTIONS:
    -h, --help              show this help
    -V, --version           show version
        --selftest          verify crates, config dir, presets, then exit
        --check-update      check GitHub for the latest release and exit
                            (exit codes: 0=已最新, 10=有新版本, 1=检查失败)
        --config-dir DIR    use DIR instead of %APPDATA%\\MoreMusic
        --device NAME       use this audio output device
        --list-devices      list audio output devices and exit
        --list-dsp-providers  list external DSP provider libraries (dsp-providers/) and exit
        --inspect-dsp NAME  inspect one external DSP provider (name or path), then exit
        --theme NAME        default|light|moekoe|mono
        --no-restore        ignore the saved queue/position
        --scan [DIR...]     scan the given folders (default: library roots), report, then exit
        --export-eq FILE    write EQ settings (plugin-compatible JSON) to FILE
        --import-eq FILE    load EQ settings from FILE and save them
        --capture [FILE]    capture a reference spectrum, then exit;
                            with FILE (.json) also write the raw FFT bins
        --play-online WORD  play the first online search hit headlessly, then exit
        --fetch-lyric QUERY look up lyrics online (QUERY, or a track HASH) and print them
        --seconds N         how long the headless probe plays (default 8)
        --login-qr          log in with the Kugou concept app QR code (headless)
        --login-status      print the stored account profile, then exit
        --whoami            same as --login-status (alias)
        --logout            forget the stored account, then exit
        --user-playlists    print the account's playlists (云歌单), then exit
        --playlist-songs N  print the songs of account playlist N (1-based) or ID, then exit
        --import-playlist FILE  import an .m3u/.m3u8/.pls playlist as a local playlist, then exit
        --export-playlist NAME FILE
                                export a local playlist (by name or id) to .m3u8/.m3u/.pls, then exit
                            (repeatable; missing and duplicate entries are reported)
        --no-mouse          do not capture the mouse (text selection still works)
        --log-level LEVEL   error|warn|info|debug|trace (default: warn; logs/moremusic.log)

KEYS (inside the TUI):
    space   play/pause        arrows  navigate / seek
    /       search            e       equalizer
    l       lyrics            1-9     jump to screen
    ?       help              q       quit
";

#[cfg(test)]
mod tests {
    use super::*;

    fn p(v: &[&str]) -> Result<Cli, CliError> {
        parse(v.iter().map(|s| s.to_string()))
    }

    #[test]
    fn empty_is_default() {
        assert_eq!(p(&[]).unwrap(), Cli::default());
    }

    #[test]
    fn paths_and_flags() {
        let c = p(&["--no-restore", "C:/music", "a.flac"]).unwrap();
        assert!(c.no_restore);
        assert_eq!(c.paths.len(), 2);
        assert_eq!(c.paths[1], PathBuf::from("a.flac"));
    }

    #[test]
    fn valued_options() {
        let c = p(&[
            "--config-dir",
            "C:/tmp/mm",
            "--theme",
            "light",
            "--export-eq",
            "x.json",
        ])
        .unwrap();
        assert_eq!(c.config_dir, Some(PathBuf::from("C:/tmp/mm")));
        assert_eq!(c.theme.as_deref(), Some("light"));
        assert_eq!(c.export_eq, Some(PathBuf::from("x.json")));
    }

    #[test]
    fn errors() {
        assert_eq!(
            p(&["--nope"]).unwrap_err(),
            CliError::UnknownOption("--nope".into())
        );
        assert_eq!(
            p(&["--theme"]).unwrap_err(),
            CliError::MissingValue("--theme".into())
        );
        assert!(matches!(
            p(&["--log-level", "loud"]).unwrap_err(),
            CliError::InvalidValue { .. }
        ));
    }

    #[test]
    fn capture_takes_an_optional_json_output() {
        // `--capture` alone keeps the "play this file and capture" behaviour...
        let c = p(&["--capture", "song.flac"]).unwrap();
        assert!(c.capture);
        assert_eq!(c.capture_file, None);
        assert_eq!(c.paths, vec![PathBuf::from("song.flac")]);

        // ...and `--capture out.json` writes the raw spectrum there.
        let c = p(&["--capture", "out.json", "song.flac"]).unwrap();
        assert!(c.capture);
        assert_eq!(c.capture_file, Some(PathBuf::from("out.json")));
        assert_eq!(c.paths, vec![PathBuf::from("song.flac")]);
    }

    #[test]
    fn fetch_lyric_takes_a_query_or_hash() {
        let c = p(&["--fetch-lyric", "晴天 周杰伦"]).unwrap();
        assert_eq!(c.fetch_lyric.as_deref(), Some("晴天 周杰伦"));
        assert!(c.paths.is_empty(), "the query is not a path");
        assert_eq!(c.play_online, None);

        // A bare hash is just the value; the command decides what it means.
        let c = p(&["--fetch-lyric", "b529ac4852b0262f39e2a3332e3be436"]).unwrap();
        assert_eq!(
            c.fetch_lyric.as_deref(),
            Some("b529ac4852b0262f39e2a3332e3be436")
        );

        assert_eq!(
            p(&["--fetch-lyric"]).unwrap_err(),
            CliError::MissingValue("--fetch-lyric".into())
        );
        // The help table documents it.
        assert!(HELP.contains("--fetch-lyric"));
    }

    #[test]
    fn export_playlist_parses_name_and_path() {
        let c = p(&["--export-playlist", "夜跑", "/tmp/night.m3u8"]).unwrap();
        assert_eq!(
            c.export_playlists,
            vec![("夜跑".to_string(), PathBuf::from("/tmp/night.m3u8"))]
        );
        assert!(matches!(
            p(&["--export-playlist", "夜跑"]),
            Err(CliError::MissingValue(_))
        ));
        assert!(HELP.contains("--export-playlist"));
    }

    #[test]
    fn import_playlist_is_repeatable_and_documented() {
        let c = p(&["--import-playlist", "a.m3u", "--import-playlist", "b.pls"]).unwrap();
        assert_eq!(
            c.import_playlists,
            vec![PathBuf::from("a.m3u"), PathBuf::from("b.pls")]
        );
        assert_eq!(
            p(&["--import-playlist"]).unwrap_err(),
            CliError::MissingValue("--import-playlist".into())
        );
        assert!(HELP.contains("--import-playlist"));
    }

    #[test]
    fn playlist_songs_takes_a_selector() {
        let c = p(&["--playlist-songs", "18"]).unwrap();
        assert_eq!(c.playlist_songs.as_deref(), Some("18"));
        assert_eq!(
            p(&["--playlist-songs"]).unwrap_err(),
            CliError::MissingValue("--playlist-songs".into())
        );
        assert!(HELP.contains("--playlist-songs"));
    }

    #[test]
    fn single_dash_is_a_path() {
        let c = p(&["-"]).unwrap();
        assert_eq!(c.paths, vec![PathBuf::from("-")]);
    }

    #[test]
    fn a_flag_is_not_swallowed_as_an_option_value() {
        assert_eq!(
            p(&["--theme", "--no-mouse"]).unwrap_err(),
            CliError::MissingValue("--theme".into())
        );
        assert_eq!(
            p(&["--config-dir", "--scan"]).unwrap_err(),
            CliError::MissingValue("--config-dir".into())
        );
        // `--` ends option parsing so paths starting with a dash still work.
        let c = p(&["--no-mouse", "--", "-odd.flac"]).unwrap();
        assert!(c.no_mouse);
        assert_eq!(c.paths, vec![PathBuf::from("-odd.flac")]);
    }
}

#[cfg(test)]
mod v050_cli_tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Cli, CliError> {
        parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn dsp_provider_diagnostics_flags_parse() {
        let cli = parse_args(&["--list-dsp-providers"]).expect("list flag");
        assert!(cli.list_dsp_providers);
        assert!(cli.inspect_dsp.is_none());
        let cli = parse_args(&["--inspect-dsp", "gain-eq"]).expect("inspect flag");
        assert_eq!(cli.inspect_dsp.as_deref(), Some("gain-eq"));
        assert!(!cli.list_dsp_providers);
        let cli = parse_args(&["--inspect-dsp", "/tmp/libfoo.so"]).expect("inspect path");
        assert_eq!(cli.inspect_dsp.as_deref(), Some("/tmp/libfoo.so"));
        let err = parse_args(&["--inspect-dsp"]).expect_err("missing value");
        assert!(matches!(err, CliError::MissingValue(_)), "{err:?}");
    }

    #[test]
    fn check_update_flag_parses_and_is_documented() {
        let cli = parse_args(&["--check-update"]).expect("check-update flag");
        assert!(cli.check_update);
        assert!(!cli.help && !cli.version && !cli.selftest);
        assert_eq!(
            parse_args(&["--check-update=yes"]).unwrap_err(),
            CliError::UnknownOption("--check-update=yes".into())
        );
        assert!(HELP.contains("--check-update"));
        assert!(HELP.contains("10=有新版本"));
    }

    #[test]
    fn help_documents_dsp_provider_flags() {
        assert!(HELP.contains("--list-dsp-providers"));
        assert!(HELP.contains("--inspect-dsp"));
    }
}
