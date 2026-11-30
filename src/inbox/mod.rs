//! The inbox: which agents need Seth, and the one thing each needs. HTTP and process work never
//! runs on the drawing thread.
pub mod actions;
pub mod data;
pub mod resume;
pub mod theme;
pub mod view;

use crate::{
    automations,
    pick::actions::{self as jump, Io},
    seen, ultimate,
};
use anyhow::{Context, Result};
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, KeyboardEnhancementFlags, MouseButton, MouseEventKind,
        PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use data::{Row, Section};
use ratatui::{Terminal, backend::CrosstermBackend, layout::Rect};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::PathBuf,
    sync::mpsc::{Sender, channel},
    thread,
    time::Duration,
};
pub use view::{Action, Hit, Mode};

struct System;
impl Io for System {
    fn http(
        &self,
        method: &str,
        url: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<String> {
        jump::System.http(method, url, headers, body)
    }
    fn run(&self, program: &str, args: &[&str], cwd: Option<&str>) -> Result<String> {
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .env_remove("OSC7577_TOKEN")
            .stdin(std::process::Stdio::null());
        if let Some(cwd) = cwd {
            command.current_dir(cwd);
        }
        let out = command.output()?;
        anyhow::ensure!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}
struct Screen(Terminal<CrosstermBackend<io::Stdout>>);
impl Screen {
    fn new() -> Result<Self> {
        let mut screen = Self(Terminal::new(CrosstermBackend::new(io::stdout()))?);
        execute!(
            screen.0.backend_mut(),
            EnterAlternateScreen,
            EnableMouseCapture,
            PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
            crossterm::cursor::Hide
        )?;
        Ok(screen)
    }
}
impl Drop for Screen {
    fn drop(&mut self) {
        let _ = execute!(
            self.0.backend_mut(),
            PopKeyboardEnhancementFlags,
            DisableMouseCapture,
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = disable_raw_mode();
    }
}
pub enum Message {
    Input(Event),
    Loaded(u64, Result<Vec<Row>, String>),
    /// The connected phone's Rex app, checked with every load.
    Phone(Option<actions::Phone>),
    Activity(u64, String, String),
    Acted(Result<(), String>, Option<Box<Row>>),
    Split(Result<Option<String>, String>),
    /// The highlighted agent's last message: the row's `id()` and the text.
    Detail(String, Option<String>),
    Tick,
}
pub struct App {
    pub rows: Vec<Row>,
    pub selected: usize,
    pub note: String,
    pub mode: Mode,
    pub loading: bool,
    pub busy: bool,
    previous: Option<String>,
    pub hits: Vec<(Rect, Hit)>,
    offset: usize,
    theme: theme::Theme,
    host: String,
    /// When Seth last looked at each agent (`Row::id`).
    seen: BTreeMap<String, u64>,
    /// Last messages fetched, by `Row::id`.
    details: BTreeMap<String, Option<String>>,
    fixture: Option<Fixture>,
    frame: usize,
    generation: u64,
    /// The phone's Rex app, while one is connected: its card gets "Open on <phone>".
    pub phone: Option<actions::Phone>,
}
impl Default for App {
    fn default() -> Self {
        Self {
            rows: vec![],
            selected: 0,
            note: String::new(),
            mode: Mode::Normal,
            loading: false,
            busy: false,
            previous: None,
            hits: vec![],
            offset: 0,
            theme: theme::Theme::new(&[], None, false),
            host: String::new(),
            seen: BTreeMap::new(),
            details: BTreeMap::new(),
            fixture: None,
            frame: 0,
            generation: 0,
            phone: None,
        }
    }
}
/// A recorded set of hubs, for captures and tests: `RTM_INBOX_FIXTURE=<file>`. Rows go through
/// the same folding as live ones; nothing is ever written.
#[derive(Clone, serde::Deserialize)]
pub struct Fixture {
    pub host: String,
    pub hubs: Vec<FixtureHub>,
    /// Last messages by conversation id.
    #[serde(default)]
    pub last: BTreeMap<String, String>,
    /// Current activity lines by conversation id; fixture mode never fetches HTTP.
    #[serde(default)]
    pub working: BTreeMap<String, String>,
    /// Agents already gone to (`Row::id`): their waiting rows show the seen ring, not the dot.
    #[serde(default)]
    pub seen: Vec<String>,
}
#[derive(Clone, serde::Deserialize)]
pub struct FixtureHub {
    pub host: String,
    pub project: String,
    pub url: String,
    #[serde(default)]
    pub board: Value,
    #[serde(default)]
    pub items: Value,
    #[serde(default)]
    pub conversations: Value,
    #[serde(default)]
    pub automations: Value,
    pub error: Option<String>,
}
impl Fixture {
    /// Times in a fixture are minutes before now (negative: from now), so captures stay fresh.
    pub fn rows(&self, now: u64) -> Vec<Row> {
        let mut rows = vec![];
        let ago = |v: &mut Value, keys: &[&str]| {
            if let Some(xs) = v.as_array_mut() {
                for x in xs {
                    for key in keys {
                        if let Some(m) = x[*key].as_i64() {
                            x[*key] = Value::from((now as i64 - m * 60_000).max(0));
                        }
                    }
                }
            }
        };
        for hub in &self.hubs {
            let mut board = hub.board.clone();
            ago(&mut board["messages"], &["at"]);
            let mut items = hub.items.clone();
            ago(&mut items["items"], &["at"]);
            let mut conversations = hub.conversations.clone();
            ago(&mut conversations, &["inputAt"]);
            let mut list = hub.automations.clone();
            ago(&mut list, &["lastFireAt", "nextAt"]);
            rows.extend(data::project(
                &hub.host,
                &hub.project,
                &hub.url,
                data::entries(Some(&board), Some(&items)),
                serde_json::from_value(conversations).unwrap_or_default(),
                automations::parse(&list, now),
                hub.error.clone(),
                now,
            ));
        }
        for row in &mut rows {
            if row.section == Section::Working
                && let Some(line) = row
                    .conversation
                    .and_then(|c| self.working.get(&c.to_string()))
            {
                row.line = data::working_line(line, row.subagents);
            }
        }
        data::sort(&mut rows, &self.host);
        rows
    }
}
/// The keys `App::key` handles, from bytes typed before the event reader started: printable
/// ASCII, enter, esc, the up and down arrows and ctrl+n/ctrl+p.
pub fn early_keys(bytes: &[u8]) -> Vec<KeyEvent> {
    let mut keys = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let (code, modifiers, len) = match (bytes[i], bytes.get(i + 1), bytes.get(i + 2)) {
            (0x1b, Some(b'[' | b'O'), Some(b'A')) => (KeyCode::Up, KeyModifiers::NONE, 3),
            (0x1b, Some(b'[' | b'O'), Some(b'B')) => (KeyCode::Down, KeyModifiers::NONE, 3),
            // Any other sequence (right, left, F-keys…) is a key the inbox ignores, never esc.
            (0x1b, Some(b'['), _) => {
                let end = bytes[i + 2..]
                    .iter()
                    .position(|b| (0x40..=0x7e).contains(b))
                    .map_or(bytes.len(), |p| i + 3 + p);
                i = end;
                continue;
            }
            // `ESC O x`, or a cut-off `ESC O`: a key the inbox ignores.
            (0x1b, Some(b'O'), _) => {
                i += 3;
                continue;
            }
            (0x1b, _, _) => (KeyCode::Esc, KeyModifiers::NONE, 1),
            (b'\r' | b'\n', _, _) => (KeyCode::Enter, KeyModifiers::NONE, 1),
            (0x0e, _, _) => (KeyCode::Char('n'), KeyModifiers::CONTROL, 1),
            (0x10, _, _) => (KeyCode::Char('p'), KeyModifiers::CONTROL, 1),
            (b @ 0x20..=0x7e, _, _) => (KeyCode::Char(b as char), KeyModifiers::NONE, 1),
            _ => {
                i += 1;
                continue;
            }
        };
        keys.push(KeyEvent::new(code, modifiers));
        i += len;
    }
    keys
}
fn number(c: char) -> Option<usize> {
    c.to_digit(10)
        .filter(|&n| n > 0)
        .map(|n| n as usize - 1)
        .or_else(|| {
            (c as u32)
                .checked_sub(view::OPTION_BASE)
                .map(|i| i as usize)
        })
}
impl App {
    /// A waiting row Seth has not looked at since it last changed.
    fn is_new(&self, row: &Row) -> bool {
        row.section == Section::Waiting && self.seen.get(&row.id()).is_none_or(|&at| at < row.at)
    }
    fn draw(&mut self, screen: &mut Screen) -> Result<()> {
        screen.0.draw(|f| {
            self.hits = self.render(f.buffer_mut());
        })?;
        Ok(())
    }
    pub fn render(&mut self, buf: &mut ratatui::buffer::Buffer) -> Vec<(Rect, Hit)> {
        let detail = self
            .rows
            .get(self.selected)
            .and_then(|r| self.details.get(&r.id()))
            .and_then(|d| d.as_deref());
        let new = |r: &Row| self.is_new(r);
        let state = view::State {
            rows: &self.rows,
            selected: self.selected,
            mode: &self.mode,
            note: &self.note,
            loading: self.loading,
            busy: self.busy,
            host: &self.host,
            theme: self.theme,
            now: crate::now_ms(),
            new: &new,
            detail,
            frame: self.frame,
            phone: self.phone.as_ref().map(|p| p.label.as_str()),
        };
        let mut offset = self.offset;
        let hits = view::render(buf, &state, &mut offset);
        self.offset = offset;
        hits
    }
    /// Where a tap at (column, row) lands.
    pub fn hit(&self, column: u16, row: u16) -> Option<Hit> {
        self.hits
            .iter()
            .find(|(r, _)| r.contains((column, row).into()))
            .map(|(_, h)| *h)
    }
    /// The key a button stands for.
    pub fn tap(&mut self, hit: Hit) -> Option<KeyEvent> {
        match hit {
            Hit::Row(i) => {
                self.select(i);
                None
            }
            Hit::Button(action) => Some(KeyEvent::new(
                KeyCode::Char(action.key()),
                KeyModifiers::NONE,
            )),
        }
    }
    pub fn key(&mut self, key: KeyEvent, tx: &Sender<Message>, refresh: &Sender<()>) -> bool {
        let c = match key.code {
            KeyCode::Char(c) => c,
            KeyCode::Enter => 'e',
            KeyCode::Esc => {
                if matches!(self.mode, Mode::Normal) {
                    'q'
                } else {
                    'n'
                }
            }
            KeyCode::Up => '↑',
            KeyCode::Down => '↓',
            _ => return false,
        };
        if !matches!(self.mode, Mode::Normal) {
            let mode = std::mem::take(&mut self.mode);
            match mode {
                Mode::Dismiss(row) if c == 'y' => self.act(*row, "dismiss", None, tx),
                Mode::Answer(row, options) => {
                    if let Some(option) = number(c).and_then(|i| options.get(i)) {
                        let option = option.clone();
                        self.act(*row, "answer", Some(option), tx);
                    }
                }
                _ => {}
            }
            return false;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match c {
            'q' => return true,
            '↑' | 'k' => self.select(self.selected.saturating_sub(1)),
            '↓' | 'j' => self.select(self.selected + 1),
            'n' if ctrl => self.select(self.selected + 1),
            'p' if ctrl => self.select(self.selected.saturating_sub(1)),
            '1'..='9' => {
                if let Some(i) = number(c).filter(|&i| i < self.rows.len()) {
                    self.select(i);
                }
            }
            'r' => {
                let _ = refresh.send(());
            }
            'd' => {
                if let Some(row) = self.rows.get(self.selected).cloned() {
                    self.act(row, "done", None, tx);
                }
            }
            'a' => {
                if let Some(row) = self.rows.get(self.selected)
                    && let Some((_, options)) = row.entry.as_ref().and_then(|e| e.answerable())
                {
                    self.mode = Mode::Answer(Box::new(row.clone()), options);
                } else {
                    self.note = "answer this one in Ultimate (enter)".into();
                }
            }
            'x' => {
                if let Some(row) = self.rows.get(self.selected)
                    && row
                        .entry
                        .as_ref()
                        .is_some_and(|e| e.base.kind == "question")
                {
                    self.mode = Mode::Dismiss(Box::new(row.clone()));
                }
            }
            'u' | 'p' => {
                if let Some(row) = self.rows.get(self.selected).cloned()
                    && let Some(a) = &row.automation
                {
                    let operation = match c {
                        'u' => "run",
                        _ if a.enabled => "pause",
                        _ => "resume",
                    };
                    self.automate(row, operation, tx);
                }
            }
            'i' if !self.busy => {
                let Some(phone) = self.phone.clone() else {
                    return false;
                };
                if let Some(row) = self.rows.get(self.selected).filter(|r| !r.error).cloned() {
                    if self.fixture.is_some() {
                        self.note = format!("fixture: nothing opened on {}", phone.label);
                        return false;
                    }
                    self.busy = true;
                    self.mark_seen(&row);
                    let tx = tx.clone();
                    thread::spawn(move || {
                        let result = (|| {
                            actions::open_on_phone(&System, &ultimate::user_home()?, &phone, &row)
                        })()
                        .map_err(|e| format!("{e:#}"));
                        let _ = tx.send(Message::Acted(result, None));
                    });
                }
            }
            'e' | 'o' if !self.busy => {
                if let Some(row) = self.rows.get(self.selected).filter(|r| !r.error).cloned() {
                    if self.fixture.is_some() {
                        self.note = "fixture: nothing opened".into();
                        return false;
                    }
                    self.busy = true;
                    let tx = tx.clone();
                    let mut previous = self.previous.clone();
                    if c == 'e' {
                        self.mark_seen(&row);
                    }
                    thread::spawn(move || {
                        if c == 'o' {
                            let result = actions::split(
                                &System,
                                std::env::var("REX_BLOCK").ok().as_deref(),
                                &mut previous,
                                &row,
                            )
                            .map(|()| previous)
                            .map_err(|e| format!("{e:#}"));
                            let _ = tx.send(Message::Split(result));
                        } else {
                            let result = go(&row).map_err(|e| format!("{e:#}"));
                            let _ = tx.send(Message::Acted(result, None));
                        }
                    });
                }
            }
            _ => {}
        }
        false
    }
    /// Moving the selection cancels an open answer or dismissal, which belongs to the old row.
    pub fn select(&mut self, index: usize) {
        self.selected = index.min(self.rows.len().saturating_sub(1));
        self.mode = Mode::Normal;
    }
    fn mark_seen(&mut self, row: &Row) {
        let at = crate::now_ms();
        self.seen.insert(row.id(), at);
        if self.fixture.is_none()
            && let Ok(mut store) = seen::path().and_then(seen::Store::open)
        {
            let _ = store.mark_at(&format!("inbox:{}", row.id()), at);
        }
    }
    /// Writes to `row`, the one the action was started on, never whatever is selected by then.
    fn act(
        &mut self,
        row: Row,
        operation: &'static str,
        option: Option<String>,
        tx: &Sender<Message>,
    ) {
        if self.busy {
            return;
        }
        if let Err(e) = actions::request(&row, operation, option.as_deref()) {
            self.note = e.to_string();
            return;
        }
        if self.fixture.is_some() {
            self.note = match &option {
                Some(option) => format!("fixture: {operation} {} {option} not sent", row.key()),
                None => format!("fixture: {operation} not sent"),
            };
            return;
        }
        self.busy = true;
        self.mark_seen(&row);
        let restore = if operation == "done" {
            if let Some(index) = self
                .rows
                .iter()
                .position(|r| r.url == row.url && r.key() == row.key())
            {
                self.rows.remove(index);
            }
            Some(Box::new(row.clone()))
        } else {
            None
        };
        let tx = tx.clone();
        thread::spawn(move || {
            let result =
                (|| actions::write(&ultimate::user_home()?, &row, operation, option.as_deref()))()
                    .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Message::Acted(result, restore));
        });
    }
    fn automate(&mut self, row: Row, operation: &'static str, tx: &Sender<Message>) {
        if self.busy {
            return;
        }
        if self.fixture.is_some() {
            self.note = format!("fixture: {operation} not sent");
            return;
        }
        self.busy = true;
        let tx = tx.clone();
        thread::spawn(move || {
            let result = (|| {
                actions::automation(&automations::act, &ultimate::user_home()?, &row, operation)
            })()
            .map(|_| ())
            .map_err(|e| format!("{e:#}"));
            let _ = tx.send(Message::Acted(result, None));
        });
    }
    /// Fetches the highlighted agent's last message once, off the drawing thread.
    fn want_detail(&mut self, tx: &Sender<Message>) {
        let Some(row) = self.rows.get(self.selected) else {
            return;
        };
        let (Some(conversation), None) = (row.conversation, &row.automation) else {
            return;
        };
        let id = row.id();
        if self.details.contains_key(&id) {
            return;
        }
        if let Some(f) = &self.fixture {
            let last = f.last.get(&conversation.to_string()).cloned();
            self.details.insert(id, last);
            return;
        }
        self.details.insert(id.clone(), None);
        let url = row.url.clone();
        let tx = tx.clone();
        thread::spawn(move || {
            let text = ultimate::entries(&url, conversation)
                .ok()
                .and_then(|entries| {
                    entries
                        .iter()
                        .find(|e| {
                            e["kind"] == "pi.assistant"
                                && e["text"].as_str().is_some_and(|t| !t.trim().is_empty())
                        })
                        .and_then(|e| e["text"].as_str().map(str::to_owned))
                });
            let _ = tx.send(Message::Detail(id, text));
        });
    }
}
/// Go to it: the question or item in the hub's Inbox, the conversation, or the Automations panel.
fn go(row: &Row) -> Result<()> {
    actions::guard(&ultimate::user_home()?, &row.url)?;
    if row.automation.is_some() {
        actions::jump_automations(&System, &row.url)
    } else if let Some(e) = &row.entry {
        jump::jump_inbox(&System, &row.url, &e.base.key)
    } else {
        jump::jump_ultimate(&System, &row.url, row.conversation.context("no target")?)
    }
}
pub struct Options {
    pub keys: Vec<KeyEvent>,
    /// Paint the theme's page on every cell, for a Rex floating layer.
    pub panel: bool,
}
pub fn run(options: Options) -> Result<()> {
    let Options { mut keys, panel } = options;
    if let Ok(token) = std::env::var("OSC7577_TOKEN") {
        print!(
            "{}",
            resume::report(std::process::id(), crate::now_ms() / 1000, &token)
        );
        io::stdout().flush()?;
    }
    let fixture: Option<Fixture> = match std::env::var_os("RTM_INBOX_FIXTURE") {
        Some(path) => Some(serde_json::from_slice(&std::fs::read(PathBuf::from(
            path,
        ))?)?),
        None => None,
    };
    enable_raw_mode()?;
    // Before the event reader starts, so the answers never read as keys.
    let ((palette, dark), typed) = theme::query();
    // Keys typed during the query: q or esc quits at once, the rest run once rows load.
    let typed = early_keys(&typed);
    if typed
        .iter()
        .any(|k| matches!(k.code, KeyCode::Esc | KeyCode::Char('q')))
    {
        disable_raw_mode()?;
        return Ok(());
    }
    keys.extend(typed);
    let mut screen = Screen::new()?;
    let now = crate::now_ms();
    let mut app = App {
        loading: true,
        theme: theme::Theme::new(&palette, dark, panel),
        host: fixture
            .as_ref()
            .map_or_else(crate::needs::host_name, |f| f.host.clone()),
        seen: match &fixture {
            Some(f) => f.seen.iter().map(|id| (id.clone(), now)).collect(),
            None => seen::path()
                .and_then(seen::Store::open)
                .map(|s| {
                    s.values()
                        .iter()
                        .filter_map(|(k, v)| Some((k.strip_prefix("inbox:")?.to_owned(), *v)))
                        .collect()
                })
                .unwrap_or_default(),
        },
        fixture: fixture.clone(),
        ..App::default()
    };
    app.draw(&mut screen)?;
    let home = ultimate::user_home()?;
    let (tx, rx) = channel();
    let (refresh, refresh_rx) = channel();
    {
        let tx = tx.clone();
        thread::spawn(move || {
            let mut generation = 0;
            loop {
                generation += 1;
                let result = match &fixture {
                    Some(f) => Ok(f.rows(crate::now_ms())),
                    None => data::load(&home).map_err(|e| format!("{e:#}")),
                };
                let working: Vec<_> = result
                    .as_ref()
                    .ok()
                    .into_iter()
                    .flatten()
                    .filter(|r| {
                        fixture.is_none() && r.section == Section::Working && r.automation.is_none()
                    })
                    .filter_map(|r| Some((r.id(), r.url.clone(), r.conversation?)))
                    .collect();
                if tx.send(Message::Loaded(generation, result)).is_err() {
                    break;
                }
                if fixture.is_none() {
                    let _ = tx.send(Message::Phone(actions::find_phone(&System)));
                }
                // This loader owns the batch: at most six requests, even across refreshes.
                // Publish each result immediately, without waiting for the rest of the batch.
                for batch in working.chunks(6) {
                    thread::scope(|scope| {
                        for (id, url, conversation) in batch {
                            let tx = &tx;
                            scope.spawn(move || {
                                if let Ok(entries) =
                                    ultimate::entries_with_limit(url, *conversation, 6)
                                    && let Some(line) = data::activity(&entries)
                                {
                                    let _ =
                                        tx.send(Message::Activity(generation, id.clone(), line));
                                }
                            });
                        }
                    });
                }
                let _ = refresh_rx.recv_timeout(Duration::from_secs(10));
            }
        });
    }
    {
        let tx = tx.clone();
        thread::spawn(move || {
            while let Ok(event) = event::read() {
                if tx.send(Message::Input(event)).is_err() {
                    break;
                }
            }
        });
    }
    {
        // The working arc turns, slowly enough to stay calm.
        let tx = tx.clone();
        thread::spawn(move || {
            while tx.send(Message::Tick).is_ok() {
                thread::sleep(Duration::from_millis(400));
            }
        });
    }
    loop {
        match rx.recv()? {
            Message::Tick => {
                if !app.rows.iter().any(|r| r.section == Section::Working) {
                    continue;
                }
                app.frame = app.frame.wrapping_add(1);
            }
            Message::Loaded(generation, result) => {
                app.loading = false;
                match result {
                    Ok(rows) if !app.busy && matches!(app.mode, Mode::Normal) => {
                        let id = app.rows.get(app.selected).map(Row::id);
                        app.selected = id
                            .and_then(|id| rows.iter().position(|r| r.id() == id))
                            .unwrap_or(app.selected)
                            .min(rows.len().saturating_sub(1));
                        app.rows = rows;
                        app.generation = generation;
                        // A new last message may have arrived: fetch it again when shown.
                        app.details.clear();
                    }
                    Ok(_) => {}
                    Err(e) => app.note = e,
                }
                // Demo keys need live rows; the first frame still shows Loading immediately.
                for key in std::mem::take(&mut keys) {
                    if app.key(key, &tx, &refresh) {
                        return Ok(());
                    }
                }
            }
            Message::Acted(result, restore) => {
                app.busy = false;
                match result {
                    Ok(()) => app.note = "Done".into(),
                    Err(e) => {
                        app.note = e;
                        if let Some(row) = restore {
                            app.rows.push(*row);
                            data::sort(&mut app.rows, &app.host);
                        }
                    }
                }
                let _ = refresh.send(());
            }
            Message::Split(result) => {
                app.busy = false;
                match result {
                    Ok(previous) => app.previous = previous,
                    Err(e) => app.note = e,
                }
            }
            Message::Activity(generation, id, line) => {
                if generation == app.generation
                    && let Some(row) = app
                        .rows
                        .iter_mut()
                        .find(|r| r.id() == id && r.section == Section::Working)
                {
                    row.line = data::working_line(&line, row.subagents);
                }
            }
            Message::Phone(phone) => app.phone = phone,
            Message::Detail(id, text) => {
                app.details.insert(id, text);
            }
            Message::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                app.note.clear();
                if app.key(key, &tx, &refresh) {
                    break;
                }
            }
            Message::Input(Event::Mouse(mouse)) => match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if let Some(hit) = app.hit(mouse.column, mouse.row) {
                        app.note.clear();
                        if let Some(key) = app.tap(hit)
                            && app.key(key, &tx, &refresh)
                        {
                            break;
                        }
                    }
                }
                // Moving the selection cancels an open answer or dismissal, like a row tap.
                MouseEventKind::ScrollUp => app.select(app.selected.saturating_sub(1)),
                MouseEventKind::ScrollDown => app.select(app.selected + 1),
                _ => {}
            },
            _ => {}
        }
        app.want_detail(&tx);
        app.draw(&mut screen)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(id: u64) -> Row {
        let messages = serde_json::json!({"messages":[{"id":id,"from":id,"to":"user","reply":true,"state":"delivered","text":"Choose","at":100,"questions":[{"text":"Which?","kind":"choice","options":[{"label":"One"},{"label":"Two"}]}]}]});
        let entries = data::entries(Some(&messages), None);
        data::project(
            "local",
            "test",
            "http://127.0.0.1:9999",
            entries,
            vec![],
            vec![],
            None,
            100,
        )
        .remove(0)
    }

