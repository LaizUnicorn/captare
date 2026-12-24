<div align="center">

<img src="assets/icons/captare-logo.svg" width="96" alt="Captare logo">

# Captare

**Capture, Record, Annotate and Share Your Screen - on Linux and Windows, Natively.**

A fast, private screenshot and screen recording tool in the spirit of ShareX, written
in Rust. Windows, Wayland and X11, every major Linux desktop, 60+ upload destinations, and
a full command line.

[Features](#features) · [Install](#install) · [Privacy](#privacy) · [Command Line](docs/cli.md) · [Desktop Support](docs/desktops.md)

<table>
<tr>
<td align="center"><img src="docs/screenshots/home-linux.png" alt="Captare's main window on Linux, showing recent captures"><br>Linux</td>
<td align="center"><img src="docs/screenshots/home.png" alt="Captare's main window on Windows, showing recent captures"><br>Windows</td>
</tr>
</table>

</div>

## Why Captare

- **At Home on Linux.** A tray icon, shortcuts registered through your desktop's own
  shortcut settings, a capture overlay that sits above panels, and on KDE your color
  scheme, accent color and font. It works on Wayland and X11 alike.
- **At Home on Windows.** Its own capture, recording, tray and shortcut code, Windows' own
  text recognition, and entries in Explorer's menus if you want them.
- **Pixel-Exact on High-Resolution Screens.** Every monitor is captured at its native
  resolution, including mixed and fractional scaling: a region spanning a 2× and a 1×
  screen comes out sharp.
- **Light.** About 30 MB of memory in the tray, no CPU use while idle, and the overlay
  draws at your monitor's full refresh rate.
- **Private by Default.** No account and no telemetry: nothing leaves your computer
  unless you upload something. On its own, Captare only checks for updates, which you can
  turn off. [More below](#privacy).
- **Compatible With ShareX.** Its custom uploaders (`.sxcu` files) work unchanged.

## Features

### Capture

Region (with window snapping, magnifier and crosshair), freehand shape, window, active
window, active monitor, any monitor, all screens, last region, a fixed region, delayed and
automatic (interval) capture, and scrolling capture that stitches a long page while you
scroll. Annotate right in the capture overlay before saving; its toolbar follows the mouse
from monitor to monitor.

### Screen Recording

Region, window or whole screen to **MP4, WebM or MKV**, or to **GIF, WebP or APNG**, with
hardware encoding (VA-API on Linux; NVENC, AMF or Quick Sync on Windows), system audio and microphone, a countdown, a time limit, and a
small floating bar to stop or discard. Captare encodes with its own media helper, so there
is nothing to set up.

Frame rates from 15 up to 60, 120, 144, 165 and 240 frames per second (30 by default), or
**Current Monitor** to match the refresh rate of the screen being recorded. With screens
that run at different rates, the list offers each one's rate.

### Annotation Editor

<img src="docs/screenshots/editor.png" width="760" alt="The annotation editor">

Rectangles, ellipses, lines, arrows, freehand, highlighter, text, speech balloons, step
numbers, blur, pixelate, highlight, magnify, spotlight, smart eraser, stickers, cursor and
crop; with shadows, fills, undo/redo and zoom. 75 image effects (borders, rounded corners,
shadows, backgrounds, torn edges, watermarks, color adjustments…) combine into reusable
presets.

### After Capture, Automatically

Choose what happens after each capture: apply effects, open the editor, copy, pin to the
screen, save, upload, shorten the link, copy the URL, show a QR code, recognize text (OCR),
scan QR codes, run your own commands… Workflows bundle a capture with its own steps and
shortcut, like "region → blur → upload to S3 → copy link".

All of it is in one **Task Settings** window, laid out like ShareX's: pages for what
happens after a capture and after an upload, destinations, file naming, notifications,
image files, effects, region selection, recording, scrolling capture, text recognition and
watch folders, with a search over every option. Any hotkey can keep its own settings on any
page (**Edit Task…** in Hotkey Settings): a dot marks the pages where it differs from the
defaults.

<table>
<tr>
<td><img src="docs/screenshots/task-settings.png" alt="The Task Settings window on its After Capture page"></td>
<td><img src="docs/screenshots/frame-rates.png" alt="The Screen Recording page of Task Settings with its list of frame rates open"></td>
</tr>
</table>

Captures and recordings are named after the program they show (`%pn` and `%t` in the
file name template), whether you clicked a window, drew a region over it or took the whole
screen.

### Upload Anywhere

| | |
|---|---|
| **Image and File Hosts** | Imgur, Catbox, Litterbox, 0x0.st, Uguu, ImgBB, Flickr, ImageShack, vgy.me, Chevereto, puush, s-ul.eu, img.fish, Pomf-compatible, Lambda, SendSpace, Streamable, transfer.sh, Plik, Pushbullet |
| **Cloud Storage** | Dropbox, Google Drive, OneDrive, Box, MediaFire, YouTube, S3-compatible (AWS, R2, B2, MinIO, Wasabi), Google Cloud Storage, Azure Blob, Backblaze B2 |
| **Your Own Server** | FTP / FTPS / SFTP, SMB, WebDAV / Nextcloud, Seafile, Immich, a local web folder, email (SMTP) |
| **Text** | Pastebin, GitHub Gist, Paste.ee, PrivateBin, OneTimeSecret, paste.rs, dpaste, Hastebin-compatible and more |
| **Short Links** | is.gd, v.gd, TinyURL, da.gd, Bitly, Kutt, YOURLS, Shlink, Polr and more |
| **Anything Else** | Custom uploaders in ShareX's `.sxcu` format: import them, or write your own with the built-in guide ([docs](docs/custom-uploaders.md)) |

A destination can have several accounts, and each workflow can name fallback destinations
to try when an upload fails.

### History

<img src="docs/screenshots/history.png" width="760" alt="The History window on Linux, with the details of the selected item">

Every capture and upload, with thumbnails, search, tags, statistics, and filters by type,
host, date and favorites. Home shows them in eight views, as File Explorer does (Extra
Large, Large, Medium and Small Icons, List, Details, Tiles and Content), from its View
button or with <kbd>Ctrl</kbd>+<kbd>Shift</kbd>+<kbd>1</kbd>-<kbd>8</kbd>. Click one to look at it: pictures open large, and videos (with
sound), GIFs and other animations play right there, on Home, in History and in the Archive.

Right-click one or several items, on Home or in History, for everything you can do with
them: open, copy (the image, the file, its path, or the link as plain text, HTML, BBCode or
Markdown), upload, edit, resize, combine, pin, shorten or share the link, search for the
image, recognize its text, tag, rename and delete. The common ones have shortcuts, such as
<kbd>Ctrl</kbd>+<kbd>C</kbd> for the link and <kbd>Ctrl</kbd>+<kbd>E</kbd> to edit.

<img src="docs/screenshots/menu.png" width="760" alt="The right-click menu of a capture, with its Copy submenu open">

### Archive

<img src="docs/screenshots/archive.png" width="760" alt="The Archive viewer, with a preview of the selected file">

Captare can pack captures older than 90 days (or an age you choose) into archives that
follow your folder layout, such as one per month. Originals are removed only after every
file has been read back from the archive and matches. It's off until you turn it on.

- **Ten Formats:** 7z (the default on Windows), tar.zst (the default on Linux), Zip,
  tar.xz, tar.gz, tar.bz2, tar.lz4, tar.lz, tar.br and plain tar. All are lossless and open
  in other programs too.
- **Optional Encryption:** with a post-quantum key (ML-KEM-768 + X25519, in the
  [age](https://age-encryption.org/) format), a classic key or a password.
- **On Your Destinations Too:** files Captare uploaded to storage such as S3, SFTP or
  WebDAV can be archived there.
- **A Viewer** to search, preview, play, open and save archived files without unpacking them.

### Backup

Captare can back up your screenshots, recordings, archives, history and settings, each one
your choice, every hour, six hours, day, week or month, to a folder of your choice or to any
of your destinations: S3, FTP/SFTP, WebDAV, a cloud drive, SMB, a custom uploader… It's off
until you turn it on.

- **As Archives:** each backup is one archive, made and checked like the archives above. A
  full backup every few runs, and in between only what changed. You choose how many to keep.
- **As a Copy of Each File:** like rsync or rclone, each backup sends only new and changed
  files, and files you delete stay in the backup.
- **Encrypted If You Like**, the same way as archives; with a copy of each file, every file
  on its own, so it opens alone with age. Public file hosts take only encrypted backups.
- Where Captare can list and delete (S3, FTP, WebDAV, cloud drives…) it checks what arrived
  and removes old backups; elsewhere it keeps each backup's link in History.

### Tools

Color picker, ruler, pin to screen, QR code maker and scanner, OCR, hash checker, image
combiner, splitter, resizer, converter, watermark, beautifier and comparer, background
remover, photo and pixel editors, GIF maker and trimmer, video converter, trimmer and
thumbnailer, metadata viewer and remover, directory indexer, clipboard viewer, monitor
test patterns, mouse highlighter and more.

### And More

- A complete [command line](docs/cli.md) for scripts and shortcuts, with shell completions
  and a manual page for every command. On Windows, `captare` in cmd and PowerShell waits
  for the command and shows its output.
- File naming templates (`%y-%mo-%d_%h-%mi-%s` and friends) and folders by month, week or
  year.
- A search box in the settings that finds any option by name.
- Drawn by the graphics card, or with **CPU Only** in Settings by the processor, which looks
  and works the same; Captare falls back to it by itself when no graphics card can draw.
- Wildcards (`*.png`) and regular expressions (`/^shot_[0-9]+/`) in every search box.
- A Debug menu for when something doesn't work: a live log of every step (connections,
  server answers, programs, errors), crash reports, display diagnostics and test uploads.
- 14 languages: English, Español, Português (Brasil), Français, Deutsch, Italiano,
  Nederlands, Polski, Русский, Українська, Türkçe, 简体中文, 日本語 and 한국어.

<table>
<tr>
<td><img src="docs/screenshots/settings.png" alt="Settings on Windows, searched for the archive options"></td>
<td><img src="docs/screenshots/destinations.png" alt="Upload destinations on Linux"></td>
</tr>
</table>

## Install

Download a package from the [Releases page](../../releases):

| | Package | Notes |
|---|---|---|
| **Any Linux** | `Captare-x86_64.AppImage` | Make it executable and run it. Needs glibc 2.35 or newer. |
| **Any Linux** | `Captare.flatpak` | `flatpak install --user Captare.flatpak`. Sandboxed; see [the notes below](#flatpak-and-appimage). |
| **Arch, CachyOS, Manjaro** | `.pkg.tar.zst` | `sudo pacman -U captare-*.pkg.tar.zst` |
| **Debian, Ubuntu, Mint** | `.deb` | `sudo apt install ./captare_*.deb` |
| **Fedora, openSUSE** | `.rpm` | `sudo dnf install ./captare-*.rpm` (openSUSE: `sudo zypper install ./captare-*.rpm`) |
| **Windows** | `Captare-*-setup.exe` | The installer. See [status](#status). |
| **Windows** | `Captare-*-x64.msi` | The same, as a Windows Installer package. |

**Recording and the video tools** (GIF, WebP and APNG, conversions, thumbnails and the
player) need no setup and no FFmpeg: they use Captare's own media helper, `captare-media`,
which every package installs beside Captare. It is built from source with the x264, x265,
libvpx, SVT-AV1, Opus, LAME, libwebp, dav1d and libde265 codecs. On Linux it records and
decodes through GStreamer, which the packages install or recommend; on Windows through Media
Foundation. Neither needs a decoder for HEVC, AV1, VP8 and VP9 video or AC-3 and E-AC-3
sound: Captare brings its own.

**Optional Helpers**, used when installed: GStreamer's PipeWire plugin (screen recording on
Wayland) and `gst-libav` / `gstreamer1.0-libav` (H.264 and AAC in previews and
conversions on Linux), `tesseract` (text recognition on Linux; Windows has its own) and
your desktop's `xdg-desktop-portal` backend. [docs/desktops.md](docs/desktops.md) lists the exact
packages for each desktop.

### Flatpak and AppImage

- **Flatpak:** screenshots go through your desktop's screenshot portal, so the first
  capture asks for permission. Text recognition needs `tesseract`, which the sandbox doesn't
  include: use a native package or the AppImage for it. Run commands as `flatpak run io.github.captare.Captare region`.
- **AppImage:** uses `tesseract` from your system when it's installed.
- Videos play without sound in the Flatpak's previews: its sandbox has no access to the
  speakers.

### Build From Source

You need Rust (stable), a C/C++ compiler, CMake, NASM and the development files of
fontconfig, freetype, libxkbcommon, libxcb, Wayland and Vulkan. The codecs of the media
helper are git submodules, so clone with them.

```sh
git clone --recurse-submodules https://github.com/LaizUnicorn/captare.git && cd captare
scripts/build-release.sh          # release build of captare and captare-media
scripts/install.sh                # installs to ~/.local (or: sudo scripts/install.sh /usr)
```

[docs/development.md](docs/development.md) has the full guide: the packages to install
on each system (Linux, Windows), running a development copy next to your installed
one, tests, debugging, and building every package format.

## Getting Started

1. Start Captare from your app menu. It lives in the tray.
2. Press <kbd>Ctrl</kbd>+<kbd>Print</kbd> to capture a region, or <kbd>Print</kbd> for the
   whole screen (change them in **Hotkey Settings**; on Wayland your desktop asks once to
   allow them).
3. Drag over what you want, then press <kbd>Enter</kbd>. By default the capture is saved
   and copied to the clipboard; choose what else happens in **Task Settings**.
4. Right-click the tray icon for everything else. The pen at the top of that menu chooses
   its big buttons, and **Actions Toolbar** keeps your favorite actions on the screen.

From a terminal: `captare region`, `captare fullscreen`, `captare upload file.png`,
`captare history list`… See [the command line guide](docs/cli.md) or `man captare`.

## Privacy

Captare doesn't collect anything, and has nothing to collect it with.

- **No Account, Telemetry, Analytics or Crash Reporting.** The app makes one request on
  its own, the update check: once a day (at midnight by default) and when you open its
  window, at most every ten minutes, it asks GitHub for the latest release of Captare, sending nothing but Captare's
  version in the User-Agent. Turn the check off in Application
  Settings → Updates. Updates of Captare itself are downloaded and installed only when you
  agree, and only when the release's checksums carry both of Captare's signatures (Ed25519
  and post-quantum ML-DSA) and the download matches them.
- **Post-Quantum Encryption:** every connection (uploads, AI, updates, FTPS, e-mail)
  offers the hybrid post-quantum key exchange X25519MLKEM768 first, and SFTP offers
  mlkem768x25519; servers that don't support it yet fall back to X25519.
- **Network Access Only When You Ask for It:** uploading or shortening to a destination
  you chose, browsing your remote storage, fetching a URL you gave it, or describing an
  image with an AI model you configured yourself: OpenAI, Anthropic, Google DeepMind,
  Microsoft, NVIDIA, Meta, Amazon Web Services, xAI, Mistral AI or DeepSeek with your own
  key, or a model on your computer or in your network (Ollama, LM Studio or any
  OpenAI-compatible server).
- **Your Data Stays on Your Computer:** settings in `~/.config/captare/config.toml` (under
  `%APPDATA%` on Windows), passwords and API keys in a separate `secrets.toml` that only
  you can read (encrypted for your account on Windows; the command line never prints
  them), and the history in a local database you can turn off, prune or clear. Uploaded
  files get random names by default, so they don't reveal the program or the time of a
  capture.
- **Logs and Crash Reports Stay on Your Computer Too:** Captare keeps a log of what it did
  for 14 days (you can change that or turn it off), without passwords, keys, tokens or
  what you capture, copy or upload. It's only shared if you send it to someone.
- **Saved Passwords Stay With Their Server:** with "Allow Insecure HTTP" on, a destination
  with a saved password or key still only uses https (plain http only to your own
  computer or local network), and an imported settings file can't point saved
  passwords at another server or proxy.
- **Image Metadata:** when you bring in a photo with location, camera or date
  information, Captare asks whether to remove it before uploading (or always removes or
  keeps it, as you choose).
- **Redaction:** blur and pixelate tools in the editor and capture overlay hide secrets
  before you share.
- **Screen Access Goes Through Your Desktop:** on Wayland, the desktop grants screen
  capture, and you can revoke it in its settings.

### Security

Captare never passes file names, links or other outside text to a shell, uploads over HTTPS only (unless you allow plain HTTP), checks
every redirect, caps response sizes, decodes untrusted images with size and memory
limits, parses `.sxcu` files with strict limits, and talks to its running instance over a
private, token-protected socket.

## Desktop Support

| | |
|---|---|
| **Wayland** | KDE Plasma, GNOME, COSMIC, Hyprland, Sway, niri, Wayfire, labwc, Qtile |
| **X11** | Xfce, Cinnamon, MATE, Budgie, LXQt, LXDE, Openbox, i3, bspwm and other window managers |

Each desktop gets the best capture method it offers (KWin, GNOME Shell, wlr-screencopy,
ext-image-copy-capture, the screenshot portal or X11). Where a desktop doesn't let apps
register global shortcuts, Captare shows the lines to add to its configuration.
Details: [docs/desktops.md](docs/desktops.md).

On **Windows**, the packages are built for 64-bit (x64) systems and tested on Windows 11.

## Built With

- **[Rust](https://www.rust-lang.org/)**, for speed and memory safety.
- **[gpui](https://gpui-ce.github.io/)** (community edition): the GPU-accelerated UI
  framework of the Zed editor, rendering through Direct3D 11 on Windows and Vulkan on
  Linux.
- **[tiny-skia](https://github.com/linebender/tiny-skia)** for drawing annotations and
  effects, and the **[image](https://github.com/image-rs/image)** crate for decoding and
  encoding.
- **[zbus](https://github.com/dbus2/zbus)** and **[ashpd](https://github.com/bilelmoussaoui/ashpd)**
  for D-Bus and desktop portals; **wayland-client** and **x11rb** for the display servers;
  **[ksni](https://github.com/iovxw/ksni)** for the tray icon.
- **SQLite** ([rusqlite](https://github.com/rusqlite/rusqlite)) for the history, and
  **[ureq](https://github.com/algesten/ureq)** with rustls for uploads.
- **GStreamer** / **PipeWire** (Linux) and **Media Foundation** (Windows) for recording and
  decoding; **x264**, **x265**, **libvpx**, **SVT-AV1**, **Opus**, **LAME** and **libwebp**
  for encoding, and **libvpx**, **dav1d** and **libde265** for decoding, with parts of
  **FFmpeg** and **OpenJPEG** (JPEG 2000 decoding) ported to Rust ([NOTICE](NOTICE));
  **Tesseract** for text recognition.
- Developed with the help of [Claude Code](https://claude.com/claude-code), Anthropic's AI
  coding assistant.

```
crates/
  captare-core     settings, workflows, naming templates, history (SQLite), geometry
  captare-capture  capture backends, recording, shortcuts, clipboard, portals, notifications
  captare-image    annotation document and renderer, effects, encoders, image tools
  captare-upload   HTTP client, uploaders, URL shorteners, .sxcu engine
  captare-tools    OCR, QR, hashing, colors, video tools, video playback, indexer, folder watcher
  captare-media    media engine and the captare-media helper: recording, conversion, playback
  captare-codecs   the codecs captare-media links, built from third_party/codecs
  captare          the app: tray, overlay, editor, windows, command line
```

## Translations

Translations are TOML files in [`assets/i18n/`](assets/i18n): copy `template.toml` to your
language's code and translate the values. `scripts/update-i18n.sh` checks every
translation for missing texts, placeholders and plural forms. Corrections from native
speakers are very welcome: the current translations were machine-made and reviewed only
lightly.

## Status

Captare is young. On **Linux** it's in daily use on KDE Plasma (Wayland) and has been
tested in nested sessions of every desktop listed above. Some features have unit tests but
haven't been exercised against real services yet, such as most upload hosts (tested
against a local mock server).

On **Windows** it's in daily use on Windows 11. Every change is built and tested there, and
the installer is installed and started on a clean system.

Not there yet: keeping pinned images above other windows on Wayland (a KWin window rule can do it on KDE).

## Contributing

Bug reports, translations and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md)
explains how to report a bug and what a pull request needs;
[docs/development.md](docs/development.md) explains how to set up the tools and build
Captare yourself.

## License

[GPL-3.0-or-later](LICENSE). Captare is an independent project, inspired by
[ShareX](https://getsharex.com/) and not affiliated with it.
