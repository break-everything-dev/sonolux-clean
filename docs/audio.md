# Audio setup and troubleshooting

Sonolux does not play your music; it **listens** to it. By default it captures the *monitor* of your default output, which is a copy of whatever is going to your speakers or headphones. That means it works with every player, with browsers, games and videos, and needs no plug-in.

## How it chooses a source

With `audio.backend = "auto"` (the default) Sonolux

1. connects to **PipeWire** natively if a PipeWire server answers,
2. else to **PulseAudio**, which also covers PipeWire systems that provide `pipewire-pulse`.

On Windows it listens to the default output through Windows itself (`wasapi`).

Nothing else to configure for most desktops. `sonolux doctor` tells you what it found:

```console
$ sonolux doctor
...
Audio
  · pipewire: no PipeWire server: Creation failed
  · pulse: cannot connect: Access denied
  · fifo: no FIFO at /tmp/mpd.fifo (configure audio.fifo_path)
  ✗ no PipeWire or PulseAudio server answers
    → start your sound server, or set audio.backend = "fifo" (MPD) or "synthetic" to test
```

(That sample is from a machine with no sound server at all. On a normal desktop you will see ticks.) While the daemon runs, `sonolux status` shows the active backend and source, and the control panel's *Now playing* page shows live meters.

If you switch the default output (for example plugging in headphones), Sonolux follows it: both backends re-check the default output and move over.

## PipeWire and PulseAudio

The defaults just work. To pin a backend or a source:

```toml
[audio]
backend = "pipewire"      # or "pulse"
# Optional: follow a specific source instead of the default output.
device = "alsa_output.usb-Example_Speakers-00.analog-stereo.monitor"
```

To find source names:

```console
$ sonolux list sources
```

Names ending in `.monitor` capture what a specific *output* is playing. Other names (a microphone, a line-in) capture that device. With the native PipeWire backend, a name ending in `.monitor` is treated the same way, and other names are looked up as PipeWire node names.

```{tip}
Use the monitor of your *real* output (speakers or headphones), not of a virtual or null sink, unless that is where your player sends its sound.
```

## Windows

`"auto"` and `"wasapi"` are the same there: Sonolux hears what Windows plays on the default output, and moves over when you change it (for example by plugging in headphones). For another one, put its name from `sonolux list sources` in `device`; the name of an input, such as a microphone, works too:

```toml
[audio]
device = "Headphones (USB Audio)"
```

Sound that a program sends to a device in *exclusive* mode (some players offer this) cannot be heard by other programs, Sonolux included.

## MPD (via a FIFO)

