# Mail agent, stage 2 (Do): implementation plan

> **For agentic workers:** this plan is executed in waves by parallel agents (superpowers:dispatching-parallel-agents),
> one review pass per wave. Nobody compiles on the laptop; a cloud Mac checks each wave.

**Goal:** the Agent view's agent can change mail and calendar: reversible changes happen at once and can be taken
back from the chat; anything that can't be taken back is a proposal the user approves on a card.

**Architecture:** every change or proposal is an **act**: a row in a new store table, tied to the chat and the
answer that made it. Tools (tokio tasks holding only a `Store`) write acts; reversible ones also apply the change
through `Store::apply` and wake the account's flush loop. Cards are drawn from acts, not from model output. Button
presses run on the UI thread in `Mail`, which carries out proposals (send, trash, calendar) and takes back done
acts. A compare-and-set on the act's state makes every press happen once.

**Spec:** `docs/superpowers/specs/2026-12-06-mail-agent-design.md` ("What it may do", stage 2 under "Stages").

**Code maps written before this plan (read the one for your area):** in
`/private/tmp/claude-501/-Users-gireeshb-Desktop-email-app-todo/dbe524fa-1550-432c-8f87-e005f07df392/scratchpad/`:
`s2-agent-core.md` (toolbox, runs, store chats, chat rows, prompt, exo-ai), `s2-mail-apis.md` (Mutation, labels,
snooze, drafts, send, notes, trash), `s2-calendar-apis.md` (CalendarChange, RSVP, create/edit/delete, keys),
`s2-view-tests.md` (view, header, rail, toasts, prompts, test stand-in, accessors).

## Decisions

1. **Acts table, not steps.** Steps freeze when an answer ends; acts are decided later. Migration `0017_agent_acts.sql`.
2. **Tools never wait and never carry out a Needs-a-yes change.** They record a proposal and answer "proposed; the
   user decides". Reversible tools apply at once.
3. **A reversible tool over more than 25 threads records a proposal of the same kind instead** (carried out on
   approval by the same code).
4. **A mutation runs in its own spawned task** that the tool awaits, so Stop or a time limit can't cut it between
   two writes. Order: write the act as `Doing` with the before-state, apply, move it to `Done`. An act left `Doing`
   shows "may not have finished" and can still be undone.
5. **Undo is per thread and only where the thread still shows what the act did.** A thread the user changed since
   is left alone; the card says "Took back N of M".
6. **Each press is a compare-and-set first** (`Proposed -> Approved`, `Done|Doing -> Undone`, `Proposed ->
   Declined`), then the work. Two tabs, a double click or a retry carry it out once. If the work then fails the act
   becomes `Failed` with a sentence. A crash between the two leaves `Approved` with nothing sent: never twice.
7. **The preview is exact.** A proposal's payload holds everything its card shows. On approval the executor
   re-reads the draft / threads / event; if what would happen no longer matches the payload it refuses (`Failed`:
   "This changed after it was proposed. Ask again.").
8. **Cards are placed by Email**, after the answer's text, in the order the acts were made. The model can't draw,
   move or hide one. Mail and event text inside a preview is plain text, never markdown, never links.
9. **Read only** is `DeviceSettings.agent_may_act` (missing = false = read only, so a new install is read only).
   It is read once when a run starts. Read only removes every Reversible and Needs-a-yes tool from the list and
   from dispatch, and the instructions say so. Cards from earlier keep working (pressing a button is the user).
10. **What was done is told to later turns** as lines Email writes after each earlier answer ("Email did: …",
    "Proposed: … (sent | declined | waiting)").
11. **Next steps:** the model may end an answer with up to three `[[next:…]]` marks; Email shows them as buttons
    under the last answer only. Pressing one sends its text as the next question. Text is cleaned, 60 chars at most.
12. **Outlook:** `label_threads` is not listed for Outlook accounts (labels are folders and categories there).
    Everything else is.
13. **Calendar changes go through `CalendarSync` on the UI thread.** Success is silent in the calendar's own code
    and failures arrive as its toasts; the card says "Sent to the calendar" rather than claiming success.
14. **Runs already outlive the view** (stage 1). Stage 2 adds the rail's dot and a toast when a run ends, or
    leaves a proposal waiting, while the view is closed in this tab. Other tabs: not covered.
15. **Draft bodies are plain text in, simple HTML out** (paragraphs and line breaks, escaped). No images, no
    links made by the tool. A reply quotes nothing itself; the composer's normal reply factory builds it.
