//! Command-line interface definition (clap derive).
//!
//! Parsing only: the commands themselves live in [`crate::commands`] and
//! [`crate::app`]. Keeping the definition separate makes it easy to unit-test
//! and to generate completions and man pages from it.

use std::path::PathBuf;

use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use sonolux_core::config::{AudioBackendKind, BackgroundFit, GpuMode, Layer, Mode};
use sonolux_core::preset::ParamValue;

const AFTER_HELP: &str = "\
Examples:
  sonolux service enable          Start the desktop visualizer now and at every login
  sonolux daemon                  Run the background visualizer in this terminal
  sonolux next                    Switch to the next visualization
  sonolux set aurora              Switch to a specific visualization
  sonolux list presets            Show every visualization
  sonolux fullscreen              Open the full-screen visualizer
  sonolux run --mode window --preset bars
                                  Try a visualization in a window
  sonolux render --preset aurora --audio song.flac --duration 10 --out aurora.mp4
                                  Render a video without a display
  sonolux doctor                  Check that everything is set up correctly

Control commands talk to the running daemon; start it with `sonolux daemon`
or `sonolux service enable`. Run `sonolux <command> --help` for details.";

/// Sonolux: sound made light. A music visualizer for your desktop.
#[derive(Debug, Parser)]
#[command(
    name = "sonolux",
    version,
    about = "Sonolux: sound made light. A music visualizer for your desktop.",
    long_about = "Sonolux draws music as light: as a transparent, click-through layer on \
                  top of your windows or on the desktop, in a window, or full screen. It works on Linux \
                  (KDE, GNOME and others; X11 and Wayland) and, as a preview, on Windows.",
    after_help = AFTER_HELP,
    propagate_version = true,
    disable_help_subcommand = true
)]
pub struct Cli {
    /// Options shared by every command.
    #[command(flatten)]
    pub global: GlobalArgs,
    /// What to do.
    #[command(subcommand)]
    pub command: Command,
}

/// Options accepted by every command.
#[derive(Debug, Clone, Default, Args)]
pub struct GlobalArgs {
    /// More log output (-v info, -vv debug, -vvv trace). RUST_LOG overrides this.
    #[arg(short, long, action = ArgAction::Count, global = true)]
    pub verbose: u8,
    /// Only print errors.
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,
    /// Use this config file instead of the usual one (see `sonolux config path`).
    #[arg(long, global = true, env = "SONOLUX_CONFIG", value_name = "PATH")]
    pub config: Option<PathBuf>,
    /// Talk to the daemon on this socket instead of the default one.
    #[arg(long, global = true, env = "SONOLUX_SOCKET", value_name = "PATH")]
    pub socket: Option<PathBuf>,
    /// Print machine-readable JSON instead of tables.
    #[arg(long, global = true)]
    pub json: bool,
    /// Graphics: `auto` draws on the GPU your desktop uses, `software` on
    /// the CPU (leaving the GPU to other programs). Default: render.gpu in
    /// the config.
    #[arg(long, global = true, env = "SONOLUX_GPU", value_name = "MODE", value_parser = parse_gpu)]
    pub gpu: Option<GpuMode>,
}

fn parse_gpu(s: &str) -> Result<GpuMode, String> {
    s.parse()
}

fn parse_backend(s: &str) -> Result<sonolux_platform::BackendChoice, String> {
    s.parse()
}

fn parse_layer(s: &str) -> Result<Layer, String> {
    s.parse()
}

/// Help text appended to every control verb (see `docs/cli.md`, "Which instance?").
macro_rules! targeting {
    () => {
        "Which instance?\n  Without -i/--instance NAME this applies to EVERY running instance\n  \
         (see `sonolux list instances`). Use -i NAME to change just one."
    };
}

/// Which instance a control command affects.
#[derive(Debug, Clone, Default, Args)]
pub struct Target {
    /// Only affect this instance. Without it the command applies to every
    /// running instance.
    #[arg(short, long, value_name = "NAME")]
    pub instance: Option<String>,
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run a visualizer in the foreground (Ctrl+C to stop).
    ///
    /// Without options this runs the first instance from your config (by
    /// default a transparent bar along the bottom of every monitor). If no
    /// daemon is running, this process also answers control commands such as
    /// `sonolux next`.
    #[command(after_help = "Examples:\n  sonolux run --mode window --preset aurora --watch\n  \
                            sonolux run --mode fullscreen --output HDMI-A-1\n  \
                            sonolux run --audio-backend file --audio-file song.flac --mode window")]
    Run(RunArgs),

    /// Run the background daemon: starts the instances from the config and
    /// serves control commands.
    ///
    /// Only one daemon runs per user. It keeps running even with no visible
    /// instance, so `sonolux fullscreen` and `sonolux start` work at any time.
    Daemon(DaemonArgs),

