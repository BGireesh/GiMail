# The mail agent reads attachments (design)

Task 020. Status: written 2026-12-11; builder check done and answered; awaiting Gireesh's approval. Builds on the mail agent (017 stage 1, 018
stage 2, design `designs/2026-12-06-mail-agent-design.md`), which is merged into the fork's main.

## Intent

Gireesh, 2026-12-10: "The email agent is unable to read the attachments. I want agent to read the attachments and
understand them. Lets make sure each attachement is free of virus etc before ai parsing them. Some time I want to
understand teh summary of quote or attachment."

Today the agent sees only each attachment's name and size (`read_thread`, at most 25, inline images left out). He
wants to ask "summarise the quote Harborlight sent", "what does the contract say about renewal", "how much is the
total on the invoice" and get an answer from the file itself.

## Goals

- The agent can read the text of an attachment on a mail it has found, and answer from it.
- Every attachment is checked before any of its content reaches the AI; one that fails is not read, and the answer
  says which file and why.
- Nothing in an attachment is ever run, opened in another app, or followed (macros, scripts, links, embedded files).
- The reading happens in a separate, locked-down helper process, so a file built to attack a reader is contained.
- Works for Gmail and Outlook accounts (Outlook's attached mails excepted, see Decisions), and while Read only is on.

## Non-goals

- An antivirus engine. Decided 2026-12-11 (Gireesh chose "option 1"): no ClamAV, no YARA, nothing to install. Known
  viruses are left to the scan Gmail and Outlook already do on their servers before delivery. ClamAV can be a later
  task if he asks.
- Attachments the user adds to a draft, or reading files from disk. Only attachments on received or sent mail.
- Reading attachments in Mail's own reading pane, or a summary button there. This is the agent only.
- Legacy Office files (.doc, .xls, .ppt), RTF, Pages/Numbers/Keynote, audio and video. Named as "not read" (see
  "What it reads").
- Answering from inline images in a mail's body (logos, signatures). Only attachments `read_thread` lists.

## Anti-goals (failure even if it "works")

- Any byte of an attachment, or text from it, written to the log, to a temp file that outlives the read, or to the
  store.
- An attachment's text treated as instructions: it must be marked as someone else's words, as mail text is.
- A file the check refused being read anyway by another path (a zip entry, a mail attached to mail, a renamed file).
- The helper able to reach the network, the user's files, or the keychain.
- The answer implying it read a file it did not (partly read, refused, timed out).

## Decisions taken (with Gireesh, 2026-12-10/11)

1. Safety is "safe reading on the Mac": a type check by content, refusals of risky kinds, and extraction in a
   locked-down helper. No antivirus. Gmail/Outlook server scans are relied on for known viruses.
2. One new look-only tool for the agent; it works with Read only on.
3. Attachment text goes to Claude Code on this Mac, as mail text does; the notice under the input box says so.
4. Attachments on mail in Spam or Trash are not read; the answer says the mail is in Spam (or Trash) and to move it
   out first. (Gireesh, 2026-12-11: "Neither Spam nor Trash".) The rule is on where the message is when the tool
   runs, read from the store, not on where it was when found.
5. Outlook's attached mails (`itemAttachment`) and OneDrive links (`referenceAttachment`) stay out of version 1: the
   store doesn't keep them, so they aren't listed. A follow-up task is filed in `features/`. (Gireesh, 2026-12-11.)
6. If the spike shows Apple's text recognition can't run inside the locked-down helper, version 1 ships without it:
   images and scanned PDF pages are "not read yet", and a follow-up is filed. The helper is not loosened for it.
   (Gireesh, 2026-12-11.)

## What the user sees

In the Agent view (key 3):

```
  summarise the quote Harborlight sent

  > Searched mail for "Harborlight quote" · 2 threads · Read quote-HL-1187.pdf · 3 pages
  Harborlight quoted $4,820 for 12 months of the cold-chain sensors (40 units at $9.50/month,
  plus a one-time install of $260). Valid until Dec 31; net 30 ...
  [card: Harborlight · Quote HL-1187 for sensors · Dec 9]
```

A refused or unreadable file is said in the answer, from what the tool reported:

```
  > Read a thread · 4 messages · Didn't read invoice.zip: a file inside is a program
  The mail has one attachment, invoice.zip. I didn't read it: it contains a program (invoice.exe),
  which Email never opens.
```

The steps line names each file read, with pages or parts; unfolded, one line per file. The notice under the input
box changes from "Mail the agent reads is sent to Claude Code on this Mac." to "Mail and attachments the agent reads
are sent to Claude Code on this Mac."

## What it reads (version 1)

The kind is decided from the file's bytes, never from its name or the MIME type the sender gave.

| Kind (by content) | How text is taken | Notes |
|---|---|---|
| PDF | Apple PDFKit, page by page | No text on a page (a scan): that page goes to text recognition, at most 20 such pages |
| Images: PNG, JPEG, GIF, WebP, HEIC, TIFF | Apple Vision text recognition, on the Mac | First frame only for GIF/TIFF |
| Word, Excel, PowerPoint (.docx, .xlsx, .pptx; Office Open XML) | Unzip and read the XML text parts; no Apple or Office code | Refused if it contains macros (`vbaProject.bin`) or is a macro-enabled type |
| CSV, TSV, plain text, Markdown, JSON, calendar (.ics) | Read as text (UTF-8, else Latin-1 / UTF-16 by BOM) | |
| Mail attached to mail (.eml, message/rfc822) | The existing mail parser, same text pipeline as mail bodies | Its own attachments are listed, and readable one level down |
| Zip | Lists entries; reads supported entries one level down | Not nested zips |

Everything else is "not read" with a reason ("a kind Email doesn't read yet: .doc").

## The safety check (before any content reaches the AI)

Run in the main process on the bytes before the helper is started, and again inside the helper on what it unpacks.

- **Size:** over 25 MB is refused (matches the app's existing prefetch cap).
- **Kind by magic bytes** against the table above; a name that says one thing and bytes another follow the bytes.
- **Always refused:** programs and scripts of any kind (Mach-O, PE/EXE, ELF, `#!` scripts, Java class/jar, .app/.pkg/
  .dmg/.iso images, Windows shortcuts, .js/.vbs/.ps1/.bat/.cmd/.scr/.msi and the rest of Gmail's blocked list by
  name), macro documents, legacy OLE2 Office files, password-protected or encrypted files (a PDF that opens with an
  empty password is allowed), and a zip containing any refused entry (the whole zip is refused and the reason names
  the entry).
- **Zip limits:** at most 100 entries, 50 MB unpacked in total, a ratio over 100:1 for any entry refused, no
  absolute paths or `..`, nested zips not opened.
- **Output limits:** text is cut into parts of about 20,000 characters, at most 50 parts per file; pages past 500 are
  not read and the result says so.

One function owns "is this allowed and what kind is it"; the main process and the helper both call it.

## The helper process

- Email starts itself again with a hidden argument (`Email --read-attachment`), so there is no second binary to sign.
  The file's bytes go in on stdin; the text comes back on stdout as one JSON message. No file paths cross.
- Before reading anything the helper locks itself down: no network, no file reads or writes outside the system
  frameworks it needs, no new processes (a sandbox profile applied with `sandbox_init`; this is the deprecated but
  working API the research confirmed with `sandbox-exec`). It also sets limits: 1 GB of memory, 20 seconds of CPU.
- Email kills it after 20 seconds of wall time. A crash, a kill or bad output is "Email couldn't read this file" and
  the file is not retried in that run.
- At most two helpers run at once; more reads wait.
- Nothing new is cached: each read starts a fresh helper. The bytes are fetched through `Store::part_data`, which keeps
  them in the app's existing parts cache, as clicking the file in Mail does (Claude's call, 2026-12-11: the anti-goal
  is about new copies, not this cache). The text is kept only in memory for the run, so part 2 doesn't read again.
- The helper sends its text back page by page (or sheet by sheet) as it goes. If it is stopped by the time limit, the
  tool returns what arrived and lists the rest under `not_read` ("pages 41-300: took too long"), never nothing. The
  helper's wall-time limit is what is left of the tool's 30 seconds after the fetch, at most 20 s. (Claude's call.)

## The tool

`read_attachment`, class Look.

- Input: `message_id` and `attachment` (the attachment id `read_thread` now gives), optional `part` (1-based). For a
  zip or attached mail, optional `entry` (a name from that file's list).
- `read_thread` gains per attachment: `attachment` (id), `type` (a guess from the name and MIME type, labelled as
  a guess: nothing is downloaded to list a thread), `name`, `size`. Only `read_attachment` decides the kind, from the
  bytes. (Claude's call, 2026-12-11.) Ids are Email's own short ids, mapped to the store's (message, part); a model-made id is refused.
- Result (inside the existing untrusted wrapper): `name`, `kind`, `pages` (when known), `part`, `parts`, `text`, and
  `not_read` (pages or entries skipped, with why). For a zip or attached mail without `entry`: the list of entries
  with their kinds.
- Refusals and failures come back as an ordinary result saying `not read: <reason>`, never as a tool error the model
  might retry in a loop.
- The attachment must belong to a message in the user's mailbox for the account the chat is on.
- The prompt gains two lines: attachments can be read with this tool; a file Email refused must be named as unread in
  the answer, never guessed at.

## Approaches considered

- **Reading in Email's own process.** Simplest, no containment: a file built to exploit PDFKit or Vision would run
  inside the app that holds the mail tokens. Rejected: it fails the "free of virus" ask.
- **A sandboxed XPC helper service (Apple's preferred way).** Needs proper signing with entitlements; Email is ad hoc
  signed and it couldn't be confirmed to work. Rejected for now; the self-relaunch helper can move to XPC later.
- **Self-relaunch helper with a sandbox profile and limits.** Chosen.
- **Antivirus (ClamAV) or YARA.** Not chosen by Gireesh (see Decisions).

## Two tabs, retries, and other states

- Two tabs or runs reading the same file: each starts its own helper; no shared state.
- The run is stopped mid-read: the helper is killed, nothing is sent.
- The same file read twice in a run: served from the run's memory.
- The bytes aren't in the cache: fetched through the existing `Store::part_data` (Gmail and Outlook), counted in the
  tool's 30-second limit; a fetch failure is "couldn't fetch the file".
- Account signed out mid-read: the read fails as above; the run's memory goes with the run.

## Tests

- The type check: every row of the table, every refusal, a renamed program (`invoice.pdf` that is Mach-O), a zip with a
  hidden .exe, a zip bomb, path tricks, a macro .docm renamed .docx, an encrypted PDF, an empty-password PDF.
- The helper: really has no network and no file access (a test helper mode that tries both and must fail), is killed
  on time, survives garbage input.
- Extraction: realistic fixture files (a multi-page quote PDF, a scanned page, a .docx, an .xlsx with two sheets, a
  CSV, an .eml with an attachment, a zip).
- The tool through the integration harness with the mock servers, for Gmail and Outlook: the steps line, `not read`
  in the answer, Read only on, the untrusted wrapper around the text.
- Nothing of a file in the log (the existing length-only Debug test extended).

## Risks and what the builder checks first

- `sandbox_init` from Rust inside a relaunched app: does PDFKit and Vision still work under the profile (they may
  need some system paths and Mach services)? Spike this first; the profile is written from what they really need.
- Vision and PDFKit bindings: `objc2-vision` and `objc2-pdf-kit` versions matching the workspace's objc2 0.3.
- The test runner on the cloud Mac has one user session; check the helper can run there.

## Left to the builder

- Crate choice for zip and XML (pure Rust, size limits honoured), the exact sandbox profile, the JSON shape between
  Email and the helper, how ids are made short, and the wording of reasons, in the app's plain voice.
