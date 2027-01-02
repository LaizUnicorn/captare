# Changelog

What changed in each version of Captare, newest first. Captare shows this list on its
About page and, when there is an update, in the update window.

## 0.1.53 - 2027-01-02

### Fixed

- Uploading secret text via a custom file extension now checks the actual filename when deciding
  not to save it to disk
- AppImage updates re-verify the downloaded file's SHA-256 after waiting for recording/edits
  to finish, matching the other installers
- Cancelling the Same File Names dialog no longer increments the auto-increment counter, and
  uploaded files record their renamed filename in History
- Deleting a History entry no longer holds the History database lock during Recycle Bin or
  network file deletion
- Windows atomic no-replace moves now check `ERROR_ALREADY_EXISTS` / `ERROR_FILE_EXISTS`
  directly instead of relying on a post-failure metadata check
- Playback helper stderr errors are joined before falling back to the generic exit-status error
- OAuth token parsing saturates oversized `expires_in` values instead of overflowing
- Scheduled backups skip starting while archiving is running, and config reload no longer
  notifies integrity settings twice

## 0.1.52 - 2027-01-02

### Fixed

- Local uploads no longer overwrite another process's file when choosing a unique name, and
  a lost upload response is not retried or sent to a fallback and stored twice
- Secret redaction preserves the error kind that controls retries and fallback destinations
- Archived originals are deleted only when their content still matches the verified archive;
  same-size replacements with unchanged timestamps are kept, and archive listing/extraction
  has member and decompressed-size limits
- History deletion is atomic and reports database/lock failures instead of leaving stale entries
- Icon theme changes clear cached lookups, Windows theme paths cannot escape icon folders,
  and external Image Effects icons no longer fall back to a scores icon

## 0.1.51 - 2027-01-02

### Fixed

- Image Effects now has its own sliders icon instead of sharing the Favorites star, with consistent SVG proportions
- Task Settings and Destination Settings now have distinct sidebar icons, and external icon themes no longer map Image Effects to a star

## 0.1.50 - 2027-01-01

### Fixed

- Annotation editor: overlapping saves can no longer overwrite newer saves, Done/Upload/auto-close
  check for edits made during render, Copy reports success only after the clipboard write succeeds,
  undo/redo/tool switches cancel stuck drags, text editing ends before inserting/pasting shapes,
  zero-pixel moves no longer add phantom undo steps, and image ops use a drop guard with busy notices
- Video player: closing cancels in-flight loads, scrub timers, and last-picture fetches, disables
  controls, surfaces helper errors instead of silent EOF, syncs active audio with global Mute, and
  checks image dimensions for overflow before allocating
- Shortcut backends: macOS uses one shared listener thread and releases hotkeys on drop; KDE
  `kglobalaccel` serializes registrations and re-checks stop after each D-Bus message
- Recording & clipboard: each sound source of a recording can be muted on its own, Linux preserves
  an intact first sound part if appending fails, audio-only recordings save sound even if the blank
  video fails, X11 `INCR` transfers refresh their timeout on progress, and the CLI clipboard helper
  reports errors cleanly on broken pipes and reaps timed-out helpers
- Uploading HEIC, AVIF, and TIFF photos now removes location and other private metadata when
  requested
- Windows recording keeps going when the screen can't be captured (PC lock, Ctrl+Alt+Del, UAC)
- Screen content outside freehand and ellipse captures is cleared instead of left in transparent pixels
- Pressing Back during capture now captures the window under the pointer instead of a stale one
- Building the Arch or RPM package yourself, or testing with `cargo test --release`, no
  longer changes or deletes files of the Captare you use: those tests now keep to a test
  folder, as other test runs do
- **Multiple Regions** with **Capture on Mouse Release**, in **Region (Transparent)** or with
  both toolbars off: a Ctrl-drag no longer captures when you let go, so you can add more areas
  and capture them together with Enter
- The Video Player now says when it can't read a file, instead of showing a black picture
- A pinned image no longer shrinks, or with Ctrl gets more transparent, when you scroll
  sideways, turn the mouse wheel with Shift held or finish a touchpad scroll
- The pixel art editor no longer zooms out on those scrolls with Ctrl held
- With Ctrl held, a sideways swipe that drifts up or down a little no longer zooms the
  image editor
- Shift with the mouse wheel moves the image sideways in the image editor (Windows, Linux)
- Ellipse capture with **Multiple Regions** on: every area you draw is now outlined as an
  ellipse on screen and cut to it in the picture. Before, only the last one was, and the earlier
  ones were captured as whole rectangles
- Scrolling sideways, or with Shift held, no longer makes the magnifier's sample smaller
  when the wheel resizes it
- **Multiple Regions**: the areas you set aside with Ctrl-drag stay on screen when nothing is
  selected, for example after a right click dropped the last one, and so does the window or
  screen that would be captured with them. Before, they were hidden but still captured
- **Multiple Regions**: where only one area is used, such as for a recording, a scrolling capture
  or text recognition, Ctrl-drag now draws a new area. Before, the earlier one stayed on screen
  and was then left out
- macOS: fixes for Delete key, Trash, Active Window bounds, Screen Recording permission prompt,
  app bundle/Dock/menu/reopen/Open With, key symbols, Apple Vision OCR default, and print dialog

### Removed

- The "Remove Private Metadata" switch in the task settings, which did nothing: it changed
  no saved or uploaded picture
- The SendSpace, Lambda and Slexy destinations: none of the three services can be used any
  more. If your settings still name one, choose another destination. Keys you saved for them
  stay in `secrets.toml` until you delete their lines there
- AI models that their providers have retired, or are about to, are no longer in the built-in
  model lists
- Captare no longer shows JPEG 2000 pictures (.jp2, .j2k, .j2c), which version 0.1.20 added.
  The History preview and the Video Player now treat them like any other format Captare can't
  read. To view one in Captare, convert it to PNG or JPEG in another program
- Windows: Captare no longer guesses the kind of audio device to time the shutter sound. The
  sound now starts with 0.12 s of silence on every device, unless another of Captare's sounds
  has just ended. With wired speakers, and while other audio plays, it can come a little later
  than before

## 0.1.49 - 2026-12-30

### Fixed

- Pausing, stopping, and starting another recording can no longer replace or stop the wrong
  recorder, and a cancel during startup is now honored
- Discarding a recording no longer deletes another program's file that shares the output name
- Restarting saves any running recording before starting the new process, and a later Quit
  replaces a pending Restart
- Renewed sign-in tokens are saved while uploads are still running and only applied to the
  sign-in they came from, so older tokens can no longer overwrite newer ones or undo a sign-out
- Integrity checks now tie each hash to the exact version of the file checked, stop when results
  cannot be saved, and keep missed or rescheduled runs
- Shortcut registrations now run one at a time so only the newest counts, and an unresponsive
  desktop shortcut portal times out after 2 minutes
- **Stop All Uploads** now also stops uploads that have not started yet or sit between retries
- Accepting an update now waits for a scheduled check that is already running instead of
  skipping the download

## 0.1.48 - 2026-12-29

### Fixed

- The recording bar can be used again when the selected area reaches over it, such as a whole
  screen: the frame around the area lay on top of the bar and took every click (Windows)
- Around a whole screen, the frame no longer blocks the mouse before the recording starts
  (Windows)
- A video preview, thumbnail or conversion no longer waits forever in the rare case that the
  system's own video decoder gets stuck, on Windows after jumping to another place, on Linux
  while a file opens: the file is then opened again. If that doesn't help, Captare says that
  the decoder stopped answering

## 0.1.47 - 2026-12-26

### Added

- Recognized text, text from QR codes, AI image descriptions and text you upload are saved as
  files with your captures: **TXT** by default, or RTF, CSV, MD or DOCX. Text sent as a
  secret (OneTimeSecret, PrivateBin) is not
- Shortened links and links from QR codes are saved as files that open them: **URL** by
  default, or WEBLOC (macOS), DESKTOP (Linux) or HTML. Both are under File Naming in the
  Task Settings, also per workflow
- **Upload Anonymously** for Imgur, Catbox, vgy.me, img.fish, Pastebin and OneTimeSecret:
  uploads go out as a guest's while your account stays set up

### Improved

- Home and the History window show the beginning of a text, or the address of a link, as its
  thumbnail, and the preview shows the text

### Fixed

- Recognizing text or scanning a QR code no longer adds a picture without a file to the
  History, only the text or link

## 0.1.46 - 2026-12-26

### Added

- Emoji, boxes, ellipses, text, speech balloons and pictures can be rotated right in the
  capture overlay, as in the image editor: drag the round handle above the selected shape
  (hold Shift for steps of 15°)

## 0.1.45 - 2026-12-26

### Improved

- When Captare stops reacting, the log says so while it happens, for how long, and what was
  done just before. If it is closed in that state, the next start offers a report, as after a
  crash
- The log follows every step in the capture overlay and the image editor: tools, shapes,
  text (its length only), undo, selections, image operations and how the capture ended

### Fixed

- Opening the emoji list, or placing the first text, no longer freezes the capture overlay
  for seconds while the fonts are looked up: the list says **Loading Emoji…** until it is
  ready

## 0.1.44 - 2026-12-26

### Improved

- Home and the History window mark files that are now only in an archive or a backup, also in
  search results. Point at the mark to see which archive or backup

### Fixed

- A copy opened from an archive or backup and changed in another program is no longer deleted
  when Captare closes: it is moved to **Edited Copies** in the screenshots folder, and Captare
  says so the next time it starts
- **Last Backup** in Settings no longer shows a time when a scheduled backup failed

## 0.1.43 - 2026-12-26

### Improved

- Converted the Home toolbar's **Favorites**, **View**, and **Clear History** controls into
  compact, theme-matched `32×32` icon buttons with a subtle vertical divider before Clear
  History and balanced optical alignment