    /// Switch to the next visualization in the playlist.
    #[command(after_help = targeting!())]
    Next(Target),
    /// Switch back to the previous visualization.
    #[command(visible_alias = "previous", after_help = targeting!())]
    Prev(Target),
    /// Switch to a random visualization.
    #[command(after_help = targeting!())]
    Random(Target),
    /// Switch to a specific visualization.
    #[command(after_help = concat!(
        "Example:\n  sonolux set aurora --instance desktop\n\nSee `sonolux list presets` for ids.\n\n",
        targeting!()
    ))]
    Set {
        /// Preset id (see `sonolux list presets`).
        preset: String,
        /// Keep it: the playlist stops changing it (see `sonolux keep`).
        #[arg(long)]
        keep: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Keep the visualization showing now: the playlist stops changing it.
    #[command(after_help = concat!(
        "Switching by hand while kept (next, prev, random, set, the control panel) keeps the new one.\n\
         Instances from the config file remember it there, as their `preset`.\n\n\
         Examples:\n  sonolux keep\n  sonolux keep --off        # let the playlist rotate again\n  \
         sonolux set aurora --keep\n\n",
        targeting!()
    ))]
    Keep {
        /// Let the playlist rotate again.
        #[arg(long)]
        off: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Change a parameter of the current visualization.
    #[command(after_help = concat!(
        "Examples:\n  sonolux param --list\n  sonolux param speed 1.5\n  sonolux param mirror true\n  \
         sonolux param tint '#ff8800'\n  sonolux param speed 1.5 --save   # and use it whenever this one plays\n  \
         sonolux param --reset            # all of them back to the defaults\n\n`sonolux param --list` shows the current preset's parameters.\n\n",
        targeting!()
    ))]
    Param {
        /// Parameter id (leave out, or pass --list, to see them).
        name: Option<String>,
        /// New value: a number, true/false, or a colour like "#ff8800".
        #[arg(value_parser = parse_param_value, allow_hyphen_values = true, requires = "name")]
        value: Option<ParamValue>,
        /// List the parameters of each instance's current visualization, with
        /// their ranges and current values.
        #[arg(long, conflicts_with_all = ["name", "value", "save", "reset"])]
        list: bool,
        /// Put the parameter, or without a name all of them, back to the
        /// visualization's default.
        #[arg(long, conflicts_with = "value")]
        reset: bool,
        /// Save the values shown now as the visualization's defaults, in the
        /// config file.
        #[arg(long)]
        save: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Change the colour palette.
    #[command(after_help = "Values:\n  preset   the visualization's own palette\n  \
                            auto     slowly cycle through palettes\n  accent   follow the desktop accent colour\n  \
                            #rrggbb  a palette made from one colour, e.g. '#ff8800'\n  \
                            <id>     a palette from `sonolux list palettes`")]
    Palette {
        /// `preset`, `auto`, `accent`, a colour like `#ff8800`, or a palette id.
        palette: String,
        #[command(flatten)]
        target: Target,
    },
    /// Pause rendering (uses no CPU or GPU while paused).
    #[command(after_help = targeting!())]
    Pause(Target),
    /// Resume rendering.
    #[command(after_help = targeting!())]
    Resume(Target),
    /// Pause if running, resume if paused.
    #[command(after_help = targeting!())]
    Toggle(Target),
    /// Set the opacity of desktop visualizers.
    Opacity {
        /// Opacity from 0 (invisible) to 1 (opaque).
        #[arg(value_parser = parse_unit_interval)]
        value: f32,
        #[command(flatten)]
        target: Target,
    },
    /// Put desktop visualizers on top of your windows, or on the desktop
    /// behind them. Without a value, show where each one is.
    #[command(after_help = concat!(
        "Layers:\n  top       on top of your windows (click-through), below full-screen apps; the default\n  \
         desktop   on the desktop, behind every window, like a widget\n  \
         overlay   above everything, full-screen apps and the taskbar included (on\n            \
         Wayland; X11 window managers treat it like top)\n  \
         background  with the wallpaper (some desktops cover it)\n\n\
         Lasts until the visualizer stops, or until you change `layer` in the\n\
         config file; --save writes it there.\n\n",
        targeting!()
    ))]
    Layer {
        /// top, desktop, overlay or background (also "on top", "on the desktop").
        #[arg(value_name = "LAYER", num_args = 0..)]
        layer: Vec<String>,
        /// Also save it in the config file, for instances defined there.
        #[arg(long, requires = "layer")]
        save: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Show a picture under the visuals: an image file, your desktop's
    /// wallpaper, or none. Without a value, show each instance's.
    #[command(after_help = concat!(
        "Examples:\n  sonolux background ~/Pictures/mountains.jpg\n  \
         sonolux background wallpaper        your desktop's wallpaper (follows changes)\n  \
         sonolux background --fit contain    the whole picture, with bars around it\n  \
         sonolux background none\n\n\
         Fits:\n  cover     fills the visualizer, cropping the edges (the default)\n  \
         contain   the whole picture, black bars where it does not fill\n  \
         stretch   fills, ignoring the picture's proportions\n  \
         center    actual size, in the middle\n\n\
         Images: PNG, JPEG, WebP and JPEG XL. Saved in the config file for\n\
         instances defined there; other instances keep it until they stop.\n\n",
        targeting!()
    ))]
    Background {
        /// An image file, `wallpaper` for your desktop's, or `none`.
        #[arg(value_name = "IMAGE")]
        image: Option<String>,
        /// How the picture fills the visualizer: cover, contain, stretch or center.
        #[arg(long, value_name = "FIT")]
        fit: Option<BackgroundFit>,
        #[command(flatten)]
        target: Target,
    },
    /// Sonolux as your wallpaper: install the KDE Plasma wallpaper, or
    /// stream a visualizer to it (and to any PipeWire video player).
    #[command(hide = cfg!(windows), after_help = "\
Examples:
  sonolux wallpaper install          then pick \"Sonolux\" in Plasma's wallpaper settings
  sonolux wallpaper open wallpaper-DP-1 --size 2560x1440 --json
  sonolux wallpaper close wallpaper-DP-1

