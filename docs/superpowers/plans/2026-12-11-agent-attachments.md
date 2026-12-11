# The mail agent reads attachments: Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The agent gets a look-only tool, `read_attachment`, that returns the text of a mail attachment after Email has judged the file safe by its bytes, with PDF and image text taken in a locked-down helper process.

**Architecture:** A new pure-Rust crate, `exo-attach`, owns the one safety rule (`judge`) and the extraction that needs no Apple code (Office XML, text, attached mail, zip listing). A helper mode of the app binary (`Email --read-attachment`) locks itself with `sandbox_init` and rlimits, then reads PDFs (PDFKit) and images (Vision) and streams JSON lines back; the parent side spawns it, feeds bytes on stdin, enforces time, and gathers a `Reading`. The agent tool fetches bytes through the store, refuses Spam/Trash, calls the reader, keeps the reading in the run's memory and returns parts of it inside the existing untrusted wrapper.

**Tech Stack:** Rust 2024, egui app crate `exo`, `exo-store`, objc2 0.6 / objc2-* 0.3 (new: `objc2-pdf-kit`, `objc2-vision`), `zip` and `quick-xml` (new), `mail-parser` (existing), tokio, cargo-nextest. Builds and tests run on a Revyl cloud Mac, never on Gireesh's laptop.

**Spec:** `docs/superpowers/specs/2026-12-11-agent-attachments-design.md` (approved 2026-12-11). Read it with this plan.

## Global Constraints

- Nothing of a file, its name or its text is ever logged; new types holding such data get a hand-written length-only `Debug` (as `Fitted`, tools/mail.rs:905).
- No byte or text of an attachment is written anywhere new: no temp files, no store rows. Bytes come from `Store::part_data` (its parts cache is allowed, spec "The helper process").
- Kind is decided from bytes, never from the name or the sender's MIME type.
- Limits (exact): file 25 MB (`25 * 1024 * 1024`); part 20,000 characters; at most 50 parts; pages past 500 not read; at most 20 pages sent to text recognition; zip: 100 entries, 50 MB unpacked, ratio over 100:1 refused, no absolute paths or `..`, nested zips not opened; helper: 1 GB memory, 20 s CPU, wall time `min(20 s, what is left of TOOL_TIME after the fetch)`; at most 2 helpers at once.
- Mail in Spam or Trash (labels `SPAM`/`TRASH`, `exo-store/src/ids.rs:88-89`; Outlook folders map to them) is never read: "That mail is in Spam. Move it out of Spam to have its attachments read." (Trash the same).
- Refusals and failures are an ordinary tool result (`Ok(Found)`) whose summary starts `not read`, never `Err`.
- Notice under the input box: `"Mail and attachments the agent reads are sent to {} on this Mac."` and `"Mail and attachments the agent reads are sent to {}."`.
- CI: `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest run --workspace`. A doc comment on every item, `#[expect(lint, reason)]` never `#[allow]`, no `unwrap`/`expect` outside tests.
- Commits carry no Claude/Anthropic attribution.

## Review Focus

1. An attachment id the model invents, or one from an earlier run: refused as "No attachment with that id was listed in this answer. Read the thread first." (Task 4, `an_attachment_id_not_listed_in_this_run_is_refused`).
2. A mail moved to Spam after its thread was read: refused at read time, not at list time (Task 4, `a_mail_moved_to_spam_after_listing_is_not_read`).
3. Offline with the file not cached: "Couldn't fetch the file: Email is offline." within the tool's time, no hang (Task 4, `an_uncached_file_while_offline_is_not_read`).
4. Asking for part 7 of a 3-part reading: "There are only 3 parts." and nothing re-read (Task 4, `a_part_past_the_end_is_refused_without_reading_again`).
5. A file name carrying a right-to-left override or a newline: cleaned with `one_line` in the result and the steps line (Task 4, `a_file_name_that_reorders_text_is_shown_cleaned`).

---

## Wave 0 (lead, before anyone else starts): the crate skeleton and shared types

### Task 0: `exo-attach` skeleton

