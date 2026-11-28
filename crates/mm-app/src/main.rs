//! moremusic - a terminal music player with a 31-band parametric equalizer.
#![forbid(unsafe_code)]

mod cli;
mod ipc;
mod session;
mod app;
mod stream_cache;
mod term;

use std::process::ExitCode;

use mm_core::{AppPaths, Config, WORKSPACE_CRATES};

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
    let (mut config, cfg_err) = Config::load_or_default(&paths);
    if let Some(e) = cfg_err {
        eprintln!("warning: {e}; using defaults");
    }
    session::apply_overrides(&mut config, &cli);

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

    if cli.list_devices {
        let default = mm_audio::device::default_device_name();
        for device in mm_audio::device::list_output_devices() {
            let mark = if Some(&device.name) == default.as_ref() { "*" } else { " " };
            println!("{mark} {}", device.name);
        }
        return Ok(ExitCode::SUCCESS);
    }

    if cli.scan {
        return scan_only(&paths, &config, &cli);
    }

    app::run(cli)?;
    Ok(ExitCode::SUCCESS)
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
    println!("library now holds {} tracks", library.count_tracks()?);
    Ok(ExitCode::SUCCESS)
}

fn selftest(paths: &AppPaths, config: &Config, cli: &cli::Cli) -> anyhow::Result<ExitCode> {
    println!("moremusic {}", env!("CARGO_PKG_VERSION"));
    println!("config dir: {}", paths.root().display());
    println!("database:   {}", paths.db_file().display());
    println!("theme:      {}", config.ui.theme);
    println!("crates:     {}", WORKSPACE_CRATES.join(", "));
    println!("eq presets: {}", mm_core::BUILTIN_PRESETS.len());
    println!("eq bands:   {}", mm_core::EQ_BAND_COUNT);
    println!("effects:    {}", mm_core::EFFECT_DEFS.len());
    println!("inputs:     {}", cli.paths.len());
    Ok(ExitCode::SUCCESS)
}