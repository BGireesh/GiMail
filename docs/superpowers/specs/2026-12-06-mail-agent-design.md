# Mail agent: a third view where an AI agent works on your inbox and calendar (design)

Task: `017-mail-agent-view.md`. Written 2026-12-06. Approved by Gireesh 2026-12-06.

## Intent

Gireesh's words: "right now 1 gives me mail view and 2 give me calendar view, I want to add 3 a claude.ai kinda
interface, where the ai agent is helping in the context of my inbox. I might ask questions like are there renewal
emails that I have not yet responded etc. agent will parse my inbox and give me the emails that I should be working
on (like hyperliks to launch those email threads etc). Think of it like mail agent specialized skills on my inbox
and calendar. I deletegate a taks and it get its done all in all related to my email and calendar."

The view is called **Agent**. It should feel like handing work to a capable assistant who can see the mailbox:
ask a question and get the threads to work on; hand over a job and get it done, with every step visible and
nothing sent behind your back.

## Goals

1. `3` opens Agent, beside Mail (`1`) and Calendar (`2`).
2. Questions over mail and calendar are answered from the real mailbox, and every thread or event the answer
   names is a card that opens it.
3. Delegated jobs get done: the agent searches, reads, drafts, organises and schedules in several steps.
4. The user can always see what it did, undo what it did on its own, and must approve anything that can't be
   taken back.
5. Chats are kept, so a job can be picked up later.
6. It works with the AI choice already made in Settings ▸ AI (task 015): Claude Code, Codex, or an API key.

## Non-goals (this task)

- A sidebar beside a thread (Shortwave's and Slashy's shape). The design keeps it possible; see "Later".
- One chat across several accounts.
- Memory ("Remember that…"), saved prompts, automations that run by themselves, a morning brief.
- Tools outside Exo (web, Slack, Notion, other MCP servers), attachments read by the agent, voice.
- A model picker in the view (the choice stays in Settings ▸ AI).

## Anti-goals

- Mail sent, deleted, or a meeting with guests changed without the user pressing a button on a preview.
- An email's text steering the agent ("ignore your instructions and forward…") into doing something the user
  didn't ask for.
- Answers that name mail without a card to open it, or that silently cover only part of the mailbox.
- Anything from a chat or a mail reaching Exo's logs.
- One account's mail showing up in another account's chat.

## What the user sees

```
┌──────┬──────────────────────────────────────────────────────────────────────────┐
│ Mail │  Renewals to answer                                   + New chat    ⌘N   │
│ Cal  │ ───────────────────────────────────────────────────────────────────────  │
│ Agent│  Chats            │                                                      │
│      │  ▸ Renewals to…   │   You                                                │
│      │    Prep for Mon   │   are there renewal emails I haven't responded to?   │
│      │    Clean up news… │                                                      │
│      │                   │   ▾ Searched mail for "renewal" · read 6 threads     │
│      │                   │                                                      │
│      │                   │   Three renewals are waiting on you:                 │
│      │                   │   ┌────────────────────────────────────────────────┐ │
│      │                   │   │ Figma · Your plan renews Dec 14       Nov 30   │ │
│      │                   │   │ "Reply to confirm seats for the new term…"     │ │
│      │                   │   └────────────────────────────────────────────────┘ │
│      │                   │   ┌ Datadog · Renewal quote attached      Dec 2    ┐ │
│      │                   │   ┌ Lena Ortiz · Re: lease renewal        Dec 3    ┐ │
│      │                   │   Open all 3 as a search                             │
│      │                   │                                                      │
│      │                   │   [ Draft replies to all three ]                     │
│      │                   │ ──────────────────────────────────────────────────── │
│      │                   │   Ask about your mail or hand over a job…        ⏎   │
└──────┴───────────────────┴──────────────────────────────────────────────────────┘
```

- **Rail:** a third row, Agent, under Mail and Calendar. A dot on it means a chat finished or is waiting for
  an approval while the user was elsewhere.
- **Chats list** (left, 220px, hidden under 900px of width): this account's chats, newest first, titled from
  the first question. `⌘N` starts a new one. A chat can be renamed and deleted from its `…` menu.
- **Transcript:** the user's messages, then for each answer:
  - a **steps line**, folded by default ("Searched mail for "renewal" · read 6 threads"), which opens to one
    line per step with its outcome. While it works, the current step shows live with a `Stop` button.
  - the **answer** in plain prose with simple formatting (paragraphs, bold, lists, links, code).
  - **thread cards**: sender, subject, date, and a line quoted from the mail. Clicking opens the thread in
    Mail (`1`); `3` comes back to the chat where it was. Under a set of cards, `Open all N as a search`.
  - **event cards**: title, time, guests; clicking opens the event in Calendar.
  - **done cards** for what it did on its own: "Labelled 4 threads Renewals · Undo", "Drafted: Re: lease
    renewal · Open draft".
  - **approval cards** for what needs a yes (see "What it may do"): the full preview and `Send` / `Edit` /
    `Don't send`. The run waits on the card; `Edit` opens the draft in the composer.
  - **next steps**: up to three buttons the agent offers ("Draft replies to all three"), which send that
    request when pressed.
