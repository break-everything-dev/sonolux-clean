# Using the command line

Everything in Sonolux is scriptable. There is one program, `sonolux`, with a handful of commands. Run `sonolux --help` for the overview and `sonolux <command> --help` for any command's details; the same text is available as man pages (`man sonolux`, `man sonolux-render`, ...) if you installed with `tools/install.sh`.

Commands fall into three groups:

* **Control commands** (`next`, `set`, `pause`, ...) talk to the running background daemon and return immediately.
* **Run commands** (`run`, `daemon`, `fullscreen`, `render`) start something.
* **Setup commands** (`config`, `service`, `doctor`, `completions`, `man`) look after your installation.

## Options that work everywhere

| Option | Meaning |
|---|---|
| `--config PATH` (or `SONOLUX_CONFIG`) | Use this config file instead of `~/.config/sonolux/config.toml`. |
| `--socket PATH` (or `SONOLUX_SOCKET`) | Talk to the daemon on this socket instead of the default one. Useful for running a second, separate daemon. |
| `--json` | Print machine-readable JSON instead of tables. Handy in scripts. |
| `-i, --instance NAME` | Only affect this instance (control commands). By default they affect every running instance. |
| `--gpu auto\|software` (or `SONOLUX_GPU`) | Choose what draws: `auto` uses the GPU your desktop uses (and falls back to the CPU if it cannot draw), `software` draws on the CPU. Wins over `render.gpu` in the config, also after `sonolux reload`. See {doc}`performance`. |
| `-v` / `-vv` / `-vvv`, `-q` | More or less log output. `RUST_LOG` overrides. |

**Exit codes:** `0` success, `1` the command failed (the message says why), `2` a usage error, `3` there is no daemon to talk to, `4` a daemon is already running, `5` the config file is invalid (`run` and `daemon` refuse to start; `sonolux config check` lists every problem), `6` the display server went away while running, `7` nothing can draw, not even on the CPU (`run`, `daemon` and `render`; with `--json` the error kind is `no_graphics`). The systemd service does not restart on 4 or 5, and retries 7 only a few times.

## Control commands

These need the daemon: start it with `sonolux service enable` (now and at every login) or `sonolux daemon`. If it is not running, they say so and exit with code 3. (`sonolux list presets`, `list palettes`, `list outputs` and `list sources` also work without it.) With `--json`, errors are printed on standard output too, as `{"error": {"kind": "...", "message": "..."}}`, with the same exit code.

### Which instance? (`-i`)

An *instance* is one running visualizer: your desktop layer, a full-screen view, a window. `sonolux list instances` shows them. **A control command without `-i NAME` (or `--instance NAME`) acts on every running instance.** That is usually what you want with one instance, and a surprise when you also have a full-screen view open. When it changed more than one, the command says so:

```console
$ sonolux next
desktop: Polygon Shards (polygon-shards)
fullscreen: Galaxy (galaxy)
applied to 2 instances (desktop, fullscreen); use -i NAME to pick one
$ sonolux next -i fullscreen       # only the full-screen view
```

`-i` goes after the command (`sonolux set aurora -i desktop`), and every control command takes it: `next`, `prev`, `random`, `set`, `keep`, `param`, `palette`, `opacity`, `layer`, `pause`, `resume`, `toggle`. `--help` on any of them repeats the rule.

### Switching visualizations

```console
$ sonolux next                     # the next one in the playlist
desktop: Polygon Shards (polygon-shards)
$ sonolux prev                     # back one (alias: previous)
$ sonolux random
$ sonolux set aurora               # a specific one, by id
desktop: Aurora (aurora)
$ sonolux set aurora -i desktop    # only on the instance called "desktop"
```

Ids are listed by `sonolux list presets`. The {doc}`gallery <visualizations/index>` shows them all.

A visualization you switch to only stays until the playlist's next turn (every minute by default). To leave one on, **keep** it:

```console
$ sonolux keep                     # keep what each instance shows now
desktop: keeping Aurora (aurora)
Saved in ~/.config/sonolux/config.toml.
$ sonolux set galaxy --keep        # switch and keep, in one go
$ sonolux next                     # while kept, a switch by hand keeps the new one
desktop: Galaxy (galaxy), kept
$ sonolux keep --off               # let the playlist change it again
desktop: Galaxy (galaxy), the playlist changes it again
```

An instance from your config file remembers what it keeps there, as its `preset`, so it comes back after a restart; one started on demand keeps it while it runs. `sonolux status` marks kept ones with `(kept)`. The control panel has the same switch (the pin on *Now playing*), and `K` does it in a full-screen view.