**Files:**
- Create: `crates/exo-attach/Cargo.toml`, `crates/exo-attach/src/lib.rs`
- Modify: root `Cargo.toml` (workspace deps `zip` with `deflate` only, `quick-xml`, `objc2-pdf-kit = "0.3"`, `objc2-vision = "0.3"`, and the `objc2-foundation` features listed in Task 3), `crates/exo/Cargo.toml` (depend on `exo-attach`, `objc2-pdf-kit`, `objc2-vision`)

**Produces (in `lib.rs`, used by every later task, exactly these names):**

```rust
pub const MAX_FILE: usize = 25 * 1024 * 1024;
pub const PART_CHARS: usize = 20_000;
pub const MOST_PARTS: usize = 50;
pub const MOST_PAGES: usize = 500;
pub const MOST_RECOGNISED: usize = 20;

pub enum Kind { Pdf, Image, Word, Excel, PowerPoint, Text, Mail, Zip }
pub enum Verdict { Read(Kind), Refused(Refusal) }
pub enum Refusal {
    TooBig, Empty, Program, Macros, OldOffice, Locked,
    Unsupported(String),                       // the extension, cleaned, or "this kind"
    InZip { entry: String, why: Box<Refusal> },
    ZipTooBig, ZipPath, Damaged,
}
impl Refusal { pub fn reason(&self) -> String }   // plain sentence, e.g. "a file inside is a program (invoice.exe)"
impl Kind { pub fn word(&self) -> &'static str }  // "PDF", "image", "Word document", ...

pub struct Chunk { pub label: String, pub text: String }   // label: "page 3", "sheet Q3 totals", "slide 2", ""
pub struct Skipped { pub what: String, pub why: String }  // "pages 41-300", "took too long"
pub struct Entry { pub name: String, pub size: u64, pub verdict: Verdict }

pub trait Sink {
    /// Takes the next piece of text; false asks the reader to stop (enough was read).
    fn chunk(&mut self, chunk: Chunk) -> bool;
    fn skipped(&mut self, skipped: Skipped);
}

pub mod kind;    // Task 1: judge, guess
pub mod zip;     // Task 1: entries, entry
pub mod office;  // Task 2
pub mod text;    // Task 2
pub mod mail;    // Task 2

pub use kind::{guess, judge};
pub use zip::{entries, entry};
/// Reads every kind that needs no Apple framework (Word, Excel, PowerPoint, Text, Mail); Task 2.
pub fn read_plain(kind: &Kind, bytes: &[u8], sink: &mut dyn Sink) -> Result<(), Refusal>;
```

Each module file starts with its doc comment and the signatures above returning `todo!()` only in this commit, so wave 1 compiles against them. Length-only `Debug` for `Chunk`, `Skipped`, `Entry`.

- [ ] **Step 1:** Write the skeleton and deps; `cargo check --workspace` on the cloud Mac passes.
- [ ] **Step 2:** Commit `exo-attach: the crate and its shared types`.

---

## Wave 1 (four agents at once, disjoint files)

### Task 1: The safety rule (`judge`) and zip reading

**Files:** Create `crates/exo-attach/src/kind.rs`, `crates/exo-attach/src/zip.rs`, `crates/exo-attach/tests/judge.rs`

**Interfaces:**
- Produces: `pub fn judge(name: &str, bytes: &[u8]) -> Verdict`; `pub fn guess(name: &str, mime: &str) -> &'static str` (one of `"PDF"`, `"image"`, `"Word document"`, `"spreadsheet"`, `"presentation"`, `"text"`, `"mail"`, `"zip"`, `"not readable"`); `pub fn entries(bytes: &[u8]) -> Result<Vec<Entry>, Refusal>`; `pub fn entry(bytes: &[u8], name: &str) -> Result<Vec<u8>, Refusal>`.

