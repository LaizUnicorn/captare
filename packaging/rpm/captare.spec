# Fedora's default compiler flags add build-path notes (annobin) to the binary; the
# release script sets its own.
%undefine _auto_set_build_flags
# The release binary is stripped: no separate debug-info package.
%global debug_package %{nil}
# Captare's media helper provides nothing to other packages.
%global __provides_exclude_from ^%{_prefix}/lib/captare/.*$

Name:           captare
Version:        0.1.53
Release:        1%{?dist}
Summary:        Screenshot, screen recording, annotation and upload tool
License:        GPL-3.0-or-later
URL:            https://github.com/LaizUnicorn/captare
# The release's source tarball: it has the codec sources (git submodules in
# third_party/codecs), which GitHub's own tag archives leave out.
Source0:        %{url}/releases/download/v%{version}/%{name}-%{version}-src.tar.gz

BuildRequires:  cargo >= 1.95
BuildRequires:  rust >= 1.95
BuildRequires:  clang
# The codecs captare-media links (third_party/codecs).
BuildRequires:  gcc
BuildRequires:  gcc-c++
BuildRequires:  cmake
BuildRequires:  nasm
BuildRequires:  pkgconfig(xkbcommon)
BuildRequires:  pkgconfig(xkbcommon-x11)
BuildRequires:  pkgconfig(xcb)
BuildRequires:  pkgconfig(wayland-client)
BuildRequires:  pkgconfig(fontconfig)
BuildRequires:  pkgconfig(freetype2)
BuildRequires:  desktop-file-utils
Requires:       xdg-desktop-portal
Requires:       vulkan-loader
# captare-media loads GStreamer at run time: recording (pipewiresrc from PipeWire's plugin
# on Wayland, ximagesrc on X11, pulsesrc for sound), and decoding for previews, thumbnails
# and conversions.
Requires:       gstreamer1
Recommends:     gstreamer1-plugins-base
Recommends:     gstreamer1-plugins-good
Recommends:     pipewire-gstreamer
Recommends:     gstreamer1-plugin-libav
Recommends:     gstreamer1-plugin-openh264
Suggests:       gstreamer1-plugins-bad-free
Recommends:     tesseract
Recommends:     tesseract-langpack-eng

%description
Captare captures regions, windows and monitors natively on Wayland and X11, records the
screen, annotates screenshots and runs ShareX-style after-capture workflows (copy, save,
upload to many hosts including ShareX custom uploaders, shorten URLs, OCR, QR codes).

%prep
%autosetup

%build
# A rustup toolchain lives in ~/.cargo/bin.
export PATH="$HOME/.cargo/bin:$PATH"
# captare and captare-media.
scripts/build-release.sh --locked

%check
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --release --locked --workspace

%install
DESTDIR=%{buildroot} CAPTARE_BIN=target/release/captare scripts/install.sh %{_prefix}
desktop-file-validate %{buildroot}%{_datadir}/applications/io.github.captare.Captare.desktop
# Executable (KDE asks for that) only in the package: rpm's shebang check reads every file that
# is executable here as a script and warns about this one.
chmod 644 %{buildroot}%{_datadir}/kio/servicemenus/captare.desktop

%files
%license %{_datadir}/licenses/captare/LICENSE
%{_bindir}/captare
%license %{_datadir}/licenses/captare/NOTICE
%license %{_datadir}/licenses/captare/codecs/
# Captare's media helper, in lib on every architecture.
%{_prefix}/lib/captare/
%{_datadir}/applications/io.github.captare.Captare.desktop
%{_datadir}/metainfo/io.github.captare.Captare.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.captare.Captare.svg
%{_datadir}/icons/hicolor/*x*/apps/io.github.captare.Captare.svg
%{_datadir}/icons/hicolor/symbolic/apps/io.github.captare.Captare-symbolic.svg
%attr(755,root,root) %{_datadir}/kio/servicemenus/captare.desktop
%{_datadir}/bash-completion/completions/captare
%{_datadir}/zsh/site-functions/_captare
%{_datadir}/fish/vendor_completions.d/captare.fish
%{_mandir}/man1/captare*.1*

%changelog
* Sat Jan 02 2027 Captare contributors - 0.1.53-1
- Secret text routing, AppImage SHA-256 re-check, upload naming, History delete locking, and OAuth/playback hardening

* Sat Jan 02 2027 Captare contributors - 0.1.52-1
- Upload, archive, history, and icon-theme reliability fixes

* Sat Jan 02 2027 Captare contributors - 0.1.51-1
- Distinct Image Effects icon and consistent sidebar icon assignments

* Fri Jan 01 2027 Captare contributors - 0.1.50-1
- State machine fixes, independent audio muting, photo metadata removal, multi-region/scroll fixes, macOS fixes, and cleanup

