//! The run controller: one task per run, which writes each step to the store and posts it
//! to the page.
//!
//! Sending a question ([`Mail::agent_ask`]) starts a task on the account's runtime. The task
//! puts the question and an answer that is [`ChatState::Running`] in the account's store,
//! starts the run ([`exo_ai::Ai::run`]) with this account's toolbox and no other, and then
//! writes each step as it comes and posts it to the page ([`Posted`]), which keeps what the run
//! has said and done so far ([`Live`]) beside its handle ([`Running`]).
//!
//! Dropping a run's handle ends its task, which drops the run's steps and so kills its program,
//! and writes the answer as stopped with the text it had. That is how `Stop`, deleting a chat
//! and closing the tab all end a run. Showing another chat or closing the view leaves it going.
//!
//! Nothing of a question, an answer, a step or a mail is ever logged from here.

use std::{collections::HashMap, sync::Arc};

use exo_ai::agent::{Limits, Message, Role, Run, Step};
use exo_store::{
    ChatId, ChatMessage, ChatRole, ChatState, ChatStep, NewChatMessage, StepOutcome, Store,
    ThreadId,
};
use tokio::{runtime::Handle, task::AbortHandle};

use super::{
    chat::{self, Card},
    cite::Cite,
    gate, prompt,
    tools::{Sources, Stored, Toolbox},
};
use crate::{Clock, Mail};

/// How many requests the AI settings run at once. A question sent while this many of the page's
/// own runs are going says it is waiting for a place until it starts.
const PLACES: usize = 2;

/// What `Continue` sends.
pub(crate) const CONTINUE: &str = "Continue";

/// A run as the page has it while it goes: what it was asked, and what it has said and done so
/// far. It is newer than what the store has, which the task writes first.
pub(crate) struct Live {
    /// The id of the answer's message in the store. `None` until the question is in the store.
    pub message: Option<String>,
    /// What was asked.
    pub question: String,
    /// What the question was sent with, like `This thread: Re: lease renewal`.
    pub chip: Option<String>,
    /// The answer's text so far.
    pub text: String,
    /// The tool calls so far, numbered as the run numbers them.
    pub steps: Vec<ChatStep>,
    /// Whether the run is waiting for another AI request to end before it starts.
    pub waiting_for_place: bool,
}

/// Shows how far the run has got and how long its texts are, and none of the chat's words.
impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live")
            .field("message", &self.message.is_some())
            .field("question", &self.question.chars().count())
            .field("chip", &self.chip.is_some())
            .field("text", &self.text.chars().count())
            .field("steps", &self.steps.len())
            .field("waiting_for_place", &self.waiting_for_place)
            .finish()
    }
}

impl Live {
    /// Takes in a step the run's task has written to the store.
    fn take(&mut self, step: Step) {
        match step {
            Step::Started(_) => self.waiting_for_place = false,
            Step::Text(text) => self.text = text,
            Step::ToolStarted {
                id,
                name,
                arguments,
            } => self.steps.push(ChatStep {
                number: step_number(id),
                tool: name,
                arguments,
                outcome: None,
            }),
            Step::ToolFinished {
                id,
                ok,
                summary,
                cut_short,
            } => {
                let number = step_number(id);
                if let Some(step) = self.steps.iter_mut().find(|step| step.number == number) {
                    step.outcome = Some(StepOutcome {
                        ok,
                        summary,
                        cut_short,
                    });
                }
            }
            // The task posts how a run ended as `Posted::Ended`.
            Step::Done(_) | Step::Failed(_) => {}
        }
    }
}

/// A run's number for a tool call, as a step's number.
fn step_number(id: u64) -> u32 {
    u32::try_from(id).unwrap_or(u32::MAX)
}

/// A run's task, ended when this is dropped. Ending it kills the run's program.
struct Task(AbortHandle);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// One run the page has going. Dropping it stops the run.
pub(crate) struct Running {
    /// The chat it is in. `None` while its task is still making a new chat for it.
    chat: Option<ChatId>,
    /// What it has said and done so far.
    live: Live,
    /// Whether `Stop` was asked for before the question was in the store. The run is stopped as
    /// soon as it is.
    stopping: bool,
    /// Its task.
    _task: Task,
}

/// What a run's task tells the page, in order.
enum Posted {
    /// The question and the answer to be are in the store.
    Began {
        /// The chat they are in, which is new when the question was sent without one.
        chat: ChatId,
        /// The question, as stored.
        user: Box<ChatMessage>,
        /// The answer, running and empty.
        assistant: Box<ChatMessage>,
    },
    /// The run did this, and the store has it.
    Step(Step),
    /// The run ended, and the store has how.
    Ended {
        /// How it ended.
        state: ChatState,
        /// The answer, or what there was of one.
        text: String,
        /// Why it failed, when it did.
        note: Option<String>,
    },
    /// The run never began: the chat is gone, or the store couldn't be written.
    Gone,
}

/// What a run is started with.
struct Asked {
    /// The chat the question is asked in. `None` makes a new one, titled from the question.
    chat: Option<ChatId>,
    /// The question, already cut.
    question: String,
    /// The threads the user was looking at, each an id and its subject.
    threads: Vec<(String, String)>,
    /// The account's store.
    store: Store,
    /// The AI settings the run goes through.
    ai: exo_ai::Ai,
    /// The account's tools.
    tools: Toolbox,
    /// The account's address.
    me: String,
    /// The time.
    clock: Clock,
}

