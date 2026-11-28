//! `moremusic` — a terminal music player.
#![forbid(unsafe_code)]

use std::process::ExitCode;

use mm_core::{AppPaths, Config, WORKSPACE_CRATES};

const HELP: &str = "\
moremusic — terminal music player with a 31-band EQ

USAGE:
    moremusic [OPTIONS] [FILES_OR_DIRS...]

OPTIONS:
    -h, --help            print this help
    -V, --version         print version
        --selftest        verify crates, config dir and EQ presets, then exit
        --config-dir DIR  use DIR instead of %APPDATA%\\MoreMusic
        --no-restore      ignore the saved session
        --theme NAME      override the theme
        --scan            scan library roots and exit
        --export-eq FILE  write EQ settings to FILE
        --import-eq FILE  read EQ settings from FILE
        --capture         capture a reference spectrum and exit
";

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
    let mut args = std::env::args().skip(1).peekable();
    let mut paths_override: Option<String> = None;
    let mut selftest = false;
    let mut inputs: Vec<String> = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(ExitCode::SUCCESS);
            }
            "-V" | "--version" => {
                println!("moremusic {}", env!("CARGO_PKG_VERSION"));
                return Ok(ExitCode::SUCCESS);
            }
            "--selftest" => selftest = true,
            "--config-dir" => {
                paths_override = args.next();
                if paths_override.is_none() {
                    anyhow::bail!("--config-dir needs a directory");
                }
            }
            "--no-restore" | "--scan" | "--capture" => {}
            "--theme" | "--export-eq" | "--import-eq" => {
                if args.next().is_none() {
                    anyhow::bail!("{arg} needs a value");
                }
            }
            other if other.starts_with('-') => anyhow::bail!("unknown option {other}"),
            other => inputs.push(other.to_string()),
        }
    }

    let paths = match paths_override {
        Some(dir) => AppPaths::at(dir),
        None => AppPaths::discover(),
    };
    paths.ensure().ok();
    let (config, cfg_err) = Config::load_or_default(&paths);
    if let Some(e) = cfg_err {
        eprintln!("warning: {e}; using defaults");
    }

    if selftest {
        println!("moremusic {}", env!("CARGO_PKG_VERSION"));
        println!("config dir: {}", paths.root().display());
        println!("theme: {}", config.ui.theme);
        println!("crates: {}", WORKSPACE_CRATES.join(", "));
        println!("eq presets: {}", mm_core::BUILTIN_PRESETS.len());
        println!("eq bands: {}", mm_core::EQ_BAND_COUNT);
        println!("input items: {}", inputs.len());
        return Ok(ExitCode::SUCCESS);
    }

    println!("moremusic {} — TUI not wired up yet", env!("CARGO_PKG_VERSION"));
    println!("config: {}", paths.config_file().display());
    Ok(ExitCode::SUCCESS)
}
