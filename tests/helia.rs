//! helia support (docs/design/decisions/helia.md): the `SPC r` commands, the list and view buffers
//! and sync, driven through `Editor::handle_key` with evil on, against a fake daemon (a Unix
//! socket server in the test speaking helia's JSON-RPC) and a fake sync replica. What goes
//! through the real helia is in `helia_real.rs` and `helia_pdf.rs`. Everything runs in
//! temporary directories; no real notes are touched.

use edom_example_config as example_config;

use edom_api::host::Host;
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use edom_core::{Editor, KeyOutcome, KeySeq, MemProcesses};
use serde_json::{json, Value};

use edom_helia::prelude::*;
use edom_lsp::Lsp;
use edom_test_support::{keys, type_str};

/// A new editor with the helia package and the lsp package it needs, as edom's sessions
/// have them (decisions 0039, 0043).
pub(crate) fn new_editor() -> Editor {
    let mut ed = Editor::new();
    ed.register_package(edom_api::host::native(edom_lsp::package()));
    ed.register_package(edom_api::host::native(edom_helia::package()));
    ed.package_enable("edom-helia").unwrap(); // off by default (decision 0128)
    ed
}

/// A new editor with the helia package and the owner's keys.
pub(crate) fn owner_editor() -> Editor {
    let mut ed = new_editor();
    example_config::bind(&mut ed);
    ed
}

pub(crate) fn ran(command: &str) -> KeyOutcome {
    KeyOutcome::Ran {
        command: command.to_owned(),
    }
}

/// Answer the open prompt with `answer`.
pub(crate) fn answer(ed: &mut Editor, answer: &str) {
    assert!(
        ed.minibuffer().is_some(),
        "a prompt is open: {:?}",
        ed.message()
    );
    type_str(ed, answer);
    keys(ed, "RET");
}

pub(crate) fn prompt(ed: &Editor) -> String {
    ed.minibuffer()
        .unwrap_or_else(|| panic!("a prompt is open; message {:?}", ed.message()))
        .prompt()
        .to_owned()
}

pub(crate) fn candidates(ed: &Editor) -> Vec<String> {
    ed.minibuffer()
        .expect("a prompt is open")
        .candidates()
        .iter()
        .map(|c| c.text.clone())
        .collect()
}