    fn press(app: &mut App, c: char) {
        let (tx, _rx) = channel();
        let (refresh, _r) = channel();
        app.key(
            KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE),
            &tx,
            &refresh,
        );
    }

    // Scrolling while a dismissal or answer waited once sent it to the newly selected question.
    #[test]
    fn a_pending_answer_or_dismissal_keeps_its_row_and_scrolling_cancels_it() {
        let mut app = App {
            rows: vec![question(7), question(8)],
            ..App::default()
        };
        press(&mut app, 'x');
        assert!(matches!(&app.mode, Mode::Dismiss(row) if row.key() == "message:7"));
        app.select(1);
        assert!(matches!(app.mode, Mode::Normal));
        app.select(0);
        press(&mut app, 'a');
        assert!(matches!(&app.mode, Mode::Answer(row, _) if row.key() == "message:7"));
        app.select(1);
        assert!(matches!(app.mode, Mode::Normal));
        // A number key goes to that row.
        press(&mut app, '1');
        assert_eq!(app.selected, 0);
        press(&mut app, '2');
        assert_eq!(app.selected, 1);
    }

    // A tap on the tenth option once sent '?', which closed the answer unanswered.
    #[test]
    fn a_tap_on_the_tenth_option_answers_with_it() {
        let labels: Vec<String> = (1..=11).map(|n| format!("Option {n}")).collect();
        let options: Vec<_> = labels
            .iter()
            .map(|l| serde_json::json!({"label": l}))
            .collect();
        let messages = serde_json::json!({"messages":[{"id":7,"from":7,"to":"user","reply":true,"state":"delivered","text":"Choose","at":100,"questions":[{"text":"Which?","kind":"choice","options":options}]}]});
        let row = data::project(
            "local",
            "test",
            "http://127.0.0.1:9999",
            data::entries(Some(&messages), None),
            vec![],
            vec![],
            None,
            100,
        )
        .remove(0);
        let mut app = App {
            rows: vec![row],
            fixture: Some(Fixture {
                host: "local".into(),
                hubs: vec![],
                last: Default::default(),
                working: Default::default(),
                seen: vec![],
            }),
            ..App::default()
        };
        press(&mut app, 'a');
        assert!(matches!(&app.mode, Mode::Answer(_, o) if o.len() == 11));
        let key = app.tap(Hit::Button(Action::Option(9))).unwrap();
        let (tx, _rx) = channel();
        let (refresh, _r) = channel();
        app.key(key, &tx, &refresh);
        assert_eq!(app.note, "fixture: answer message:7 Option 10 not sent");
        assert!(matches!(app.mode, Mode::Normal));
    }

    // Keys typed while the startup palette query waited were swallowed, q included.
    #[test]
    fn keys_typed_during_the_palette_query_survive_its_answers() {
        let bytes = b"j\x1b]4;0;rgb:1d1d/1f1f/2121\x1b\\q\x1b[?62;22c\r";
        assert_eq!(theme::typed(bytes), b"jq\r");
        let codes: Vec<KeyCode> = early_keys(&theme::typed(bytes))
            .iter()
            .map(|k| k.code)
            .collect();
        assert_eq!(
            codes,
            [KeyCode::Char('j'), KeyCode::Char('q'), KeyCode::Enter]
        );
        // A terminal that answers nothing leaves every typed byte.
        assert_eq!(theme::typed(b"q"), b"q");
        // Arrows and ctrl+n/p are input, not answers; a bare esc still quits.
        let input = b"\x1b[B\x1b]4;7;rgb:c5c5/c8c8/c6c6\x07\x0e\x10\x1bOA\x1b[?997;1n\x1b";
        let keys: Vec<(KeyCode, KeyModifiers)> = early_keys(&theme::typed(input))
            .iter()
            .map(|k| (k.code, k.modifiers))
            .collect();
        assert_eq!(
            keys,
            [
                (KeyCode::Down, KeyModifiers::NONE),
                (KeyCode::Char('n'), KeyModifiers::CONTROL),
                (KeyCode::Char('p'), KeyModifiers::CONTROL),
                (KeyCode::Up, KeyModifiers::NONE),
                (KeyCode::Esc, KeyModifiers::NONE),
            ]
        );
        // Right, left and F5 typed early once read as esc and quit.
        assert!(early_keys(&theme::typed(b"\x1b[C\x1b[D\x1bOC\x1b[15~")).is_empty());
        assert!(early_keys(b"\x1b[").is_empty());
        assert!(early_keys(b"\x1bO").is_empty());
    }
}
