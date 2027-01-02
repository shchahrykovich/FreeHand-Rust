//! One conversation driven from a window: it opens or starts a session, runs each turn in a worker thread, and
//! hands the agent's events back to the window's thread through a channel.
//!
//! The agent is moved into the worker for the turn and comes back when the turn ends, so the window never waits on
//! it. While a turn runs, a message is queued for the model (the runtime delivers it at the next step) and Stop
//! cancels the turn. Nothing here draws; src/gui shows a `Chat`.

use crate::cli::record_message;
use crate::conversation::Conversation;
use crate::questions::Questions;
use crate::render;
use crate::runtime::agent::{default_config, Agent, Shared, TurnError};
use crate::runtime::providers::RESPONSES;
use crate::session;
use crate::util;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;

/// Called from the worker thread when there is something new, e.g. to ask the window to repaint.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

enum Msg {
    Event(String, Value),
    Done(Box<Agent>, Result<(String, String), TurnError>),
}

/// Write keys of the agent's config to the session's config.json, so a resumed session keeps them.
pub fn save_config(agent: &Agent, dir: &Path, keys: &[&str]) {
    let path = dir.join("config.json");
    let mut data = util::read_json(&path).unwrap_or(json!({}));
    for k in keys {
        data[*k] = agent.cfg.get(*k).cloned().unwrap_or(Value::Null);
    }
    let _ = util::write_json_ascii(&path, &data);
}

/// Switch a session to another model. With a gateway (the session's own: its settings were saved with it) the model's
/// name picks the API; otherwise the session stays on its own API. The default model of new sessions changes too when
/// they use the same API.
pub fn switch_model(agent: &mut Agent, dir: &Path, model: &str) -> Result<(), String> {
    let target = match agent.cfg.get("gateway").and_then(Value::as_object).filter(|gw| !gw.is_empty()) {
        Some(gw) => session::gateway_route(model, gw)?,
        None => Map::new(),
    };
    let provider = target.get("provider").and_then(Value::as_str).unwrap_or(agent.provider.name()).to_string();
    let mut settings = session::model_changes(&agent.cfg, model);
    settings.extend(target.into_iter().filter(|(k, _)| k != "provider"));
    if provider != agent.provider.name() {
        agent.switch_api(model, &provider, settings)?;
    } else {
        agent.cfg.insert("model".into(), json!(model));
        agent.cfg.extend(settings);
    }
    save_config(
        agent,
        dir,
        &["model", "provider", "api_base", "context_window", "reasoning_effort", "api_key_env", "auth"],
    );
    let defaults = session::load_settings();
    if defaults.get("provider").and_then(Value::as_str).unwrap_or(RESPONSES) == agent.provider.name() {
        let _ = session::save_setting("model", json!(model));
    }
    Ok(())
}

fn offered(cfg: &Map<String, Value>, level: &str) -> Result<(), String> {
    let efforts = session::model_efforts(cfg);
    if efforts.contains(&level) {
        return Ok(());
    }
    Err(format!("Choose one of: {}.", efforts.join(", ")))
}

/// Set a session's reasoning effort, and the default of new sessions.
pub fn set_effort(agent: &mut Agent, dir: &Path, level: &str) -> Result<(), String> {
    offered(&agent.cfg, level)?;
    agent.cfg.insert("reasoning_effort".into(), json!(level));
    save_config(agent, dir, &["reasoning_effort"]);
    let _ = session::save_setting("reasoning_effort", json!(level));
    Ok(())
}

pub struct Chat {
    /// The session folder; None for a new conversation until its first message.
    pub dir: Option<PathBuf>,
    /// The folder the model works in.
    pub cwd: PathBuf,
    /// Started in a project folder (the sidebar groups it there).
    pub project: bool,
    pub conv: Conversation,
    /// The session's config as of the last turn: model, effort, provider.
    pub cfg: Map<String, Value>,
    /// "gpt-6.1-sol · high · context 1.0K/500.0K (0%) · …" after a turn.
    pub status: String,
    pub title: String,
    /// Messages queued while the model works, until the runtime delivers them.
    pub queued: Vec<String>,
    /// Queued messages of a turn that ended without taking them, for the message box.
    pub returned: Vec<String>,
    /// What the model asked the person and has no answer to yet.
    pub questions: Arc<Questions>,
    /// When the running turn started (seconds since the epoch).
    pub started: Option<f64>,
    agent: Option<Agent>,
    shared: Option<Arc<Shared>>,
    rx: Option<Receiver<Msg>>,
    /// Wakes the window; kept for a turn that starts by itself.
    notify: Option<Notify>,
    /// Model and effort chosen before the session exists.
    overrides: Map<String, Value>,
    /// Why the settings give no config to a new conversation.
    unusable: Option<String>,
    /// The next message is the session's first: it carries the context block.
    fresh: bool,
    /// In no folder: the first message gives the session a workspace of its own.
    loose: bool,
}