/// Wait until every helia call has been answered and handled.
pub(crate) fn settle(ed: &mut Editor) {
    let started = Instant::now();
    loop {
        ed.poll_background();
        if !ed.api().helia_busy() {
            std::thread::sleep(Duration::from_millis(5));
            ed.poll_background();
            if !ed.api().helia_busy() {
                return;
            }
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "timed out waiting for helia"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Poll until `done` holds.
pub(crate) fn wait_for(ed: &mut Editor, what: &str, done: impl Fn(&Editor) -> bool) {
    let started = Instant::now();
    while !done(ed) {
        ed.poll_background();
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "timed out waiting for {what}; text {:?}, message {:?}",
            ed.text(),
            ed.message()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

pub(crate) fn line_at_point(ed: &Editor) -> String {
    let b = ed.buffer(ed.current_buffer()).unwrap();
    let line = b.line_of(b.point());
    b.substring(b.line_start(line), b.line_end(line)).unwrap()
}

/// Put point on the first line containing `needle`, at the needle.
pub(crate) fn goto(ed: &mut Editor, needle: &str) {
    let id = ed.current_buffer();
    let text = ed.buffer(id).unwrap().text();
    let byte = text
        .find(needle)
        .unwrap_or_else(|| panic!("no {needle:?} in\n{text}"));
    let pos = text[..byte].chars().count();
    ed.set_point(id, pos).unwrap();
}

// ----- a project in a temporary directory --------------------------------------------------------

struct Project {
    root: PathBuf,
}

impl Project {
    fn new(name: &str) -> Project {
        // Short: a Unix socket's path has to fit in about 104 bytes.
        let root = std::env::temp_dir().join(format!("eh-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("entries")).unwrap();
        std::fs::write(
            root.join("helia.toml"),
            "[project]\nid-prefix = \"me\"\ndefault-visibility = \"public\"\nauthor = \"Ada\"\n",
        )
        .unwrap();
        let root = root.canonicalize().unwrap();
        Project { root }
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    fn socket(&self) -> PathBuf {
        self.root.join(".helia").join("daemon.sock")
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

type Handler = dyn Fn(&str, &Value) -> Result<Value, (i64, String)> + Send + Sync;

/// A daemon in the test: answers each request with `handler`, and records it.
struct FakeDaemon {
    requests: Arc<Mutex<Vec<(String, Value)>>>,
    /// The connections, for notifications.
    streams: Arc<Mutex<Vec<std::os::unix::net::UnixStream>>>,
}

impl FakeDaemon {
    fn start(
        socket: &Path,
        handler: impl Fn(&str, &Value) -> Result<Value, (i64, String)> + Send + Sync + 'static,
    ) -> FakeDaemon {
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(socket);
        let listener = UnixListener::bind(socket).unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let handler: Arc<Handler> = Arc::new(handler);
        let log = requests.clone();
        let streams = Arc::new(Mutex::new(Vec::new()));
        let kept = streams.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                kept.lock().unwrap().push(stream.try_clone().unwrap());
                let (handler, log) = (handler.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut out = stream.try_clone().unwrap();
                    for line in std::io::BufReader::new(stream).lines() {
                        let Ok(line) = line else { return };
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let method = request["method"].as_str().unwrap_or_default().to_owned();
                        let params = request["params"].clone();
                        log.lock().unwrap().push((method.clone(), params.clone()));
                        let answer = match handler(&method, &params) {
                            Ok(result) => {
                                json!({"jsonrpc": "2.0", "id": request["id"], "result": result})
                            }
                            Err((code, message)) => json!({"jsonrpc": "2.0", "id": request["id"],
                                "error": {"code": code, "message": message}}),
                        };
                        if out.write_all(format!("{answer}\n").as_bytes()).is_err() {
                            return;
                        }
                    }
                });
            }
        });
        FakeDaemon { requests, streams }
    }

    /// Send the notification `method` on every connection.
    fn notify(&self, method: &str) {
        let line = format!(
            "{}\n",
            json!({"jsonrpc": "2.0", "method": method, "params": {"ids": [], "changed": []}})
        );
        for stream in self.streams.lock().unwrap().iter_mut() {
            let _ = stream.write_all(line.as_bytes());
        }
    }

    fn methods(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|(m, _)| m.clone())
            .collect()
    }

    fn params_of(&self, method: &str) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }
}

const MONOID: &str = "#import \"@base/definition\": definition\n#show: definition\n\
#helia.meta(title: [Monoid], tags: (\"algebra\",))\n\nA monoid <unit-law> with @me-2 and \
#helia.link(\"me-3\")[three].\n\n#let unit = 1\nUse #unit here.\n";
const TODO: &str = "#import \"@base/todo\": todo\n#show: todo\n#helia.meta(title: [Write proof], status: \"pending\")\n";

/// The entries, todo facts, kinds and renders of the fake project.
struct Notes {
    statuses: Mutex<HashMap<String, String>>,
    root: PathBuf,
}

impl Notes {
    fn answer(&self, method: &str, params: &Value) -> Result<Value, (i64, String)> {
        let entry = |id: &str, title: &str, kind: &str, tags: Value, mtime: i64| {
            json!({"id": id, "title": title, "kind": kind, "tags": tags,
                   "path": format!("entries/{id}.hel"), "mtime": mtime, "visibility": "public"})
        };
        let id = params.get("id").and_then(Value::as_str).unwrap_or_default();
        match method {
            "entries.list" => {
                let mut list = json!([
                    entry("me-1", "Monoid", "definition", json!(["algebra"]), 10),
                    entry(
                        "me-2",
                        "Write proof",
                        "todo",
                        json!(["algebra", "todo"]),
                        30
                    ),
                    entry("me-3", "Lemma", "note", json!(["agent-authored"]), 20),
                    entry("me-4", "Older", "todo", json!([]), 5),
                ]);
                // The todos' status, due date and priority, when asked for.
                if params.get("fields").is_some() {
                    let statuses = self.statuses.lock().unwrap();
                    list[1]["fields"] = json!({"status": statuses["me-2"], "due": "2026-12-01",
                                               "priority": "high"});
                    list[3]["fields"] = json!({"status": statuses["me-4"], "due": ""});
                }
                Ok(list)
            }
            // The project's author, as helia reads it from helia.toml.
            "config.get" => {
                let toml = std::fs::read_to_string(self.root.join("helia.toml")).unwrap();
                let author = toml
                    .lines()
                    .find_map(|l| l.strip_prefix("author = "))
                    .map(|a| a.trim_matches('"').to_owned());
                Ok(json!({"root": self.root, "author": author, "assets": []}))
            }
            "kinds.list" => Ok(json!([{"name": "definition"}, {"name": "note"}, {"name": "todo"}])),
            "query.run" => {
                let program = params["program"].as_str().unwrap_or_default();
                let statuses = self.statuses.lock().unwrap();
                if program.starts_with("?X, ?S, ?D -: todo") {
                    Ok(json!([
                        {"X": {"id": "me-2", "title": "Write proof"}, "S": statuses["me-2"], "D": "2026-12-01"},
                        {"X": {"id": "me-4", "title": "Older"}, "S": statuses["me-4"], "D": ""},
                    ]))
                } else if program.contains("\"priority\"") {
                    Ok(json!([{"X": {"id": "me-2", "title": "Write proof"}, "P": "high"}]))
                } else if program.starts_with("?X -: entry ?X, ?X = \"me-") {
                    Ok(json!([{"X": {"id": "me-2", "title": "Write proof"}}]))
                } else if program.starts_with("?T -:") {
                    Ok(json!([{"T": "algebra"}, {"T": "category-theory"}, {"T": "todo"}]))
                } else if program.starts_with("?X -: tag ?X")
                    || program.starts_with("?X -: link ?X")
                {
                    Ok(json!([{"X": {"id": "me-1", "title": "Monoid"}}]))
                } else {
                    Ok(json!([]))
                }
            }
            "entry.get" => match id {
                "me-1" | "me-2" | "me-3" | "me-4" => {
                    let status = self.statuses.lock().unwrap().get(id).cloned();
                    Ok(
                        json!({"id": id, "path": format!("entries/{id}.hel"), "meta": {"status": status}}),
                    )
                }
                "@base/q" => Ok(json!({"id": id, "source": "#let far = 2\n"})),
                _ => Err((-32002, format!("no entry `{id}`"))),
            },
            "entry.set" => {
                assert_eq!(params["field"], "status");
                let value = params["value"].as_str().unwrap().to_owned();
                self.statuses.lock().unwrap().insert(id.to_owned(), value);
                Ok(json!({"path": "x", "changed": true}))
            }
            "entry.create" => {
                let title = params["fields"]["title"].as_str().unwrap_or_default();
                let path = self.root.join("entries/me-9.hel");
                let text = format!("#helia.meta(title: [{title}])\n\n");
                std::fs::write(&path, &text).unwrap();
                Ok(json!({"id": "me-9", "path": path, "cursor": text.len()}))
            }
            "entry.render" => Ok(json!({"html": format!(
                "<div><header><h2 class=\"helia-heading\">Entry {id}</h2>\
                 <div class=\"helia-meta\"><span class=\"helia-tag\" data-tag=\"algebra\">algebra</span></div></header>\
                 <div class=\"helia-body\"><p>Links to <a data-entry=\"me-2\">the todo</a>.</p></div></div>"
            )})),
            "entry.backlinks" => Ok(json!(["me-3"])),
            other => Err((-32601, format!("no method {other}"))),
        }
    }
}

fn notes_daemon(project: &Project) -> FakeDaemon {
    let mut statuses = HashMap::new();
    statuses.insert("me-2".to_owned(), "pending".to_owned());
    statuses.insert("me-4".to_owned(), "in-progress".to_owned());
    let notes = Notes {
        statuses: Mutex::new(statuses),
        root: project.root.clone(),
    };
    FakeDaemon::start(&project.socket(), move |m, p| notes.answer(m, p))
}

fn editor(project: &Project) -> Editor {
    project.write("entries/me-1.hel", MONOID);
    project.write("entries/me-2.hel", TODO);
    project.write("entries/me-3.hel", "#let other = 3\n");
    project.write("entries/me-4.hel", TODO);
    let mut ed = owner_editor();
    ed.set_evil(true);
    ed.api().set_helia_default_root(Some(project.root.clone()));
    // A real `helia` is never run by accident.
    let processes = Arc::new(MemProcesses::new());
    ed.set_process_runner(processes);
    ed.trust_directory(&project.root, false).unwrap();
    ed
}

// ----- the daemon --------------------------------------------------------------------------------

#[test]
fn the_owners_spc_r_keys_reach_defined_commands() {
    let mut ed = owner_editor();
    ed.set_evil(true);
    let bound: Vec<(String, String)> = ed
        .layer_bindings(edom_core::evil::EVIL_LEADER_LAYER)
        .unwrap()
        .iter()
        .map(|(key, target)| (key.to_string(), format!("{target:?}")))
        .filter(|(key, _)| key.starts_with("SPC r "))
        .collect();
    assert_eq!(bound.len(), 39, "{bound:?}");
    for (key, _) in &bound {
        let seq: KeySeq = key.parse().unwrap();
        let described = ed.describe_key(&seq).unwrap();
        assert!(
            described.spec.is_some(),
            "{key}: {} is defined",
            described.command
        );
        assert!(described.command.starts_with("helia-"), "{key}");
    }
}

// spec: packages/helia#R10, packages/helia#R11, packages/helia#R45, packages/helia#R46, packages/helia#R47, packages/helia#R48, packages/helia#R9
#[test]
fn find_lists_entries_recent_first_and_visits_or_creates() {
    let project = Project::new("find");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    assert_eq!(keys(&mut ed, "SPC r f"), ran("helia-notes-find"));
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Entry: ");
    // Unlisted (agent-authored) entries are left out; the newest come first.
    assert_eq!(
        candidates(&ed),
        [
            "Write proof  me-2  todo  :algebra:todo",
            "Monoid  me-1  definition  :algebra",
            "Older  me-4  todo"
        ]
    );
    answer(&mut ed, "monoid");
    settle(&mut ed);
    let monoid = ed.current_buffer();
    assert_eq!(
        ed.buffer_file(monoid),
        Some(project.root.join("entries/me-1.hel").as_path())
    );
    assert_eq!(ed.api().helia_recent(), ["me-1"]);
    // Typst highlighting for entries.
    assert_eq!(
        ed.buffer(monoid).unwrap().language(),
        Some(edom_core::edom_syntax::Language::Typst)
    );

    // Recently visited first now; `SPC r u` shows the unlisted ones too.
    keys(&mut ed, "SPC r u");
    assert_eq!(ed.message(), Some("helia: unlisted entries shown"));
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    assert_eq!(candidates(&ed)[0], "Monoid  me-1  definition  :algebra");
    assert_eq!(candidates(&ed).len(), 4);

    // Input that matches nothing makes an entry of a kind read next.
    answer(&mut ed, "Brand new idea");
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Kind (default note): ");
    assert_eq!(candidates(&ed), ["note", "definition", "todo"]);
    keys(&mut ed, "RET");
    settle(&mut ed);
    let created = &daemon.params_of("entry.create")[0];
    assert_eq!(created["kind"], "note");
    assert_eq!(created["fields"]["title"], "Brand new idea");
    let new = ed.current_buffer();
    assert_eq!(
        ed.buffer_file(new),
        Some(project.root.join("entries/me-9.hel").as_path())
    );
    // Point is at the cursor the daemon gave: the end.
    let b = ed.buffer(new).unwrap();
    assert_eq!(b.point(), b.len_chars());
    assert_eq!(ed.api().helia_recent()[0], "me-9");

    // The new entry is found at once, though the daemon's list does not have it yet: it
    // indexes new files on its own time (HEL-0021).
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    assert!(
        candidates(&ed)
            .iter()
            .any(|c| c.starts_with("Brand new idea  me-9  note")),
        "{:?}",
        candidates(&ed)
    );
    assert!(candidates(&ed)[0].starts_with("Brand new idea"));
}

// spec: packages/helia#R14, packages/helia#R18, packages/helia#R59
#[test]
fn the_agenda_lists_todos_and_its_keys_act_on_rows() {
    let project = Project::new("agenda");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    assert_eq!(keys(&mut ed, "SPC r a"), ran("helia-notes-agenda"));
    settle(&mut ed);
    let list = ed.current_buffer();
    assert!(ed.api().is_helia_list(list));
    assert_eq!(ed.buffer_name(list), Some("*helia: Agenda*"));
    let text = ed.text();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with(" Agenda   RET follow"), "{text}");
    assert!(
        lines[2].starts_with(" 2026-12-01  pending      high"),
        "{text}"
    );
    assert!(lines[2].contains("Write proof"));
    assert!(lines[3].contains("in-progress") && lines[3].contains("Older"));
    assert_eq!(lines.len(), 4, "only open todos: {text}");
    assert!(ed.buffer(list).unwrap().is_read_only());
    assert!(line_at_point(&ed).contains("Write proof"));

    // `t` cycles the row's status, and the list is read again.
    assert_eq!(keys(&mut ed, "t"), ran("helia-notes-cycle-status"));
    settle(&mut ed);
    assert_eq!(daemon.params_of("entry.set")[0]["value"], "in-progress");
    assert_eq!(ed.message(), Some("helia: me-2 -> in-progress"));
    assert!(ed.text().lines().nth(2).unwrap().contains("in-progress"));

    // RET on a status lists the entries with it.
    goto(&mut ed, "in-progress");
    assert_eq!(keys(&mut ed, "RET"), ran("helia-notes-list-dwim"));
    settle(&mut ed);
    assert_eq!(
        ed.buffer_name(ed.current_buffer()),
        Some("*helia: Status: in-progress*")
    );
    assert_eq!(ed.text().lines().count(), 4);

    // `gt` groups by tag; TAB folds a group.
    keys(&mut ed, "SPC r q t");
    settle(&mut ed);
    let text = ed.text();
    assert!(text.contains("\nalgebra\n"), "{text}");
    assert!(text.contains("\nOther\n"), "{text}");
    goto(&mut ed, "algebra\n");
    keys(&mut ed, "TAB");
    assert!(ed.text().contains("algebra…"), "{}", ed.text());
    keys(&mut ed, "g t");
    assert!(!ed.text().contains("\nOther"));

    // `q` shows the buffer shown before.
    let todos = ed.current_buffer();
    assert_eq!(keys(&mut ed, "q"), ran("helia-notes-list-quit"));
    assert_ne!(ed.current_buffer(), todos);
}

// spec: packages/helia#R19
#[test]
fn a_preview_follows_links_with_history_and_backlinks() {
    let project = Project::new("view");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    ed.open_file(project.root.join("entries/me-1.hel")).unwrap();
    assert_eq!(keys(&mut ed, "SPC r p"), ran("helia-preview"));
    settle(&mut ed);
    let view = ed.current_buffer();
    assert!(ed.api().is_helia_view(view));
    assert_eq!(ed.text(), "Entry me-1\n\nalgebra\n\nLinks to the todo.");
    assert_eq!(ed.buffer_name(view), Some("*helia: me-1*"));
    // TAB goes from target to target.
    assert_eq!(keys(&mut ed, "TAB"), ran("helia-view-next-target"));
    assert_eq!(ed.point(), "Entry me-1\n\n".len());
    keys(&mut ed, "TAB");
    assert_eq!(ed.point(), "Entry me-1\n\nalgebra\n\nLinks to ".len());
    // RET on an entry link shows that entry in the same buffer.
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert_eq!(ed.current_buffer(), view);
    assert!(ed.text().starts_with("Entry me-2"));
    assert_eq!(
        ed.api().helia_view_page(view).as_deref(),
        Some("entry me-2")
    );
    // C-o goes back, L forward.
    assert_eq!(keys(&mut ed, "C-o"), ran("helia-view-back"));
    settle(&mut ed);
    assert!(ed.text().starts_with("Entry me-1"));
    keys(&mut ed, "L");
    settle(&mut ed);
    assert!(ed.text().starts_with("Entry me-2"));
    // A tag is a listing page.
    goto(&mut ed, "algebra");
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert_eq!(ed.text(), "Tag: algebra\n\n1 entry\n\n• Monoid me-1");
    assert_eq!(ed.buffer_name(view), Some("*helia: Tag: algebra*"));
    keys(&mut ed, "H");
    settle(&mut ed);
    // B lists the backlinks.
    keys(&mut ed, "B");
    settle(&mut ed);
    assert!(
        ed.text().starts_with("Backlinks: me-2\n\nme-2\n\n1 entry"),
        "{}",
        ed.text()
    );
    assert!(daemon.methods().contains(&"entry.render".to_owned()));
    // `e` visits the source of the entry link at point.
    goto(&mut ed, "Monoid");
    assert_eq!(keys(&mut ed, "e"), ran("helia-view-edit"));
    settle(&mut ed);
    assert_eq!(
        ed.buffer_file(ed.current_buffer()),
        Some(project.root.join("entries/me-1.hel").as_path())
    );

    // From a list, `p` previews the row on the right and the list stays selected.
    keys(&mut ed, "SPC r a");
    settle(&mut ed);
    let list = ed.current_buffer();
    keys(&mut ed, "p");
    settle(&mut ed);
    assert_eq!(ed.current_buffer(), list);
    assert_eq!(ed.window_count(), 2);
    let shown: Vec<_> = ed
        .windows()
        .into_iter()
        .filter_map(|w| ed.window_buffer(w))
        .collect();
    let preview = *shown.iter().find(|b| **b != list).unwrap();
    assert!(ed.buffer(preview).unwrap().text().starts_with("Entry me-2"));
}

// spec: packages/helia#R65
#[test]
fn a_page_over_8_mib_is_refused_and_history_keeps_100_pages() {
    let project = Project::new("view2");
    let _daemon = FakeDaemon::start(&project.socket(), |method, params| match method {
        "entry.render" if params["id"] == "me-1" => Ok(json!({
            "html": format!("<p>{}</p>", "x".repeat(edom_helia::HELIA_PAGE_LIMIT))
        })),
        "entry.render" => Ok(json!({"html": format!(
            "<div><p>Entry {}: <a data-entry=\"me-2\">next</a></p></div>",
            params["id"].as_str().unwrap_or_default()
        )})),
        _ => Ok(json!([])),
    });
    let mut ed = editor(&project);
    ed.open_file(project.root.join("entries/me-1.hel")).unwrap();
    keys(&mut ed, "SPC r p");
    settle(&mut ed);
    assert_eq!(
        ed.message(),
        Some("helia: the page of me-1 is larger than 8 MiB")
    );
    assert!(ed.text().len() < 1000, "the page is not shown");
    // From an entry that renders, the same link followed 105 times.
    ed.open_file(project.root.join("entries/me-2.hel")).unwrap();
    keys(&mut ed, "SPC r p");
    settle(&mut ed);
    for _ in 0..105 {
        keys(&mut ed, "TAB");
        assert_eq!(keys(&mut ed, "RET"), ran("helia-view-dwim"));
        settle(&mut ed);
    }
    for _ in 0..100 {
        assert_eq!(keys(&mut ed, "C-o"), ran("helia-view-back"));
        settle(&mut ed);
    }
    assert!(matches!(keys(&mut ed, "C-o"), KeyOutcome::Failed { .. }));
    assert_eq!(ed.message(), Some("helia-error: No previous page"));
}

// spec: packages/helia#R11, packages/helia#R51
#[test]
fn insert_todo_here_and_backlinks_edit_through_transactions() {
    let project = Project::new("insert");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    let id = ed.open_file(project.root.join("entries/me-3.hel")).unwrap();
    let end = ed.buffer(id).unwrap().len_chars();
    ed.set_point(id, end).unwrap();
    keys(&mut ed, "SPC r i");
    settle(&mut ed);
    answer(&mut ed, "Write proof");
    assert_eq!(prompt(&ed), "Insert as: ");
    keys(&mut ed, "RET");
    assert_eq!(ed.text(), "#let other = 3\n@me-2");
    keys(&mut ed, "u");
    assert_eq!(ed.text(), "#let other = 3\n");

    // A prefix argument transcludes.
    keys(&mut ed, "SPC u SPC r i");
    settle(&mut ed);
    answer(&mut ed, "Monoid");
    assert_eq!(ed.text(), "#let other = 3\n#helia.transclude(\"me-1\")");

    // A todo made here is transcluded and the buffer saved.
    // On an empty line of its own, as evil inserts before the character under the cursor.
    keys(&mut ed, "o ESC");
    keys(&mut ed, "SPC r T");
    answer(&mut ed, "Call Bob");
    settle(&mut ed);
    assert_eq!(daemon.params_of("entry.create")[0]["kind"], "todo");
    assert_eq!(
        daemon.params_of("entry.create")[0]["fields"]["author"],
        "Ada"
    );
    assert!(
        ed.text()
            .ends_with("me-1\")\n#helia.transclude(\"me-9\")\n"),
        "{}",
        ed.text()
    );
    assert_eq!(
        std::fs::read_to_string(project.root.join("entries/me-3.hel")).unwrap(),
        ed.text()
    );
    assert_eq!(ed.message(), Some("helia: todo me-9"));

    keys(&mut ed, "SPC r b");
    settle(&mut ed);
    assert_eq!(
        ed.buffer_name(ed.current_buffer()),
        Some("*helia-backlinks: me-3*")
    );
    assert!(ed.text().contains("from"), "{}", ed.text());
}

// ----- the header's fields (HEL-0016) -------------------------------------------------------------

// spec: packages/helia#R58
#[test]
fn a_due_date_that_is_no_date_is_refused_and_nothing_is_sent() {
    let project = Project::new("due");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    ed.open_file(project.root.join("entries/me-2.hel")).unwrap();
    assert_eq!(keys(&mut ed, "SPC r D"), ran("helia-notes-set-due"));
    answer(&mut ed, "2026-02-30");
    settle(&mut ed);
    assert_eq!(ed.message(), Some("bad-input: helia: no date 2026-02-30"));
    assert!(daemon.params_of("entry.set").is_empty());
}

// spec: packages/helia#R55
#[test]
fn a_visibility_from_lisp_must_be_one_of_the_five() {
    let project = Project::new("vis2");
    let mut ed = editor(&project);
    let path = project.write("entries/me-5.hel", "#helia.meta(title: [A])\n");
    let buffer = ed.open_file(&path).unwrap();
    let outcome = ed.run_command_with_args(
        "helia-notes-set-visibility",
        None,
        vec![edom_protocol::Value::Str("secret\", x: (".to_owned())],
    );
    assert!(
        matches!(&outcome, KeyOutcome::Failed { error, .. } if error.kind == edom_api::BAD_INPUT),
        "{outcome:?}"
    );
    assert_eq!(
        ed.message(),
        Some("bad-input: helia: no visibility secret\", x: (")
    );
    assert_eq!(
        ed.buffer(buffer).unwrap().text(),
        "#helia.meta(title: [A])\n"
    );
}

// spec: packages/helia#R29
#[test]
fn evil_indent_and_newline_follow_brackets_in_entries() {
    let project = Project::new("indent");
    let mut ed = editor(&project);
    let path = project.write("entries/me-8.hel", "#quote[\nquoted\n    more\n]\n");
    let buffer = ed.open_file(&path).unwrap();
    keys(&mut ed, "= G");
    assert_eq!(
        ed.buffer(buffer).unwrap().text(),
        "#quote[\n  quoted\n  more\n]\n"
    );
    // A new line inside brackets goes in; one starting with a closer comes back out.
    keys(&mut ed, "g g o");
    type_str(&mut ed, "new");
    keys(&mut ed, "ESC");
    assert_eq!(
        ed.buffer(buffer).unwrap().text(),
        "#quote[\n  new\n  quoted\n  more\n]\n"
    );
}

// ----- links to URLs from SPC r i (HEL-0018) -------------------------------------------------------

/// An entry buffer holding `text`, point at its end, in normal state.
fn entry_with(ed: &mut Editor, project: &Project, name: &str, text: &str) -> edom_core::BufferId {
    let path = project.write(&format!("entries/{name}.hel"), text);
    ed.open_file(&path).unwrap()
}

fn text_of(ed: &Editor, buffer: edom_core::BufferId) -> String {
    ed.buffer(buffer).unwrap().text()
}

// spec: packages/helia#R16
#[test]
fn a_typed_or_clipboard_url_inserts_a_typst_link() {
    let project = Project::new("url");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    let buffer = entry_with(&mut ed, &project, "me-5", "See .\n");
    goto(&mut ed, ".");
    // A URL typed into the picker, then the text.
    assert_eq!(keys(&mut ed, "SPC r i"), ran("helia-notes-insert"));
    settle(&mut ed);
    answer(&mut ed, "https://example.com/a\"b");
    assert_eq!(prompt(&ed), "Link text: ");
    answer(&mut ed, "the [x] page");
    assert_eq!(
        text_of(&ed, buffer),
        "See #link(\"https://example.com/a\\\"b\")[the \\[x\\] page].\n"
    );
    // One undo step.
    keys(&mut ed, "ESC u");
    assert_eq!(text_of(&ed, buffer), "See .\n");
    // The clipboard's URL is offered first; no text makes a plain link.
    ed.kill_new("https://clip.example/x".to_owned());
    goto(&mut ed, ".");
    keys(&mut ed, "SPC r i");
    settle(&mut ed);
    assert_eq!(candidates(&ed)[0], "https://clip.example/x");
    assert_eq!(
        ed.minibuffer().unwrap().candidates()[0]
            .annotation
            .as_deref(),
        Some("URL link (clipboard)")
    );
    assert!(candidates(&ed).len() > 1, "the entries follow");
    keys(&mut ed, "RET");
    assert_eq!(prompt(&ed), "Link text: ");
    keys(&mut ed, "RET");
    assert_eq!(
        text_of(&ed, buffer),
        "See #link(\"https://clip.example/x\").\n"
    );
    // An entry is still linked as before.
    keys(&mut ed, "ESC");
    keys(&mut ed, "SPC r i");
    settle(&mut ed);
    answer(&mut ed, "Monoid");
    answer(&mut ed, "link");
    assert!(
        text_of(&ed, buffer).contains("@me-1"),
        "{}",
        text_of(&ed, buffer)
    );
    // Text that is neither an entry nor a URL is refused.
    keys(&mut ed, "ESC SPC r i");
    settle(&mut ed);
    answer(&mut ed, "zzzz no such");
    assert!(ed.message().unwrap_or_default().contains("no entry or URL"));
}

// spec: packages/helia#R16
#[test]
fn a_selection_is_the_links_text_and_a_bare_url_becomes_a_link_in_place() {
    let project = Project::new("url2");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    let buffer = entry_with(&mut ed, &project, "me-5", "Read the docs today.\n");
    // The selection is the text: `the docs`.
    goto(&mut ed, "the docs");
    keys(&mut ed, "v e e");
    keys(&mut ed, "SPC r i");
    settle(&mut ed);
    answer(&mut ed, "https://docs.example");
    assert_eq!(
        text_of(&ed, buffer),
        "Read #link(\"https://docs.example\")[the docs] today.\n"
    );
    keys(&mut ed, "u");
    assert_eq!(text_of(&ed, buffer), "Read the docs today.\n");
    // A bare URL at point: in place, point in the brackets, in insert state.
    let other = entry_with(&mut ed, &project, "me-6", "See https://a.example/x. Done\n");
    goto(&mut ed, "a.example");
    keys(&mut ed, "SPC r i");
    assert_eq!(
        text_of(&ed, other),
        "See #link(\"https://a.example/x\")[]. Done\n"
    );
    type_str(&mut ed, "A");
    assert_eq!(
        text_of(&ed, other),
        "See #link(\"https://a.example/x\")[A]. Done\n"
    );
    // A selection that is a URL: likewise.
    let third = entry_with(&mut ed, &project, "me-7", "Go https://b.example now\n");
    keys(&mut ed, "ESC");
    goto(&mut ed, "https://b");
    keys(&mut ed, "v E");
    keys(&mut ed, "SPC r i");
    assert_eq!(
        text_of(&ed, third),
        "Go #link(\"https://b.example\")[] now\n"
    );
    assert_eq!(ed.evil_state(), Some(edom_core::EvilState::Insert));
    let at = ed.point();
    assert_eq!(ed.buffer(third).unwrap().char_at(at), Some(']'));
}

// ----- preview in the browser starts the server (HEL-0020) ------------------------------------------

/// A `helia` whose `serve` keeps running (`exit` None) or exits at once with `exit`.
fn serving_helia(ed: &mut Editor, exit: Option<i32>) -> Arc<MemProcesses> {
    let processes = Arc::new(MemProcesses::new());
    processes.piped_program("helia", move |_| edom_core::FakePiped {
        start: b"serving\n".to_vec(),
        exit_on_eof: exit,
        ..edom_core::FakePiped::new(|_| edom_core::FakePipeReply::default())
    });
    ed.set_process_runner(processes.clone());
    processes
}

const PAGE: &str = "http://localhost:1313/me-1.html";

/// A network where nothing listens on helia serve's port.
fn no_server() -> Arc<edom_core::MemNet> {
    let net = Arc::new(edom_core::MemNet::new());
    net.fail(
        "http://127.0.0.1:1313/",
        edom_core::NetError::new(edom_core::NetErrorKind::Failed, "connection refused"),
    );
    net
}

// spec: packages/helia#R22
#[test]
fn preview_in_browser_starts_the_server_and_opens_the_page_when_it_answers() {
    let project = Project::new("serveup");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    let net = no_server();
    ed.set_fetcher(net.clone());
    let processes = serving_helia(&mut ed, None);
    ed.open_file(project.root.join("entries/me-1.hel")).unwrap();
    assert_eq!(keys(&mut ed, "SPC r B"), ran("helia-notes-preview-browser"));
    // Nothing answers: the server is started, and input goes on while it is waited for.
    wait_for(&mut ed, "the server to start", |ed| {
        ed.view().helia_serving()
    });
    wait_for(&mut ed, "the message", |ed| {
        ed.message() == Some("helia: starting the notes server...")
    });
    assert!(ed.find_page_buffer(PAGE).is_none());
    assert_eq!(keys(&mut ed, "j"), ran("evil-next-visual-line"));
    // It answers: the page opens.
    net.serve("http://127.0.0.1:1313/", "text/html", "<p>up</p>");
    net.serve(PAGE, "text/html", "<p>Monoid</p>");
    wait_for(&mut ed, "the page", |ed| {
        ed.find_page_buffer(PAGE).is_some()
    });
    let serves = |p: &MemProcesses| {
        p.spawned()
            .iter()
            .filter(|c| c.args.first().map(String::as_str) == Some("serve"))
            .count()
    };
    assert_eq!(serves(&processes), 1);
    // A server that is up is used at once, and not started again.
    ed.open_file(project.root.join("entries/me-1.hel")).unwrap();
    keys(&mut ed, "SPC r B");
    settle(&mut ed);
    let shown = ed.page(ed.current_buffer()).map(|p| p.url().to_owned());
    assert_eq!(shown.as_deref(), Some(PAGE));
    assert_eq!(serves(&processes), 1);
}

// spec: packages/helia#R22
#[test]
fn preview_in_browser_gives_up_when_the_server_exits_or_never_answers() {
    let project = Project::new("servedown");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    ed.set_fetcher(no_server());
    serving_helia(&mut ed, Some(1));
    ed.open_file(project.root.join("entries/me-1.hel")).unwrap();
    keys(&mut ed, "SPC r B");
    wait_for(&mut ed, "it to give up", |ed| {
        ed.message()
            .is_some_and(|m| m.contains("exited before it was ready"))
    });
    assert!(ed.find_page_buffer(PAGE).is_none());
    // A server that runs and never answers: given up after the wait.
    let project = Project::new("servemute");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    ed.set_fetcher(no_server());
    serving_helia(&mut ed, None);
    ed.api().set_helia_serve_wait(Duration::from_millis(300));
    ed.open_file(project.root.join("entries/me-1.hel")).unwrap();
    keys(&mut ed, "SPC r B");
    wait_for(&mut ed, "it to give up", |ed| {
        ed.message()
            .is_some_and(|m| m.contains("did not answer within 0.3 s"))
    });
}

// spec: packages/helia#R21, packages/helia#R69, packages/helia#R72
#[test]
fn serve_build_and_sync_run_with_their_output_in_buffers() {
    let project = Project::new("serve");
    let mut ed = editor(&project);
    let processes = Arc::new(MemProcesses::new());
    // `helia serve` keeps running until it is stopped.
    processes.piped_program("helia", |_| edom_core::FakePiped {
        start: b"serving\n".to_vec(),
        exit_on_eof: None,
        ..edom_core::FakePiped::new(|_| edom_core::FakePipeReply::default())
    });
    ed.set_process_runner(processes.clone());
    assert_eq!(keys(&mut ed, "SPC r S l"), ran("helia-notes-serve-status"));
    assert_eq!(ed.message(), Some("helia: not serving from edom"));
    keys(&mut ed, "SPC r S s");
    assert_eq!(ed.message(), Some("helia: serving http://localhost:1313/"));
    assert!(ed.api().helia_serving());
    keys(&mut ed, "SPC r S s");
    assert_eq!(ed.message(), Some("helia: already serving"));
    keys(&mut ed, "SPC r S k");
    assert_eq!(ed.message(), Some("helia: stopped serving"));
    wait_for(&mut ed, "the server to stop", |ed| {
        !ed.view().helia_serving()
    });
    // No sync.sh: say so.
    keys(&mut ed, "SPC r s");
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(said.contains("helia: no executable sync.sh"), "{said}");
}

// spec: packages/helia#R101
#[test]
fn serve_takes_allow_edit_only_when_the_owner_turns_it_on() {
    let project = Project::new("serve-edit");
    let mut ed = editor(&project);
    let processes = Arc::new(MemProcesses::new());
    processes.piped_program("helia", |_| edom_core::FakePiped {
        exit_on_eof: None,
        ..edom_core::FakePiped::new(|_| edom_core::FakePipeReply::default())
    });
    ed.set_process_runner(processes.clone());
    let serve_args = |processes: &MemProcesses| {
        let spawned = processes.spawned();
        let serve = spawned
            .iter()
            .rev()
            .find(|c| c.args.first().is_some_and(|a| a == "serve"));
        serve.map(|c| c.args.clone()).unwrap_or_default()
    };
    keys(&mut ed, "SPC r S s");
    assert_eq!(serve_args(&processes), ["serve", "--port", "1313"]);
    keys(&mut ed, "SPC r S k");
    wait_for(&mut ed, "the server to stop", |ed| {
        !ed.view().helia_serving()
    });
    ed.package_set(
        "edom-helia",
        "serve-allow-edit",
        edom_core::Value::Bool(true),
    )
    .unwrap();
    keys(&mut ed, "SPC r S s");
    assert_eq!(
        serve_args(&processes),
        ["serve", "--port", "1313", "--allow-edit"]
    );
}

// spec: packages/helia#R70, packages/model#R47
#[test]
fn a_killed_builds_last_output_does_not_reach_the_next_build() {
    let project = Project::new("rebuild");
    let mut ed = editor(&project);
    let processes = Arc::new(MemProcesses::new());
    processes.piped_program("helia", |_| edom_core::FakePiped {
        exit_on_eof: None,
        ..edom_core::FakePiped::new(|_| edom_core::FakePipeReply::default())
    });
    ed.set_process_runner(processes.clone());
    assert_eq!(keys(&mut ed, "SPC r S b"), ran("helia-notes-build"));
    processes.pipe_print(0, b"old build\n", b"");
    // The first build's reader has taken it; it waits for the editor's next poll.
    std::thread::sleep(Duration::from_millis(200));
    keys(&mut ed, "SPC r S b");
    assert_eq!(processes.kills(), 1);
    processes.pipe_print(1, b"new build\n", b"");
    wait_for(&mut ed, "the new build's output", |ed| {
        ed.text().contains("new build")
    });
    assert!(!ed.text().contains("old build"), "{:?}", ed.text());
}

// spec: packages/helia#R71
#[test]
fn a_program_buffer_keeps_only_its_last_four_mib() {
    let project = Project::new("bigbuild");
    let mut ed = editor(&project);
    let processes = Arc::new(MemProcesses::new());
    let mut printed = vec![b'x'; 5 * 1024 * 1024];
    printed.extend_from_slice(b"the end\n");
    processes.piped_program("helia", move |_| edom_core::FakePiped {
        start: printed.clone(),
        ..edom_core::FakePiped::new(|_| edom_core::FakePipeReply::default())
    });
    ed.set_process_runner(processes.clone());
    keys(&mut ed, "SPC r S b");
    wait_for(&mut ed, "the build to end", |ed| {
        ed.message() == Some("helia: build finished")
    });
    let buffer = ed.buffer(ed.current_buffer()).unwrap();
    assert_eq!(buffer.len_chars(), edom_helia::HELIA_RUN_BUFFER_LIMIT);
    assert!(ed.text().ends_with("xthe end\n"));
}

// ----- sync --------------------------------------------------------------------------------------

/// A fake replica on `.helia/sync/r.sock`: it logs each request, writes what `merge` makes of
/// it to the file, and answers with that.
fn replica(
    project: &Project,
    merge: impl Fn(&Value) -> String + Send + 'static,
) -> Arc<Mutex<Vec<Value>>> {
    let socket = project.root.join(".helia/sync/r.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&socket);
    project.write(".helia/sync/socket", &format!("{}\n", socket.display()));
    let listener = UnixListener::bind(&socket).unwrap();
    let edits = Arc::new(Mutex::new(Vec::new()));
    let log = edits.clone();
    let root = project.root.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { return };
            let mut out = stream.try_clone().unwrap();
            let mut line = String::new();
            std::io::BufReader::new(stream)
                .read_line(&mut line)
                .unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            log.lock().unwrap().push(request.clone());
            let merged = merge(&request);
            std::fs::write(root.join(request["path"].as_str().unwrap()), &merged).unwrap();
            out.write_all(format!("{}\n", json!({"ok": true, "text": merged})).as_bytes())
                .unwrap();
        }
    });
    edits
}

/// Another device added a line meanwhile: the merge has both.
fn from_the_phone(request: &Value) -> String {
    format!("{}// from the phone\n", request["text"].as_str().unwrap())
}

/// The replica takes the text as it is.
fn as_sent(request: &Value) -> String {
    request["text"].as_str().unwrap().to_owned()
}

/// A synced editor with `entries/me-3.hel` open (`#let other = 3`). Its file is watched by
/// the core's auto-revert watcher, which a test runs when it moves time on ([`look`]):
/// what a look at the files does never depends on the machine's speed.
fn synced(project: &Project) -> (Editor, edom_core::BufferId, PathBuf) {
    let mut ed = editor(project);
    let file = project.root.join("entries/me-3.hel");
    let id = ed.open_file(&file).unwrap();
    assert!(ed.api().helia_sync_mode(id));
    (ed, id, file)
}

/// A look at the files, as the watcher makes every `auto-revert-interval` (what it finds of
/// a synced file goes to the package), and what arrived applied.
fn look(ed: &mut Editor) {
    ed.auto_revert_check_now();
    ed.poll_background();
}

fn modified(ed: &Editor, id: edom_core::BufferId) -> bool {
    ed.buffer(id).unwrap().is_modified()
}

// spec: packages/helia#R23
#[test]
fn typing_in_a_synced_buffer_sends_nothing_until_it_is_saved() {
    let project = Project::new("sync-save");
    let edits = replica(&project, from_the_phone);
    let (mut ed, id, file) = synced(&project);
    keys(&mut ed, "G i");
    type_str(&mut ed, "typed");
    keys(&mut ed, "RET ESC k");
    // Well past the live pause: nothing sent, nothing written, still modified.
    look(&mut ed);
    assert!(edits.lock().unwrap().is_empty());
    assert!(modified(&ed, id));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "#let other = 3\n");

    // Saving sends it; the merge comes back and the buffer is saved.
    keys(&mut ed, ": w RET");
    wait_for(&mut ed, "the merge", |ed| ed.text().contains("phone"));
    settle(&mut ed);
    let request = edits.lock().unwrap()[0].clone();
    assert_eq!(request["op"], "edit");
    assert_eq!(request["path"], "entries/me-3.hel");
    assert_eq!(request["base"], "#let other = 3\n");
    assert_eq!(request["text"], "#let other = 3\ntyped\n");
    assert_eq!(ed.text(), "#let other = 3\ntyped\n// from the phone\n");
    assert!(!modified(&ed, id));
    assert_eq!(line_at_point(&ed), "typed");
    assert_eq!(
        ed.message(),
        Some("helia sync: saved me-3.hel through the replica")
    );
    // What the replica wrote is not taken for another device's change.
    look(&mut ed);
    assert_eq!(edits.lock().unwrap().len(), 1);
    assert!(!modified(&ed, id));

    // save-buffer goes the same way.
    keys(&mut ed, "g g A");
    type_str(&mut ed, ";");
    keys(&mut ed, "ESC");
    assert_eq!(ed.run_command("save-buffer", None), ran("save-buffer"));
    // Saved as far as quitting is concerned while the replica writes.
    assert!(!modified(&ed, id));
    settle(&mut ed);
    assert_eq!(edits.lock().unwrap().len(), 2);
    assert_eq!(
        edits.lock().unwrap()[1]["text"],
        "#let other = 3;\ntyped\n// from the phone\n"
    );
}

