# Developing Captare

This guide covers how to set up your computer, build and run Captare from source, test
your changes, and build the same packages the releases ship. If you only want to install
Captare, use a package from the [Releases page](../../../releases) instead.

- [1. Get the Code](#1-get-the-code)
- [2. Install the Tools](#2-install-the-tools)
- [3. Build and Run](#3-build-and-run)
- [4. Run a Development Copy Next to Your Installed One](#4-run-a-development-copy-next-to-your-installed-one)
- [5. How the Code Is Organised](#5-how-the-code-is-organised)
- [6. Tests and Checks](#6-tests-and-checks)
- [7. Debugging](#7-debugging)
- [8. Translations](#8-translations)
- [9. Building Packages](#9-building-packages)
- [10. Continuous Integration and Releases](#10-continuous-integration-and-releases)

## 1. Get the Code

```sh
git clone --recurse-submodules https://github.com/LaizUnicorn/captare.git
cd captare
```

The codecs that Captare's media helper links (x264, x265, libvpx, SVT-AV1, Opus,
libwebp, dav1d and libde265) are git submodules in `third_party/codecs`; LAME is kept in the repository
itself. In a clone made without `--recurse-submodules`, fetch them with:

```sh
git submodule update --init --recursive
```

`scripts/fetch-codecs.sh` does the same and tries again when one of their servers fails for
a moment; CI uses it.

## 2. Install the Tools

Every platform needs **Rust 1.95 or newer**, installed with [rustup](https://rustup.rs).
Distribution packages of Rust are often too old.

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
rustup component add clippy
```

On Linux you also need a C and C++ compiler, CMake, NASM, `pkg-config` and the
development files of a few system libraries. CMake and NASM build the codecs of the media
helper, `captare-media` (crate `crates/captare-codecs`); without NASM the x86_64 build
stops, and `CAPTARE_CODECS_NO_ASM=1` builds the codecs without assembly, several times
slower (for experiments only). These are the exact lists CI uses:

**Arch, CachyOS, Manjaro**

```sh
sudo pacman -S --needed base-devel clang cmake nasm libxkbcommon libxkbcommon-x11 libxcb wayland vulkan-icd-loader fontconfig freetype2
```

**Debian, Ubuntu, Mint** (Ubuntu 22.04 or newer, Debian 12 or newer)

```sh
sudo apt install build-essential clang pkg-config cmake nasm libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libwayland-dev libvulkan-dev libfontconfig-dev libfreetype-dev
```

**Fedora**

```sh
sudo dnf install gcc gcc-c++ clang cmake nasm pkgconf-pkg-config libxkbcommon-devel libxkbcommon-x11-devel libxcb-devel wayland-devel vulkan-loader-devel fontconfig-devel freetype-devel
```

**Windows:** install the [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/)
with the "Desktop development with C++" workload (it includes CMake), then rustup, and
[NASM](https://nasm.us) (its installer puts it in `C:\Program Files\NASM`, where the build
finds it; elsewhere, set `NASM` to the path of `nasm.exe`). To build the `.exe`
installer, also install [Inno Setup 6](https://jrsoftware.org/isinfo.php); for the `.msi`, the
[.NET SDK](https://dotnet.microsoft.com/download) and the WiX Toolset (see
[Building packages](#9-building-packages)).

**macOS** isn't supported for now. CI builds and tests the code there without the media helper,
so recording and the video tools don't work yet. It also builds a `.dmg` to try, but releases
have no macOS package.

### Optional Programs Used at Run Time

Captare runs without these, but some features need them. Install the ones you want to
work on:

| Feature | Programs |
|---|---|
| Screen recording on Linux | GStreamer with `gst-plugins-base` and `gst-plugins-good` (`ximagesrc` on X11, `pulsesrc` for sound), plus its PipeWire plugin on Wayland (`gst-plugin-pipewire` / `gstreamer1.0-pipewire` / `pipewire-gstreamer`) |
| Video previews, thumbnails and conversions from other programs' files on Linux | GStreamer's decoders: `gst-libav` / `gstreamer1.0-libav` / `gstreamer1-plugin-libav` for H.264 and AAC, `gst-plugins-bad` for more; VP8, VP9, AV1 and HEVC video and AC-3 and E-AC-3 sound need none (Captare has its own decoders) |
| Text recognition (OCR) | `tesseract` and at least one language, such as `tesseract-data-eng` / `tesseract-ocr-eng` |
| Screenshots and shortcuts through portals | your desktop's `xdg-desktop-portal` backend (`-kde`, `-gnome`, `-wlr`, …) |

[desktops.md](desktops.md) lists what each desktop needs.

Recording, GIF/WebP/APNG, conversions, thumbnails and the player all go through Captare's
media helper, `captare-media`, never FFmpeg. Captare finds it only beside its own program
(`lib/captare/` next to the `bin` folder of an install, the program's own folder, or a
development build's target folder) or where `CAPTARE_MEDIA` points. Build it next to a
debug build with:

```sh
cargo build -p captare-media --features worker --bin captare-media
```

## 3. Build and Run

```sh
cargo run -p captare                 # starts the app (tray icon and main window)
cargo run -p captare -- --help       # the command line; anything after -- goes to Captare
cargo run -p captare -- region       # one command, for example a region capture
```

The first build downloads and compiles all dependencies and takes several minutes. Later
builds only recompile what changed. Dependencies are built with optimisations even in
debug builds (see `[profile.dev.package."*"]` in `Cargo.toml`), so a debug build of
Captare stays responsive enough to use.

For a fast, optimised build:

```sh
scripts/build-release.sh             # writes target/release/captare and target/release/captare-media
scripts/install.sh                   # installs it to ~/.local (or: sudo scripts/install.sh /usr)
```

## 4. Run a Development Copy Next to Your Installed One

Captare allows one running copy per session: a second start hands its command to the
copy that is already running. A development build would therefore talk to your installed
Captare and share its settings and history.

To keep them apart, give the development copy its own folders:

```sh
DEV=/tmp/captare-dev
mkdir -p $DEV/config $DEV/data $DEV/cache $DEV/run && chmod 700 $DEV/run
WL="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"     # Wayland only: the compositor's socket
XDG_CONFIG_HOME=$DEV/config XDG_DATA_HOME=$DEV/data XDG_CACHE_HOME=$DEV/cache \
XDG_RUNTIME_DIR=$DEV/run WAYLAND_DISPLAY="$WL" cargo run -p captare
```

- `XDG_RUNTIME_DIR` decides which running copy a start talks to, so a separate one makes
  this a separate copy. Keep its path short: Captare puts a socket in it, and socket paths
  can't be longer than about 100 characters.
- `WAYLAND_DISPLAY` must become a full path, because the compositor's socket stays in
  the original runtime folder. On X11, leave out the `WL=` line and
  `WAYLAND_DISPLAY="$WL"`.

To try Captare on other desktops without leaving yours, see
[desktop-testing.md](desktop-testing.md): it runs compositors such as sway, Hyprland,
GNOME and i3 nested in a window.

## 5. How the Code Is Organised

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
assets/            icons, sounds, fonts and translations (assets/i18n/)
data/              desktop file, AppStream metadata, KDE service menu
packaging/         package recipes: Arch, RPM, Flatpak, Windows, macOS
scripts/           build, install, packaging and translation helpers
third_party/       vendored copies of gpui's backends with a few fixes (see its README), and
                   the codec sources in third_party/codecs (git submodules, LAME vendored)
docs/              this guide, the command line reference and desktop notes
```

The lower crates have no user interface and are tested on their own. The `captare` crate
builds the interface with [gpui](https://gpui-ce.github.io/): `src/ui/` holds the
windows, `src/app.rs` the app state, `src/cli/` the command line and `src/pipeline.rs`
what happens after a capture.

[State Machines](state-machines.md) describes how recordings, uploads, shortcuts, checks and
updates move from state to state, and what must always hold. Read a machine's section before
changing its code, and update it in the same change.

## 6. Tests and Checks

Run these before sending a change. CI runs the same and fails on any clippy warning.

```sh
cargo build -p captare-media --features worker --bin captare-media   # the tests run it
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p captare-media --features worker --all-targets -- -D warnings
sh scripts/clippy-release.sh    # as a release build sees the code
```

- **Comparison with FFmpeg:** some tests check `captare-media` against FFmpeg's output.
  They need a reference `ffmpeg` and skip without one: point `CAPTARE_REF_FFMPEG` at its
  program (some of the codec tests also take `ffmpeg` from the `PATH`). CI downloads a
  fixed FFmpeg build for them; it is only used by the tests and never shipped.

  ```sh
  CAPTARE_REF_FFMPEG=/usr/bin/ffmpeg cargo test --workspace
  ```

- **Random conversions:** this one makes files of random codecs, containers and cuts, and
  compares what `captare-media` converts and plays with what FFmpeg does. Run it after
  changing how files are read. `SEED:CASES` says where to start and how many, and
  `CAPTARE_RANDOM_KIND` picks some (`.avi`, `libx265`). A seed always makes the same file. What it
  finds goes into `RECIPES` in `convert_random.rs`, which every test run checks:

  ```sh
  CAPTARE_RANDOM=1:500 cargo test --release -p captare-media --features worker --lib -- \
    --ignored random_files --no-capture
  ```

- **Damaged video:** `damaged_video_is_harmless` in `captare-media` gives the linked
  decoders thousands of broken files; `CAPTARE_TEST_ROUNDS=100` runs more,
  `CAPTARE_TEST_SEED` starts elsewhere and `CAPTARE_TEST_KEEP=round.txt` writes down which
  round a crash was in. With AddressSanitizer in the C code (GCC, on Linux) it also sees
  what doesn't crash by itself:

  ```sh
  export CAPTARE_REF_FFMPEG=/path/to/ffmpeg   # a script that unsets LD_PRELOAD and runs it
  CFLAGS="-fsanitize=address -g" CXXFLAGS="-fsanitize=address -g" \
  RUSTFLAGS="-Clinker=gcc -Clink-arg=-Wl,--no-as-needed -Clink-arg=-lasan" \
  CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="setarch -R env LD_PRELOAD=$(gcc -print-file-name=libasan.so)" \
  ASAN_OPTIONS=detect_leaks=0 CARGO_TARGET_DIR=target/asan \
  cargo test --target x86_64-unknown-linux-gnu -p captare-media --features worker --lib damaged_video
  ```

  `CAPTARE_CODECS_NO_ASM=1` (another target folder) puts the parts that are otherwise
  assembly under it too.
- **Fuzz tests:** [`fuzz/`](../fuzz/README.md) gives the readers of files and server replies
  random broken input. Run its targets when you change a demuxer, a decoder or a parser.
- **Formatting:** the code isn't formatted with `rustfmt`, so don't run `cargo fmt` on
  the whole project: it would rewrite thousands of unrelated lines. Match the style of
  the code around your change.
- **Translations:** if you add or change text in the interface, run
  `scripts/update-i18n.sh` (see [Translations](#8-translations)).
- **Uploads:** the tests never contact real services. Upload code is tested against a
  local mock server (`captare_upload::mock`).
- **One crate at a time** is faster while you work, for example
  `cargo test -p captare-image`.

## 7. Debugging

**Logs.** Captare writes `captare-DATE.log` files to the `logs` folder in its data folder;
Debug → Debug Log shows the messages live. The module docs of
[`crates/captare-core/src/logs.rs`](../crates/captare-core/src/logs.rs) say which level a
message gets. Never log passwords, tokens, what the user typed, copied or uploaded, or the
links of uploads; known secrets are hidden anyway, but that's only the safety net. A crash
leaves `crash-*.txt` in the same folder, and so does a run that stopped reacting and was then
ended from outside. `did!(...)` logs a step of the user; the freeze watch
([`crates/captare/src/stall.rs`](../crates/captare/src/stall.rs)) names the last one.

Captare also logs to standard error. `RUST_LOG` gives more detail there:

```sh
RUST_LOG=debug cargo run -p captare
RUST_LOG=captare=debug,captare_capture=debug cargo run -p captare   # only Captare's own messages
```

**Test hooks.** Debug builds read `CAPTARE_TEST_*` variables that open a window, page or
menu in a given state, so you can check a screen without clicking through to it. Release
builds ignore them. [`crates/captare/src/debug_hooks.rs`](../crates/captare/src/debug_hooks.rs)
lists every hook with its values. For example:

```sh
CAPTARE_TEST_WINDOW=1200x800 CAPTARE_TEST_MENU=file-manager cargo run -p captare
CAPTARE_TEST_HISTORY_WINDOW=grid:0-3 cargo run -p captare -- history
```

To try the updater, pretend to be an older version: `CAPTARE_TEST_VERSION=0.1.0`, then
Application Settings → Updates → Check for Updates. A build from source can't install
updates itself, so it offers the download page. Setting `APPIMAGE` to a file in a scratch
folder makes it behave like an AppImage: it downloads the real release and replaces that
file.

**Other switches:**

| Variable | Effect |
|---|---|
| `CAPTARE_OVERLAY=fullscreen` or `layer-shell` | On Wayland, force how the capture overlay is shown |
| `CAPTARE_CSD=client` | Draw window decorations inside the window, even where the desktop offers its own |

**Examples.** Small programs for checking parts on their own:

```sh
# What Captare detects on this desktop, and a test capture:
cargo run -p captare-capture --example smoke -- /tmp/smoke.png
# Every annotation shape and image effect, rendered to files:
cargo run -p captare-image --example demo --release
```

## 8. Translations

Translations are TOML files in [`assets/i18n/`](../assets/i18n). To add a language,
copy `template.toml` to the language's code (for example `nl.toml`) and translate the
values. Then run `scripts/strip-i18n.sh`: the comments saying where each text appears
stay in `template.toml` only, so look them up there.

`scripts/update-i18n.sh` regenerates the template from the source code, then checks
every translation for missing texts, placeholders and plural forms. Run it after you add
or change interface text. To see which texts aren't translated yet, enable the
pseudo-language in a debug build: start with `CAPTARE_TEST_PSEUDO_LANGUAGE=1` and choose
it in Settings → Language.

## 9. Building Packages

Always build packages with `scripts/build-release.sh`, never a plain
`cargo build --release`. The script keeps the paths of your computer, such as your home
folder, out of the binary, and refuses a binary that still contains them.

| Package | Command | Notes |
|---|---|---|
| Arch | `scripts/build-release.sh && cd packaging/arch/local && makepkg -f` | `packaging/arch/PKGBUILD` builds from the release's source tarball instead |
| Debian / Ubuntu | `cargo install cargo-deb`, then `scripts/build-release.sh && scripts/gen-shell-files.sh && cargo deb -p captare --no-build` | Writes `target/debian/*.deb` |
| Fedora / RPM | `rpmbuild -bb packaging/rpm/captare.spec` | Needs the source tarball, with the submodules, in `~/rpmbuild/SOURCES`; see the `rpm` job in CI |
| AppImage | `scripts/build-release.sh && scripts/build-appimage.sh` | Needs `appimagetool` and the type-2 runtime; see the script's header |
| Flatpak | `scripts/build-flatpak.sh` | Needs `flatpak-builder` and the Freedesktop 26.08 SDK; see the script's header |
| Windows | `cargo build --release -p captare -p captare-console` (the console launcher, installed as `captare.com`), then on its own `cargo build --release -p captare-media --features worker --bin captare-media`, then `iscc packaging\windows\captare.iss` | Writes `target\Captare-<version>-setup.exe`. The script above is for Linux: a build made this way names your folders, so leave published builds to CI |
| macOS (to try, not released) | `packaging/macos/bundle.sh` | Run it on a Mac. Writes `target/Captare-<version>.dmg`, without the media helper. The app isn't notarized: after downloading one, run `xattr -dr com.apple.quarantine /Applications/Captare.app` to open it |
| Windows (.msi) | `dotnet tool install --global wix --version 5.0.2`, then `wix build packaging\windows\captare.wxs -arch x64 -d Version=<version> -d BinDir=target\release -o target\Captare-<version>-x64.msi` | Needs the [.NET SDK](https://dotnet.microsoft.com/download) and the release builds above |

Every package except the macOS one carries Captare's media helper, `captare-media`, built from source:
`lib/captare/captare-media` on Linux (`/usr/lib/captare`, `/app/lib/captare` in the
Flatpak, `usr/lib/captare` in the AppImage) and `captare-media.exe` beside `captare.exe`
on Windows. Build it on its own, not in the same `cargo build` as `captare`: built
together, its codecs would end up in `captare` too. The packages also carry `NOTICE` and
the licences of the codecs it links. Every package build needs the codec submodules:
GitHub's own tag archives leave them out, so CI publishes `captare-<version>-src.tar.gz`
with each release, which the RPM spec and the Arch PKGBUILD build from.

An AppImage only runs on systems whose glibc is at least as new as the one it was built
on. Release AppImages are built on Ubuntu 22.04 (glibc 2.35), so one built on a newer
distribution won't run on older ones.

## 10. Continuous Integration and Releases

[`.github/workflows/ci.yml`](../.github/workflows/ci.yml) runs on every push and pull
request:

1. Tests and clippy on Linux; tests on Windows. Each has several jobs side by side, and
   `Tests (Linux)` and `Tests (Windows)` have the result of them all.
2. Every package is built. A pull request that touches neither the packaging nor the
   dependencies gets only the Debian and the Windows packages.
3. Every package is installed on a clean system (Ubuntu, Debian, Fedora, Arch, plus
   Flatpak, AppImage and both Windows installers) and started. The `.msi` is also
   uninstalled again, to check it leaves nothing behind.

[`.github/workflows/macos.yml`](../.github/workflows/macos.yml) runs the tests and clippy on
macOS, without the media helper, on the maintainer's own Mac (forks skip it).

The tests, the Debian and the Windows package reuse the dependencies and codecs compiled by
the last run on `main`, so only what changed is compiled again. The packages of a release are
always compiled from scratch. Outside a release the packages are also optimised less: they
compile much faster, but are a bit larger and slower than the released ones.

A run started by hand (`gh workflow run ci.yml --ref main`) is a release build: it makes every
package exactly as a release ships it.

[`fuzz.yml`](../.github/workflows/fuzz.yml) runs the [fuzz tests](../fuzz/README.md) every
Monday.

Each package is kept as a download on the run's page, so you can try a pull request's
build without building it yourself.

Describe what users will notice under `## Unreleased` in `CHANGELOG.md`, with the headings
Added, Improved, Fixed, Security and Removed. Captare shows the file on its About page and in
the update window, and CI uses a version's section as its release notes.

To publish a release, rename `## Unreleased` to `## VERSION - DATE` and set the version in
`Cargo.toml`, `packaging/rpm/captare.spec`
(with a changelog entry), `packaging/arch/PKGBUILD`, `packaging/arch/local/PKGBUILD`,
and `packaging/windows/captare.iss`. Once that commit is on `main`, start a release build of it
(see above); its packages can be tried before anyone else gets them. Then push a tag such as
`v0.2.0` on the same commit. [`.github/workflows/release.yml`](../.github/workflows/release.yml)
publishes the packages of that release build, and waits for it if it's still running. A tag on
a commit without a release build that passed makes one first, which takes as long again.

A release has all packages, a `SHA256SUMS.txt` and two signatures of it on the Releases
page: `SHA256SUMS.txt.sig` (Ed25519, from the `UPDATE_SIGNING_KEY` repository secret, a PEM
private key) and `SHA256SUMS.txt.mldsa.sig` (ML-DSA-65, post-quantum, from the
`UPDATE_SIGNING_KEY_MLDSA` secret, a hex seed, signed by `tools/release-sign`, which is
never shipped). Their public halves, `packaging/update-signing.pub` and
`packaging/update-signing-mldsa.pub`, are built into the updater, which installs nothing
unless both signatures are valid. CI refuses to publish when a secret is missing or doesn't
match its file. Keep backups of both private keys: without them, installed copies can only
be updated by hand.

After a release is published, CI sends each package to [VirusTotal](https://www.virustotal.com),
one at a time. Each package's result and report link are added to a "VirusTotal" table at the
end of the release notes, and the report is also a deployment of the `VirusTotal` environment.
This needs the `VT_API_KEY` repository secret (the API key of a free
VirusTotal account); without it nothing is scanned and the release is published all the same.
VirusTotal keeps the files it is sent and shares them with security companies, which is fine for
files the Releases page offers anyway.
