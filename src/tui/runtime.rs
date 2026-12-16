//! The dashboard's event loop: it owns the terminal, turns keys and worker
//! results into messages for the model, and carries out the effects the model
//! asks for. Anything slow runs on a worker thread and reports back as a
//! message, so the screen never freezes on the network.

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use jiff::Timestamp;
use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};

use super::model::{Action, Effect, Model, Msg, Outcome};
use super::view::{self, WIDE_WIDTH};
use crate::app::App;
use crate::core::keeper::Keeper;
use crate::core::provider::{Acquired, AddFlow, Codes, Mode, Provider, Step};
use crate::core::session::SessionId;
use crate::core::settings::{Settings, SettingsStore};
use crate::os;

/// How long to wait for a key before redrawing anyway. Short enough for the
/// countdowns and spinners to move, long enough to idle at almost no cost.
const FRAME: Duration = Duration::from_millis(100);

type SharedFlow = Arc<Mutex<Box<dyn AddFlow>>>;

struct Runtime {
    keeper: Arc<Keeper>,
    store: SettingsStore,
    settings: Settings,
    tx: Sender<Msg>,
    /// Set to stop the login currently waiting on the user.
    cancel_login: Arc<AtomicBool>,
    keep_alive_running: Arc<AtomicBool>,
    /// The add-session wizard in progress, with the provider that owns it.
    add: Option<(String, SharedFlow)>,
}

pub fn run(app: App) -> io::Result<()> {
    let mut terminal = ratatui::try_init()?;
    let result = event_loop(&mut terminal, app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: App) -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    let settings = app.store.load();
    let mut model = Model::new(settings.clone(), Timestamp::now());
    let mut runtime = Runtime {
        keeper: Arc::new(app.keeper),
        store: app.store,
        settings,
        tx,
        cancel_login: Arc::default(),
        keep_alive_running: Arc::default(),
        add: None,
    };

    runtime.perform(Effect::Reload);
    let mut pending = vec![Msg::Resized {
        wide: terminal.size()?.width >= WIDE_WIDTH,
    }];

    loop {
        pending.push(Msg::Tick(Timestamp::now()));
        pending.extend(rx.try_iter());
        for msg in pending.drain(..) {
            for effect in model.update(msg) {
                if effect == Effect::Quit {
                    return Ok(());
                }
                runtime.perform(effect);
            }
        }

        terminal.draw(|frame| view::draw(frame, &model))?;

        if event::poll(FRAME)? {
            match event::read()? {
                // Some terminals report releases and repeats too; one press is one key.
                Event::Key(key) if key.kind == KeyEventKind::Press => pending.push(Msg::Key(key)),
                Event::Resize(width, _) => pending.push(Msg::Resized {
                    wide: width >= WIDE_WIDTH,
                }),
                _ => {}
            }
        }
    }
}