// spec: packages/helia#R25
#[test]
fn the_generic_watcher_leaves_a_synced_buffer_to_the_replica() {
    let project = Project::new("sync-auto-revert");
    let _edits = replica(&project, as_sent);
    let (mut ed, id, file) = synced(&project);
    // helia keeps the file in step itself (FILES-0016): auto-revert does not revert it, its
    // watcher hands the change to helia (edom decision 0196), which brings it in.
    assert!(!ed.auto_reverts(id));
    std::fs::write(&file, "#let other = 4\n").unwrap();
    ed.auto_revert_check_now();
    assert_eq!(ed.text(), "#let other = 4\n");
    assert_ne!(ed.message(), Some("Reverted buffer me-3.hel"));
    assert_eq!(ed.buffer_disk_state(id), edom_core::DiskState::InStep);
    // Nor is the edit asked about, nor the save: the replica merges.
    keys(&mut ed, "A");
    type_str(&mut ed, ";");
    keys(&mut ed, "ESC");
    assert_eq!(ed.text(), "#let other = 4;\n");
}

// spec: packages/helia#R25
#[test]
fn a_quit_waits_for_a_save_out_to_the_replica() {
    let project = Project::new("sync-quit");
    let edits = replica(&project, as_sent);
    let (mut ed, _, file) = synced(&project);
    keys(&mut ed, "G i");
    type_str(&mut ed, "last words");
    keys(&mut ed, "RET ESC : w q RET");
    if ed.api().helia_busy() {
        assert!(!ed.take_requests().quit, "the quit waits for the replica");
    }
    settle(&mut ed);
    assert!(ed.take_requests().quit);
    assert_eq!(edits.lock().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "#let other = 3\nlast words\n"
    );
}

