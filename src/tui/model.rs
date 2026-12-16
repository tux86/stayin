//! The dashboard's state, and what each event does to it.
//!
//! `update` is the whole behaviour: it takes a message, changes the model and
//! returns the effects to carry out. It never blocks and never does I/O, so
//! every flow — a login that interrupts a copy, a mistyped code, a cancelled
//! wizard — is tested by feeding it messages.

use std::collections::HashSet;

use jiff::{SignedDuration, Timestamp};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::core::keeper::Pass;
use crate::core::provider::{Choice, CodeRequest, Codes, LoginPrompt, LoginRequest, Step};
use crate::core::session::{Session, SessionId};
use crate::core::settings::Settings;

/// How long a status-line message stays before clearing itself.
const TOAST_SECONDS: i64 = 4;
/// How often the kept sessions are checked for renewal.
const KEEP_ALIVE_SECONDS: i64 = 30;
/// One-time codes are six digits; anything longer is a typo.
const MAX_CODE_LENGTH: usize = 6;
/// Rows a page key moves by.
const PAGE: usize = 10;

fn ctrl(key: KeyEvent) -> bool {
    key.modifiers.contains(KeyModifiers::CONTROL)
}

/// Something the user asked to do with a session's credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Refresh,
    CopyEnv,
    Console,
}

/// How an action ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Done(String),
    NeedsLogin(LoginRequest),
    NeedsCode(CodeRequest),
    Failed(String),
}