The Plasma wallpaper runs `open` and `close` itself; `open` starts Sonolux
(without the visualizers of your config file) when it is not running.")]
    Wallpaper {
        /// Action.
        #[command(subcommand)]
        action: WallpaperAction,
    },
    /// Internal: let the user choose an image (the control panel's
    /// "Choose…"). Prints the file's path, or nothing when cancelled.
    #[command(hide = true)]
    PickImage {
        /// Title of the file chooser.
        #[arg(long, default_value = "Choose a background picture")]
        title: String,
    },
    /// Open the full-screen visualizer (Esc closes it).
    Fullscreen(FullscreenArgs),
    /// Start an instance from the config (default: the first one), or a new one.
    #[command(
        after_help = "Examples:\n  sonolux start                start the first instance in the config\n  \
                            sonolux start desktop\n  sonolux start --mode fullscreen --output DP-1\n  \
                            sonolux start mini --mode window --preset bars"
    )]
    Start(StartArgs),
    /// Stop (close) an instance.
    Stop {
        /// Instance name (see `sonolux list instances`).
        #[arg(required_unless_present = "instance", conflicts_with = "instance")]
        name: Option<String>,
        #[command(flatten)]
        target: Target,
    },
    /// List, add, change and remove saved visualizers.
    #[command(after_help = "\
Settings are KEY=VALUE pairs, with the keys of an [[instance]] table in the
config file: mode, output, preset, layer, anchor, width, height, margin,
opacity, backdrop, click_through, allow_opaque_presets, background_image,
background_fit, x11_window_type and autostart. An empty value (KEY=) goes
back to the default.

Examples:
  sonolux instance list
  sonolux instance add side anchor=left width=20% preset=mirror-bars
  sonolux instance edit side layer=desktop backdrop=0.4 margin=0,0,0,40
  sonolux instance edit desktop autostart=false
  sonolux instance remove side")]
    Instance {
        /// Action.
        #[command(subcommand)]
        action: InstanceAction,
    },
    /// Show what the daemon is doing.
    Status(Target),
    /// Show how much CPU time the visualizer used over the last day and
    /// week, and on which visualizations.
    #[command(after_help = "Examples:\n  sonolux usage\n  sonolux usage --hours\n  sonolux usage --json")]
    Usage(UsageArgs),
    /// List presets, palettes, monitors or running instances.
    List {
        /// What to list.
        what: ListKind,
        #[command(flatten)]
        target: Target,
    },
    /// Watch the daemon's events (preset changes, pauses, levels...).
    #[command(visible_alias = "events")]
    Subscribe(SubscribeArgs),
    /// Re-read the config file and the preset directories.
    Reload {
        /// Only re-scan presets (picks up edited shaders), keep the config.
        #[arg(long)]
        presets_only: bool,
    },
    /// Stop the daemon and every visualizer it shows (`sonolux stop NAME`
    /// closes just one).
    Quit,
    /// Check whether the daemon answers.
    #[command(hide = true)]
    Ping,

    /// Render presets to images or video without a display.
    Render(Box<RenderArgs>),

    /// Create, show, check or edit the config file.
    Config {
        /// Action.
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Start Sonolux at every login (with systemd or XDG autostart on Linux,
    /// as one of your start-up programs on Windows).
    Service {
        /// Action.
        #[command(subcommand)]
        action: ServiceAction,
    },
    /// Diagnose the session, graphics, audio, config and daemon.
    Doctor,
    /// Internal: can OpenGL draw here right now? Prints JSON (used by the
    /// visualizer to notice a GPU that works again, and by `doctor`).
    #[command(hide = true)]
    ProbeGraphics {
        /// Connect like this backend (layer-shell, wayland or x11).
        #[arg(long, value_name = "NAME", value_parser = parse_backend)]
        backend: Option<sonolux_platform::BackendChoice>,
        /// Prefer a config with alpha (desktop layers).
        #[arg(long)]
        transparent: bool,
        /// Without the display server (as `sonolux render` draws).
        #[arg(long)]
        headless: bool,
    },
    /// Open the control panel (sonolux-gui).
    Gui {
        /// Arguments passed to sonolux-gui.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print a shell completion script.
    #[command(
        after_help = "Example:\n  sonolux completions bash > ~/.local/share/bash-completion/completions/sonolux"
    )]
    Completions {
        /// Shell.
        shell: clap_complete::Shell,
    },
    /// Write man pages into a directory.
    Man {
        /// Output directory (created if missing).
        dir: PathBuf,
    },
}

/// Presentation mode on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ModeArg {
    /// Transparent, click-through layer on the desktop.
    Desktop,
    /// A normal window.
    Window,
    /// Opaque full screen.
    Fullscreen,
}

impl From<ModeArg> for Mode {
    fn from(m: ModeArg) -> Self {
        match m {
            ModeArg::Desktop => Mode::Desktop,
            ModeArg::Window => Mode::Window,
            ModeArg::Fullscreen => Mode::Fullscreen,
        }
    }
}

/// Audio backend on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum AudioBackendArg {
    /// What is playing: PipeWire if available, else PulseAudio; on Windows, WASAPI.
    Auto,
    /// PulseAudio protocol (also pipewire-pulse).
    Pulse,
    /// Native PipeWire.
    Pipewire,
    /// What Windows plays (Windows only).
    Wasapi,
    /// Raw PCM from a named pipe (e.g. MPD).
    Fifo,
    /// An audio file (see --audio-file).
    File,
    /// A generated test signal.
    Synthetic,
}

impl From<AudioBackendArg> for AudioBackendKind {
    fn from(b: AudioBackendArg) -> Self {
        match b {
            AudioBackendArg::Auto => Self::Auto,
            AudioBackendArg::Pulse => Self::Pulse,
            AudioBackendArg::Pipewire => Self::Pipewire,
            AudioBackendArg::Wasapi => Self::Wasapi,
            AudioBackendArg::Fifo => Self::Fifo,
            AudioBackendArg::File => Self::File,
            AudioBackendArg::Synthetic => Self::Synthetic,
        }
    }
}