// spec: packages/helia#R24
#[test]
fn another_devices_change_comes_into_an_unmodified_buffer_as_one_undo_step() {
    let project = Project::new("sync-theirs");
    let edits = replica(&project, from_the_phone);
    let (mut ed, id, file) = synced(&project);
    std::fs::write(&file, "#let other = 3\n// from the phone\n").unwrap();
    look(&mut ed);
    wait_for(&mut ed, "the other device's change", |ed| {
        ed.text().contains("phone")
    });
    assert_eq!(line_at_point(&ed), "#let other = 3");
    assert!(!modified(&ed, id));
    assert!(edits.lock().unwrap().is_empty());
    keys(&mut ed, "u");
    assert_eq!(ed.text(), "#let other = 3\n");
}

// spec: packages/helia#R24
#[test]
fn another_devices_change_merges_beside_unsaved_edits() {
    let project = Project::new("sync-both");
    let edits = replica(&project, as_sent);
    let (mut ed, id, file) = synced(&project);
    keys(&mut ed, "G i");
    type_str(&mut ed, "typed");
    keys(&mut ed, "RET ESC k");
    // Another device changes the first line: it comes in, the typing stays, unsaved.
    std::fs::write(&file, "#let other = 4\n").unwrap();
    look(&mut ed);
    wait_for(&mut ed, "the other device's change", |ed| {
        ed.text().contains("other = 4")
    });
    assert_eq!(ed.text(), "#let other = 4\ntyped\n");
    assert_eq!(line_at_point(&ed), "typed");
    assert!(modified(&ed, id));
    assert!(edits.lock().unwrap().is_empty());
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(said.contains("merged beside"), "{said}");

    // Saving sends both, based on what the other device wrote.
    keys(&mut ed, ": w RET");
    settle(&mut ed);
    let request = edits.lock().unwrap()[0].clone();
    assert_eq!(request["base"], "#let other = 4\n");
    assert_eq!(request["text"], "#let other = 4\ntyped\n");
    assert!(!modified(&ed, id));

    // A change where the buffer has unsaved edits: the edits stay, nothing is sent, and
    // the save leaves the merge to the replica.
    keys(&mut ed, "g g $ x");
    std::fs::write(&file, "#let other = 5\ntyped\n").unwrap();
    look(&mut ed);
    wait_for(&mut ed, "word of the change", |ed| {
        ed.message().unwrap_or_default().contains("saving merges")
    });
    assert_eq!(ed.text(), "#let other = \ntyped\n");
    assert!(modified(&ed, id));
    assert_eq!(edits.lock().unwrap().len(), 1);
    keys(&mut ed, ": w RET");
    settle(&mut ed);
    let request = edits.lock().unwrap()[1].clone();
    assert_eq!(request["base"], "#let other = 4\ntyped\n");
    assert_eq!(request["text"], "#let other = \ntyped\n");
}