- Switched the **Scan Captare Folders, Archives & Backups** button icon from an archive box to
  a clockwise circular arrow (`rotate-right`) in both the Home toolbar and History window

## 0.1.42 - 2026-12-26

### Fixed

- Excluded `secrets.toml` and `secrets.toml.unreadable*` copies from unencrypted backups on
  Linux, masked stored secret inputs in Settings with a Show/Hide toggle, and cleared Archive
  viewer password input on Escape
- Enforced an allowlist when opening files extracted from archives or backups (blocking
  executables, scripts, installers, `.svg`, and `.svgz`) across History, Home lightbox, and
  Archive Viewer (before extraction as well as after)
- Tightened URL download checks: normalized IPv6-mapped IPv4, failed closed on DNS errors,
  handled IPv6 literals directly, decoded NAT64 `64:ff9b::/96` embedded IPv4 (preserving DNS64
  public sites while blocking private targets), blocked `0.0.0.0/8`, CGNAT `100.64.0.0/10`,
  multicast, broadcast, and `240.0.0.0/4` (and `198.18.0.0/15` for literal IPs only, preserving
  fake-IP TUN proxies), while keeping plain-HTTP LAN exceptions narrow
- Hardened IPC against stalled connections and stale tokens (`MAX_CONNS = 16` with `busy` reply,
  rejecting stale tokens when no instance holds the lock, and blocking lock handoff via
  `F_SETLKW` / `File::lock()` after `--replace`)
- Prevented stored archive and backup copies from being overwritten or recorded as live paths on
  Edit, Pin → Annotate, Open, or Upload Again (with durable `unsent` retries for failed uploads
  and atomic scratch copies that clear read-only safely and preserve newer user edits)
- Fixed mirror backups failing on foreign-uid network mounts (creating new `Captare Mirror`
  folders with `0700` without altering existing folders or ownership checks, and setting `0600`
  on `history.sqlite3` copies on Unix), handled backup folders equal to or enclosing capture,
  thumbnail, or config roots, and added `RunningGuard` plus hourly backoff on scheduled lock
  failures
- Sanitized remote archive filenames, fixed filename collision loops, flushed `.part` files to
  disk before rename/delete in recording finish and archive copies, and ran daily log cleanup
  on rollover
- Fixed History preview responsiveness and edge cases: dropped the History lock before disk
  probes, made `STORED_IDS` stale-while-revalidate with generation tracking, retried queued
  remote actions, stopped locked local candidates from downloading remote backups before
  prompting, fixed Home lightbox Unlock Cancel re-prompting, preserved active scratch folders in
  `clean_viewed`, closed leaked recording overlays, and clamped custom log retention input

## 0.1.41 - 2026-12-26

### Added

- History now loads archived and backed-up files inline across both the History window and Home
  History lightbox (local unencrypted archives and mirror copies load automatically; encrypted
  containers show an inline password/key unlock prompt; remote containers load on demand)
- Added a `backup_files` index in History SQLite for Full/Changes backup archives and mirror
  backup copies (preferring local mirror, then local archive, then remote), separate from
  `archive_files` so Archive Viewer and Stats stay accurate
- Added a **Scan Captare Folders, Archives & Backups** button to both History toolbars to discover
  and index unindexed files in live capture folders, local archives, `Captare Mirror/`, and backup
  archives without duplicating entries
- Added **60 Days** and a **Custom** exact-days retention option (1–3650 days via text input or
  stepper) under **Settings → Debug Log → Keep Log Files**

## 0.1.40 - 2026-12-25

### Added

- Animated image thumbnails (`GIF`, `WebP`, `APNG`, animated `PNG`, `AVIF`, `JXL`) now play on
  mouse hover across Home and History views
- Video thumbnails now show a proportional play-button watermark across Home, History, and
  Archive views

### Improved

- Display Diagnostics monitor boxes are now clickable to select a monitor and focus its details
  below (clicking again shows all monitors; Copy and Save still export the full report)

### Fixed

- In-app Windows `.msi` updates now run silently (`/qn /norestart LAUNCHAFTER=1`) to avoid
  Microsoft's glitched `/passive` dialog text overlap while still relaunching Captare cleanly

## 0.1.39 - 2026-12-25

### Fixed

- Uses the allowed `Improved` heading in the changelog so release builds pass all checks

## 0.1.38 - 2026-12-25

### Added

- `Recording Border` setting in **Task Settings → Screen Recording** (`Dotted` default / `Solid`)
  with live switching during recording

### Improved

- Single unified recording bar across `PreRecord`, `Countdown`, and `Recording` matching the
  capture overlay's floating bars (`rounded_lg`, `p(4)`, `gap(2)`, `bg(0.96)`, `border_1`,
  `shadow_lg`, `grip`, `1×20` separators, `widgets::selectable` controls), locked to one fixed
  width per mode so clicking Record never resizes the bar
- Aligned the annotation toolbar, quick action bar, and unified recording bar to uniform
  `32 × 32` buttons (`42 px` tall)
- `System Audio` and `Microphone` toggles in the recording bar now call `switch_sound` live while
  recording, and option menu hover matches `ui/menu.rs` (`t.surface_hover`)

## 0.1.37 - 2026-12-25

### Fixed

- Pre-recording border (Windows) can now be moved by dragging its interior and resized from all 8
  edges/corners before starting, saving any adjustment to `capture.last_region` and restoring
  click-through immediately on Record
- Clicking Record now keeps the same bar and border windows alive through Countdown and Recording,
  resizing in place to the original action bar layout (`356 px` GIF/audio, `396 px` video) while
  preserving its dragged position
- Pre-recording uses the exact 1 px white capture marching-ants border, and countdown/paused/
  recording use a bolded 3 px marching-ants version in the theme's warning/danger colors
- Cross-window settings sync: the recording bar reads live sound state, the pre-recording loop
  refreshes the webcam preview when Task Settings changes `recording.webcam`, and debounced text
  edits refresh other open windows after saving