Rules `judge` applies, in this order: empty; over `MAX_FILE`; program by bytes (Mach-O `FEEDFACE/FEEDFACF/CAFEBABE` and reversed, `MZ`, `\x7fELF`, `#!`, Java class `CAFEBABE` with version) or by name on Gmail's blocked-extension list (reuse the list in `crates/exo/src/compose/files.rs:17` by moving it into this crate and having `compose/files.rs` call it); OLE2 `D0CF11E0` = `OldOffice`; PDF `%PDF-` (an `/Encrypt` dictionary = `Locked` unless the helper finds it opens with an empty password: `judge` returns `Read(Pdf)` and the helper decides); PNG/JPEG/GIF/WebP/HEIC/TIFF magic = `Image`; zip `PK\x03\x04` = OOXML when `[Content_Types].xml` names word/xl/ppt main parts (macro content types or a `vbaProject.bin` entry = `Macros`). A password-protected Office file is an OLE2 container holding an `EncryptedPackage` stream: check for that name before the generic OLE2 rule and return `Locked`, otherwise `Zip` after checking every entry with `judge` (first refused entry gives `InZip`); `message/rfc822`-looking bytes (header lines then a blank line, `.eml` name) = `Mail`; valid UTF-8 / UTF-16 with BOM / Latin-1 without NUL bytes in the first 64 KB = `Text`; anything else `Unsupported(ext)`.

- [ ] **Step 1: Write the failing tests** in `tests/judge.rs`, each with realistic bytes built in the test (`zip::ZipWriter` for zips and OOXML):
  - `each_kind_is_told_by_its_bytes` (PDF, PNG, JPEG, docx, xlsx, pptx, CSV, .eml, zip → expected `Kind`)
  - `a_program_named_like_a_pdf_is_refused` (`invoice.pdf` with Mach-O bytes → `Refused(Program)`)
  - `a_name_on_the_blocked_list_is_refused_whatever_its_bytes` (`setup.scr` with text bytes → `Program`)
  - `a_macro_document_renamed_docx_is_refused` (`vbaProject.bin` entry → `Macros`)
  - `old_office_and_locked_files_are_refused` (OLE2 bytes → `OldOffice`; OOXML `EncryptedPackage` → `Locked`)
  - `a_zip_with_a_program_inside_names_it` (`invoice.zip` holding `invoice.exe` → `InZip { entry: "invoice.exe", why: Program }`, and `reason()` contains `invoice.exe`)
  - `zip_limits_hold` (101 entries; 60 MB unpacked; one entry 1 KB → 200 KB; `../x`; `/etc/x` → `ZipTooBig`/`ZipPath`)
  - `a_nested_zip_is_listed_not_opened`
  - `too_big_and_empty_files_are_refused` (`MAX_FILE + 1` bytes; zero bytes)
  - `guess_reads_name_and_mime` (`quote.pdf`/`application/pdf` → `"PDF"`; `setup.exe` → `"not readable"`)
- [ ] **Step 2:** Run on the cloud Mac `cargo nextest run -p exo-attach --test judge`; expect failures from `todo!()`.
- [ ] **Step 3:** Implement `kind.rs` and `zip.rs`; never inflate more than the limits allow (count bytes as they are read, stop at the cap).
- [ ] **Step 4:** Tests pass; `compose` tests still pass after the blocked-list move.
- [ ] **Step 5:** Commit `exo-attach: judge a file by its bytes; zip limits`.

### Task 2: Text that needs no Apple code

**Files:** Create `crates/exo-attach/src/office.rs`, `src/text.rs`, `src/mail.rs`, `crates/exo-attach/tests/read_plain.rs`; implement `read_plain` in `lib.rs` (the only edit to `lib.rs`).

**Interfaces:** Consumes `Kind`, `Chunk`, `Skipped`, `Sink`, `Refusal`, `entries`/`entry` (Task 1; until it lands, test against hand-built zips only). Produces `read_plain`.

