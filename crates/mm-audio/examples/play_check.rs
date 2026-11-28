//! Manual end-to-end smoke check for the audio pipeline (not part of the test suite, because it
//! needs a real output device).
//!
//! Run with: cargo run -p mm-audio --example play_check
//!
//! It writes a short sine WAV to the temp dir, queues it, and reports the events the player emits
//! for about a second, so a human can confirm that a sound was actually audible.

use std::time::{Duration, Instant};

use mm_audio::spawn;
use mm_core::{AppPaths, AudioSettings, EqSettings, PlayerEvent, Track};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::temp_dir().join("mm-audio-play-check");
    std::fs::create_dir_all(&dir)?;
    let wav = dir.join("sine-440.wav");
    write_wav(&wav, 1.0, 44_100, 440.0)?;

    // Keep it quiet: this example really does make a sound.
    let cfg = AudioSettings {
        volume: 0.05,
        ..AudioSettings::default()
    };
    let eq = EqSettings::default();
    let paths = AppPaths::at(&dir);

    let (handle, events) = spawn(paths, cfg, eq);
    handle.play_queue(vec![Track::local(&wav)], 0);

    let started = Instant::now();
    let mut positions = 0_usize;
    let mut peak = 0.0_f32;
    while started.elapsed() < Duration::from_millis(1_500) {
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(PlayerEvent::State(state)) => println!("state: {state:?}"),
            Ok(PlayerEvent::Position {
                position_ms,
                duration_ms,
            }) => {
                positions += 1;
                println!("position: {position_ms} / {duration_ms} ms");
            }
            Ok(PlayerEvent::Spectrum(frame)) => {
                peak = peak.max(frame.output.iter().copied().fold(0.0, f32::max));
            }
            Ok(other) => println!("event: {other:?}"),
            Err(_) => {}
        }
        if handle.played_frames() > 44_100 {
            break;
        }
    }

    println!(
        "played {} frames, {} underruns, {} position events, peak bin {:.3}",
        handle.played_frames(),
        handle.underruns(),
        positions,
        peak
    );
    handle.shutdown();
    Ok(())
}

fn write_wav(path: &std::path::Path, seconds: f32, rate: u32, hz: f32) -> std::io::Result<()> {
    let frames = (seconds * rate as f32) as u32;
    let data_len = frames * 4;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for frame in 0..frames {
        let t = frame as f32 / rate as f32;
        let sample = (t * hz * std::f32::consts::TAU).sin() * 0.5;
        let pcm = (sample * i16::MAX as f32) as i16;
        out.extend_from_slice(&pcm.to_le_bytes());
        out.extend_from_slice(&pcm.to_le_bytes());
    }
    std::fs::write(path, out)
}