- Uniform About page font: file paths and CLI commands now use the app's `theme.font_family`
  (`Segoe UI` on Windows, system sans on Linux) with proper `\` backslashes

## 0.1.36 - 2026-12-25

### Added

- Pre-recording toolbar (ShareX-style) with Record, Webcam toggle/preview, System Audio &
  Microphone toggles/selectors, Show Cursor, Mouse Highlighter (Windows), FPS, Settings and Cancel
  (can be disabled via `pre_record` in Recording settings)
- Pixel Editor multi-layer editing (`Normal`, `Multiply`, `Screen`, `Overlay`, `Darken`, `Lighten`,
  `Diff` blend modes, opacity, visibility, duplicate, reorder, merge down, flatten, full-stack
  undo/redo)
- Pixel Editor animation timeline with frames, per-frame duration, onion skinning, live playback,
  and animated GIF export
- Photo Editor overlay layers with blend modes, opacity, visibility, duplicate, delete and reorder
- Image Editor: inline Background Settings sidebar, `Flatten Image` (`Ctrl+Shift+F`),
  `Toggle Toolbars` (`Ctrl+H`), and toolbar customization (show/hide & reorder tools inside Tool
  Shortcuts)
- Region overlay: `dim_all_except_selection`, separate Center & Screen crosshair toggles, custom
  info text template (`$x`, `$y`, `$r`, `$g`, `$b`, `$hex`, `$HEX`, `$n`), magnifier outer size and
  scroll action (`Zoom`/`Resize`), and `SwapToolType` / `CaptureSelection` mouse-button actions
- Recording & Pin to Screen: audio gain unlocked up to 400%, webcam width %, margin & FPS, and
  extra Pin to Screen options (`scale_step`, `opacity_step`, `keep_center_location`,
  `high_quality_scale`, border/background colors, minimize size)
- Image Effects: `DrawLine`, `DrawShape`, extended `WindowFrame` params (`title`, `corner_radius`,
  `shadow_size`, `padding`), and ShareX v22 `.sxie` preset import mappings
- OpenRouter quick preset for Analyze Image and Custom URL Template sharing UI (`{url}` / `$url$`)

### Fixed

- The start-recording sound now plays synchronously before audio capture opens (with a brief output
  drain pause), so it is no longer captured in the recording
- The screenshot shutter sound dynamically adapts its silent wake-up lead-in to the active Windows
  audio device (Bluetooth/USB/DisplayPort/analog/active/recent), preventing clipped clicks when
  headsets wake from sleep
- Fixed backslashes rendering as `¥` in monospace fields on Windows by using `Consolas`
  (`theme::mono_font()`) instead of generic `"monospace"`
- Idle recording menu items (`Stop`, `Pause or Resume`, `Restart`, `Abort Recording`) are now
  hidden when no recording is active
- Display Diagnostics now shows real monitor model names on Windows (`QueryDisplayConfig`), a
  refresh timestamp, a capture vs. window-system layout match verdict, and device/model tile labels

## 0.1.35 - 2026-12-24

### Added

- Analyze Image has its own entries for OpenAI, Anthropic, Google DeepMind, Microsoft, NVIDIA, Meta,
  Amazon Web Services, xAI, Mistral AI and DeepSeek, each with the models that can read pictures.
  Captare loads a provider's current list with your key, so new models appear on their own
- Every provider keeps its own API key, address and model. Amazon Web Services works with a Bedrock
  API key or with an access key
- Ollama, LM Studio and your own providers (Add Custom Provider), on this computer, in your network
  or on the internet. Local ones need no key
- What you set up before stays as it is, under OpenAI-compatible or Anthropic

### Improved

- Analyze Image says what is wrong when a provider refuses: the key, the model, too many requests,
  no credit left, or a model that can't read pictures
- Models that think before they answer get extra room for it (`ai.thinking_tokens`), so they no
  longer run out before the description

### Fixed

- Full codebase audit fixes across uploads, settings, capture/recording, history, tools, codecs,
  media helper, and UI stability
- Security hardening: public-host checks on tool downloads, `Disable Uploads` enforced in Analyze
  Image (including model list fetch), browser data URLs, Share With, and immediate refusal without
  retries when uploads are turned off; stricter validation for S3 buckets, Bitly segments,
  Imgur album links, and non-finite TOML floats
- Fixed a heap buffer overflow in the libde265 AVX2 shim, overflow/EOS handling in SVT-AV1,
  buffer alignment and bounds checks in libwebp/x264/x265, Opus error rollback timing, and
  defensive bounds/null guards in `captare-media` (including MKV SimpleTag nesting DoS and
  LosslessReader allocation cap)
- Fixed Windows tray menu double-scaling at 125%+ DPI, mouse button swap handling, HDR frame
  release on errors, maximized window border checks, lock-free webcam polling, history NOCASE
  lookups and orphaned hash cleanup, duplicate history delete rows, and UI-thread stalls when
  renaming history items or forgetting archives
- Fixed clearing optional settings and `output.second_dir`/sound file paths via `captare config`,
  live draft handling in Custom Uploaders, and stale async result guards across tools
- Fixed 8 bugs in Analyze Image AI providers: host normalization, Azure Claude endpoint rewriting,
  Microsoft Chat-to-Responses fallback error reporting, filtering thinking/reasoning blocks from
  Chat Completions arrays, local model probing and strict JSON checks, cache key scoping by API
  format, mutex-guarded model cache writes, and preserving legacy keys when a provider has its own

## 0.1.34 - 2026-12-24

### Added

- Auto Capture has its settings in the app, in Task Settings > Screenshot: what to capture, the
  time between captures, when to stop, and waiting for uploads to finish. It starts and stops
  there too
- Custom Region, in Task Settings > Screenshot: type the area or select it on the screen
- Uploads never replace a file of the same name. Captare shows which names are taken and lets you
  change them one by one, or give all files of the upload one new name. Where nobody can be
  asked, such as on the command line, the new file gets a number
- Drag captures from Home or History into other programs, drop files, text or links anywhere on
  the main window to upload them, and press Ctrl+V on Home to upload what you copied (Captare asks
  first)
- Recordings: choose which output and which microphone are recorded, and how loud
- Recordings: show your webcam in a small window while recording, round or rectangular, in any
  corner. Off by default
- Block the Webcam, in Settings > Uploads & Privacy: Captare then never opens a webcam, nor looks
  for one
- Record Audio Only saves what you hear or say as an M4A file
- A Restart button on the recording bar starts the same recording again
- Follow a Moving Window (Windows): a recorded window stays in the video when you move it
- Capture an ellipse, or a window picked by part of its title
- Region selection snaps to panels inside windows, or to every button and field (Windows). Hold
  Ctrl while drawing to move the selection
- Region selection on only the monitor with the mouse, and a choice of what the right, middle
  and side mouse buttons do in it
- Scrolling Capture can scroll with the scroll bar, the arrow key or Page Down where the mouse
  wheel does nothing
- Transparent Windows (Windows): a captured window keeps its see-through parts, round corners
  and shadow
- A welcome window on the very first start: language, theme and starting with the desktop
- Portable copy: Captare in a folder that holds its settings, history and captures, for a USB
  stick. Made in Settings > General. `--data-dir FOLDER` starts a second Captare that keeps
  everything in that folder
- Task Settings: another file name for window captures; a random effect preset, effects only on
  captures of an area, or the effects window first; what a thumbnail's name gets added, and no
  thumbnails of small pictures
- Uploads: the file behind a copied link, the type of uploaded text and what to put around it, an
  emptied clipboard when an upload starts, and an After Upload window that closes by itself
- Settings: how many recent items the tray menu has and in which order, ignoring a shortcut that
  repeats, and a main window that stays on top (Windows). Toggle Light/Dark Theme can be a hotkey
- Command line: `captare https://…` uploads the file behind a link, and `captare TOOL FILE` opens
  a tool with a file, such as `captare image-resizer photo.png`
- Network Monitor in Tools: how fast the internet answers as a graph, and a log of when it was
  gone. It checks only while its window is open
- Hotkeys to take the border off the window in front, to keep it above the others, and to open
  the tray menu at the mouse
- Mouse Highlighter, Borderless Window and Keep Above Others now work on Windows. The highlighter
  can run while recording only
- By File Type, in Task Settings > Uploads: send some file types to another destination
- Remote Storage Browser: make folders and rename. A Browse button in the destination settings
  chooses the folder uploads go to. Nothing on the server is ever replaced
- Imgur uploads to an account can go into an album
- MEGA as a destination. Files are encrypted on your computer before they are sent
- Import ShareX's effect presets (`.sxie`) with their pictures, and turn single effects of a
  preset off without losing their settings
- More codes for file names: `%ra{10}` for ten random characters, `%i{4}` for a counter with
  zeros in front, random words, animals and emoji, a line of a text file, and counters in other
  number systems
- The text recognition window shows the picture with a box around every line. Pick lines there, and
  search for the text or translate it in your browser
- Editor: the canvas grows when you draw past its edge (Options turns it off), a crop can be
  adjusted before it is applied, four arrow styles, recent images, and your own tool shortcuts
- Pins: size, opacity, corner of the screen, border and shadow, in Task Settings > Pin to Screen
- Image Beautifier: your own picture or nothing as the background, fixed proportions such as 16:9,
  inner padding, and evening out uneven edges. It remembers your settings
- Video Converter: quality, width and frame rate
- Color Picker: type a color in any format, and pick from the recent ones
- Browser Extension, in Settings > General: "Upload with Captare" in the right-click menu of
  Chrome, Edge, Brave, Firefox and others, for pictures, videos, links and selected text. Off by
  default
- Custom uploaders are made and changed in a form. The JSON is still there, one click away
- 157 more image effects, with their options: frames and borders, film and print looks, glitches,
  mosaics, warps, 3D turns, weather, neon, pencil and ink, Remove Background and more. ShareX
  presets that use them can be imported
- History notes the program and window title of each capture (Settings, History, can be turned
  off): search and filter by them, and see which programs you capture most
- Import a folder of pictures and videos into History; the files stay where they are
- Edit an entry's type, destination and links by hand
- More statistics: the last 12 months as a calendar, hours, weekdays and days in a row, also as a
  picture to share
- Stop one upload and let the others go on (in the sidebar)
- History can hide entries whose file is missing, and remember the last search
- Watch folders can have the settings of a hotkey each (destination, tasks, names) and list which
  files count
- Pictures uploaded as files, from a watch folder or the clipboard can go through the after-capture
  tasks first (Task Settings, Uploads)
- If the File Exists: keep both, ask, replace (the old file goes to the Recycle Bin) or don't save
- Your own sounds for captures, finished tasks, actions and errors, each with its own switch
- Choose the buttons of notifications, and Delete File as a button or click
- Measure finds the edges of what is under the mouse: point at a button or a gap and its size shows
- Hash Checker can compare two files
- Tools have more options, and keep them: alignment, spacing, rows and background in Image
  Combiner; depth, hidden files, sizes, full path and your own style sheet in Directory Indexer;
  height, format and folder in Image Thumbnailer; separate pictures, random moments, file
  details, spacing, shadow and border in Video Thumbnailer; compression, transparency, background
  and file names in Image Converter; cropping, scale, quality and repeats in the GIF tools; an
  output folder in Image Splitter
- Home: a click can open the file, its folder, its link or the editor; names can be above the pictures or hidden; pictures dropped on another one open the Image Combiner
- History menus: Show Upload Error, Show Response, and Open and Copy for a saved thumbnail
- Running uploads show their speed, how long they have run and how long they still take
- Uploads: name files by the file name pattern; share copied links; upload a list of a copied folder path
- File names in another time zone, and `%t{40}` for the first 40 characters of the window title
- Administrators can turn off uploads or updates for everyone on a computer (`DisableUploads`, `DisableUpdates`)

### Improved

- A new README with moving pictures of the main features, and docs for the portable copy, `--data-dir`
  and the administrator settings
- Discarding or restarting a recording asks on the bar first. Task Settings > Screen Recording
  turns the question off
- Captures of an HDR monitor keep their colors instead of coming out washed out (Windows)
- Big files go to S3 in parts, so files over 5 GB work and a lost connection repeats one part
  only

### Fixed

- Chinese names show all their characters on Windows, also when Captare is in another language
- After an update Captare's window opens in front of the others, also when you kept working
  while it was installed. It opened behind them. Only a full-screen program stays in front
- Videos start playing at once in the previews. They showed a picture from their middle, jumped
  to the first one, and stood still for a moment while the sound was started
- The sound of recordings on Windows is in step with the picture. It came late by the time the
  recorder took to start, often half a second or more, and later still after each pause. Sound
  switched on during a recording came a little early
- Damaged MP4, MPEG and AC-3 files could end the helper that reads videos, or keep it busy
  without end
- A regular expression in a custom uploader or a JSON path that calls itself could keep Captare
  busy without end, and a huge group number in one could end it. Both now give an error
- A recording that gives no picture within a few seconds of starting tries the next way of
  recording on Windows, instead of ending

## 0.1.33 - 2026-12-23

### Added

- Maximum Entries can be 100,000 or All. All has no limit, and also lists the other files in the
  folders Captare saves to. They are only listed: never changed, and never archived
- Deleted files go to the Recycle Bin (the trash on Linux), from Home, History and after an
  upload. A file it can't take stays where it is. Settings > Files turns this off
- Second Folder, in Task Settings > File Naming: captures and recordings go there while the
  screenshots folder can't be written to