If you play music with [MPD](https://www.musicpd.org/), it can feed Sonolux through a named pipe, which keeps working even when no sound server is running. In `mpd.conf` add:

```text
audio_output {
    type    "fifo"
    name    "Sonolux"
    path    "/tmp/mpd.fifo"
    format  "44100:16:2"
}
```

Restart MPD, then tell Sonolux:

```toml
[audio]
backend = "fifo"
fifo_path = "/tmp/mpd.fifo"
fifo_sample_rate = 44100
```

The FIFO carries raw 16-bit stereo samples with no header, so `format` in MPD and `fifo_sample_rate` here must agree. Sonolux keeps its own end of the pipe open, so restarting MPD does not confuse it. If you change the FIFO path, change it on both sides.

## Playing a file, or a test signal

Handy for trying Sonolux without any sound server, or for checking a visualization:

```console
$ sonolux run --mode window --audio-file song.flac        # plays the file through the analyzer
$ sonolux run --mode window --audio-backend synthetic     # a built-in 120 BPM test song
```

`sonolux render` always works from a file (or the built-in song) and needs no audio server.

## When it hears nothing

Work through these in order:

1. **Is something actually playing?** Sonolux idles after `render.silence_timeout` seconds (10 by default) of silence, and the visual fades out. Press play; it wakes within a fraction of a second.
2. **Run `sonolux doctor`.** Look at the *Audio* section. "no PipeWire or PulseAudio server answers" means the sound server is not running or not reachable from where Sonolux runs. If you started Sonolux as a systemd service, check `systemctl --user status pipewire pipewire-pulse` (or `pulseaudio`).
3. **"no monitor of the default output found" / "no monitor sources".** Select an output device in your desktop's sound settings, or set `audio.device` to a monitor name from `sonolux list sources`.
4. **Wrong output.** The visualizer follows the *default* output. If your music plays on another device, change the default in your sound settings, or set `audio.device` to that device's monitor.
5. **Try the other backend.** Set `backend = "pulse"` if native PipeWire misbehaves, or `"pipewire"` if you want to rule out the Pulse layer. Restart the daemon (`sonolux quit`, then `sonolux daemon`) or use `sonolux reload`.
6. **Test without audio.** `sonolux run --mode window --audio-backend synthetic`: if that moves, audio capture is the problem, not drawing.


## It reacts too little, or too much

Tuning knobs, all in `[analysis]` and described in {doc}`configuration`:

| Symptom | Try |
|---|---|
| Quiet music barely moves things | raise `sensitivity` (or press `Up` in a window), keep `auto_gain = true` |
| Everything is jumpy | raise `decay` (Smoothing in the control panel), or lower `sensitivity`; `attack` also smooths, but delays the picture (see below) |
| Misses beats | raise `beat_sensitivity` |
| Sees beats that are not there | lower `beat_sensitivity` |
| Bass looks mushy | raise `fft_size` to 16384 (a little more delay) |
| Motion stays slow in loud parts | raise `music_time_reactivity` |

(latency)=
## How quickly the picture follows the music

Every visualizer is a little behind the sound it shows. With the defaults, from the moment a sound reaches Sonolux to the moment it shows on screen, measured at 60 frames per second:

| Step | Delay | Set by |
|---|---|---|
| The sound server delivers audio in chunks | about 11 ms on average (22 ms chunks) | `audio.latency_ms`, and the sound server |
| Waiting for the next frame | about 8 ms on average at 60 fps, 17 ms at 30 fps | `render.fps`, `render.desktop_fps` |
| Analysis | about 5 ms for levels, 11 ms for the spectrum at 60 Hz, 9 ms for beats | `analysis.fft_size`, `analysis.attack` |
| Drawing and showing the frame | about one frame (17 ms at 60 Hz), plus the compositor | your screen and compositor |

What each setting costs:

* **`attack`** (rise smoothing) delays every rise: 0.35 lags by about 30 ms. The default is 0, instant. `sonolux doctor` warns about it.
* **`decay`** (*Smoothing* in the control panel) only slows the fall after a peak. It never delays a rise.
* **`fft_size`**: the analysis window is shaped so that the newest audio counts the most, so even the default 8192 shows a sound about 10 ms after it arrives. Larger sizes resolve bass better and lag a little more. The previous defaults (a plain 4096-sample window and `attack = 0.35`) showed the spectrum about 30 ms later than now, and levels about 15 ms later.
* **`sensitivity`**, **`auto_gain`** and **`beat_sensitivity`** change how much things move, not when.
* **`desktop_fps`** (30 by default) waits for frames half as often as `fps` (60): on average about 8 ms more. `sonolux doctor` mentions it.
* **`latency_ms`** asks the sound server for chunks of that length. 22 ms matches PipeWire's usual quantum. Lower asks the whole audio graph to run faster, which costs every audio program CPU time and is rarely worth it.

**Capturing from a sink's monitor** (the default) gives Sonolux a head start. The monitor hands Sonolux each chunk in the same graph cycle that sends it towards the speakers, and the output device still buffers it for a while before you hear it: typically 20 to 40 ms on a wired output, and far more on Bluetooth headphones. So the picture is usually only a few milliseconds behind what you hear, well inside the roughly 45 ms by which people start to notice sound leading a picture. With Bluetooth the picture tends to come *before* the sound.

Developers can measure this with `cargo run --release -p sonolux-audio --example latency`.

## How audio is analysed

If you are curious: the audio thread fills a lock-free ring buffer; the main thread takes an FFT with a low-latency window, groups it on a logarithmic frequency axis (30 Hz to 16 kHz by default), applies automatic gain and smoothing, and derives band energies, onsets, beats, kick, snare and hi-hat hits, notes and their pitch, lasting noise (such as a riser), a tempo estimate, and where the sound sits between your speakers (left, right, or spread wide). Visualizations read all of this. The details are in the developer docs: {doc}`dev/audio`.
