# Sonolux on Windows (preview)

Sonolux also runs on Windows 10 (version 1803 or newer) and Windows 11, 64-bit. It is the same program as on Linux, built from the same source: the same 39 visualizations, control panel, commands and settings file. This page is about the few things that differ.

```{warning}
This is a **preview**. Every change is built and tested on a Windows machine in the cloud, which has no graphics card and no speakers. What was tried there, and what was not, is on the {ref}`compatibility page <windows-tested>`. Reports from real PCs, good or bad, are [very welcome](https://github.com/break-everything-dev/sonolux/issues).
```

## Get it

There is no installer yet. The program is one folder that you unpack and start:

1. On GitHub, open the [CI runs of the main branch](https://github.com/break-everything-dev/sonolux/actions/workflows/ci.yml?query=branch%3Amain+is%3Asuccess), choose the newest one, and download **Sonolux-windows** at the bottom of the page. (GitHub asks you to sign in for that, and keeps these files for 90 days.)
2. Unpack it somewhere you want to keep it, for example into your user folder. Do not run it from inside the zip.
3. Open `sonolux-gui.exe`, the control panel, and click **Start Sonolux**. Play some music.

Windows may show a blue box, *Windows protected your PC*. It appears for programs that are not signed and that few people have downloaded yet, and it says nothing about what the program does. If you got the file from the page above, choose *More info*, then *Run anyway*.

### Build it yourself

You need [Rust](https://rustup.rs) (it offers to install Microsoft's C++ build tools if they are missing), [Git](https://git-scm.com) and, for the zip, Python. Nothing else: no libraries to install.

```console
> git clone https://github.com/break-everything-dev/sonolux.git
> cd sonolux
> cargo build --release -p sonolux -p sonolux-gui
> python tools\package_windows.py
```

The programs are in `target\release`, and the zip in `target\windows`.

## The command line

Open a terminal in the folder and put `.\` in front: `.\sonolux next`, `.\sonolux set aurora`, `.\sonolux --help`. Every command in {doc}`cli` works, except `sonolux wallpaper`. To type just `sonolux` anywhere, add the folder to your `Path` (search for *environment variables* in the Start menu).

`sonolux doctor` checks the graphics, the sound and your settings, and is the first thing to run when something looks wrong.

## What differs from Linux

| | On Windows |
|---|---|
| Sound | Sonolux hears what Windows plays on the default output, and follows it when you plug in headphones. The source is called *Windows sound* in the control panel and `wasapi` in the settings file; *Automatic* picks it. `sonolux list sources` lists the other outputs and inputs. There is no named pipe (`fifo`). |
| On top of your windows | The default. Clicks go through it, it never takes the focus, and it is not in the taskbar or Alt+Tab. When it starts, a tiny coloured square may flash in a corner: Sonolux checks whether your graphics driver can draw see-through windows, and does that part itself if not. |
| On the desktop | Behind every window, but in front of the desktop icons (clicks still reach them). *Show desktop* (`Win`+`D`) can hide it until you bring your windows back. |
| Graphics card | Windows decides which one a program uses. To change it, open *Settings > System > Display > Graphics* and add `sonolux.exe`. Windows has no renderer for the processor, so *Use the GPU* is not there, and `render.gpu = "software"` has no effect. |
| Start at login | One of your start-up programs, shown as *Sonolux* in *Settings > Apps > Startup* and in the Task Manager. If you switch it off there, it stays off. If you move the folder, switch it off and on again in the control panel. |
| Desktop wallpaper as the picture behind the visuals | Yes: `sonolux background wallpaper`. |
| The KDE Plasma wallpaper | Linux only. |
| Full screen | Yes: `sonolux fullscreen`, or `F` in the window. A game in *exclusive* full screen covers the layer; *borderless* shows it, unless *Pause behind full-screen apps* is on. |
| Videos from `sonolux render` | Yes, with [ffmpeg](https://ffmpeg.org) on your `Path`. |

## Where your files are

Paste the names into the address bar of the File Explorer to open them.

| Folder | What is in it | On Linux |
|---|---|---|
| `%APPDATA%\Sonolux` | `config.toml`, the control panel's `gui.toml`, and `presets\` for visualizations you add | `~/.config/sonolux`, `~/.local/share/sonolux` |
| `%LOCALAPPDATA%\Sonolux` | The usage history ({ref}`usage-history`), and in `cache\` the log (`daemon.log`) and thumbnails you rendered | `~/.local/state/sonolux`, `~/.cache/sonolux` |

Where another page of this manual names one of the Linux folders, use the one in the same row. `sonolux config path` prints the name of the settings file.

(windows-remove)=
## Removing it

1. In the control panel, open *Settings* and turn off **Start at login**. This removes the start-up entry and stops Sonolux. (Or run `.\sonolux service disable`.)
2. Close the control panel and delete the folder you unpacked.
3. To remove your settings, your own visualizations, the usage history and the log as well, delete the two folders above.

Sonolux writes nothing else: no services, no drivers, nothing in `Program Files`, and the only registry entry is the one for starting at login.