- Search Text in Screenshots, in Settings > History: reads the text in new captures on your
  computer, so a search finds it. Off unless you turn it on
- Upload progress on the taskbar button and on the tray icon
- Accent Color and Compact Mode, in Settings > General
- Remember Window Size and Remember Window Position can be turned off
- Pause Shortcuts During Full Screen (Windows)
- Quick Tasks can be changed, added, sorted and removed, in Task Settings > After Capture
- Printing with your own page layout: margins, rotate, shrink or enlarge to fit, center, and
  the printer window (Windows) or the default printer
- Preview Background, in Settings > History: See-Through or Solid. The full-screen preview is now
  see-through on Windows too, as on Linux
- Reset Settings puts every setting and hotkey back to its default. The settings used until
  then are saved in a file first, and files, History, accounts and folders stay

### Improved

- Downloads go on where they stopped after a lost connection, and a file appears under its name
  only once all of it is there
- Uploads to OneDrive, Google Drive, YouTube and Dropbox go on where they stopped. Dropbox takes
  files over 150 MB
- Uploads over FTP, SFTP and to network shares get their name only once they are whole, where the
  server allows renaming, so a lost connection doesn't leave half a file in place of a good one
- Stored copies are compared with their checksum on Dropbox, Google Drive, Google Cloud Storage,
  Box and Azure, and with their size on WebDAV
- A file that is changed while it is uploaded is sent again
- Before archiving deletes files on a destination, the whole archive is read back and compared
- History is made for millions of files: searches, filters and Home use indexes, and Home keeps
  only the entries near the screen in memory. It no longer stops at 50,000 entries
- New thumbnails are saved as JPEG, about a third of the size
- Files without a thumbnail get one when they are first shown, videos too

### Fixed

- Two downloads of the same name at the same time could mix into one damaged file
- Uploads a destination refuses for good (such as a wrong password) are not tried again and again
- A backup no longer fails when a thumbnail is removed while it runs: only that thumbnail is
  left out. A capture that is missing is still reported

## 0.1.32 - 2026-12-23

### Fixed

- Upload in the annotation editor lost the capture when the image uploader was turned off: the
  editor stays open now
- Copy in the annotation or photo editor, then closing it, dropped the capture. It is
  saved now when Save Image to File is on
- Copy and Pin to Screen on a selected region, and the Pin to Screen action, skipped Save Image
  to File: the capture had a History entry but no file. It is saved too now when that task
  is on
- Auto Capture started by a workflow uses that workflow's own task settings

## 0.1.31 - 2026-12-22

### Added

- Failed uploads are kept, also when Captare is closed or the computer restarts. The alert
  has Try Again and Discard, and when the connection or the server was the problem, Captare
  sends them by itself once that works again (Settings, Uploads & Privacy: Send Failed
  Uploads Later, on by default). Unsent Uploads there sends or discards them all. They stay
  until sent or discarded, and your own files are never deleted by it. An upload that goes
  through later leaves the clipboard alone: the notification has its link
- Uploads are checked for their size where the service tells it (Dropbox, OneDrive, Google
  Drive, Google Cloud Storage, Box, FTP, SFTP, network shares and folders): a copy that was
  cut short is sent again instead of counting as uploaded

### Improved

- The menu on the left is grouped: Home, Capture, Upload, Workflows and Tools come first, then
  After Capture Tasks, After Upload Tasks and Destinations in a section of their own
- Choosing the uploader, URL shortener or sharing service that is on turns it off, and choosing
  it again turns it on; captures are not uploaded while their uploader is off, and one that
  was only going to be uploaded is saved instead
- Menus stay open after you choose something in them, such as an uploader, so you see what is
  on and can set more; a click elsewhere closes them, and the tray menu no longer closes
  when the pointer leaves it
- Retry Failed Uploads waits longer between tries (2, 10, then 30 seconds)
- Remote Storage Browser asks before an upload replaces files of the same name, and one file
  that fails no longer keeps the others from being sent
- Clipboard Viewer uploads what it shows, not what was copied since
- Annotate on a pinned file reads the file again, so saving never puts an older picture over
  a newer one; a pinned region stays pinned until the edited picture is done with
- Upload URL can be cancelled; the Video Trimmer says when a type can't be cut without
  re-encoding; the Hash Checker says when the expected hash is of another type; tool windows
  that can't be opened say so

### Fixed

- The Ruler's blue grip did nothing on Windows: dragging it now makes the ruler longer or
  shorter. A turned ruler no longer runs off the screen
- Videos played without sound on Linux
- Saving from a tool under a name with another file ending (photo.jpg where a PNG is saved)
  could replace a file (photo.png) without asking. The new file gets a free name now, and
  dots in a name ("trip 2026.12") stay
- An FTP download that was cut off could replace a good file with an incomplete one
- The alert of a capture that couldn't be saved went away by itself; it stays until answered
- Pinned images: a double-click closes them on Windows; small and strongly zoomed ones keep
  their shape; zooming out of a very long one no longer enlarges it; Original Size is right
  after moving to a monitor with another scale; on X11 they and the Ruler can be moved
- Monitor Test covers the whole monitor and its taskbar on Windows
- The Screen Color Picker never picks the mouse pointer's color
- Background Remover: Save, Copy and Pin work at once after going back from AI to Flood Fill
- Image Comparer counts differences too small to see, instead of calling such images the same
- GIF Maker refuses sizes too large to make; Cancel is no longer ignored once the save dialog
  of GIF Maker, Icon Converter or Image Beautifier is open; Photo Editor shows the image
  chosen last
- Saving over a private file on Linux keeps its permissions

## 0.1.30 - 2026-12-22

### Added

- A notification while a big file is saved or uploaded and it is expected to take a while:
  the file, how much is done, the time left and Stop All Uploads. Task Settings,
  Notifications: Progress of Big Files shows it with a loading bar (the default), as text
  only, or not at all, and Progress Shown For sets how long it stays. It closes by itself
  when the work is done. "Finishing recording…" has the loading bar too

## 0.1.29 - 2026-12-22

### Added

- Disable Uploads (Settings, Uploads & Privacy): nothing is sent to upload destinations,
  URL shorteners or sharing services, including backups and archives kept on them. The
  upload actions in the menus, the History window, the editor and the tools are greyed
  out, and a notification says why when one is used anyway (a shortcut, a workflow, the
  command line). Captures that were only going to be uploaded are saved instead
- Single keys on the recording bar, like the capture overlay's: click the bar, then P or
  Space pauses and resumes, S or Enter stops and saves, Esc discards (or cancels the
  countdown), M switches the sound and F opens the frame rates. The bar's tooltips show
  them. The bar only takes the keys once clicked, so typing in the recorded program is
  never caught

### Improved

- Check File Integrity sits with Analyze Image and Recognize Text in the menu of a capture,
  instead of at the top
- The exclamation mark of a missing, changed or damaged file is on the picture, at its
  bottom left, instead of beside the name (Home, History and Archive). In the History and
  Archive lists, which show no pictures, it is on the type's icon

## 0.1.28 - 2026-12-22

### Added

- An Open Log Folder button beside Open Log File in the Debug Log window
- An Include Mouse Cursor button beside Annotate on the selection bar of region captures. It
  shows or hides the cursor on the frozen screen and in the capture, and it is the Show
  Mouse Cursor setting itself (Task Settings, Capture, and the tray menu's Show Cursor), so
  the choice is kept and every place shows the same. The screen is grabbed without the
  cursor and the cursor kept on its own, so turning it on or off works in the capture at
  hand. With the desktop's screenshot portal, which can't grab twice without asking, the
  choice counts from the next capture.
- File integrity checks (Settings, File Integrity, on by default): a hash of every capture,
  recording, archive and backup is taken when Captare saves it, and a file changed or
  damaged since gets the exclamation mark: on the Home page, in the History window, in the
  Archive window (beside the archive and each file in it), and as Backup Health on the
  Backups page (and in `captare backup list`). Hash Function picks SHA3-256 (the default:
  the family of the post-quantum standards), SHA3-512, BLAKE3 (the lightest), SHA-256 or
  SHA-512; every one stays safe against quantum computers at these sizes. Light on
  resources: a capture is hashed from the bytes in memory, showing a file compares only its
  size and date, and the full check reads each file again only once a week or month (or
  when asked: Check Now, or Check File Integrity on an entry), one file at a time in the
  background. A file edited on purpose elsewhere can be accepted as it is.
- An exclamation mark left of a capture's name on the Home page and in the History window
  when its file is missing (deleted, moved or renamed), empty or damaged, or was never saved
  (saving failed, or the capture was only copied). Its tooltip says which. It is checked
  again whenever Captare's window comes back to the front.
- Resolution settings for screenshots (Task Settings, Capture) and for videos and animations
  (Task Settings, Recording): Screen keeps every pixel the screen shows, as before; 1.5×,
  2×, 3× and 4× enlarge captures so small ones stay sharp where they are shown big. Enlarge
  With picks Sharp (each pixel a block: text stays crisp) or Smooth (blended, for photos).
  Workflows can have their own. A capture never holds more detail than the screen showed:
  the larger sizes only make bigger files

### Improved

- The log records much more at its normal detail: every button and menu choice, every
  window opened, every notification shown, every copy to the clipboard, every network
  answer (refusals and server errors as warnings, with what the server said, passwords and
  tokens taken out), failed connections and failed reads as warnings, and each upload's
  start, result and failure with the uploader's name. Crashes were recorded already.
- Warnings in the Debug Log window are yellow, apart from the red of errors

### Fixed

- A screenshot that can't be saved is tried again (a drive waking up, a network folder
  reconnecting or a file briefly locked) before Captare saves it in its own folder. If even
  that fails, an alert stays up until dismissed, with Try Again and Save As…, and the picture
  is kept until it's saved. A copy in Captare's own folder gets a Show in Folder button, a
  write cut short leaves no broken file behind, and a file counts as saved only once it's on
  the disk.
