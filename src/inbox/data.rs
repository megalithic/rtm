//! One row per agent: an Ultimate conversation with its subagents folded in, a hub's pinned
//! automation, or a hub that could not be read.
use crate::{
    automations::{self, Automation},
    needs,
    ultimate::{self, InboxEntry},
};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path, thread};

const DAY_MS: u64 = 86_400_000;

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Question {
    pub text: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub options: Vec<OptionLabel>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct OptionLabel {
    pub label: String,
}
#[derive(Clone, Debug)]
pub struct Entry {
    pub base: InboxEntry,
    pub text: String,
    pub url: Option<String>,
    pub path: Option<String>,
    pub questions: Vec<Question>,
    pub answered: Value,
    /// The conversation that asked (a question's `from`) or made the item (`conversation`).
    pub conversation: Option<u64>,
}
impl Entry {
    pub fn answerable(&self) -> Option<(&Question, Vec<String>)> {
        if self.base.kind != "question" {
            return None;
        }
        let open: Vec<_> = self
            .questions
            .iter()
            .enumerate()
            .filter(|(i, _)| self.answered.get(i.to_string()).is_none())
            .map(|(_, q)| q)
            .collect();
        let [q] = open.as_slice() else { return None };
        let options = match q.kind.as_str() {
            "confirm" => vec!["Yes".into(), "No".into()],
            "choice" if !q.options.is_empty() => {
                q.options.iter().map(|o| o.label.clone()).collect()
            }
            _ => return None,
        };
        Some((q, options))
    }
    /// The one thing it needs: a question's first open question, else its title.
    pub fn ask(&self) -> String {
        self.questions
            .iter()
            .enumerate()
            .find(|(i, _)| self.answered.get(i.to_string()).is_none())
            .map(|(_, q)| q.text.clone())
            .unwrap_or_else(|| self.base.title.clone())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Waiting,
    Working,
    /// Pinned automations that watch or wait for their time.
    Automations,
    Quiet,
    Offline,
}
impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting on you",
            Self::Working => "Working",
            Self::Automations => "Automations",
            Self::Quiet => "Quiet for over a day",
            Self::Offline => "Unreachable",
        }
    }
}
/// The panel's state word decides where a pinned automation goes.
pub fn automation_section(state: &str) -> Section {
    match state {
        "failed" => Section::Waiting,
        "investigating" | "writing" | "working" => Section::Working,
        "paused" | "done" => Section::Quiet,
        _ => Section::Automations,
    }
}
/// A conversation as the inbox needs it: who owns it, so subagents fold into their coordinator.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Conversation {
    pub id: u64,
    pub title: Option<String>,
    pub label: Option<String>,
    #[serde(default)]
    pub busy: bool,
    #[serde(rename = "inputAt")]
    pub input_at: Option<u64>,
    #[serde(default, deserialize_with = "owner")]
    pub owner: Option<u64>,
}
fn owner<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    let value = Option::<Value>::deserialize(d)?;
    Ok(value.and_then(|v| v["conversationId"].as_u64()))
}
#[derive(Clone, Debug)]
pub struct Row {
    pub section: Section,
    pub host: String,
    pub project: String,
    pub url: String,
    /// The agent's name, line one.
    pub title: String,
    /// The one thing it needs or is doing, line two.
    pub line: String,
    /// Its newest entry, input or run.
    pub at: u64,
    /// The entry the row's actions act on, the most important of the agent's entries.
    pub entry: Option<Entry>,
    /// How many more entries the agent has, folded into this row.
    pub more: usize,
    pub conversation: Option<u64>,
    /// The conversation's label: coordinator, agent, worker…
    pub role: Option<String>,
    pub busy: bool,
    /// Busy subagents folded in.
    pub subagents: usize,
    pub automation: Option<Automation>,
    pub error: bool,
}
impl Row {
    fn new(host: &str, project: &str, url: &str) -> Self {
        Self {
            section: Section::Waiting,
            host: host.into(),
            project: project.into(),
            url: url.into(),
            title: String::new(),
            line: String::new(),
            at: 0,
            entry: None,
            more: 0,
            conversation: None,
            role: None,
            busy: false,
            subagents: 0,
            automation: None,
            error: false,
        }
    }
    /// The entry it acts on, so a modal and a refresh find the same thing.
    pub fn key(&self) -> String {
        if let Some(e) = &self.entry {
            e.base.key.clone()
        } else if let Some(a) = &self.automation {
            format!("automation:{}", a.id)
        } else if let Some(c) = self.conversation {
            format!("conversation:{c}")
        } else {
            "hub".into()
        }
    }
    /// The agent, stable while its entries come and go: for the selection and for seen.
    pub fn id(&self) -> String {
        let agent = match (&self.automation, self.conversation) {
            (Some(a), _) => format!("automation:{}", a.id),
            (_, Some(c)) => format!("conversation:{c}"),
            _ if self.error => "error".into(),
            _ => "hub".into(),
        };
        format!("{}#{agent}", self.url)
    }
}
pub fn entries(messages: Option<&Value>, items: Option<&Value>) -> Vec<Entry> {
    ultimate::inbox(messages, items)
        .into_iter()
        .map(|base| {
            let (doc, list, by) = if base.kind == "question" {
                (messages, "messages", "from")
            } else {
                (items, "items", "conversation")
            };
            let id = base
                .key
                .split_once(':')
                .and_then(|(_, n)| n.parse::<u64>().ok());
            let raw = doc
                .and_then(|d| d[list].as_array())
                .and_then(|xs| xs.iter().find(|v| v["id"].as_u64() == id))
                .cloned()
                .unwrap_or(Value::Null);
            Entry {
                base,
                text: raw["text"].as_str().unwrap_or_default().into(),
                url: raw["url"].as_str().map(str::to_owned),
                path: raw["path"].as_str().map(str::to_owned),
                questions: serde_json::from_value(raw["questions"].clone()).unwrap_or_default(),
                answered: raw["answered"].clone(),
                conversation: raw[by]
                    .as_u64()
                    .or_else(|| raw[by].as_str().and_then(|s| s.parse().ok())),
            }
        })
        .collect()
}
fn title(c: Option<&Conversation>, id: Option<u64>) -> String {
    c.and_then(|c| c.title.clone().or(c.label.clone()))
        .unwrap_or_else(|| match id {
            Some(id) => format!("Conversation {id}"),
            None => "@ultimate".into(),
        })
}
pub fn ago(now: u64, at: u64) -> String {
    let min = now.saturating_sub(at) / 60_000;
    match min {
        0 => "just now".into(),
        1..60 => format!("{min} min ago"),
        60..1440 => format!("{} h ago", min / 60),
        _ => format!("{} days ago", min / 1440),
    }
}
fn until(now: u64, at: u64) -> String {
    let min = at.saturating_sub(now).div_ceil(60_000);
    match min {
        0 => "now".into(),
        1..60 => format!("in {min} min"),
        60..1440 => format!("in {} h", min / 60),
        _ => format!("in {} days", min / 1440),
    }
}
/// Line two of an automation: its state, then when it runs next or ran last, or why it failed.
pub fn automation_line(a: &Automation, now: u64) -> String {
    if a.state == "failed" {
        let error = a.error.as_deref().map(ultimate::lead).unwrap_or_default();
        return if error.is_empty() {
            "failed".into()
        } else {
            format!("failed · {error}")
        };
    }
    match (a.next_at.filter(|&n| n > now), a.last_fire_at) {
        (Some(next), _) if a.enabled => format!("{} · next {}", a.state, until(now, next)),
        (_, Some(last)) => format!("{} · last ran {}", a.state, ago(now, last)),
        _ => a.state.into(),
    }
}
/// The newest assistant turn, not an older narration preceding a tool-only turn.
pub fn activity(entries: &[Value]) -> Option<String> {
    let entry = entries.iter().find(|e| e["kind"] == "pi.assistant")?;
    if let Some(line) = entry["text"]
        .as_str()
        .and_then(|text| text.lines().find(|line| !line.trim().is_empty()))
    {
        // Strip inline marks before `lead` so a bold prefix doesn't discard the rest
        // of the activity line (or preserve backticks nested inside bold).
        return Some(ultimate::lead(&line.replace(['*', '_', '`'], "")));
    }
    let tool = entry["tools"].as_array()?.last()?;
    let name = tool["name"].as_str()?;
    // Ultimate's compact entries cut `args` short, so it seldom parses: read the field's start.
    let raw = tool["args"].as_str().unwrap_or_default();
    let args = match &tool["args"] {
        Value::String(s) => serde_json::from_str(s).unwrap_or_else(|_| {
            let field = |key: &str| {
                let start = raw.find(&format!("\"{key}\":\""))? + key.len() + 4;
                let rest = &raw[start..];
                let end = rest.find("\",\"").unwrap_or(rest.len());
                Some(Value::String(rest[..end].replace("\\\"", "\"")))
            };
            let mut object = serde_json::Map::new();
            for key in ["command", "path"] {
                if let Some(value) = field(key) {
                    object.insert(key.into(), value);
                }
            }
            Value::Object(object)
        }),
        value => value.clone(),
    };
    let path = || {
        args["path"]
            .as_str()
            .and_then(|p| Path::new(p).file_name())
            .and_then(|p| p.to_str())
    };
    Some(match name {
        "bash" => match args["command"].as_str() {
            Some(command) => format!("Running {}", command.chars().take(40).collect::<String>()),
            None => "Using bash".into(),
        },
        "edit" | "write" | "read" => match path() {
            Some(file) => format!(
                "{} {file}",
                if name == "read" { "Reading" } else { "Editing" }
            ),
            None => format!("Using {name}"),
        },
        "subagent" => "Waiting on a subagent".into(),
        _ => format!("Using {name}"),
    })
}