// spec: packages/helia#R25
#[test]
fn saving_with_the_replica_down_writes_the_file_and_says_so() {
    let project = Project::new("sync-down");
    // The pointer names a socket nobody listens on.
    let socket = project.root.join(".helia/sync/gone.sock");
    project.write(".helia/sync/socket", &format!("{}\n", socket.display()));
    let (mut ed, id, file) = synced(&project);
    keys(&mut ed, "G i");
    type_str(&mut ed, "typed");
    keys(&mut ed, "RET ESC : w RET");
    settle(&mut ed);
    assert_eq!(
        ed.message(),
        Some("helia sync: the replica is not answering; saved me-3.hel directly")
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "#let other = 3\ntyped\n"
    );
    assert!(!modified(&ed, id));
    // Still in sync mode, and what was written is not taken for another device's change.
    assert!(ed.api().helia_sync_mode(id));
    look(&mut ed);
    assert_eq!(ed.text(), "#let other = 3\ntyped\n");
    assert!(!modified(&ed, id));
}

// spec: packages/helia#R76
#[test]
fn a_relative_replica_pointer_names_no_replica() {
    let project = Project::new("sync-rel");
    let edits = replica(&project, as_sent);
    // The pointer names the replica's socket relative to the tree, not as an absolute path.
    project.write(".helia/sync/socket", ".helia/sync/r.sock\n");
    let (mut ed, _id, file) = synced(&project);
    keys(&mut ed, "G i");
    type_str(&mut ed, "typed");
    keys(&mut ed, "RET ESC : w RET");
    settle(&mut ed);
    assert_eq!(
        ed.message(),
        Some("helia sync: the replica is not answering; saved me-3.hel directly")
    );
    assert!(edits.lock().unwrap().is_empty());
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "#let other = 3\ntyped\n"
    );
}