/// Starts the task of one run on `runtime`. `post` is called with everything the page should
/// know, in order, each after the store has it.
fn start(asked: Asked, runtime: &Handle, post: impl Fn(Posted) + Send + 'static) -> Task {
    let on = runtime.clone();
    Task(runtime.spawn(pump(asked, on, post)).abort_handle())
}

/// Writes the answer as stopped when a run's task ends before the run does: on `Stop`, when the
/// chat is deleted and when the page goes away. The store keeps the first ending it is given,
/// so this never replaces an answer that ended on its own.
struct Ending {
    /// The account's store.
    store: Store,
    /// The answer's message.
    message: String,
    /// The answer's text so far.
    text: String,
    /// The time.
    clock: Clock,
    /// Where the write runs once the task is gone.
    runtime: Handle,
    /// Whether the run ended on its own and the store has that.
    ended: bool,
}

impl Drop for Ending {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        let store = self.store.clone();
        let (message, text) = (
            std::mem::take(&mut self.message),
            std::mem::take(&mut self.text),
        );
        let now = self.clock.now().timestamp();
        self.runtime.spawn(async move {
            let wrote = store
                .finish_chat_message(&message, ChatState::Stopped, &text, None, now)
                .await;
            if let Err(error) = wrote {
                log::warn!("agent: writing that a run was stopped: {error}");
            }
        });
    }
}

/// One run, from the question going into the store to the answer's ending.
async fn pump(asked: Asked, runtime: Handle, post: impl Fn(Posted) + Send + 'static) {
    let Asked {
        chat,
        question,
        threads,
        store,
        ai,
        tools,
        me,
        clock,
    } = asked;
    let Some((chat, user, assistant)) = begin(&store, chat, &question, &threads, &clock).await
    else {
        post(Posted::Gone);
        return;
    };
    let mut ending = Ending {
        store: store.clone(),
        message: assistant.id.clone(),
        text: String::new(),
        clock: clock.clone(),
        runtime,
        ended: false,
    };
    let (message, asked_at) = (assistant.id.clone(), user.number);
    post(Posted::Began {
        chat: chat.clone(),
        user: Box::new(user),
        assistant: Box::new(assistant),
    });
    // The user has now sent mail's words to this tool, and was told so before sending.
    if let Some(choice) = ai.default()
        && let Err(error) = store.set_agent_notice(choice.word()).await
    {
        log::warn!("agent: remembering the notice: {error}");
    }
    let mut messages = match store.chat_messages(&chat).await {
        Ok(Some(messages)) => chat::turns(&messages, asked_at),
        // Deleted since. The answer's message went with it, so there is nothing to end.
        Ok(None) => {
            post(Posted::Gone);
            return;
        }
        Err(error) => {
            log::warn!("agent: reading the chat so far: {error}");
            Vec::new()
        }
    };
    messages.push(Message {
        role: Role::User,
        text: question,
    });
    let now = clock.now();
    let covers_since = match tools.stored().await {
        Some(Stored::Since(since)) => Some(since.to_zoned(now.time_zone().clone()).date()),
        Some(Stored::All | Stored::Nothing) | None => None,
    };
    let mut steps = ai.run(Run {
        instructions: prompt::INSTRUCTIONS.to_owned(),
        context: prompt::context(&me, &now, covers_since, &threads),
        messages,
        tools: Arc::new(tools),
        limits: Limits::default(),
    });
    // The store's number for each tool call the run has numbered.
    let mut numbers: HashMap<u64, u32> = HashMap::new();
    let (state, text, note) = loop {
        let Some(step) = steps.next().await else {
            // A run always ends with a step that says how. This is for one that didn't.
            break (ChatState::Failed, ending.text.clone(), None);
        };
        match &step {
            Step::Started(_) => {}
            Step::Text(text) => {
                ending.text.clone_from(text);
                if let Err(error) = store.set_chat_text(&message, text).await {
                    log::warn!("agent: writing an answer's text: {error}");
                }
            }
            Step::ToolStarted {
                id,
                name,
                arguments,
            } => match store.start_chat_step(&message, name, arguments).await {
                Ok(Some(number)) => {
                    numbers.insert(*id, number);
                }
                Ok(None) => {}
                Err(error) => log::warn!("agent: writing a step: {error}"),
            },
            Step::ToolFinished {
                id,
                ok,
                summary,
                cut_short,
            } => {
                if let Some(number) = numbers.get(id) {
                    let outcome = StepOutcome {
                        ok: *ok,
                        summary: summary.clone(),
                        cut_short: *cut_short,
                    };
                    if let Err(error) = store.finish_chat_step(&message, *number, outcome).await {
                        log::warn!("agent: writing a step's end: {error}");
                    }
                }
            }
            Step::Done(done) => {
                let state = if done.hit_step_limit {
                    ChatState::StepLimit
                } else {
                    ChatState::Done
                };
                break (state, done.text.clone(), None);
            }
            Step::Failed(error) => {
                break (
                    ChatState::Failed,
                    ending.text.clone(),
                    Some(error.to_string()),
                );
            }
        }
        post(Posted::Step(step));
    };
    let ended_at = clock.now().timestamp();
    let wrote = store
        .finish_chat_message(&message, state, &text, note.as_deref(), ended_at)
        .await;
    if let Err(error) = wrote {
        log::warn!("agent: writing an answer's end: {error}");
    }
    ending.ended = true;
    post(Posted::Ended { state, text, note });
}