Word: paragraphs of `word/document.xml` (`w:t`, `w:tab`, `w:br`, table cells separated by tabs), one chunk per 2,000 characters labelled `""`. Excel: each sheet in `xl/workbook.xml` order, cells as tab-separated rows with shared strings resolved, label `sheet <name>`; formulas give their cached value. PowerPoint: `ppt/slides/slideN.xml` in number order, label `slide N`. XML read with `quick-xml`, no entity expansion, no DTD. Text: decoded as `judge` decided, label `""`. Mail: `mail-parser`; chunk 1 = From, To, Date, Subject lines then the body via `exo_mail::visible_text` (exo-attach may depend on `exo-mail`); its own attachments reported as `Skipped { what: "<name>", why: "attached to this mail; read it with entry" }`.

- [ ] **Step 1: Failing tests:** `a_word_document_gives_its_paragraphs_and_tables`, `a_workbook_gives_every_sheet_by_name`, `slides_come_in_order`, `csv_and_latin1_text_read_as_written`, `an_attached_mail_gives_its_headers_body_and_lists_its_files`, `a_sink_that_has_enough_stops_the_reading`, `xml_with_an_entity_bomb_is_damaged_not_expanded` (billion-laughs DTD → `Err(Damaged)`).
- [ ] **Step 2:** Run on the cloud Mac; expect failures.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Tests pass.
- [ ] **Step 5:** Commit `exo-attach: read Office, text and attached mail`.

### Task 3: The locked-down reader (helper and parent)

**Files:** Create `crates/exo/src/attachment_reader/mod.rs` (parent), `helper.rs` (child), `apple.rs` (PDFKit, Vision), `profile.sb` (the sandbox profile, `include_str!`); modify `crates/exo/src/main.rs:143-149` (branch on `--read-attachment` beside `--version`, before anything else is set up) and `crates/exo/src/lib.rs` (module).

**Interfaces:**
- Consumes: `exo_attach::{judge, read_plain, Kind, Chunk, Skipped, Refusal, Sink, MOST_PAGES, MOST_RECOGNISED}`.
- Produces:

```rust
pub struct Reading { pub kind: Kind, pub pages: Option<u32>, pub chunks: Vec<Chunk>, pub skipped: Vec<Skipped> }
pub enum Failure { Refused(Refusal), TookTooLong(Reading), Broke }   // TookTooLong carries what arrived
pub async fn read(bytes: Vec<u8>, name: &str, limit: Duration) -> Result<Reading, Failure>;
pub fn helper_main() -> std::process::ExitCode;   // main.rs calls this for `--read-attachment`
```

Parent: `judge` first (a refusal never starts a helper); then a `tokio::sync::Semaphore` of 2 (static); spawn `std::env::current_exe()` with `--read-attachment` following `exo_ai::run`'s pattern (`env_clear`, process group, `kill_on_drop`, `killpg` on timeout; crates/exo-ai/src/run.rs:190-272) but with stdin = the bytes, stdout read as JSON lines capped at `MOST_PARTS * PART_CHARS * 4` bytes. Lines: `{"pages":n}`, `{"chunk":{"label","text"}}`, `{"skipped":{"what","why"}}`, `{"refused":"<Refusal as tag>"}`, `{"end":true}`. Missing `end` after a kill = `TookTooLong(what arrived)`; a crash or a bad line = `Broke`.

Child (`helper_main`): read all of stdin (at most `MAX_FILE`), `setrlimit` RLIMIT_AS 1 GB and RLIMIT_CPU 20 s, `sandbox_init(profile.sb)`; exit 70 if it fails (never read unlocked). Then `judge` again, and: PDF via PDFKit from data (empty-password unlock tried once; still locked = `Locked`), page text in order up to `MOST_PAGES`, a page with no text goes to Vision up to `MOST_RECOGNISED`, the rest `Skipped`; Image via Vision (accurate, language correction on); everything else `read_plain`. Write each chunk as it is made and flush.

**From the spike (2026-12-11, cloud Mac, both PDFKit and Vision worked locked; all three escapes failed):**
- The profile is `docs/superpowers/plans/2026-12-11-agent-attachments-profile.sb`, verbatim, copied to `profile.sb`:
  deny default; read only `/System` and `/usr/share`; `sysctl-read`; the IOSurface and GPU user clients
  (`IOSurfaceRootUserClient`, `AppleParavirtDeviceUserClient`, `AGXDeviceUserClient`); `mach-lookup` of
  `com.apple.MTLCompilerService`. No network, no home or user files, no writes.