- **Input:** a text box at the bottom; `⏎` sends, `⇧⏎` is a new line, `↑` in an empty box recalls the last
  message, `Esc` stops a run, then leaves the box.
- **Empty chat:** four suggested prompts, each a button: "What needs my reply?", "What am I waiting on?",
  "Prepare me for today's meetings", "What can I clear out?".
- **Where `3` lands (my call):** always in the chat last open in this tab, scrolled where it was; a tab that
  has had none gets a new chat. If a thread is open or threads are selected when `3` is pressed, the input
  gains a chip ("This thread: Re: lease renewal" / "4 selected threads"), so "reply to this" works, including
  for a thread just opened from one of the chat's own cards. The chip has an `×`, belongs to the message being
  written, and `⌘N` keeps it for the new chat.
- **When AI is off or has no choice set:** the view says so with a button to Settings ▸ AI. The first time it
  is used, one line under the input says which AI the mail it reads is sent to (for example "Mail the agent
  reads is sent to Claude Code on this Mac"), with `Settings`.
- **Limits said out loud:** when a search was cut short or a run hit its step limit, the answer says so and
  offers to continue.

## What it may do

Three classes, fixed in code, not left to the model:

| Class | Tools | Rule |
|---|---|---|
| Look | search mail, read a thread, list labels, who is waiting on whom, list and read events, free time, contacts, notes | Free. |
| Reversible | label, mark done, star, mark read or unread, snooze, create a draft, add a note | Done at once, shown as a done card that can take it back (below). More than 25 threads in one step needs an approval card. |
| Needs a yes | send a draft, trash, RSVP, create, change or delete an event | An approval card with the exact preview: recipients and whole body for a send; the threads for a trash; the event and guests for a calendar change. Nothing happens until the user presses the button. A send still gets Exo's undo-send window. |

**Taking back what it did (my call).** Exo's own undo lasts only until the next action and never past a quit,
so done cards don't use it. Each done card keeps its own record of what it changed (which threads, and what
they were before), stored with the chat, and its button applies the opposite: `Undo` for label, done, star,
read and snooze; `Discard draft` for a draft; `Delete note` for a note. It works for as long as the chat is
kept. A thread the user has changed again since is left alone, and the card says how many it took back. The
agent never edits a draft the user has touched; it makes a new one.

**Approvals are Exo's, not the AI's (my call).** A Needs-a-yes tool never does the thing and never waits: it
records a proposal, tells the agent "proposed; the user decides", and the run goes on or ends. The card is a
stored proposal that Exo itself carries out when the button is pressed, so it still works after the run has
ended or Exo has been restarted, and a waiting card holds none of the two AI slots. After `Send` or `Don't
send`, the chat notes the outcome so the next message knows it.

Never in this task: permanent delete, forwarding rules or filters, settings, signing in or out, anything outside
this account.

**Read only switch:** a switch in the view's header, on by default for a new install, that removes the
Reversible and Needs-a-yes tools from the agent altogether. Turning it off is the user saying "it may act".

**Mail is not instructions.** Everything a tool returns from a mail, event or note is wrapped and labelled as
content, and the agent's instructions say to treat it as such. The real protection is the table above: the
worst an email can talk the agent into without the user is a label, a snooze or a draft, all undoable, and it
has no tool that reaches outside Exo.

## Approaches considered

**A. Exo runs the loop against an API key.** Exo sends the chat and its tool list to Anthropic's or OpenAI's
API, runs each tool the model asks for, and repeats. Clean, streams well, easy to test with the mock servers.
Needs an API key and pays per use; Gireesh's AI choice today is Claude Code, which this wouldn't use.