impl Chat {
    /// A new conversation in *cwd*; the session is created by the first message.
    pub fn new_in(cwd: &Path, project: bool) -> Chat {
        Chat::new_with(cwd, project, Map::new())
    }

    /// A new conversation with settings of its own (model, effort, API), as `freehand --model …` gives them.
    pub fn new_with(cwd: &Path, project: bool, overrides: Map<String, Value>) -> Chat {
        let (cfg, unusable) = match session::new_config(cwd, true, &overrides) {
            Ok(cfg) => (cfg, None),
            Err(e) => (overrides.clone(), Some(e)),
        };
        Chat {
            dir: None,
            cwd: cwd.to_path_buf(),
            project,
            conv: Conversation::default(),
            cfg,
            status: String::new(),
            title: String::new(),
            queued: vec![],
            returned: vec![],
            questions: Arc::default(),
            started: None,
            agent: None,
            shared: None,
            rx: None,
            notify: None,
            overrides,
            unusable,
            fresh: true,
            loose: false,
        }
    }

    /// A new conversation in no folder, as the Python window's "No project": its session works in
    /// $FREEHAND_HOME/workspaces/<id>, made with the session.
    pub fn new_loose(overrides: Map<String, Value>) -> Chat {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        let mut chat = Chat::new_with(&home, false, overrides);
        chat.loose = true;
        chat
    }

    /// A conversation in no folder, not sent yet.
    pub fn is_loose(&self) -> bool {
        self.loose
    }

    /// An existing session, to read and to go on with.
    pub fn open(dir: &Path) -> Result<Chat, String> {
        let mut agent = Agent::new(dir).map_err(|e| e.to_string())?;
        agent.log_to_stderr = false;
        agent.login_hint = "Settings › Sign in".into();
        let questions = Arc::new(Questions::default());
        agent.user_input = Some(questions.clone());
        agent.start()?;
        session::apply_conversation_settings(&mut agent);
        let info = session::info(dir);
        let cwd = info.as_ref().and_then(|i| i.cwd()).map(PathBuf::from).unwrap_or_else(|| dir.to_path_buf());
        let project = info.as_ref().map(|i| i.project().is_some()).unwrap_or(false);
        let title = info.map(|i| i.title).unwrap_or_default();
        let fresh = agent.items.is_empty();
        let status = if fresh { String::new() } else { render::status_text(&agent) };
        Ok(Chat {
            dir: Some(dir.to_path_buf()),
            cwd,
            project,
            conv: Conversation::load(dir),
            cfg: agent.cfg.clone(),
            status,
            title,
            queued: vec![],
            returned: vec![],
            questions,
            started: None,
            shared: Some(agent.shared.clone()),
            agent: Some(agent),
            rx: None,
            notify: None,
            overrides: Map::new(),
            unusable: None,
            fresh,
            loose: false,
        })
    }

    pub fn busy(&self) -> bool {
        self.rx.is_some()
    }

    pub fn model(&self) -> String {
        self.cfg.get("model").and_then(Value::as_str).unwrap_or("").to_string()
    }

    pub fn effort(&self) -> String {
        self.cfg.get("reasoning_effort").and_then(Value::as_str).unwrap_or("").to_string()
    }

    pub fn provider(&self) -> String {
        self.cfg.get("provider").and_then(Value::as_str).unwrap_or(RESPONSES).to_string()
    }

    /// Why a call would fail now (no sign-in, no key), for a banner.
    pub fn credentials_problem(&self) -> Option<String> {
        match &self.unusable {
            Some(_) => None, // the config that would say it is missing
            None => session::credentials_problem(&self.cfg),
        }
    }

    /// What is wrong with the settings of a conversation that is not started yet.
    pub fn settings_problem(&self) -> Option<&str> {
        self.unusable.as_deref()
    }

    /// Take the settings and *overrides* for a conversation that is not started yet.
    fn configure(&mut self, overrides: Map<String, Value>) -> Result<(), String> {
        self.cfg = session::new_config(&self.cwd, true, &overrides)?;
        self.overrides = overrides;
        self.unusable = None;
        Ok(())
    }

