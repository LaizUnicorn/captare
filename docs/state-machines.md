# State Machines

Captare has few types called "state". Most of its states are flags, counters and slots in
statics and in the app state. This page lists them as state machines: the states, what must
always hold (the invariants), and what moves each one from state to state.

Read the section of a machine before you change its code, and update it in the same change.
The [last section](#problems-found) lists the wrong states the code could reach when this
page was written, with the evidence and what became of each.

- [Rules They Share](#rules-they-share)
- [Recording](#recording)
- [Quitting and Restarting](#quitting-and-restarting)
- [Commands from Other Processes](#commands-from-other-processes)
- [Capture Overlay](#capture-overlay)
- [Scrolling Capture and Auto Capture](#scrolling-capture-and-auto-capture)
- [An Upload](#an-upload)
- [Unsent Uploads](#unsent-uploads)
- [Destination Sign-In](#destination-sign-in)
- [Global Shortcuts](#global-shortcuts)
- [Integrity Checks](#integrity-checks)
- [Updates](#updates)
- [Backups and Archiving](#backups-and-archiving)
- [Jobs in Windows](#jobs-in-windows)
- [Annotation Editor](#annotation-editor)
- [Video Player and Media Helper](#video-player-and-media-helper)
- [Recorders, Shortcut Backends, and Clipboard](#recorders-shortcut-backends-and-clipboard)
- [Problems Found](#problems-found)

## Rules They Share

- **The UI thread is the lock.** A closure given to `cx.update` runs whole: nothing else on
  the UI thread happens inside it. A check and the change that depends on it belong in one
  such closure. Every `.await` between them is a gap in which the user can do anything.
- **Background work doesn't own the state it began with.** When it ends, it checks that its
  subject is still the current one (a counter, or the identity of a shared pointer) before
  it changes anything.
- **A flag that means "busy" is cleared by a guard** that clears it on drop, so an early
  return can't leave it set.
- **A request that comes while the machine is busy** is refused aloud, queued or remembered.
  It is never dropped silently.

## Recording

Code: `crates/captare/src/ui/recording.rs`, `crates/captare-capture/src/record/`.

| State | How it is held |
| --- | --- |
| Idle | no current recording, `STARTING` clear |
| Selecting | `STARTING` and `SELECTING`, or `STARTING` with the overlay open |
| Framing | `STARTING`, with the bar in `Phase::PreRecord`: the region can still be moved, and `GO` waits for Record |
| Starting | `STARTING`: the portal's dialog, the countdown, the recorder's first moments |
| Recording | `RecordingGlobal.current` holds the recording's slot, and the slot its `Recorder` |
| Paused | as Recording, with `Recorder::paused_at` set |
| Finishing | counted in `WRITING`; no longer the current recording |
| Processing | counted in `PROCESSING`: the after-capture tasks run on the finished file |

Invariants:

- At most one recording is starting, and at most one is current. Any number can be
  finishing or processing beside them.
- Each recording has its own slot. Nothing of one recording can reach the recorder of
  another.
- A cancel that was answered "cancelled" never leaves a recorder running.
- Two recordings never have the same output name (`Reserved`), from before the start until
  the file is finished.
- Discarding a recording deletes only files it wrote itself.
- `CANCEL` is set on the UI thread only.

| From | Event | To | Notes |
| --- | --- | --- | --- |
| Idle | record | Selecting or Starting | refused while an overlay is open |
| Selecting | region chosen | Framing or Starting | Framing only for a region chosen on the screen, if the setting is on |
| Framing | Record on the bar | Starting | the bar, the outline and the webcam window stay |
| Framing | record hotkey, stop, Esc or Cancel on the bar | Idle | `CANCEL` |
| Selecting | overlay closed, `captare record stop` | Idle | |
| Selecting | record hotkey | Selecting | ignored |
| Starting | record hotkey, stop, Esc or Cancel on the bar | Idle | `CANCEL`; a recorder that runs already is discarded |
| Starting | the recorder runs | Recording | `CANCEL` is looked at in the same step |
| Starting | error | Idle | the error is shown |
| Recording | pause | Paused | ends the current part; holds the slot's lock meanwhile |
| Paused | resume | Recording | a new part; an error leaves it Paused |
| Recording, Paused | stop, record hotkey, quit | Finishing | a pause in progress ends first |
| Recording | time limit, recorder ended | Finishing | only if it is still the current recording |
| Recording, Paused | discard | Idle | its files are deleted; the bar asks first, unless that is off |
| Recording, Paused | restart | Starting | its files are deleted first, then the same is recorded again; left out while another recording starts |
| Finishing | file written | Processing | |
| Finishing | error | Idle | what was recorded is kept and named |
| Processing | tasks done | Idle | |

## Quitting and Restarting

Code: `quit_app`, `shut_down`, `restart_now` and `restart_as_admin` in `crates/captare/src/app.rs`,
`finish_then` in `ui/recording.rs`, `restart` in `updater.rs`.

States: Running, Asking (unsaved edits), Saving (`THEN` is set: what follows the wait),
Replacing (a new process is being started), Shutting down (`shut_down`). `HELD` turns commands
from other processes away from the moment a restart is confirmed. `SHUTTING_DOWN` does so from
`captare quit` on.

Invariants:

- A recording is saved before Captare quits. The wait is at most 5 minutes for the file and
  then 15 seconds for its tasks.
- A new process is started only when nothing long is left to wait for: it gives up after
  `ipc::START_TIMEOUT` (30 seconds). Once it runs, this one waits for nothing any more, also
  not for a recording that couldn't be finished in 5 minutes.
- Asked twice during the wait, the later request counts: Quit after Restart quits.
- A restart that fails leaves a Captare that works: it can be quit, takes commands and goes on
  with its integrity checks (`stay_running`).

| From | Event | To | Notes |
| --- | --- | --- | --- |
| Running | quit or restart, unsaved edits | Asking | |
| Asking | Cancel | Running | commands are accepted again |
| Running, Asking | quit or restart confirmed, a recording is active | Saving | |
| Saving | quit or restart again | Saving | the later one follows the wait |
| Running, Asking, Saving | restart, nothing left to save | Replacing | |
| Replacing | the process can't be started, or the user said no to Windows | Running | the error is shown |
| Replacing | the new process was started | Shutting down | |
| Running, Asking, Saving | quit, nothing left to save | Shutting down | |

## Commands from Other Processes

Code: `crates/captare/src/ipc.rs`.

States of a process: Claiming (tries for the lock file), Instance (has it), Handing over
(sends its command to the instance), Waiting (the instance answered `closing`).

Invariants: one process has the lock; an instance that is quitting never accepts a command;
it removes only its own socket.

| From | Event | To |
| --- | --- | --- |
| Claiming | the lock is free | Instance |
| Claiming | the lock is taken | Handing over |
| Handing over | delivered | ends |
| Handing over | `closing`, or nobody answers yet | Waiting |
| Waiting | the lock is free | Instance (or starts one) |
| Waiting | 30 seconds passed | ends with an error |

## Capture Overlay

Code: `capture_with`, `select` and `run_overlay_cursor` in `crates/captare/src/pipeline.rs`.

States: Closed, Open (`AppState.overlay_open`).

Invariants: one overlay at a time; it is marked open in the step that opens it, before the
first `.await`; it is marked closed however it ends.

| From | Event | To |
| --- | --- | --- |
| Closed | capture with a selection | Open |
| Open | another capture | Open (refused) |
| Open | region chosen, Esc | Closed |

## Scrolling Capture and Auto Capture

Code: `ui/scroll_capture.rs`, `ui/tools/actions.rs`.

Scrolling capture is Idle or Running (`RUNNING`, cleared by a guard). While it runs, `STOP`
keeps what was captured and `CANCEL` drops it. Both are cleared when the next one begins.

Auto capture is Off or On. Each run has its own flag, so stopping one and starting another
at once can't bring the first back.

## An Upload

Code: `upload_now`, `run_upload` and `cancel_uploads` in `pipeline.rs`,
`upload_with_retries` and `upload_through` in `headless.rs`.

| State | How it is held |
| --- | --- |
| Waiting | for one of the "Simultaneous Uploads" slots |
| Sending | holds an `UploadSlot` and has a `CancelFlag` in `ACTIVE_UPLOADS` |
| Pausing | between two tries: 2, 10, then 30 seconds |
| Falling back | the next destination of the chain |
| Done, Failed, Stopped | ends |

Invariants:

- An upload remembers the `UPLOAD_GENERATION` it began in. "Stop All Uploads" ends every
  upload of an earlier generation, whatever state it is in.
- A batch of uploads (a folder, the unsent ones) remembers it too, and stops between two.
- Only an error that another try can change (`is_retryable`) is tried again.
- A server that took the file ends the chain, also when its answer is unusable: a fallback
  would store a second copy.
- All tries use one file name.

| From | Event | To |
| --- | --- | --- |
| Waiting | a slot is free | Sending |
| Sending | sent | Done |
| Sending | retryable error, tries left | Pausing |
| Pausing | time is up | Sending |
| Sending | another error, or no tries left | Falling back, or Failed |
| Sending | the file was taken, unusable answer | Failed |
| Waiting, Sending, Pausing, Falling back | Stop All Uploads | Stopped |
| Sending, Pausing, Falling back | stopped alone (`progress::stop`) | Stopped; the others go on |

## Unsent Uploads

Code: `crates/captare/src/unsent.rs`.

| State | How it is held |
| --- | --- |
| Due later | a record on `LIST` with `next` set |
| Waiting for the user | a record with `next: None` |
| Sending | its id is in `SENDING` |
| Gone | sent or discarded; its files are erased |

Invariants: a record is sent once at a time; a copy that is the only one goes only after a
confirmed upload or when the user discards it; one timer runs (`PLAN`), and none while a run
goes (`RUNNING`), which plans again when it ends. Stop All Uploads ends a run at any moment:
while a file is looked for, while it is sent, and while a sent one's link is shortened.

| From | Event | To |
| --- | --- | --- |
| (upload failed) | connection or server at fault | Due later |
| (upload failed) | another reason, not stopped by the user | Waiting for the user |
| Due later | its time, Try Again, Send Now | Sending |
| Waiting for the user | Try Again, Send Now | Sending |
| Sending | sent | Gone |
| Sending | sent, but not confirmed by the host | Waiting for the user |
| Sending | failed | Due later (1 minute to 1 hour), or Waiting for the user after 3 days |
| Sending | Stop All Uploads, uploads turned off | Due later, an hour from now; without a time it stays Waiting |
| Due later | another upload went through | Due later, at once |
| any | Discard | Gone |

## Destination Sign-In

Code: `sign_in` in `ui/main_window/pages/destinations.rs`, `crates/captare-upload/src/oauth.rs`.

States: Signed out, Signing in (`SIGN_IN`), Signed in, Expired (renewed at the next use).

Invariants:

- One sign-in waits for the browser at a time. A new one cancels the one before.
- A refresh token is used once at a time (`REFRESHED` is locked during the request).
- Renewed tokens are given to the app at once (`queue_updated_secrets`), which saves them while
  the upload still runs and before it quits.
- Renewed tokens are stored only while the sign-in they come from is the stored one
  (`store_updated`). Signing out is final until the user signs in.

| From | Event | To |
| --- | --- | --- |
| Signed out | Sign In | Signing in |
| Signing in | the browser returns | Signed in |
| Signing in | another Sign In, 5 minutes, refused | Signed out |
| Signed in | the token runs out | Expired |
| Expired | an upload renews it | Signed in |
| Expired | the server refuses | Expired; the upload fails and asks for a new sign-in |
| Signed in, Expired | Sign Out | Signed out |
| Signed out | an upload that began before ends | Signed out |

## Global Shortcuts

Code: `start_hotkeys` and `stop_hotkeys` in `app.rs`, `crates/captare-capture/src/hotkeys/`.

States: Off, Registering, On, Paused (on, but presses are ignored), Failed (`HOTKEY_ERROR`),
Ended (the portal went away).

Invariants (`Turns`):

- One change of the registration runs at a time. One that was replaced before it began is
  left out.
- Only the newest request decides the state, its error included.
- A registration that is dropped is gone before the next one begins, since dropping it
  releases the keys. X11 and Windows release them on a thread of their own, and the drop waits
  up to a second for that (`Ended`). A portal session closes by itself, a little later.
- Every request to the portal is answered: within 2 minutes, or when its thread ends. One it
  doesn't answer ends the thread, and the next change starts afresh.

| From | Event | To |
| --- | --- | --- |
| Off, Failed | turned on, or applied | Registering |
| Registering | registered, still the newest | On, or Paused |
| Registering | error, still the newest | Failed |
| Registering | replaced or turned off meanwhile | dropped; the newest request decides |
| On | keys applied | Registering, with the same backend |
| On, Paused | Disable or Enable Hotkeys | Paused, On |
| On | the portal's signals end, or it doesn't answer a change | Ended |
| Ended | keys applied | Registering, afresh |
| any | backend set to Off | Off |

## Integrity Checks

Code: `crates/captare/src/integrity.rs`, `file_hashes` in `crates/captare-core/src/history.rs`.

A file's record is None, Good, Changed (another size or date) or Damaged (same size and
date, other contents). The checker is Idle, Planned (`PLAN`) or Running (`RUNNING`).

Invariants:

- A record describes one version of the file: hash, size and date belong together. A hash is
  recorded only while the file has the size and date it had when it was written or read.
- A check changes only the record it read (`update_hash`).
- "Damaged" is never said about a file that Captare or the user wrote again.
- A run ends. A change of settings or Check All Files Now during a run is followed by
  another run.

| From | Event | To |
| --- | --- | --- |
| None | Captare writes the file, Record Its Hash | Good |
| Good | its size or date moves | Changed |
| Good | a check reads other contents | Damaged |
| Changed, Damaged | Accept As It Is, or Captare writes it again | Good |
| Changed, Damaged | a check finds the recorded contents | Good |
| any | written during a check | what the newer record says |

| Checker from | Event | To |
| --- | --- | --- |
| Idle, Planned | start, settings, Check All Files Now | Planned |
| Planned | its time | Running |
| Running | a plan falls due | Running, then Planned at once |
| Running | done, nothing planned since | Planned after one period, or Idle for "only when asked" |
| Running | done, a newer plan waits | Planned (that one) |
| Running | the results can't be stored | Planned after one period |
| Running | quitting | Idle |

## Updates

Code: `check` and `offer` in `crates/captare/src/updater.rs`.

States: Idle, Checking (`CHECKING`), Offering (`OFFERING`), Downloading (`CHECKING` again),
Waiting (for a recording or unsaved edits), Installing, Restarting.

Invariants: one check or download at a time; one offer at a time; an update the user
accepted is installed or reported as failed; nothing is installed during a recording.

| From | Event | To |
| --- | --- | --- |
| Idle | schedule, Check Now | Checking |
| Checking | newer version | Offering |
| Checking | none, error | Idle |
| Offering | another check | stays; its dialog comes to the front |
| Offering | Later, Skip This Version | Idle |
| Offering | accepted | Downloading, after a check in progress |
| Downloading | downloaded and verified | Waiting |
| Waiting | nothing to wait for | Installing |
| Installing | installed | Restarting |
| Downloading, Installing | error | Idle; the error is shown |

## Backups and Archiving

Code: `backup.rs`, `archiving.rs`, `found_files.rs` in `crates/captare/src/`.

Each is Idle or Running, with a `CANCEL` flag while it runs. A backup and an archiving run
exclude each other in the app, and a file lock excludes `captare backup` and
`captare archive` in another process. The scheduled ones look again at their next check.

Looking for files on the disk (`found_files`) remembers a request that comes during a run
(`AGAIN`) and runs once more.

## Jobs in Windows

The tool windows, the background remover, the remote storage browser and the archive window
are Idle or Busy, with a cancel flag for each job. A job started while the window is busy is
ignored: its buttons are off. A late result is told apart by its cancel flag's identity or by
a counter (`load_gen`, `preview_gen`, `generation`) and is dropped.

## Annotation Editor

Code: `crates/captare/src/ui/editor/` (`mod.rs`, `edit.rs`, `input.rs`, `selection.rs`, `output.rs`, `render.rs`, `live.rs`, `menus.rs`, `dialogs.rs`).

- **Undo / Redo:** Empty, Undoable (`history`, capped at 200 snapshots / 512 MiB), Redoable (`future`), Drag undo pending (`drag_future`).
- **Selection / Drag:** Idle, Drawing, Moving (`Drag::Move`), Handle drag (`Drag::Handle`), Panning, Marquee, Crop/CropBox, CutOut, Clone, Eyedropper.
- **Text Edit:** Inactive, New text, Editing existing (`text_under` gated by `text_under_token`).
- **Save / Output / Close:** Clean, Dirty (`revision`), Confirming (`asking_discard`), Closing (`done.take()`), `save_gen` for serialized disk writes, `op_busy` (`OpGuard`) for whole-image ops.

Invariants:

- `save_to` skips disk writes and mode updates whose `save_gen` is older than the newest save.
- `action_done`, `action_upload`, and `save_to` auto-close only act when `revision` matches and no edit/drag/image op is active.
- `action_copy` sets `copied` only after `copy_doc` succeeds.
- `undo_`, `redo`, and `set_tool` cancel any stuck drag before mutating `history`, `doc`, or `sel`.
- `Drag::Move` takes an undo step and sets `moved = true` only when the pointer moves.
- `insert_image`, `insert_text`, `paste_shapes_text`, and `paste_shapes_local` finish active text edits so `text_under` never masks newly added shapes.
- `op_busy` is cleared by an RAII `OpGuard` and refuses concurrent image ops aloud.

## Video Player and Media Helper

Code: `crates/captare/src/ui/player.rs`, `crates/captare-tools/src/playback.rs`, `crates/captare-media/src/bin/captare-media.rs`.

States: Loading, Still, Decoded, Starting (`at < 0.0`), Playing, Paused, EOF (audio tail), EOF, Failed, Closed (`closed = true`).

Invariants:

- `close()` sets `closed = true`, clears `scrub`, bumps `seeks` and `runs`, and prevents in-flight `open()`, `scrub_to()`, `show_last_picture()`, or `has_controls()` from restarting decoding or audio.
- `Helper::finish()` keeps stderr warnings and non-zero exit errors; `Helper::stop()` sets `cancelled = true` and suppresses expected shutdown noise.
- `tick()` checks `Pictures::error()` on channel disconnect and transitions to `Failed` instead of silently showing EOF; it drops active `Sound` if global `MUTED` is turned on from another player.
- `decode_still` checks `w * h * 4` with `checked_mul` and cancels its `STILL_WAIT` watchdog only after `child.wait()`.

## Recorders, Shortcut Backends, and Clipboard

Code: `crates/captare-capture/src/record/` (`mod.rs`, `linux.rs`, `native.rs`, `wasapi.rs`, `finish.rs`), `crates/captare-capture/src/hotkeys/` (`native.rs`, `kglobalaccel.rs`), `crates/captare-capture/src/clipboard/x11.rs`, `crates/captare/src/cli/clipboard.rs`.

Invariants:

- macOS `NativeHotkeys` releases its hotkeys on `Drop`. One listener thread, started once, runs the actions of the current manager only, so no older thread takes its presses.
- KDE `KGlobalAccelHotkeys` serializes `register()` with `op_lock` and re-checks `stop` immediately after receiving each D-Bus signal or owner-change event.
- Linux `AudioMux::joined()` preserves an intact non-empty first sound part even when appending a later part fails.
- Audio-only recordings attempt to save captured sound even if the blank intermediate video file is empty or missing.
- X11 `INCR` clipboard transfers refresh their 30 s inactivity timer on every chunk sent.
- CLI clipboard `copy()` reads helper error lines even after `BrokenPipe` on stdin and reaps timed-out helpers; `serve()` ignores broken pipe when writing errors after `"ok\n"`.

## Problems Found

Found in a review of commit `90d5cba` by reading the code. Line numbers are those of that
commit. "Test" names the regression test. Each of these tests was seen to fail with its fix
taken out, except those marked with a star: they test a part that the old code didn't have.

**Not covered in depth:** macOS/Windows `Record` internal capture loops (beyond `record/mod.rs` and `AudioMux`) and `captare-media` internal decoder pipelines (covered separately in PR #90's stuck-decoder fixes).

### Issue 1: Recordings Meet Each Other (high: a recording is lost or goes on unseen)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| The recorder of one recording is replaced, killed or stopped by another | Pause, stop, then record again while the pause is still ending. `stop` waits for the lock in the background, but recording counts as ended at once, and all recordings shared one slot | `state.rs:22`; `ui/recording.rs:676` takes, `:448` overwrites | Fixed. Test: `a_recording_still_being_stopped_never_gets_the_next_ones_recorder`* |
| The end of one recording stops or cancels the next | The first one's watcher saw its recorder end while it was being stopped, and called `stop` for whatever was current | `ui/recording.rs:560` | Fixed, same test* |
| "Cancelled" was answered, but the recording runs | A cancel between the background check and the step that makes the recording current | `ui/recording.rs:444` checks, `:475` sets | Fixed. Test: `a_cancel_while_the_recorder_is_put_in_place_still_counts` |

### Issue 2: Restart Leaves No Captare Running (high)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| Neither the old nor the new process runs | Restart during a recording that takes over 30 seconds to finish. The new process was started first and gave up waiting | `app.rs:1069` and `:1030`; `ipc.rs:55` | Fixed: the recording is saved first. No automated test, as it needs two running processes |
| The same, when the recording couldn't be finished in 5 minutes | The new process was started after the wait, and then quitting waited once more | `quit_app` in the first version of this fix | Fixed: `shut_down` waits for nothing. No automated test |
| A Quit is ignored, or a failed restart leaves commands and checks turned off | Quit while a restart waits | `finish_then`: only the first request counted | Fixed: the later one counts, and `stay_running` takes everything back. No automated test |
| Captare can't be quit any more | A restart that failed after its wait would have left `QUITTING` (now `THEN`) set. Only reachable with the fix above | `ui/recording.rs:183` | Prevented in the same change |

### Issue 3: Old Sign-In Tokens Come Back (high: signs in again after Sign Out)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| Signed in again after Sign Out, or the old account's tokens over the new one's | Sign out, or in to another account, during an upload that renewed its token. The result was stored without a look at what is stored now | `ui/tools_remote/mod.rs:83`, `headless.rs:748` | Fixed. Test: `renewed_tokens_are_kept_only_for_the_sign_in_they_come_from` |
| A spent refresh token is stored | Two uploads: the slow one renewed first and ends last. With services whose refresh tokens work once (Box), the sign-in is dead after the next start | the same | Fixed, same test |
| A renewed token is lost | Quit during the upload that renewed it: it was saved only once the upload ended. With Box, the sign-in is dead | `pipeline.rs:1992` | Fixed: saved within a moment, and again before quitting. Test: `refreshed_tokens_survive_a_failed_upload` |

### Issue 4: Integrity Checks Accuse Good Files or Never End (medium)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| A good file is marked damaged | It is saved again or accepted while a check reads it: the old verdict was written to the new record | `integrity.rs:114`, `:254` | Fixed. Test: `a_check_says_nothing_about_a_file_written_meanwhile` |
| The same, from two quick saves | The hash of the first contents was stored with the size and date of the second | `integrity.rs:31` | Fixed. Test: `a_file_written_again_while_its_hash_is_taken_isnt_damaged` |
| The same, for a file put back during a check | It has its recorded size and date again when the check ends, but another version was read | `integrity.rs:114` | Fixed. Test: `a_file_put_back_during_a_check_isnt_damaged` |
| The old contents' hash with the new file's date | `captare capture --upload`: the hash was recorded after the upload, whatever had happened to the file by then | `cli/capture.rs:145` | Fixed. Test: `a_file_changed_before_its_hash_is_recorded_gets_none` |
| A run never ends | The database can't be written (a full disk): the same files stay due, and are read again and again | `integrity.rs:224`, `:254` ignore the error | Fixed. Test: `a_run_ends_when_its_results_cant_be_kept` |
| New settings are ignored until the next start | The period is changed during a run: the new plan was dropped, or replaced by one with the old period | `integrity.rs:179`, `:189` | Fixed. Test: `a_change_during_a_run_is_not_lost` |
| The same, after Reload Config | It replaced the settings without a new plan | `app.rs:715` | Fixed. No test of its own |

### Issue 5: Shortcut Registrations Overtake Each Other (medium: shortcuts stop working)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| Older keys stay registered while Settings shows the new ones | Two quick changes on Linux: both ran in the background in no fixed order | `app.rs:426` | Fixed. Test: `shortcut_registrations_take_turns_and_only_the_newest_counts` |
| Shortcuts look on but do nothing | Two registrations at once: the replaced one was dropped last and released the keys the newer one had taken | `Drop` in `hotkeys/kglobalaccel.rs`; X11 grabs | Fixed, same test |
| An error is shown for shortcuts that work or are off | A replaced registration failed late (the portal can take 2 minutes) | `app.rs:480` | Fixed, same rule |
| Applying keys fails until Captare restarts | The portal service restarted: its thread had ended, and every change went to it | `hotkeys/portal.rs:121` | Fixed. Test: `a_portal_that_went_away_is_noticed`*. Until keys are applied again, the shortcuts stay off |
| A portal dialog nobody answers holds up every later change | Changing keys waited without a limit | `hotkeys/portal.rs:37` | Fixed: 2 minutes, as at the start, for changes and for the desktop's dialog. Tests: `a_portal_that_does_not_answer_is_given_up`*, `a_change_that_waits_when_the_portal_goes_away_is_answered`* |
| New keys count as taken by another program | The old registration still held them: on X11 and Windows its thread released them only after the drop | `Drop` in `hotkeys/x11.rs`, `hotkeys/native.rs` | Fixed, though never seen to happen. Test: `dropped_shortcuts_are_waited_for`* |

### Issue 6: Stopped Uploads Go On (medium)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| An upload stopped by the user starts again a second later | Try Again on one that is due, then Stop All Uploads: the result was ignored | `unsent.rs:552` | Fixed. Test: `stopping_puts_a_due_upload_off` |
| A run of unsent uploads goes on | Stop All Uploads while the next file is looked for, or while the link of the one before is shortened | `unsent.rs:503` | Fixed. Test: `stopping_puts_a_due_upload_off` |
| An upload runs on after Stop All Uploads | It was stopped after it got its slot, but before its thread began and registered its flag | `pipeline.rs:2013`, `:2237`, `:2265` | Fixed. Test: `an_upload_stopped_before_it_began_does_not_run` |

### Issue 7: An Accepted Update Isn't Installed (low)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| "Download and Install" does nothing | A scheduled check ran at that moment: only the log said so | `updater.rs:713` | Fixed: `CHECKING` is a lock now, and the download waits for it. No test of its own |

### Issue 8: Discarding a Recording Deletes Another Program's File (low)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| Another program's file is deleted | It gets the recording's name while a GIF, or a video with sound, is recorded: that is written to its name only at the end, but discarding deleted the name | `record/mod.rs:631` | Fixed. Test: `a_discarded_recording_deletes_only_what_it_wrote` |

### Issue 9: Annotation Editor Saves, Closes, and Edits Collide (high: silent data loss)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| An older save overwrites a newer save or reverts `e.mode` | Two overlapping `save_to` calls finish out of order | `ui/editor/output.rs:82-122` | Fixed with `save_gen` checked before writing and before updating `e.mode` |
| `Done` or `Upload` closes the window and drops edits made during render | `with_output` never captured or checked `revision` / `editing_now()` | `ui/editor/output.rs:14-21, 50-56, 162-182` | Fixed: checks `e.revision == revision && !e.editing_now()` before closing |
| `save_to` with `auto_close` closes mid-drag or during an image op | Checked `e.text_edit.is_none()` instead of `!e.editing_now() && !e.op_busy()` | `ui/editor/output.rs:112` | Fixed |
| Failed copy still reports `Edited::Copied` on close | `self.copied` was set synchronously before `copy_doc` succeeded | `ui/editor/output.rs:143-157` | Fixed: set inside success callback |

### Issue 10: Annotation Editor Undo, Drag, and Text-Edit Desync (medium)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| Double-pop of `history` or empty live preview during a stuck drag | `undo_`, `redo`, and `set_tool` did not cancel an active `self.drag` | `ui/editor/edit.rs:194-208`, `input.rs:265-272, 483-500` | Fixed: calls `cancel_drag()` first |
| Whole-image ops silently dropped or permanently stuck if a task panics | `op_busy` had no RAII guard and returned silently when set | `ui/editor/edit.rs:492-515, 633-636` | Fixed with `OpGuard` and user notification |
| `text_under` hides newly inserted/pasted shapes | `insert_image`, `insert_text`, `paste_shapes_text`, and `paste_shapes_local` did not call `finish_text` | `ui/editor/edit.rs:372, 449`, `selection.rs:256, 276` | Fixed |
| Zero-pixel `Drag::Move` pushes a phantom undo step and sets `dirty` | `Drag::Move` called `push_drag_undo()` before the pointer moved | `ui/editor/input.rs:154-157, 223-233` | Fixed: waits until `raw != last` |

### Issue 11: Video Player `close()` Leaks Loads, Timers, and Helper Errors (medium)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| `open()` or `scrub_to()` restarts decoding after `close()` | No `closed` flag; `close()` left `scrub`, `seeks`, and `runs` unchanged | `ui/player.rs:123-137, 213-217, 456-470` | Fixed: `closed = true`, clears `scrub`, bumps `seeks`/`runs` |
| Helper stderr warnings suppressed and crashes shown as EOF | `Helper::stop()` set `stopped = true` at EOF; `tick()` ignored exit error | `captare-tools/src/playback.rs:45-74, 134`, `ui/player.rs:433-453` | Fixed with `Helper::finish()` / `cancelled` / `Pictures::error()`. Test: `helper_error_survives_finish_and_stop_sets_cancelled` |
| `close()` leaves `has_controls() == true` | `has_controls()` ignored `closed` | `ui/player.rs:206-212` | Fixed |
| Global `MUTED` desyncs icon from active `Sound` in second player | `tick()` did not check `MUTED` while `self.sound.is_some()` | `ui/player.rs:24, 417` | Fixed |
| Stale `show_last_picture` updates a closed/re-seeked player | Guarded with `p.from == from` instead of `runs` and `!closed` | `ui/player.rs:373-385` | Fixed |
| `decode_still` cancels watchdog before `wait()` and multiplies `w * h * 4` unchecked | `done.send(())` preceded `child.wait()`; unchecked `u64` math | `ui/player.rs:541-575` | Fixed. Test: `still_dimensions_reject_overflow` |

### Issue 12: Dropped Shortcut Backends Keep Running and Re-Register Keys (high)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| macOS hotkeys stay registered and leaked listener thread steals presses | `Drop` was Windows-only; listener thread had no stop flag | `hotkeys/native.rs:107-111, 238-255, 277-287` | Fixed: a macOS `Drop`, and one listener thread for all managers |
| KDE `KGlobalAccelHotkeys` threads handle signals or re-register after `Drop` | Threads checked `stop` only before blocking, never after receiving | `hotkeys/kglobalaccel.rs:176-186, 407-446` | Fixed: re-checks `stop` immediately after each received message |
| KDE `register()` race between `rebind()` and owner-change thread | `allActionsForComponent` and reading `bindings` were unsynchronized | `hotkeys/kglobalaccel.rs:212-298, 438-441` | Fixed with `op_lock` and `reregister_current()` |

### Issue 13: Recording Sound Loss & Clipboard Helper Failure Modes (medium)

| Wrong state | How it is reached | Evidence | Status |
| --- | --- | --- | --- |
| Linux `AudioMux::joined()` deletes valid first part when a later part fails | Cleanup loop removed every file not pushed to `out` on `Err` | `record/linux.rs:389-435` | Fixed: keeps non-empty first part on `Err`. Test: `joined_keeps_first_part_when_later_part_fails` |
| Audio-only recording deletes captured sound when blank video fails | `!ok` branch unconditionally called `a.discard()` | `record/mod.rs:659-670` | Fixed: tries `a.finish(..., true)` for `audio_only` |
| Slow large X11 `INCR` clipboard transfer times out mid-stream | `t.started` was never refreshed on `Property::DELETE` progress | `clipboard/x11.rs:155, 175-191` | Fixed: refreshes `t.started = Instant::now()` on each chunk |
| CLI clipboard loses helper error on `BrokenPipe`, leaks zombie on timeout, or panics on `println!` after `"ok\n"` | Synchronous `write_all` failed before reading stdout; missing `wait()` after `kill()`; unchecked `println!` | `cli/clipboard.rs:51-99` | Fixed |

### Known and Left as They Are

These are reachable, but harmless or rare. Each would need a decision or a larger change.

| What | Why it is left |
| --- | --- |
| Such a file is overwritten when the recording is finished | It needs the same name within the same minutes, and the name has the time in it |
| `captare upload` ended with Ctrl+C loses a token it had just renewed | Needs a hook in every command. The app itself saves it at once |
| A capture with a delay checks for an open overlay before the delay, so it can show an overlay that opened meanwhile | The picture shows what was on the screen |
| A scrolling capture and a recording can run at once | Useful to some; neither harms the other's file |
| After Stop All Uploads, the next upload that works makes the waiting unsent ones due | The connection works again, and the user is uploading |
| Try Again on a capture that couldn't be saved can run twice and write two files | Needs two clicks on one alert, and nothing is lost |
| The app writes the secrets it has in memory, so a value that `captare` on the command line stored meanwhile is lost | Needs one writer or a merge for the whole file |
| Archiving counts a day as done when it starts, so a failed run waits a day | The error is shown, and nothing is deleted without a checked archive |
| Restarting the folder watcher drops a file that is still being written (under half a second) | Needs a settings change in that moment |
| A restart as administrator ends a recording even when the user then says no to Windows | The recording is saved |
