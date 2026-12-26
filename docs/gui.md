# Using the control panel

The control panel is a small window for people who would rather click than type. Open it from your application menu ("Sonolux"), or run `sonolux-gui` (or `sonolux gui`) in a terminal. It follows your desktop's light or dark style, or you can pick one in Settings.

The panel does not draw anything itself. It talks to the Sonolux background service, the same one the command line controls, so the two are always in sync. If you switch visualizations from a keyboard shortcut, the panel notices.

## If Sonolux is not running

When no service answers, the panel says so and offers two buttons:

![The "Sonolux isn't running" screen with a Start Sonolux button and a Start at login button](_static/gui/not-running.png)

* **Start Sonolux** launches the background service for this session.
* **Start at login** also makes it start with every login (the same as `sonolux service enable`).

Settings still work while Sonolux is stopped; they are saved to your config file and picked up at the next start.

## The six pages

Use the sidebar, or `Ctrl+1` to `Ctrl+6`.

### Now playing

![The Now playing page: Aurora, kept, with transport buttons and the Keep pin, live level meters and desktop layer controls](_static/gui/now-playing.png)

* The big card shows the current visualization, its category, whether it is **desktop-ready**, and a small dot gauge for how demanding it is.
* **Previous, Pause/Play, Next and Random** do what they say. **Full screen** opens this visualization full screen on your primary monitor.
* **Keep** (the pin) leaves this visualization on: the playlist stops changing it, and the card says *Kept*. Switching by hand while kept (here, in the Gallery or with a key) keeps the new one. Click the pin again to let the playlist change it. Instances from your config file remember what they keep there.
* **Live audio** shows what Sonolux hears: bass, mids and treble meters (with falling peak marks) and a ring for beat and energy. It is the quickest way to see whether audio capture works. If it says it cannot hear anything, see {doc}`audio`.
* **Desktop layer** adjusts the opacity and the colours of the selected instance.

At the top right, the instance picker chooses whether buttons affect *all instances* or just one.

### Gallery

![The Gallery page with search box, category filters and thumbnails](_static/gui/gallery.png)

Every visualization as a thumbnail. Click one to show it on every instance (or on the one chosen in the picker). The arrow at the top right reads your visualizations again after you add or change your own ({doc}`custom-presets`). Use the search box (`Ctrl+F`) and the filter chips *All*, *Classic*, *Retro*, *Modern* and *Desktop-ready*. The *Desktop-ready* pill on a card says it can run as a transparent desktop layer; the dots show its GPU cost (the legend under the filters explains them). When the cards would switch only desktop layers, visualizations that are not desktop-ready are dimmed and marked *Window or full screen only*: their opaque background would cover the desktop. Open them with the full-screen button on the card, or edit the instance (the pencil on the Instances page) and switch on *Allow opaque visualizations*. The same gallery, with every parameter documented, is in {doc}`visualizations/index`.

### Instances

![The Instances page listing the running instance, with a section to open a visualizer full screen or in a window](_static/gui/instances.png)

An *instance* is one visualizer on one or more screens. Here you can

