<div align="center">

<img src="assets/icons/captare-logo.svg" width="96" alt="Captare logo">

# Captare

**Capture It. Mark It Up. Share It. In Seconds, on Windows and Linux.**

A free, open-source screenshot and screen recording app that does everything after the
capture too: annotate, blur, beautify, find it again, and send it wherever you want.

[**Download**](#install) · [New to This?](#new-to-screenshot-tools) · [Coming From ShareX?](#coming-from-sharex) · [Features](#features) · [Privacy](#privacy) · [Command Line](docs/cli.md)

<img src="docs/screenshots/capture.gif" width="860" alt="Selecting a region, drawing an arrow, adding a text and pinning the finished picture to the screen">

*Select, annotate, done: all in one step, right on the screen.*

</div>

## Why Captare

|  |  |
|---|---|
| **One App for All of It** | Screenshots, screen recordings, an editor, text recognition, uploads, a searchable history and more than 30 tools. No second program to install, not even FFmpeg. |
| **Windows and Linux** | The same app on both, built for each: Windows' own capture and text recognition, and Wayland and X11 with every major Linux desktop. |
| **Light** | About 30 MB of memory in the tray, no CPU use while idle, and an overlay as smooth as your monitor. |
| **Private** | No account, no ads, no telemetry. Apart from a daily update check that you can turn off, nothing leaves your computer unless you upload it. |
| **Careful With Your Files** | Uploads never replace a file of the same name, a failed save is kept and tried again, and removed files go to the Recycle Bin. |
| **Free** | Open source under the GPL. No paid version, no watermark, no limits. |

## New to Screenshot Tools?

You press a key, drag over what you want to show, and it's saved and ready to paste into a
chat, an e-mail or a document. That's all you need to know to start. The rest is there when
you want it:

- **Explain something** with an arrow, a text and a numbered step instead of three paragraphs.
- **Hide something** such as a password, a name or a card number: one drag blurs it.
- **Show how it's done** by recording a part of the screen as a video or a GIF.
- **Take the text out of a picture** and paste it, instead of typing it again.
- **Find it months later** by its name, a tag, or even a word that was *in* the picture.
- **Send a link** instead of a big file, if you like. Uploading is up to you.

| Press | To |
|---|---|
| <kbd>Ctrl</kbd>+<kbd>Print</kbd> | select a region |
| <kbd>Print</kbd> | capture the whole screen |
| <kbd>Enter</kbd> / <kbd>Esc</kbd> | finish or cancel |

Every shortcut can be changed, and a short welcome window helps you with the first start.

## Coming From ShareX?

You'll feel at home in minutes. Captare is made in its spirit, and keeps what you know:

- **Your custom uploaders work.** Import your `.sxcu` files unchanged.
- **Your effect presets work.** `.sxie` files come in with their pictures. The effects are
  Captare's own drawing, so small details can look a little different.
- **The same ideas in the same places:** after-capture and after-upload tasks, Task Settings
  laid out alike, own settings per hotkey, file name codes such as `%y-%mo-%d`, and custom
  actions.

And what you may have been missing:

- **It runs on Linux**, as a native app, including Wayland.
- **A History that finds things:** by the program, the window title, a tag, a word in the
  picture or a regular expression, and it stays quick with millions of files.
- **Archive and Backup built in:** pack old captures by month, checked and optionally
  encrypted, and back everything up to a folder or your own storage.
- **Your webcam in the corner of a recording**, a restart button, sound from the devices you
  choose, and audio-only recording.
- **Post-quantum encryption** for connections, archives and backups.
- **A real command line** for scripts, with manual pages and JSON output.

You can keep both installed and compare for a week.

## Features

### Annotate, Blur and Explain

<img src="docs/screenshots/editor.gif" width="860" alt="Blurring an API key, framing an address, and adding an arrow and a label in the editor">

Arrows, boxes, text, speech balloons, step numbers, highlighter, magnifier, spotlight,
stickers, crop, and a smart eraser. Use them on the screen before you finish a capture, or
in the editor afterwards. The canvas grows when you draw past its edge, and every tool has a
one-key shortcut.

### Record the Screen

<img src="docs/screenshots/record.gif" width="860" alt="Recording a window and playing the video back in Captare">

A region, a window or a whole screen, to **MP4, WebM, MKV, GIF, WebP or APNG**, up to 240
frames per second. With system sound, a microphone, your webcam in a corner, a countdown and
a time limit. Graphics cards do the encoding where they can, and the finished video plays
right in the app.

### Make It Look Good

<img src="docs/screenshots/beautifier.gif" width="860" alt="Trying backgrounds and proportions in the Image Beautifier">

Turn a plain screenshot into something for a website, a slide or a post: a background,
padding, rounded corners, a shadow and fixed proportions such as 16:9.

<img src="docs/screenshots/effects.gif" width="860" alt="Adding a torn edge to a preset in Image Effects">

**232 image effects** (borders, torn edges, watermarks, film looks, glitches, neon and more)
combine into presets that can run on every capture by themselves.

### Find Anything Again

<img src="docs/screenshots/find.gif" width="860" alt="Finding a packing list by a word written in the picture">

Search by file name, link, tag, or the words *in* a picture (turn on **Search Text in Screenshots** in
Settings > History for that). Filter by type, date, program, host or favorites. Right-click anything to copy, edit, upload, pin, tag or share it.

<img src="docs/screenshots/combine.gif" width="860" alt="Dragging one picture onto another to combine them">

Drag a picture onto another one to combine them, drag captures out into any program, or drop
files on the window to upload them.

<table>
<tr>
<td width="50%"><img src="docs/screenshots/home.png" alt="Home with recent captures"></td>
<td width="50%"><img src="docs/screenshots/stats.png" alt="Statistics with a calendar of the last 12 months"></td>
</tr>
<tr>
<td align="center">Home, in eight views from big pictures to a plain list</td>
<td align="center">Statistics of what you capture, and when</td>
</tr>
</table>

### Let It Work for You

<table>
<tr>
<td width="50%"><img src="docs/screenshots/task-settings.png" alt="The After Capture page of Task Settings"></td>
<td width="50%"><img src="docs/screenshots/destinations.png" alt="The list of upload destinations"></td>
</tr>
<tr>
<td align="center">Choose once what happens after every capture</td>
<td align="center">More than 60 places to upload to</td>
</tr>
</table>

Copy, save, pin, add effects, recognize text, upload, shorten the link, run your own
command: turn on what you want, and it happens after every capture. A **workflow** puts its
own steps on its own shortcut, such as "region → blur → upload to S3 → copy link".

### Upload Anywhere, or Nowhere

| | |
|---|---|
| **Image and File Hosts** | Imgur, Catbox, Litterbox, 0x0.st, Uguu, ImgBB, Flickr, ImageShack, vgy.me, Chevereto, puush, s-ul.eu, img.fish, Pomf-compatible, Streamable, transfer.sh, Plik, Pushbullet |
| **Cloud Storage** | Dropbox, Google Drive, OneDrive, Box, MEGA, MediaFire, YouTube, S3-compatible (AWS, R2, B2, MinIO, Wasabi), Google Cloud Storage, Azure Blob, Backblaze B2 |
| **Your Own Server** | FTP / FTPS / SFTP, SMB, WebDAV / Nextcloud, Seafile, Immich, a local web folder, email (SMTP) |
| **Text** | Pastebin, GitHub Gist, Paste.ee, PrivateBin, OneTimeSecret, paste.rs, dpaste, Hastebin-compatible and more |
| **Short Links** | is.gd, v.gd, TinyURL, da.gd, Bitly, Kutt, YOURLS, Shlink, Polr and more |
| **Anything Else** | Custom uploaders in ShareX's `.sxcu` format: import them, or make one in a form ([docs](docs/custom-uploaders.md)) |

Several accounts per destination, another destination to try when one fails, and different
ones for different file types. A browser extension adds "Upload with Captare" to the
right-click menu of web pages. Prefer to keep everything at home? **Disable Uploads** turns
all of it off.

### Keep It Safe

<img src="docs/screenshots/archive.png" width="760" alt="The Archive viewer, with a preview of the selected file">

- **Archive** packs captures older than 90 days (or an age you choose) into one file per
  month, in ten formats such as 7z, Zip and tar.zst that open in other programs too. Originals
  are removed only after every file was read back from the archive and matches. The viewer
  searches, shows and plays archived files without unpacking them.
- **Backup** copies captures, archives, history and settings to a folder or one of your
  destinations, from every hour to every month: as archives, or file by file with only the
  changes.
- **Encryption** for both, if you like: a post-quantum key (ML-KEM-768 + X25519, in the
  [age](https://age-encryption.org/) format), a classic key or a password.
- **Integrity checks** tell you when a saved file was damaged.

Archive and Backup are off until you turn them on.

<details>
<summary><b>Everything Else</b>: all capture modes, tools, languages and more</summary>

<br>

**Capture:** region with window snapping, magnifier and crosshair; freehand and ellipse;
window, active window, any monitor, all screens; last region, a fixed region; delayed and
automatic capture; scrolling capture of long pages; every monitor at its own resolution, also
with mixed scaling.

**Tools:** color picker, ruler with edge detection, pin to screen, QR code maker and scanner,
text recognition, hash checker, image combiner, splitter, resizer, converter, watermark,
beautifier and comparer, background remover, photo and pixel editors, GIF maker and trimmer,
video converter, trimmer and thumbnailer, metadata viewer and remover, directory indexer,
clipboard viewer, network monitor, monitor test patterns, mouse highlighter and more.

**Scripts:** a complete [command line](docs/cli.md) with shell completions and a manual page
for every command.

**File names:** templates with date, program, window title, counters and random words, and
folders by month, week or year.

**Portable copy:** Captare in a folder that holds its settings, history and captures, for a
USB stick ([docs](docs/cli.md#portable-copy-and-separate-folders)).

**For administrators:** uploads and updates can be turned off for everyone on a computer
([docs](docs/cli.md#for-administrators)).

**Search everywhere:** every search box takes wildcards (`*.png`) and regular expressions
(`/^shot_[0-9]+/`), also in the settings.

**With or without a graphics card:** Captare draws with it, or with the processor (**CPU
Only**), and looks the same.

**When something doesn't work:** a live log of every step, crash reports that stay on your
computer, and display diagnostics.

**14 languages:** English, Español, Português (Brasil), Français, Deutsch, Italiano,
Nederlands, Polski, Русский, Українська, Türkçe, 简体中文, 日本語 and 한국어.

</details>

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
  keeps it, as you choose). This covers JPEG, PNG, WebP, HEIC, AVIF and TIFF. A photo it
  can't clean, such as a DNG camera raw file, isn't uploaded when you choose to remove it.
- **Redaction:** blur and pixelate tools in the editor and capture overlay hide secrets
  before you share.
- **Screen Access Goes Through Your Desktop:** on Wayland, the desktop grants screen
  capture, and you can revoke it in its settings.

### Security

Captare never passes file names, links or other outside text to a shell, uploads over HTTPS only (unless you allow plain HTTP), checks
every redirect, caps response sizes, decodes untrusted images with size and memory
limits, parses `.sxcu` files with strict limits, and talks to its running instance over a
private, token-protected socket. Weekly [fuzz tests](fuzz/README.md) give its file
readers millions of broken inputs, to find crashes before anyone else does.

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
  **FFmpeg** ported to Rust ([NOTICE](NOTICE));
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
language's code, translate the values and run `scripts/strip-i18n.sh`, which takes out
the comments saying where each text appears (`template.toml` keeps them).
`scripts/update-i18n.sh` checks every translation for missing texts, placeholders and
plural forms. Corrections from native speakers are very welcome: the current translations
were machine-made and reviewed only lightly.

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