// spec: packages/helia#R81
#[test]
fn a_synced_file_too_large_to_read_is_not_synced() {
    let project = Project::new("sync-big");
    let _edits = replica(&project, as_sent);
    let mut ed = editor(&project);
    // The editor opens it; helia reads at most 8 MiB of it.
    ed.set_max_file_size(16 * 1024 * 1024);
    let big = project.write(
        "entries/me-9.hel",
        &"x".repeat(edom_api::DEFAULT_MAX_FILE_SIZE as usize + 1),
    );
    let id = ed.open_file(&big).unwrap();
    assert!(!ed.api().helia_sync_mode(id));
    // A file that reads is synced.
    let small = ed.open_file(project.root.join("entries/me-3.hel")).unwrap();
    assert!(ed.api().helia_sync_mode(small));
}

// spec: packages/helia#R82
#[test]
fn a_replica_trickling_its_answer_is_not_answering_after_the_timeout() {
    let project = Project::new("sync-slow");
    let socket = project.root.join(".helia/sync/t.sock");
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let _ = std::fs::remove_file(&socket);
    project.write(".helia/sync/socket", &format!("{}\n", socket.display()));
    let listener = UnixListener::bind(&socket).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            std::thread::spawn(move || {
                // A byte every 50 ms, never a whole line, for 10 s.
                for _ in 0..200 {
                    if stream.write_all(b" ").is_err() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            });
        }
    });
    let (mut ed, id, file) = synced(&project);
    ed.api().set_helia_sync_timeout(Duration::from_millis(300));
    keys(&mut ed, "G i");
    type_str(&mut ed, "typed");
    let started = Instant::now();
    keys(&mut ed, "RET ESC : w RET");
    settle(&mut ed);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        ed.message(),
        Some("helia sync: the replica is not answering; saved me-3.hel directly")
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "#let other = 3\ntyped\n"
    );
    assert!(!modified(&ed, id));
}

/// helia keeps no copy of its settings: it reads them from the registry, so `setopt`
/// takes effect at once and disabling and enabling the package keeps every one (decision
/// 0054).
// spec: packages/helia#R30
#[test]
fn settings_are_read_from_the_registry_and_kept_across_disable_and_enable() {
    use edom_core::Value as V;
    let project = Project::new("settings");
    let mut ed = editor(&project);
    let settings = [
        ("default-root", V::Str("/notes/elsewhere".into())),
        ("executable", V::Str("/opt/bin/helia".into())),
        ("serve-port", V::Int(9123)),
        ("author", V::Str("me".into())),
        ("unpaywall-email", V::Str("me@example.org".into())),
    ];
    for (key, value) in settings.clone() {
        ed.package_set("edom-helia", key, value).unwrap();
    }
    let check = |ed: &Editor| {
        assert_eq!(
            ed.view().helia_default_root(),
            Some(PathBuf::from("/notes/elsewhere"))
        );
        assert_eq!(ed.view().helia_executable(), "/opt/bin/helia");
        assert_eq!(ed.view().helia_serve_port(), 9123);
        for (key, value) in &settings {
            assert_eq!(
                ed.package_setting("edom-helia", key).as_ref(),
                Some(value),
                "{key}"
            );
        }
    };
    check(&ed);
    ed.package_disable("edom-helia").unwrap();
    ed.package_enable("edom-helia").unwrap();
    check(&ed);

    // Values of the wrong type, and a port there is not, are refused; the old ones stay.
    for (key, value) in [
        ("serve-port", V::Int(70_000)),
        ("serve-port", V::Str("http".into())),
        // Live sync is gone (HEL-0014): its settings with it.
        ("sync-live", V::Bool(true)),
        ("sync-idle", V::Int(250)),
        ("nothing", V::Int(1)),
    ] {
        assert!(ed.package_set("edom-helia", key, value).is_err(), "{key}");
    }
    check(&ed);
    assert!(ed.command("set-helia-sync-live").is_none());
}

// ----- the real helia ----------------------------------------------------------------------------

// ----- creating an entry (SPC r t) ------------------------------------------------------------

// spec: packages/helia#R4, packages/helia#R9
#[test]
fn a_new_entry_is_made_by_the_daemon_and_shown_in_the_window() {
    let project = Project::new("new");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    assert_eq!(keys(&mut ed, "SPC r t"), ran("helia-notes-new"));
    assert_eq!(prompt(&ed), "Title: ");
    answer(&mut ed, "Fresh idea");
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Kind (default note): ");
    keys(&mut ed, "RET");
    settle(&mut ed);
    let created = &daemon.params_of("entry.create")[0];
    assert_eq!(created["kind"], "note");
    assert_eq!(created["fields"]["title"], "Fresh idea");
    // The project's author is the new entry's (HEL-0019).
    assert_eq!(created["fields"]["author"], "Ada");
    let file = project.root.join("entries/me-9.hel");
    assert_eq!(ed.buffer_file(ed.current_buffer()), Some(file.as_path()));
    // In the selected window, not only current.
    let shown = ed.window_buffer(ed.selected_window()).unwrap();
    assert_eq!(ed.buffer_file(shown), Some(file.as_path()));
    assert_eq!(ed.message(), None);
}

// spec: packages/helia#R12
#[test]
fn every_template_writes_the_author_from_the_project_the_setting_or_the_login() {
    let project = Project::new("author");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    // Capture of a kind, and the daily: the project's `[project] author`.
    keys(&mut ed, "SPC r c");
    answer(&mut ed, "definition");
    answer(&mut ed, "Captured");
    settle(&mut ed);
    keys(&mut ed, "SPC r j");
    settle(&mut ed);
    let made = daemon.params_of("entry.create");
    assert_eq!(made.len(), 2);
    assert_eq!(made[0]["kind"], "definition");
    assert_eq!(made[1]["kind"], "daily");
    for created in &made {
        assert_eq!(created["fields"]["author"], "Ada", "{created}");
    }
    // A project that names no author: the package's setting, else the login name.
    std::fs::write(
        project.root.join("helia.toml"),
        "[project]\nid-prefix = \"me\"\n",
    )
    .unwrap();
    keys(&mut ed, "SPC r t");
    answer(&mut ed, "By login");
    settle(&mut ed);
    keys(&mut ed, "RET");
    settle(&mut ed);
    let login = std::env::var("USER").unwrap_or_default();
    assert_eq!(
        daemon.params_of("entry.create")[2]["fields"]["author"],
        login.as_str()
    );
    ed.package_set("edom-helia", "author", edom_core::Value::Str("ada".into()))
        .unwrap();
    keys(&mut ed, "SPC r t");
    answer(&mut ed, "By setting");
    settle(&mut ed);
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert_eq!(
        daemon.params_of("entry.create")[3]["fields"]["author"],
        "ada"
    );
}