### Tuning

```console
$ sonolux param --list             # what can I change? ranges, defaults and current values
desktop: wax-lamp
PARAM    RANGE       DEFAULT  NOW   DESCRIPTION
heat     0.3..2.5    1        1     How strongly the music heats the wax (how lively the blobs are)
blobs    3..14       9        9     Number of wax blobs
glitter  0..1        0.35     0.35  Glitter in the liquid that sparkles with the treble
vessel   true/false  true     true  Show the lamp itself; off lets the wax float freely across the screen
$ sonolux param heat 1.8           # a parameter of the current visualization
$ sonolux param vessel false       # switches take true/false
$ sonolux param tint '#ff8800'     # colour parameters take hex (in presets that have one)
$ sonolux palette ocean            # colour palette: an id, preset | auto | accent, or '#ff8800'
desktop: palette ocean
$ sonolux opacity 0.5              # desktop layers only: 0 invisible .. 1 opaque
desktop: opacity 0.50
```

Parameter changes last until you switch visualization or restart. `--save` keeps them, `--reset` takes them back:

```console
$ sonolux param heat 1.8 --save    # use it whenever this visualization plays
$ sonolux param --save             # the same for everything as it is now
$ sonolux param --reset heat       # back to the visualization's own default
$ sonolux param --reset --save     # all of them, and forget the saved ones
```

Saved values go to `[presets.<id>]` in your config (see {doc}`configuration`). An unknown parameter is refused politely:

```console
$ sonolux param nosuch 1
sonolux: preset "aurora" has no parameter "nosuch" (has: speed, brightness, curtains, scenery)
```

### Where it sits: on top or on the desktop

```console
$ sonolux layer                    # where is each desktop visualizer?
desktop: on top (layer = "top")
$ sonolux layer desktop            # behind your windows, above the wallpaper
$ sonolux layer top -i desktop     # on top of your windows (the default)
```

The values are `top` (on top), `desktop` (on the desktop; `bottom` means the same), `overlay` (above everything, even full-screen apps; X11 window managers treat it like `top`) and `background` (with the wallpaper). Plain words work too: `below`, `behind`, `above`, `wallpaper`, and even `sonolux layer on top` or `sonolux layer on the desktop`. Without `-i`, every desktop visualizer moves.

The change applies at once: the visualizer moves while it runs, in the same process and with the same visualization. It lasts until that visualizer stops, also across `sonolux reload`, unless you change `layer` in the config file meanwhile: then the file wins. To keep it, add `--save`, which writes `layer` into your config file (the control panel always does). Windows and full-screen views cannot be moved, because they stack like any window:

```console
$ sonolux layer desktop -i win
sonolux: "win" is a window: windows and full screen stack like any window
```

See {doc}`desktop-mode` for what each layer means.

### A picture under the visuals

```console
$ sonolux background                          # what each visualizer shows under the visuals
desktop: no background picture
$ sonolux background ~/Pictures/sky.jpg       # PNG, JPEG, WebP or JPEG XL
desktop: ~/Pictures/sky.jpg (cover)
$ sonolux background wallpaper                # your desktop's wallpaper (Plasma, GNOME)
$ sonolux background --fit contain            # cover, contain, stretch or center
$ sonolux background none -i desktop
```

The picture changes at once. For instances defined in your config file it is saved there (`background_image`, `background_fit`); others keep it until they stop. A file that does not exist or is not a picture Sonolux can read is refused, with the reason. See {doc}`desktop-mode`.

### The KDE Plasma wallpaper

```console
$ sonolux wallpaper install                 # then pick "Sonolux" in Plasma's wallpaper settings
$ sonolux wallpaper uninstall
$ sonolux --json wallpaper open test --size 1280x720 --background ~/Pictures/sky.jpg
{"instance":"test","node":87,"serial":1204,"width":1280,"height":720}
$ sonolux wallpaper close test
```

`open` starts (or updates) a `stream` instance: a visualizer without a window, sent as a PipeWire video stream. It answers with the node to show it from, and starts the daemon (with `--no-instances`) when it is not running. Its options are `--size`, `--preset`, `--palette`, `--background`, `--fit` and `--backdrop`, plus two that end the stream by itself: `--owner PID` (or `parent`) stops it 15 seconds after that process ends, and `--expire SECS` stops it when no `open` repeated it in time. The wallpaper uses both. See {doc}`plasma-wallpaper`.

### Pausing

```console
$ sonolux pause                    # uses no CPU or GPU while paused
$ sonolux resume
$ sonolux toggle                   # pause if running, resume if paused
```

### Instances and the full-screen view