- Call `CFBundleGetMainBundle()` and `CFBundleGetInfoDictionary()` before `sandbox_init`, or PDFKit crashes.
- Crates: `objc2-pdf-kit = "0.3"` and `objc2-vision = "0.3"` (0.3.2, default features); `objc2-foundation` needs the
  features `NSArray, NSData, NSDictionary, NSString, NSError, NSObject, NSValue, NSEnumerator`.
- Vision returns no lines, with no error, when the sandbox blocks it. So the helper first recognises a built-in
  probe image (a few words drawn at start-up); if that gives nothing, images are reported
  `Skipped { why: "Email couldn't run text recognition" }`, never "no text".
- An image with an alpha channel gave no lines even unlocked: flatten onto white before Vision.
- `AGXDeviceUserClient` (real Apple Silicon GPU) was not exercised (the cloud Mac is a VM): the live run on
  Gireesh's Mac must read one image before the PR.
Measured: a 2-page PDF in about 4 ms, one page image in about 0.8 s, locked.

- [ ] **Step 1: Failing tests** (`crates/exo/src/attachment_reader/tests.rs`, run on the cloud Mac): `a_pdf_is_read_page_by_page` (a 3-page PDF made in the test with `NSAttributedString` → PDF via `NSPrintOperation`/`CGPDFContext`), `a_picture_of_text_is_read` (render "Total due 4,820.00" into a PNG with CoreGraphics in the test; skip with a note if Vision is out), `the_helper_has_no_network_and_no_files` (with the env var `EXO_READER_ESCAPE_TEST=1`, honoured only under `cfg(debug_assertions)`, the helper after lockdown tries to connect to 1.1.1.1:443, to read a file the test wrote in its own temp folder, and to write `/tmp/exo-escape`; it reports each outcome as a JSON line and all three must be failures), `a_slow_file_returns_what_was_read` (debug-only env var makes the helper sleep after page 1; limit 2 s → `TookTooLong` with 1 chunk), `garbage_on_stdin_is_refused_not_crashed`, `two_reads_at_most_run_at_once`.
- [ ] **Step 2:** Run; expect failures.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Tests pass; `cargo build --release --bin exo` and run `target/release/exo --read-attachment < some.pdf` by hand on the cloud Mac: JSON lines out.
- [ ] **Step 5:** Commit `Read attachments in a locked-down helper`.

### Task 4: The agent tool

**Files:** Create `crates/exo/src/agent/tools/attachments.rs`; modify `tools/mail.rs:846-886` (`read_message` lists ids and guesses), `tools/mod.rs` (`LOOK`, `Inner` per-run maps, `run` dispatch, `step_line`, schema), `agent/prompt.rs` (`LOOK` text), `agent/mod.rs:1417` (notice), tests `tools/tests.rs`, `tools/tests/attachments.rs` (new), and the pins at `crates/exo/tests/integration/agent.rs:500` (`TOOLS` → 11), `:988`, `crates/exo/src/agent/runs.rs:3115`.

**Interfaces:**
- Consumes: `attachment_reader::{read, Reading, Failure}` (Task 3), `exo_attach::{guess, entries, entry, Kind, Refusal, PART_CHARS, MOST_PARTS}`, `Store::part_data(message, attachment, part)` (exo-store/src/store.rs:876), `MessageDetail::has_label`.
- Produces: tool `read_attachment` with schema `{ attachment: string (required), part: integer >= 1, entry: string }`; `read_thread` per attachment `{ "attachment": "a3", "name", "size", "type": "<guess> (guessed from the name)" }`.