// spec: packages/helia#R6
#[test]
fn without_a_daemon_or_a_helia_program_the_echo_area_says_why() {
    let project = Project::new("nohelia");
    // No daemon, and MemProcesses knows no `helia`: an app opened from the Finder without
    // helia on its PATH.
    let mut ed = editor(&project);
    keys(&mut ed, "SPC r t");
    answer(&mut ed, "Fresh idea");
    settle(&mut ed);
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert!(ed.minibuffer().is_none());
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("no `helia' program found on edom's PATH"),
        "{said}"
    );
    // The picker says so too, in its prompt and the echo area.
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Entry (failed): ");
    assert!(ed.message().unwrap_or_default().contains("no `helia'"));
}

// spec: packages/helia#R1, packages/helia#R31
#[test]
fn helia_is_looked_for_on_edoms_exec_path_at_startup() {
    let project = Project::new("exec-path");
    let mut ed = editor(&project);
    assert_eq!(ed.api().helia_executable(), "helia");
    // An interactive session's startup (a batch one looks for nothing).
    ed.set_noninteractive(false);
    ed.run_after_init();
    // What the core's executable-find answers for edom's own exec-path (no project's), or
    // the name when it finds none (edom's processes#R87 tests the search itself).
    let found = ed.api().processes().executable_find("helia", None);
    let want = found.map_or_else(|| "helia".to_owned(), |p| p.display().to_string());
    assert_eq!(ed.api().helia_executable(), want);
}

// ----- trust ---------------------------------------------------------------------------------

// spec: packages/helia#R3, security/grants-trust#R28, packages/helia#R33, packages/helia#R35
#[test]
fn an_untrusted_project_is_asked_about_at_once_and_the_command_goes_on_when_trusted() {
    let project = Project::new("untrusted");
    let daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    ed.untrust_directory(&project.root).unwrap();
    keys(&mut ed, "SPC r t");
    // Asked now, not after the title and the kind have been typed.
    assert!(prompt(&ed).contains("is not trusted"), "{}", prompt(&ed));
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("trust it and helia-notes-new goes on"),
        "{said}"
    );
    // Nothing went to the daemon of an untrusted project.
    assert!(daemon.methods().is_empty());
    answer(&mut ed, "session");
    assert_eq!(prompt(&ed), "Title: ");
    answer(&mut ed, "Fresh idea");
    settle(&mut ed);
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert_eq!(
        ed.buffer_file(ed.current_buffer()),
        Some(project.root.join("entries/me-9.hel").as_path())
    );
}

/// With neither a daemon's socket nor a `helia` program, nothing would run once trusted:
/// the owner is not asked, and the command says why it cannot run.
// spec: packages/helia#R33a
#[test]
fn no_trust_question_when_there_is_neither_a_daemon_nor_a_helia_program() {
    let project = Project::new("nothing");
    let mut ed = editor(&project);
    ed.untrust_directory(&project.root).unwrap();
    keys(&mut ed, "SPC r f");
    assert!(ed.minibuffer().is_none(), "not asked: {}", prompt(&ed));
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(said.contains("program found on edom's PATH"), "{said}");
}

/// Turning sync mode on by a key or Lisp in a tree the owner has not trusted asks the
/// trust question and fails: the tree names the socket the buffer would go to.
// spec: packages/helia#R75
#[test]
fn sync_mode_is_not_turned_on_in_an_untrusted_tree() {
    let project = Project::new("sync-untrusted");
    let edits = replica(&project, as_sent);
    let mut ed = editor(&project);
    ed.untrust_directory(&project.root).unwrap();
    let id = ed.open_file(project.root.join("entries/me-3.hel")).unwrap();
    assert!(!ed.api().helia_sync_mode(id));
    let outcome = ed.run_command("helia-sync-mode", None);
    assert!(matches!(outcome, KeyOutcome::Failed { .. }), "{outcome:?}");
    assert!(!ed.api().helia_sync_mode(id));
    assert!(prompt(&ed).contains("is not trusted"), "{}", prompt(&ed));
    assert!(edits.lock().unwrap().is_empty());
}

// spec: packages/helia#R3, packages/helia#R35
#[test]
fn declining_trust_says_the_command_did_not_run_and_then_why() {
    let project = Project::new("declined");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    ed.untrust_directory(&project.root).unwrap();
    keys(&mut ed, "SPC r f");
    answer(&mut ed, "no");
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("stays untrusted until edom quits, so helia-notes-find did not run"),
        "{said}"
    );
    keys(&mut ed, "SPC r f");
    assert!(ed.minibuffer().is_none());
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("is not trusted, so helia does not run there"),
        "{said}"
    );
}

// ----- the kept entries (SPC r f) ---------------------------------------------------------------

fn listed(id: &str, title: &str, mtime: i64) -> Value {
    json!({"id": id, "title": title, "kind": "note", "tags": [],
           "path": format!("entries/{id}.hel"), "mtime": mtime})
}

/// A daemon whose `entries.list` takes `delay` and answers with `list`, and which takes
/// `watch.subscribe`.
fn slow_daemon(project: &Project, delay: Duration, list: Arc<Mutex<Vec<Value>>>) -> FakeDaemon {
    FakeDaemon::start(&project.socket(), move |method, _| match method {
        "entries.list" => {
            std::thread::sleep(delay);
            Ok(Value::Array(list.lock().unwrap().clone()))
        }
        "watch.subscribe" => Ok(json!({"subscribed": true})),
        "kinds.list" => Ok(json!([{"name": "note"}])),
        other => Err((-32601, format!("no method {other}"))),
    })
}

fn count(daemon: &FakeDaemon, method: &str) -> usize {
    daemon.methods().iter().filter(|m| *m == method).count()
}

// spec: packages/helia#R7, packages/helia#R8, packages/helia#R44
#[test]
fn the_picker_opens_at_once_and_its_entries_are_kept_current_by_the_daemon() {
    let project = Project::new("kept");
    let list = Arc::new(Mutex::new(vec![
        listed("me-1", "Monoid", 10),
        listed("me-2", "Category", 20),
    ]));
    let daemon = slow_daemon(&project, Duration::from_millis(300), list.clone());
    let mut ed = editor(&project);
    // Open before the daemon has answered, saying that the entries are on their way.
    keys(&mut ed, "SPC r f");
    assert_eq!(prompt(&ed), "Entry (loading): ");
    assert!(candidates(&ed).is_empty());
    // What is typed meanwhile is kept and matched when they come.
    type_str(&mut ed, "mon");
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Entry: ");
    assert_eq!(
        candidates(&ed),
        ["Category  me-2  note", "Monoid  me-1  note"]
    );
    let first = ed.minibuffer().unwrap().matched(0).unwrap().text.clone();
    assert_eq!(first, "Monoid  me-1  note");
    keys(&mut ed, "C-g");
    assert_eq!(count(&daemon, "entries.list"), 1);
    assert_eq!(count(&daemon, "watch.subscribe"), 1);
    assert!(ed.api().helia_index_current(&project.root));

    // Again: the kept entries at once, and the daemon is not asked.
    keys(&mut ed, "SPC r f");
    assert_eq!(prompt(&ed), "Entry: ");
    assert_eq!(candidates(&ed).len(), 2);
    keys(&mut ed, "C-g");
    settle(&mut ed);
    assert_eq!(count(&daemon, "entries.list"), 1);

    // The daemon rebuilt after a change: the entries are fetched again in the background.
    list.lock().unwrap().push(listed("me-3", "Fresh one", 30));
    daemon.notify("rebuilt");
    wait_for(&mut ed, "the entries fetched again", |ed| {
        ed.view().helia_index_len(&project.root) == 3
    });
    keys(&mut ed, "SPC r f");
    assert_eq!(candidates(&ed)[0], "Fresh one  me-3  note");
    keys(&mut ed, "C-g");
}

// spec: packages/helia#R7
#[test]
fn an_answer_given_before_the_entries_arrive_is_asked_again_with_them() {
    let project = Project::new("early");
    project.write("entries/me-1.hel", MONOID);
    let list = Arc::new(Mutex::new(vec![listed("me-1", "Monoid", 10)]));
    let _daemon = slow_daemon(&project, Duration::from_millis(300), list);
    let mut ed = editor(&project);
    keys(&mut ed, "SPC r f");
    type_str(&mut ed, "monoid");
    keys(&mut ed, "RET");
    // Not taken for the title of a new entry: asked again, with what was typed.
    assert_eq!(prompt(&ed), "Entry (loading): ");
    assert_eq!(ed.message(), Some("helia: the entries are still loading"));
    settle(&mut ed);
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert_eq!(
        ed.buffer_file(ed.current_buffer()),
        Some(project.root.join("entries/me-1.hel").as_path())
    );
}

// spec: packages/helia#R8, packages/helia#R44
#[test]
fn without_a_subscription_the_kept_entries_show_at_once_and_are_fetched_again() {
    // A daemon that takes no subscription: nothing says when the notes change, so every
    // picker fetches them again, and opens on the kept ones meanwhile.
    let project = Project::new("nosub");
    let runs = Arc::new(Mutex::new(0));
    let counted = runs.clone();
    let _daemon = FakeDaemon::start(&project.socket(), move |method, _| match method {
        "entries.list" => {
            *counted.lock().unwrap() += 1;
            Ok(json!([{"id": "me-1", "title": "Monoid", "kind": "note"}]))
        }
        other => Err((-32601, format!("no method {other}"))),
    });
    let mut ed = editor(&project);
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    keys(&mut ed, "C-g");
    keys(&mut ed, "SPC r f");
    assert_eq!(candidates(&ed), ["Monoid  me-1  note"]);
    settle(&mut ed);
    assert_eq!(*runs.lock().unwrap(), 2);
    assert!(!ed.api().helia_index_current(&project.root));
}

