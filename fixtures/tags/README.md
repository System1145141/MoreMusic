# Tag-editing fixtures (M3-05)

Synthetic, tiny audio files used only to exercise tag write-back in
`crates/mm-library`. They contain no third-party audio or artwork.

| file | origin | format notes |
| --- | --- | --- |
| `tiny.mp3` | `make_fixtures.py` | two silent MPEG-1 Layer III frames (128 kbit/s, 44.1 kHz, stereo), 834 bytes, no initial tag |
| `tiny.m4a` | `make_fixtures.py` | `ftyp` + `moov` (`mvhd` + `trak/mdia/mdhd+hdlr`), 0.5 s, no audio samples and no initial tag |
| `tiny.ogg` | `make_fixtures.py` | minimal Ogg Vorbis stream: identification, comment and setup header pages plus one tiny trailing audio page, 0.5 s |
| `tiny.flac` | `flac` 1.5.0 (see below) | 0.05 s of 44.1 kHz / 16-bit mono silence encoded from raw PCM, no padding, no initial tag |

Regenerate the first three with:

```sh
python3 fixtures/tags/make_fixtures.py
```

Regenerate `tiny.flac` with:

```sh
python3 -c "import sys; sys.stdout.buffer.write(b'\x00\x00' * 2205)" \
  | flac --silent --force --no-padding --endian=little --sign=signed \
      --channels=1 --bps=16 --sample-rate=44100 --force-raw-format \
      -o fixtures/tags/tiny.flac -
```

The M4A/OGG fixtures are structurally valid enough for lofty (and a full audio
decoder is not expected to find real samples in them); the MP3 and FLAC files
are valid silent streams.