`Inner` gains `listed: Mutex<HashMap<String, Listed>>` (`a1`, `a2`… given out by `read_message`; `Listed { message_id, attachment_id, part_id, name }`) and `read: Mutex<HashMap<(String, Option<String>), Arc<Reading>>>`. `read_message` needs the toolbox to register ids: change its signature to take `&Toolbox` (only `read_thread` calls it). The tool: look up the id (else the Review Focus 1 sentence); read the message's labels from the store now (Spam/Trash sentence); `part_data` (offline/failed → "Couldn't fetch the file: …"); for `entry` on a zip or mail, `exo_attach::entry`; `read(bytes, name, limit)` with `limit = min(20 s, 30 s − elapsed − 2 s)`; store the `Reading`; cut chunks into parts of `PART_CHARS` (a chunk's label becomes a line `--- page 3 ---`), at most `MOST_PARTS`, the rest `Skipped`. Result data: `{ name, kind, pages, part, parts, text, not_read: [{what, why}] }`; for a zip or mail without `entry`, `{ name, kind, entries: [{name, size, readable: bool, why}] }`. Summary: `3 pages`, `part 2 of 4`, or `not read: <reason>`. Steps line: `Read <name>` (`one_line`, 60 chars); for a refusal `Didn't read <name>`.

Prompt (`prompt.rs` `LOOK`, appended sentences, exact): "Attachments listed by read_thread can be read with read_attachment, part by part. If Email didn't read a file, say which file and why in your answer; never guess at what it holds." Update the word-for-word pin in `a_run_that_can_only_look_is_told_what_it_always_was` only for this added text.

- [ ] **Step 1: Failing tests** in `tools/tests/attachments.rs` with the mock account (`Account::deliver` with attachments, tests.rs:215; `toolbox()`): `read_thread_lists_attachment_ids_and_guesses`, `a_pdf_attachment_is_read_and_wrapped_as_untrusted`, `a_long_file_comes_in_parts`, plus the five Review Focus tests, `spam_and_trash_are_not_read` (one each), `a_refused_file_is_a_result_not_an_error`, `an_entry_of_a_zip_is_read_one_level_down`, `the_toolbox_that_may_only_look_has_eleven_tools` (rename of :496), `read_attachment_logs_nothing` (extend `debug_shows_lengths_and_none_of_the_words`). PDF and image reads need Task 3; until then use a CSV and a docx.
- [ ] **Step 2:** Run on the cloud Mac; expect failures.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** All agent tests pass, with the pins updated.
- [ ] **Step 5:** Commit `Agent: read_attachment`.

---

## Wave 2 (after wave 1 is merged together and green)

### Task 5: End to end, fixtures and the demo

**Files:** `crates/mock-servers/src/fixtures/conversations.rs` and `fixtures/assets.rs` (a Harborlight quote PDF of 3 pages, a docx contract, an xlsx price sheet, `invoice.zip` holding `invoice.exe`, one in Spam); `crates/exo/tests/integration/agent_attachments.rs` (new).

- [ ] **Step 1: Failing tests**, scripting the stand-in AI (`Script::call(...).answer(...)`, pattern at `tests/integration/agent.rs:793`): `asking_for_a_quote_reads_the_pdf_and_the_steps_line_names_it` (steps line `Read quote-HL-1187.pdf · 3 pages`), `a_zip_with_a_program_is_named_as_not_read`, `spam_mail_attachments_are_not_read_in_the_app`, `read_only_on_still_reads_attachments`, `the_notice_says_attachments_are_sent`, the same quote read on an Outlook account.
- [ ] **Step 2–4:** Run, implement fixture wiring, pass.
- [ ] **Step 5:** Throwaway screenshot test (as in 018) rendering the steps line and an answer in both themes; demo GIF from its frames; never committed.
- [ ] **Step 6:** Commit `Agent attachments: end to end tests and fixtures`.

## After the waves

- Whole-branch adversarial review on the most capable model, briefed with the CLAUDE.md quality bar plus: a file that escapes `judge`, sandbox gaps, text of a file reaching a log or disk, a refused file read through another path (entry, attached mail, rename), Spam/Trash bypass, ids accepted across runs.
- Fix rounds get the same treatment. Then app build, live run on Gireesh's Mac only on his word, PR with demo, task to `testing/`.
