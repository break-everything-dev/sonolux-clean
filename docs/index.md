# Sonolux

*Sonolux, from Latin* sonus *"sound" +* lux *"light": sound made light.*

<img class="sx-hero" src="_static/hero.webp" width="1280" height="360" alt="Eight Sonolux visualizations side by side: aurora, pulse ring, galaxy, synthwave horizon, neon skyline, wax lamp, mandala and cymatics">

Sonolux turns the music you play into light. Put it on your desktop as a transparent layer on top of your windows (it never steals a click) or behind them on the desktop, open it full screen for a party or a movie night, or leave it in a window while you work. It runs on Linux, on X11 and Wayland, KDE Plasma and GNOME (and, as a preview, {doc}`on Windows <windows>`), and it is meant to sip resources, not gulp them.

It is MIT-licensed and free of charge, and it is inspired by the much-loved GLava (with which it is not affiliated).


## Where to start

New here? Read these three in order and you will be watching your music dance in a few minutes (plus compile time):

1. {doc}`installation`: build it and put it on your `PATH`.
2. {doc}`getting-started`: the three ways to use Sonolux, and your first visualization.
3. {doc}`troubleshooting`: only if something looks wrong. `sonolux doctor` does most of the detective work.

## What is in this manual

| If you want to... | Read |
|---|---|
| Click around instead of typing | {doc}`gui` |
| Control everything from a terminal or a keyboard shortcut | {doc}`cli` and {doc}`background` |
| Put the visualizer on the desktop | {doc}`desktop-mode` |
| Make it your KDE Plasma wallpaper | {doc}`plasma-wallpaper` |
| Go full screen | {doc}`fullscreen-mode` |
| Use it on Windows | {doc}`windows` |
| Browse all 39 visualizations | {doc}`visualizations/index` |
| Change a setting | {doc}`configuration` |
| Fix "I hear music but see nothing" | {doc}`audio` |
| Make it lighter on your machine | {doc}`performance` |
| Draw your own visualization | {doc}`custom-presets` |
| See what was tested and what was not | {doc}`compatibility` |

```{toctree}
:maxdepth: 2
:caption: Using Sonolux
:hidden:

installation
getting-started
gui
cli
background
desktop-mode
plasma-wallpaper
fullscreen-mode
windows
```

```{toctree}
:maxdepth: 2
:caption: Reference
:hidden:

visualizations/index
configuration
audio
performance
custom-presets
```

```{toctree}
:maxdepth: 2
:caption: Help and project
:hidden:

troubleshooting
compatibility
contributing
dev/index
changelog
```
