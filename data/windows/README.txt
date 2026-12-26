Sonolux for Windows (preview)
=============================

Sonolux turns whatever your PC is playing into light. Windows 10 (version
1803 or newer) and Windows 11, 64-bit.

Start
-----

1. Unpack the whole folder somewhere you want to keep it, for example into
   your user folder. (Do not run it from inside the zip.)
2. Open sonolux-gui.exe, the control panel, and click "Start Sonolux".
3. Play some music.

Windows may say "Windows protected your PC", because this preview is not
signed. If you downloaded it from the Sonolux project's own page, choose
"More info", then "Run anyway".

The control panel does everything. There is also a command line: open a
terminal in this folder and type  .\sonolux --help

If something does not work, run  .\sonolux doctor  and tell us what it says:
https://github.com/break-everything-dev/sonolux/issues

What is not there on Windows
----------------------------

* Visualizers behind the desktop icons. "On the desktop" is behind your
  windows, but in front of the icons (clicks still reach them).
* The wallpaper for KDE Plasma, which is a Linux desktop.
* Drawing on the processor instead of the graphics card.

Your data
---------

Sonolux sends nothing anywhere. What it keeps is in your user folder:

  %APPDATA%\Sonolux        your settings and your own visualizations
  %LOCALAPPDATA%\Sonolux   the usage history, the log and the picture cache

Removing it
-----------

1. In the control panel, open Settings and turn off "Start at login" (this
   also stops Sonolux), then close the panel.
2. Delete this folder.
3. If you do not want to keep your settings either, delete the two folders
   above (paste their names into the address bar of the File Explorer).

Licence: MIT (LICENSE.txt). The parts made by others and their licences are
in THIRD_PARTY.txt and THIRD_PARTY_LICENSES.txt.