- A recording whose folder is missing, full or read-only is recorded into Captare's own
  folder rather than not at all, and an alert says where it went. A screen grab that fails
  is tried once more before the capture fails.
- The tray menu's Capture list no longer starts with an empty divider line
- The History preview shows pictures as sharp as their files: one shrunk to fit the screen
  is resized carefully instead of by the graphics card (which skipped pixels and roughened
  text), and one zoomed in past twice its size shows crisp pixels instead of a smear.
  Settings, History: Preview Quality (High or Fast) and Zoomed-In Pixels (Sharp or Smooth)
- Linux: a screenshot keeps every pixel the desktop gave, even when the desktop reports a
  monitor's size wrong (the area was shrunk to the reported size before)
- Highlight in the capture overlay: while a box is dragged out, its outline stays on and its
  colour no longer comes and goes. The quick preview was always yellow and dropped its edge
  once the finished picture caught up; it now shows the box's own colour and keeps the
  outline under the pointer (the image editor too, and for Blur, Pixelate, Magnify,
  Spotlight and Smart Eraser boxes)
- Capture overlay tools: a shape just drawn is no longer kept selected when another tool is
  picked, so the toolbar shows the new tool's colour and picking a colour no longer
  recolours the old shape
- Speech balloons in the capture overlay no longer wrap their last word out of the balloon
  at the large font size or on scaled monitors, and keep a size they were made bigger to;
  their text is typed in the colour it is drawn in
- The Smart Eraser keeps the colour it was started on when it is moved or reshaped, and the
  saved capture uses the same colour as the overlay showed
- Magnify in the capture overlay offers its border colour and width, which it already used
- Steps in the capture overlay are numbered again without gaps after one is deleted
- Handles in the capture overlay keep their distance from the pointer instead of jumping
  onto it; a click that does not move a shape adds no undo step; and cancelling a move or
  reshape (Esc or right click) keeps Redo, in the image editor too
- Text typed in the image editor appears where it is drawn, instead of jumping when finished
- The Video Trimmer cuts AVI, WMV, FLV, GIF and other files that cannot be copied as they
  are by re-encoding them, instead of failing with "Copy Streams (Fast)"
- Pinned images and the Classic Ruler are see-through on Windows when their opacity is
  lowered; a pinned file is opened without freezing Captare while it loads
- Tool batches (Thumbnailer, Resizer, Converter, Watermark, Strip Metadata) say "Cancelled"
  when stopped, with what they did by then
- Saving from the Beautifier, Icon Converter and GIF tools gives the file the extension of
  what is written in it
- The Background Remover starts each new picture on Auto, not on the colour picked on the
  last one
- "Delete file after upload" keeps a file that Copy File or Copy File Path put on the
  clipboard, so what was copied does not lead nowhere
- "Screenshot copied to clipboard" and the completed sound only when the copy worked
- A name typed in the Before Upload window keeps the file's extension
- Renaming an entry in History during its upload is no longer undone when the upload ends
- The recording bar's frame rates stay out of the recording on Windows
- Clicking Pause twice while a pause is still finishing no longer resumes the recording
- A workflow's own notification settings now apply to all of its notices (printing, text
  recognition, QR codes, short links, upload warnings, discarded and finishing recordings)
- Record Last Region and Custom Region check the stored region against the monitors there
  are now, as screenshots of it do

### Removed

- The All Upload Actions and All Tools pages. Their actions are in the Upload and Tools
  menus (tray menu and main window), and the Upload page's drop zone is the Drag and Drop
  Upload window. `captare open upload` and `captare open tools` open the main window

## 0.1.27 - 2026-12-21

### Added

- A frame-rate button on the recording bar, next to the sound button, for videos and
  animations (GIF, WebP, APNG). It shows the rate and offers the same choices as Task
  Settings, and what is picked is kept, as Task Settings' own choice (a hotkey's when it has
  its own recording settings). Picked during the countdown, it is for that recording too;
  once recording has started, it is for the next ones
- The recording bar's sound button says which sound it switches (system audio, microphone
  or both), with the names Task Settings uses
- Uploads can be deleted from where they were uploaded, from History's menu ("Delete from
  Imgur…" and so on), wherever the service allows it: Imgur, Catbox (uploads made with the
  user hash), 0x0.st, Flickr, puush, MediaFire, transfer.sh, Box, YouTube, GitHub Gist,
  Pastebin (pastes made signed in), paste.rs, Paste.ee, PrivateBin, OneTimeSecret (secrets
  made with the account), Seafile, Immich, Plik, SMB shares, Kutt, Shlink and Bitly, and the
  storage destinations the remote browser opens (S3, FTP, WebDAV, Google Cloud Storage,
  Azure, Backblaze B2, Dropbox, Google Drive, OneDrive, shared folders). Captare asks first.
  The entry stays in History with its local file; only its links are cleared. Entries from
  before this version work where their links say what to delete (Imgur, 0x0.st, PrivateBin,
  transfer.sh, s-ul, Gist, paste.rs, MediaFire, Immich). Several entries can be deleted at
  once. s-ul deletes on its own page, which Captare opens; hosts that only have a delete page
  (ImgBB, vgy.me and others) get a menu item that opens it
- Stop Sharing, for uploads whose service keeps the file in an account: Dropbox, OneDrive,
  Google Drive, Box, MediaFire, Seafile and Immich end the public link and keep the file
- Count Clicks, for short links made with Kutt, YOURLS, Shlink, Bitly or Polr: how often the
  link was opened
- Deleting needs new permissions on a few services: Flickr and YouTube ask to sign in again
  (their earlier sign-ins could only upload), and an Immich API key needs asset.delete and
  sharedLink.delete

### Fixed

- A setting changed in one window (the recording bar, the tray menu, Settings, Task
  Settings) shows its new value at once in every other open window that shows it
- Shortened links now show up in History under URLs, from the Shorten URL window and from
  Upload Clipboard with a link on it. The short link is what is copied and opened, and a
  search finds the original one
- History's search also looks at short links, so an is.gd or similar link finds its entry
- Text can be searched in History. Uploaded text keeps its words and is listed under its
  first line instead of "Text". Text recognized in a capture (Text Capture, or Recognize
  Text after a capture) is kept with that capture. Both can be copied again from the
  entry's Copy menu. The text stays on this computer, in the History database
- `captare shorten` puts its links in History, as the app does
- Uploaded text files are under Text in History, as uploaded clipboard text is, instead of
  Files; animated PNGs moved into the Archive are under Images, as they are in History
- Windows: the shutter sound could go quiet for a while, with the setting on. Captare
  plays its sounds one after the other, and one that never ended kept every later sound
  waiting. A sound now waits at most four seconds, then the stuck one is stopped, and the
  log names each sound played

### Security

- s-ul's API key is no longer stored in History as part of the delete link. Deleting asks
  for the key from the settings, when it is needed. The tokens Captare keeps to delete an
  upload are that upload's own (Imgur's delete hash, 0x0.st's token, PrivateBin's delete
  token), never an account's password or key, and they are only sent to that upload's
  service

### Removed

- The All Capture Actions page. Its captures and recordings are in the tray menu and the
  Actions Toolbar, and its options in Task Settings (Screenshot and Region Selection).
  `captare capture` without a target and `captare open capture` open the main window

## 0.1.26 - 2026-12-20

### Added

- Task Settings is a window of its own, laid out like ShareX's: a list of pages and a search
  for everything that decides what a capture, recording or upload does. It has what was spread
  over the After Capture, After Upload and Application Settings pages
- A hotkey can have its own settings on every one of those pages, also for region selection,
  recording, scrolling capture, text recognition, notifications and custom actions. "Edit
  Task…" in Hotkey Settings opens them; a dot marks the pages that differ from the defaults
- An editor for custom actions: programs run on each capture by "Run Custom Actions". They
  could only be set in the configuration file
- Settings that only the configuration file had: JPEG quality, PNG compression, another format
  for large images, the thumbnail's size, how dark the screen gets around a selection, and the
  next counter number
- Recording frame rates of 60, 120, 144, 165 and 240 for videos and animations, chosen from a
  list. "Current Monitor" records at the refresh rate of the screen being recorded, and when
  the screens differ, the list offers each one's rate. GIF plays at most 50 frames per second,
  so GIFs are made at 50 at the most. New animations default to 30 frames per second instead
  of 15; a rate already saved is kept
- Windows and X11: Captare knows each monitor's refresh rate (Wayland did already)

### Fixed

- Switching a hotkey's own settings off and on again keeps them. They were lost
- Turning on a hotkey's own settings no longer hides the mouse cursor in its captures
- Screenshots of a region, a screen or a monitor are named after the program they show. They
  were named "captare", after the selection on the screen, when the region was drawn rather
  than a window clicked
- Large GIFs and other images over 8 MB show a picture in Home and History instead of an icon.
  Their thumbnail is made once, from the first frame, also for those already in the history
- Linux: the pop-ups after a recording close by themselves again. Stopping it with the
  recording bar's button left the mouse "over" them, so they waited for it to leave
- A password-protected archive could say the right password was wrong when the computer was
  busy, since the time it allows for checking a password was measured right then. It now
  has a fixed, generous limit
- "Finishing recording…" closes once the recording is saved, instead of staying under the
  pop-up that says so

## 0.1.25 - 2026-12-20

### Improved

- Monochrome tray icon: it turns red while recording and keeps its shape, instead of changing
  into the colored recording icon

### Fixed

