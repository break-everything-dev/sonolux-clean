# Audio capture and analysis (`sonolux-audio`)

This crate turns system audio into the `AudioFrame` that every preset reads
(see `crates/sonolux-core/src/audio.rs`). It has two halves:

* **`Analyzer`**: pure DSP. Deterministic, no threads, no I/O, no allocations
  after construction. Feed it interleaved samples with `push_interleaved`, call
  `update(dt)` once per rendered tick.
* **`Capture`**: one backend thread that pushes stereo `f32` into a lock-free
  SPSC ring buffer (`rtrb`); `drain_into(&mut analyzer)` moves it to the main
  thread. `AudioEngine` bundles both for the app.

```
backend thread ──(rtrb, stereo f32)──> Capture::drain_into ──> Analyzer ──update(dt)──> AudioFrame
```

## Backends

| Backend | What it captures | Notes |
|---|---|---|
| `pipewire` | default sink monitor (`stream.capture.sink=true`, autoconnect) | native; the session manager routes it and moves it when the default output changes; `node.passive=true` so we never keep the sink awake |
| `pulse` | `<default sink>.monitor` via the simple API | works on PulseAudio and pipewire-pulse; re-checks the default sink every 2 s and follows changes |
| `wasapi` | what an output of Windows plays (loopback), by default the default output | Windows only; sleeps until Windows signals new sound; nothing is signalled while nothing plays, so gaps are filled with silence; re-checks the default output every 2 s and follows changes |
| `fifo` | raw s16le stereo at `fifo_sample_rate` from `fifo_path` | MPD `fifo` output; keeps its own write handle open so a restarting writer never causes EOF/HUP spinning |
| `file` | a decoded file played back in real time, looping | `sonolux run --audio-file x.flac` without a sound server |
| `synthetic` | built-in 120 BPM song (kick, clap, hats, bass, pad, arpeggio; 32-bar arrangement) | demos and screenshots without any audio system |

`auto` = native PipeWire if a PipeWire server answers, else PulseAudio, else
`AudioError::NoBackend`; on Windows it is `wasapi`. Explicit backends start even if the server is not up
yet; the thread retries with exponential backoff (0.5 s doubling to 10 s) and
`status().state` reports `Connecting` / `Error(..)`. Once data flows it is
`Playing`, or `Silent` after 1 s without signal above −62 dBFS.

All backends block (in `read`, `poll`, the PipeWire loop, or a condition
variable while pacing file/synthetic playback); none spin. Dropping `Capture`
signals the thread (condition variable + PipeWire loop wake-up) and joins it,
detaching it after 2 s if a sound-server call is stuck.

A source that stops delivering data (e.g. a suspended PipeWire sink) is
treated as silence by the analyzer after 150 ms.

## Analysis pipeline

All constants live next to the code they tune (`src/analyzer/*.rs`).

1. **Spectrum.** Low-latency window over the latest `fft_size` samples per
   channel (`spectrum::low_latency_window`): a rising half-Hann over all but
   the newest 10.7 ms, then a falling half-Hann over those, so recent audio
   weighs the most. With 8192 samples it resolves bass better than a
   4096-sample Hann window, flickers less, and shows a burst halfway about
   11 ms after it arrives (the Hann window: about 40 ms with the old 30 ms
   attack). `realfft` (plans and buffers reused). Display bins are log-spaced with
   `bin_position_to_hz`. Where a display bin is narrower than an FFT bin (the
   bass), magnitudes are Catmull-Rom interpolated (smooth, no staircase);
   where it is wider (the treble), power is averaged with fractional edge
   weights. +3 dB/octave tilt around 1 kHz makes pink-ish music look flat.
   Mono = power average of L and R (no phase cancellation).
2. **Gain.** dB values are normalised against an AGC reference: the loudest
   display bin, followed upwards with a 120 ms time constant, held 1.5 s, then
   released at 3 dB/s, clamped to −58…+24 dB. The reference maps to 0.86 with
   a 50 dB range below and a soft knee above 0.78. `sensitivity` is a gain on
   top. A noise gate (RMS < −62 dBFS, 6 dB soft knee) darkens the display and
   freezes the AGC, so hiss never animates and silence is not amplified.
3. **Smoothing.** Attack/decay are exponential in seconds, independent of the
   tick rate: `tau = 55 ms * x / (1 - x)` for the 0..1 config values. The
   default attack is 0 (instant: any rise smoothing delays the picture) and
   the default decay 0.5 gives 55 ms. Peak caps hold 120 ms and
   then fall with constant acceleration.