```console
$ sonolux fullscreen                       # opaque, on your primary monitor; Esc closes it
$ sonolux fullscreen --output HDMI-A-1 --preset galaxy
$ sonolux fullscreen --fallback-run        # no daemon? run a standalone one instead of failing
$ sonolux start                            # start the first instance in your config
$ sonolux start desktop                    # start an instance defined in your config
$ sonolux start mini --mode window --preset bars    # or invent a new one on the spot
$ sonolux start desktop --layer desktop             # start it behind your windows
$ sonolux stop mini                        # close an instance
```

`--output` takes a monitor connector name as shown by `sonolux list outputs` (for example `DP-1`, `HDMI-A-1`), or `all` / `primary`.

(cli-instances)=
### Saved instances

`sonolux start` shows a visualizer for now. `sonolux instance` works on the saved ones, the `[[instance]]` tables of your config file, like the control panel's *Instances* page:

```console
$ sonolux instance add side anchor=left width=20% preset=mirror-bars
Saved side in ~/.config/sonolux/config.toml and started it. It starts with Sonolux from now on.
$ sonolux instance list
NAME     MODE     MONITOR  PLACE                     STARTS        RUNNING
desktop  desktop  all      bottom 35% high, on top   with Sonolux  yes
side     desktop  all      left 20% wide, on top     with Sonolux  yes
$ sonolux instance edit side layer=desktop backdrop=0.4 margin=0,0,0,40
$ sonolux instance edit desktop autostart=false       # keep it, but start it by hand
$ sonolux instance remove side                        # from the file and from the screen
```

* Settings are `KEY=VALUE` pairs with the keys of an `[[instance]]` table ({ref}`config-instances`). `KEY=` with nothing after it goes back to the default.
* `edit` changes a running visualizer in place, and the config file when the instance is saved there.
* `add --no-start` only saves. These commands also work while Sonolux is not running; then they only change the file.
* A name, key or value that does not exist is refused, and nothing is changed.

### Looking around

```console
$ sonolux status                   # is it running? what is it showing?
Sonolux 0.1.0 · pid 17578 · up 2s
Audio     synthetic · built-in synthetic song (120 BPM) · playing
Platform  headless · none

INSTANCE  MODE     OUTPUTS  PRESET      PALETTE  STATE    FPS  OPACITY
desktop   on top   -        hyperspace  preset   playing  0    1.00
```

For a desktop visualizer the MODE column says `on top`, `desktop` (on the desktop), `overlay` or `wallpaper`. The others show `window` or `fullscreen`. With `--json`, each instance also has a `layer` (older daemons do not send it).

On a real desktop, a Graphics line follows the Platform line. For example `Graphics  GPU · AMD Radeon RX 6600 (radeonsi, navi23, LLVM 19.1.7, DRM 3.61)`. It says what draws: `GPU` with the card's name, or `software` with the reason (`render.gpu = software`, `fallback` after a GPU failure, or `no GPU in use` when the driver only offers a CPU renderer). An instance that cannot draw shows the state `no output`, with a line `<instance>: <problem>` under the table. In `--json` output the status has `graphics` (`requested`, `active`, `renderer`, `software`, `problem`) and each instance has `problem`. See {doc}`troubleshooting`.

```console
$ sonolux list presets             # every visualization (add --json for parameters)
$ sonolux list palettes            # every colour palette
$ sonolux list outputs             # your monitors and their connector names (alias: monitors)
$ sonolux list sources             # what Sonolux can listen to, for `audio.device`
$ sonolux list instances           # what is running
$ sonolux subscribe                # watch events live (alias: events); Ctrl+C to stop
desktop: preset → hyperspace
desktop: paused
$ sonolux subscribe --levels --json --count 5      # stream audio levels, ~15 per second
```

`subscribe` also takes `--count N` (exit after N events) and `--timeout SECS` (exit after that long without one), which is what makes it useful in scripts.

### How much it uses

`sonolux usage` shows how much processor (CPU) time Sonolux used in the last 24 hours and the last 7 days, and on which visualizations, like a laptop's battery history:

```console
$ sonolux usage
Sonolux CPU use (8 CPUs, software rendering)
Now: 1.21 cores, 15% of the CPU, drawing.

Last 24 hours: 2 h 41 min of CPU time, 1.4% of the CPU on average; drew for 3 h 05 min.
  bars                      1 h 37 min    60%
  edge-glow                    58 min    36%
  (not drawing)                 6 min   3.7%

Last 7 days: 9 h 12 min of CPU time, 0.7% of the CPU on average; drew for 11 h 40 min.
  Sun 13 Dec  ███████▍                    1 h 10 min   0.6%
  ...
  Sat 19 Dec  ████████████████████        2 h 41 min   1.7%
```