* Wed Dec 30 2026 Captare contributors - 0.1.49-1
- Fixed state machine races in recording, restart/quit, OAuth tokens, integrity checks, hotkeys, uploads, and updates

* Tue Dec 29 2026 Captare contributors - 0.1.48-1
- The recording bar works again over the selected area, and a stuck video decoder is got past

* Sat Dec 26 2026 Captare contributors - 0.1.47-1
- Recognized text and links are saved as files, and uploads can be anonymous

* Sat Dec 26 2026 Captare contributors - 0.1.46-1
- Emoji and other shapes can be rotated in the capture overlay

* Sat Dec 26 2026 Captare contributors - 0.1.45-1
- The emoji list no longer freezes the capture overlay, and freezes are logged

* Sat Dec 26 2026 Captare contributors - 0.1.44-1
- Edited copies from archives are kept, archived files are marked, and Last Backup is right after a failure

* Sat Dec 26 2026 Captare contributors - 0.1.43-1
- Compact theme-matched icon buttons in the Home toolbar and circular arrow icon for History scanning

* Sat Dec 26 2026 Captare contributors - 0.1.42-1
- Council audit fixes across security, data integrity, backup/archive reliability, IPC hardening, and History UI

* Sat Dec 26 2026 Captare contributors - 0.1.41-1
- Load archived and backed-up files inline in History, index backups and unindexed folders, and add 60 Days and Custom Debug Log retention options

* Fri Dec 25 2026 Captare contributors - 0.1.40-1
- Hover playback for animated thumbnails, video play watermark, silent Windows MSI in-app updates, and clickable Display Diagnostics monitor boxes

* Fri Dec 25 2026 Captare contributors - 0.1.39-1
- Fix changelog heading for v0.1.38 release (unified recording bar, uniform 42 px floating bars, Dotted/Solid recording border)

* Fri Dec 25 2026 Captare contributors - 0.1.38-1
- Unified single recording bar matching capture overlay floating bars (42 px tall, 32x32 icons, fixed width across phases) and configurable Dotted/Solid recording border

* Fri Dec 25 2026 Captare contributors - 0.1.37-1
- Movable and resizable pre-recording marching-ants border, single persistent recording bar, bolded recording outline, cross-window settings sync, uniform About page font

* Fri Dec 25 2026 Captare contributors - 0.1.36-1
- ShareX parity (Waves A, B, C1-C3), pre-recording toolbar, Pixel & Photo layers/animation, audio chime & shutter lead-in fixes, Windows backslash font fix, Display Diagnostics improvements

* Thu Dec 24 2026 Captare contributors - 0.1.35-1
- Analyze Image AI providers (10 providers, local and custom), full security and stability audit fixes

* Thu Dec 24 2026 Captare contributors - 0.1.34-1
- Auto Capture settings, webcam and sound choices for recordings, portable copy, MEGA, new README

* Wed Dec 23 2026 Captare contributors - 0.1.33-1
- Recycle Bin, text search in screenshots, second folder, safer uploads and downloads

* Wed Dec 23 2026 Captare contributors - 0.1.32-1
- Copy, Pin to Screen and the editors no longer lose a capture that should be saved

* Tue Dec 22 2026 Captare contributors - 0.1.31-1
- Failed uploads are kept and sent later, checked for their size, Try Again on the alert

* Tue Dec 22 2026 Captare contributors - 0.1.30-1
- Progress notifications while big files are saved or uploaded

* Tue Dec 22 2026 Captare contributors - 0.1.29-1
- Disable Uploads switch, single-key shortcuts on the recording bar

* Tue Dec 22 2026 Captare contributors - 0.1.28-1
- File integrity checks with a choice of hash, save retries and alerts, Include Mouse Cursor button, thorough logging

* Mon Dec 21 2026 Captare contributors - 0.1.27-1
- Delete, stop sharing and count clicks of uploads from History, frame-rate button on the recording bar, searchable links and text

* Sun Dec 20 2026 Captare contributors - 0.1.26-1
- Task Settings window, frame rates up to 240 matching the monitor, capture names, pop-up and archive fixes

* Sun Dec 20 2026 Captare contributors - 0.1.25-1
- Monochrome tray icon with the symbol of the colored one, red while recording

* Sun Dec 20 2026 Captare contributors - 0.1.24-1
- KDE Plasma and other Linux desktops: recording outline and bar, steady capture overlay, current icon

* Sat Dec 19 2026 Captare contributors - 0.1.23-1
- Favorites on Home and in the Archive window; erase button in every search box

* Sat Dec 19 2026 Captare contributors - 0.1.22-1
- Recording outline and bar on full screens; KDE Plasma finds windows as Windows does