impl Runtime {
    /// Run something slow off the UI thread; whatever it returns is delivered
    /// to the model as a message.
    fn spawn(&self, work: impl FnOnce() -> Option<Msg> + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            if let Some(msg) = work() {
                let _ = tx.send(msg);
            }
        });
    }

    fn perform(&mut self, effect: Effect) {
        match effect {
            Effect::Quit => {}
            Effect::Reload => {
                let (keeper, settings) = (Arc::clone(&self.keeper), self.settings.clone());
                self.spawn(move || {
                    Some(Msg::Sessions(keeper.snapshot(&settings, Timestamp::now())))
                });
            }
            Effect::KeepAlive => {
                // A pass that is still on the network must not be doubled up.
                if self.keep_alive_running.swap(true, Ordering::SeqCst) {
                    return;
                }
                let (keeper, settings, running) = (
                    Arc::clone(&self.keeper),
                    self.settings.clone(),
                    Arc::clone(&self.keep_alive_running),
                );
                self.spawn(move || {
                    let pass = keeper.tick(&settings, Timestamp::now());
                    running.store(false, Ordering::SeqCst);
                    Some(Msg::Pass(pass))
                });
            }
            Effect::Act {
                id,
                action,
                codes,
                allow_login,
            } => {
                let keeper = Arc::clone(&self.keeper);
                self.spawn(move || {
                    let outcome = act(&keeper, &id, action, &codes);
                    Some(Msg::ActDone {
                        id,
                        action,
                        allow_login,
                        outcome,
                    })
                });
            }
            Effect::BeginLogin {
                generation,
                provider,
                request,
            } => {
                // Each login gets its own flag, so cancelling this one can
                // never stop the next.
                self.cancel_login.store(true, Ordering::SeqCst);
                self.cancel_login = Arc::default();
                let cancelled = Arc::clone(&self.cancel_login);
                let Some(provider) = self.keeper.provider(&provider).cloned() else {
                    return;
                };
                let tx = self.tx.clone();
                self.spawn(move || {
                    let (prompt, complete) = match provider.begin_login(&request, Timestamp::now())
                    {
                        Ok(started) => started,
                        Err(error) => {
                            return Some(Msg::LoginStarted {
                                generation,
                                result: Err(error),
                            });
                        }
                    };
                    let _ = tx.send(Msg::LoginStarted {
                        generation,
                        result: Ok(prompt),
                    });
                    let result = complete(&mut |pause| sleep_unless(&cancelled, pause));
                    Some(Msg::LoginFinished { generation, result })
                });
            }
            Effect::CancelLogin => self.cancel_login.store(true, Ordering::SeqCst),
            Effect::Copy { text, what } => self.spawn(move || {
                Some(Msg::Copied {
                    ok: os::copy_to_clipboard(&text),
                    what,
                })
            }),
            Effect::OpenUrl(url) => os::open_browser(&url),
            Effect::SaveSettings(settings) => {
                // Best effort: a read-only home must not take the dashboard down.
                let _ = self.store.save(&settings);
                self.settings = settings;
            }
            Effect::Notify(label) => os::notify("stayin", &format!("{label} needs a login")),
            Effect::AddStart => {
                let offer = self
                    .keeper
                    .providers()
                    .iter()
                    .find_map(|p| p.add_flow().map(|flow| (p.id().to_string(), flow)));
                match offer {
                    Some((provider, flow)) => {
                        self.add = Some((provider, Arc::new(Mutex::new(flow))));
                        self.advance(None);
                    }
                    None => {
                        let step = Step::Failed("No provider can add sessions yet.".to_string());
                        let _ = self.tx.send(Msg::AddStep {
                            provider: String::new(),
                            step,
                        });
                    }
                }
            }
            Effect::AddAdvance(answer) => self.advance(answer),
            Effect::AddBack => {
                let Some((provider, flow)) = self.add.clone() else {
                    return;
                };
                self.spawn(move || {
                    let mut flow = flow.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    if flow.back() {
                        Some(Msg::AddStep {
                            provider,
                            step: flow.step(Timestamp::now()),
                        })
                    } else {
                        Some(Msg::AddClosed)
                    }
                });
            }
            Effect::AddCheck(value) => {
                // Skipped while a step is loading: the check would only block
                // the UI behind it, and the next keystroke asks again.
                if let Some((_, flow)) = &self.add
                    && let Ok(flow) = flow.try_lock()
                {
                    let _ = self.tx.send(Msg::AddChecked(flow.check(&value)));
                }
            }
            Effect::AddClose => self.add = None,
        }
    }

    /// Answer the wizard's current step, if there is an answer, and load the next.
    fn advance(&self, answer: Option<String>) {
        let Some((provider, flow)) = self.add.clone() else {
            return;
        };
        let tx = self.tx.clone();
        self.spawn(move || {
            let mut flow = flow.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(answer) = answer
                && let Err(message) = flow.answer(&answer)
            {
                let _ = tx.send(Msg::AddRejected(message));
            }
            Some(Msg::AddStep {
                provider,
                step: flow.step(Timestamp::now()),
            })
        });
    }
}

/// Sleep in short slices so a cancelled login stops promptly. False once cancelled.
fn sleep_unless(cancelled: &AtomicBool, pause: Duration) -> bool {
    const SLICE: Duration = Duration::from_millis(100);
    let mut left = pause;
    while !left.is_zero() {
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        let step = left.min(SLICE);
        std::thread::sleep(step);
        left -= step;
    }
    !cancelled.load(Ordering::SeqCst)
}

/// Carry out an action on a session, start to finish.
fn act(keeper: &Keeper, id: &SessionId, action: Action, codes: &Codes) -> Outcome {
    let mode = if action == Action::Refresh {
        Mode::Refresh
    } else {
        Mode::Ensure
    };
    let material = match keeper.acquire(id, mode, codes, Timestamp::now()) {
        Acquired::Ready(material) => material,
        Acquired::NeedsLogin(request) => return Outcome::NeedsLogin(request),
        Acquired::NeedsCode(request) => return Outcome::NeedsCode(request),
        Acquired::Failed(error) => return Outcome::Failed(error),
    };
    let name = &id.name;
    match action {
        Action::Refresh => Outcome::Done(format!("Refreshed {name}")),
        Action::CopyEnv if os::copy_to_clipboard(&material.export_block()) => {
            Outcome::Done(format!("Copied export lines for {name}"))
        }
        Action::CopyEnv => Outcome::Failed("no clipboard tool available".to_string()),
        Action::Console => match keeper
            .provider(&id.provider)
            .and_then(|p: &Arc<dyn Provider>| p.console_url(&material))
        {
            Some(Ok(url)) => {
                os::open_browser(&url);
                Outcome::Done(format!("Opened the console for {name}"))
            }
            Some(Err(error)) => Outcome::Failed(error),
            None => Outcome::Failed("this provider has no web console".to_string()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cancelled_wait_stops_early_and_an_untouched_one_runs_out() {
        let cancelled = AtomicBool::new(false);
        assert!(sleep_unless(&cancelled, Duration::from_millis(5)));
        cancelled.store(true, Ordering::SeqCst);
        let started = std::time::Instant::now();
        assert!(!sleep_unless(&cancelled, Duration::from_secs(30)));
        assert!(started.elapsed() < Duration::from_secs(1));
    }
}