/// `sonolux run`.
#[derive(Debug, Clone, Default, Args)]
pub struct RunArgs {
    /// How to show the visualizer (default: the instance's mode from the config).
    #[arg(long, value_enum)]
    pub mode: Option<ModeArg>,
    /// Show only this preset (default: follow the playlist).
    #[arg(long, value_name = "ID")]
    pub preset: Option<String>,
    /// Monitor: a connector name like DP-1, `all` or `primary`.
    #[arg(long, value_name = "NAME")]
    pub output: Option<String>,
    /// Desktop mode: `top` (on top of your windows) or `desktop` (behind
    /// them); also `overlay`, `background`.
    #[arg(long, value_name = "LAYER", value_parser = parse_layer)]
    pub layer: Option<Layer>,
    /// Use this instance from the config (or name the new one).
    #[arg(short, long, value_name = "NAME")]
    pub instance: Option<String>,
    /// Audio capture backend.
    #[arg(long, value_enum, value_name = "BACKEND")]
    pub audio_backend: Option<AudioBackendArg>,
    /// Play this audio file through the analyzer (implies --audio-backend file).
    #[arg(long, value_name = "FILE")]
    pub audio_file: Option<PathBuf>,
    /// Window size for --mode window, e.g. 960x540.
    #[arg(long, value_name = "WxH", value_parser = parse_size)]
    pub size: Option<(u32, u32)>,
    /// Reload user presets automatically when their files change.
    #[arg(long)]
    pub watch: bool,
}

/// `sonolux daemon`.
#[derive(Debug, Clone, Default, Args)]
pub struct DaemonArgs {
    /// Return immediately and keep running in the background.
    #[arg(long)]
    pub detach: bool,
    /// No windows at all: only control socket, playlist and audio (for tests and CI).
    #[arg(long)]
    pub headless: bool,
    /// Reload user presets automatically when their files change.
    #[arg(long)]
    pub watch: bool,
    /// Start without the visualizers of the config file (`sonolux start`
    /// starts them later).
    #[arg(long)]
    pub no_instances: bool,
    /// If no display is known yet (no WAYLAND_DISPLAY or DISPLAY), wait until
    /// the desktop session tells the systemd user manager one, then start.
    /// The systemd unit uses this.
    #[arg(long, conflicts_with_all = ["headless", "detach"], hide = cfg!(windows))]
    pub wait_for_display: bool,
}

/// `sonolux fullscreen`.
#[derive(Debug, Clone, Default, Args)]
pub struct FullscreenArgs {
    /// Monitor (default: primary).
    #[arg(long, value_name = "NAME")]
    pub output: Option<String>,
    /// Preset to start with (default: playlist).
    #[arg(long, value_name = "ID")]
    pub preset: Option<String>,
    /// If no daemon is running, run a standalone full-screen visualizer instead of failing.
    #[arg(long)]
    pub fallback_run: bool,
    #[command(flatten)]
    pub target: Target,
}

/// `sonolux start`.
#[derive(Debug, Clone, Default, Args)]
pub struct StartArgs {
    /// Instance from the config, or the name of a new instance (default:
    /// the first instance in the config).
    #[arg(conflicts_with = "instance")]
    pub name: Option<String>,
    /// Mode of a new instance.
    #[arg(long, value_enum)]
    pub mode: Option<ModeArg>,
    /// Monitor: a connector name like DP-1, `all` or `primary`.
    #[arg(long, value_name = "NAME")]
    pub output: Option<String>,
    /// Fixed preset (default: playlist).
    #[arg(long, value_name = "ID")]
    pub preset: Option<String>,
    /// Desktop mode: `top` (on top of your windows) or `desktop` (behind
    /// them); also `overlay`, `background`.
    #[arg(long, value_name = "LAYER", value_parser = parse_layer)]
    pub layer: Option<Layer>,
    #[command(flatten)]
    pub target: Target,
}

/// `sonolux usage`.
#[derive(Debug, Clone, Default, Args)]
pub struct UsageArgs {
    /// Also list the last 24 hours hour by hour.
    #[arg(long)]
    pub hours: bool,
    /// Delete the saved history (`usage.history = false` in the config file
    /// keeps none from now on).
    #[arg(long, conflicts_with = "hours")]
    pub clear: bool,
}

/// `sonolux subscribe`.
#[derive(Debug, Clone, Default, Args)]
pub struct SubscribeArgs {
    /// Also stream audio levels (about 15 per second).
    #[arg(long)]
    pub levels: bool,
    /// Exit after this many events.
    #[arg(long, value_name = "N")]
    pub count: Option<usize>,
    /// Exit after this many seconds without an event.
    #[arg(long, value_name = "SECS", value_parser = parse_timeout)]
    pub timeout: Option<f64>,
    #[command(flatten)]
    pub target: Target,
}

/// What `sonolux list` lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ListKind {
    /// Visualizations.
    Presets,
    /// Colour palettes.
    Palettes,
    /// Monitors.
    #[value(alias = "monitors", alias = "monitor", alias = "output")]
    Outputs,
    /// Sound sources, for `audio.device`.
    Sources,
    /// Running instances.
    Instances,
}

/// `sonolux render`.
#[derive(Debug, Clone, Args)]
#[command(after_help = "\
Output (--out):
  DIR/          PNG frames (frame-00000.png, ...); with --all, one sub-directory per preset
  NAME.png      a single frame at --start
  NAME.mp4|webm|gif
                a video (needs ffmpeg); mp4/webm include the audio
  With --all and a file name, the preset id is added: NAME-<id>.mp4
  (or put {preset} in the name).

Examples:
  sonolux render --preset bars --audio song.wav --start 33 --out bars.png
  sonolux render --preset aurora --audio song.wav --start 20 --duration 8 --out aurora.mp4
  sonolux render --all --audio song.wav --times 4,14,25.5,33,38.5 --size 480x270 --out strips/
  sonolux render --thumbnails")]