pub fn working_line(activity: &str, subagents: usize) -> String {
    match subagents {
        0 => activity.to_owned(),
        1 => format!("{activity} · 1 subagent"),
        n => format!("{activity} · {n} subagents"),
    }
}

/// One hub's rows: entries folded into their agent (subagents into their owner), busy agents,
/// pinned automations, and an unreachable hub as one row.
#[allow(clippy::too_many_arguments)]
pub fn project(
    host: &str,
    project: &str,
    url: &str,
    entries: Vec<Entry>,
    conversations: Vec<Conversation>,
    automations: Vec<Automation>,
    error: Option<String>,
    now: u64,
) -> Vec<Row> {
    let base = Row::new(host, project, url);
    if let Some(error) = error {
        return vec![Row {
            section: Section::Offline,
            title: project.into(),
            line: error,
            at: now,
            error: true,
            ..base
        }];
    }
    let by_id: BTreeMap<u64, &Conversation> = conversations.iter().map(|c| (c.id, c)).collect();
    // A subagent's question or work belongs to the agent Seth started: follow owners up.
    let agent = |mut id: u64| {
        for _ in 0..16 {
            match by_id.get(&id).and_then(|c| c.owner) {
                Some(owner) => id = owner,
                None => break,
            }
        }
        id
    };
    let mut asked: BTreeMap<Option<u64>, Vec<Entry>> = BTreeMap::new();
    for entry in entries {
        asked
            .entry(entry.conversation.map(agent))
            .or_default()
            .push(entry);
    }
    let mut busy: BTreeMap<u64, (bool, usize, u64)> = BTreeMap::new();
    for c in conversations.iter().filter(|c| c.busy) {
        let a = agent(c.id);
        let slot = busy.entry(a).or_insert((false, 0, 0));
        if a == c.id {
            slot.0 = true;
        } else {
            slot.1 += 1;
        }
        slot.2 = slot.2.max(c.input_at.unwrap_or(now));
    }
    let mut rows = Vec::new();
    for (id, mut list) in asked {
        // Questions before items, newest first: what it asks now, not what it asked last week.
        list.sort_by_key(|e| (e.base.kind != "question", std::cmp::Reverse(e.base.at)));
        let at = list.iter().map(|e| e.base.at).max().unwrap_or(now);
        let working = id.and_then(|id| busy.remove(&id));
        let section = if now.saturating_sub(at) < DAY_MS {
            Section::Waiting
        } else if working.is_some() {
            Section::Working
        } else {
            Section::Quiet
        };
        let primary = list.remove(0);
        let c = id.and_then(|id| by_id.get(&id).copied());
        rows.push(Row {
            section,
            title: title(c, id),
            line: primary.ask(),
            at,
            more: list.len(),
            entry: Some(primary),
            conversation: id,
            role: c.and_then(|c| c.label.clone()),
            busy: working.is_some(),
            subagents: working.map_or(0, |w| w.1),
            ..base.clone()
        });
    }
    for (id, (_, subagents, at)) in busy {
        let c = by_id.get(&id).copied();
        rows.push(Row {
            section: Section::Working,
            title: title(c, Some(id)),
            line: working_line("Working", subagents),
            at,
            conversation: Some(id),
            role: c.and_then(|c| c.label.clone()),
            busy: true,
            subagents,
            ..base.clone()
        });
    }
    for a in automations.into_iter().filter(|a| a.pinned) {
        rows.push(Row {
            section: automation_section(a.state),
            title: a.name.clone(),
            line: automation_line(&a, now),
            at: a.last_fire_at.unwrap_or(0),
            automation: Some(a),
            ..base.clone()
        });
    }
    rows
}
/// Everything waiting on Seth first, from every machine; then this machine's other sections,
/// then each other machine's. Within a group, newest first.
pub fn sort(rows: &mut [Row], host: &str) {
    let key = |r: &Row| {
        (
            r.section != Section::Waiting,
            r.host != host,
            r.host.clone(),
            r.section,
            std::cmp::Reverse(r.at),
            r.title.clone(),
        )
    };
    rows.sort_by_key(key);
}
/// Rows in each count of the header: waiting, working, quiet. Watching automations and
/// unreachable hubs are neither.
pub fn counts(rows: &[Row]) -> (usize, usize, usize) {
    let n = |s| rows.iter().filter(|r| r.section == s).count();
    (n(Section::Waiting), n(Section::Working), n(Section::Quiet))
}
pub fn load(home: &Path) -> Result<Vec<Row>> {
    let host = needs::host_name();
    let targets = needs::targets(home, &host)?;
    let mut rows = thread::scope(|s| {
        let workers: Vec<_> = targets
            .into_iter()
            .map(|((host, name, url), timeout)| {
                s.spawn(move || {
                    let (result, automations) = thread::scope(|s| {
                        let automations = s.spawn(|| automations::read(&url, timeout));
                        let result = (|| -> Result<_> {
                            let messages = ultimate::read_doc_within(&url, "board", timeout)?;
                            let items =
                                ultimate::read_doc_within(&url, "inbox-items.items", timeout)?;
                            let conversations = ultimate::action_within(
                                &url,
                                "codemode/actions/read",
                                serde_json::json!({"op":"conversations","args":[]}),
                                timeout,
                            )?
                            .ok_or_else(|| anyhow::anyhow!("no conversations API"))?;
                            Ok((
                                entries(messages.as_ref(), items.as_ref()),
                                serde_json::from_value(conversations)?,
                            ))
                        })();
                        (
                            result,
                            automations.join().expect("automations reader panicked"),
                        )
                    });
                    // A hub without readable automations still shows its agents.
                    let automations = automations.unwrap_or_default();
                    match result {
                        Ok((entries, conversations)) => project(
                            &host,
                            &name,
                            &url,
                            entries,
                            conversations,
                            automations,
                            None,
                            crate::now_ms(),
                        ),
                        Err(e) => project(
                            &host,
                            &name,
                            &url,
                            vec![],
                            vec![],
                            vec![],
                            Some(format!("{e:#}")),
                            crate::now_ms(),
                        ),
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().expect("inbox loader panicked"))
            .collect::<Vec<_>>()
    });
    sort(&mut rows, &host);
    Ok(rows)
}