/// What to finish once a login succeeds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Intent {
    Nothing,
    Act {
        id: SessionId,
        action: Action,
    },
    /// The add-session wizard is waiting on this login.
    Add,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Info,
    Success,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub text: String,
    pub tone: Tone,
    /// `None` holds the message until it is replaced: for work in flight.
    pub until: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginView {
    /// Which login this is. Anything arriving for an older one is discarded,
    /// so a cancelled login can never write into the next.
    pub generation: u64,
    pub provider: String,
    pub request: LoginRequest,
    pub prompt: Option<LoginPrompt>,
    pub error: Option<String>,
    pub intent: Intent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeView {
    /// The session the user asked for — the one to retry with the code.
    pub target: SessionId,
    pub action: Action,
    /// The session that needs the code, which may be further up the chain.
    pub request: CodeRequest,
    pub input: String,
    pub submitting: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddView {
    Loading,
    Choose {
        title: String,
        choices: Vec<Choice>,
        cursor: usize,
        filter: String,
    },
    Input {
        title: String,
        value: String,
        summary: Vec<(String, String)>,
        problem: Result<Option<String>, String>,
    },
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    List,
    Details,
    Help,
    Settings { cursor: usize },
}

/// The rows of the settings screen, in order.
pub const SETTINGS_ROWS: usize = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Msg {
    Key(KeyEvent),
    Tick(Timestamp),
    /// The terminal is wide enough to show details beside the list.
    Resized {
        wide: bool,
    },
    Sessions(Vec<Session>),
    Pass(Pass),
    ActDone {
        id: SessionId,
        action: Action,
        allow_login: bool,
        outcome: Outcome,
    },
    LoginStarted {
        generation: u64,
        result: Result<LoginPrompt, String>,
    },
    LoginFinished {
        generation: u64,
        result: Result<(), String>,
    },
    Copied {
        what: String,
        ok: bool,
    },
    AddStep {
        provider: String,
        step: Step,
    },
    AddRejected(String),
    AddChecked(Result<Option<String>, String>),
    AddClosed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Reload,
    KeepAlive,
    Act {
        id: SessionId,
        action: Action,
        codes: Codes,
        allow_login: bool,
    },
    BeginLogin {
        generation: u64,
        provider: String,
        request: LoginRequest,
    },
    CancelLogin,
    Copy {
        text: String,
        what: String,
    },
    OpenUrl(String),
    SaveSettings(Settings),
    Notify(String),
    AddStart,
    AddAdvance(Option<String>),
    AddBack,
    AddCheck(String),
    AddClose,
    Quit,
}

#[derive(Debug, Clone)]
pub struct Model {
    pub sessions: Vec<Session>,
    /// False until the first read of the disk has come back.
    pub loaded: bool,
    pub settings: Settings,
    pub cursor: usize,
    pub filter: String,
    pub filtering: bool,
    pub screen: Screen,
    pub login: Option<LoginView>,
    pub code: Option<CodeView>,
    pub add: Option<AddView>,
    pub toast: Option<Toast>,
    /// Sessions with an action in flight.
    pub busy: HashSet<SessionId>,
    pub wide: bool,
    pub now: Timestamp,
    generation: u64,
    last_keep_alive: Option<Timestamp>,
}

impl Model {
    pub fn new(settings: Settings, now: Timestamp) -> Self {
        Self {
            sessions: Vec::new(),
            loaded: false,
            settings,
            cursor: 0,
            filter: String::new(),
            filtering: false,
            screen: Screen::List,
            login: None,
            code: None,
            add: None,
            toast: None,
            busy: HashSet::new(),
            wide: false,
            now,
            generation: 0,
            last_keep_alive: None,
        }
    }

    /// The sessions the filter lets through, in order.
    pub fn visible(&self) -> Vec<&Session> {
        let needle = self.filter.to_lowercase();
        self.sessions
            .iter()
            .filter(|s| needle.is_empty() || s.id.name.to_lowercase().contains(&needle))
            .collect()
    }

    pub fn current(&self) -> Option<&Session> {
        self.visible().get(self.cursor).copied()
    }

    fn clamp_cursor(&mut self) {
        self.cursor = self.cursor.min(self.visible().len().saturating_sub(1));
    }

    fn notify(&mut self, text: impl Into<String>, tone: Tone) {
        self.toast = Some(Toast {
            text: text.into(),
            tone,
            until: Some(self.now + SignedDuration::from_secs(TOAST_SECONDS)),
        });
    }

    fn hold(&mut self, text: impl Into<String>) {
        self.toast = Some(Toast {
            text: text.into(),
            tone: Tone::Info,
            until: None,
        });
    }

    /// Replace the session list, keeping the cursor on the session it was on.
    fn set_sessions(&mut self, sessions: Vec<Session>) {
        let selected = self.current().map(|s| s.id.clone());
        self.sessions = sessions;
        self.loaded = true;
        if let Some(index) = selected.and_then(|id| self.visible().iter().position(|s| s.id == id))
        {
            self.cursor = index;
        }
        self.clamp_cursor();
    }

    pub fn update(&mut self, msg: Msg) -> Vec<Effect> {
        match msg {
            Msg::Key(key) => self.on_key(key),
            Msg::Tick(now) => self.on_tick(now),
            Msg::Resized { wide } => {
                self.wide = wide;
                // Details live beside the list on a wide terminal, so a
                // full-screen details view has nothing left to add.
                if wide && self.screen == Screen::Details {
                    self.screen = Screen::List;
                }
                Vec::new()
            }
            Msg::Sessions(sessions) => {
                self.set_sessions(sessions);
                Vec::new()
            }
            Msg::Pass(pass) => self.on_pass(pass),
            Msg::ActDone {
                id,
                action,
                allow_login,
                outcome,
            } => self.on_act_done(id, action, allow_login, outcome),
            Msg::LoginStarted { generation, result } => self.on_login_started(generation, result),
            Msg::LoginFinished { generation, result } => self.on_login_finished(generation, result),
            Msg::Copied { what, ok } => {
                if ok {
                    self.notify(format!("Copied {what}"), Tone::Success);
                } else {
                    self.notify("Copy failed — no clipboard tool available", Tone::Error);
                }
                Vec::new()
            }
            Msg::AddStep { provider, step } => self.on_add_step(provider, step),
            Msg::AddRejected(message) => {
                self.notify(message, Tone::Error);
                Vec::new()
            }
            Msg::AddChecked(result) => {
                if let Some(AddView::Input { problem, .. }) = &mut self.add {
                    *problem = result;
                }
                Vec::new()
            }
            Msg::AddClosed => {
                self.add = None;
                Vec::new()
            }
        }
    }

    // ── Time ────────────────────────────────────────────────────────────────

    fn on_tick(&mut self, now: Timestamp) -> Vec<Effect> {
        self.now = now;
        if self
            .toast
            .as_ref()
            .is_some_and(|t| t.until.is_some_and(|until| until <= now))
        {
            self.toast = None;
        }
        let due = self
            .last_keep_alive
            .is_none_or(|last| now - last >= SignedDuration::from_secs(KEEP_ALIVE_SECONDS));
        if due {
            self.last_keep_alive = Some(now);
            return vec![Effect::KeepAlive];
        }
        Vec::new()
    }

    fn on_pass(&mut self, pass: Pass) -> Vec<Effect> {
        let renewed: Vec<&str> = pass.renewed.iter().map(|id| id.name.as_str()).collect();
        // Never talk over a message about something the user just did.
        if !renewed.is_empty() && self.toast.is_none() {
            self.notify(format!("Renewed {}", renewed.join(", ")), Tone::Info);
        }
        let effects = if self.settings.notifications {
            pass.logins_due
                .iter()
                .cloned()
                .map(Effect::Notify)
                .collect()
        } else {
            Vec::new()
        };
        self.set_sessions(pass.sessions);
        effects
    }

    // ── Actions on a session ────────────────────────────────────────────────

    fn start(
        &mut self,
        id: SessionId,
        action: Action,
        codes: Codes,
        allow_login: bool,
    ) -> Vec<Effect> {
        self.hold(match action {
            Action::Refresh => format!("Refreshing {}…", id.name),
            Action::CopyEnv => format!("Fetching credentials for {}…", id.name),
            Action::Console => format!("Opening the console for {}…", id.name),
        });
        self.busy.insert(id.clone());
        vec![Effect::Act {
            id,
            action,
            codes,
            allow_login,
        }]
    }

    fn start_on_current(&mut self, action: Action) -> Vec<Effect> {
        match self.current().map(|s| s.id.clone()) {
            Some(id) => self.start(id, action, Codes::new(), true),
            None => Vec::new(),
        }
    }

    fn on_act_done(
        &mut self,
        id: SessionId,
        action: Action,
        allow_login: bool,
        outcome: Outcome,
    ) -> Vec<Effect> {
        self.busy.remove(&id);
        let answering_code = self
            .code
            .as_ref()
            .is_some_and(|code| code.target == id && code.submitting);

        match outcome {
            Outcome::Done(text) => {
                self.code = None;
                self.notify(text, Tone::Success);
                vec![Effect::Reload]
            }
            // Staying on the prompt lets a mistyped code be corrected in
            // place. Only a fresh demand for the same code means that: every
            // other failure is something a second code cannot fix.
            Outcome::NeedsCode(request)
                if answering_code && self.code.as_ref().is_some_and(|c| c.request == request) =>
            {
                if let Some(code) = &mut self.code {
                    code.input.clear();
                    code.submitting = false;
                    code.error = Some("that code was not accepted".to_string());
                }
                self.toast = None;
                Vec::new()
            }
            Outcome::NeedsCode(request) => {
                self.toast = None;
                self.code = Some(CodeView {
                    target: id,
                    action,
                    request,
                    input: String::new(),
                    submitting: false,
                    error: None,
                });
                Vec::new()
            }
            Outcome::NeedsLogin(request) if allow_login => {
                self.code = None;
                self.hold(format!("{} needs a login", request.label));
                let provider = id.provider.clone();
                self.begin_login(provider, request, Intent::Act { id, action })
            }
            // Asked again straight after a login: another prompt would loop.
            Outcome::NeedsLogin(_) => {
                self.code = None;
                self.notify(format!("{} still needs a login", id.name), Tone::Error);
                vec![Effect::Reload]
            }
            Outcome::Failed(error) => {
                self.code = None;
                self.notify(format!("{}: {error}", id.name), Tone::Error);
                vec![Effect::Reload]
            }
        }
    }

    // ── Login ───────────────────────────────────────────────────────────────

    fn begin_login(
        &mut self,
        provider: String,
        request: LoginRequest,
        intent: Intent,
    ) -> Vec<Effect> {
        self.generation += 1;
        // A login for a session lands back on the list whether it succeeds,
        // fails or is cancelled: the session that needed it may not even be
        // the one being viewed.
        if matches!(intent, Intent::Act { .. }) {
            self.screen = Screen::List;
        }
        self.login = Some(LoginView {
            generation: self.generation,
            provider: provider.clone(),
            request: request.clone(),
            prompt: None,
            error: None,
            intent,
        });
        vec![Effect::BeginLogin {
            generation: self.generation,
            provider,
            request,
        }]
    }

    fn current_login(&mut self, generation: u64) -> Option<&mut LoginView> {
        self.login
            .as_mut()
            .filter(|login| login.generation == generation)
    }

    fn on_login_started(
        &mut self,
        generation: u64,
        result: Result<LoginPrompt, String>,
    ) -> Vec<Effect> {
        let Some(login) = self.current_login(generation) else {
            return Vec::new();
        };
        match result {
            Ok(prompt) => {
                let url = prompt.url.clone();
                login.prompt = Some(prompt);
                // The user asked for this a moment ago, so open the browser
                // for them rather than making them press another key.
                vec![Effect::OpenUrl(url)]
            }
            Err(error) => {
                login.error = Some(error);
                Vec::new()
            }
        }
    }

    fn on_login_finished(&mut self, generation: u64, result: Result<(), String>) -> Vec<Effect> {
        if self.current_login(generation).is_none() {
            return Vec::new(); // the user cancelled or moved on
        }
        let login = self.login.take().expect("checked above");
        let label = login.request.label;

        if let Err(error) = result {
            // The reason must not be dropped: back at the list with nothing
            // changed, the user would have no idea why.
            self.notify(format!("{label}: {error}"), Tone::Error);
            if login.intent == Intent::Add {
                self.add = None;
                return vec![Effect::AddClose, Effect::Reload];
            }
            return vec![Effect::Reload];
        }

        self.notify(format!("Signed in to {label}"), Tone::Success);
        match login.intent {
            // Finish what the login interrupted: pressing `o` and then logging
            // in should still open the console.
            Intent::Act { id, action } => self.start(id, action, Codes::new(), false),
            Intent::Add => {
                self.add = Some(AddView::Loading);
                vec![Effect::AddAdvance(None)]
            }
            Intent::Nothing => vec![Effect::Reload],
        }
    }

    // ── Adding a session ────────────────────────────────────────────────────

    fn on_add_step(&mut self, provider: String, step: Step) -> Vec<Effect> {
        if self.add.is_none() {
            return Vec::new(); // closed while the step was loading
        }
        match step {
            Step::Choose { title, choices } => {
                self.add = Some(AddView::Choose {
                    title,
                    choices,
                    cursor: 0,
                    filter: String::new(),
                });
                Vec::new()
            }
            Step::Input {
                title,
                default,
                summary,
            } => {
                self.add = Some(AddView::Input {
                    title,
                    value: default.clone(),
                    summary,
                    problem: Ok(None),
                });
                vec![Effect::AddCheck(default)]
            }
            Step::NeedsLogin(request) => self.begin_login(provider, request, Intent::Add),
            Step::Done(message) => {
                self.add = None;
                self.notify(message, Tone::Success);
                vec![Effect::AddClose, Effect::Reload]
            }
            Step::Failed(message) => {
                self.add = Some(AddView::Failed(message));
                Vec::new()
            }
        }
    }

    // ── Keys ────────────────────────────────────────────────────────────────

    fn on_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            return vec![Effect::Quit];
        }
        // Overlays take the keyboard, most urgent first.
        if self.login.is_some() {
            return self.on_login_key(key);
        }
        if self.code.is_some() {
            return self.on_code_key(key);
        }
        if self.add.is_some() {
            return self.on_add_key(key);
        }
        match self.screen {
            Screen::List if self.filtering => self.on_filter_key(key),
            Screen::List => self.on_list_key(key),
            Screen::Details => self.on_details_key(key),
            Screen::Help => {
                // Any key dismisses help, so it can never trap anyone. That
                // includes `q`: it closes a screen everywhere else too, and
                // only quits from the list.
                self.screen = Screen::List;
                Vec::new()
            }
            Screen::Settings { cursor } => self.on_settings_key(key, cursor),
        }
    }

    fn on_login_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(login) = &self.login else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                let adding = login.intent == Intent::Add;
                self.login = None;
                let mut effects = vec![Effect::CancelLogin];
                if adding {
                    self.add = None;
                    effects.push(Effect::AddClose);
                    self.notify("Adding a session needs a login", Tone::Info);
                } else {
                    self.notify("Login cancelled", Tone::Info);
                }
                effects
            }
            KeyCode::Enter => login
                .prompt
                .iter()
                .map(|p| Effect::OpenUrl(p.url.clone()))
                .collect(),
            KeyCode::Char('c') => login
                .prompt
                .iter()
                .map(|p| Effect::Copy {
                    text: p.url.clone(),
                    what: "the login URL".to_string(),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    fn on_code_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(code) = &mut self.code else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => {
                self.code = None;
                self.notify("Cancelled", Tone::Info);
            }
            _ if code.submitting => {}
            KeyCode::Enter if !code.input.is_empty() => {
                code.submitting = true;
                code.error = None;
                let (id, action) = (code.target.clone(), code.action);
                let codes = Codes::from([(code.request.session.clone(), code.input.clone())]);
                return self.start(id, action, codes, true);
            }
            KeyCode::Backspace => {
                code.input.pop();
            }
            KeyCode::Char(digit)
                if digit.is_ascii_digit() && code.input.len() < MAX_CODE_LENGTH =>
            {
                code.input.push(digit)
            }
            _ => {}
        }
        Vec::new()
    }

    fn on_add_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(add) = &mut self.add else {
            return Vec::new();
        };
        match add {
            AddView::Loading => {
                if key.code == KeyCode::Esc {
                    self.add = None;
                    return vec![Effect::AddClose];
                }
            }
            AddView::Failed(_) => {
                // Any key dismisses.
                self.add = None;
                return vec![Effect::AddClose];
            }
            AddView::Choose {
                choices,
                cursor,
                filter,
                ..
            } => {
                let matching: Vec<&Choice> = choices
                    .iter()
                    .filter(|c| choice_matches(c, filter))
                    .collect();
                let last = matching.len().saturating_sub(1);
                match key.code {
                    // Esc clears a filter first, so it never throws away the
                    // whole step when the user only meant to widen the search.
                    KeyCode::Esc if !filter.is_empty() => {
                        filter.clear();
                        *cursor = 0;
                    }
                    KeyCode::Esc => {
                        self.add = Some(AddView::Loading);
                        return vec![Effect::AddBack];
                    }
                    KeyCode::Up => *cursor = cursor.saturating_sub(1),
                    KeyCode::Down => *cursor = (*cursor + 1).min(last),
                    // Letters filter here, so the cursor also answers to the
                    // Ctrl pair every type-to-filter picker uses.
                    KeyCode::Char('p') if ctrl(key) => *cursor = cursor.saturating_sub(1),
                    KeyCode::Char('n') if ctrl(key) => *cursor = (*cursor + 1).min(last),
                    KeyCode::PageUp => *cursor = cursor.saturating_sub(PAGE),
                    KeyCode::PageDown => *cursor = (*cursor + PAGE).min(last),
                    KeyCode::Char('u') if ctrl(key) => {
                        filter.clear();
                        *cursor = 0;
                    }
                    KeyCode::Enter => {
                        if let Some(choice) = matching.get(*cursor) {
                            let value = choice.value.clone();
                            self.add = Some(AddView::Loading);
                            return vec![Effect::AddAdvance(Some(value))];
                        }
                    }
                    KeyCode::Backspace => {
                        filter.pop();
                        *cursor = 0;
                    }
                    // Typing filters straight away: every picker here is a
                    // "find one out of dozens" moment.
                    KeyCode::Char(c) if !ctrl(key) => {
                        filter.push(c);
                        *cursor = 0;
                    }
                    _ => {}
                }
            }
            AddView::Input { value, problem, .. } => match key.code {
                KeyCode::Esc => {
                    self.add = Some(AddView::Loading);
                    return vec![Effect::AddBack];
                }
                KeyCode::Enter => {
                    if problem.is_ok() {
                        let answer = value.clone();
                        self.add = Some(AddView::Loading);
                        return vec![Effect::AddAdvance(Some(answer))];
                    }
                }
                KeyCode::Backspace => {
                    value.pop();
                    return vec![Effect::AddCheck(value.clone())];
                }
                KeyCode::Char('u') if ctrl(key) => {
                    value.clear();
                    return vec![Effect::AddCheck(String::new())];
                }
                KeyCode::Char(c) if !ctrl(key) => {
                    value.push(c);
                    return vec![Effect::AddCheck(value.clone())];
                }
                _ => {}
            },
        }
        Vec::new()
    }

    fn on_filter_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Enter => self.filtering = false,
            KeyCode::Esc => {
                self.filtering = false;
                self.filter.clear();
            }
            // The arrows still move while typing: narrow, pick, act.
            KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down => self.cursor += 1,
            KeyCode::Backspace => {
                self.filter.pop();
            }
            KeyCode::Char('u') if ctrl(key) => self.filter.clear(),
            KeyCode::Char(c) if !ctrl(key) => self.filter.push(c),
            _ => {}
        }
        self.clamp_cursor();
        Vec::new()
    }

    fn on_list_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let last = self.visible().len().saturating_sub(1);
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.cursor = (self.cursor + 1).min(last),
            KeyCode::PageUp => self.cursor = self.cursor.saturating_sub(PAGE),
            KeyCode::PageDown => self.cursor = (self.cursor + PAGE).min(last),
            KeyCode::Home | KeyCode::Char('g') => self.cursor = 0,
            KeyCode::End | KeyCode::Char('G') => self.cursor = last,
            KeyCode::Esc => {
                self.filter.clear();
                self.clamp_cursor();
            }
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Char('?') => self.screen = Screen::Help,
            KeyCode::Char('s') => self.screen = Screen::Settings { cursor: 0 },
            KeyCode::Char('q') => return vec![Effect::Quit],
            KeyCode::Char('n') => {
                self.add = Some(AddView::Loading);
                return vec![Effect::AddStart];
            }
            KeyCode::Enter | KeyCode::Right | KeyCode::Char('l')
                if !self.wide && self.current().is_some() =>
            {
                self.screen = Screen::Details
            }
            _ => return self.on_session_key(key),
        }
        Vec::new()
    }

    fn on_details_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Esc
            | KeyCode::Left
            | KeyCode::Char('h')
            | KeyCode::Enter
            | KeyCode::Char('q') => {
                self.screen = Screen::List;
                Vec::new()
            }
            _ => self.on_session_key(key),
        }
    }

    /// The keys that act on the session under the cursor, shared by the list
    /// and the details view.
    fn on_session_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        match key.code {
            KeyCode::Char('r') => self.start_on_current(Action::Refresh),
            KeyCode::Char('c') => self.start_on_current(Action::CopyEnv),
            KeyCode::Char('o') => self.start_on_current(Action::Console),
            KeyCode::Char('y') => match self.current() {
                Some(session) => {
                    let name = session.id.name.clone();
                    vec![Effect::Copy {
                        what: format!("“{name}”"),
                        text: name,
                    }]
                }
                None => Vec::new(),
            },
            // `a` is what awssesh used; space is the one to remember.
            KeyCode::Char(' ') | KeyCode::Char('a') => self.toggle_keep(),
            _ => Vec::new(),
        }
    }

    fn toggle_keep(&mut self) -> Vec<Effect> {
        let Some(id) = self.current().map(|s| s.id.clone()) else {
            return Vec::new();
        };
        let kept = self.settings.toggle_keep(&id.key());
        if let Some(session) = self.sessions.iter_mut().find(|s| s.id == id) {
            session.kept = kept;
        }
        if kept {
            self.notify(format!("Keeping {} alive", id.name), Tone::Success);
            // Renew it now if it is due, rather than at the next pass.
            self.last_keep_alive = Some(self.now);
            vec![
                Effect::SaveSettings(self.settings.clone()),
                Effect::KeepAlive,
            ]
        } else {
            self.notify(format!("No longer keeping {} alive", id.name), Tone::Info);
            vec![Effect::SaveSettings(self.settings.clone())]
        }
    }

    fn on_settings_key(&mut self, key: KeyEvent, cursor: usize) -> Vec<Effect> {
        let before = self.settings.clone();
        match (key.code, cursor) {
            (KeyCode::Esc | KeyCode::Char('q'), _) => self.screen = Screen::List,
            (KeyCode::Up | KeyCode::Char('k'), _) => {
                self.screen = Screen::Settings {
                    cursor: cursor.saturating_sub(1),
                }
            }
            (KeyCode::Down | KeyCode::Char('j'), _) => {
                self.screen = Screen::Settings {
                    cursor: (cursor + 1).min(SETTINGS_ROWS - 1),
                };
            }
            (KeyCode::Enter | KeyCode::Char(' '), 0) => {
                self.settings.notifications = !self.settings.notifications
            }
            (KeyCode::Left | KeyCode::Char('h'), 1) => self.settings.adjust_lead(-1),
            (KeyCode::Right | KeyCode::Char('l'), 1) => self.settings.adjust_lead(1),
            _ => {}
        }
        if self.settings != before {
            vec![Effect::SaveSettings(self.settings.clone())]
        } else {
            Vec::new()
        }
    }
}