pub struct RenderArgs {
    /// Preset id(s), comma-separated.
    #[arg(long, value_name = "ID", value_delimiter = ',', conflicts_with = "all")]
    pub preset: Vec<String>,
    /// Render every preset.
    #[arg(long)]
    pub all: bool,
    /// Audio file to visualize (wav, flac, mp3, ogg). Default: the built-in synthetic test song.
    #[arg(long, value_name = "FILE")]
    pub audio: Option<PathBuf>,
    /// Start time in the audio, seconds (thumbnails default to a lively moment).
    #[arg(long, value_name = "S")]
    pub start: Option<f64>,
    /// Length in seconds (default: 10 for videos and frame directories).
    #[arg(long, value_name = "D")]
    pub duration: Option<f64>,
    /// Frames per second.
    #[arg(long, default_value_t = 30, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=240))]
    pub fps: u32,
    /// Image size.
    #[arg(long, default_value = "960x540", value_name = "WxH", value_parser = parse_size)]
    pub size: (u32, u32),
    /// Render as a transparent desktop layer (keeps alpha in PNG output).
    #[arg(long)]
    pub transparent: bool,
    /// With --transparent or --background-image: a soft dark halo behind
    /// the content, 0 (off) to 1, as the `backdrop` setting does.
    #[arg(long, value_name = "0..1", default_value_t = 0.0, value_parser = parse_unit_interval)]
    pub backdrop: f32,
    /// An image under the visuals (PNG, JPEG, WebP or JPEG XL; `wallpaper`
    /// for the desktop's), as the `background_image` setting does.
    #[arg(long, value_name = "IMAGE")]
    pub background_image: Option<String>,
    /// How the background image fills the frame: cover, contain, stretch or center.
    #[arg(long, value_name = "FIT", default_value = "cover", requires = "background_image")]
    pub background_fit: BackgroundFit,
    /// Output path: a directory, a .png, or a .mp4/.webm/.gif video.
    #[arg(long, value_name = "PATH", required_unless_present = "thumbnails")]
    pub out: Option<PathBuf>,
    /// Write one 384x216 JPEG thumbnail per preset (ID.jpg) into DIR
    /// (default: the cache folder, where the control panel looks).
    #[arg(long, value_name = "DIR", num_args = 0..=1, conflicts_with_all = ["out", "times"])]
    pub thumbnails: Option<Option<PathBuf>>,
    /// Render single frames at these times (seconds, comma-separated) into the --out directory.
    #[arg(long, value_name = "T,T,...", value_delimiter = ',')]
    pub times: Vec<f64>,
    /// Seconds rendered before each still frame so trails and simulations settle
    /// (default: 4.5 for --thumbnails, so a thumbnail shows a preset that has
    /// heard a few bars of music; 1.5 otherwise).
    #[arg(long, value_name = "SECS")]
    pub warmup: Option<f64>,
    /// Palette override (`preset`, `auto`, `accent`, a colour like `#ff8800`, or a palette id).
    #[arg(long, value_name = "ID")]
    pub palette: Option<String>,
    /// Parameter override, e.g. --param speed=1.5 (repeatable).
    #[arg(long = "param", value_name = "NAME=VALUE", value_parser = parse_param_assignment)]
    pub params: Vec<(String, ParamValue)>,
}

/// `sonolux config ...`.
#[derive(Debug, Clone, Subcommand)]
pub enum ConfigAction {
    /// Write a commented default config file (if none exists yet).
    Init {
        /// Overwrite an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Print the commented default config to stdout (never touches your file).
    Example,
    /// Print the config file's path.
    Path,
    /// Print the effective configuration (file merged with defaults).
    Show {
        /// Print the built-in defaults instead.
        #[arg(long)]
        default: bool,
    },
    /// Validate the config file and report unknown keys.
    Check,
    /// Open the config file in $VISUAL / $EDITOR (creating it if needed), then check it.
    Edit,
    /// Print one setting: the file's value, or the default.
    #[command(after_help = "Examples:\n  sonolux config get render.fps\n  sonolux config get render.post")]
    Get {
        /// The key as in the config file, with dots: `render.fps`.
        key: String,
    },
    /// Change one setting in the config file (comments stay) and apply it.
    #[command(after_help = "\
Examples:
  sonolux config set render.desktop_fps 60
  sonolux config set playlist.exclude aurora,ink
  sonolux config set presets.aurora.speed 1.2
  sonolux config set audio.backend pulse

`sonolux config show` prints every key. A running Sonolux applies the change
at once, or says what waits for a restart. For visualizers, see
`sonolux instance`.")]
    Set {
        /// The key as in the config file, with dots: `render.fps`.
        key: String,
        /// The new value; several values of a list are separated by commas.
        #[arg(allow_hyphen_values = true)]
        value: String,
    },
    /// Put one setting back to its default.
    Unset {
        /// The key as in the config file, with dots: `render.fps`.
        key: String,
    },
}

/// `sonolux instance` actions.
#[derive(Debug, Clone, Subcommand)]
pub enum InstanceAction {
    /// List saved and running visualizers.
    List,
    /// Save a new visualizer, and start it if Sonolux runs.
    Add {
        /// Its name.
        name: String,
        /// Settings, as KEY=VALUE.
        #[arg(value_name = "KEY=VALUE", value_parser = parse_setting)]
        settings: Vec<(String, String)>,
        /// Only save it.
        #[arg(long)]
        no_start: bool,
    },
    /// Change a visualizer, in the config file and on screen.
    Edit {
        /// Its name.
        name: String,
        /// Settings, as KEY=VALUE.
        #[arg(value_name = "KEY=VALUE", value_parser = parse_setting, required = true)]
        settings: Vec<(String, String)>,
    },
    /// Remove a visualizer from the config file, and close it.
    Remove {
        /// Its name.
        name: String,
    },
}

fn parse_setting(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_owned(), v.to_owned())),
        _ => Err("expected KEY=VALUE, for example height=40%".into()),
    }
}