4. **Bands / energy.** Band energy = mean of the display bins in the band
   (`sonolux_core::audio::bands`) × 1.5 with a soft knee; `energy` = weighted
   band mean (bass 0.30, low-mid 0.20, mid 0.20, high-mid 0.15, treble 0.15)
   × 2.3, soft knee. Dense loud mixes sit around 0.8–0.9, calm passages low.
   **Stereo** (`analyzer/stereo.rs`): `energy_left` and `energy_right` are
   `energy` computed from each channel's display bins alone. `balance` =
   `(R - L) / (R + L)` of the RMS amplitudes of the newest block (the same
   block as the gate), times the gate, smoothed with 40 ms: −1 hard left, a
   linear 60 % right pan 0.6, 0 for centred sound and silence. `width` =
   `1 − correlation` of that block, clamped to 0..1 and smoothed with 200 ms;
   a block whose quieter channel is 40 dB down counts as one-sided (width 0).
5. **Onsets and beats** (`analyzer/onset.rs`, fixed 100 Hz hop, independent
   of the render rate). 21 ms Hann frames; log-compressed magnitudes
   `ln(1 + 10·|X|/ref)` with `ref` = recent loudest bin (falls 3 dB/s); flux
   against the frame 3 hops earlier, max-filtered over ±1 bin (pitch sweeps
   and vibrato are not onsets). Beat ODF = low-band (< 180 Hz) flux + 0.25 ×
   the rest. A beat fires when the ODF rises above a threshold that is the
   maximum of: mean + 1.6·std of the last second, an absolute floor, and an
   "echo" of the previous beat (100 % of its strength decaying with 350 ms).
   Once a tempo is known, the threshold is doubled for onsets between expected
   beats. Minimum spacing 250 ms unless the new onset is twice as strong.
   `beat_sensitivity` divides k and the floor. Firing on the rise (not the
   peak) keeps latency at ~20–35 ms at 60 fps.
   **Drums** (`analyzer/drums.rs`, same hop and rises). Mean rise per bin
   in three bands: kick 35–150 Hz, snare 1.2–5 kHz, hi-hat 7–16 kHz. A hit
   fires on the upward crossing of a threshold: mean + 1.6·std of the last
   second for the kick (loud kicks lift the bar, so the bass note after a
   kick does not count), median + k·(1.4826·MAD) of the last half second
   for snare (k 4) and hat (k 3), so quiet hats between loud kick clicks
   still count and a riser's noise leaves the bar soon after a drop starts;
   above a floor and a decaying echo of the previous hit. Snare and hat hits
   also need the rise spread across the band (45 % and 35 % of its bins:
   noise, not a note's harmonics); a hit fires on the first hop of a run
   above the threshold where that holds, within two hops. A kick's click
   rises across the snare band about as much as a snare's first hop, so a
   snare crossing on its first rising hop while the kick band rises waits
   one hop and counts only if the band still rises by 60 % of it (a
   snare ≈ 1, a click ≈ 0.3); one already rising for two hops counts at
   once. Each hit sets a pulse to 0.4–1 by its height over the threshold,
   and always at least 0.5 above the pulse it replaces (up to 1), so every
   hit is a jump presets can find, also a soft hit right after a loud one;
   it decays with 110 / 140 / 50 ms. On
   `tools/gen_test_song.py`'s song: kick 95 % found, 88 % real (the rest are
   bass notes), 23 ms; snare 96 %, 100 %, 19 ms; hat 98 %, 100 %, 10 ms
   (`examples/drums.rs`). Off-beat bass notes can count as kicks, and bright
   synth plucks as hats.
   **Notes and noise** (`analyzer/notes.rs`, same hop, own window). A
   2048-sample window at 48 kHz (~43 ms, the spectrum's low-latency shape,
   so ~10 ms behind) resolves harmonics between 180 Hz and 5 kHz. Rise per
   bin against the max-filtered spectrum two hops back. A note makes a few
   bins rise sharply, noise many a little: the note flux is the mean rise
   of the band's top 10 % of bins, and those bins must hold at least 45 %
   of the band's rise. A note fires on the upward crossing of median +
   2·MAD (as a std) of the last second, above a floor of 0.08 and an echo
   of the previous note (50 %, 60 ms), at least 60 ms apart, on the first
   hop of a run above the threshold where the concentration holds (within
   two hops: a loud attack spreads its rise for a hop); lasting noise
   raises the bar (×(1 + 1.5·noise)), because noise makes a few random
   bins rise sharply too. Pitch: the lowest spectral peak that rose by at
   least half the largest peak rise (usually the fundamental), refined
   between bins. The pulse jumps like a drum's and decays with 150 ms. On
   `tools/gen_test_song.py`'s breakdown arpeggio (a note every 125 ms):
   75 % found and none false
   (`examples/notes.rs`); misses are mostly a note an octave below the one
   before it, whose harmonics were already sounding. The noise level is
   the spectral flatness of 1–12 kHz (0.12 → 0, 0.45 → 1) times that
   band's loudness, rising with 0.3 s and falling with 0.5 s: about 0.1
   under drums, up to 1 at the top of the riser.
