# Zoom personal-room links and local meeting recording: design

Date: 2026-11-24. Status: agreed in conversation; written for review.

## Why

The user attends many meetings on Google Meet and Zoom.

- New events only offer Google Meet under `Add a meeting link`. Their meetings are often on Zoom.
- They don't want to depend on Meet's or Zoom's own (cloud) recordings. They want to record
  meetings themselves, on their Mac, and watch a recording later from the meeting in Exo's
  calendar.
- A previous one-hour recording with macOS's screen recorder was about 13 GB. Recordings here must
  stay sharp (slides and small text readable) at a fraction of that size.

## Goals

### 1. Zoom personal-room links

- Calendar Settings gets a `Zoom personal room link` field, under Meeting Links. It takes the
  user's Zoom Personal Meeting Room URL (e.g. `https://atob.zoom.us/j/1234567890?pwd=…`) and
  checks it looks like a Zoom meeting link (`https://` on `zoom.us` or a `*.zoom.us` host, a `/j/`
  or `/my/` path).
- With a link saved, the event form's `Add a meeting link` offers **Zoom** beside **Google Meet**.
  Picking Zoom puts that link on the event the way Zoom's own Google Calendar integration does
  without its add-on: in the event's **location** (when Where is empty; otherwise after it) and as
  a `Join Zoom Meeting: <link>` line in its description. Google's `conferenceData` isn't used for
  Zoom: third-party conference data needs Zoom's add-on, and Google may refuse or drop it.
  *(Builder's call, confirmed in review.)*
- The form shows the picked Zoom link in the meeting row like a Meet link, with its ×; × removes
  the link from location and description again.
- Event details and reminders show `Join Zoom Call` for a Zoom meeting link found in an event's
  location or description, as they do today for Zoom `conferenceData`, so invites from others
  that carry a Zoom link get the button too.
- With no link saved, the form offers what it does today. Zoom isn't offered.
- The default-meeting-link setting (`Add Meet links…` / `Do not automatically add…`) is unchanged;
  Zoom is never added automatically.

### 2. Local recording

**The menu bar item.** While Exo runs, the macOS menu bar (beside Wi-Fi and Bluetooth) has Exo's
record item:

```
 ⏺            idle: a grey record glyph
 ⏺ 12:34      recording: red, with the elapsed time
 ├ Start Recording                ⌃⌥⌘R
 ├ Stop Recording                 ⌃⌥⌘R   (while recording)
 ├ Recording: Eng Review                  (while recording, when linked to an event)
 ├ Display ▸  Built-in Retina / LG UltraFine   (only with two or more displays)
 ├ Show Recordings in Finder
```

- `⌃⌥⌘R` starts and stops recording from any app (a global shortcut), so it works while Zoom or
  Meet is in front.
- A recording captures one whole display (the one chosen under Display; the main display by
  default), the computer's audio (the other people in the call) and the microphone (the user).
  Both voices are heard when the file plays, in Exo and in QuickTime.
- Stopping, quitting Exo, or the display going away all end the recording and leave a playable
  file. A crash may lose the recording's end, never the whole file.
- First use asks macOS for Screen & System Audio Recording and Microphone permission. If either
  is refused, the menu says so and offers to open the right System Settings pane; nothing records.

**Where files go.** Calendar Settings gets a `Recordings folder` row showing the folder, with
`Choose…` (a folder picker). The default is `~/Movies/Exo Recordings/`, created when first needed.

**Size and quality.** One `.mov` per recording:

- Video: HEVC (H.265), hardware-encoded, 30 frames per second, at the display's pixel resolution
  capped at 2560 px wide (aspect kept), average bitrate about 2 Mb/s.
- Audio: AAC, 128 kb/s, the system audio and the microphone together.
- Target: about 1 GB per hour of a typical meeting (slides, faces, screen share), with small text
  legible. The bitrate is tuned against a real one-minute test recording before the feature is
  done; the final numbers and the measured size per hour are recorded in the plan's report.

**Naming and linking to the event.** When recording starts, Exo looks for an event on the user's
own calendars that they organise or are invited to and haven't declined, not all-day, that is
happening then or starts within the next 10 minutes (people join early). Other people's calendars
shown through Meet never count. If there's more than one, it prefers one with a meeting link, then
one the user accepted, then the one closest to its start. *(Builder's calls, from review.)*

- Linked: `YYYY-MM-DD HH.MM <event title>.mov` (title cleaned for file names), and the recording
  is remembered against that event (including the occurrence, for a repeating event).
- Not linked: `YYYY-MM-DD HH.MM Recording.mov`.
- A name already taken gets ` 2`, ` 3`…

**Watching from the calendar.** An event with a recording shows a **Recording** section in its
details popup:

- An embedded player (macOS's native player view: play/pause, scrubbing, volume, full screen),
  sized to the popup's width at the video's aspect.
- `Show in Finder` beside it.
- If the file is gone or moved: `Recording not found` with `Locate…` (a file picker) to point the
  event at the file again.
- Several recordings of one event (recording stopped and started again) are listed in order, the
  player showing the selected one.

## Non-goals

- Creating a new Zoom meeting per event through Zoom's API (rejected: needs a Zoom app the user's
  company may not approve).
- Recording a single window or app, or picking an area.
- Transcription, summaries, cloud upload or sharing of recordings.
- Recording on macOS older than 15. Below 15, the menu bar item and the Recordings folder
  setting don't appear.
- Starting or stopping recording automatically with meetings.
- Attaching a recording to an event by hand, moving it to another event, or removing it from one.
  A recording that links to no event (or the wrong one of two overlapping events) is still a file
  in the recordings folder, reachable from `Show Recordings in Finder`. *(User's decision.)*

## Anti-goals

- A recording that silently has no audio, or only one side of the call. Starting must fail loudly
  rather than record without the system audio or the microphone it was asked for.
- Files near the 13 GB of macOS's own recorder.
- Losing a recording because Exo quit.
- The recorder slowing Exo or the meeting app down noticeably (encoding is on the hardware
  encoder, off the UI thread).

## Constraints

- Exo is a Rust app (egui on winit) that calls macOS frameworks through `objc2` crates
  (`objc2-app-kit`, `objc2-foundation`, `objc2-quick-look-ui`, `objc2-web-kit` are already used).
  The recorder needs ScreenCaptureKit, AVFoundation (writing) and AVKit (the player view) through
  the matching `objc2-*` crates.
- `LSMinimumSystemVersion` is 13.0 (`fastlane/Fastfile`). ScreenCaptureKit's microphone capture
  is macOS 15+, so the feature is gated at runtime to 15+.
- `Info.plist` is generated in `fastlane/Fastfile` (`info_plist`); it needs
  `NSMicrophoneUsageDescription` (and whatever ScreenCaptureKit needs) with plain explanations.
- The user's build is ad-hoc signed, so macOS's privacy permissions are tied to each build; expect
  macOS to ask again after a rebuild. Nothing to solve in code, but the permission-refused path
  must be clear.
- The link between events and recordings is local data, kept across Clear Cache (Exo's store keeps
  some tables, `KEPT_TABLES` in `crates/exo-store/src/db.rs`) and across sign-out, like notes.

## Approaches considered

### Recording engine

1. **ScreenCaptureKit's built-in recording output (`SCRecordingOutput`, macOS 15).** Least code;
   HEVC, frame rate and resolution are settable, but not the bitrate, so file size is unpredictable.
2. **ScreenCaptureKit stream + Exo's own encoding (`SCStream` → `AVAssetWriter`). Chosen.** Exo
   gets the frames and the two audio streams and encodes them with a bitrate it sets: the only way
   to promise the size target. More code: track setup, timing, mixing or pairing the two audio
   sources, finishing the file cleanly.
3. **macOS's `screencapture` tool.** Can't capture the computer's audio. Rejected.

### Zoom links

- **Personal Meeting Room link from settings. Chosen** by the user: no Zoom app or admin approval.
- Zoom API meetings per event: rejected (above).

### Player

- **Native player view (AVKit's `AVPlayerView`) embedded in the event details. Chosen**: the user
  asked for an embedded player; native playback is smooth and has standard controls.
- Quick Look panel (already used for attachments): plays video with no new embedding, but opens a
  separate panel rather than playing in the event. Kept in mind as a fallback only if embedding a
  native view over the egui window proves unworkable, and only after asking the user.

## Decided by the user

- Zoom: personal-room link (option B).
- Controls in the macOS menu bar, beside Wi-Fi and Bluetooth.
- The recordings folder is configurable in settings.
- An embedded video player in the completed meeting's event, to watch from there.
- Best compression that keeps high quality; small files.
- Recording engine: option 2.
- No manual linking of recordings to events (for now).

## Left to the builder

- The exact menu bar glyph, timer format and menu wording, within the sketch above.
- How the two audio sources become what plays (one mixed track, or two tracks that both play), as
  long as both voices are heard in Exo's player and QuickTime.
- Where the event–recording links are stored (a kept store table is the expected shape) and how a
  repeating event's occurrence is identified.
- How the native player view is placed over and kept in step with the egui popup (position,
  scrolling, closing, z-order with other popups).
- How the global shortcut is registered.
- The exact encoder settings, within the targets above, after measuring.