/// Puts the question and a running, empty answer in the store, in a new chat titled from the
/// question when `chat` is `None`. Returns the chat and the two messages, or `None` when the
/// chat is gone or the store couldn't be written.
async fn begin(
    store: &Store,
    chat: Option<ChatId>,
    question: &str,
    threads: &[(String, String)],
    clock: &Clock,
) -> Option<(ChatId, ChatMessage, ChatMessage)> {
    let now = clock.now().timestamp();
    let chat = match chat {
        Some(chat) => chat,
        None => match store.create_chat(&chat::title_of(question), now).await {
            Ok(chat) => chat.id,
            Err(error) => {
                log::warn!("agent: making a chat: {error}");
                return None;
            }
        },
    };
    let asked = NewChatMessage {
        role: ChatRole::User,
        text: question.to_owned(),
        context: threads
            .iter()
            .map(|(id, _)| ThreadId::new(id.as_str()))
            .collect(),
        state: ChatState::Done,
    };
    let answer = NewChatMessage {
        role: ChatRole::Assistant,
        text: String::new(),
        context: Vec::new(),
        state: ChatState::Running,
    };
    let mut added = Vec::new();
    for new in [asked, answer] {
        match store.add_chat_message(&chat, new, now).await {
            Ok(Some(message)) => added.push(message),
            Ok(None) => return None,
            Err(error) => {
                log::warn!("agent: writing a question: {error}");
                return None;
            }
        }
    }
    let assistant = added.pop()?;
    let user = added.pop()?;
    Some((chat, user, assistant))
}

impl Mail {
    /// Sends `typed` as a question in the chat that shows, with `threads` as what the user was
    /// looking at (each an id and its subject). Returns whether it was sent. It isn't while the
    /// agent can't run, while this chat has an answer under way, or when nothing was typed.
    ///
    /// The run reads this tab's account and no other: its tools are built here over this
    /// account's store.
    pub(crate) fn agent_ask(&mut self, typed: &str, threads: Vec<(String, String)>) -> bool {
        if gate::gate(self.ai.as_ref()).is_some() || self.agent_busy() {
            return false;
        }
        let Some(ai) = self.ai.clone() else {
            return false;
        };
        let Some(question) = chat::question(typed) else {
            return false;
        };
        let number = self.agent.next_run;
        self.agent.next_run += 1;
        let store = self.account.loader().store;
        let tools = Toolbox::new(self.agent_sources(store.clone()));
        let live = Live {
            message: None,
            question: question.clone(),
            chip: chat::chip_label(&threads),
            text: String::new(),
            steps: Vec::new(),
            waiting_for_place: self.agent.runs.len() >= PLACES,
        };
        // The user is told what the mail is sent to before the first question, and by sending
        // has read it.
        if let Some(choice) = ai.default() {
            self.agent.notice = Some(Some(choice.word().to_owned()));
        }
        let chat = self.agent.chat.clone();
        let ui = self.ui_sender();
        let task = start(
            Asked {
                chat: chat.clone(),
                question,
                threads,
                store,
                ai,
                tools,
                me: self.account.email().to_owned(),
                clock: self.clock.clone(),
            },
            self.account.runtime().handle(),
            move |posted| ui.send(move |mail| mail.agent_posted(number, posted)),
        );
        if chat.is_none() {
            self.agent.new_run = Some(number);
        }
        self.agent.runs.insert(
            number,
            Running {
                chat,
                live,
                stopping: false,
                _task: task,
            },
        );
        true
    }

    /// What this account's tools read from: its store, its address, the page's zone and clock,
    /// the calendars the user has shown, and whether the mail server can be reached.
    fn agent_sources(&self, store: Store) -> Sources {
        let clock = self.clock.clone();
        let calendars = self
            .account
            .settings()
            .calendars_where(|calendar| calendar.show);
        let connection = store.connection();
        Sources {
            store,
            me: self.account.email().to_owned(),
            zone: self.now.time_zone().clone(),
            now: Arc::new(move || clock.now().timestamp()),
            calendars: Arc::new(move || calendars.clone()),
            online: Arc::new(move || connection.borrow().is_online()),
        }
    }

    /// Whether the chat that shows has an answer under way: this page's own run, or one the
    /// store says is running, which is this account's other tab's.
    fn agent_busy(&self) -> bool {
        self.agent_live().is_some()
            || self.agent_messages().last().is_some_and(|last| {
                last.role == ChatRole::Assistant && last.state == ChatState::Running
            })
    }

    /// The number of this page's run in the chat that shows, if it has one there.
    fn agent_shown_run(&self) -> Option<u64> {
        match &self.agent.chat {
            Some(chat) => self
                .agent
                .runs
                .iter()
                .find(|(_, run)| run.chat.as_ref() == Some(chat))
                .map(|(number, _)| *number),
            None => self
                .agent
                .new_run
                .filter(|number| self.agent.runs.contains_key(number)),
        }
    }

    /// This page's run in the chat that shows, if it has one there.
    pub(crate) fn agent_live(&self) -> Option<&Live> {
        let number = self.agent_shown_run()?;
        self.agent.runs.get(&number).map(|run| &run.live)
    }