- The monochrome tray icon is exactly the symbol inside the colored one. Its lines were thinner
  and it was a little larger

## 0.1.24 - 2026-12-20

### Added

- Linux: the outline around what is being recorded, as on Windows: gold during the countdown and
  while paused, red while recording, for videos and GIFs. Full-screen recordings have it and
  the recording bar too on KDE Plasma 6.6 and later, which leaves both out of the video. Other
  desktops can't do that, so there the outline only goes around regions

### Improved

- The capture overlay's fades and the capture flash move with every frame of the display. The
  flash was held to 30 frames a second, and the fades skipped frames

### Fixed

- KDE Plasma: the capture overlay appears at once, as on Windows. Plasma zoomed it in and out
  like an ordinary window
- Linux: the capture overlay starts at the mouse. It first marked the window in the middle of
  the main screen and then jumped to the one under the mouse
- KDE Plasma: after an update the taskbar shows Captare's current icon. The panel kept the old
  drawing in memory, and a copy in your own icon folder went before the new one
- Tray menu: "Quit Captare" has its X icon, and on Linux "Archive…" has an icon too
- Linux: the small icons, for panels and menus, are the Windows ones. They had been redrawn with
  slightly different lines
- Linux: the tray icon is the one Windows shows, also while recording. The panel took it from
  the installed icon files and could go on showing an old one

## 0.1.23 - 2026-12-19

### Added

- **Favorites button on Home**, next to View, shows only your favorites. The Archive window has
  one too, as History does, and marks the archived files that are favorites with a star
- Every search box has a button at its right end that erases what you typed

### Fixed

- Recordings and GIFs are named after the program in the recorded area. They were named after
  Captare itself when the area was drawn or the recording was started from its window
- Text fields follow the cursor when the text is longer than the field; what you typed ran out
  of sight in most of them

## 0.1.22 - 2026-12-19

### Improved

- The first time Captare opens, its window is tall enough to show the whole menu on the left
- Questions such as "Clear the entire history?" always open tall enough to show the whole
  text, the warning and the field to type in

### Fixed

- Windows: recording a whole screen shows the red outline, inside the screen's edges. It was
  drawn past them, partly on the next monitor, and "Full Screen" recordings had none
- Windows: the recording bar stays in sight when a whole screen is recorded. It was behind
  the taskbar, so the recording could only be stopped from Captare's window or the tray
- Windows: notifications show Captare's current icon. They kept the one of the version that was
  installed first
- KDE Plasma: selecting an area finds windows as on Windows: a window's content without its
  title bar, menus, pop-ups and notifications, and edges exact to the pixel at scales like
  125 %. Windows of another activity are no longer offered
- KDE Plasma: pointing at the taskbar while selecting an area outlines just the taskbar. With a
  floating panel the outline reached over the windows above it
- Linux: the first pictures of a video that was cut in the middle of a scene no longer
  change from one time to the next when it is played or converted

## 0.1.21 - 2026-12-19

### Added
- A sound button on the recording bar switches a video's sound on and off, also while it
  records. The choice is kept for the next recordings
- Thumbnails show their file type (PNG, MP4, GIF, ...) as a faint watermark in the
  bottom-right corner: on Home, in History and in the Archive window. "Show File Type" in
  Settings turns it off

### Fixed
- Recordings have the program's name in front of their file name, as screenshots do: the
  chosen window's, or that of the program that was active
- Linux (Wayland) with display scaling such as 125%: windows forgot the size they were left
  at and opened too small, because the screen was taken for smaller than it is
- KDE Plasma (Wayland): windows open where they were left, as on Windows and X11

### Improved
- The example text in every search box says that wildcards and regular expressions work
- Captare's icon is the same drawing on every system. The Linux one had the corner lines
  closer to the dot and a margin around it

## 0.1.20 - 2026-12-18

### Removed
- FFmpeg is no longer needed or downloaded: recording, GIF/WebP/APNG, conversions,
  thumbnails and the player use Captare's own media helper. The packages carry the helper
  in place of FFmpeg, and the copy of FFmpeg that earlier versions downloaded into
  Captare's data folder is deleted when Captare starts. On Linux the helper records and
  decodes with GStreamer, which the packages install or recommend

### Improved
- JPEG 2000 pictures (.jp2, .j2k, .j2c) open with Captare's own decoder, a Rust port of
  OpenJPEG, on Windows and Linux alike; raw .j2k and .j2c codestreams open too
- HEVC (H.265), AV1, VP8, VP9, MPEG-1, MPEG-2 and MPEG-4 Part 2 videos and AAC, Vorbis,
  AC-3 and E-AC-3 (Dolby Digital) sound open with Captare's own decoders, Captare's own
  recordings and conversions included. Nothing from the system is needed, such as the
  Microsoft Store's video extensions on Windows
- Converting a video this computer can't decode the pictures or the sound of fails with a
  message that says so, instead of leaving them out
- Clear History: the dialog shows what is removed in red, fits its text, and opens where
  and at the size it was left, as other confirmation dialogs now do too. The word to type
  is in Captare's language

## 0.1.19 - 2026-12-14

### Fixed
- Home: the view shortcuts Ctrl+Shift+1-8 did nothing. Shift with a number key now counts
  on every keyboard layout, including AZERTY, where the digits themselves need Shift
- Hotkey Settings: a hotkey with Shift and a number or symbol (Ctrl+Shift+4, Ctrl+Shift+=)
  could not be recorded, and the key was ignored without a word. Such keys are recorded
  now, and a key that can't be a hotkey says so
- Escape in a text field left the window with no keyboard focus, so its shortcuts stopped
  working until it was clicked. Escape in a search box now clears it (pressed again, it
  leaves the box); in the editor's and the capture overlay's text it finishes the text;
  in a dialog's field it closes the dialog
- Image Editor and capture overlay: text typed after clicking with a text tool went
  nowhere, because the click took the focus back from the new text field
- History: ↓ in the search box moves into the results again
- Numeric keypad + and − zoom on Linux too (preview, editor, pin, pixel editor, ruler)
- Pixel Editor: # (grid) and [ ] (brush size) work on layouts that type them with AltGr
- Linux (X11): a key held down from the capture overlay no longer answers the window that
  opens next; the scroll capture result also ignores a held Enter or Esc on every system
- Uploaded pictures have their dimensions in History, as captures do

