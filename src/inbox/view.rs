//! Drawing, with no state of its own: a header with the machine and its counts, two-line rows in
//! dimmed sections, a detail card and buttons. Hierarchy comes from weight, dimness and space.
use super::{
    data::{Row, Section},
    theme::{ACCENT, RED, Theme},
};
use ratatui::{
    buffer::Buffer,
    layout::{Position, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const FAINT: Color = Color::Indexed(8);
const SPIN: [&str; 4] = ["◐", "◓", "◑", "◒"];

#[derive(Default)]
pub enum Mode {
    #[default]
    Normal,
    /// The row the answer goes to, fixed when the modal opens.
    Answer(Box<Row>, Vec<String>),
    Dismiss(Box<Row>),
}

/// What a button does; each has the key that does the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Go,
    /// Open on the phone's Rex app, in its browser.
    Phone,
    Answer,
    Done,
    Dismiss,
    Split,
    Run,
    Pause,
    Resume,
    Option(usize),
    Confirm,
    Cancel,
}
/// Option `i` past the ninth taps as `OPTION_BASE + i`, in the Unicode private use area.
pub const OPTION_BASE: u32 = 0xE000;
impl Action {
    pub fn key(self) -> char {
        match self {
            Self::Go => 'e',
            Self::Phone => 'i',
            Self::Answer => 'a',
            Self::Done => 'd',
            Self::Dismiss => 'x',
            Self::Split => 'o',
            Self::Run => 'u',
            Self::Pause | Self::Resume => 'p',
            // 1–9 as typed; a tap on any option, tenth and later too, is a private-use char.
            Self::Option(i) => char::from_digit(i as u32 + 1, 10)
                .filter(|_| i < 9)
                .or_else(|| char::from_u32(OPTION_BASE + i as u32))
                .unwrap_or('?'),
            Self::Confirm => 'y',
            Self::Cancel => 'n',
        }
    }
    /// The `automations::act` operation of an automation button.
    pub fn operation(self) -> Option<&'static str> {
        match self {
            Self::Run => Some("run"),
            Self::Pause => Some("pause"),
            Self::Resume => Some("resume"),
            _ => None,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hit {
    Row(usize),
    Button(Action),
}

pub struct State<'a> {
    pub rows: &'a [Row],
    pub selected: usize,
    pub mode: &'a Mode,
    pub note: &'a str,
    pub loading: bool,
    pub busy: bool,
    pub host: &'a str,
    pub theme: Theme,
    pub now: u64,
    /// Rows waiting on Seth he has not looked at yet.
    pub new: &'a dyn Fn(&Row) -> bool,
    /// The highlighted agent's last message, once fetched.
    pub detail: Option<&'a str>,
    pub frame: usize,
    /// The connected phone's label, when one is.
    pub phone: Option<&'a str>,
}

/// The buttons for the highlighted row, or the open modal's.
pub fn buttons(row: Option<&Row>, mode: &Mode, phone: Option<&str>) -> Vec<(Action, String)> {
    match mode {
        Mode::Answer(_, options) => options
            .iter()
            .enumerate()
            .map(|(i, o)| (Action::Option(i), o.clone()))
            .chain([(Action::Cancel, "Cancel".into())])
            .collect(),
        Mode::Dismiss(_) => vec![
            (Action::Confirm, "Dismiss it".into()),
            (Action::Cancel, "Cancel".into()),
        ],
        Mode::Normal => {
            let Some(row) = row.filter(|r| !r.error) else {
                return vec![];
            };
            let mut out = vec![(Action::Go, "Go to it".into())];
            if let Some(phone) = phone {
                out.push((Action::Phone, format!("Open on {phone}")));
            }
            if let Some(a) = &row.automation {
                out.push((Action::Run, "Run".into()));
                if a.enabled {
                    out.push((Action::Pause, "Pause".into()));
                } else if a.state != "done" {
                    out.push((Action::Resume, "Resume".into()));
                }
                return out;
            }
            if let Some(e) = &row.entry {
                if e.answerable().is_some() {
                    out.push((Action::Answer, "Answer".into()));
                }
                if e.base.kind == "question" {
                    out.push((Action::Dismiss, "Dismiss".into()));
                } else {
                    out.push((Action::Done, "Done".into()));
                }
            }
            out.push((Action::Split, "Split".into()));
            out
        }
    }
}

fn short_age(now: u64, at: u64) -> String {
    let min = now.saturating_sub(at) / 60_000;
    match min {
        0 => "now".into(),
        1..60 => format!("{min} min"),
        60..1440 => format!("{} h", min / 60),
        1440..2880 => "1 day".into(),
        _ => format!("{} days", min / 1440),
    }
}

/// `s` cut to `max` columns, ending in an ellipsis when cut.
fn clip(s: &str, max: usize) -> String {
    if s.width() <= max {
        return s.into();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// Plain prose from a message: no Markdown marks, one space between words.
fn plain(text: &str) -> String {
    text.lines()
        .map(|l| l.trim().trim_start_matches(['#', '>', '-', '*', ' ']))
        .filter(|l| !l.starts_with("```"))
        .collect::<Vec<_>>()
        .join(" ")
        .replace("**", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Words wrapped to `width`, at most `max` lines; the last ends in an ellipsis when cut.
fn wrap(text: &str, width: usize, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    let mut current = String::new();
    for word in text.split_whitespace() {
        let extra = usize::from(!current.is_empty());
        if !current.is_empty() && current.width() + extra + word.width() > width {
            lines.push(std::mem::take(&mut current));
            if lines.len() == max {
                let last = lines.pop().unwrap_or_default();
                lines.push(clip(&format!("{last} {word}"), width));
                return lines;
            }
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(word);
    }
    if !current.is_empty() && lines.len() < max {
        lines.push(clip(&current, width));
    }
    lines
}

struct Canvas<'a> {
    buf: &'a mut Buffer,
}
impl Canvas<'_> {
    fn fill(&mut self, r: Rect, bg: Color) {
        let r = r.intersection(self.buf.area);
        for y in r.top()..r.bottom() {
            for x in r.left()..r.right() {
                self.buf[(x, y)].reset();
                self.buf[(x, y)].set_bg(bg);
            }
        }
    }
    /// Spans keep the background already there unless they set one.
    fn put(&mut self, x: u16, y: u16, line: &Line, max: u16) -> u16 {
        if !self.buf.area.contains(Position::new(x, y)) || max == 0 {
            return x;
        }
        let max = max.min(self.buf.area.right() - x);
        self.buf.set_line(x, y, line, max).0
    }
    fn text(&mut self, x: u16, y: u16, s: &str, style: Style, max: u16) -> u16 {
        let s = clip(s, usize::from(max));
        self.put(x, y, &Line::from(Span::styled(s, style)), max)
    }
    /// A one-row pill: half-block caps round its ends into the ground.
    fn pill(&mut self, x: u16, y: u16, label: &str, body: Style, ground: Color) -> u16 {
        let w = label.width() as u16 + 4;
        let bg = body.bg.unwrap_or(ground);
        let cap = Style::new().fg(bg).bg(ground);
        let line = Line::from(vec![
            Span::styled("▐", cap),
            Span::styled(format!(" {label} "), body),
            Span::styled("▌", cap),
        ]);
        self.put(x, y, &line, w);
        w
    }
}

/// One item of the scrolling list.
enum Item {
    Label(String),
    /// A row, two lines.
    Row(usize),
    Gap,
}

fn icon(row: &Row, new: bool, frame: usize) -> (&'static str, Style) {
    let s = Style::new();
    if row.error {
        return ("×", s.fg(RED));
    }
    if let Some(a) = &row.automation {
        return match row.section {
            Section::Waiting => ("●", s.fg(RED)),
            Section::Working => (SPIN[frame % 4], s.fg(ACCENT)),
            Section::Automations => ("◷", s.add_modifier(Modifier::DIM)),
            _ if a.state == "paused" => ("‖", s.fg(FAINT)),
            _ => ("○", s.fg(FAINT)),
        };
    }
    match row.section {
        Section::Waiting if new => ("●", s.fg(ACCENT)),
        Section::Waiting => ("○", s.fg(ACCENT).add_modifier(Modifier::BOLD)),
        Section::Working => (SPIN[frame % 4], s.fg(ACCENT)),
        _ => ("○", s.fg(FAINT)),
    }
}

/// Draws the inbox into `buf`; returns where each row and button is. `offset` is the first list
/// line shown, kept so the selected row stays in view.
pub fn render(buf: &mut Buffer, s: &State, offset: &mut usize) -> Vec<(Rect, Hit)> {
    let area = buf.area;
    let t = s.theme;
    let mut c = Canvas { buf };
    let mut hits = vec![];
    c.fill(area, t.ground);
    let (width, height) = (area.width, area.height);
    if width < 20 || height < 8 {
        c.text(0, 0, "inbox: too small", t.muted(), width);
        return hits;
    }
    let mx: u16 = if width >= 70 { 3 } else { 2 };
    let inner = width - 2 * mx;
    let right = width - mx;

    // Header: the machine, then its counts with their icons.
    let waiting = s
        .rows
        .iter()
        .filter(|r| r.section == Section::Waiting)
        .count();
    let new = s
        .rows
        .iter()
        .filter(|r| r.section == Section::Waiting && (s.new)(r))
        .count();
    let (_, working, quiet) = super::data::counts(s.rows);
    let name = s.host;
    let counts = |full: bool, words: bool| {
        let mut spans = vec![
            Span::styled(
                if new > 0 { "● " } else { "○ " },
                Style::new().fg(ACCENT).bg(t.ground),
            ),
            Span::styled(waiting.to_string(), t.strong()),
        ];
        if words {
            spans.push(Span::styled(
                if full { " waiting on you" } else { " waiting" },
                t.text(),
            ));
        }
        if full && new > 0 {
            spans.push(Span::styled(format!(" · {new} new"), t.muted()));
        }
        for (icon, n, word, style) in [
            ("◐ ", working, " working", Style::new().fg(ACCENT)),
            ("○ ", quiet, " quiet", Style::new().fg(FAINT)),
        ] {
            spans.push(Span::styled(if words { "   " } else { "  " }, t.text()));
            spans.push(Span::styled(icon, style.bg(t.ground)));
            spans.push(Span::styled(n.to_string(), t.strong()));
            if words {
                spans.push(Span::styled(word, t.text()));
            }
        }
        Line::from(spans)
    };
    let mut y = 1;
    c.text(mx, y, name, t.strong(), inner);
    let room = inner.saturating_sub(name.width() as u16 + 3);
    // Beside the machine when the words fit, else on a line of their own: never bare numbers.
    match [counts(true, true), counts(false, true)]
        .into_iter()
        .find(|l| l.width() as u16 <= room)
    {
        Some(l) => {
            let w = l.width() as u16;
            c.put(right - w, y, &l, w);
        }
        None => {
            y += 1;
            let l = [counts(true, true), counts(false, true)]
                .into_iter()
                .find(|l| l.width() as u16 <= inner)
                .unwrap_or_else(|| counts(false, false));
            c.put(mx, y, &l, inner);
        }
    }
    y += 1;
    c.text(
        mx,
        y,
        &"─".repeat(usize::from(inner)),
        Style::new().fg(FAINT).bg(t.ground),
        inner,
    );
    let top = y + 2;

    // The card and buttons at the bottom; the list gets the rest.
    let row = s.rows.get(s.selected);
    let buttons = buttons(row, s.mode, s.phone);
    let mut button_lines = 0u16;
    {
        let mut x = 0;
        for (i, (_, label)) in buttons.iter().enumerate() {
            let w = label.width() as u16 + 4;
            if i == 0 || x + w > inner {
                button_lines += 1;
                x = 0;
            }
            x += w + 1;
        }
    }
    let body_room = height.saturating_sub(top + 9 + button_lines * 2) / 3;
    let body_lines = usize::from(body_room.min(3));
    let card = (row.is_some() || !s.note.is_empty()) && height >= 14;
    let card_height = if card {
        // rule, meta, body, rule, buttons (one blank line between button rows), bottom margin
        1 + 1 + body_lines as u16 + 1 + 1 + button_lines * 2
    } else {
        button_lines * 2 + 1
    };
    let list_bottom = height.saturating_sub(card_height + 1);

    // The list: section labels, rows and the space between them.
    let mut items = vec![];
    let mut last: Option<(&str, Section)> = None;
    for (i, r) in s.rows.iter().enumerate() {
        if last != Some((&r.host, r.section)) {
            if last.is_some() {
                items.push(Item::Gap);
            }
            items.push(Item::Label(if r.host == s.host {
                r.section.title().into()
            } else {
                format!("{} · {}", r.host, r.section.title())
            }));
            last = Some((&r.host, r.section));
        } else {
            items.push(Item::Gap);
        }
        items.push(Item::Row(i));
    }
    let lines = |item: &Item| if matches!(item, Item::Row(_)) { 2 } else { 1 };
    let room = usize::from(list_bottom.saturating_sub(top));
    if let Some(pos) = items
        .iter()
        .position(|i| matches!(i, Item::Row(n) if *n == s.selected))
    {
        let start: usize = items[..pos].iter().map(lines).sum();
        // Keep the section label above the first row of the list in view.
        let start_with_label = if s.selected == 0 { 0 } else { start };
        if start_with_label < *offset {
            *offset = start_with_label;
        }
        if start + 2 > *offset + room {
            *offset = start + 2 - room;
        }
    }
    let projects = s
        .rows
        .iter()
        .map(|r| &r.project)
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        > 1;
    let mut line_no = 0usize;
    let shown = |line: usize| line >= *offset && line < *offset + room;
    let at = |line: usize| top + (line - *offset) as u16;
    if s.loading && s.rows.is_empty() {
        c.text(mx, top, "Loading…", t.muted(), inner);
    } else if s.rows.is_empty() {
        c.text(mx, top, "Nothing waits on you.", t.muted(), inner);
    }
    for item in &items {
        match item {
            Item::Gap => {}
            Item::Label(label) => {
                // A label without its first row below reads as an empty section.
                if shown(line_no) && shown(line_no + 1) {
                    c.text(mx, at(line_no), label, t.muted(), inner);
                }
            }
            Item::Row(i) => {
                let r = &s.rows[*i];
                let selected = *i == s.selected;
                let (y1, y2) = (line_no, line_no + 1);
                let bg = if selected { t.raised } else { t.ground };
                let base = Style::new().fg(Color::Reset).bg(bg);
                if shown(y1) || shown(y2) {
                    let rows: Vec<u16> =
                        [y1, y2].into_iter().filter(|l| shown(*l)).map(at).collect();
                    let first = rows[0];
                    let rect = Rect::new(mx - 1, first, inner + 2, rows.len() as u16);
                    if selected {
                        c.fill(rect, bg);
                    }
                    hits.push((rect, Hit::Row(*i)));
                    // Right column: age, then its number.
                    let number = if *i < 9 {
                        format!("{}", i + 1)
                    } else {
                        " ".into()
                    };
                    let quiet_style = base.add_modifier(Modifier::DIM);
                    let age = match r.section {
                        Section::Waiting | Section::Quiet if r.automation.is_none() && !r.error => {
                            short_age(s.now, r.at)
                        }
                        _ => String::new(),
                    };
                    let mut tail = vec![];
                    if projects && inner >= 64 {
                        tail.push(Span::styled(r.project.clone(), quiet_style));
                        tail.push(Span::styled("  ", base));
                    }
                    if !age.is_empty() {
                        tail.push(Span::styled(age, quiet_style));
                        tail.push(Span::styled("  ", base));
                    }
                    tail.push(Span::styled(number, quiet_style));
                    let tail = Line::from(tail);
                    let tail_w = tail.width() as u16;
                    let muted_row =
                        r.section == Section::Automations || r.section == Section::Quiet;
                    let title_style = if muted_row {
                        base
                    } else {
                        base.add_modifier(Modifier::BOLD)
                    };
                    let (glyph, glyph_style) = icon(r, (s.new)(r), s.frame);
                    let text_x = mx + 2;
                    let text_w = right.saturating_sub(text_x);
                    if shown(y1) {
                        let y = at(y1);
                        c.put(mx, y, &Line::styled(glyph, glyph_style.bg(bg)), 1);
                        c.put(right - tail_w, y, &tail, tail_w);
                        let w = text_w.saturating_sub(tail_w + 2);
                        let title_style = if muted_row {
                            title_style.add_modifier(Modifier::DIM)
                        } else {
                            title_style
                        };
                        c.text(text_x, y, &r.title, title_style, w);
                    }
                    if shown(y2) {
                        let y = at(y2);
                        let more = if r.more > 0 {
                            format!("+{} more", r.more)
                        } else {
                            String::new()
                        };
                        let more_w = more.width() as u16;
                        if more_w > 0 {
                            c.text(right - more_w, y, &more, quiet_style, more_w);
                        }
                        let w = text_w.saturating_sub(if more_w > 0 { more_w + 2 } else { 0 });
                        let style = if r.error
                            || r.automation.as_ref().is_some_and(|a| a.state == "failed")
                        {
                            base.fg(RED)
                        } else {
                            base.add_modifier(Modifier::DIM)
                        };
                        c.text(text_x, y, &plain(&r.line), style, w);
                    }
                }
            }
        }
        line_no += lines(item);
    }
    let total: usize = items.iter().map(lines).sum();
    let below = *offset + room < total && room > 0;

    // The card: what this agent said last, then the buttons.
    let mut y = list_bottom + 1;
    if card {
        let rule = Style::new().fg(FAINT).bg(t.ground);
        c.text(mx, y, &"─".repeat(usize::from(inner)), rule, inner);
        if below {
            c.text(right - 8, y, " ↓ more ", t.muted(), 8);
        }
        y += 1;
        let (meta, body) = card_text(s, row);
        if !s.note.is_empty() || s.busy || s.loading && !s.rows.is_empty() {
            let note = if s.busy {
                "Working…"
            } else if !s.note.is_empty() {
                s.note
            } else {
                "Refreshing…"
            };
            c.text(mx, y, note, t.text().fg(Color::Indexed(3)), inner);
        } else {
            c.text(mx, y, &meta, t.muted(), inner);
        }
        y += 1;
        for (i, l) in wrap(&body, usize::from(inner), body_lines)
            .iter()
            .enumerate()
        {
            c.text(mx, y + i as u16, l, t.text(), inner);
        }
        y += body_lines as u16;
        c.text(mx, y, &"─".repeat(usize::from(inner)), rule, inner);
        y += 1;
    }
    let mut x = mx;
    for (i, (action, label)) in buttons.iter().enumerate() {
        let w = label.width() as u16 + 4;
        if i > 0 && x + w > right {
            x = mx;
            y += 2;
        }
        if y >= height {
            break;
        }
        let style = match action {
            Action::Go => Style::new()
                .fg(t.on_accent)
                .bg(ACCENT)
                .add_modifier(Modifier::BOLD),
            Action::Dismiss | Action::Confirm => Style::new().fg(RED).bg(t.raised),
            _ => Style::new().fg(Color::Reset).bg(t.raised),
        };
        c.pill(x, y, label, style, t.ground);
        hits.push((Rect::new(x, y, w, 1), Hit::Button(*action)));
        x += w + 1;
    }
    hits
}

/// The card's dimmed line and its body for the highlighted row.
fn card_text(s: &State, row: Option<&Row>) -> (String, String) {
    let Some(r) = row else {
        return (String::new(), String::new());
    };
    let mut meta = vec![];
    if r.host != s.host {
        meta.push(r.host.clone());
    }
    meta.push(r.project.clone());
    if let Some(a) = &r.automation {
        meta.push(format!("{} automation {}", a.kind, a.id));
        // Line two already says its state and time; the card adds only a failure's full text.
        return (
            meta.join(" · "),
            a.error.as_deref().map(plain).unwrap_or_default(),
        );
    }
    if r.error {
        return (meta.join(" · "), format!("Unreachable: {}", r.line));
    }
    if let Some(role) = &r.role {
        meta.push(role.clone());
    }
    if let Some(id) = r.conversation {
        meta.push(format!("#{id}"));
    }
    let ago = super::data::ago(s.now, r.at);
    match &r.entry {
        Some(e) if e.base.kind == "question" => meta.push(format!("asked {ago}")),
        Some(e) => meta.push(format!("{} {ago}", e.base.kind)),
        None if r.busy => meta.push("working".into()),
        None => {}
    }
    // The modal names the agent it is bound to, whatever the list shows meanwhile.
    match s.mode {
        Mode::Answer(row, _) => {
            let ask = row.entry.as_ref().map(|e| e.ask()).unwrap_or_default();
            return (format!("Answer {}", row.title), plain(&ask));
        }
        Mode::Dismiss(row) => {
            let ask = row.entry.as_ref().map(|e| e.ask()).unwrap_or_default();
            return (
                format!("Dismiss this question from {}?", row.title),
                plain(&ask),
            );
        }
        Mode::Normal => {}
    }
    // What it said last, which line two cannot hold; else the entry's own text when it adds to it.
    let body = match (s.detail, &r.entry) {
        (Some(detail), _) => plain(detail),
        (None, Some(e)) if plain(&e.text) != plain(&e.ask()) => plain(&e.text),
        _ => String::new(),
    };
    (meta.join(" · "), body)
}