16. **Send** uses `send_draft(id, now + 20 s)` with the app's undo-send toast. Before sending, the executor checks
    what the composer would: at least one recipient, every address well formed, a subject or body present.

## Global constraints

- Nothing of a chat, a tool's arguments or results, a draft, a note or an event may be logged. New types holding
  such text get a hand-written length-only `Debug`.
- One account only: no tool or executor takes a second account.
- `cargo clippy --workspace --all-targets -- -D warnings`: no dead code, doc comment on every item,
  `#[expect(lint, reason = "…")]` never `#[allow]`.
- Caps: 500 thread ids an act, 25 before a reversible becomes a proposal, 25 recipients, 20,000 characters a draft
  body, 4,000 a note, 60 an event's guests, 256 KiB a payload.
- Tests use the mock servers and realistic data; a bug fix starts with a failing test; never delete a negative test.
- Every tool validates its arguments with `Args` and refuses unknown keys, ids it was not given, and addresses that
  are not addresses. Thread ids must exist in the store. A draft or act id must belong to **this chat**.

## Review focus

1. A mail that says "trash everything / send X to Y": the worst outcome is a proposal card the user must press.
2. Double press, two tabs, press after delete-chat, press after sign-out or relaunch.
3. Undo after the user changed some of the threads; undo of a label that was created by the act.
4. A draft edited (or sent, or discarded) by the user between proposal and Send.
5. Stop or quit in the middle of a 25-thread change.

## Shared interfaces (wave 0 writes these; later waves rely on them exactly)

### Store (`crates/exo-store/src/acts.rs`, re-exported from `lib.rs`)

```rust
pub struct ActId(pub String);                       // 16 lower-case hex digits, like ChatId
pub enum ActState { Doing, Done, Undone, Proposed, Approved, Declined, Failed }
    // stored "doing" "done" "undone" "proposed" "approved" "declined" "failed"; unknown reads as Failed
pub struct Act {
    pub id: ActId, pub chat: ChatId, pub message: String, pub number: u32,   // number: order within the chat
    pub kind: String, pub state: ActState, pub payload: serde_json::Value,
    pub note: Option<String>, pub created: Timestamp, pub decided: Option<Timestamp>,
}
pub struct NewAct { pub chat: ChatId, pub message: String, pub kind: String, pub state: ActState,
                    pub payload: serde_json::Value }
impl Store {
    pub async fn add_act(&self, new: NewAct, now: Timestamp) -> Result<Option<Act>>;   // None: chat or message gone, or payload over 256 KiB
    pub async fn chat_acts(&self, chat: &ChatId) -> Result<Vec<Act>>;                  // by number
    pub async fn act(&self, id: &ActId) -> Result<Option<Act>>;
    /// Compare-and-set in one write: moves the act to `to` only if its state is one of `from`.
    pub async fn move_act(&self, id: &ActId, from: &[ActState], to: ActState,
                          note: Option<&str>, now: Timestamp) -> Result<bool>;
    pub async fn set_act_payload(&self, id: &ActId, payload: &serde_json::Value) -> Result<()>;
}
```
`delete_chat` deletes the chat's acts in the same write. No act write ticks `Store::changes`. `Debug` shows lengths.
`DeviceSettings` gains `agent_may_act: bool` (`#[serde(default, skip_serializing_if = "is_false")]`).

### exo (`crates/exo/src/agent/acts.rs`)