    /// Send a message: start a turn, or queue the message while one runs.
    pub fn send(&mut self, text: &str, notify: Notify) -> Result<(), String> {
        let text = text.trim();
        if text.is_empty() {
            return Ok(());
        }
        if self.busy() {
            if let Some(shared) = &self.shared {
                shared.queue_message(text, vec![]);
                self.queued.push(text.to_string());
            }
            return Ok(());
        }
        if self.dir.is_none() {
            if self.unusable.is_some() {
                self.configure(self.overrides.clone())?; // the person may have mended the file since
            }
            let cwd = (!self.loose).then_some(self.cwd.as_path());
            // The config shown under the message box: another window can have changed the defaults since.
            let mut shown = self.cfg.clone();
            let config = |cwd: &Path| {
                shown.insert("workdir".into(), json!(cwd.to_string_lossy()));
                shown
            };
            let d = session::create_with(cwd, true, self.project, config).map_err(|e| e.to_string())?;
            let opened = Chat::open(&d)?;
            let conv = std::mem::take(&mut self.conv);
            *self = opened;
            self.conv = conv;
        }
        let dir = self.dir.clone().unwrap();
        let mut agent = self.agent.take().ok_or("the session is not open")?;
        session::apply_conversation_settings(&mut agent);
        let mut body = text.to_string();
        if self.fresh {
            let trusted = agent.cfg.get("project_instructions") != Some(&json!(false));
            body = session::context_block(&self.cwd, 40000, trusted) + &body;
            self.fresh = false;
        }
        record_message(&dir, agent.items.len(), text);
        if self.title.is_empty() {
            self.title = session::clip_title(text.lines().next().unwrap_or(""), 80);
        }
        self.conv.sent(text, false);
        self.work(agent, notify, move |agent| agent.submit(&body, vec![], true));
        Ok(())
    }

    /// The turn whose model request failed, while "Try again" can go on from it.
    pub fn failed_turn(&self) -> Option<i64> {
        let agent = self.agent.as_ref()?;
        agent.meta.get("turn").and_then(Value::as_i64).filter(|turn| agent.can_resume(*turn))
    }

    /// What failed in that turn was the summary that should have made room for the request.
    pub fn summary_failed(&self) -> bool {
        self.agent.as_ref().is_some_and(Agent::summary_can_be_retried)
    }

    /// "Try again": retry the request that failed at *turn* with the saved conversation. It adds no message, and a
    /// second click is never queued as one.
    pub fn resume(&mut self, turn: i64, notify: Notify) -> Result<(), String> {
        let mut agent = self.agent.take().ok_or("This waits until the model is done.")?;
        agent.sync(); // another window may have gone on with the session
        if !agent.can_resume(turn) {
            self.agent = Some(agent);
            return Err("This failed request is no longer current.".into());
        }
        session::apply_conversation_settings(&mut agent);
        self.work(agent, notify, move |agent| agent.resume(turn));
        Ok(())
    }

    /// Run a turn in a worker thread, which gives the agent back when it is over.
    fn work(
        &mut self,
        mut agent: Agent,
        notify: Notify,
        turn: impl FnOnce(&mut Agent) -> Result<(String, String), TurnError> + Send + 'static,
    ) {
        self.started = Some(util::now());
        self.notify = Some(notify.clone());
        self.questions.on_change(notify.clone());
        let (tx, rx) = mpsc::channel();
        let events = tx.clone();
        let wake = notify.clone();
        agent.observer = Some(Box::new(move |kind, data| {
            let _ = events.send(Msg::Event(kind.to_string(), data.clone()));
            wake();
        }));
        self.shared = Some(agent.shared.clone());
        self.rx = Some(rx);
        std::thread::spawn(move || {
            let result = turn(&mut agent);
            agent.observer = None;
            let _ = tx.send(Msg::Done(Box::new(agent), result));
            notify();
        });
    }

    /// Stop the running turn; the command it runs is killed, and its questions are dismissed.
    pub fn stop(&self) {
        if let (true, Some(shared)) = (self.busy(), &self.shared) {
            shared.cancel();
            self.questions.clear();
        }
    }

    /// Answer the model's questions, or skip them (None). An answer the model does not wait for goes to it as a
    /// message: into the running turn, or as the start of a new one.
    pub fn answer(&mut self, id: &str, answers: Option<Vec<String>>, notify: Notify) -> Result<(), String> {
        if self.stopping() {
            return Err("This turn is stopping.".into());
        }
        if let Some((request, text)) = self.questions.answer(id, answers.as_deref())? {
            if let Err(e) = self.send(&text, notify) {
                self.questions.restore(request);
                return Err(e);
            }
        }
        Ok(())
    }

