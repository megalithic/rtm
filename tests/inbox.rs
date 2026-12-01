use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use rtm::{
    automations::{self, Automation},
    inbox::{
        Action, App, Fixture, Hit, actions,
        data::{self, Row, Section},
        resume,
    },
    pick::actions::Io,
};
use serde_json::json;
use std::{
    cell::RefCell,
    io::{Read, Write},
    net::TcpListener,
};
fn question(kind: &str) -> data::Entry {
    data::entries(Some(&json!({"messages":[{"id":7,"to":"user","reply":true,"state":"delivered","text":"Choose","at":100,"questions":[{"text":"Which?","kind":kind,"options":[{"label":"One"},{"label":"Two"}]}]}]})),None).remove(0)
}
fn row() -> Row {
    data::project(
        "local",
        "test",
        "http://127.0.0.1:9999",
        vec![question("choice")],
        vec![],
        vec![],
        None,
        100,
    )
    .remove(0)
}
const NOW: u64 = 1_000_000_000_000;
fn fixture() -> Fixture {
    serde_json::from_str(include_str!("fixtures/inbox.json")).unwrap()
}
fn find<'a>(rows: &'a [Row], title: &str) -> &'a Row {
    rows.iter()
        .find(|r| r.title == title)
        .unwrap_or_else(|| panic!("no row {title}"))
}
// One row per agent: a subagent's question folds into its coordinator, several entries into one
// row with the newest question as its line, and a busy subagent counts on its owner's row.
#[test]
fn entries_fold_into_one_row_per_agent() {
    let rows = fixture().rows(NOW);
    let ids: Vec<_> = rows.iter().map(Row::id).collect();
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(ids.len(), unique.len(), "one row per agent");
    let staging = find(&rows, "Staging database migration");
    assert_eq!(staging.conversation, Some(20));
    assert_eq!(staging.entry.as_ref().unwrap().base.key, "message:901");
    let checkout = find(&rows, "Checkout redesign");
    assert_eq!(checkout.more, 1);
    assert_eq!(checkout.entry.as_ref().unwrap().base.key, "message:902");
    assert_eq!(
        checkout.line,
        "Pick the layout you want and I will remove the other."
    );
    let dark = find(&rows, "Dark mode for settings");
    assert_eq!((dark.section, dark.subagents), (Section::Working, 1));
    assert!(
        !rows
            .iter()
            .any(|r| r.title == "visual tests" || r.title == "migration worker")
    );
    // An item names its agent by `conversation`; a message without a reply never shows.
    assert_eq!(
        find(&rows, "Flaky payment tests")
            .entry
            .as_ref()
            .unwrap()
            .base
            .key,
        "inbox-items:31"
    );
    assert!(!rows.iter().any(|r| r.key() == "message:906"));
}
#[test]
fn working_activity_from_latest_assistant_and_fixture() {
    let entries = json!([
        {"kind":"pi.tool-result","text":"ignored"},
        {"kind":"pi.assistant","text":"\n  \n# Writing the **token** `bucket`\nMore detail"},
        {"kind":"pi.assistant","text":"Old message"}
    ]);
    assert_eq!(
        data::activity(entries.as_array().unwrap()).as_deref(),
        Some("Writing the token bucket")
    );
    for (name, args, expected) in [
        (
            "bash",
            json!({"command":"cargo test"}),
            "Running cargo test",
        ),
        (
            "edit",
            json!({"path":"/tmp/src/main.rs"}),
            "Editing main.rs",
        ),
        ("subagent", json!({}), "Waiting on a subagent"),
    ] {
        // Ultimate cuts compact args short; this happened live.
        let cut = json!([{"kind":"pi.assistant","text":"","tools":[{"name":"bash","args":"{\"command\":\"cargo clippy --all-targets -- -D warn"}]}]);
        assert_eq!(
            data::activity(cut.as_array().unwrap()).as_deref(),
            Some("Running cargo clippy --all-targets -- -D warn")
        );
        let entries = json!([
            {"kind":"pi.assistant","text":"", "tools":[{"name":"read","args":"{}"}, {"name":name,"args":args.to_string()}]},
            {"kind":"pi.assistant","text":"Stale narration"}
        ]);
        let line = data::activity(entries.as_array().unwrap()).unwrap();
        assert_eq!(line, expected);
        assert_eq!(
            data::working_line(&line, 2),
            format!("{expected} · 2 subagents")
        );
    }
    let rows = fixture().rows(NOW);
    assert_eq!(
        find(&rows, "API rate limiter").line,
        "Writing the token bucket"
    );
    assert_eq!(
        find(&rows, "Dark mode for settings").line,
        "Running visual tests · 1 subagent"
    );
    assert_eq!(data::working_line("Working", 0), "Working");
}