* `--hours` also lists the last 24 hours hour by hour; `--json` prints the raw figures.
* The times are your computer's local time.
* "of the CPU" is a share of all its cores together; "cores" counts them one by one, so 1.21 cores is a little more than one core kept busy.
* The split by visualization is an estimate: each moment's CPU time is shared among what was drawing then.
* When Sonolux is not running, the command shows the saved history.
* `--clear` deletes the saved history. `history = false` under `[usage]` in the config file keeps none ({ref}`usage-history`).

The control panel shows the same figures as a chart on its *Usage* page. How it is recorded: {doc}`performance`.

### Reloading and quitting

```console
$ sonolux reload                   # re-read the config and the preset folders
$ sonolux reload --presets-only    # only re-scan presets (picks up edited shaders)
$ sonolux quit                     # stop the daemon
```

## Run commands

### `sonolux run`: in the foreground

Runs a visualizer in this terminal, `Ctrl+C` to stop. With no options it runs the first instance from your config. If no daemon is running, this process also answers control commands such as `sonolux next`, which makes it a good way to try things.

```console
$ sonolux run --mode window --preset aurora --watch
$ sonolux run --mode fullscreen --output HDMI-A-1
$ sonolux run --mode window --size 960x540
$ sonolux run --audio-backend file --audio-file song.flac --mode window
$ sonolux run --audio-backend synthetic --mode window      # built-in test song
```

| Option | Meaning |
|---|---|
| `--mode desktop\|window\|fullscreen` | How to show it. |
| `--layer top\|desktop\|overlay\|background` | Desktop mode only: where it sits. The default is `top`. Also accepted by `sonolux start`. |
| `--preset ID` | Show only this one instead of following the playlist. |
| `--output NAME` | Monitor connector, `all` or `primary`. |
| `-i, --instance NAME` | Use this instance from your config (or name the new one). |
| `--audio-backend`, `--audio-file` | Where the sound comes from: `auto`, `pulse`, `pipewire`, `wasapi` (Windows), `fifo`, `file`, `synthetic`. |
| `--size WxH` | Window size for `--mode window`. |
| `--watch` | Reload your own presets automatically whenever their files change. Great while writing shaders. |

In a window or full screen, the {doc}`keys <fullscreen-mode>` work too.

### `sonolux daemon`: the background program

```console
$ sonolux daemon                   # in this terminal
$ sonolux daemon --detach          # return immediately, keep running
$ sonolux daemon --headless        # no windows at all, for tests and CI
$ sonolux daemon --no-instances    # without the visualizers of the config file
$ sonolux daemon --wait-for-display  # no display yet? wait for the session's (the systemd service does)
```

`--wait-for-display` is for the systemd service: with no `WAYLAND_DISPLAY` or `DISPLAY`, the daemon waits until the desktop session tells the systemd user manager its display, then starts with it. See {doc}`background`.

Only one daemon runs per user (a second one exits with code 4). It keeps running even with no visible instance, so `sonolux fullscreen` and `sonolux start` work at any time. Normally you do not start it by hand; see {doc}`background`.

### `sonolux render`: pictures and videos without a screen

Renders visualizations to PNG, GIF, MP4 or WebM from an audio file, with no display needed. Videos need `ffmpeg`. It is great for previews, for wallpapers, and for checking a preset you are writing.

```console
$ sonolux render --preset bars --audio song.wav --start 33 --out bars.png
$ sonolux render --preset aurora --audio song.flac --start 20 --duration 8 --out aurora.mp4
$ sonolux render --preset aurora,pulse-ring --duration 3 --fps 12 --size 480x270 --out clip.gif
$ sonolux render --preset aurora --times 4,14,25.5 --out frames/      # stills at these seconds
$ sonolux render --all --times 4,14 --size 480x270 --out strips/      # every visualization
$ sonolux render --preset bars --transparent --out transparent.png    # keep the alpha channel
$ sonolux render --preset aurora --transparent --backdrop 0.6 --out halo.png    # with the desktop dark halo
$ sonolux render --preset bars --background-image sky.jpg --background-fit contain --out on-sky.png
$ sonolux render --preset bars --palette ocean --param bars=24 --out blue.png
$ sonolux render --thumbnails                                          # the gallery thumbnails
```