* see each running instance, whether it is **Live**, **Paused** or **Resting** (quiet music), and pause or stop it. A red **No output** badge means the instance cannot draw; hover over it to read why ("Cannot draw: ...");
* give each running visualizer a picture to draw on, in its **Picture** row: *None*, *My wallpaper* (your desktop's, followed when it changes) or *Choose…*, which opens your desktop's file chooser (through the desktop portal, or zenity or kdialog). With a picture, a **Fit** row offers *Fill*, *Whole picture*, *Stretch* and *Center*. Changes apply at once and are saved for instances from your config file;
* choose where each running desktop visualizer sits, in its **Position** row: *On top* (above your windows, click-through), *On the desktop* (behind your windows) or *Above everything* (even full-screen video and games, and over the taskbar). Hover over a chip to read what it does. A click applies at once, and for instances from your config file it is saved there too. If the layer is *With the wallpaper*, no chip is selected and the name is shown next to them. The placement line reads like "Along the bottom edge, 35% tall, on top";
* **edit** a running desktop visualizer with the pencil on its card: the same form as for adding one, filled in with its screen, position, size, layer, opacity, halo, click-through, margins and whether opaque visualizations are allowed. **Save** applies the changes at once, without stopping it: the visualization, its picture and its settings stay, and only a new position, size or layer redraws it. Its name cannot change. *Start with Sonolux* says whether it is saved in your config file: the change is written there too, or the instance is taken out of the file (it keeps running until you stop it);

![Editing a running instance: the same form, filled in, with a Save button](_static/gui/edit-instance.png)

* start or remove instances **saved** in your config but not currently running;
* **Add desktop instance**, which opens this dialog:

![The "Add a desktop instance" dialog with name, screen, position and size](_static/gui/add-instance.png)

  Pick a name (this is what `sonolux next --instance NAME` uses), the screen, where on the screen it sits (click one of the nine spots, or *Whole screen*), its size, and its layer. The layer choices are in plain words: *On top* (the default: above your windows, click-through), *On the desktop* (behind your windows), *With the wallpaper* and *Above everything* (even full-screen video and games). More about these in {doc}`desktop-mode`.
* open a **full screen** visualizer on any monitor, or one **in a window** of its own.

### Tune

![The Tune page with the palettes, from the visualization's own to a colour of your own](_static/gui/tune.png)

Pick a colour palette for the selected instance: *Preset's own*, *Auto* (a slow drift through all palettes), *Desktop accent*, any of the {doc}`built-in palettes <visualizations/palettes>`, or *Your own colour*, which makes a palette from a colour you pick. Below the palettes, every parameter of the current visualization appears as a slider or switch, with *Save as default* (writes it to your config) and *Reset all*.

### Usage

![The Usage page: the processor share now, CPU time over the last 24 hours, time spent drawing, and a bar chart hour by hour, split into Bars, Edge Glow, Aurora, other visualizations and time not drawing](_static/gui/usage.png)

How much of your computer's processor Sonolux has used, like a laptop's battery history. Switch between the **last 24 hours** (one bar per hour) and the **last 7 days** (one bar per day).

* At the top: what it uses **now**, the CPU time over the period with the average share of the processor, and how long it was **drawing**, with how much of that was software rendering.
* The chart shows the share of the processor, coloured by visualization. Hover over a bar for its details. The current hour or day is paler: it is not over yet.
* **By visualization** splits the time among the visualizations. *Not drawing* is the time spent waiting for sound or paused. The split is an estimate: each moment's processor time is shared among what was drawing then.
* **Using less** suggests what to change, with a button to the Performance settings.

* **This history** switches the history off and deletes what was saved. It is kept on your computer only, for 8 days ({ref}`usage-history`).

While Sonolux is stopped, the page shows the saved history. The same figures are in `sonolux usage` ({doc}`cli`).

### Settings

![The Settings page](_static/gui/settings.png)

Settings are grouped in plain language, and each change is saved to your config file straight away, keeping your comments and any keys the panel does not know about.

| Section | What you can set | Config keys |
|---|---|---|
| Startup | Start at login, stop or start Sonolux now | (the service) |
| Audio | *Source* (where Sonolux listens) and *Device*. With the source *Named pipe*: *Pipe* and *Pipe sample rate*. With *Audio file*: *File* | `audio.backend`, `audio.device`, `audio.fifo_path`, `audio.fifo_sample_rate`, `audio.file` |
| Response | *Sensitivity*, *Level automatically*, *Smoothing* (how gently the visuals fall back), *Beat sensitivity* | `analysis.sensitivity`, `analysis.auto_gain`, `analysis.decay`, `analysis.beat_sensitivity` |
| Performance | *Use the GPU*, *Desktop frame rate*, *Frame rate limit*, *Render scale*, *High-DPI screens*, *Rest after silence*, *Pause behind full-screen apps* | `render.gpu`, `render.desktop_fps`, `render.fps`, `render.render_scale`, `render.hidpi`, `render.silence_timeout`, `render.pause_on_fullscreen_app` |
| Look | *Palette* (with *Your own colour*), *Custom glow*, *Saturation*, *Transition* (the crossfade between visualizations), *Show preset names* | `render.palette`, `render.post.bloom`, `render.post.saturation`, `render.transition_secs`, `render.osd` |
| Playlist | *Change preset every*, *Shuffle*, *Change on the beat*, *Take turns with* (which visualizations; see below) | `playlist.duration_secs`, `playlist.shuffle`, `playlist.switch_on_beat`, `playlist.presets`, `playlist.exclude` |
| Advanced (folded away) | *Custom vignette*, *Custom film grain*, *Custom colour fringes* | `render.post.vignette`, `render.post.grain`, `render.post.chromatic_aberration` |
| | *Lowest* and *Highest frequency*, *Analysis window*, *Soften the rise*, *Speed up with the music*, *Silence begins after* | `analysis.min_freq`, `analysis.max_freq`, `analysis.fft_size`, `analysis.attack`, `analysis.music_time_reactivity`, `analysis.silence_threshold_secs` |
| | *Capture rate*, *Capture delay*, *Wait for the screen (vsync)*, *Listen while resting* | `audio.sample_rate`, `audio.latency_ms`, `render.vsync`, `render.idle_poll_hz` |
| This window | Light, dark or system appearance | (the panel only) |

The usage history (`usage.history`) has its switch on the *Usage* page, and the saved visualizers (`[[instance]]`) are on the *Instances* page. `default_instance` looks after itself: the panel turns it off when you remove the last instance.

*Take turns with* chooses what the playlist plays. *Selection* is a varied set that suits each place, *Every one* is all of them, and *My own* is a list you put together, starting with the visualization that is on now. Below it, each visualization is a chip: lit ones take their turn, and a click takes one out or brings it back.

*Use the GPU* is on by default (`gpu = "auto"`): Sonolux draws with the GPU your desktop uses, on a laptop with two usually the built-in one (see {ref}`which-gpu`). Switch it off to draw on the processor and leave the GPU alone; this costs CPU time. The change applies at once: the visualizer restarts itself in place and keeps your instances. Under the toggle the panel says what the visualizer draws on, for example "Drawing on the GPU (AMD Radeon RX 6600 ...)." or "Drawing on the processor (llvmpipe ...).", and shows any problem. If the GPU fails while the toggle is on, Sonolux moves to the processor by itself and says so here; see {doc}`troubleshooting`.

On {doc}`Windows <windows>`, which chooses the graphics card for each program itself, a *Graphics card* button opens the Windows settings for that instead, and *High-DPI screens* and the named pipe are not there.

*Open config file* edits the file directly; see {doc}`configuration`. If the file has a mistake, the panel shows it and offers *Check again*.

(gui-and-cli)=
## What the panel and the command line share

Everything you can switch in the panel also has a command, and the other way round: settings are `sonolux config set KEY VALUE` with the keys from the table above, the Instances page is `sonolux instance`, and Tune is `sonolux param` and `sonolux palette` ({doc}`cli`). Both edit the same config file.

A few things are for the command line only, because they are jobs rather than settings: checking your system (`sonolux doctor`), rendering videos and pictures (`sonolux render`), installing the desktop wallpaper plugins (`sonolux wallpaper`), choosing how the background service is installed (`sonolux service enable --xdg`), and the exact forms of an instance that few people need (a size in pixels, or the X11 window type, with `sonolux instance edit`).

## Keyboard shortcuts

| Key | Action |
|---|---|
| `N` or `Right` | Next visualization |
| `Left` | Previous visualization |
| `R` | Random visualization |
| `Space` or `P` | Pause or resume |
| `F` | Open full screen |
| `K` | Keep this visualization, or let the playlist change it again |
| `Ctrl+1` to `Ctrl+6` | Switch page |
| `Ctrl+F` | Search the gallery |
| `Tab` | Move between controls |

The letter keys only act when you are not typing in a text box, and `Space` and the arrow keys only while no control has the keyboard focus (they work the focused button or slider otherwise). A visualizer's own window uses the same keys for the same things ({doc}`fullscreen-mode`).