#[test]
fn header_counts_and_sections() {
    let rows = fixture().rows(NOW);
    let section = |t| find(&rows, t).section;
    assert_eq!(section("Staging database migration"), Section::Waiting);
    assert_eq!(section("Flaky payment tests"), Section::Waiting);
    assert_eq!(section("API rate limiter"), Section::Working);
    assert_eq!(section("Onboarding email copy"), Section::Quiet);
    assert_eq!(section("Search indexing spike"), Section::Quiet);
    assert_eq!(section("Nightly load test"), Section::Working);
    // waiting: 3 agents and the failed automation; working: 3 agents and one running
    // automation; quiet: 2 agents and the paused automation. Watching ones count as neither.
    assert_eq!(data::counts(&rows), (4, 4, 3));
    // Waiting first from every machine, then this machine's sections, then the others'.
    let order: Vec<_> = rows.iter().map(|r| (r.host.as_str(), r.section)).collect();
    let mut sorted = order.clone();
    sorted.sort_by_key(|(h, s)| (*s != Section::Waiting, *h != "workbookpro", *s));
    assert_eq!(order, sorted);
    assert_eq!(rows[0].title, "Staging database migration");
    assert_eq!(rows.last().unwrap().host, "megabookpro");
    // An unreachable hub is one row of its own, counted nowhere.
    let offline = data::project(
        "m",
        "p",
        "u",
        vec![],
        vec![],
        vec![],
        Some("timed out".into()),
        NOW,
    );
    assert_eq!(offline.len(), 1);
    assert!(offline[0].error && offline[0].section == Section::Offline);
    assert_eq!(data::counts(&offline), (0, 0, 0));
}
#[test]
fn pinned_automations_by_state_and_unpinned_never() {
    let rows = fixture().rows(NOW);
    let automation = |t| find(&rows, t);
    assert!(!rows.iter().any(|r| r.title == "Unpinned helper"));
    for (title, section) in [
        ("Nightly backup check", Section::Waiting),
        ("Ramp load test", Section::Working),
        ("Watch CI on main", Section::Automations),
        ("Morning digest", Section::Automations),
        ("Weekly dependency bump", Section::Quiet),
    ] {
        assert_eq!(automation(title).section, section, "{title}");
    }
    assert_eq!(
        automation("Nightly backup check").line,
        "failed · Backup volume not mounted: /Volumes/Backup is missing."
    );
    assert_eq!(
        automation("Morning digest").line,
        "scheduled · next in 12 h"
    );
    assert_eq!(
        automation("Weekly dependency bump").line,
        "paused · last ran 7 days ago"
    );
    for (state, section) in [
        ("failed", Section::Waiting),
        ("investigating", Section::Working),
        ("writing", Section::Working),
        ("working", Section::Working),
        ("watching", Section::Automations),
        ("scheduled", Section::Automations),
        ("armed", Section::Automations),
        ("waiting", Section::Automations),
        ("paused", Section::Quiet),
        ("done", Section::Quiet),
    ] {
        assert_eq!(data::automation_section(state), section, "{state}");
    }
}
/// The fixture's app drawn at `width`×`height`, with `selected` highlighted.
fn drawn(width: u16, height: u16, title: &str) -> App {
    let rows = fixture().rows(NOW);
    let selected = rows.iter().position(|r| r.title == title).unwrap();
    let mut app = App::default();
    app.rows = rows;
    app.selected = selected;
    let mut buf = Buffer::empty(Rect::new(0, 0, width, height));
    app.hits = app.render(&mut buf);
    app
}
fn button(app: &App, action: Action) -> (u16, u16) {
    let (r, _) = app
        .hits
        .iter()
        .find(|(_, h)| *h == Hit::Button(action))
        .unwrap_or_else(|| panic!("no {action:?} button"));
    (r.x + r.width / 2, r.y)
}
#[test]
fn buttons_hit_the_right_action() {
    for (width, height) in [(110, 42), (50, 46)] {
        let mut app = drawn(width, height, "Checkout redesign");
        for (action, key) in [
            (Action::Go, 'e'),
            (Action::Answer, 'a'),
            (Action::Dismiss, 'x'),
            (Action::Split, 'o'),
        ] {
            let (x, y) = button(&app, action);
            let hit = app.hit(x, y).unwrap();
            assert_eq!(hit, Hit::Button(action));
            assert_eq!(
                app.tap(hit).unwrap().code,
                crossterm::event::KeyCode::Char(key)
            );
        }
        assert!(
            app.hits
                .iter()
                .all(|(_, h)| *h != Hit::Button(Action::Done))
        );
        // A row's two lines are one target.
        let (rect, _) = *app.hits.iter().find(|(_, h)| *h == Hit::Row(0)).unwrap();
        assert_eq!(rect.height, 2);
        assert_eq!(app.hit(rect.x + 4, rect.y + 1), Some(Hit::Row(0)));
        app.tap(Hit::Row(0));
        assert_eq!(app.selected, 0);
        // An item has Done, not Dismiss.
        let app = drawn(width, height, "Flaky payment tests");
        let _ = button(&app, Action::Done);
        assert!(
            app.hits
                .iter()
                .all(|(_, h)| *h != Hit::Button(Action::Dismiss))
        );
        // An enabled automation offers Run and Pause; a paused one Run and Resume.
        let app = drawn(width, height, "Morning digest");
        for action in [Action::Go, Action::Run, Action::Pause] {
            assert_eq!(
                app.hit(button(&app, action).0, button(&app, action).1),
                Some(Hit::Button(action))
            );
        }
        let app = drawn(width, height, "Weekly dependency bump");
        let _ = button(&app, Action::Resume);
        assert!(
            app.hits
                .iter()
                .all(|(_, h)| *h != Hit::Button(Action::Pause))
        );
    }
}
#[test]
fn automation_buttons_go_through_act_with_id_name_and_operation() {
    let rows = fixture().rows(NOW);
    let calls = RefCell::new(vec![]);
    let fake = |_: &std::path::Path, url: &str, id: &str, name: &str, op: &str| {
        calls
            .borrow_mut()
            .push([url, id, name, op].map(str::to_owned));
        Ok(Automation {
            id: id.into(),
            name: name.into(),
            pinned: true,
            enabled: true,
            kind: "schedule",
            state: "scheduled",
            last_fire_at: None,
            next_at: None,
            error: None,
        })
    };
    let home = std::path::Path::new("/nonexistent");
    let digest = find(&rows, "Morning digest");
    let bump = find(&rows, "Weekly dependency bump");
    for (row, action) in [
        (digest, Action::Run),
        (digest, Action::Pause),
        (bump, Action::Resume),
    ] {
        actions::automation(&fake, home, row, action.operation().unwrap()).unwrap();
    }
    assert_eq!(
        *calls.borrow(),
        [
            ["http://127.0.0.1:4749", "A5", "Morning digest", "run"],
            ["http://127.0.0.1:4749", "A5", "Morning digest", "pause"],
            [
                "http://127.0.0.1:4749",
                "A6",
                "Weekly dependency bump",
                "resume"
            ],
        ]
        .map(|c| c.map(str::to_owned))
    );
    // Only automation rows, only its three operations.
    assert!(actions::automation(&fake, home, find(&rows, "Checkout redesign"), "run").is_err());
    assert!(actions::automation(&fake, home, digest, "delete").is_err());
    assert_eq!(calls.borrow().len(), 3);
    // The real writer refuses a hub it does not know, before any request.
    assert!(actions::automation(&automations::act, home, digest, "run").is_err());
}
#[test]
fn answer_eligibility_and_payload() {
    for kind in ["choice", "confirm"] {
        assert!(question(kind).answerable().is_some());
    }
    for kind in ["multi", "text", "scale", ""] {
        assert!(question(kind).answerable().is_none());
    }
    let mut e = question("choice");
    e.questions.push(e.questions[0].clone());
    assert!(e.answerable().is_none());
    e.answered = json!({"0":"One"});
    assert!(e.answerable().is_some());
    e.answered = json!({"0":"One","1":"Two"});
    assert!(e.answerable().is_none());
    let r = row();
    assert_eq!(
        actions::request(&r, "answer", Some("Two")).unwrap(),
        (
            "questions/actions/answer".into(),
            json!({"messageId":7,"answers":[{"question":"Which?","answer":"Two"}]})
        )
    );
    assert!(actions::request(&r, "answer", Some("bad")).is_err());
    let mut r = row();
    r.entry = Some(question("confirm"));
    assert_eq!(
        actions::request(&r, "answer", Some("Yes")).unwrap().1["answers"][0]["answer"],
        "Yes"
    );
}
#[test]
fn writes_exact_http_and_guards() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let home = std::env::temp_dir().join(format!("rtm-inbox-test-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("settings.json"),
        json!({"remotes":{"test-remote":{"p":url,"bad":"https://example.com"}}}).to_string(),
    )
    .unwrap();
    let server = std::thread::spawn(move || {
        let mut requests = vec![];
        for _ in 0..3 {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut bytes = vec![];
            loop {
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(end) = bytes.windows(4).position(|b| b == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&bytes[..end]);
                    let length: usize = headers
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length: ")
                                .and_then(|s| s.parse().ok())
                        })
                        .unwrap();
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            requests.push(String::from_utf8(bytes).unwrap());
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{\"result\":{\"id\":7}}").unwrap();
        }
        requests
    });
    let mut r = row();
    r.url = url.clone();
    actions::write(&home, &r, "answer", Some("One")).unwrap();
    actions::write(&home, &r, "dismiss", None).unwrap();
    r.entry.as_mut().unwrap().base.kind = "action".into();
    r.entry.as_mut().unwrap().base.key = "inbox-items:9".into();
    actions::write(&home, &r, "done", None).unwrap();
    let requests = server.join().unwrap();
    for (raw, path, body) in [
        (
            &requests[0],
            "questions/actions/answer",
            json!({"messageId":7,"answers":[{"question":"Which?","answer":"One"}]}),
        ),
        (
            &requests[1],
            "questions/actions/dismiss",
            json!({"messageId":7}),
        ),
        (&requests[2], "inbox-items/actions/done", json!({"id":9})),
    ] {
        assert!(raw.starts_with(&format!("POST /api/extensions/{path} HTTP/1.1")));
        assert!(raw.to_lowercase().contains(&format!("origin: {url}")));
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(raw.split_once("\r\n\r\n").unwrap().1)
                .unwrap(),
            json!({"args":body})
        );
    }
    for url in ["http://127.0.0.1:1", "https://example.com"] {
        r.url = url.into();
        for op in ["answer", "dismiss", "done"] {
            assert!(actions::write(&home, &r, op, Some("One")).is_err());
        }
    }
    std::fs::remove_dir_all(home).unwrap();
}
#[derive(Default)]
struct Fake {
    calls: RefCell<Vec<Vec<String>>>,
    close_error: Option<String>,
}
impl Io for Fake {
    fn http(
        &self,
        _: &str,
        _: &str,
        _: &[(&str, &str)],
        _: Option<&str>,
    ) -> anyhow::Result<String> {
        panic!("unexpected HTTP")
    }
    fn run(&self, _: &str, args: &[&str], _: Option<&str>) -> anyhow::Result<String> {
        self.calls
            .borrow_mut()
            .push(args.iter().map(|s| s.to_string()).collect());
        if args.get(1) == Some(&"block")
            && let Some(error) = &self.close_error
        {
            anyhow::bail!("{error}");
        }
        Ok(json!({"block_ids":["block:viewer"]}).to_string())
    }
}
#[test]
fn viewers_and_split_replace() {
    let mut r = row();
    assert!(actions::viewer(&r).unwrap()[2].ends_with("/?inbox=message:7"));
    r.entry = None;
    r.conversation = Some(42);
    assert!(actions::viewer(&r).unwrap()[2].ends_with("/?conversation=42"));
    r.entry = Some(question("choice"));
    let e = r.entry.as_mut().unwrap();
    e.base.kind = "link".into();
    e.url = Some("https://example.com".into());
    assert_eq!(
        &actions::viewer(&r).unwrap()[1..],
        ["open", "https://example.com"]
    );
    for (ext, program) in [
        ("png", "kitten"),
        ("jpg", "kitten"),
        ("jpeg", "kitten"),
        ("gif", "kitten"),
        ("webp", "kitten"),
        ("md", "glow"),
        ("diff", "delta"),
        ("patch", "delta"),
        ("txt", "bat"),
    ] {
        let e = r.entry.as_mut().unwrap();
        e.base.kind = "artifact".into();
        e.path = Some(format!("/tmp/file ' ;.{ext}"));
        let argv = actions::viewer(&r).unwrap();
        assert!(argv.iter().any(|s| s.ends_with(program)));
        assert_eq!(argv.last().unwrap(), &format!("/tmp/file ' ;.{ext}"));
        if ["md", "diff", "patch"].contains(&ext) {
            assert_eq!(argv[0], "sh");
            assert!(!argv[2].contains("/tmp/"));
            assert!(argv[2].contains("read _"));
        }
    }
    r.entry.as_mut().unwrap().path = Some("/tmp".into());
    assert!(actions::viewer(&r).is_err());
    r.entry.as_mut().unwrap().path = Some("~/test.md".into());
    assert!(
        !actions::viewer(&r)
            .unwrap()
            .last()
            .unwrap()
            .starts_with('~')
    );
    let io = Fake::default();
    let mut previous = None;
    assert!(actions::split(&io, None, &mut previous, &r).is_err());
    actions::split(&io, Some("block:inbox"), &mut previous, &r).unwrap();
    actions::split(&io, Some("block:inbox"), &mut previous, &r).unwrap();
    let calls = io.calls.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        &calls[0][..11],
        [
            "--autostart=false",
            "split",
            "-b",
            "block:inbox",
            "--split",
            "right",
            "--ratio",
            "50",
            "--focus=false",
            "--json",
            "--"
        ]
    );
    assert_eq!(
        &calls[1][..4],
        ["--autostart=false", "block", "close", "block:viewer"]
    );
    // A session lookup error is not an already-closed block: never create a second viewer.
    let failing = Fake {
        close_error: Some("session session:000 not found (code=session_not_found)".into()),
        ..Default::default()
    };
    assert!(actions::split(&failing, Some("block:inbox"), &mut previous, &r).is_err());
    assert_eq!(previous.as_deref(), Some("block:viewer"));
    assert_eq!(failing.calls.borrow().len(), 1);
}
#[test]
fn resume_exact_bytes_and_plain_sha256() {
    // printf '%s' 'pid=42:time=1700000000:argv=cnRt,aW5ib3g=:TOKEN' | shasum -a 256
    assert_eq!(resume::report(42,1700000000,"TOKEN").as_bytes(),b"\x1b]7577;pid=42:time=1700000000:argv=cnRt,aW5ib3g=:mac=fe28a547dcd0e4f7ad5d5bf8a6b8041bf71df0466a07de69768078a3f15ef217\x1b\\");
}
#[test]
fn the_phone_gets_its_own_button_and_a_tailnet_link() {
    let clients = json!({"clients":[
        {"client_id":"client:mac","info":{"kind":"app","platform":"macos","label":"workbookpro"},"connection_state":"connected"},
        {"client_id":"client:gone","info":{"kind":"app","platform":"ios","label":"old"},"connection_state":"disconnected"},
        {"client_id":"client:phone","info":{"kind":"app","platform":"ios","label":"megaphone"},"connection_state":"connected"}
    ]});
    let phone = actions::phone(&clients).unwrap();
    assert_eq!(
        (phone.client.as_str(), phone.label.as_str()),
        ("client:phone", "megaphone")
    );
    assert!(actions::phone(&json!({"clients":[clients["clients"][0]]})).is_none());

    // The button shows only while a phone is connected, and taps as `i`.
    let mut app = drawn(50, 46, "Checkout redesign");
    assert!(
        app.hits
            .iter()
            .all(|(_, h)| *h != Hit::Button(Action::Phone))
    );
    app.phone = Some(phone.clone());
    let mut buf = Buffer::empty(Rect::new(0, 0, 50, 46));
    app.hits = app.render(&mut buf);
    let (x, y) = button(&app, Action::Phone);
    let key = app.tap(app.hit(x, y).unwrap()).unwrap();
    assert_eq!(key.code, crossterm::event::KeyCode::Char('i'));

    // A loopback hub of this Mac opens on its `remotes` link; a remote hub on its own.
    let settings =
        json!({"remotes":{"WorkbookPro":{"test":"https://workbookpro.tail0.ts.net:4749/"}}});
    let mut r = row();
    r.entry.as_mut().unwrap().conversation = Some(12);
    assert_eq!(
        actions::phone_url(&settings, "workbookpro", &r).unwrap(),
        "https://workbookpro.tail0.ts.net:4749/?conversation=12&message=7"
    );
    assert!(actions::phone_url(&settings, "megabookpro", &r).is_err());
    let mess = json!({"remotes":{"workbookpro":{"test":"https://dotfiles.workbookpro.mess.sh/"}}});
    assert_eq!(
        actions::phone_url(&mess, "workbookpro", &r).unwrap(),
        "https://dotfiles.workbookpro.mess.sh/?conversation=12&message=7"
    );
    r.entry.as_mut().unwrap().base.kind = "action".into();
    assert!(
        actions::phone_url(&settings, "workbookpro", &r)
            .unwrap()
            .ends_with("/?inbox=message:7")
    );
    r.entry = None;
    r.conversation = Some(42);
    r.url = "https://megabookpro.tail0.ts.net:4749".into();
    assert_eq!(
        actions::phone_url(&settings, "workbookpro", &r).unwrap(),
        "https://megabookpro.tail0.ts.net:4749/?conversation=42"
    );
    r.url = "https://example.com".into();
    assert!(actions::phone_url(&settings, "workbookpro", &r).is_err());

    // It goes to the phone's client only, through client.url.open.
    let home = std::env::temp_dir().join(format!("rtm-phone-test-{}", std::process::id()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join("settings.json"),
        json!({"remotes":{"elsewhere":{"p":"https://megabookpro.tail0.ts.net:4749"}}}).to_string(),
    )
    .unwrap();
    let fake = Fake::default();
    r.url = "https://megabookpro.tail0.ts.net:4749".into();
    actions::open_on_phone(&fake, &home, &phone, &r).unwrap();
    assert_eq!(
        fake.calls.borrow()[0],
        [
            "--autostart=false",
            "-C",
            "client:phone",
            "do",
            "client.url.open",
            "url=https://megabookpro.tail0.ts.net:4749/?conversation=42"
        ]
    );
    // An unknown hub never opens.
    r.url = "https://other.tail0.ts.net:4749".into();
    assert!(actions::open_on_phone(&fake, &home, &phone, &r).is_err());
    assert_eq!(fake.calls.borrow().len(), 1);
    std::fs::remove_dir_all(&home).unwrap();
}