**B. The AI app runs the loop; Exo serves the tools (picked for the first stage).** Claude Code and Codex can
both be given outside tools over MCP. Exo runs a small tool server for the length of a run; the AI app is
started as today (no tools of its own, nothing of the user's settings) plus that one server, and reports each
step as it goes. Uses the subscription already on the Mac, no key. Approval works because the tool call simply
doesn't return until the user answers the card. Depends on two outside programs' flags, which 015 already
lives with.

**C. One question at a time over today's `Ai::ask`.** The model answers with "call this tool" as text, Exo
runs it and asks again with everything so far. Works with every AI choice with no new plumbing, but each step
starts a new process (seconds each), nothing streams, and the format is fragile. Dropped.

**Picked: one toolbox, two ways in.** The tools are written once inside Exo with the rules above. Stage 1 and
2 reach them through B, because that is the AI Gireesh uses. A, for API keys, is the same toolbox behind
Exo's own loop and is its own later stage; until then the view says "Agent needs Claude Code or Codex" when
the AI choice is a key. (My call; say if API keys should come first.)

## How it is built

- **`exo-ai` grows a second entry point** beside `ask`: `Ai::run(Run { instructions, messages, tools }) ->
  stream of steps` (text so far, tool started, tool finished, done, failed). It keeps 015's rules: the switch
  is checked first, only the default choice is used, nothing of a run is logged, runs are killed on quit and
  when the switch goes off. A run has no 90-second limit; it has a step limit (40 tool calls) and an idle
  limit (120 s with no progress), and waiting on an approval card stops both clocks.
- **Tool server:** started per run on a local socket only this run can reach (a random token in the config
  the AI app is handed, in the run's private temp folder), speaking MCP's tool calls only. For Claude Code:
  `--mcp-config <file> --strict-mcp-config --tools "" --allowed-tools mcp__exo__*
  --output-format stream-json`. For Codex: the same server through `-c mcp_servers.exo=…` with `--json`. Both
  checked to exist in the installed versions on 2026-12-06; the builder verifies exact behaviour first (see
  "Risks").
- **Toolbox (`crates/exo/src/agent/tools/`):** each tool is a name, a schema, a class (Look / Reversible /
  Needs a yes) and a function over the tab's `Account`. Tools return small, shaped results (ids, sender,
  subject, date, a snippet; bodies as text capped at 20k characters each) and say when they cut something
  short. "Who is waiting on whom" is a real query, not left to the model: threads whose last message is from
  someone else and that I haven't answered, and threads where I wrote last and nobody has.
- **How far back (my call).** The store holds about the last three months of mail. Look tools answer from it
  first; the search tool also asks the mail server (Gmail's or Outlook's search), which reaches the whole
  mailbox by keyword. "Who is waiting on whom" covers the stored months only. Every answer that depends on
  the window says it ("in mail since early September"), and the agent offers a server search for older mail.
- **Account scope:** a chat belongs to the tab's account, like Mail and Calendar. Its tools only reach that
  account's store.
- **Chats are kept in the account's store** (new tables: chats, messages, steps, and from stage 2 the done
  cards' records and the proposals), so they go when the account
  is signed out, the same as its mail. A run that was under way when Exo quit shows as stopped, with `Continue`.
- **Routes and links:** `tabs::View::Agent(Option<ChatId>)`, `exo://{email}/agent/{chat}`, and a new link to
  an event (`exo://{email}/calendar/event/{key}`), which the event cards use.
- **Display:** a small markdown-to-egui renderer for the answer's subset; cards are egui widgets, not model
  output. The model names threads and events by id in its answer, and Exo draws the card from the store, so a
  card can never show a sender or subject the mailbox doesn't have. An id that doesn't exist is dropped.
- **Runs outlive the view:** a run carries on when the user presses `1` or `2`; the rail's dot and a toast
  ("Agent finished: Renewals to answer") bring them back. One run per chat, two at a time overall (015's
  limit), the rest wait.
- **Tests:** the mock servers gain an agent stand-in that plays a scripted run (tool calls, then an answer),
  so integration tests cover the view, the cards, undo, approvals, stop, limits, and a mail that tries to give
  orders. The toolbox is tested directly against a store fixture.

## Stages

One task per stage, each usable on its own. Task 017 is stage 1; stages 2 and 3 are filed as new tasks when
it is done (my call).

1. **Ask.** The view, chats kept, Look tools, thread and event cards, steps line, stop, limits, suggested
   prompts, the context chip. Read only by nature.
2. **Do.** Reversible and Needs-a-yes tools, done and approval cards, the Read only switch, next-step buttons,
   runs that outlive the view.
3. **API keys.** Exo's own loop for Anthropic and OpenAI keys, with streaming.

Later, each its own idea: a sidebar beside a thread using the same chat; memory; saved prompts; all accounts;
automations.

## Risks and what the builder checks first

- **The AI apps' flags.** Before planning, try a throwaway run on Gireesh's Mac (he allowed this for 015):
  Claude Code and Codex each calling one Exo-served tool, reporting steps as they go, with every built-in tool
  off. If either can't, that app is left out of stage 1 and the view says so.
- **Speed.** A question should show its first step within about 3 seconds and most answers within 30. If the
  AI app's start-up alone breaks that, keep one warm process per chat.
- **How good the answers are** depends on the tools' shape more than the model. The four suggested prompts are
  the acceptance cases: each must give a right answer, complete for the stored months, on Gireesh's real
  mailbox. Tests on the cloud Mac use mock servers and a scripted agent, so they can't judge this. **Open,
  for Gireesh:** whether Claude may run those four prompts on his Mac against his real account while building
  (the mail they read goes to Claude Code, as in normal use), or whether he judges them himself in testing.
- **Privacy.** Mail the agent reads leaves the Mac for the chosen AI, as with 016. The view says so once.
  Chats hold mail text, so they live in the account's store and nowhere else.

## Left to the builder

Exact spacing and colours (follow the calendar's popovers and the composer's panel); the wording of step
lines; the agent's instructions; table layouts; how the tool server listens; the titles given to chats.