    /// The person pressed Stop and the turn has not ended yet.
    pub fn stopping(&self) -> bool {
        self.busy() && self.shared.as_ref().is_some_and(|s| s.is_cancelled())
    }

    /// The model works on nothing until the person answers.
    pub fn waits_for_answer(&self) -> bool {
        self.busy() && self.questions.pending().iter().any(|q| q.wait)
    }

    /// Sent after the model's last step: the first waiting message starts the next turn, which takes the others too.
    fn send_waiting(&mut self) {
        if self.queued.is_empty() {
            return;
        }
        let text = self.queued.remove(0);
        if let (Some(shared), Some(notify)) = (self.shared.clone(), self.notify.clone()) {
            shared.withdraw_pending(&text);
            if self.send(&text, notify).is_ok() {
                return;
            }
        }
        self.returned.push(text);
        self.return_waiting();
    }

    /// Withdraw the messages the turn never took, in the order they were sent, so that they do not go out with the
    /// next prompt.
    fn return_waiting(&mut self) {
        for text in std::mem::take(&mut self.queued) {
            if self.shared.as_ref().is_some_and(|s| s.unqueue(&text)) {
                self.returned.push(text);
            }
        }
    }

    /// Take what the worker reported. True when something changed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            let Some(rx) = &self.rx else { return changed };
            let msg = match rx.try_recv() {
                Ok(m) => m,
                Err(TryRecvError::Empty) => return changed,
                Err(TryRecvError::Disconnected) => {
                    self.rx = None;
                    self.questions.clear();
                    self.conv.finished("error", "the turn stopped unexpectedly", util::now());
                    return true;
                }
            };
            changed = true;
            match msg {
                Msg::Event(kind, data) => {
                    if kind == "delivered" {
                        let text = data.get("text").and_then(Value::as_str).unwrap_or("");
                        if let Some(i) = self.queued.iter().position(|q| q == text) {
                            self.queued.remove(i);
                        }
                    }
                    self.conv.apply(&kind, &data, util::now());
                }
                Msg::Done(agent, result) => {
                    self.rx = None;
                    self.started = None;
                    let now = util::now();
                    let replied = matches!(&result, Ok((status, _)) if status == "replied" || status == "done");
                    match result {
                        Ok((status, summary)) => self.conv.finished(&status, &summary, now),
                        Err(TurnError::Cancelled) => {
                            self.conv.finished("interrupted", "Interrupted · tell the model what to do instead", now)
                        }
                        Err(e) => self.conv.finished("error", &e.to_string(), now),
                    }
                    self.questions.finish_turn(replied);
                    self.cfg = agent.cfg.clone();
                    self.status = render::status_text(&agent);
                    self.agent = Some(*agent);
                    // Messages the runtime did not deliver before the turn ended are sent as the next turn, unless the
                    // person pressed Stop after the reply was complete.
                    if replied && !self.shared.as_ref().is_some_and(|s| s.is_cancelled()) {
                        self.send_waiting();
                    } else {
                        self.return_waiting();
                    }
                }
            }
        }
    }

    pub fn set_model(&mut self, model: &str) -> Result<(), String> {
        match (self.agent.as_mut(), &self.dir) {
            (Some(agent), Some(dir)) => {
                switch_model(agent, dir, model)?;
                self.cfg = agent.cfg.clone();
            }
            (None, Some(_)) => return Err("Wait until the model has finished, or stop it.".into()),
            (_, None) => {
                let mut overrides = self.overrides.clone();
                overrides.insert("model".into(), json!(model));
                self.configure(overrides.clone())?;
                if self.effort() == "persistent" && !session::model_efforts(&self.cfg).contains(&"persistent") {
                    // chosen for the model before this one
                    overrides.insert("reasoning_effort".into(), default_config()["reasoning_effort"].clone());
                    self.configure(overrides)?;
                }
            }
        }
        Ok(())
    }

    pub fn set_effort(&mut self, level: &str) -> Result<(), String> {
        offered(&self.cfg, level)?;
        match (self.agent.as_mut(), &self.dir) {
            (Some(agent), Some(dir)) => {
                set_effort(agent, dir, level)?;
                self.cfg = agent.cfg.clone();
            }
            (None, Some(_)) => return Err("Wait until the model has finished, or stop it.".into()),
            (_, None) => {
                let mut overrides = self.overrides.clone();
                overrides.insert("reasoning_effort".into(), json!(level));
                self.configure(overrides)?;
            }
        }
        Ok(())
    }
}