6. **Tempo** (`analyzer/tempo.rs`). Every 0.5 s: autocorrelation (via FFT) of
   the last 7.7 s of beat ODF; candidate periods for 70–180 BPM scored with
   their 2× and 4× multiples and a mild preference around 120 BPM; half-lag
   check against octave errors; refinement from the 4× multiple. Hysteresis:
   small drifts are smoothed, a different tempo needs 3 agreeing estimates
   (8 if it is an octave or 3:2 away). Estimates are only made when at least
   4 beats fell inside the window, so beatless music (pads, ambient) reports
   `bpm = 0`. Forgotten after 8 s of full silence.
7. **music_time.** `rate = (0.25 · 12^drive)^music_time_reactivity`, with
   `drive = energy · (0.75 + 0.5 · beat_activity)`, smoothed with a 0.6 s time
   constant (no jumps): ~0.25× in quiet passages, ~2–3× in loud rhythmic
   ones; `reactivity = 0` is a plain clock.
8. **silence.** Below the gate for `silence_threshold_secs` → ramps to 1 over
   1.5 s (ease-out, ≥ 0.9 after 0.9 s); back to 0 within 0.18 s.
9. **Waveforms.** 1024 samples per channel, starting at a rising zero crossing
   of a 250 Hz low-passed mono copy (its group delay is compensated),
   gain-normalised against a decaying peak.

## Measuring latency

`examples/latency.rs` simulates a session: audio arrives in PipeWire-sized
chunks when it is captured, the analyzer runs once per frame, and 40 tone
bursts (60 Hz plus 6 kHz) start at random moments. It prints, per feature,
the mean and worst time from a burst's start to the first frame where the
feature is halfway to its level 250 ms in, and the analysis part (minus the
mean chunk and frame waits). It also prints how many display bins a pure
60 Hz and 1 kHz tone light (sharpness) and the frame-to-frame change on
steady noise (flicker).

```console
$ cargo run --release -p sonolux-audio --example latency -- 60            # fps
$ cargo run --release -p sonolux-audio --example latency -- 30 1024 fft=4096 attack=0.35 decay=0.82
```

December 2026, 60 fps, 1024-sample chunks (analysis part only):

| Settings | Spectrum at 60 Hz | `bass` | Beat |
|---|---|---|---|
| Hann 4096, attack 0.35 (old defaults) | 42 ms | 22 ms | 9 ms |
| Hann 4096, attack 0 | 23 ms | 15 ms | 9 ms |
| Low-latency 8192, attack 0 (defaults) | 11 ms | 5 ms | 9 ms |

`analyzer::tests::sounds_show_within_a_frame_or_two` keeps the defaults
there (mean under 25 ms including the frame wait).

## Live capture test (QA recipe)

Repeatable in a container or VM without audio hardware, as root or a normal
user. Everything runs in a private runtime directory, so it does not touch a
desktop session. Run from the repository root.