/// `sonolux service ...`.
#[derive(Debug, Clone, Subcommand)]
pub enum ServiceAction {
    /// Install the systemd user unit or the XDG autostart entry (on Windows: the start-up entry).
    Install(ServiceOpts),
    /// Stop, disable and remove the service.
    Uninstall(ServiceOpts),
    /// Start the daemon now and at every login.
    Enable {
        #[command(flatten)]
        opts: ServiceOpts,
        /// Only enable for the next login, don't start now.
        #[arg(long)]
        no_start: bool,
    },
    /// Stop the daemon and don't start it at login.
    Disable(ServiceOpts),
    /// Show whether the service is installed, enabled and running.
    Status(ServiceOpts),
}

/// `sonolux wallpaper` actions.
#[derive(Debug, Clone, Subcommand)]
pub enum WallpaperAction {
    /// Install the Sonolux wallpaper for KDE Plasma 6 in your home folder.
    Install,
    /// Remove the Sonolux wallpaper for KDE Plasma from your home folder.
    Uninstall,
    /// Start (or update) a visualizer streamed through PipeWire, and print
    /// the node to show it from. Starts Sonolux if it is not running.
    Open(WallpaperOpenArgs),
    /// Stop a streamed visualizer.
    Close {
        /// Its name.
        name: String,
    },
}

/// `sonolux wallpaper open`.
#[derive(Debug, Clone, Args)]
pub struct WallpaperOpenArgs {
    /// Name of the instance (for example one per screen: wallpaper-DP-1).
    pub name: String,
    /// Frame size in pixels.
    #[arg(long, value_name = "WxH", value_parser = parse_size, default_value = "1920x1080")]
    pub size: (u32, u32),
    /// Show only this visualization (default: the playlist).
    #[arg(long, value_name = "ID")]
    pub preset: Option<String>,
    /// Palette (`preset`, `auto`, `accent`, a colour like `#ff8800`, or a palette id).
    #[arg(long, value_name = "ID")]
    pub palette: Option<String>,
    /// A picture under the visuals: an image file, `wallpaper`, or `none`.
    #[arg(long, value_name = "IMAGE")]
    pub background: Option<String>,
    /// How the picture fills the frame: cover, contain, stretch or center.
    #[arg(long, value_name = "FIT")]
    pub fit: Option<BackgroundFit>,
    /// A soft dark halo behind the visuals, 0 (off) to 1.
    #[arg(long, value_name = "0..1", value_parser = parse_unit_interval)]
    pub backdrop: Option<f32>,
    /// Stop the stream 15 seconds after this process ends: a process id,
    /// or `parent` for the program that ran this command.
    #[arg(long, value_name = "PID|parent")]
    pub owner: Option<String>,
    /// Stop the stream when no `open` for it came for this many seconds
    /// (a viewer repeats `open` while it shows the stream).
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u32).range(10..))]
    pub expire: Option<u32>,
}

/// Options shared by `service` actions.
#[derive(Debug, Clone, Default, Args)]
pub struct ServiceOpts {
    /// Use an XDG autostart entry instead of systemd (automatic when systemd user sessions are unavailable).
    #[arg(long, hide = cfg!(windows))]
    pub autostart: bool,
}

/// Parse `WxH` (e.g. `960x540`).
pub fn parse_size(s: &str) -> Result<(u32, u32), String> {
    let (w, h) =
        s.split_once(['x', 'X']).ok_or_else(|| format!("expected WIDTHxHEIGHT like 960x540, got {s:?}"))?;
    let parse = |v: &str| v.trim().parse::<u32>().ok().filter(|v| (16..=8192).contains(v));
    match (parse(w), parse(h)) {
        (Some(w), Some(h)) => Ok((w, h)),
        _ => Err(format!("width and height must be 16..=8192, got {s:?}")),
    }
}

/// Parse a finite, non-negative number of seconds (at most a day).
pub fn parse_timeout(s: &str) -> Result<f64, String> {
    s.trim()
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && (0.0..=86_400.0).contains(v))
        .ok_or_else(|| format!("expected a number of seconds from 0 to 86400, got {s:?}"))
}

/// Parse a number in 0..=1.
pub fn parse_unit_interval(s: &str) -> Result<f32, String> {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| (0.0..=1.0).contains(v))
        .ok_or_else(|| format!("expected a number from 0 to 1, got {s:?}"))
}

/// Parse a parameter value with the shared parser ([`ParamValue`]'s `FromStr`):
/// booleans, integers, finite floats, otherwise text such as `#ff8800`.
pub fn parse_param_value(s: &str) -> Result<ParamValue, String> {
    s.parse()
}