/// Whether a picker entry survives the filter, on its label or its hint.
pub fn choice_matches(choice: &Choice, filter: &str) -> bool {
    let needle = filter.to_lowercase();
    needle.is_empty()
        || choice.label.to_lowercase().contains(&needle)
        || choice
            .hint
            .as_deref()
            .is_some_and(|hint| hint.to_lowercase().contains(&needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::session::{Login, Status};

    fn now() -> Timestamp {
        "2026-06-11T12:00:00Z".parse().unwrap()
    }

    fn session(name: &str, status: Status) -> Session {
        Session {
            id: SessionId::new("aws", name),
            kind: "sso",
            status,
            expires_at: None,
            login: Login::NotNeeded,
            scope: None,
            facts: Vec::new(),
            error: None,
            kept: false,
        }
    }

    fn model() -> Model {
        let mut model = Model::new(Settings::default(), now());
        model.update(Msg::Sessions(vec![
            session("dev", Status::Valid),
            session("prod", Status::Expired),
            session("prod-admin", Status::NeedsCode),
        ]));
        model
    }

    fn key(code: KeyCode) -> Msg {
        Msg::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn press(model: &mut Model, c: char) -> Vec<Effect> {
        model.update(key(KeyCode::Char(c)))
    }

    fn id(name: &str) -> SessionId {
        SessionId::new("aws", name)
    }

    fn request(label: &str) -> LoginRequest {
        LoginRequest {
            key: "portal".into(),
            label: label.into(),
        }
    }

    fn prompt() -> LoginPrompt {
        LoginPrompt {
            url: "https://device".into(),
            code: "ABCD-EFGH".into(),
            expires_at: now() + SignedDuration::from_mins(10),
        }
    }

    fn toast(model: &Model) -> &str {
        model.toast.as_ref().map(|t| t.text.as_str()).unwrap_or("")
    }

    #[test]
    fn the_cursor_moves_within_the_list_and_jumps_to_its_ends() {
        let mut model = model();
        press(&mut model, 'k');
        assert_eq!(model.cursor, 0);
        press(&mut model, 'j');
        model.update(key(KeyCode::Down));
        model.update(key(KeyCode::Down));
        assert_eq!(model.cursor, 2);
        press(&mut model, 'g');
        assert_eq!(model.cursor, 0);
        press(&mut model, 'G');
        assert_eq!(model.current().unwrap().id.name, "prod-admin");
    }

    #[test]
    fn filtering_narrows_the_list_and_escape_clears_it() {
        let mut model = model();
        press(&mut model, 'G');
        press(&mut model, '/');
        for c in "PROD".chars() {
            press(&mut model, c);
        }
        assert_eq!(model.visible().len(), 2);
        assert_eq!(model.cursor, 1);
        // `q` while typing a filter is a letter, not quit.
        assert_eq!(press(&mut model, 'q'), []);
        assert_eq!(model.visible().len(), 0);
        model.update(key(KeyCode::Backspace));
        model.update(key(KeyCode::Enter));
        assert!(!model.filtering);
        assert_eq!(model.filter, "PROD");
        model.update(key(KeyCode::Esc));
        assert_eq!(model.visible().len(), 3);
    }

    #[test]
    fn a_reload_keeps_the_cursor_on_the_same_session() {
        let mut model = model();
        press(&mut model, 'j');
        model.update(Msg::Sessions(vec![
            session("aaa", Status::Valid),
            session("dev", Status::Valid),
            session("prod", Status::Valid),
        ]));
        assert_eq!(model.current().unwrap().id.name, "prod");
        model.update(Msg::Sessions(vec![session("dev", Status::Valid)]));
        assert_eq!(model.cursor, 0);
    }

    #[test]
    fn refresh_runs_on_the_session_under_the_cursor_and_reports_back() {
        let mut model = model();
        press(&mut model, 'j');
        assert_eq!(
            press(&mut model, 'r'),
            [Effect::Act {
                id: id("prod"),
                action: Action::Refresh,
                codes: Codes::new(),
                allow_login: true
            }]
        );
        assert!(model.busy.contains(&id("prod")));
        assert_eq!(toast(&model), "Refreshing prod…");

        let effects = model.update(Msg::ActDone {
            id: id("prod"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::Done("Refreshed prod".into()),
        });
        assert_eq!(effects, [Effect::Reload]);
        assert!(model.busy.is_empty());
        assert_eq!(toast(&model), "Refreshed prod");
    }

    #[test]
    fn a_login_interrupts_an_action_and_finishes_it_afterwards() {
        let mut model = model();
        press(&mut model, 'o');
        let effects = model.update(Msg::ActDone {
            id: id("dev"),
            action: Action::Console,
            allow_login: true,
            outcome: Outcome::NeedsLogin(request("dev")),
        });
        assert_eq!(
            effects,
            [Effect::BeginLogin {
                generation: 1,
                provider: "aws".into(),
                request: request("dev")
            }]
        );

        // The browser opens by itself once the code is known.
        assert_eq!(
            model.update(Msg::LoginStarted {
                generation: 1,
                result: Ok(prompt())
            }),
            [Effect::OpenUrl("https://device".into())]
        );
        assert_eq!(
            model.login.as_ref().unwrap().prompt.as_ref().unwrap().code,
            "ABCD-EFGH"
        );

        // Signed in: the console still opens, and a second login is not offered.
        let effects = model.update(Msg::LoginFinished {
            generation: 1,
            result: Ok(()),
        });
        assert_eq!(
            effects,
            [Effect::Act {
                id: id("dev"),
                action: Action::Console,
                codes: Codes::new(),
                allow_login: false
            }]
        );
        assert!(model.login.is_none());

        let effects = model.update(Msg::ActDone {
            id: id("dev"),
            action: Action::Console,
            allow_login: false,
            outcome: Outcome::NeedsLogin(request("dev")),
        });
        assert_eq!(effects, [Effect::Reload]);
        assert!(model.login.is_none());
        assert_eq!(toast(&model), "dev still needs a login");
    }

    #[test]
    fn a_cancelled_login_cannot_write_into_the_next_one() {
        let mut model = model();
        press(&mut model, 'r');
        let needs_login = |allow| Msg::ActDone {
            id: id("dev"),
            action: Action::Refresh,
            allow_login: allow,
            outcome: Outcome::NeedsLogin(request("dev")),
        };
        model.update(needs_login(true));
        assert_eq!(model.update(key(KeyCode::Esc)), [Effect::CancelLogin]);
        assert_eq!(toast(&model), "Login cancelled");

        // Retry at once: a new generation, and the old one's results are dropped.
        press(&mut model, 'r');
        model.update(needs_login(true));
        assert_eq!(model.login.as_ref().unwrap().generation, 2);
        assert_eq!(
            model.update(Msg::LoginStarted {
                generation: 1,
                result: Ok(prompt())
            }),
            []
        );
        assert_eq!(
            model.update(Msg::LoginFinished {
                generation: 1,
                result: Ok(())
            }),
            []
        );
        assert!(model.login.as_ref().unwrap().prompt.is_none());
    }

    #[test]
    fn a_failed_login_says_why() {
        let mut model = model();
        press(&mut model, 'r');
        model.update(Msg::ActDone {
            id: id("dev"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::NeedsLogin(request("dev")),
        });
        let effects = model.update(Msg::LoginFinished {
            generation: 1,
            result: Err("the device code expired".into()),
        });
        assert_eq!(effects, [Effect::Reload]);
        assert_eq!(toast(&model), "dev: the device code expired");
    }

    #[test]
    fn the_login_screen_can_reopen_the_browser_and_copy_the_url() {
        let mut model = model();
        press(&mut model, 'r');
        model.update(Msg::ActDone {
            id: id("dev"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::NeedsLogin(request("dev")),
        });
        // Before the code arrives there is nothing to open or copy.
        assert_eq!(model.update(key(KeyCode::Enter)), []);
        model.update(Msg::LoginStarted {
            generation: 1,
            result: Ok(prompt()),
        });
        assert_eq!(
            model.update(key(KeyCode::Enter)),
            [Effect::OpenUrl("https://device".into())]
        );
        assert_eq!(
            press(&mut model, 'c'),
            [Effect::Copy {
                text: "https://device".into(),
                what: "the login URL".into()
            }]
        );
        // Session keys do not leak through the overlay.
        assert_eq!(press(&mut model, 'r'), []);
    }

    fn code_request() -> CodeRequest {
        CodeRequest {
            session: "prod-admin".into(),
            hint: Some("arn:mfa".into()),
        }
    }

    fn open_code_prompt(model: &mut Model) {
        press(model, 'G');
        press(model, 'r');
        model.update(Msg::ActDone {
            id: id("prod-admin"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::NeedsCode(code_request()),
        });
    }

    #[test]
    fn a_code_is_typed_submitted_and_a_wrong_one_can_be_corrected_in_place() {
        let mut model = model();
        open_code_prompt(&mut model);
        for c in "12x3456789".chars() {
            press(&mut model, c);
        }
        assert_eq!(model.code.as_ref().unwrap().input, "123456");
        model.update(key(KeyCode::Backspace));
        press(&mut model, '0');

        let effects = model.update(key(KeyCode::Enter));
        let codes = Codes::from([("prod-admin".to_string(), "123450".to_string())]);
        assert_eq!(
            effects,
            [Effect::Act {
                id: id("prod-admin"),
                action: Action::Refresh,
                codes,
                allow_login: true
            }]
        );
        // Keys are ignored while the code is being checked.
        press(&mut model, '9');
        assert_eq!(model.code.as_ref().unwrap().input, "123450");

        model.update(Msg::ActDone {
            id: id("prod-admin"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::NeedsCode(code_request()),
        });
        let code = model.code.as_ref().unwrap();
        assert_eq!((code.input.as_str(), code.submitting), ("", false));
        assert_eq!(code.error.as_deref(), Some("that code was not accepted"));

        press(&mut model, '1');
        model.update(key(KeyCode::Enter));
        model.update(Msg::ActDone {
            id: id("prod-admin"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::Done("Refreshed prod-admin".into()),
        });
        assert!(model.code.is_none());
    }

    #[test]
    fn an_empty_code_is_not_submitted_and_escape_cancels() {
        let mut model = model();
        open_code_prompt(&mut model);
        assert_eq!(model.update(key(KeyCode::Enter)), []);
        model.update(key(KeyCode::Esc));
        assert!(model.code.is_none());
        assert_eq!(toast(&model), "Cancelled");
    }

    #[test]
    fn a_failure_after_a_code_closes_the_prompt_and_explains() {
        let mut model = model();
        open_code_prompt(&mut model);
        press(&mut model, '1');
        model.update(key(KeyCode::Enter));
        model.update(Msg::ActDone {
            id: id("prod-admin"),
            action: Action::Refresh,
            allow_login: true,
            outcome: Outcome::Failed("cannot assume role".into()),
        });
        assert!(model.code.is_none());
        assert_eq!(toast(&model), "prod-admin: cannot assume role");
    }

    #[test]
    fn space_keeps_a_session_alive_and_renews_it_straight_away() {
        let mut model = model();
        let effects = press(&mut model, ' ');
        assert!(model.sessions[0].kept);
        assert_eq!(model.settings.keep, ["aws:dev"]);
        assert_eq!(
            effects,
            [
                Effect::SaveSettings(model.settings.clone()),
                Effect::KeepAlive
            ]
        );

        let effects = press(&mut model, 'a');
        assert!(!model.sessions[0].kept);
        assert_eq!(effects, [Effect::SaveSettings(model.settings.clone())]);
    }

    #[test]
    fn the_keep_alive_pass_runs_at_start_and_then_every_thirty_seconds() {
        let mut model = model();
        assert_eq!(model.update(Msg::Tick(now())), [Effect::KeepAlive]);
        assert_eq!(
            model.update(Msg::Tick(now() + SignedDuration::from_secs(29))),
            []
        );
        assert_eq!(
            model.update(Msg::Tick(now() + SignedDuration::from_secs(30))),
            [Effect::KeepAlive]
        );
    }

    #[test]
    fn a_pass_updates_the_list_and_notifies_of_logins_when_allowed() {
        let mut model = model();
        let pass = || Pass {
            sessions: vec![session("dev", Status::NeedsLogin)],
            renewed: vec![id("prod")],
            logins_due: vec!["dev".into()],
        };
        assert_eq!(
            model.update(Msg::Pass(pass())),
            [Effect::Notify("dev".into())]
        );
        assert_eq!(model.sessions.len(), 1);
        assert_eq!(toast(&model), "Renewed prod");

        model.settings.notifications = false;
        assert_eq!(model.update(Msg::Pass(pass())), []);
    }

    #[test]
    fn messages_clear_themselves_but_work_in_flight_stays_announced() {
        let mut model = model();
        model.update(Msg::Tick(now()));
        model.update(Msg::Copied {
            what: "“dev”".into(),
            ok: true,
        });
        assert_eq!(toast(&model), "Copied “dev”");
        model.update(Msg::Tick(now() + SignedDuration::from_secs(3)));
        assert!(model.toast.is_some());
        model.update(Msg::Tick(now() + SignedDuration::from_secs(4)));
        assert!(model.toast.is_none());

        press(&mut model, 'r');
        model.update(Msg::Tick(now() + SignedDuration::from_secs(60)));
        assert_eq!(toast(&model), "Refreshing dev…");
    }

    #[test]
    fn copying_the_name_needs_no_credentials() {
        let mut model = model();
        assert_eq!(
            press(&mut model, 'y'),
            [Effect::Copy {
                text: "dev".into(),
                what: "“dev”".into()
            }]
        );
        model.update(Msg::Copied {
            what: "x".into(),
            ok: false,
        });
        assert!(toast(&model).starts_with("Copy failed"));
    }

    #[test]
    fn enter_opens_details_only_when_they_are_not_already_beside_the_list() {
        let mut model = model();
        model.update(key(KeyCode::Enter));
        assert_eq!(model.screen, Screen::Details);
        // The session keys work from details too.
        assert_eq!(press(&mut model, 'r').len(), 1);
        model.update(Msg::Resized { wide: true });
        assert_eq!(model.screen, Screen::List);
        model.update(key(KeyCode::Enter));
        assert_eq!(model.screen, Screen::List);
    }

    #[test]
    fn help_closes_on_any_key_and_settings_save_each_change() {
        let mut model = model();
        press(&mut model, '?');
        assert_eq!(model.screen, Screen::Help);
        assert_eq!(press(&mut model, 'x'), []);
        assert_eq!(model.screen, Screen::List);

        press(&mut model, 's');
        let effects = press(&mut model, ' ');
        assert!(!model.settings.notifications);
        assert_eq!(effects, [Effect::SaveSettings(model.settings.clone())]);

        press(&mut model, 'j');
        press(&mut model, 'j');
        assert_eq!(model.screen, Screen::Settings { cursor: 1 });
        model.update(key(KeyCode::Right));
        assert_eq!(model.settings.lead_minutes, 6);
        // Arrow keys on the toggle row change nothing, so nothing is saved.
        press(&mut model, 'k');
        assert_eq!(model.update(key(KeyCode::Right)), []);
        model.update(key(KeyCode::Esc));
        assert_eq!(model.screen, Screen::List);
    }

    #[test]
    fn q_closes_help_instead_of_quitting() {
        let mut model = model();
        press(&mut model, '?');
        assert_eq!(press(&mut model, 'q'), []);
        assert_eq!(model.screen, Screen::List);
    }

    #[test]
    fn l_opens_details_and_h_goes_back_like_the_arrows() {
        let mut model = model();
        press(&mut model, 'l');
        assert_eq!(model.screen, Screen::Details);
        press(&mut model, 'h');
        assert_eq!(model.screen, Screen::List);
        model.update(key(KeyCode::Right));
        assert_eq!(model.screen, Screen::Details);
        model.update(key(KeyCode::Left));
        assert_eq!(model.screen, Screen::List);
    }

    #[test]
    fn the_arrows_move_while_filtering_and_ctrl_u_clears_the_filter() {
        let mut model = model();
        press(&mut model, '/');
        press(&mut model, 'p');
        assert_eq!(model.visible().len(), 2);
        model.update(key(KeyCode::Down));
        assert_eq!(model.cursor, 1);
        model.update(key(KeyCode::Down));
        assert_eq!(model.cursor, 1);
        model.update(key(KeyCode::Up));
        assert_eq!(model.cursor, 0);
        model.update(Msg::Key(KeyEvent::new(
            KeyCode::Char('u'),
            KeyModifiers::CONTROL,
        )));
        assert!(model.filter.is_empty());
        assert!(model.filtering);
    }

    #[test]
    fn quitting_works_from_the_list_and_with_ctrl_c_anywhere() {
        let mut model = model();
        assert_eq!(press(&mut model, 'q'), [Effect::Quit]);
        open_code_prompt(&mut model);
        assert_eq!(press(&mut model, 'q'), []);
        assert_eq!(
            model.update(Msg::Key(KeyEvent::new(
                KeyCode::Char('c'),
                KeyModifiers::CONTROL
            ))),
            [Effect::Quit]
        );
    }

    fn choices(labels: &[&str]) -> Vec<Choice> {
        labels
            .iter()
            .map(|l| Choice {
                value: l.to_lowercase(),
                label: l.to_string(),
                hint: Some(format!("id-{l}")),
            })
            .collect()
    }

    fn choose_step(labels: &[&str]) -> Msg {
        Msg::AddStep {
            provider: "aws".into(),
            step: Step::Choose {
                title: "Choose".into(),
                choices: choices(labels),
            },
        }
    }

    #[test]
    fn the_add_wizard_filters_as_you_type_and_answers_with_the_chosen_value() {
        let mut model = model();
        assert_eq!(press(&mut model, 'n'), [Effect::AddStart]);
        assert_eq!(model.add, Some(AddView::Loading));
        model.update(choose_step(&["Dev", "Prod", "Production-EU"]));

        for c in "pro".chars() {
            press(&mut model, c);
        }
        model.update(key(KeyCode::Down));
        model.update(key(KeyCode::Down));
        assert_eq!(
            model.update(key(KeyCode::Enter)),
            [Effect::AddAdvance(Some("production-eu".into()))]
        );
        assert_eq!(model.add, Some(AddView::Loading));
    }

    #[test]
    fn the_add_wizard_moves_with_ctrl_n_and_ctrl_p_and_clears_with_ctrl_u() {
        let ctrl = |c| Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let mut model = model();
        press(&mut model, 'n');
        model.update(choose_step(&["Dev", "Prod", "Production-EU"]));
        press(&mut model, 'x');
        model.update(ctrl('u'));
        assert!(matches!(&model.add, Some(AddView::Choose { filter, .. }) if filter.is_empty()));
        model.update(ctrl('n'));
        model.update(ctrl('n'));
        model.update(ctrl('p'));
        assert_eq!(
            model.update(key(KeyCode::Enter)),
            [Effect::AddAdvance(Some("prod".into()))]
        );
    }

    #[test]
    fn escape_in_the_wizard_clears_a_filter_before_going_back() {
        let mut model = model();
        press(&mut model, 'n');
        model.update(choose_step(&["Dev", "Prod"]));
        press(&mut model, 'd');
        assert_eq!(model.update(key(KeyCode::Esc)), []);
        assert!(matches!(&model.add, Some(AddView::Choose { filter, .. }) if filter.is_empty()));
        assert_eq!(model.update(key(KeyCode::Esc)), [Effect::AddBack]);
        model.update(Msg::AddClosed);
        assert!(model.add.is_none());
    }

    #[test]
    fn a_name_is_checked_as_it_is_typed_and_a_bad_one_cannot_be_saved() {
        let mut model = model();
        press(&mut model, 'n');
        let effects = model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::Input {
                title: "Name it".into(),
                default: "prod-admin".into(),
                summary: Vec::new(),
            },
        });
        assert_eq!(effects, [Effect::AddCheck("prod-admin".into())]);

        assert_eq!(
            press(&mut model, '!'),
            [Effect::AddCheck("prod-admin!".into())]
        );
        model.update(Msg::AddChecked(Err(
            "use letters, digits, . _ - or @".into()
        )));
        assert_eq!(model.update(key(KeyCode::Enter)), []);

        model.update(key(KeyCode::Backspace));
        model.update(Msg::AddChecked(Ok(Some(
            "prod-admin already exists".into(),
        ))));
        // A warning does not block.
        assert_eq!(
            model.update(key(KeyCode::Enter)),
            [Effect::AddAdvance(Some("prod-admin".into()))]
        );

        let effects = model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::Done("Added prod-admin".into()),
        });
        assert_eq!(effects, [Effect::AddClose, Effect::Reload]);
        assert!(model.add.is_none());
        assert_eq!(toast(&model), "Added prod-admin");
    }

    #[test]
    fn the_wizard_logs_in_when_it_must_and_resumes_where_it_was() {
        let mut model = model();
        press(&mut model, 'n');
        let effects = model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::NeedsLogin(request("main")),
        });
        assert_eq!(
            effects,
            [Effect::BeginLogin {
                generation: 1,
                provider: "aws".into(),
                request: request("main")
            }]
        );
        assert_eq!(
            model.update(Msg::LoginFinished {
                generation: 1,
                result: Ok(())
            }),
            [Effect::AddAdvance(None)]
        );
        assert_eq!(model.add, Some(AddView::Loading));
    }

    #[test]
    fn cancelling_the_wizards_login_leaves_the_wizard_too() {
        let mut model = model();
        press(&mut model, 'n');
        model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::NeedsLogin(request("main")),
        });
        assert_eq!(
            model.update(key(KeyCode::Esc)),
            [Effect::CancelLogin, Effect::AddClose]
        );
        assert!(model.add.is_none() && model.login.is_none());
        // A step that arrives after closing is ignored rather than reopening it.
        model.update(choose_step(&["Dev"]));
        assert!(model.add.is_none());
    }

    #[test]
    fn a_dead_end_in_the_wizard_is_shown_until_any_key() {
        let mut model = model();
        press(&mut model, 'n');
        model.update(Msg::AddStep {
            provider: "aws".into(),
            step: Step::Failed("no portal".into()),
        });
        assert_eq!(model.add, Some(AddView::Failed("no portal".into())));
        assert_eq!(press(&mut model, 'x'), [Effect::AddClose]);
        assert!(model.add.is_none());
    }
}