* Sat Dec 19 2026 Captare contributors - 0.1.21-1
- Sound button on the recording bar; file types on thumbnails; windows keep their place on KDE Plasma

* Fri Dec 18 2026 Captare contributors - 0.1.20-1
- FFmpeg replaced by Captare's own media helper; Clear History dialog

* Mon Dec 14 2026 Captare contributors - 0.1.19-1
- Shortcut fixes: Ctrl+Shift+1-8, hotkey recording, Escape in text fields, editor text

* Sun Dec 13 2026 Captare contributors - 0.1.18-1
- Home view types, CPU Only rendering, magnifier grid, captare.com, many fixes

* Sun Dec 13 2026 Captare contributors - 0.1.17-1
- No flicker on the edge of the round magnifier

* Sun Dec 13 2026 Captare contributors - 0.1.16-1
- Fixes from a sweep of every feature; seamless region drawing; Plasma global shortcuts; sharp Linux icons; own sounds

* Wed Dec 09 2026 Captare contributors - 0.1.15-1
- Back up to any destination; backups that copy each file like rsync

* Wed Dec 09 2026 Captare contributors - 0.1.14-1
- Command line: backups, archive list and extract, history stats, Actions Toolbar

* Wed Dec 09 2026 Captare contributors - 0.1.13-1
- Backups, archives in Stats, windows reopen where they were left, tidier Image Effects and Settings

* Wed Dec 09 2026 Captare contributors - 0.1.12-1
- Wildcards and regular expressions in every search box

* Wed Dec 09 2026 Captare contributors - 0.1.11-1
- A fuller tray menu with buttons you choose, and the Actions Toolbar

* Tue Dec 08 2026 Captare contributors - 0.1.10-1
- Asks before quitting with unsaved edits; unsaveable captures get a copy
- Many fixes in captures, uploads, the archive, the editor and the tools

* Tue Dec 08 2026 Captare contributors - 0.1.9-1
- Videos (with sound), GIFs and other animations play in the previews
- The package carries Captare's own FFmpeg
- The recording bar goes away after a recording

* Mon Dec 07 2026 Captare contributors - 0.1.8-1
- Changelog in the app, Debug menu, log and crash reports

* Mon Dec 07 2026 Captare contributors - 0.1.7-1
- Recording works out of the box: ffmpeg is now required by the package
- The capture toolbar follows the mouse to other monitors
- Much larger right-click menu on Home and in History, with shortcuts
- Select several items on Home
- Ten archive formats to choose from, among them tar.gz, tar.bz2, tar.lz4 and plain tar
- The AppImage and Flatpak download their own ffmpeg when the system has none, and the
  update check keeps it up to date
- Captare starts on systems without any of the usual fonts

* Sun Dec 06 2026 Captare contributors - 0.1.6-1
- Search in Settings, scroll bars everywhere and smoother collapsible sections
- Starting Captare by hand opens its window in front
- Running recordings are saved when quitting or updating
- Damaged settings and secrets files are never overwritten
- Remote archives over 2 GB open; recordings follow a newly plugged audio device
- Many fixes in archiving, uploads, the editors and cut-off text

* Sun Dec 06 2026 Captare contributors - 0.1.5-1
- Archive old captures, in local folders and on upload destinations, with a viewer
- Several accounts per upload destination; fallback destinations per workflow
- Scrolling capture, new notifications and more image effects
- Windows: Explorer integration and built-in text recognition
- Fixes from the ShareX comparison; macOS packages are discontinued for now

* Sat Dec 05 2026 Captare contributors - 0.1.4-1
- Capture animation (flash and outline, can be turned off); overlay follows the monitor under the mouse
- Windows: themed title bar, working notifications, larger icon, fixed overlay offset
- Updates signed with Ed25519 and ML-DSA-65; post-quantum TLS key exchange (X25519MLKEM768)
- Secrets encrypted on Windows; settings import can't redirect saved secrets; safer defaults

* Sat Dec 05 2026 Captare contributors - 0.1.3-1
- Hotkeys page redone after ShareX: task menu, click-to-record hotkeys, per-row status
- Windows: overlay finds windows under click-through overlays, sits above the taskbar
- Windows: only one instance runs; the window opens in front after installing

* Fri Dec 04 2026 Captare contributors - 0.1.2-1
- Updates: a daily check (at a time you choose) offers to download and install new versions
- An update badge on the tray icon, Close to Tray setting, window opens after installing
- Windows: app icon, overlay and window snapping at display scaling above 100 %

* Thu Dec 03 2026 Captare contributors - 0.1.1-1
- Fix a crash when clearing the history
- Show which shortcut keys the desktop kept (KDE and other GlobalShortcuts portals)
- Windows .msi installer

* Sun Nov 29 2026 Captare contributors - 0.1.0-1
- Initial package