Without `--audio` it uses the built-in synthetic test song. With several presets and a file name, the preset id is added (`clip-aurora.gif`, `clip-pulse-ring.gif`); put `{preset}` in the name to choose where. Videos include the audio. Defaults: `--size 960x540`, `--fps 30`, and a `--warmup` before still frames so trails and simulations settle (4.5 s for `--thumbnails`, 1.5 s otherwise).

## Setup commands

### `sonolux config`

```console
$ sonolux config init              # write a commented starting config (--force to overwrite)
$ sonolux config example           # print the commented template (never touches your file)
$ sonolux config path              # where it lives
$ sonolux config show              # the effective settings: your file merged with the defaults
$ sonolux config check             # validate, and warn about unknown keys and bad parameters
$ sonolux config edit              # open in $VISUAL / $EDITOR, then check
```

To change one setting without opening the file:

```console
$ sonolux config get render.desktop_fps
30
$ sonolux config set render.desktop_fps 60
Saved in ~/.config/sonolux/config.toml.
render.desktop_fps takes effect only after a restart:
  systemctl --user restart sonolux
$ sonolux config set playlist.exclude aurora,ink      # a list: separate with commas
$ sonolux config set presets.aurora.speed 1.2         # a visualization's parameter
$ sonolux config unset playlist.exclude               # back to the default
```

The key is the section and the name from the {doc}`configuration`, with dots. The value is checked before anything is written, your comments stay, and a running Sonolux applies the change. For `[[instance]]` tables, use `sonolux instance` ({ref}`cli-instances`).

`config check` is forgiving where it can be. A misspelt key or an unknown preset parameter is only a warning (and is ignored), while a bad value, such as `fps = 0`, is an error:

```console
$ sonolux config check
⚠ unknown key `render.fpz` (ignored)
⚠ [presets.bars]: `bars` has no parameter `bar_count`
✓ config.toml is valid
```

The control panel writes a short config file as soon as you change a setting, so `config init` may find a file already there. It then leaves it alone and points you to `sonolux config example`, which prints the full commented template for you to copy sections from. `--force` replaces your file with the template.

After editing, run `sonolux reload` to apply the changes to the running daemon. A few settings (such as `fps`) need a restart; `reload` then names the restart that applies to you: `systemctl --user restart sonolux` when the systemd service runs the daemon, otherwise `sonolux quit && sonolux daemon --detach`.

### `sonolux service`

Runs Sonolux in the background automatically; see {doc}`background`.

```console
$ sonolux service enable           # start now, and at every login
$ sonolux service enable --no-start    # only from the next login
$ sonolux service disable          # stop, and don't start at login
$ sonolux service install          # just write the unit or autostart entry
$ sonolux service uninstall        # stop, disable and remove it
$ sonolux service status           # installed? enabled? running?
```

Add `--autostart` to use a desktop autostart entry instead of a systemd user service (this is automatic when systemd user sessions are unavailable). On Windows, Sonolux becomes one of your start-up programs instead ({doc}`windows`).

### `sonolux doctor`

Checks your session (X11 or Wayland, compositor), graphics (OpenGL, software rendering), audio (PipeWire, PulseAudio, FIFO), configuration, presets and daemon, and suggests a fix for every problem it finds. The Graphics section shows the `render.gpu` mode, what OpenGL runs on for the screen (checked the way the visualizer connects), whether a CPU renderer is available as the fall-back, what `sonolux render` uses, and, if the daemon runs, what it draws on and any problem. Exits non-zero if something is actually broken.

```console
$ sonolux doctor
Session
  ✓ X11 session (:0) on unknown desktop, window manager unknown
  ⚠ no X11 compositing manager is running: desktop mode cannot be transparent (start picom, or enable compositing in your window manager)
...
Daemon
  · not running
    → start it with `sonolux service enable` (now and at login) or `sonolux daemon`

2 warning(s); Sonolux should work.
```

### Shell completions and man pages

```console
$ sonolux completions bash > ~/.local/share/bash-completion/completions/sonolux
$ sonolux completions zsh  > ~/.local/share/zsh/site-functions/_sonolux
$ sonolux completions fish > ~/.config/fish/completions/sonolux.fish
$ sonolux man ~/.local/share/man/man1       # man pages for every command
```

`tools/install.sh` does this for you. Completions are also available for `elvish` and `powershell`.

### `sonolux gui`

Opens the control panel (`sonolux-gui`). Anything after the command is passed on, for example `sonolux gui --page gallery --theme dark`. See {doc}`gui`.

## What only the control panel has

Its own light or dark appearance, which is about its window and nothing else (`sonolux gui --theme dark` picks one for a run). Everything that affects the visualizers has a command, and {ref}`gui-and-cli` lists the few jobs that only the command line does.