    /// Stops the run in the chat that shows: its program is killed and its answer keeps the text
    /// it had, as stopped.
    pub(crate) fn agent_stop(&mut self) {
        if let Some(number) = self.agent_shown_run() {
            self.agent_stop_run(number);
        }
    }

    /// Stops run `number`. One whose question isn't in the store yet is stopped as soon as it
    /// is, so that the store never keeps an answer as running that nothing is working on.
    fn agent_stop_run(&mut self, number: u64) {
        let Some(run) = self.agent.runs.get_mut(&number) else {
            return;
        };
        if run.live.message.is_none() {
            run.stopping = true;
            return;
        }
        let Some(run) = self.agent.runs.remove(&number) else {
            return;
        };
        // Dropping the rest of it ends its task, which writes the answer as stopped.
        let Running { chat, live, .. } = run;
        let text = live.text.clone();
        self.agent_settle(chat.as_ref(), live, ChatState::Stopped, text, None);
        self.agent.chats_version += 1;
    }

    /// Deletes `chat`, stopping its run first so that nothing more is written for it.
    pub(crate) fn agent_delete(&mut self, chat: &ChatId) {
        self.agent
            .runs
            .retain(|_, run| run.chat.as_ref() != Some(chat));
        self.agent.chats.retain(|kept| &kept.id != chat);
        if self.agent.chat.as_ref() == Some(chat) {
            self.agent_show_chat(None);
        }
        let store = self.account.loader().store;
        let (chat, ui) = (chat.clone(), self.ui_sender());
        self.account.runtime().spawn(async move {
            if let Err(error) = store.delete_chat(&chat).await {
                log::warn!("agent: deleting a chat: {error}");
            }
            ui.send(|mail| mail.agent.chats_version += 1);
        });
    }

    /// Takes in what run `number`'s task posted. A run that was stopped or whose chat was
    /// deleted is no longer here, and what it posted on its way out is dropped.
    fn agent_posted(&mut self, number: u64, posted: Posted) {
        match posted {
            Posted::Began {
                chat,
                user,
                assistant,
            } => {
                let Some(run) = self.agent.runs.get_mut(&number) else {
                    return;
                };
                run.chat = Some(chat.clone());
                run.live.message = Some(assistant.id.clone());
                let stopping = run.stopping;
                if self.agent.chat.is_none() && self.agent.new_run == Some(number) {
                    // The new chat that shows is this one.
                    self.agent.chat = Some(chat.clone());
                    self.agent.held = Some(chat);
                    self.agent.messages = vec![*user, *assistant];
                } else if self.agent.chat.as_ref() == Some(&chat)
                    && self.agent.held.as_ref() == Some(&chat)
                {
                    self.agent.messages.extend([*user, *assistant]);
                }
                if self.agent.new_run == Some(number) {
                    self.agent.new_run = None;
                }
                // What was read of the chat before this is older than it.
                self.agent.messages_version += 1;
                self.agent.chats_version += 1;
                if stopping {
                    self.agent_stop_run(number);
                }
            }
            Posted::Step(step) => {
                if let Some(run) = self.agent.runs.get_mut(&number) {
                    run.live.take(step);
                }
            }
            Posted::Ended { state, text, note } => {
                let Some(run) = self.agent.runs.remove(&number) else {
                    return;
                };
                let Running { chat, live, .. } = run;
                self.agent_settle(chat.as_ref(), live, state, text, note);
                self.agent.chats_version += 1;
            }
            Posted::Gone => {
                self.agent.runs.remove(&number);
                if self.agent.new_run == Some(number) {
                    self.agent.new_run = None;
                }
                self.agent.messages_version += 1;
                self.agent.chats_version += 1;
            }
        }
    }

    /// Makes the answer of a run that has ended say so in the chat that shows, when that is the
    /// run's chat: its state, its text, its note and the steps the run took. The store is not
    /// read again for it, since it may not have a stopped answer's ending yet.
    fn agent_settle(
        &mut self,
        chat: Option<&ChatId>,
        live: Live,
        state: ChatState,
        text: String,
        note: Option<String>,
    ) {
        let shows =
            chat.is_some() && self.agent.chat.as_ref() == chat && self.agent.held.as_ref() == chat;
        let (true, Some(id)) = (shows, live.message) else {
            return;
        };
        if let Some(message) = self
            .agent
            .messages
            .iter_mut()
            .find(|message| message.id == id)
        {
            message.state = state;
            message.text = text;
            message.note = note;
            message.steps = live.steps;
        }
        // Anything read of the chat before this is older than it, and nothing newer is asked
        // for.
        self.agent.messages_version += 1;
        self.agent.messages_asked = self
            .agent
            .chat
            .clone()
            .map(|chat| (chat, self.agent.messages_version));
    }

    /// The last question of the chat that shows and the threads it was sent with, each with its
    /// subject where the store has said it: what `Try again` sends.
    pub(crate) fn agent_last_question(&self) -> Option<(String, Vec<(String, String)>)> {
        let asked = self
            .agent_messages()
            .iter()
            .rev()
            .find(|message| message.role == ChatRole::User)?;
        let threads = asked
            .context
            .iter()
            .map(|thread| {
                let id = thread.as_str().to_owned();
                let subject = match self.agent.cards.get(&Cite::Thread(id.clone())) {
                    Some(Some(Card::Thread(card))) => card.subject.clone(),
                    _ => String::new(),
                };
                (id, subject)
            })
            .collect();
        Some((asked.text.clone(), threads))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::PermissionsExt as _,
        path::{Path, PathBuf},
        time::{Duration, Instant},
    };