/// Parse `name=value` for `--param`.
pub fn parse_param_assignment(s: &str) -> Result<(String, ParamValue), String> {
    let (name, value) = s.split_once('=').ok_or_else(|| format!("expected NAME=VALUE, got {s:?}"))?;
    let name = name.trim();
    if name.is_empty() {
        return Err(format!("missing parameter name in {s:?}"));
    }
    Ok((name.to_owned(), parse_param_value(value)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    fn parse(args: &[&str]) -> Cli {
        Cli::try_parse_from(std::iter::once("sonolux").chain(args.iter().copied()))
            .unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }

    fn fails(args: &[&str]) -> bool {
        Cli::try_parse_from(std::iter::once("sonolux").chain(args.iter().copied())).is_err()
    }

    #[test]
    fn definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn control_verbs_take_an_instance() {
        let cli = parse(&["next", "--instance", "bar"]);
        assert!(matches!(cli.command, Command::Next(Target { instance: Some(ref n) }) if n == "bar"));
        let cli = parse(&["previous", "-i", "x"]);
        assert!(matches!(cli.command, Command::Prev(_)));
        let cli = parse(&["set", "aurora", "--instance", "desktop"]);
        match cli.command {
            Command::Set { preset, keep, target } => {
                assert_eq!(preset, "aurora");
                assert!(!keep);
                assert_eq!(target.instance.as_deref(), Some("desktop"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(parse(&["set", "aurora", "--keep"]).command, Command::Set { keep: true, .. }));
        assert!(matches!(parse(&["keep"]).command, Command::Keep { off: false, .. }));
        let cli = parse(&["keep", "--off", "-i", "desktop"]);
        assert!(
            matches!(cli.command, Command::Keep { off: true, target: Target { instance: Some(ref n) } } if n == "desktop")
        );
    }

    #[test]
    fn global_flags_work_anywhere() {
        let cli = parse(&["status", "--json"]);
        assert!(cli.global.json);
        let cli = parse(&["--json", "list", "presets"]);
        assert!(cli.global.json);
        assert!(matches!(cli.command, Command::List { what: ListKind::Presets, .. }));
        let cli = parse(&["-vv", "run", "--socket", "/tmp/s.sock"]);
        assert_eq!(cli.global.verbose, 2);
        assert_eq!(cli.global.socket.as_deref(), Some(std::path::Path::new("/tmp/s.sock")));
    }

    #[test]
    fn list_monitors_is_outputs() {
        assert!(matches!(
            parse(&["list", "monitors"]).command,
            Command::List { what: ListKind::Outputs, .. }
        ));
        assert!(matches!(parse(&["list", "outputs"]).command, Command::List { what: ListKind::Outputs, .. }));
    }

    #[test]
    fn param_list_needs_no_arguments() {
        assert!(matches!(parse(&["param", "--list"]).command, Command::Param { list: true, name: None, .. }));
        assert!(matches!(parse(&["param"]).command, Command::Param { name: None, value: None, .. }));
        assert!(fails(&["param", "--list", "speed"]));
        assert!(fails(&["param", "--list", "speed", "2"]));
    }

    #[test]
    fn param_values_are_typed() {
        let cli = parse(&["param", "speed", "1.5"]);
        assert!(matches!(cli.command, Command::Param { value: Some(ParamValue::Float(v)), .. } if v == 1.5));
        let cli = parse(&["param", "count", "-3"]);
        assert!(matches!(cli.command, Command::Param { value: Some(ParamValue::Int(-3)), .. }));
        let cli = parse(&["param", "mirror", "true"]);
        assert!(matches!(cli.command, Command::Param { value: Some(ParamValue::Bool(true)), .. }));
        let cli = parse(&["param", "tint", "#ff8800"]);
        assert!(
            matches!(cli.command, Command::Param { value: Some(ParamValue::Text(ref t)), .. } if t == "#ff8800")
        );
        // A name without a value parses; the command explains what is missing.
        assert!(matches!(parse(&["param", "speed"]).command, Command::Param { value: None, .. }));
    }

    #[test]
    fn numbers_from_the_command_line_are_finite() {
        assert!(fails(&["subscribe", "--timeout", "inf"]));
        assert!(fails(&["subscribe", "--timeout", "nan"]));
        assert!(fails(&["subscribe", "--timeout", "-1"]));
        assert!(
            matches!(parse(&["subscribe", "--timeout", "1.5"]).command, Command::Subscribe(ref s) if s.timeout == Some(1.5))
        );
        assert!(fails(&["opacity", "nan"]));
    }

    #[test]
    fn layers_take_plain_words() {
        let layer_of = |args: &[&str]| match parse(args).command {
            Command::Layer { layer, .. } => layer.join(" ").parse::<Layer>().ok(),
            _ => None,
        };
        assert_eq!(layer_of(&["layer", "desktop"]), Some(Layer::Bottom));
        assert_eq!(layer_of(&["layer", "on", "the", "desktop"]), Some(Layer::Bottom));
        assert_eq!(layer_of(&["layer", "on", "top"]), Some(Layer::Top));
        assert!(matches!(parse(&["layer", "top", "-i", "bar"]).command,
            Command::Layer { ref target, .. } if target.instance.as_deref() == Some("bar")));
        assert!(matches!(parse(&["layer"]).command, Command::Layer { ref layer, .. } if layer.is_empty()));
        assert!(
            matches!(parse(&["run", "--layer", "desktop"]).command, Command::Run(ref r) if r.layer == Some(Layer::Bottom))
        );
        assert!(
            matches!(parse(&["start", "--layer", "top"]).command, Command::Start(ref s) if s.layer == Some(Layer::Top))
        );
    }

    #[test]
    fn opacity_is_range_checked() {
        assert!(matches!(parse(&["opacity", "0.5"]).command, Command::Opacity { value, .. } if value == 0.5));
        assert!(fails(&["opacity", "1.5"]));
        assert!(fails(&["opacity", "abc"]));
    }

    #[test]
    fn run_flags() {
        let cli = parse(&[
            "run",
            "--mode",
            "window",
            "--preset",
            "bars",
            "--audio-backend",
            "synthetic",
            "--size",
            "640x360",
            "--watch",
        ]);
        match cli.command {
            Command::Run(r) => {
                assert_eq!(r.mode, Some(ModeArg::Window));
                assert_eq!(r.preset.as_deref(), Some("bars"));
                assert_eq!(r.audio_backend, Some(AudioBackendArg::Synthetic));
                assert_eq!(r.size, Some((640, 360)));
                assert!(r.watch);
            }
            other => panic!("{other:?}"),
        }
        assert!(fails(&["run", "--mode", "sideways"]));
    }

    #[test]
    fn the_systemd_unit_can_wait_for_the_display() {
        let Command::Daemon(args) = parse(&["daemon", "--wait-for-display"]).command else {
            panic!("not a daemon command")
        };
        assert!(args.wait_for_display && !args.headless && !args.detach);
        // Nothing to wait for without windows; a detached start returns at once.
        assert!(fails(&["daemon", "--wait-for-display", "--headless"]));
        assert!(fails(&["daemon", "--wait-for-display", "--detach"]));
    }

    #[test]
    fn daemon_wide_commands_take_no_instance() {
        // `quit -i X` used to stop the whole daemon; the flag is gone.
        assert!(fails(&["quit", "--instance", "desktop"]));
        assert!(fails(&["reload", "-i", "desktop"]));
        assert!(matches!(parse(&["quit"]).command, Command::Quit));
        assert!(matches!(
            parse(&["reload", "--presets-only"]).command,
            Command::Reload { presets_only: true }
        ));
    }

    #[test]
    fn start_and_stop_arguments() {
        assert!(matches!(parse(&["start"]).command, Command::Start(StartArgs { name: None, .. })));
        assert!(matches!(parse(&["start", "desktop"]).command, Command::Start(_)));
        assert!(matches!(parse(&["start", "--mode", "fullscreen"]).command, Command::Start(_)));
        assert!(matches!(parse(&["start", "--instance", "desktop"]).command, Command::Start(_)));
        assert!(fails(&["stop"]));
        assert!(matches!(parse(&["stop", "desktop"]).command, Command::Stop { .. }));
        assert!(matches!(parse(&["stop", "-i", "desktop"]).command, Command::Stop { .. }));
    }

    #[test]
    fn render_args() {
        let cli = parse(&[
            "render",
            "--preset",
            "bars,aurora",
            "--audio",
            "a.wav",
            "--start",
            "33",
            "--size",
            "320x180",
            "--param",
            "speed=2",
            "--out",
            "x.png",
        ]);
        match cli.command {
            Command::Render(r) => {
                assert_eq!(r.preset, vec!["bars".to_owned(), "aurora".to_owned()]);
                assert_eq!(r.start, Some(33.0));
                assert_eq!(r.size, (320, 180));
                assert_eq!(r.params, vec![("speed".to_owned(), ParamValue::Int(2))]);
            }
            other => panic!("{other:?}"),
        }
        assert!(fails(&["render", "--all", "--preset", "x", "--audio", "a", "--out", "o"]));
        assert!(fails(&["render", "--all", "--audio", "a"]));
        assert!(!fails(&["render", "--thumbnails", "t", "--audio", "a"]));
        let cli = parse(&["render", "--thumbnails"]);
        assert!(
            matches!(cli.command, Command::Render(ref r) if r.thumbnails == Some(None) && r.audio.is_none())
        );
        assert!(fails(&["render", "--all", "--audio", "a", "--out", "o", "--size", "10"]));
    }

    #[test]
    fn subcommand_groups() {
        assert!(matches!(
            parse(&["config", "check"]).command,
            Command::Config { action: ConfigAction::Check }
        ));
        assert!(matches!(
            parse(&["service", "enable", "--no-start"]).command,
            Command::Service { action: ServiceAction::Enable { no_start: true, .. } }
        ));
        assert!(matches!(parse(&["completions", "zsh"]).command, Command::Completions { .. }));
        assert!(matches!(
            parse(&["daemon", "--detach", "--no-instances"]).command,
            Command::Daemon(DaemonArgs { detach: true, no_instances: true, .. })
        ));
        let Command::Wallpaper { action: WallpaperAction::Open(open) } = parse(&[
            "wallpaper",
            "open",
            "wallpaper-DP-1",
            "--size",
            "2560x1440",
            "--background",
            "none",
            "--fit",
            "contain",
            "--owner",
            "parent",
            "--expire",
            "120",
        ])
        .command
        else {
            panic!("wallpaper open")
        };
        assert_eq!((open.name.as_str(), open.size), ("wallpaper-DP-1", (2560, 1440)));
        assert_eq!(open.fit, Some(BackgroundFit::Contain));
        assert_eq!((open.owner.as_deref(), open.expire), (Some("parent"), Some(120)));
        assert!(
            Cli::try_parse_from(["sonolux", "wallpaper", "open", "x", "--expire", "3"]).is_err(),
            "too short"
        );
        assert!(matches!(
            parse(&["wallpaper", "close", "x"]).command,
            Command::Wallpaper { action: WallpaperAction::Close { .. } }
        ));
        assert!(
            matches!(parse(&["gui", "--foo", "bar"]).command, Command::Gui { ref args } if args.len() == 2)
        );
        assert!(matches!(parse(&["events", "--levels"]).command, Command::Subscribe(ref s) if s.levels));
    }

    #[test]
    fn value_parsers() {
        assert_eq!(parse_size("960x540"), Ok((960, 540)));
        assert!(parse_size("0x5").is_err());
        assert!(parse_size("big").is_err());
        assert_eq!(parse_param_value("off"), Ok(ParamValue::Bool(false)));
        assert_eq!(parse_param_value("2.5"), Ok(ParamValue::Float(2.5)));
        assert_eq!(parse_param_value("nan"), Ok(ParamValue::Text("nan".into())));
        assert!(parse_param_assignment("=3").is_err());
        assert_eq!(parse_param_assignment("a=b"), Ok(("a".into(), ParamValue::Text("b".into()))));
    }
}