```sh
cargo build -p sonolux-audio --examples
python3 tools/gen_test_song.py                    # tools/out/test-song.wav
METER=target/debug/examples/meter
SONG=tools/out/test-song.wav

# 1. Private session: runtime dir, D-Bus, PipeWire + WirePlumber + pipewire-pulse.
#    Only processes started here are stopped later (by PID), so a desktop
#    session on the same machine is left alone.
export XDG_RUNTIME_DIR=$(mktemp -d); chmod 700 "$XDG_RUNTIME_DIR"
export DBUS_SESSION_BUS_ADDRESS=unix:path=$XDG_RUNTIME_DIR/bus
dbus-daemon --session --fork --address="$DBUS_SESSION_BUS_ADDRESS" --print-pid > "$XDG_RUNTIME_DIR/dbus.pid"
# WirePlumber 0.4 exits without systemd-logind (containers): disable the
# Bluetooth monitors that load it.
export XDG_CONFIG_HOME=$XDG_RUNTIME_DIR/config
mkdir -p "$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d"
printf 'bluez_monitor.enabled = false\nbluez_midi_monitor.enabled = false\n' \
  > "$XDG_CONFIG_HOME/wireplumber/bluetooth.lua.d/51-no-bluetooth.lua"
start_pipewire() {
  pipewire > "$XDG_RUNTIME_DIR/pipewire.log" 2>&1 & PW=$!
  sleep 1
  wireplumber > "$XDG_RUNTIME_DIR/wireplumber.log" 2>&1 & WP=$!
  pipewire-pulse > "$XDG_RUNTIME_DIR/pipewire-pulse.log" 2>&1 & PWP=$!
  sleep 2
  # 2. A null sink as the default output (no sound card needed).
  pactl load-module module-null-sink sink_name=qa_sink sink_properties=device.description=QASink
  sleep 1; pactl set-default-sink qa_sink
}
stop_pipewire() { kill $WP $PWP $PW; wait $WP $PWP $PW 2>/dev/null; }
start_pipewire
$METER --list            # pipewire + pulse available; qa_sink.monitor [monitor] [default]

# 3. Native PipeWire, then PulseAudio protocol (pipewire-pulse), each while
#    the song plays. Expect state Playing, 48000Hz/2ch, energy ~0.6-0.9 and
#    two beats per second from ~7 s, bpm ~120 from ~9 s.
(sleep 1; pw-play "$SONG") & $METER --backend pipewire --plain --seconds 20
(sleep 1; paplay "$SONG") & $METER --backend pulse --plain --seconds 20
wait

# 4. Follow the default output: start capturing, switch the default sink,
#    play into the new sink. Both must report Playing with energy > 0
#    (the pulse backend also prints the new monitor's name).
pactl load-module module-null-sink sink_name=qa_sink2
$METER --backend pipewire --plain --seconds 14 > "$XDG_RUNTIME_DIR/follow-pipewire.log" &
$METER --backend pulse --plain --seconds 14 > "$XDG_RUNTIME_DIR/follow-pulse.log" &
sleep 3; pactl set-default-sink qa_sink2
sleep 1; paplay --device=qa_sink2 "$SONG" & PLAY=$!
sleep 11; kill $PLAY; wait
pactl set-default-sink qa_sink

# 5. Resilience: stop the server during capture; expect Error(..), then
#    Playing again after the restart (reconnect backoff is at most 10 s).
$METER --backend pipewire --plain --seconds 25 & M=$!
sleep 3; stop_pipewire
sleep 4; start_pipewire
pw-play "$SONG" & PLAY=$!
wait $M; kill $PLAY

# 6. Standalone PulseAudio (no PipeWire), on its own socket.
mkdir -p "$XDG_RUNTIME_DIR/pa"
PULSE_RUNTIME_PATH=$XDG_RUNTIME_DIR/pa pulseaudio --daemonize=no -n --use-pid-file=false \
  --exit-idle-time=-1 -L "module-native-protocol-unix socket=$XDG_RUNTIME_DIR/pa/native auth-anonymous=1" \
  -L "module-null-sink sink_name=pa_sink" > "$XDG_RUNTIME_DIR/pulseaudio.log" 2>&1 & PA=$!
sleep 2
(export PULSE_SERVER=unix:$XDG_RUNTIME_DIR/pa/native
 (sleep 1; paplay "$SONG") & $METER --backend pulse --plain --seconds 16; wait)

# 7. FIFO (MPD style): a real-time writer, a gap, a second writer.
mkfifo "$XDG_RUNTIME_DIR/qa.fifo"
$METER --backend fifo --fifo "$XDG_RUNTIME_DIR/qa.fifo" --plain --seconds 22 & M=$!
sleep 2; ffmpeg -loglevel error -re -ss 6 -i "$SONG" -t 6 -f s16le -ar 44100 -ac 2 - > "$XDG_RUNTIME_DIR/qa.fifo"
sleep 4; ffmpeg -loglevel error -re -ss 30 -i "$SONG" -t 6 -f s16le -ar 44100 -ac 2 - > "$XDG_RUNTIME_DIR/qa.fifo"
wait $M   # Playing / Silent (silence -> 1) / Playing again; no CPU while idle

# 8. Clean up everything started above.
stop_pipewire; kill $PA; kill "$(cat "$XDG_RUNTIME_DIR/dbus.pid")"
rm -rf "$XDG_RUNTIME_DIR"
```

Idle CPU of the capture thread can be read from
`/proc/<pid>/task/<tid>/stat` (fields 14 + 15) for the thread named
`sonolux-audio-*`.

## Verification

* `cargo test -p sonolux-audio`: unit tests (bin positions, stereo
  separation, frame-rate independence 30 vs 144 Hz, NaN/inf/DC/clipping/
  denormals, AGC −30 vs −6 dB, chunking, no allocations in the hot path) and
  `tests/song.rs`, which checks the analysis of the generated test song
  (`python3 tools/gen_test_song.py`; skipped with a message if missing)
  against its known structure.
* `cargo run -p sonolux-audio --example bench` times `update()`.
* `cargo run -p sonolux-audio --example meter -- --backend synthetic` shows a
  live terminal meter (`--plain` prints lines, `--list` lists backends and
  sources).