    use exo_ai::{Choice, Tool};
    use mock_servers::agent::{CLAUDE_AGENT, Script};
    use serde_json::json;

    use super::*;
    use crate::{account, agent::Action, assets_dir};

    /// What maya asks.
    const QUESTION: &str = "are there renewal emails I haven't responded to?";
    /// What she asks next.
    const FOLLOW_UP: &str = "and anything from Lena Ortiz about the lease?";
    /// What the scripted Claude Code says while it works.
    const LOOKING: &str = "Looking for renewals.";
    /// What it answers.
    const ANSWER: &str = "Nothing about a renewal is waiting for you.";
    /// How long a test waits for something that should happen.
    const PATIENCE: Duration = Duration::from_secs(60);
    /// How long a test waits to see that something does not happen.
    const A_WHILE: Duration = Duration::from_millis(300);

    /// What the fake `claude` does, as `exo-ai`'s own tests have it: it says it is signed in,
    /// answers a single request with one line, and for a run of the agent, which is when it is
    /// given `--mcp-config`, it is the scripted stand-in.
    fn claude_body() -> String {
        format!(
            "#!/bin/sh\nif [ \"$1\" = auth ]; then\necho '{{\"loggedIn\":true}}'\nexit 0\nfi\n\
             case \" $* \" in\n*\" --mcp-config \"*) ;;\n*)\ncat > /dev/null\n\
             printf '{{\"is_error\":false,\"result\":\"He and I go.\"}}\\n'\nexit 0\n;;\nesac\n\
             {CLAUDE_AGENT}\n"
        )
    }

    /// maya's page with the Agent view up, on a made-up Mac whose `claude` plays `script`.
    /// Returns the page, the stand-in's home folder, and the folder to remove at the end.
    fn page(tag: &str, script: &Script) -> (Mail, PathBuf, PathBuf) {
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir().join(format!(
            "exo-agent-runs-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("home");
        let bin = home.join("bin");
        std::fs::create_dir_all(&bin).expect("a folder");
        let claude = bin.join(Tool::Claude.program());
        std::fs::write(&claude, claude_body()).expect("the program is written");
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755))
            .expect("the program may be run");
        script.write(&home);
        let endpoints =
            gmail::Endpoints::mock(&"http://127.0.0.1:9/".parse().expect("mock origin"));
        let acct = account::Account::open(
            &dir.join("account"),
            account::Credentials::Gmail {
                email: "maya@brightmoor.co".into(),
                endpoints,
                tokens: Arc::new(gmail::StaticToken("dev".into())),
            },
            ctx.clone(),
        )
        .expect("account opens");
        let mut mail = Mail::new(&ctx, &assets_dir(), acct, Clock::system());
        let ai = exo_ai::Ai::load(exo_ai::Config {
            state: dir.join("state"),
            home: home.clone(),
            user: "maya".to_owned(),
            folders: vec![bin],
            keys: Arc::new(exo_ai::MemoryKeys::default()),
            endpoints: exo_ai::Endpoints::mock("http://127.0.0.1:1"),
            runtime: mail.account.runtime().handle().clone(),
            status_limit: PATIENCE,
            ask_limit: PATIENCE,
            changed: Arc::new(|| {}),
        });
        ai.set_default(Choice::Tool(Tool::Claude));
        ai.set_on(true);
        mail.set_ai(Some(ai));
        mail.agent_run(Action::Open, 0.0);
        assert_eq!(mail.agent_gate(), None, "nothing is in the agent's way");
        (mail, home, dir)
    }

