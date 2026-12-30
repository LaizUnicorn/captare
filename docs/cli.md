# Command line

Every action of the app can be run from a terminal, a script or a desktop shortcut.
Each command also has a manual page: `man captare`, `man captare-capture`,
`man captare-history-list`, … (`captare COMMAND --help` shows the same text).

## Actions

Single-word actions are what desktop shortcuts bind: they hand the action to the running
app (starting it if needed) and return at once.

```sh
captare                    # open the window (starting Captare if needed); -b: only in the tray
captare region             # any action; delivered to the running instance
captare fullscreen | window | active-window | screen-record | screen-record-gif | ocr
captare upload FILE...     # upload files
captare edit FILE          # annotate an image
captare --workflow "Upload to S3" region
captare --help             # every action and subcommand
```

## Subcommands for scripts

Subcommands print results on stdout,
messages and errors on stderr, accept `--json` and `-q`, and exit with 0 (ok), 1 (failed),
2 (bad usage), 3 (`status`: not running) or 130 (cancelled).

```sh
# Screenshots. Without -o/--no-tasks your after-capture tasks run, like the hotkey, and the
# saved file and/or link is printed. Fullscreen, monitor, active window, --geometry and
# stored regions work without the app; region/window selection uses the running app.
captare capture fullscreen -o shot.png          # just the image (also --format, --delay)
captare capture monitor 1 -o - | wl-copy        # PNG on stdout
captare capture region --geometry 0,0,800,600 --no-tasks   # save to the screenshots folder
captare capture region -o sel.png --upload      # select, save, upload, print the link
captare capture active-window --clipboard --no-cursor

# Uploads without the app (configured destinations, history recorded). Image metadata is
# removed when the setting is "Ask" (the CLI can't ask); --keep-metadata keeps it. A photo
# that can't be cleaned (a DNG camera raw file, say) is then not uploaded.
captare upload --print a.png b.zip              # one link per line
echo hello | captare upload --text              # text host
captare upload -d imgur --json shot.png
captare shorten https://example.com/a/long/link
captare destinations list --kind image

captare history list --limit 5 --json           # also search, show, open, copy-url, delete
captare history search "*.{png,jpg}"            # wildcards; text alone is found anywhere
captare history search "/^shot_[0-9]+/"         # a regular expression between slashes
captare history clear                           # asks first (--yes in scripts); files are kept
captare history stats                           # the Stats view: kinds, hosts, days, archives

captare qr encode "hello" -o qr.png ; captare qr decode qr.png ; captare qr scan
captare ocr shot.png ; captare ocr --screen
captare hash --algorithm blake3 file.iso ; captare metadata strip photo.jpg -o clean.jpg
captare image convert a.png -o a.webp ; captare image resize a.png -o b.png --scale 50
captare image effects a.png -o b.png --preset Showcase
captare color pick                              # via the app

# Pack old captures away now, as set in Settings → Archive (--dry-run: only list).
captare archive --older-than 90
captare archive list                            # the archives; --files or a search for files
captare archive list "*.mp4"
captare archive extract 2026-11.7z -o restored  # all files, or name some after the archive
captare archive extract 2026-11.7z.age shot.png --key my.key
captare archive extract 2026-11.7z --password-stdin < password.txt
captare archive extract "Captare Mirror/Screenshots/shot.png.age"   # one file a backup encrypted
# Encrypted archives open with the password or key file saved in Settings → Archive unless
# given here; archives kept on a destination are downloaded first.

# Back up now, as set in Settings → Backup (even while scheduled backups are off).
captare backup --dry-run                        # what would go in; --full for a full backup
captare backup ; captare backup list           # with each file's link where there is one
captare backup destinations                     # where backups can go; then:
captare config set backup.destination s3 ; captare config set backup.mode mirror
# As set there: archives, or a copy of each file (only new and changed files are sent; --full
# sends them all again), to a folder or any destination.

captare record start [--gif] [--fullscreen|--window] ; captare record stop   # via the app
captare open settings ; captare status ; captare quit   # quit waits until it has exited
captare open actions-toolbar                    # show or hide the Actions Toolbar
captare workflow list ; captare workflow run "Upload to S3"
captare config get capture.backend ; captare config set general.play_sounds false
captare config edit                             # $EDITOR; checked before saving
captare completions bash|zsh|fish ; captare man --dir DIR   # man pages
```

`config` only touches `config.toml`; secrets are never printed or set from the command line.

**Windows:** `captare.exe` is a windowed program, so that starting it from Explorer or at
sign-in opens no console window, and cmd and PowerShell don't wait for such a program. The
installers therefore put `captare.com` beside it, a small console program that the shells
pick first when you type `captare`: it runs `captare.exe` with the same arguments, waits,
passes on its output and exit code, lets it read the terminal (so `captare history clear`
can ask) and passes Ctrl+C on. When a command starts the app itself (`captare`, or an action
while Captare isn't running) the prompt comes back as soon as the app runs. Typing
`captare.exe`, or starting it from a script by that name, still works, but the shell doesn't
wait for it. The install folder (`%LOCALAPPDATA%\Programs\Captare`) isn't added to `PATH`;
add it to type just `captare`, or run `captare.com` by its full path.
The packages and `scripts/install.sh` install the completions and the manual: `man captare`, plus a
page for every command (`man captare-capture`, `man captare-history-list`, …).

## Portable Copy and Separate Folders

- **Settings > General > Portable Copy** makes a folder with Captare in it. A `Captare Data`
  folder beside the program holds its settings, history and captures, so the whole folder can
  move to a USB stick. Saved passwords work only on the computer and account they were typed on.
- `captare --data-dir FOLDER` keeps everything in that folder instead of the usual ones. It
  runs beside your normal Captare. Give the same `--data-dir` to every command meant for it:

```sh
captare --data-dir ~/captare-work
captare --data-dir ~/captare-work history list
```

## For Administrators

Uploads and updates can be turned off for everyone on a computer. The settings then show that
an administrator turned them off, and can't turn them on again.

- **Windows:** DWORD values of `1` under `HKEY_LOCAL_MACHINE\SOFTWARE\Policies\Captare`:
  `DisableUploads`, `DisableUpdates`.
- **Linux:** the file `/etc/captare/policy.toml`:

```toml
DisableUploads = true
DisableUpdates = true
```