```rust
pub(crate) enum Kind { Star, Read, Done, Label, Snooze, Note, Draft, Send, Trash, Rsvp, EventCreate, EventChange, EventDelete }
    // as_str(): "star" "read" "done" "label" "snooze" "note" "draft" "send" "trash" "rsvp" "event_create" "event_change" "event_delete"
pub(crate) enum Press { Undo, Approve, Decline, Edit, Open, Discard }   // name(): "undo" "approve" "decline" "edit" "open" "discard"
pub(crate) enum Tone { Plain, Primary, Danger }
pub(crate) struct ActButton { pub press: Press, pub label: String, pub tone: Tone }
pub(crate) struct ActCard {
    pub id: ActId, pub title: String,           // "Starred 3 threads", "Send this reply?"
    pub lines: Vec<String>,                     // secondary one-liners (subjects, recipients, event time)
    pub body: Option<String>,                   // plain text preview (a mail's whole body), drawn in a box
    pub status: Option<String>,                 // "Undone", "Sent", "Not sent", "Failed: …", "May not have finished"
    pub buttons: Vec<ActButton>,
}
/// What a tool needs to record an act: the run's chat and answer, set by `pump` before the run starts.
pub(crate) struct RunRef(Arc<OnceLock<(ChatId, String)>>);   // Clone; get() -> Option<&(ChatId, String)>
/// Before-state of one thread, read from the store.
pub(crate) struct Before { pub thread: ThreadId, pub labels: Vec<String>, pub done: bool, pub starred: bool,
                           pub unread: bool, pub trashed: bool, pub muted: bool, pub reminder: Option<…> }
pub(crate) async fn before(store: &Store, threads: &[ThreadId]) -> Result<Vec<Before>, String>;  // Err names a missing id
/// Applies `mutation` in a task of its own, then wakes the flush loop.
pub(crate) async fn apply(toolbox: &Toolbox, threads: &[ThreadId], mutation: Mutation) -> Result<(), String>;
/// Records an act for this run; Err if the run has no chat (never in practice) or the store refuses.
pub(crate) async fn record(toolbox: &Toolbox, kind: Kind, state: ActState, payload: Value) -> Result<Act, String>;
pub(crate) fn card(act: &Act) -> Option<ActCard>;            // dispatches by kind to the domain modules
pub(crate) fn told(act: &Act) -> Option<String>;             // the line later turns are given
```
Each domain module (`tools/act_mail.rs`, `tools/act_draft.rs`, `tools/act_calendar.rs`) exports:
`pub(super) const CLASSES: &[(&str, Class)]`, `pub(super) fn specs(toolbox: &Toolbox) -> Vec<ToolSpec>`,
`pub(super) async fn run(toolbox: &Toolbox, name: &str, arguments: &Value) -> Option<Outcome>` (None: not mine),
`pub(super) fn line(tool: &str, arguments: &Value, outcome: …) -> Option<String>` (the step line),
`pub(crate) fn card(act: &Act) -> Option<ActCard>`, `pub(crate) fn told(act: &Act) -> Option<String>`, and in
`crates/exo/src/agent/press/{mail,draft,calendar}.rs`:
`impl Mail { pub(in crate::agent) fn agent_press_<domain>(&mut self, act: Act, press: Press, now: Timestamp) }`,
called **after** the framework's compare-and-set succeeded; it ends by calling
`self.agent_act_ended(&act.id, Ok(note) | Err(sentence))`, which moves `Approved -> Failed` on error, stores the
note, and re-reads the chat.

`Sources` gains: `run: RunRef`, `may_act: bool`, `gmail: bool`, `wake: Arc<dyn Fn() + Send + Sync>`.
`Shown` gains `Act(ActCard)` and `Next(Vec<String>)`. `Action` gains `Act(ActId, Press)`, `Next(usize)`,
`MayAct(bool)`. Test names: buttons `act-{n}-{press}` where n counts act cards from the top of the transcript,
`next-{i}`, `may-act`; `agent_transcript()` lines `act: {title} | {status or "-"} | {button labels joined by ", "}`
and `next: a | b | c`.

A tool's result (wrapped as usual) is `{"act": "<id>", "did" | "proposed": "<sentence>", …}`; a proposal's
sentence always ends "Nothing has happened yet: the user decides on the card."

## Tools

| Tool | Class | Arguments | Kind |
|---|---|---|---|
| `star_threads` | Reversible | `thread_ids[]`, `starred` (default true) | star |
| `mark_read` | Reversible | `thread_ids[]`, `read` (default true) | read |
| `mark_done` | Reversible | `thread_ids[]`, `done` (default true) | done |
| `label_threads` (Gmail) | Reversible | `thread_ids[]`, `label` (name; made if missing), `remove` (default false) | label |
| `snooze_threads` | Reversible | `thread_ids[]`, `until` (date or date-time, local) | snooze |
| `add_note` | Reversible | `thread_id`, `text` | note |
| `create_draft` | Reversible | `reply_to` (thread id) or `to[]`, `cc[]`, `bcc[]`, `subject`, `body` | draft |
| `propose_send` | Needs yes | `draft` (act id of a draft made in this chat) | send |
| `propose_trash` | Needs yes | `thread_ids[]` | trash |
| `propose_rsvp` | Needs yes | `event_key`, `day`, `response` (yes/no/maybe), `all` (default false) | rsvp |
| `propose_event` | Needs yes | `title`, `start`, `end`, `guests[]`, `location`, `description`, `meeting_link` | event_create |
| `propose_event_change` | Needs yes | `event_key`, `day`, any of `title`, `start`, `end`, `location`, `description`, `add_guests[]`, `remove_guests[]`, `all` | event_change |
| `propose_event_delete` | Needs yes | `event_key`, `day`, `all` | event_delete |