### Improved
- New README pictures of this version, and README text brought up to date (75 image
  effects, Home's view types, CPU Only, how FFmpeg is updated)

## 0.1.18 - 2026-12-13

### Added
- Home: eight view types, as in File Explorer: Extra Large, Large, Medium and Small Icons,
  List, Details, Tiles and Content, from the new View button next to Clear History or with
  Ctrl+Shift+1-8
- Home: Clear History asks you to type "delete" first; Settings → History switches back to
  a plain Yes/No question
- Every search box says what it searches, and all of them take globs and /regular
  expressions/
- Settings → General → Rendering: Automatic (the graphics card, the default) or CPU Only.
  CPU Only draws every window with the processor and looks and works the same; Captare
  also falls back to the processor by itself when no graphics card can draw
- Settings → Magnifier Grid: thin lines between the magnified pixels, on by default as in
  ShareX; switched off, the pixels touch. The magnifier also marks the centre row and
  column and outlines the centre pixel as ShareX does
- Windows: `captare.com`, a console launcher installed beside `captare.exe`. In cmd and
  PowerShell, `captare` now waits for commands, shows their output, passes their exit code
  on and can ask questions (`history clear`). The installers put Captare's folder on your
  own PATH, and take it off again on uninstall
- Archive and Backup: Cancel buttons while they run
- `captare status` says "starting" while Captare is starting up (it said "quitting")

### Improved
- FFmpeg is updated only with Captare's releases: the builds Captare may install are listed
  in the release's signed checksums, and anything else is refused. A new install still
  gets FFmpeg right away
- Archiving only packs files that are in Captare's History, never other files in the same
  folders
- Lighter on the processor, memory and graphics card, whichever way it draws: windows only
  redraw when something changes (the Windows and X11 frame loops sleep while idle),
  pictures are freed when they are no longer shown, only the monitor with the selection
  animates on the capture screen, notifications, the folder watcher and the Linux shortcut
  and tray threads no longer wake on timers, Home and History check files only for the
  rows on screen, and the hardware video encoder test runs only when FFmpeg or a graphics
  driver changed

### Fixed
- Capture screen: a click without a drag picks the window under the pointer at that moment;
  arrow keys keep the area on the screens; several areas each get their own clear hole;
  right-clicks on the quick-action bar no longer reach the screen below; on Linux the
  capture flash no longer swallows clicks and the magnifier starts at the pointer; the
  scrolling capture bar stays out of the picture
- Editor: a middle-click during a drag no longer leaves a ghost shape; Image Effects opened
  from the editor no longer changes your first saved preset; after Save As, Save writes to
  the new file; step numbers start at 1; number fields wait for you to finish typing; an
  effect that finishes during a drag no longer lands on top of it; the editor opens at true
  100% on scaled displays and Ctrl+wheel zooms around the pointer; a new crop can't bring
  back what an earlier crop removed; saving, copying, uploading and pinning no longer
  freeze the window; pictures with more than 8 bits per channel or a colour profile are
  never overwritten (the edit is saved beside them)
- Uploads: a file name you typed is no longer replaced by a random one; Stop All no longer
  shows error popups; an unreadable answer after an upload is not sent again; parallel
  uploads each keep their own progress; header values with non-English letters work;
  0x0.st keeps its management token; `captare shorten` with several links shortens each
  one
- History, Archive and Backup: Delete Files only takes entries off History when their file
  was deleted; incremental backups start a new full backup when the place, the files or
  the encryption change; mirror backups send a file again when its copy was removed, and
  upload the new copy before deleting the old one; the archive window lists each file once
  and no longer downloads archives just for thumbnails or freezes during a backup;
  searching History with accented letters ignores case; 7z archives use stronger key
  stretching; key-encrypted archives are checked in full when a key file is set
- Main window and tools: closing the window with no tray icon no longer hides Captare for
  good; a tray that appears later is picked up; notifications on Linux follow the Screen
  setting and keep clear of panels; the toolbar's Stay on Top applies at once; the Show
  Toolbar switch follows the toolbar; menus and the tray tooltip use the right labels;
  video conversion handles odd sizes; OCR on Windows reads transparent pictures correctly
- Core: crash reports end with the crashed run's own log lines; an update is offered in one
  window only; settings in a symlinked folder save again; `updates.json` is written safely;
  package manager checks no longer run on the window's thread
- Command line: `config edit` waits for Windows 11 Notepad; `ai.max_tokens` is no longer
  hidden as a secret; `config set` makes folders full paths; editors on PATH are found;
  `-q` and `--json` work after a legacy action and `-q` hides the hand-over line;
  `quit --timeout 0` doesn't wait; `--json` keeps paths that aren't UTF-8; `ocr --lang`
  without a file explains itself; tables line up with CJK text

## 0.1.17 - 2026-12-13

### Fixed
- Capture screen: the round magnifier no longer flickers white in its outer rings while
  it moves, mostly on scaled displays; it now has black behind its pixels, as the square
  one has, and the cells cut along its edge overlap so no gap opens between them

## 0.1.16 - 2026-12-13

### Added
- KDE Plasma: Captare's shortcuts are Plasma's own global shortcuts (System Settings →
  Keyboard → Shortcuts → Captare), on Wayland and X11. A key set in Captare shows there at
  once, and a key changed there comes back to Captare, also when it was changed while
  Captare was closed. Every enabled workflow is listed, with or without a key
- Capture screen: resize arrows on the selection's edges and corners, a closed hand while
  moving it, and the crosshair setting now also shows with the magnifier, across every
  monitor

### Fixed
- Capture screen: a selection takes in the pixel under both ends of the drag, as in ShareX
  (it dropped one row and column, and a drag to the screen's corner stopped a pixel short);
  a resize keeps the edge where it was grabbed instead of jumping to the pointer; the
  pointer no longer turns into an arrow while dragging over another monitor; the release
  point counts even when no move reached it; the magnifier stays on small monitors
- Linux: a middle or side button pressed during a drag on Wayland no longer ends the drag;
  pointer positions on X11 are exact (they were off by a fraction of a pixel)
- Linux icon: sharp, pixel-aligned icons at 16-48 px for the panel, task manager and menus
  (the scalable one blurred and its corners ran together); the monochrome tray icon is
  dark on light Plasma panels (it was white on Breeze Light); window icons on Wayland have
  no light rim, and the Pin, Toolbar and Ruler windows show Captare's icon; the AppImage
  shows a sharp icon in file managers
- FFmpeg: the first download no longer fails when a virus scanner holds the new program for
  a moment
- Sounds: Captare has its own shutter click and "done" chime, as ShareX has its own. On
  Windows a capture played the same system chime twice, because Windows' default sounds
  give both events one file
- Capture screen: the round magnifier ends cleanly on its circle, framed in a white and a
  thin black ring as in ShareX (square pixels stuck out past a coloured outline)
- Capture screen: a bent arrow, a dashed line or a blur now looks the same while it is drawn,
  moved or reshaped as when it is dropped (it showed as a plain straight outline), and a
  moved shape stays under the shapes on top of it. The same goes for the editor
- Capture screen: a drag that ends on another monitor ends there (the shape kept following
  the mouse); Esc or a right click during a drag cancels just that drag and puts the shape
  back; Delete, Undo, Enter and the capture keys wait until the drag is over; the toolbar
  shows the selected shape's own color and sizes; the trash button while typing a text
  deletes that text, not another; a click on a handle adds no undo step; a click in
  freehand capture no longer captures the whole monitor; the ruler and the color picker's
  arrow keys count screen pixels on scaled displays
- Editor: Esc while drawing cancels the drawing instead of closing the editor; Undo and
  other keys wait until a drag is over; typing a color code no longer switches tools; a
  text is edited in its own font, size and color; balloon text that outgrew its balloon is
  no longer cut off (the balloon grows); pasted pictures and text land in the cropped
  area; thin lines are easier to click at any zoom; the eyedropper picks the color of
  annotations too; copied Clone areas paste as the picture they showed into other images
- History: Delete File, Rename and Edit Tags show their question even with the side panel
  hidden (a second Delete removed the file unasked); Enter in the search box goes to the
  results instead of opening the selected files; "History…" after "Stats…" opens the
  list; the grid's arrow keys and a renamed file's card are right with the panel hidden
- Windows left bigger than a screen that has since changed open fully on it
- Uploads: an answer the server sent but Captare couldn't read is shown, not sent again
  (each retry and fallback stored another copy); custom uploaders with their own
  Content-Type header work with form bodies; a workflow's own Show Cursor setting counts
- Watch folders: "Move to Screenshots Folder" moves new files before uploading them
- Command line: piped uploads leave no missing file in the history; direct captures
  advance the `%i` counter
- Tools: the Image Effects and Photo Editor previews match the saved file on large
  pictures; Sharpen, Smooth and the other 3×3 filters leave no dark edge next to
  transparency; long jobs show their progress and can be cancelled; the Image Splitter
  makes a new folder each run; the ruler counts screen pixels; the Hash Checker accepts
  a pasted SHA256SUMS line or hashes with colons; the Directory Indexer skips hidden
  Windows folders; the Video Thumbnailer draws its timestamps; a file added twice to a
  tool's list is listed once
- Recording: a second press of the record hotkey while the screen is being frozen no
  longer cancels the recording; ffmpeg stops if Captare is closed unexpectedly; on Linux
  the control bar stays out of the video, and the screen-share question comes before the
  countdown; scrolling captures no longer catch Captare's own notice, leave no gaps on
  short areas and can't be spoiled by starting another capture; pinned pictures open
  centred on scaled displays
- The main window comes to the front properly at start-up, and a quit refused while
  Captare was busy no longer leaves it turning away every later command
- Questions and the After Capture, Before Upload and custom uploader windows only answer a
  new key press: an Enter still held from the capture no longer uploads or confirms unasked;
  Esc closes the Upload Finished window
- Editor: a click inside a hollow shape's box no longer selects it; the eyedropper (K)
  colors the selected shapes; images inserted from the Image menu land in the cropped area
- Scrolling capture says so when it can't scroll the area itself and asks you to scroll;
  notifications on another screen no longer push new ones away from the corner; the
  capture screen picks the right monitor left of the main one for preset sizes and
  inserted pictures; pins change opacity with Cmd+wheel on macOS
- File names made from window titles such as CON or NUL, or ending in a dot, are saved
  correctly on Windows; folders typed as `~\...` point into the home folder; a history
  limit of 0 keeps every entry instead of deleting them all; a shortcut never starts a
  turned-off workflow that shares its name with another
- Settings: steppers show their limited value at once; a few settings and messages that
  stayed in English are translated; moving an effect preset after reloading the settings
  no longer crashes; the sign-in notice names the destination; backups follow a renamed
  custom uploader; deleting the Beautify preset puts the Beautify task back to its default
- History keeps its place when a column is shown or hidden, Download leaves no temporary
  file behind when it fails, and the Archive window can show only text files
- Uploads: a host's error page is not retried over and over when the request was
  refused; an expired cloud sign-in says to sign in again; declining the Flickr sign-in
  says so; Seafile uploads renamed by the server are found under their real name; text
  files saved as UTF-8 with BOM upload without a hidden character; custom uploaders:
  renaming by letter case works, JSON filters with several parenthesized conditions work
  and `{xml:...}` results keep the spaces around `&amp;`
- Backups can't be broken by closing the Archive window while they run and leave nothing
  behind when they fail; an empty changes-only backup says nothing has changed
- Updates: a download that breaks off leaves nothing behind, the badge stays away for a
  skipped version, and FFmpeg updates don't fail while FFmpeg is starting or being scanned
- Command line: `config edit` works with an editor whose path has spaces; `capture
  active-monitor` finds the active monitor where the pointer position is unknown; region
  selection is refused while a scrolling capture runs; uploading a folder given by a link
  or junction uploads its files; archive commands say which password or key failed, list
  remote archives as encrypted in JSON too, and extracting leaves no empty folder for a
  mistyped name
- Tools: a cancelled job says Cancelled; some "choose first" messages now show; the Video
  Trimmer makes an .mkv for a video without an extension; Shorten URL and Borderless
  Window ignore a second click while busy; Analyze Image shows very large pictures; the
  Monitor Test hint comes and goes as it should; the Clipboard Viewer shows its summary
  once; quick emoji picks are all remembered; tools reading a helper program's progress
  no longer stop at a line that isn't valid text
- Archive encryption says when the public keys set are invalid; the Outline effect takes
  any padding; sizes just under a MiB or GiB show as 1.0 MiB/GiB
- Linux: Show Cursor works on GNOME; a failed Wayland recording start leaves no
  gst-launch running; Show in Folder opens the folder when the file is gone; Start With
  the Desktop works for programs in folders whose names contain $, % or quotes
- macOS: the monitor under the pointer is found at screen edges, and window capture
  started with a click no longer picks a window at once

## 0.1.15 - 2026-12-09

### Added
- Back up to any destination that takes files: S3, FTP/SFTP, WebDAV, cloud drives, SMB,
  custom uploaders and more, set up or not yet (Settings → Backup shows how to set one up).
  Where Captare can't list or delete files, every backup stays there and its link is kept
  in History. Public file hosts take only encrypted backups
- Backups as a copy of each file, like rsync or rclone: each backup sends only new and
  changed files, files deleted here stay in the backup, and when encrypted each file is
  encrypted on its own and opens alone with age
- Terminal: `captare backup destinations` lists where backups can go, `backup list` shows
  each file's link where there is one, and `archive extract` also opens a single file a
  backup encrypted (`photo.png.age`); `config set` refuses a public host for unencrypted
  backups

## 0.1.14 - 2026-12-09

### Added
- Command line: `captare backup` backs up now (`--dry-run` lists what would go in, `--full`
  makes a full backup) and `captare backup list` lists the backups
- Command line: `captare archive list` lists the archives or, with `--files` or a search,
  the files in them; `captare archive extract` takes files out, encrypted archives and
  those kept on destinations included
- Command line: `captare history stats` shows the Stats view's numbers, archives included,
  and `captare open actions-toolbar` shows or hides the Actions Toolbar

### Fixed
- A backup and archiving can no longer run at the same time in two Captares (the app and
  the command line)
- Taking files out of a locked archive with a wrong password no longer leaves an empty
  folder behind

## 0.1.13 - 2026-12-09

### Added
- Every window opens where you left it: the same place, size and screen, maximized or full
  screen if it was. Questions open where the last one was, at the size their text needs
- Backups (Settings → Backup, off until turned on): choose what to back up (screenshots,
  recordings, archives, history, settings), where to (a folder or a destination) and how
  often. Each backup is one archive that opens outside Captare too, encrypted if you like; a
  full backup every few runs and only the changes in between, with old ones removed
- Stats show your archives: how many, the files in them, their size before and after
  packing, how many are encrypted or kept on destinations

### Improved
- Image Effects: adding an effect opens a tidy list with a search box, the categories as
  tabs and a card for each effect saying what it does; an open effect's settings sit under
  a line in its card instead of a heavy colored block
- Settings: tabs at the top show one group at a time (General, Capture, Recording, Uploads,
  Tools, History & Storage); number boxes and drop-downs line up, Icons is a switch like
  Theme, and a choice with only one option is no longer shown as a switch. The old "Backup"
  card for exporting and importing settings is now "Export and Import"
- The log now also notes double clicks, where windows are saved, the kind of search typed
  (never the text), effects added, Settings tabs and every backup step
- In History and the Archive a double click opens the file in its program, whatever kind
  it is; clicking the same file again more slowly shows or hides the side panel

## 0.1.12 - 2026-12-09

### Added
- Every search box takes wildcards (`*.png`, `shot_??.{png,jpg}`) and regular expressions
  between slashes (`/^shot_[0-9]+/`): Home, History, Archive, Settings, the Debug Log and
  `captare history search`. The icon beside the box explains them

### Fixed
- The Archive window no longer says that nothing was archived when a search finds nothing

## 0.1.11 - 2026-12-09

### Added
- Tray menu: Recent Items, Task Settings, Archive, Actions Toolbar, Restart as Administrator
  (Windows), recording and capture options, and a list of open windows to capture (Windows)
- The buttons at the top of the tray menu can be chosen: the pen in the menu, or Settings >
  Tray Icon
- Actions Toolbar: a small bar on the screen with a button for each action you pick
- All Capture Actions, All Upload Actions and All Tools in the menus open the pages with
  every action as a tile
- A screenshot delay can be for one capture only
- Clicks on the tray icon can run any action or workflow

### Improved
- The tray menu and the main window's menus have the same entries, icons, shortcuts and
  check marks
- The tray menu uses the height of the screen before it scrolls

### Fixed
- The tray menu moved down a little with each submenu

## 0.1.10 - 2026-12-08

### Added
- Captare asks before it quits while an editor has unsaved changes, and an update waits for them
- When a screenshot can't be saved, a copy is kept in Captare's data folder
- Commands show their output in a Windows terminal
- Clicking the tray icon during a recording stops it
- Image Metadata and Strip Metadata find comments, XMP, IPTC and data hidden behind a picture

### Improved
- Uninstalling on Windows also removes Captare's entries from Explorer and from the sign-in list
- The setup program and the .msi no longer install over each other
- Failed uploads are tried again on the command line too, and keep their file name
- Arabic, Hebrew and Indic text is drawn correctly in pictures
- Scaled pictures with transparency have clean edges
- Favorites stay in History when its limit is reached
- The light or dark look follows the system in every window
- Labels use the same capitalization everywhere

### Fixed
- Old captures are only deleted after their earlier archive was opened and compared
- Archives with one damaged file still give back the others
- An upload that a server sent to another address no longer counts as stored
- Uploads to a chosen folder follow the setting for photo metadata
- Deleting a file on Backblaze B2 no longer brings back an older version
- Importing settings can't lock archives with someone else's key
- Crashes with very long, thin pictures and with undo on an empty pixel canvas
- A custom uploader file could crash Captare
- Two recordings started close together no longer use the same file
- Regions at the edge of a scaled monitor, the mouse pointer's place in screenshots, and
  windows partly off the screen
- Videos play to their end, also when the sound is longer than the pictures
- A video that is playing can be deleted and renamed
- Holding Shift+Delete no longer confirms its own question
- Starting Captare several times at once opens it once
- `--workflow` works for uploads, and unknown names are refused
- Long scrolling captures are saved as PNG when WebP can't hold them, instead of being lost
- `captare upload` says so when a file doesn't exist, and `captare config set` can empty a list
- Many smaller faults in the editor and the tool windows

## 0.1.9 - 2026-12-08

### Added
- Videos play right in the previews, with sound: on Home, in History and in the Archive
- GIFs, animated WebP and animated PNG files move in the previews
- Preview files that are no longer on this computer, from their link or their archive

### Improved
- Every package carries Captare's own copy of FFmpeg, and Captare always uses that one
- The Video Player has sound

### Fixed
- The recording bar goes away when you stop or discard a recording, for videos and GIFs
- The recording bar no longer has white corners

## 0.1.8 - 2026-12-07

### Added
- The update window shows what changed in every version since yours
- The About page has the changelog in a drop-down, with a link to it on GitHub
- A Debug menu: the Debug Log, display diagnostics, a test upload for every kind of
  destination, a report to save and the way to report a problem
- A log of everything Captare does, live in the Debug Log window and in a file per day:
  every connection and answer of an upload, captures, recordings, programs it runs,
  settings and errors. Passwords, keys and tokens are left out
- After a crash, Captare says so at the next start and has a report with the details

### Fixed
- Pinned images, the editor and other windows say so when copying, saving or opening
  fails, and "copied" only appears when it worked
- A custom uploader file that cannot be read no longer opens as an empty one
- OneDrive uploads show the progress of the whole file

## 0.1.7 - 2026-12-07

### Added
- Recording works out of the box: the Windows installers include FFmpeg, the Linux
  packages require it, and Captare downloads its own copy when there is none
- The update check keeps Captare's own FFmpeg up to date
- A much larger right-click menu on Home and in History, with keyboard shortcuts
- Select several items on Home with Ctrl or Shift and a click
- Ten archive formats to choose from, among them tar.gz, tar.bz2, tar.lz4 and plain tar

### Improved
- The capture toolbar follows the mouse to other monitors

### Fixed
- Linux: Captare starts on systems without any of the usual fonts

## 0.1.6 - 2026-12-07

### Added
- Search in Settings
- Scroll bars on everything that scrolls, and smoother collapsible sections

### Improved
- Starting Captare by hand opens its window in front
- Recordings are saved when Captare quits or updates, and follow a newly plugged-in
  audio device
- The editors ask before unsaved work is lost
- Archives over 2 GB on upload destinations can be opened

### Fixed
- Settings and secrets files that can't be read are never overwritten
- Regions across monitors with different scaling are exact on Windows
- Crashes in the Before Upload window, the Pixel Editor and the Image Editor
- Cut-off text and buttons in pages, dialogs and tool windows

## 0.1.5 - 2026-12-06

### Added
- Archive old captures, in local folders and on upload destinations, with a viewer
- Several accounts per upload destination, and fallback destinations per workflow
- Scrolling capture, new notifications and more image effects
- Recordings can include system sound and the microphone on Windows
- Windows: Explorer integration, printing and built-in text recognition
- A Most Used row in the emoji picker, and thumbnails for videos

### Fixed
- Uploads from the text, link and clipboard windows use the hotkey's workflow
- The recording bar no longer appears in recordings
- Notification buttons work on Windows

### Removed
- macOS packages, for now

## 0.1.4 - 2026-12-05

### Added
- A capture animation, with a flash and an outline (can be turned off)
- Windows: a title bar that matches the theme, and a larger icon

### Fixed
- The capture outline follows the monitor under the mouse
- Windows: notifications appear, and the overlay lines up with the screen

### Security
- Updates must carry two valid signatures, a classic and a post-quantum one
- Connections prefer post-quantum encryption
- Saved passwords and keys are encrypted on Windows
- Importing settings can't redirect saved passwords and keys

## 0.1.3 - 2026-12-05

### Improved
- Hotkey Settings redone, with a task menu, click-to-record hotkeys and a status per row
- Windows: the overlay finds windows under click-through overlays and covers the taskbar

### Fixed
- Windows: only one copy of Captare runs, and its window opens in front after installing

## 0.1.2 - 2026-12-04

### Added
- A daily update check that offers to download and install new versions
- An update badge on the tray icon
- A Close to Tray setting

### Fixed
- Windows: the app icon, and the overlay at display scaling above 100%

## 0.1.1 - 2026-12-03

### Added
- A Windows .msi installer
- Hotkey Settings shows which keys the Linux desktop kept

### Fixed
- A crash when clearing the history

## 0.1.0 - 2026-12-03

### Added
- The first version of Captare