    /// Runs the page's frames, without drawing, until `look` finds what it looks for.
    fn wait<T>(mail: &mut Mail, what: &str, mut look: impl FnMut(&mut Mail) -> Option<T>) -> T {
        let give_up = Instant::now() + PATIENCE;
        loop {
            mail.agent_tick();
            mail.drain_ui_tasks();
            if let Some(found) = look(mail) {
                return found;
            }
            assert!(Instant::now() < give_up, "gave up waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Types `question` and presses Enter.
    fn send(mail: &mut Mail, question: &str) {
        mail.agent_set_input(question);
        mail.agent_run(Action::Send, 0.0);
    }

    /// Every chat the store has, newest first: its title and its messages.
    fn stored(mail: &Mail) -> Vec<(String, Vec<ChatMessage>)> {
        let store = mail.account.loader().store;
        mail.account.runtime().block_on(async move {
            let mut all = Vec::new();
            for chat in store.chats().await.expect("the chats are read") {
                let messages = store
                    .chat_messages(&chat.id)
                    .await
                    .expect("a chat is read")
                    .unwrap_or_default();
                all.push((chat.title, messages));
            }
            all
        })
    }

    /// The last message the store has, in its newest chat.
    fn last_stored(mail: &Mail) -> Option<ChatMessage> {
        let (_, messages) = stored(mail).into_iter().next()?;
        messages.last().cloned()
    }

    /// The process number a stand-in wrote to `file`, once it is all there.
    fn pid_in(file: &Path) -> Option<i32> {
        let written = std::fs::read_to_string(file).ok()?;
        // The line's end is written last, so a number without one may be half a number.
        written.strip_suffix('\n')?.trim().parse().ok()
    }

    /// Whether process `pid` is still there.
    fn is_running(pid: i32) -> bool {
        // SAFETY: signal 0 sends nothing. It only asks whether the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    /// Waits until the stand-in holds, with its answer's message in the store and what it said
    /// first on the page. Returns the stand-in's process number.
    fn held(mail: &mut Mail, home: &Path) -> i32 {
        wait(mail, "the stand-in to hold", |mail| {
            let said = mail
                .agent
                .runs
                .values()
                .any(|run| run.live.message.is_some() && run.live.text == LOOKING);
            pid_in(&home.join("child")).filter(|_| said)
        });
        pid_in(&home.join("started")).expect("the stand-in wrote its process number")
    }

    /// Lets a stand-in that holds go on, by ending the `sleep` it waits on.
    fn release(home: &Path) {
        let sleep = pid_in(&home.join("child")).expect("the stand-in holds");
        // SAFETY: the process is the `sleep` this test's own stand-in started.
        unsafe {
            libc::kill(sleep, libc::SIGKILL);
        }
    }

    /// Ends a test: the page goes, which stops what it had going, and then its folder.
    fn end(mail: Mail, dir: &Path) {
        drop(mail);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_question_is_kept_with_its_steps_and_answer() {
        let script = Script::new()
            .call("search_mail", json!({ "query": "renewal" }))
            .answer(ANSWER);
        let (mut mail, _home, dir) = page("kept", &script);
        assert_eq!(mail.agent_transcript(), ["suggestions"]);

        send(&mut mail, QUESTION);
        assert!(mail.agent_running(), "the run is under way");
        assert_eq!(mail.agent.typed, "", "what was sent leaves the box");
        assert_eq!(
            mail.agent_transcript(),
            [QUESTION, "working: Starting"],
            "the question shows before the store has it"
        );
        wait(&mut mail, "the run to end", |mail| {
            (!mail.agent_running()).then_some(())
        });

        let chats = stored(&mail);
        let [(title, messages)] = chats.as_slice() else {
            panic!("one chat is kept, not {}", chats.len());
        };
        assert_eq!(title, "are there renewal emails I haven't…");
        let [asked, answered] = messages.as_slice() else {
            panic!("two messages are kept, not {}", messages.len());
        };
        assert_eq!(asked.role, ChatRole::User);
        assert_eq!(asked.text, QUESTION);
        assert_eq!(asked.state, ChatState::Done);
        assert_eq!(answered.role, ChatRole::Assistant);
        assert_eq!(answered.state, ChatState::Done);
        assert_eq!(answered.text, ANSWER);
        assert_eq!(answered.note, None);
        let [step] = answered.steps.as_slice() else {
            panic!("one step is kept, not {}", answered.steps.len());
        };
        assert!(step.tool.ends_with("search_mail"), "{}", step.tool);
        assert_eq!(step.arguments, json!({ "query": "renewal" }));
        assert!(step.outcome.is_some(), "the step ended");

        // The page shows what the store has, without reading it again.
        let transcript = mail.agent_transcript();
        assert_eq!(transcript.first().map(String::as_str), Some(QUESTION));
        assert!(
            transcript
                .iter()
                .any(|line| line.starts_with("steps: Searched mail for \"renewal\"")),
            "{transcript:?}"
        );
        assert!(
            transcript.contains(&format!("text: {ANSWER}")),
            "{transcript:?}"
        );
        let titles = wait(&mut mail, "the list of chats", |mail| {
            Some(mail.agent_chats()).filter(|titles| !titles.is_empty())
        });
        assert_eq!(titles, ["are there renewal emails I haven't…"]);
        end(mail, &dir);
    }

    #[test]
    fn a_second_question_while_one_runs_is_not_sent() {
        let script = Script::new().say(LOOKING).hold().answer(ANSWER);
        let (mut mail, home, dir) = page("second", &script);
        send(&mut mail, QUESTION);
        // Before the first is even in the store.
        send(&mut mail, FOLLOW_UP);
        assert_eq!(mail.agent.typed, FOLLOW_UP, "what wasn't sent stays typed");
        assert_eq!(mail.agent.runs.len(), 1);

        held(&mut mail, &home);
        mail.agent_run(Action::Send, 0.0);
        mail.agent_run(Action::Suggest(0), 0.0);
        mail.agent_run(Action::Continue, 0.0);
        assert_eq!(mail.agent.typed, FOLLOW_UP);
        assert_eq!(mail.agent.runs.len(), 1);
        let chats = stored(&mail);
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].1.len(), 2, "one question and its answer");

        // Once the answer has ended the next question goes.
        release(&home);
        wait(&mut mail, "the run to end", |mail| {
            (!mail.agent_running()).then_some(())
        });
        mail.agent_run(Action::Send, 0.0);
        assert!(mail.agent_running());
        assert_eq!(mail.agent.typed, "");
        wait(&mut mail, "the follow-up to be kept", |mail| {
            (stored(mail)[0].1.len() == 4).then_some(())
        });
        end(mail, &dir);
    }

    #[test]
    fn stop_ends_the_run_and_the_chat_says_stopped() {
        let script = Script::new().say(LOOKING).hold().answer(ANSWER);
        let (mut mail, home, dir) = page("stop", &script);
        send(&mut mail, QUESTION);
        let stand_in = held(&mut mail, &home);
        assert!(is_running(stand_in));
        assert_eq!(
            mail.agent_transcript(),
            [
                QUESTION.to_owned(),
                format!("text: {LOOKING}"),
                "working: Thinking".to_owned()
            ]
        );

        mail.agent_run(Action::Stop, 0.0);
        assert!(!mail.agent_running());
        assert_eq!(
            mail.agent_transcript(),
            [
                QUESTION.to_owned(),
                format!("text: {LOOKING}"),
                "note: Stopped.".to_owned(),
                "buttons: Continue".to_owned()
            ]
        );
        let stopped = wait(&mut mail, "the store to say stopped", |mail| {
            last_stored(mail).filter(|last| last.state == ChatState::Stopped)
        });
        assert_eq!(stopped.text, LOOKING, "it keeps the text it had");
        wait(&mut mail, "the stand-in to be gone", |_| {
            (!is_running(stand_in)).then_some(())
        });
        // Nothing the run posted on its way out changes that.
        std::thread::sleep(A_WHILE);
        mail.drain_ui_tasks();
        assert_eq!(
            last_stored(&mail).map(|last| last.state),
            Some(ChatState::Stopped)
        );
        assert!(
            mail.agent_transcript()
                .contains(&"note: Stopped.".to_owned())
        );
        end(mail, &dir);
    }

    #[test]
    fn deleting_a_running_chat_stops_its_run_and_writes_nothing_more() {
        let script = Script::new().say(LOOKING).hold().answer(ANSWER);
        let (mut mail, home, dir) = page("delete", &script);
        send(&mut mail, QUESTION);
        let stand_in = held(&mut mail, &home);
        let chat = mail.agent.chat.clone().expect("the new chat shows");

        mail.agent_run(Action::Delete(chat.clone()), 0.0);
        assert!(!mail.agent_running());
        assert!(mail.agent.runs.is_empty());
        assert_eq!(mail.agent.chat, None, "a new chat shows in its place");
        assert_eq!(mail.agent_transcript(), ["suggestions"]);
        wait(&mut mail, "the chat to be gone from the store", |mail| {
            stored(mail).is_empty().then_some(())
        });
        wait(&mut mail, "the stand-in to be gone", |_| {
            (!is_running(stand_in)).then_some(())
        });
        // Nothing is released, and nothing the run was doing is written after all.
        std::thread::sleep(A_WHILE);
        mail.agent_tick();
        mail.drain_ui_tasks();
        assert!(stored(&mail).is_empty());
        let store = mail.account.loader().store;
        let messages = mail
            .account
            .runtime()
            .block_on(async move { store.chat_messages(&chat).await })
            .expect("the store is read");
        assert_eq!(messages, None);
        assert!(mail.agent_chats().is_empty());
        end(mail, &dir);
    }

    #[test]
    fn a_run_carries_on_while_another_chat_shows() {
        let script = Script::new().say(LOOKING).hold().answer(ANSWER);
        let (mut mail, home, dir) = page("carries-on", &script);
        send(&mut mail, QUESTION);
        held(&mut mail, &home);
        let first = mail.agent.chat.clone().expect("the new chat shows");

        mail.agent_run(Action::NewChat, 0.0);
        assert_eq!(mail.agent.chat, None);
        assert_eq!(mail.agent_transcript(), ["suggestions"]);
        assert!(!mail.agent_running(), "the chat that shows has no run");
        assert_eq!(mail.agent.runs.len(), 1, "the first chat's run goes on");
        // Closing the view leaves it going too.
        mail.agent_run(Action::Close, 0.0);

        release(&home);
        wait(&mut mail, "the run to end", |mail| {
            mail.agent.runs.is_empty().then_some(())
        });
        let answered = last_stored(&mail).expect("the first chat's answer");
        assert_eq!(answered.state, ChatState::Done);
        assert_eq!(answered.text, ANSWER);

        // Shown again, the chat is read from the store.
        mail.agent_run(Action::Open, 0.0);
        mail.agent_run(Action::Show(first), 0.0);
        let transcript = wait(&mut mail, "the first chat to be read", |mail| {
            Some(mail.agent_transcript()).filter(|lines| !lines.is_empty())
        });
        assert_eq!(transcript, [QUESTION.to_owned(), format!("text: {ANSWER}")]);
        end(mail, &dir);
    }

    #[test]
    fn a_question_over_4000_characters_is_cut() {
        let script = Script::new().answer(ANSWER);
        let (mut mail, home, dir) = page("cut", &script);
        // 4,800 characters.
        let long = "renewals".repeat(600);
        send(&mut mail, &long);
        wait(&mut mail, "the run to end", |mail| {
            (!mail.agent_running()).then_some(())
        });
        let chats = stored(&mail);
        let asked = &chats[0].1[0];
        assert_eq!(asked.text.chars().count(), 4_000);
        assert_eq!(asked.text, "renewals".repeat(500));
        let given = std::fs::read_to_string(home.join("agent-stdin")).expect("what it was given");
        assert!(given.contains(&"renewals".repeat(500)));
        assert!(!given.contains(&"renewals".repeat(501)));
        end(mail, &dir);
    }

    #[test]
    fn the_chat_so_far_goes_with_a_follow_up() {
        let script = Script::new().answer(ANSWER);
        let (mut mail, home, dir) = page("follow-up", &script);
        send(&mut mail, QUESTION);
        wait(&mut mail, "the run to end", |mail| {
            (!mail.agent_running()).then_some(())
        });
        let first = std::fs::read_to_string(home.join("agent-stdin")).expect("what it was given");
        assert!(first.contains(QUESTION));
        assert!(!first.contains(ANSWER), "nothing was answered yet");

        send(&mut mail, FOLLOW_UP);
        assert!(mail.agent_running());
        wait(&mut mail, "the follow-up to end", |mail| {
            (!mail.agent_running()).then_some(())
        });
        let given = std::fs::read_to_string(home.join("agent-stdin")).expect("what it was given");
        for said in [QUESTION, ANSWER, FOLLOW_UP, "maya@brightmoor.co"] {
            assert!(given.contains(said), "standard input holds {said:?}");
        }
        // The command line, which other programs on the Mac can read, holds none of it.
        let line = std::fs::read_to_string(home.join("agent-args")).expect("its arguments");
        assert!(line.contains("You are the assistant inside Email"));
        for said in [
            QUESTION,
            ANSWER,
            FOLLOW_UP,
            "maya@brightmoor.co",
            "Lena Ortiz",
        ] {
            assert!(!line.contains(said), "the command line holds {said:?}");
        }
        assert_eq!(stored(&mail)[0].1.len(), 4);
        end(mail, &dir);
    }

    #[test]
    fn a_chat_the_store_does_not_have_opens_a_new_one() {
        let (mut mail, _home, dir) = page("no-such-chat", &Script::new());
        let gone = ChatId("7f3a9c0e5b1d4a62".to_owned());
        mail.agent_run(Action::Show(gone.clone()), 0.0);
        assert_eq!(mail.agent.chat, Some(gone));
        assert!(
            mail.agent_transcript().is_empty(),
            "nothing shows until the store has answered"
        );
        wait(
            &mut mail,
            "the store to say there is no such chat",
            |mail| mail.agent.chat.is_none().then_some(()),
        );
        assert_eq!(mail.agent_transcript(), ["suggestions"]);
        end(mail, &dir);
    }

    #[test]
    fn the_notice_shows_until_the_first_question_is_sent() {
        let script = Script::new().answer(ANSWER);
        let (mut mail, _home, dir) = page("notice", &script);
        let notice = wait(&mut mail, "the notice", |mail| mail.agent_notice());
        assert_eq!(
            notice,
            "Mail the agent reads is sent to Claude Code on this Mac."
        );

        send(&mut mail, QUESTION);
        assert_eq!(mail.agent_notice(), None, "sending is having read it");
        wait(&mut mail, "the run to end", |mail| {
            (!mail.agent_running()).then_some(())
        });
        let store = mail.account.loader().store;
        let told = mail
            .account
            .runtime()
            .block_on(async move { store.agent_notice().await })
            .expect("the store is read");
        assert_eq!(told.as_deref(), Some("claude"));
        assert_eq!(mail.agent_notice(), None);
        end(mail, &dir);
    }

    #[test]
    fn the_chip_is_what_was_open_and_goes_with_one_question() {
        let script = Script::new().answer(ANSWER);
        let (mut mail, home, dir) = page("chip", &script);
        assert_eq!(mail.agent_chip(), None, "nothing was open");

        // Lena's thread is open in Mail when the view is opened over it.
        mail.agent_run(Action::Close, 0.0);
        mail.open_thread("18c3b07d5e1a9c42".to_owned());
        mail.agent_run(Action::Open, 0.0);
        assert_eq!(mail.agent_chip().as_deref(), Some("This thread"));
        mail.agent_run(Action::DropChip, 0.0);
        assert_eq!(mail.agent_chip(), None);

        mail.agent_run(Action::Close, 0.0);
        mail.agent_run(Action::Open, 0.0);
        mail.agent_run(Action::NewChat, 0.0);
        assert_eq!(
            mail.agent_chip().as_deref(),
            Some("This thread"),
            "a new chat keeps it"
        );
        send(&mut mail, QUESTION);
        assert_eq!(mail.agent_chip(), None, "it went with the question");
        assert_eq!(
            mail.agent_transcript(),
            [
                format!("{QUESTION} [This thread]"),
                "working: Starting".to_owned()
            ]
        );
        wait(&mut mail, "the run to end", |mail| {
            (!mail.agent_running()).then_some(())
        });
        let asked = stored(&mail)[0].1[0].clone();
        assert_eq!(asked.context, [ThreadId::new("18c3b07d5e1a9c42")]);
        let given = std::fs::read_to_string(home.join("agent-stdin")).expect("what it was given");
        assert!(
            given.contains("The user is looking at: [[thread:18c3b07d5e1a9c42]]"),
            "the run is told what she was looking at"
        );
        end(mail, &dir);
    }

    #[test]
    fn debug_shows_lengths_and_none_of_the_words() {
        let live = Live {
            message: Some("7f3a9c0e5b1d4a62".to_owned()),
            question: QUESTION.to_owned(),
            chip: Some("This thread: Re: lease renewal".to_owned()),
            text: LOOKING.to_owned(),
            steps: Vec::new(),
            waiting_for_place: false,
        };
        let shown = format!("{live:?}");
        for word in ["renewal", "Looking", "lease", "7f3a"] {
            assert!(!shown.contains(word), "{shown}");
        }
        assert!(shown.contains("steps: 0"), "{shown}");
    }
}