/// Time `SPC r f` over many entries (docs/design/measurements.md). `EDOM_HELIA_BENCH_N` entries
/// (4500 by default), or the `entries.list` result saved at `EDOM_HELIA_ENTRIES`; the
/// daemon takes `EDOM_HELIA_BENCH_DELAY_MS` (0) to answer.
#[test]
#[ignore]
fn measure_the_entry_picker() {
    let entries: Vec<Value> = match std::env::var_os("EDOM_HELIA_ENTRIES") {
        Some(file) => serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap(),
        None => {
            let n: usize = std::env::var("EDOM_HELIA_BENCH_N")
                .ok()
                .and_then(|n| n.parse().ok())
                .unwrap_or(4500);
            (0..n)
                .map(|i| {
                    json!({"id": format!("me-{i:04}"), "title": format!("Entry number {i} about monoids"),
                           "kind": "note", "tags": ["category-theory", "parsing"],
                           "path": format!("entries/me-{i:04}.hel"), "mtime": i})
                })
                .collect()
        }
    };
    let delay = std::env::var("EDOM_HELIA_BENCH_DELAY_MS")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0);
    let project = Project::new("bench");
    let n = entries.len();
    let _daemon = slow_daemon(
        &project,
        Duration::from_millis(delay),
        Arc::new(Mutex::new(entries)),
    );
    let mut ed = editor(&project);
    for round in 0..3 {
        let t = Instant::now();
        keys(&mut ed, "SPC r f");
        let open = t.elapsed();
        let mut on_thread = Duration::ZERO;
        while ed.minibuffer().is_none_or(|m| m.candidates().is_empty()) {
            let p = Instant::now();
            ed.poll_background();
            on_thread += p.elapsed();
            std::thread::sleep(Duration::from_millis(1));
        }
        let filled = t.elapsed();
        let mut typing = Duration::ZERO;
        for c in "monoid".chars() {
            let k = Instant::now();
            ed.handle_key(edom_core::KeyChord::char(c));
            typing = typing.max(k.elapsed());
        }
        eprintln!(
            "{n} entries, round {round}: picker open {open:?}, candidates {filled:?} \
             (editor thread {on_thread:?}), slowest key typed {typing:?}"
        );
        keys(&mut ed, "C-g");
        settle(&mut ed);
    }
}

// ----- helia-mode and helia lsp ------------------------------------------------------------------

/// A language server that answers `initialize` and records what it is sent.
fn fake_lsp(log: Arc<Mutex<Vec<String>>>) -> edom_core::FakePiped {
    let mut pending: Vec<u8> = Vec::new();
    edom_core::FakePiped::new(move |input| {
        pending.extend_from_slice(input);
        let mut out = Vec::new();
        loop {
            let text = String::from_utf8_lossy(&pending).into_owned();
            let Some(header_end) = text.find("\r\n\r\n") else {
                break;
            };
            let length: usize = text[..header_end]
                .trim()
                .strip_prefix("Content-Length: ")
                .unwrap()
                .parse()
                .unwrap();
            let start = header_end + 4;
            if pending.len() < start + length {
                break;
            }
            let message: Value = serde_json::from_slice(&pending[start..start + length]).unwrap();
            pending.drain(..start + length);
            let method = message["method"].as_str().unwrap_or_default().to_owned();
            log.lock().unwrap().push(method.clone());
            if method == "initialize" {
                let reply = json!({"jsonrpc": "2.0", "id": message["id"],
                    "result": {"capabilities": {"textDocumentSync": 2}}})
                .to_string();
                out.extend(format!("Content-Length: {}\r\n\r\n{reply}", reply.len()).bytes());
            }
        }
        edom_core::FakePipeReply {
            stdout: out,
            ..edom_core::FakePipeReply::default()
        }
    })
}

// spec: packages/helia#R29
#[test]
fn entries_are_in_helia_mode_with_its_keys_and_helia_lsp() {
    let project = Project::new("mode");
    let mut ed = editor(&project);
    let processes = Arc::new(MemProcesses::new());
    let log = Arc::new(Mutex::new(Vec::new()));
    let server_log = log.clone();
    processes.piped_program("helia", move |_| fake_lsp(server_log.clone()));
    ed.set_process_runner(processes.clone());
    ed.api().set_lsp(true);
    project.write("entries/sub/me-5.hel", MONOID);
    let buffer = ed
        .open_file(project.root.join("entries/sub/me-5.hel"))
        .unwrap();
    assert_eq!(ed.buffer_mode_name(buffer), "Helia");
    assert_eq!(
        ed.buffer(buffer).unwrap().language(),
        Some(edom_core::edom_syntax::Language::Typst)
    );
    // `helia lsp' in the project's root, as helia-complete.el starts it through eglot.
    let started = processes.spawned()[0].clone();
    assert_eq!(started.program, "helia");
    assert_eq!(started.args, ["lsp"]);
    assert_eq!(started.dir.as_deref(), Some(project.root.as_path()));
    wait_for(&mut ed, "helia lsp to start", |ed| {
        ed.view().lsp_ready(buffer)
    });
    assert_eq!(
        ed.api().lsp_server_root(buffer),
        Some(project.root.as_path())
    );
    let opened = log.lock().unwrap().clone();
    assert!(
        opened.contains(&"textDocument/didOpen".to_owned()),
        "{opened:?}"
    );

    // helia-mode-map's keys; going to a definition stays helia's own.
    for (key, command) in [
        ("C-c C-n", "helia-notes-new"),
        ("C-c C-f", "helia-notes-find"),
        ("C-c C-q", "helia-query"),
        ("C-c C-s", "helia-notes-cycle-status"),
        ("C-c C-p", "helia-preview"),
        ("C-c C-l", "helia-insert-link"),
        ("C-c C-b", "helia-backlinks"),
        ("C-c C-t", "helia-notes-agenda"),
        ("M-.", "helia-goto-definition"),
        ("g d", "helia-goto-definition"),
    ] {
        let seq: KeySeq = key.parse().unwrap();
        assert_eq!(ed.describe_key(&seq).unwrap().command, command, "{key}");
    }
    // The program found for the CLI is the one `helia lsp' runs.
    ed.package_set(
        "edom-helia",
        "executable",
        edom_protocol::Value::Str("/opt/helia/bin/helia".into()),
    )
    .unwrap();
    let server = ed
        .api()
        .lsp_servers()
        .iter()
        .find(|s| s.language == "helia")
        .unwrap()
        .clone();
    assert_eq!(server.commands, [["/opt/helia/bin/helia", "lsp"]]);
}

// spec: packages/helia#R16
#[test]
fn insert_link_puts_an_at_reference_at_point() {
    let project = Project::new("link");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    let buffer = ed.open_file(project.root.join("entries/me-3.hel")).unwrap();
    keys(&mut ed, "G A");
    keys(&mut ed, "C-c C-l");
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Link to: ");
    answer(&mut ed, "monoid");
    settle(&mut ed);
    assert!(
        ed.buffer(buffer).unwrap().text().contains("@me-1"),
        "{}",
        ed.text()
    );
}

/// A synced buffer written out of the tree with write-file stops syncing: its next save
/// writes the new file and sends nothing to the replica as the old entry.
// spec: packages/helia#R93, core/files#R85
#[test]
fn a_synced_buffer_written_elsewhere_stops_syncing() {
    let project = Project::new("sync-write-file");
    let edits = replica(&project, as_sent);
    let (mut ed, id, file) = synced(&project);
    let elsewhere = project
        .root
        .parent()
        .unwrap()
        .join(format!("eh-{}-elsewhere.txt", std::process::id()));
    ed.write_file(id, &elsewhere).unwrap();
    assert!(!ed.api().helia_sync_mode(id));
    keys(&mut ed, "g g A");
    type_str(&mut ed, "!");
    keys(&mut ed, "ESC");
    ed.save_buffer(id).unwrap();
    settle(&mut ed);
    assert!(
        edits.lock().unwrap().is_empty(),
        "{:?}",
        edits.lock().unwrap()
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "#let other = 3\n");
    assert_eq!(
        std::fs::read_to_string(&elsewhere).unwrap(),
        "#let other = 3!\n"
    );
    let _ = std::fs::remove_file(&elsewhere);
}

/// Call the registry's function `name` with `args` through `Ed::call`, as another package
/// would, and return what it answered.
fn call(
    ed: &mut Editor,
    name: &str,
    args: Vec<edom_core::Value>,
) -> Result<edom_core::Value, String> {
    let answer = Arc::new(Mutex::new(None));
    let keep = answer.clone();
    ed.api().call(name, args, move |_, value| {
        *keep.lock().unwrap() = Some(value.map_err(|e| e.message));
    });
    let value = answer.lock().unwrap().take();
    value.expect("a native function answers at once")
}

// spec: packages/helia#R104, packages/helia#R105
#[test]
fn the_root_and_the_recent_entries_are_functions_of_the_registry() {
    use edom_core::Value as V;
    // Outside a project, with no default notes directory: no root.
    let mut bare = new_editor();
    assert_eq!(
        call(&mut bare, "edom-helia-root", vec![]),
        Err("helia: not in a helia project, and the default notes directory is not one".to_owned())
    );
    assert_eq!(call(&mut bare, "edom-helia-recent", vec![]), Ok(V::nil()));
    assert!(call(&mut bare, "edom-helia-recent", vec![V::Int(1)]).is_err());

    let project = Project::new("fns");
    let _daemon = notes_daemon(&project);
    let mut ed = editor(&project);
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    answer(&mut ed, "monoid");
    settle(&mut ed);
    assert_eq!(
        call(&mut ed, "edom-helia-root", vec![]),
        Ok(V::Str(format!("{}/", project.root.display())))
    );
    assert_eq!(
        call(&mut ed, "edom-helia-recent", vec![]),
        Ok(V::List(vec![V::Str("me-1".to_owned())]))
    );
    assert!(call(&mut ed, "edom-helia-root", vec![V::Int(1)]).is_err());
}