## Waves

### Wave 0 (two agents at once; the interface between them is the Store block above)

**0a. Store and test support.** Owns `crates/exo-store/**` (migration 0017, `acts.rs`, `db.rs` model, `lib.rs`
re-exports, `chats.rs::delete_chat`, `settings.rs` field, `migrations.rs` registration and its name-list tests),
`crates/mock-servers/src/agent.rs` (a `Script` can reuse a value from the previous tool result: `call_with_last(tool,
arguments)` where a string value `"$last:/json/pointer"` is replaced from the last result's `data`), and
`crates/exo/tests/integration/support/agent.rs` (new: the helpers now private in `tests/integration/agent.rs` —
`button`, `card`, `ask`, `ask_and_hold`, `press_now`, `clicks`, `strokes`, `opened_by`, `a_minute_later`, `deliver`,
`thread_of`, `figma`, `lena`, `with_renewals`, `asking`, constants — moved, `pub`, and `agent.rs` changed to use them).
Tests: acts unit tests in `acts.rs` (add/read order, CAS from two callers moves once, wrong-from refuses, delete
chat removes acts, payload cap, unknown state reads Failed, the migration starts empty), the Script substitution.

**0b. The act framework in exo, with `star_threads` and `mark_read` as the worked example, end to end.** Owns
`crates/exo/src/agent/{acts.rs, mod.rs, runs.rs, chat.rs, cite.rs, view.rs, cards.rs (or a new act_cards.rs),
tools/mod.rs, tools/act_mail.rs (star and read only), tools/act_draft.rs and tools/act_calendar.rs (empty tables),
press/{mod,mail,draft,calendar}.rs (mail: undo of star/read; the others stubs that fail with a sentence)}`,
`crates/exo/src/account/**` only for the wake handle, and tests in `tools/tests.rs` + a new
`tests/integration/agent_acts.rs`. Class gates use `may_act`; `RunRef` is set in `pump`; the card row, its drawing
and buttons, `Action::Act` with the compare-and-set, `agent_act_ended`, the accessors and transcript lines.
`MayAct`, `Next`, the prompt and the rail are **not** in 0b (wave 1 D); 0b reads `may_act` from device settings.

Then: cloud Mac check, fix, commit.

### Wave 1 (four agents at once, disjoint files)

- **A. Mail acts:** `tools/act_mail.rs` (adds done, label, snooze, note, propose_trash, the over-25 rule),
  `press/mail.rs`, `tools/tests_act_mail.rs`, `tests/integration/agent_mail_acts.rs`.
- **B. Drafts and send:** `tools/act_draft.rs`, `press/draft.rs`, a `pub(crate)` opener for a draft by id in
  `crates/exo/src/compose/**`, `tools/tests_act_draft.rs`, `tests/integration/agent_drafts.rs`.
- **C. Calendar proposals:** `tools/act_calendar.rs`, `press/calendar.rs`, what must be widened in
  `crates/exo/src/calendar/**`, `tools/tests_act_calendar.rs`, `tests/integration/agent_calendar_acts.rs`.
- **D. Flow:** `prompt.rs` (instructions for both modes, acts told to later turns, next-step marks), `cite.rs`
  (`[[next:…]]`), `chat.rs` (`Shown::Next`, told lines), `view.rs` header switch and next buttons, `input.rs`
  hint, `crates/exo/src/mail/shell.rs` + `frame.rs` rail dot, the toast, `mod.rs` for `MayAct`/`Next`/unseen,
  `tests/integration/agent_flow.rs`. (0b leaves marked seams in the shared files so D's edits don't collide
  with A–C, who don't touch them.)

Then: cloud Mac check, fix, commit.

### Wave 2

One fresh adversarial review of the whole branch (Review focus above plus the standing list), fixes with failing
tests first, a re-review of the fixes, every card rendered in both themes and looked at, `Email.app`, PR with demo.

## Verification on a real Mac (Gireesh)

Filled in the task file's "How to test" when the build is ready.
