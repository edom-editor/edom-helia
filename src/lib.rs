//! helia: notes with the helia tool (docs/design/decisions/helia.md), in the manner of its Emacs
//! client (`helia.el`, `helia-notes.el`, `helia-view.el`, `helia-sync.el`, `helia-xref.el`),
//! whose behaviour is followed and whose code is not used.
//!
//! Everything that understands a project is asked of `helia daemon` over its Unix socket
//! (JSON-RPC, [`edom_api::jsonrpc::Rpc`]); where no daemon answers, one is started
//! ([`daemon`]). Nothing here parses an entry: header edits are the daemon's `meta.edit`,
//! going to a definition and formatting are `helia lsp`'s (through the lsp package), and a
//! reference's PDF is the daemon's `ref.fetch_pdf` (HEL-0024). Nothing here waits: a call
//! names what to do with the answer, which runs on the editor's thread from
//! [`Ed::poll_background`].
//!
//! The parts: the notes commands on `SPC r` (this file), the list buffers of entries and
//! todos and the rows of a query ([`list`]), the reader that shows an entry as the daemon
//! renders it ([`view`], [`html`]), going to the definition of what is at point ([`xref`]),
//! `helia serve`, `helia build` and `sync.sh` ([`run`]), saving through a synced tree's
//! replica and taking the other devices' changes ([`sync`]), and references' PDFs ([`pdf`]).

mod daemon;
mod date;
mod edit;
mod functions;
pub(crate) mod html;
mod index;
mod link;
mod list;
mod pdf;
mod run;
mod sync;
mod view;
mod xref;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use edom_protocol::{BufferId, Effect, TxnSource, WireError};
use serde_json::{json, Value};

use edom_api::evil::EvilState;
use edom_api::here;
use edom_api::package::{
    event, service, MajorMode, Manifest, NativePackage, SettingKind, SettingSpec,
};
use edom_api::Command;
use edom_api::{AfterPrompt, Candidate, Ed, ModeLineJob, Prompt, BAD_INPUT};
use edom_lsp::Lsp;

use crate::edit::{helia_format_buffer, helia_notes_add_tag, helia_notes_set_visibility};
use crate::index::{
    helia_chosen, helia_index_add, helia_index_get, helia_index_rebuilt, helia_index_stale,
    helia_index_subscribed, helia_index_unsubscribed, helia_pick, helia_saved,
};
use crate::link::helia_replace_with_link;
use crate::list::{helia_list_id_at_point, helia_lists_refresh, helia_show_rows};
use crate::pdf::{helia_fetch_pdf, helia_fetch_pdf_cancel, helia_open_pdf};
use crate::prelude::*;
use crate::run::helia_when_serving;
use crate::sync::{
    helia_sync_busy, helia_sync_follow, helia_sync_maybe_enable, helia_sync_save,
    helia_sync_saving, helia_sync_settled, helia_sync_untrusted,
};
use crate::view::helia_view_entry;
use edom_api::job::Job;
use edom_api::jsonrpc::{Endpoint, Framing, Rpc, RpcErrorKind, RpcEvent};
use edom_api::process::ProcessCommand;

pub use daemon::HELIA_DAEMON_START;
pub use list::{HELIA_LIST_EMACS_LAYER, HELIA_LIST_LAYER, HELIA_LIST_NORMAL_LAYER};
pub use pdf::PDF_MAX_BYTES as HELIA_PDF_MAX_BYTES;
pub use run::HELIA_RUN_BUFFER_LIMIT;
pub use view::{HELIA_PAGE_LIMIT, HELIA_VIEW_HISTORY};
pub use view::{HELIA_VIEW_EMACS_LAYER, HELIA_VIEW_LAYER, HELIA_VIEW_NORMAL_LAYER};
pub use xref::{HELIA_MODE_LAYER, HELIA_MODE_NORMAL_LAYER};

/// Error kind of a helia command that cannot go on: no project, no entry, no daemon.
pub const HELIA_ERROR: &str = "helia-error";
/// How long a daemon request may take (`helia-daemon-request-timeout`).
pub const HELIA_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The port `helia serve` listens on (`helia-serve-port`).
pub const HELIA_SERVE_PORT: u16 = 1313;
/// How long a request that fetches from the web may take: `ref.add`, `ref.fetch_pdf`.
pub const HELIA_FETCH_TIMEOUT: Duration = Duration::from_secs(120);

/// What the trust question says helia would do in a project.
pub(crate) const HELIA_TRUST_REASON: &str =
    "helia would build its notes, whose code blocks can run";

pub(crate) fn helia_error(message: impl Into<String>) -> WireError {
    WireError::new(HELIA_ERROR, message)
}

/// `path`, as helia gave it, joined to the project's `root` and held under it, `.` and `..`
/// resolved lexically: an absolute path, or one that leaves the root, is refused (R49).
pub(crate) fn under_root(root: &Path, path: &str) -> Result<PathBuf, WireError> {
    let root = edom_api::fs::normalize(root);
    let joined = edom_api::fs::normalize(&root.join(path));
    if path.contains('\0') || !joined.starts_with(&root) || joined == root {
        return Err(helia_error(format!(
            "helia: {} is outside {}",
            path.escape_debug(),
            root.display()
        )));
    }
    Ok(joined)
}

/// What a call to the daemon comes back with: the result, or what went wrong, worded for
/// the echo area.
pub(crate) type Reply = Result<Value, String>;
pub(crate) type Then = Box<dyn FnOnce(&mut Ed, Reply) + Send + Sync>;

/// A daemon request waiting for its answer, or for a daemon to answer.
pub(crate) struct Call {
    pub root: PathBuf,
    pub method: String,
    pub params: Value,
    pub then: Then,
}

/// The todo statuses `helia-notes-cycle-status` steps through (`helia-status-cycle`).
pub(crate) const STATUS_CYCLE: [&str; 3] = ["pending", "in-progress", "done"];
/// Every todo status, in the schema's order (`helia-todo-statuses`).
pub(crate) const TODO_STATUSES: [&str; 4] = ["pending", "in-progress", "done", "cancelled"];
/// At most this many recently visited entries are remembered (`helia-notes-recent-max`).
const RECENT_MAX: usize = 50;

/// One entry of `entries.list`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Entry {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub tags: Vec<String>,
    /// Relative to the project's root, when the daemon says.
    pub path: Option<String>,
    pub mtime: i64,
}

impl Entry {
    pub(crate) fn from_json(value: &Value) -> Option<Entry> {
        let text = |name| value.get(name).map(display_text).unwrap_or_default();
        let id = value.get("id")?.as_str()?.to_owned();
        Some(Entry {
            title: Some(text("title"))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| id.clone()),
            id,
            kind: text("kind"),
            tags: value
                .get("tags")
                .and_then(Value::as_array)
                .map(|tags| {
                    tags.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            path: value.get("path").and_then(Value::as_str).map(str::to_owned),
            mtime: value.get("mtime").and_then(Value::as_i64).unwrap_or(0),
        })
    }

    /// The completion string: title, id, kind and tags, so that any of them matches
    /// (`helia-notes--candidate`).
    fn candidate(&self) -> String {
        let mut text = format!("{}  {}  {}", self.title, self.id, self.kind);
        if !self.tags.is_empty() {
            text.push_str("  ");
            for tag in &self.tags {
                text.push(':');
                text.push_str(tag);
            }
        }
        text
    }
}

/// The entries of `reply` (`entries.list`).
fn entries_of(value: &Value) -> Vec<Entry> {
    value
        .as_array()
        .map(|rows| rows.iter().filter_map(Entry::from_json).collect())
        .unwrap_or_default()
}

/// A string literal of Typst and of helia's Datalog: `"`, with `"` and `\` escaped.
pub(crate) fn quote(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// A query cell or field as text: a string, an entry reference's title or id, a number.
pub(crate) fn display_text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Object(map) if map.contains_key("id") => map
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| map.get("id").and_then(Value::as_str))
            .unwrap_or_default()
            .to_owned(),
        Value::Bool(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// The id of the first entry reference in a query row (`helia--row-entry-ref`).
pub(crate) fn row_entry_ref(row: &Value) -> Option<String> {
    row.as_object()?.values().find_map(|v| {
        v.as_object()
            .filter(|o| o.contains_key("id"))
            .and_then(|o| o.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

/// The editor's helia state.
pub(crate) struct HeliaState {
    /// The daemon's socket for every project, instead of `<root>/.helia/daemon.sock`.
    socket: Option<PathBuf>,
    timeout: Duration,
    /// Open connections, by socket.
    conns: HashMap<PathBuf, Rpc>,
    /// Requests waiting, by socket and id.
    calls: HashMap<(PathBuf, u64), Call>,
    /// The daemons edom started, by socket, while they run.
    daemons: HashMap<PathBuf, daemon::Started>,
    /// Calls waiting for a daemon edom started to answer, by socket.
    starting: HashMap<PathBuf, Vec<Call>>,
    /// Jobs on worker threads waiting.
    jobs: usize,
    /// Recently visited entry ids, most recent first.
    recent: Vec<String>,
    /// Pickers and lists show unlisted entries (`helia-notes-show-unlisted`).
    show_unlisted: bool,
    /// Entries with one of these tags are unlisted (`helia-notes-unlisted-tags`).
    unlisted_tags: Vec<String>,
    lists: HashMap<BufferId, list::List>,
    views: HashMap<BufferId, view::View>,
    /// Buffers a query is written in, with the project it runs against.
    queries: HashMap<BufferId, PathBuf>,
    run: run::RunState,
    sync: sync::SyncState,
    /// The entries of each project, kept between uses.
    index: HashMap<PathBuf, index::Index>,
    /// The entry picker open now, if any.
    picking: Option<index::Picking>,
    /// Candidates for the next entry picker to show before the entries.
    pick_extra: Vec<Candidate>,
    /// Commands refused because their project was not trusted, run again once it is.
    after_trust: Vec<AfterTrust>,
    /// The page waiting for an entry's PDF ([`pdf`]).
    pdf_armed: Option<pdf::Armed>,
    /// The `helia` program found on edom's exec-path at startup (HEL-0010, R1), while the
    /// setting `executable` is its default.
    found: Option<PathBuf>,
}

/// A command to run again when `root` is trusted.
struct AfterTrust {
    root: PathBuf,
    command: String,
    buffer: BufferId,
    prefix_arg: Option<i64>,
    args: Vec<edom_protocol::Value>,
    /// Who asked: the command runs again for it (spec/security/principals.md#R76).
    principal: edom_api::principal::Principal,
}

impl Default for HeliaState {
    fn default() -> HeliaState {
        HeliaState {
            socket: None,
            timeout: HELIA_REQUEST_TIMEOUT,
            conns: HashMap::new(),
            calls: HashMap::new(),
            daemons: HashMap::new(),
            starting: HashMap::new(),
            jobs: 0,
            recent: Vec::new(),
            show_unlisted: false,
            unlisted_tags: vec!["agent-authored".to_owned(), "unlisted".to_owned()],
            lists: HashMap::new(),
            views: HashMap::new(),
            queries: HashMap::new(),
            run: run::RunState::default(),
            sync: sync::SyncState::default(),
            index: HashMap::new(),
            picking: None,
            pick_extra: Vec::new(),
            after_trust: Vec::new(),
            pdf_armed: None,
            found: None,
        }
    }
}

/// Methods of this module on the editor (the package's interface).
pub trait Helia {
    fn is_helia_query(&self, buffer: BufferId) -> bool;
    fn set_helia_default_root(&mut self, root: Option<PathBuf>);
    fn set_helia_socket(&mut self, socket: Option<PathBuf>);
    fn set_helia_timeout(&mut self, timeout: Duration);
    fn set_helia_serve_port(&mut self, port: u16);
    fn helia_default_root(&self) -> Option<PathBuf>;
    fn helia_executable(&self) -> String;
    fn helia_serve_port(&self) -> u16;
    fn helia_executable_changed(&mut self);
    fn helia_busy(&self) -> bool;
    fn helia_recent(&self) -> &[String];
    fn helia_root(&self, dir: &Path) -> Option<PathBuf>;
}

impl HeliaState {
    pub(crate) fn forget(&mut self, buffer: BufferId) {
        self.lists.remove(&buffer);
        self.views.remove(&buffer);
        self.queries.remove(&buffer);
        self.sync.forget(buffer);
        if self.pdf_armed.as_ref().is_some_and(|a| a.buffer == buffer) {
            self.pdf_armed = None;
        }
    }

    fn unlisted(&self, entry: &Entry) -> bool {
        entry.tags.iter().any(|t| self.unlisted_tags.contains(t))
    }
}

/// Wrap a closure to be called once from a place that wants `Fn` (a prompt's action).
/// A second call does nothing and returns `None`.
pub(crate) fn once<A, R>(
    f: impl FnOnce(&mut Ed, A) -> R + Send + Sync + 'static,
) -> impl Fn(&mut Ed, A) -> Option<R> + Send + Sync + 'static {
    let cell = Mutex::new(Some(f));
    move |ed, a| {
        let f = cell.lock().unwrap_or_else(PoisonError::into_inner).take();
        f.map(|f| f(ed, a))
    }
}

/// Whether `path` names an entry's file (`.hel`, or `.fx` from before the rename).
pub(crate) fn is_entry_file(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|e| e.to_str()),
        Some("hel" | "fx")
    )
}

impl Helia for Ed<'_> {
    /// Whether `buffer` is a buffer a query is written in.
    fn is_helia_query(&self, buffer: BufferId) -> bool {
        helia_ref(self).queries.contains_key(&buffer)
    }

    /// The project the notes commands use outside any project; an editor starts with
    /// none, and an init file names one (`(setopt edom-helia-default-root "~/notes")`). The
    /// package's setting `default-root`.
    fn set_helia_default_root(&mut self, root: Option<PathBuf>) {
        let value = match root {
            Some(root) => edom_protocol::Value::Str(root.to_string_lossy().into_owned()),
            None => edom_protocol::Value::nil(),
        };
        let _ = self.set_setting(&format!("{NAME}-default-root"), value);
    }

    /// The setting `default-root`, `~/` expanded.
    fn helia_default_root(&self) -> Option<PathBuf> {
        let root = self
            .setting::<String>("edom-helia-default-root")
            .filter(|r| !r.trim().is_empty())?;
        Some(self.expand_path(&root, Path::new("/")))
    }

    /// The setting `executable`; while it is the default (`helia`), the program found at
    /// startup outside `PATH`, if one was.
    fn helia_executable(&self) -> String {
        let named = self
            .setting::<String>("edom-helia-executable")
            .filter(|p| !p.is_empty() && p != "helia");
        named
            .or_else(|| {
                self.package_state::<HeliaState>()
                    .and_then(|s| s.found.as_ref())
                    .map(|p| p.display().to_string())
            })
            .unwrap_or_else(|| "helia".to_owned())
    }

    /// The setting `serve-port`.
    fn helia_serve_port(&self) -> u16 {
        self.setting::<i64>("edom-helia-serve-port")
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(HELIA_SERVE_PORT)
    }

    /// The setting `executable` changed: `helia lsp` is the same program
    /// (helia-complete.el's `helia-complete--program`). The package, and the lsp package
    /// for its server, may run it because the owner named it in a setting of kind
    /// `Program` (decision 0101).
    fn helia_executable_changed(&mut self) {
        let program = self.helia_executable();
        // `helia lsp` is the same program (helia-complete.el's `helia-complete--program`).
        let mut servers = self.lsp_servers().to_vec();
        let mut changed = false;
        for server in servers.iter_mut().filter(|s| s.language == "helia") {
            server.commands = vec![vec![program.clone(), "lsp".to_owned()]];
            changed = true;
        }
        if changed {
            self.set_lsp_servers(servers);
        }
    }

    /// The daemon's socket for every project, instead of `<root>/.helia/daemon.sock`
    /// (`helia-daemon-socket`).
    fn set_helia_socket(&mut self, socket: Option<PathBuf>) {
        helia_mut(self).socket = socket;
        helia_mut(self).conns.clear();
    }

    /// How long a daemon request may take before it fails.
    fn set_helia_timeout(&mut self, timeout: Duration) {
        helia_mut(self).timeout = timeout;
    }

    /// The port `helia serve` is started on and preview URLs use: the setting
    /// `serve-port`.
    fn set_helia_serve_port(&mut self, port: u16) {
        let _ = self.set_setting(
            &format!("{NAME}-serve-port"),
            edom_protocol::Value::Int(port.into()),
        );
    }

    /// Whether a daemon request or a job is waiting for its answer.
    fn helia_busy(&self) -> bool {
        !helia_ref(self).calls.is_empty()
            || !helia_ref(self).starting.is_empty()
            || helia_ref(self).jobs > 0
            || helia_sync_busy(self)
    }

    /// The ids of the entries visited recently, most recent first.
    fn helia_recent(&self) -> &[String] {
        &helia_ref(self).recent
    }

    // ----- projects --------------------------------------------------------------------------

    /// The nearest directory from `dir` upwards with `helia.toml` (or `forest.toml`).
    fn helia_root(&self, dir: &Path) -> Option<PathBuf> {
        dir.ancestors()
            .find(|d| {
                ["helia.toml", "forest.toml"]
                    .iter()
                    .any(|f| self.files().metadata(&d.join(f)).is_ok())
            })
            .map(Path::to_owned)
    }
}

// ----- settings --------------------------------------------------------------------------

/// The project of `buffer`: its list's or view's, the one its directory is in, else the
/// default one (`helia-notes--root`).
pub(crate) fn helia_project(ed: &Ed, buffer: BufferId) -> Result<PathBuf, WireError> {
    if let Some(root) = helia_ref(ed)
        .lists
        .get(&buffer)
        .map(|l| l.root.clone())
        .or_else(|| helia_ref(ed).views.get(&buffer).map(|v| v.root.clone()))
        .or_else(|| helia_ref(ed).queries.get(&buffer).cloned())
    {
        return Ok(root);
    }
    // Notes are this machine's: a remote buffer's directory is no root (R97).
    ed.local_default_directory(buffer)
        .and_then(|dir| ed.helia_root(&dir))
        .or_else(|| {
            let default = ed.helia_default_root()?;
            ed.helia_root(&default)
        })
        .ok_or_else(|| {
            helia_error("helia: not in a helia project, and the default notes directory is not one")
        })
}

pub(crate) fn helia_socket_of(ed: &Ed, root: &Path) -> PathBuf {
    helia_ref(ed)
        .socket
        .clone()
        .unwrap_or_else(|| root.join(".helia").join("daemon.sock"))
}

/// The entry id of the file `buffer` visits (`helia--current-entry-id`).
pub(crate) fn helia_entry_of_buffer(ed: &Ed, buffer: BufferId) -> Option<String> {
    let path = ed.buffer_file(buffer)?;
    if !is_entry_file(path) {
        return None;
    }
    Some(path.file_stem()?.to_string_lossy().into_owned())
}

// ----- calls -----------------------------------------------------------------------------

/// Call `method` with `params` on the daemon of `root`, starting one when none answers
/// ([`daemon`]), and hand the result to `then` on the editor's thread.
pub(crate) fn helia_call(
    ed: &mut Ed,
    root: &Path,
    method: &str,
    params: Value,
    then: impl FnOnce(&mut Ed, Reply) + Send + Sync + 'static,
) {
    let socket = helia_socket_of(ed, root);
    // A project the owner has not trusted gets no request, not even to a daemon at the
    // socket it names, and no daemon is started there (F-19): the owner is asked, and
    // the call fails.
    if !ed.trusted_or_ask(root, HELIA_TRUST_REASON) {
        let refused = ed.untrusted_error(root, "helia").message;
        ed.run_soon(move |ed| then(ed, Err(refused)));
        return;
    }
    let call = Call {
        root: root.to_owned(),
        method: method.to_owned(),
        params,
        then: Box::new(then),
    };
    // No socket file: no daemon (`helia-daemon-reachable-p`). Or one edom started that
    // does not answer yet.
    if ed.files().metadata(&socket).is_err() || helia_ref(ed).starting.contains_key(&socket) {
        daemon::helia_daemon_wait(ed, &socket, call);
        return;
    }
    let open = helia_ref(ed).conns.get(&socket).is_some_and(Rpc::is_open);
    if !open {
        let conn = ed.rpc_connect(Endpoint::Socket(socket.clone()), Framing::Newline);
        // The daemon says when it has rebuilt: the kept entries are fetched again then
        // (HEL-0011).
        let id = conn.request("watch.subscribe", json!({}), helia_mut(ed).timeout);
        helia_mut(ed).conns.insert(socket.clone(), conn);
        let at = root.to_owned();
        helia_mut(ed).calls.insert(
            (socket.clone(), id),
            Call {
                root: root.to_owned(),
                method: "watch.subscribe".to_owned(),
                params: json!({}),
                then: Box::new(move |ed: &mut Ed, reply: Reply| {
                    if reply.is_ok() {
                        helia_index_subscribed(ed, &at);
                    }
                }),
            },
        );
    }
    // A daemon edom just started answers once its first build is done; the web's
    // answers take their time.
    let mut timeout = helia_ref(ed).timeout;
    if matches!(method, "ref.add" | "ref.fetch_pdf") {
        timeout = timeout.max(HELIA_FETCH_TIMEOUT);
    }
    if let Some(left) = daemon::helia_daemon_patience(ed, &socket) {
        timeout = timeout.max(left);
    }
    let conn = helia_mut(ed).conns.get_mut(&socket).expect("just made");
    let id = conn.request(&call.method, call.params.clone(), timeout);
    helia_mut(ed).calls.insert((socket, id), call);
}

/// Run `work` as a job and hand its answer to `then` on the editor's thread; counted
/// as waiting until then.
pub(crate) fn helia_job(
    ed: &mut Ed,
    work: impl FnOnce() -> Reply + Send + 'static,
    then: impl FnOnce(&mut Ed, Reply) + Send + Sync + 'static,
) {
    helia_mut(ed).jobs += 1;
    // Kept apart so that `then` hears a job that could not start, at the next poll.
    let slot = Arc::new(Mutex::new(Some(then)));
    let theirs = slot.clone();
    let spawned = ed.spawn_job(
        Job::new("helia"),
        move |_| work(),
        move |ed, reply| {
            helia_mut(ed).jobs -= 1;
            if let Some(then) = theirs.lock().unwrap_or_else(PoisonError::into_inner).take() {
                then(ed, reply);
            }
        },
    );
    if let Err(error) = spawned {
        helia_mut(ed).jobs -= 1;
        let then = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        let message = format!("Cannot start a thread: {}", error.message);
        ed.run_soon(move |ed| {
            if let Some(then) = then {
                then(ed, Err(message));
            }
        });
    }
}

/// Hand what arrived to whoever asked. From [`Ed::poll_background`].
pub(crate) fn helia_poll(ed: &mut Ed) -> bool {
    let mut changed = daemon::helia_daemon_poll(ed);
    let mut arrived = Vec::new();
    for (socket, conn) in &helia_mut(ed).conns {
        for event in conn.take_events() {
            arrived.push((socket.clone(), event));
        }
    }
    helia_mut(ed).conns.retain(|_, c| c.is_open());
    for (socket, event) in arrived {
        changed = true;
        match event {
            RpcEvent::Answer { id, result } => {
                let Some(call) = helia_mut(ed).calls.remove(&(socket.clone(), id)) else {
                    continue;
                };
                match result {
                    Ok(value) => (call.then)(ed, Ok(value)),
                    // Nothing was sent: a daemon is started (or the one edom started is
                    // waited for), and the call sent to it.
                    Err(error) if error.kind == RpcErrorKind::Unreachable => {
                        daemon::helia_daemon_wait(ed, &socket, call);
                    }
                    Err(error) if error.kind == RpcErrorKind::Remote => (call.then)(
                        ed,
                        Err(format!("helia-daemon: {} ({})", error.message, error.code)),
                    ),
                    Err(error) => (call.then)(
                        ed,
                        Err(format!("helia-daemon: {} ({})", error.message, call.method)),
                    ),
                }
            }
            RpcEvent::Notification { method, .. } => {
                if method == "rebuilt" || method == "ready" {
                    helia_index_rebuilt(ed, &socket);
                }
            }
            RpcEvent::Closed { .. } => helia_index_unsubscribed(ed, &socket),
            // The daemon asks nothing of the editor.
            RpcEvent::Request { .. } => {}
        }
    }
    changed
}

/// Whether a notes command may go on in the project of `inv`'s buffer. In a project the
/// owner has not trusted it does not: the owner is asked at once, the echo area says
/// why nothing happened, and the command runs again once the project is trusted. Asked
/// and declined this session, the command fails with the reason.
pub(crate) fn helia_gate(ed: &mut Ed, inv: &edom_api::Invocation) -> Result<bool, WireError> {
    let root = helia_project(ed, inv.buffer)?;
    if ed.is_trusted(&root) {
        return Ok(true);
    }
    if ed.trust().declined(&root) {
        helia_mut(ed).after_trust.retain(|a| a.root != root);
        return Err(ed.untrusted_error(&root, "helia"));
    }
    // Only the owner's command waits for trust and runs again (R100): another
    // principal's (a guarded package's command, hook or timer, remote control's) fails
    // here, puts no question and is not kept, so nothing it asked for runs later as
    // the owner's.
    let principal = ed.principal();
    if principal.is_guarded() {
        return Err(ed.untrusted_error(&root, "helia"));
    }
    // Neither a daemon's socket nor a `helia` program: nothing would run once trusted,
    // so the owner is not asked; the command fails with R6's message, as the language
    // client does for a server not installed (LSP-0012).
    let program = ed.helia_executable();
    let no_daemon = ed.files().metadata(&helia_socket_of(ed, &root)).is_err();
    let no_program = ed
        .processes()
        .installed(&ProcessCommand::new(program.clone()))
        == Some(false);
    if no_daemon && no_program {
        return Err(helia_error(format!(
            "helia: no `{program}' program found on edom's PATH, and no daemon answers \
             (start `helia daemon' in the notes, or put helia on PATH)"
        )));
    }
    ed.trusted_or_ask(&root, HELIA_TRUST_REASON);
    helia_mut(ed)
        .after_trust
        .retain(|a| a.root != root || a.command != inv.command);
    helia_mut(ed).after_trust.push(AfterTrust {
        root: root.clone(),
        command: inv.command.clone(),
        buffer: inv.buffer,
        prefix_arg: inv.prefix_arg,
        args: inv.args.clone(),
        // Run again as whoever asked, read again: not a key typed now
        // (spec/security/principals.md#R49.3, R76).
        principal: principal.replayed(),
    });
    let shown = ed.abbreviate_path(&root);
    ed.set_message(format!(
        "{shown} is not trusted, so helia does not run there: trust it and {} goes on",
        inv.command
    ));
    Ok(false)
}

/// A directory became trusted: run the notes commands that waited for it.
pub(crate) fn helia_trust_changed(ed: &mut Ed) {
    // What a tree no longer trusted runs stops, and its buffers stop syncing (R90).
    // spec: packages/helia#R90
    let roots = helia_ref(ed).run.roots();
    for root in roots {
        if ed.is_trusted(&root) {
            continue;
        }
        for name in helia_mut(ed).run.stop_in(&root) {
            ed.compilation_kill(name);
            ed.set_message(format!(
                "helia: {} is no longer trusted; {name} was stopped",
                root.display()
            ));
        }
    }
    helia_sync_untrusted(ed);
    daemon::helia_daemons_untrusted(ed);
    let waiting = std::mem::take(&mut helia_mut(ed).after_trust);
    let (ready, still): (Vec<_>, Vec<_>) =
        waiting.into_iter().partition(|a| ed.is_trusted(&a.root));
    helia_mut(ed).after_trust = still;
    for again in ready {
        if ed.buf(again.buffer).is_err() {
            continue;
        }
        // In the buffer it was asked from (R92): a command run elsewhere would act on
        // another buffer's notes. It was the owner's (`helia_gate` keeps no other's).
        if ed.current_buffer() != again.buffer {
            ed.set_message(format!(
                "{} is trusted now; {} was asked from another buffer: run it there again",
                ed.abbreviate_path(&again.root),
                again.command
            ));
            continue;
        }
        let _ = ed.run_command_as(
            again.principal,
            &again.command,
            again.prefix_arg,
            again.args,
        );
    }
}

/// The owner declined to trust `root`: the commands that waited for it do not run.
pub(crate) fn helia_trust_declined(ed: &mut Ed, root: &Path) {
    let before = helia_ref(ed).after_trust.len();
    let resolved = ed.trust().resolve(root);
    let mut dropped = Vec::new();
    helia_mut(ed).after_trust.retain(|a| {
        let under = a.root.starts_with(root) || a.root.starts_with(&resolved);
        if under {
            dropped.push(a.command.clone());
        }
        !under
    });
    if helia_ref(ed).after_trust.len() != before {
        let shown = ed.abbreviate_path(root);
        ed.set_message(format!(
            "{shown} stays untrusted until edom quits, so {} did not run",
            dropped.join(", ")
        ));
    }
}

/// Say what went wrong in the echo area.
pub(crate) fn helia_fail(ed: &mut Ed, message: impl Into<String>) {
    ed.set_message(message);
}

// ----- entries ---------------------------------------------------------------------------

/// The entries of `root`, without the unlisted ones unless they are shown
/// (`helia-notes--entries`).
pub(crate) fn helia_entries(
    ed: &mut Ed,
    root: &Path,
    then: impl FnOnce(&mut Ed, Vec<Entry>) + Send + Sync + 'static,
) {
    helia_index_get(ed, root, move |ed, reply| match reply {
        Ok(indexed) => {
            let entries = indexed
                .iter()
                .filter(|i| helia_mut(ed).show_unlisted || !helia_mut(ed).unlisted(&i.entry))
                .map(|i| i.entry.clone())
                .collect();
            then(ed, entries);
        }
        Err(message) => helia_fail(ed, message),
    });
}

/// `entries` with the recently visited first, then the rest newest first.
pub(crate) fn helia_sorted(ed: &Ed, mut entries: Vec<Entry>) -> Vec<Entry> {
    let rank: HashMap<&str, usize> = helia_ref(ed)
        .recent
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    entries.sort_by(
        |a, b| match (rank.get(a.id.as_str()), rank.get(b.id.as_str())) {
            (Some(x), Some(y)) => x.cmp(y),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => b.mtime.cmp(&a.mtime),
        },
    );
    entries
}

pub(crate) fn helia_record(ed: &mut Ed, id: &str) {
    helia_mut(ed).recent.retain(|r| r != id);
    helia_mut(ed).recent.insert(0, id.to_owned());
    helia_mut(ed).recent.truncate(RECENT_MAX);
}

/// Read an entry with `prompt` among `entries` (all of `root`'s when `None`), and hand
/// the choice to `then`: an entry, or, without `require_match`, the text typed when it
/// matches none (`helia-notes--read-entry`).
pub(crate) fn helia_read_entry(
    ed: &mut Ed,
    root: &Path,
    prompt: &str,
    require_match: bool,
    entries: Option<Vec<Entry>>,
    then: impl FnOnce(&mut Ed, Result<Entry, String>) -> Result<(), WireError> + Send + Sync + 'static,
) {
    let Some(entries) = entries else {
        // All of them: the kept index, at once (HEL-0011).
        let chosen = helia_chosen(then);
        helia_pick(ed, root, prompt, require_match, String::new(), chosen);
        return;
    };
    if entries.is_empty() && require_match {
        helia_fail(ed, "helia: no entries found");
        return;
    }
    let entries = helia_sorted(ed, entries);
    let candidates = entries
        .iter()
        .map(|e| Candidate::new(e.candidate()))
        .collect();
    let then = once(then);
    let p = Prompt::call(prompt.to_owned(), move |ed, answer| {
        let chosen = entries.iter().find(|e| e.candidate() == answer).cloned();
        match chosen {
            Some(entry) => then(ed, Ok(entry)).unwrap_or(Ok(()))?,
            None if require_match => return Err(helia_error("No such entry")),
            None => then(ed, Err(answer.to_owned())).unwrap_or(Ok(()))?,
        }
        Ok(AfterPrompt::Done)
    })
    .candidates(candidates)
    .require_match(require_match)
    .sorted_by_use("helia-entries");
    if let Err(error) = ed.prompt(p) {
        helia_fail(ed, error.message);
    }
}

/// The file of entry `id` in `root`: `path` (relative to the root) when known, else
/// asked of the daemon (`entry.get`).
pub(crate) fn helia_entry_path(
    ed: &mut Ed,
    root: &Path,
    id: &str,
    path: Option<&str>,
    then: impl FnOnce(&mut Ed, PathBuf) -> Result<(), WireError> + Send + Sync + 'static,
) {
    let found = |ed: &mut Ed, root: &Path, path: &str| {
        let path = match under_root(root, path) {
            Ok(path) => path,
            Err(error) => return helia_fail(ed, error.message),
        };
        if let Err(error) = then(ed, path) {
            helia_fail(ed, error.message);
        }
    };
    if let Some(path) = path {
        return found(ed, root, path);
    }
    let at = root.to_owned();
    let id_owned = id.to_owned();
    helia_call(
        ed,
        root,
        "entry.get",
        json!({ "id": id }),
        move |ed, reply| {
            let known = reply
                .ok()
                .and_then(|v| v.get("path").and_then(Value::as_str).map(str::to_owned));
            match known {
                Some(path) => found(ed, &at, &path),
                None => helia_fail(
                    ed,
                    format!(
                        "helia: could not locate a file for entry `{id_owned}' under {}",
                        at.display()
                    ),
                ),
            }
        },
    );
}

/// Visit entry `id` of `root` in the selected window and remember it as recent
/// (`helia-notes--visit`). `after` runs in its buffer.
pub(crate) fn helia_visit(
    ed: &mut Ed,
    root: &Path,
    id: &str,
    path: Option<&str>,
    after: impl FnOnce(&mut Ed, BufferId) -> Result<(), WireError> + Send + Sync + 'static,
) {
    helia_record(ed, id);
    helia_entry_path(ed, root, id, path, move |ed, path| {
        let buffer = helia_find_file(ed, &path)?;
        after(ed, buffer)
    });
}

/// Visit `path` and make its buffer current.
pub(crate) fn helia_find_file(ed: &mut Ed, path: &Path) -> Result<BufferId, WireError> {
    let buffer = ed.visit_file(path)?;
    ed.switch_to_buffer(buffer)?;
    ed.note_file_opened(buffer);
    Ok(buffer)
}

/// Create an entry of `kind` titled `title` in `root` with more `fields`, and hand
/// `entry.create`'s result to `then` (`helia-notes--create`).
pub(crate) fn helia_create(
    ed: &mut Ed,
    root: &Path,
    kind: &str,
    title: &str,
    fields: Vec<(&str, &str)>,
    then: impl FnOnce(&mut Ed, Value) -> Result<(), WireError> + Send + Sync + 'static,
) {
    let mut map = serde_json::Map::new();
    map.insert("title".to_owned(), json!(title));
    for (name, value) in fields {
        map.insert(name.to_owned(), json!(value));
    }
    let at = root.to_owned();
    let (made_kind, made_title) = (kind.to_owned(), title.to_owned());
    let create = move |ed: &mut Ed, map: serde_json::Map<String, Value>| {
        let params = json!({ "kind": made_kind, "skeleton": {}, "fields": map });
        let root = at.clone();
        helia_call(ed, &root, "entry.create", params, move |ed, reply| {
            let result = match reply {
                Ok(value) => {
                    // Searchable at once, before the daemon's list has it (HEL-0021).
                    if let Some(id) = value.get("id").and_then(Value::as_str) {
                        let path = value.get("path").and_then(Value::as_str).map(|p| {
                            Path::new(p)
                                .strip_prefix(&at)
                                .map_or_else(|_| p.to_owned(), |r| r.display().to_string())
                        });
                        let mtime = std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |d| d.as_secs() as i64);
                        helia_index_add(
                            ed,
                            &at,
                            Entry {
                                id: id.to_owned(),
                                title: made_title.clone(),
                                kind: made_kind.clone(),
                                tags: Vec::new(),
                                path,
                                mtime,
                            },
                        );
                    }
                    helia_index_stale(ed, &at);
                    then(ed, value)
                }
                Err(message) => Err(helia_error(message)),
            };
            if let Err(error) = result {
                helia_fail(ed, error.message);
            }
        });
    };
    if map.contains_key("author") {
        return create(ed, map);
    }
    // The user is the author of what they make (HEL-0019).
    helia_call(
        ed,
        root,
        "config.get",
        json!({}),
        move |ed, reply| match reply {
            Ok(config) => {
                if let Some(author) = helia_author(ed, &config) {
                    map.insert("author".to_owned(), json!(author));
                }
                create(ed, map);
            }
            Err(message) => helia_fail(ed, message),
        },
    );
}

/// Who new entries in `root` are by, from `config.get`'s answer: the project's
/// `[project] author`, else the `author` setting, else the login name.
pub(crate) fn helia_author(ed: &Ed, config: &Value) -> Option<String> {
    config
        .get("author")
        .and_then(Value::as_str)
        .filter(|a| !a.trim().is_empty())
        .map(str::to_owned)
        .or_else(|| {
            ed.setting::<String>("edom-helia-author")
                .filter(|a| !a.trim().is_empty())
        })
        .or_else(|| std::env::var("USER").ok().filter(|u| !u.is_empty()))
}

/// Create an entry and visit it at its cursor (`helia-notes--create-and-visit`).
pub(crate) fn helia_create_and_visit(ed: &mut Ed, root: &Path, kind: &str, title: &str) {
    let root_owned = root.to_owned();
    helia_create(ed, root, kind, title, Vec::new(), move |ed, result| {
        let path = result
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| helia_error("helia: entry.create returned no path"))?;
        let path = under_root(&root_owned, path)?;
        let buffer = helia_find_file(ed, &path)?;
        helia_goto_cursor(ed, buffer, &result)?;
        if let Some(id) = helia_entry_of_buffer(ed, buffer) {
            helia_record(ed, &id);
        }
        Ok(())
    });
}

/// Put point where `entry.create` says the cursor goes: a byte offset into the file, or
/// failing that a `$CURSOR` left in the text (removed), or the end (`helia--goto-cursor`).
pub(crate) fn helia_goto_cursor(
    ed: &mut Ed,
    buffer: BufferId,
    result: &Value,
) -> Result<(), WireError> {
    let text = ed.buf(buffer)?.text();
    let cursor = result.get("cursor").and_then(|c| {
        c.as_u64()
            .or_else(|| c.get("offset").and_then(Value::as_u64))
    });
    let pos = match cursor {
        Some(byte) => {
            let byte = usize::try_from(byte).unwrap_or(usize::MAX).min(text.len());
            let byte = (0..=byte)
                .rev()
                .find(|b| text.is_char_boundary(*b))
                .unwrap_or(0);
            text[..byte].chars().count()
        }
        None => match text.find("$CURSOR") {
            Some(byte) => {
                let start = text[..byte].chars().count();
                ed.edit(buffer, TxnSource::Native, None, |rec| {
                    rec.delete(start, start + "$CURSOR".len())
                })?;
                start
            }
            None => text.chars().count(),
        },
    };
    ed.set_point(buffer, pos)
}

/// Read a kind of `root`, with `default` offered first (`helia-notes--read-kind`).
pub(crate) fn helia_read_kind(
    ed: &mut Ed,
    root: &Path,
    default: &str,
    then: impl FnOnce(&mut Ed, String) -> Result<(), WireError> + Send + Sync + 'static,
) {
    let default = default.to_owned();
    helia_call(ed, root, "kinds.list", json!({}), move |ed, reply| {
        let kinds: Vec<String> = reply
            .ok()
            .and_then(|v| {
                v.as_array().map(|ks| {
                    ks.iter()
                        .filter_map(|k| k.get("name")?.as_str().map(str::to_owned))
                        .collect()
                })
            })
            .unwrap_or_default();
        let then = once(then);
        let fallback = default.clone();
        let mut prompt = Prompt::call(format!("Kind (default {default}): "), move |ed, a| {
            let kind = if a.trim().is_empty() {
                fallback.clone()
            } else {
                a.trim().to_owned()
            };
            then(ed, kind).unwrap_or(Ok(()))?;
            Ok(AfterPrompt::Done)
        });
        if !kinds.is_empty() {
            let mut ordered = kinds.clone();
            if let Some(i) = ordered.iter().position(|k| *k == default) {
                let first = ordered.remove(i);
                ordered.insert(0, first);
            }
            prompt = prompt.candidates(ordered.into_iter().map(Candidate::new).collect());
        }
        if let Err(error) = ed.prompt(prompt) {
            helia_fail(ed, error.message);
        }
    });
}

/// The entry a metadata command acts on: the visited entry, the row of a list, else one
/// read (`helia-notes--current`).
pub(crate) fn helia_current(
    ed: &mut Ed,
    buffer: BufferId,
    root: &Path,
    then: impl FnOnce(&mut Ed, String) -> Result<(), WireError> + Send + Sync + 'static,
) {
    let known = helia_entry_of_buffer(ed, buffer).or_else(|| helia_list_id_at_point(ed, buffer));
    match known {
        Some(id) => {
            if let Err(error) = then(ed, id) {
                helia_fail(ed, error.message);
            }
        }
        None => helia_read_entry(
            ed,
            root,
            "Entry: ",
            true,
            None,
            move |ed, chosen| match chosen {
                Ok(entry) => then(ed, entry.id),
                Err(_) => Ok(()),
            },
        ),
    }
}

/// Set `field` of entry `id` to `value` (a typst expression when `expr`), then revert
/// the unmodified buffers visiting it and redo the lists (`helia-notes--set`).
pub(crate) fn helia_set(
    ed: &mut Ed,
    root: &Path,
    id: &str,
    field: &str,
    value: &str,
    expr: bool,
    done: impl FnOnce(&mut Ed) + Send + Sync + 'static,
) {
    let mut params = json!({ "id": id, "field": field, "value": value });
    if expr {
        params["expr"] = json!(true);
    }
    let id = id.to_owned();
    let at = root.to_owned();
    helia_call(
        ed,
        root,
        "entry.set",
        params,
        move |ed, reply| match reply {
            Ok(_) => {
                helia_index_stale(ed, &at);
                helia_revert_entry(ed, &id);
                done(ed);
            }
            Err(message) => helia_fail(ed, message),
        },
    );
}

/// Revert the unmodified buffers visiting entry `id`.
pub(crate) fn helia_revert_entry(ed: &mut Ed, id: &str) {
    let buffers: Vec<BufferId> = ed
        .tree_buffers()
        .filter(|b| !b.is_modified())
        .map(edom_api::Buffer::id)
        .filter(|b| helia_entry_of_buffer(ed, *b).as_deref() == Some(id))
        .collect();
    for buffer in buffers {
        let _ = ed.revert_buffer(buffer);
        helia_sync_settled(ed, buffer);
    }
}

/// The status of entry `id`, `pending` when it has none (`helia--entry-status`).
pub(crate) fn helia_status(
    ed: &mut Ed,
    root: &Path,
    id: &str,
    then: impl FnOnce(&mut Ed, String) + Send + Sync + 'static,
) {
    helia_call(
        ed,
        root,
        "entry.get",
        json!({ "id": id }),
        move |ed, reply| match reply {
            Ok(value) => {
                let status = value
                    .get("meta")
                    .and_then(|m| m.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("pending")
                    .to_owned();
                then(ed, status);
            }
            Err(message) => helia_fail(ed, message),
        },
    );
}

/// Insert `text` at point of `buffer` as one transaction.
pub(crate) fn helia_insert(ed: &mut Ed, buffer: BufferId, text: &str) -> Result<(), WireError> {
    ed.edit(buffer, TxnSource::Native, None, |rec| {
        let point = rec.buffer().point();
        rec.insert(point, text)?;
        rec.set_point(point + text.chars().count())
    })?;
    Ok(())
}

/// Today in the editor's time zone, `YYYY-MM-DD`: the system's own local time (`TZ`
/// when set, else `/etc/localtime`, R99), UTC's if the C library cannot convert it.
pub(crate) fn helia_today(ed: &Ed) -> String {
    let now = i64::try_from(ed.now()).unwrap_or(0);
    let (year, month, day) = edom_api::time::local_date(now);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The URL `helia serve` shows entry `id` at.
pub(crate) fn helia_preview_url(ed: &Ed, id: &str) -> String {
    format!("http://localhost:{}/{id}.html", ed.helia_serve_port())
}

// ----- the commands ------------------------------------------------------------------------------

/// The arguments a command was given as strings (a key binding gives none; a test or Lisp
/// may give the answers its prompts would read).
fn string_arg(inv: &edom_api::Invocation, i: usize) -> Option<String> {
    match inv.args.get(i) {
        Some(edom_protocol::Value::Str(s)) => Some(s.clone()),
        _ => None,
    }
}

/// `helia-notes-find`: visit an entry, or make one titled by what was typed.
pub(crate) fn helia_notes_find(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let at = root.clone();
    helia_read_entry(ed, &root, "Entry: ", false, None, move |ed, chosen| {
        match chosen {
            Ok(entry) => {
                helia_visit(ed, &at, &entry.id, entry.path.as_deref(), |_, _| Ok(()));
            }
            Err(text) => {
                let title = text.trim().to_owned();
                if !title.is_empty() {
                    let root = at.clone();
                    helia_read_kind(ed, &at, "note", move |ed, kind| {
                        helia_create_and_visit(ed, &root, &kind, &title);
                        Ok(())
                    });
                }
            }
        }
        Ok(())
    });
    Ok(())
}

/// `helia-notes-new`: read a title and a kind, make the entry and visit it.
pub(crate) fn helia_notes_new(
    ed: &mut Ed,
    buffer: BufferId,
    title: Option<String>,
) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let make = move |ed: &mut Ed, title: String| {
        let at = root.clone();
        helia_read_kind(ed, &root, "note", move |ed, kind| {
            helia_create_and_visit(ed, &at, &kind, &title);
            Ok(())
        });
    };
    match title {
        Some(title) => make(ed, title),
        None => {
            let make = once(make);
            ed.prompt(Prompt::call("Title: ", move |ed, title| {
                make(ed, title.to_owned());
                Ok(AfterPrompt::Done)
            }))?;
        }
    }
    Ok(())
}

/// `helia-notes-insert`: insert a link to an entry, or a transclusion of it.
pub(crate) fn helia_notes_insert(
    ed: &mut Ed,
    buffer: BufferId,
    transclude: bool,
) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    // The selection: a URL becomes a link in place; other text is the link's text.
    let mut region: Option<(usize, usize, String)> = None;
    if let Some(selection) = ed.selection().filter(|s| s.buffer == buffer) {
        let buf = ed.buf(buffer)?;
        let (start, end) = if selection.linewise {
            let first = buf.line_of(selection.start);
            let last = buf.line_of(selection.end);
            (buf.line_start(first), buf.line_end(last))
        } else {
            (selection.start, selection.end.min(buf.len_chars()))
        };
        let text = buf.substring(start, end)?;
        ed.evil_set_state_of(buffer, EvilState::Normal);
        if link::is_url(text.trim()) {
            return helia_replace_with_link(ed, buffer, start, end, text.trim(), "");
        }
        region = Some((start, end, text));
    } else {
        let buf = ed.buf(buffer)?;
        if let Some((start, end, url)) = link::url_at(&buf.text(), buf.point()) {
            return helia_replace_with_link(ed, buffer, start, end, &url, "");
        }
    }
    // A URL on the clipboard is offered first.
    if let Some(url) = ed
        .kill_ring()
        .last()
        .map(|k| k.trim().to_owned())
        .filter(|k| link::is_url(k))
    {
        helia_mut(ed).pick_extra = vec![Candidate::annotated(url, "URL link (clipboard)")];
    }
    helia_read_entry(ed, &root, "Insert: ", false, None, move |ed, chosen| {
        let entry = match chosen {
            Ok(entry) => entry,
            Err(typed) => {
                let url = typed.trim().to_owned();
                if !link::is_url(&url) {
                    return Err(helia_error(format!("helia: no entry or URL {typed:?}")));
                }
                return match region {
                    Some((start, end, text)) => {
                        helia_replace_with_link(ed, buffer, start, end, &url, &text)
                    }
                    None => ed.prompt(Prompt::call("Link text: ", move |ed, text| {
                        helia_insert(ed, buffer, &link::link_markup(&url, text))?;
                        Ok(AfterPrompt::Done)
                    })),
                };
            }
        };
        if let Some((start, end, text)) = region {
            let markup = format!(
                "#helia.link({})[{}]",
                quote(&entry.id),
                link::escape_text(&text)
            );
            ed.edit(buffer, TxnSource::Native, None, |rec| {
                rec.delete(start, end)?;
                rec.insert(start, &markup)?;
                rec.set_point(start + markup.chars().count())
            })?;
            return Ok(());
        }
        let insert = move |ed: &mut Ed, how: &str| {
            let text = if how == "transclude" {
                format!("#helia.transclude({})", quote(&entry.id))
            } else {
                format!("@{}", entry.id)
            };
            helia_insert(ed, buffer, &text)
        };
        if transclude {
            return insert(ed, "transclude");
        }
        ed.prompt(
            Prompt::call("Insert as: ", move |ed, how| {
                insert(ed, if how.is_empty() { "link" } else { how })?;
                Ok(AfterPrompt::Done)
            })
            .candidates(vec![Candidate::new("link"), Candidate::new("transclude")])
            .require_match(true),
        )
    });
    Ok(())
}

/// `helia-insert-link`: insert a link (`@id`) to an entry chosen by completion.
pub(crate) fn helia_insert_link(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    helia_read_entry(ed, &root, "Link to: ", true, None, move |ed, chosen| {
        let Ok(entry) = chosen else { return Ok(()) };
        helia_insert(ed, buffer, &format!("@{}", entry.id))
    });
    Ok(())
}

/// `helia-notes-append`: visit an entry at its end, on a fresh paragraph.
pub(crate) fn helia_notes_append(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let at = root.clone();
    helia_read_entry(ed, &root, "Append to: ", true, None, move |ed, chosen| {
        let Ok(entry) = chosen else { return Ok(()) };
        helia_visit(ed, &at, &entry.id, entry.path.as_deref(), |ed, buffer| {
            let text = ed.buf(buffer)?.text();
            let keep = text.trim_end_matches([' ', '\t', '\n']).chars().count();
            let len = text.chars().count();
            ed.edit(buffer, TxnSource::Native, None, |rec| {
                rec.delete(keep, len)?;
                rec.insert(keep, "\n\n")?;
                rec.set_point(keep + 2)
            })?;
            if ed.evil_enabled() {
                ed.evil_set_state_of(buffer, EvilState::Insert);
            }
            Ok(())
        });
        Ok(())
    });
    Ok(())
}

/// `helia-notes-daily`: visit today's daily entry, making it when there is none.
pub(crate) fn helia_notes_daily(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let today = helia_today(ed);
    let program = format!(
        "?X -: kind ?X \"daily\", date ?X ?D, ?D >= date-add {q} 0, ?D < date-add {q} 1",
        q = quote(&today)
    );
    let at = root.clone();
    helia_call(
        ed,
        &root,
        "query.run",
        json!({ "program": program, "shape": {} }),
        move |ed, reply| match reply {
            Ok(rows) => {
                let id = rows
                    .as_array()
                    .and_then(|r| r.first())
                    .and_then(row_entry_ref);
                match id {
                    Some(id) => helia_visit(ed, &at, &id, None, |_, _| Ok(())),
                    None => helia_create_and_visit(ed, &at, "daily", &today),
                }
            }
            Err(message) => helia_fail(ed, message),
        },
    );
    Ok(())
}

/// `helia-notes-todo-here`: make a pending todo and transclude it at point.
pub(crate) fn helia_notes_todo_here(
    ed: &mut Ed,
    buffer: BufferId,
    title: Option<String>,
) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let make = move |ed: &mut Ed, title: String| {
        helia_create(ed, &root, "todo", &title, Vec::new(), move |ed, result| {
            let id = result
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| {
                    let path = result.get("path")?.as_str()?;
                    Some(Path::new(path).file_stem()?.to_string_lossy().into_owned())
                })
                .ok_or_else(|| helia_error("helia: entry.create returned no path"))?;
            let leaf = ed.buf(buffer)?;
            let at_bol = leaf.point() == leaf.line_start(leaf.line_of(leaf.point()));
            let text = format!(
                "{}#helia.transclude({})\n",
                if at_bol { "" } else { "\n" },
                quote(&id)
            );
            helia_insert(ed, buffer, &text)?;
            if ed.buffer_file(buffer).is_some() {
                ed.save_buffer(buffer)?;
            }
            ed.set_message(format!("helia: todo {id}"));
            Ok(())
        });
    };
    match title {
        Some(title) => make(ed, title),
        None => {
            let make = once(make);
            ed.prompt(Prompt::call("Todo: ", move |ed, title| {
                make(ed, title.to_owned());
                Ok(AfterPrompt::Done)
            }))?;
        }
    }
    Ok(())
}

/// `helia-notes-capture`: a titled todo, note or definition, the daily, or a reference.
pub(crate) fn helia_notes_capture(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let choices = ["todo", "note", "definition", "daily", "reference"];
    ed.prompt(
        Prompt::call("Capture: ", move |ed, what| {
            match what {
                "daily" => helia_notes_daily(ed, buffer)?,
                "reference" => helia_notes_add_reference(ed, buffer, None)?,
                kind => {
                    let (root, kind) = (root.clone(), kind.to_owned());
                    ed.prompt(Prompt::call("Title: ", move |ed, title| {
                        helia_create_and_visit(ed, &root, &kind, title);
                        Ok(AfterPrompt::Done)
                    }))?;
                }
            }
            Ok(AfterPrompt::Done)
        })
        .candidates(choices.iter().map(|c| Candidate::new(*c)).collect())
        .require_match(true),
    )
}

/// `helia-notes-add-reference`: the daemon's `ref.add` for an arXiv id, DOI, dblp key or
/// URL.
pub(crate) fn helia_notes_add_reference(
    ed: &mut Ed,
    buffer: BufferId,
    input: Option<String>,
) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let add = move |ed: &mut Ed, input: String| {
        ed.set_message(format!("helia: fetching {input}..."));
        let at = root.clone();
        let params = json!({ "inputs": [input] });
        helia_call(ed, &root, "ref.add", params, move |ed, reply| match reply {
            Ok(added) => {
                let added = added.get(0).cloned().unwrap_or_default();
                let text = |k: &str| added.get(k).and_then(Value::as_str).unwrap_or_default();
                let message = match text("status") {
                    "created" => format!("helia: added {} ({})", text("id"), text("path")),
                    "exists" => format!("helia: {} is in the notes already", text("id")),
                    _ => format!("helia: {}", text("message")),
                };
                helia_index_stale(ed, &at);
                ed.set_message(message);
            }
            Err(message) => helia_fail(ed, message),
        });
    };
    match input {
        Some(input) => add(ed, input),
        None => {
            let add = once(add);
            ed.prompt(Prompt::call(
                "arXiv ID, DOI, dblp:KEY or URL: ",
                move |ed, input| {
                    add(ed, input.to_owned());
                    Ok(AfterPrompt::Done)
                },
            ))?;
        }
    }
    Ok(())
}

/// `helia-notes-set-due` and `helia-notes-set-priority`: read a value and set the field.
pub(crate) fn helia_notes_set_field(
    ed: &mut Ed,
    buffer: BufferId,
    field: &'static str,
    prompt: &str,
    choices: &[&str],
) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let mut p = Prompt::call(prompt, move |ed, value| {
        // A due date is a real date, or nothing is sent (spec R58).
        if field == "due" && !date::valid_date(value) {
            return Err(WireError::new(BAD_INPUT, format!("helia: no date {value}")));
        }
        let (root, value) = (root.clone(), value.to_owned());
        let at = root.clone();
        helia_current(ed, buffer, &root, move |ed, id| {
            let message = format!("helia: {id} {field}: {value}");
            helia_set(ed, &at, &id, field, &value, false, move |ed| {
                ed.set_message(message);
                helia_lists_refresh(ed);
            });
            Ok(())
        });
        Ok(AfterPrompt::Done)
    });
    if !choices.is_empty() {
        p = p
            .candidates(choices.iter().map(|c| Candidate::new(*c)).collect())
            .require_match(true);
    }
    ed.prompt(p)
}

/// `helia-notes-cycle-status`: the next status of the current entry or row.
pub(crate) fn helia_notes_cycle_status(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let at = root.clone();
    helia_current(ed, buffer, &root, move |ed, id| {
        let root = at.clone();
        let entry = id.clone();
        helia_status(ed, &at, &id, move |ed, status| {
            let next = next_status(&status);
            let asked = entry.clone();
            helia_set(ed, &root, &asked, "status", next, false, move |ed| {
                helia_lists_refresh(ed);
                ed.set_message(format!("helia: {entry} -> {next}"));
            });
        });
        Ok(())
    });
    Ok(())
}

/// `helia-notes-toggle-unlisted`.
pub(crate) fn helia_toggle_unlisted(ed: &mut Ed) {
    let shown = !helia_ref(ed).show_unlisted;
    helia_mut(ed).show_unlisted = shown;
    helia_lists_refresh(ed);
    ed.set_message(format!(
        "helia: unlisted entries {}",
        if helia_ref(ed).show_unlisted {
            "shown"
        } else {
            "hidden"
        }
    ));
}

/// `helia-backlinks`: the entries linking to the current entry, as rows.
pub(crate) fn helia_backlinks(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let show = |ed: &mut Ed, root: PathBuf, id: String| {
        let at = root.clone();
        helia_call(
            ed,
            &root,
            "entry.backlinks",
            json!({ "id": id }),
            move |ed, reply| match reply {
                Ok(rows) => {
                    let rows = normalize_backlinks(&rows);
                    if let Err(e) =
                        helia_show_rows(ed, &at, rows, &format!("*helia-backlinks: {id}*"))
                    {
                        helia_fail(ed, e.message);
                    }
                }
                Err(message) => helia_fail(ed, message),
            },
        );
    };
    match helia_entry_of_buffer(ed, buffer) {
        Some(id) => show(ed, root, id),
        None => {
            let at = root.clone();
            helia_read_entry(
                ed,
                &root,
                "Backlinks of: ",
                true,
                None,
                move |ed, chosen| {
                    if let Ok(entry) = chosen {
                        show(ed, at, entry.id);
                    }
                    Ok(())
                },
            );
        }
    }
    Ok(())
}

/// `helia-preview`: the current entry rendered in a view buffer, or without a daemon its
/// page from `helia serve` in the browser.
pub(crate) fn helia_preview(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let show = |ed: &mut Ed, root: PathBuf, id: String| {
        let socket = helia_socket_of(ed, &root);
        if ed.files().metadata(&socket).is_ok() {
            helia_view_entry(ed, &root, &id, None);
        } else {
            let url = helia_preview_url(ed, &id);
            if let Err(e) = ed.browse(&url) {
                helia_fail(ed, e.message);
            }
        }
    };
    match helia_entry_of_buffer(ed, buffer) {
        Some(id) => show(ed, root, id),
        None => {
            let at = root.clone();
            helia_read_entry(ed, &root, "Preview: ", true, None, move |ed, chosen| {
                if let Ok(entry) = chosen {
                    show(ed, at, entry.id);
                }
                Ok(())
            });
        }
    }
    Ok(())
}

/// `helia-notes-preview-browser`: the current entry's page from `helia serve`, started
/// first if no server answers.
pub(crate) fn helia_preview_browser(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let at = root.clone();
    helia_current(ed, buffer, &root, move |ed, id| {
        // A server is started when none answers, and the page opened once it does
        // (HEL-0020).
        helia_when_serving(ed, &at, move |ed| {
            let url = helia_preview_url(ed, &id);
            if let Err(e) = ed.browse(&url) {
                helia_fail(ed, e.message);
            }
        });
        Ok(())
    });
    Ok(())
}

/// `helia-query`: write a Datalog program in a buffer; `C-c C-c` runs it.
pub(crate) fn helia_query(
    ed: &mut Ed,
    buffer: BufferId,
    program: Option<String>,
) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    if let Some(program) = program {
        helia_run_query(ed, &root, &program);
        return Ok(());
    }
    let id = ed.create_text_node(
        ed.current_workspace(),
        "*helia-query-input*",
        "?X -:\n  entry ?X\nlimit 20",
    )?;
    helia_mut(ed).queries.insert(id, root);
    ed.switch_to_buffer(id)?;
    ed.set_message("Edit the Datalog program, then `C-c C-c' to run it");
    Ok(())
}

/// Run `program` against `root` and show its rows.
pub(crate) fn helia_run_query(ed: &mut Ed, root: &Path, program: &str) {
    let name: String = program.trim().chars().take(30).collect();
    let name = format!("*helia-query: {name}*");
    let at = root.to_owned();
    helia_call(
        ed,
        root,
        "query.run",
        json!({ "program": program, "shape": {} }),
        move |ed, reply| match reply {
            Ok(rows) => {
                let rows = rows.as_array().cloned().unwrap_or_default();
                if let Err(e) = helia_show_rows(ed, &at, rows, &name) {
                    helia_fail(ed, e.message);
                }
            }
            Err(message) => helia_fail(ed, message),
        },
    );
}

/// `C-c C-c` in a query buffer: run it and remove the buffer.
pub(crate) fn helia_query_finish(
    ed: &mut Ed,
    buffer: BufferId,
    run: bool,
) -> Result<(), WireError> {
    let Some(root) = helia_ref(ed).queries.get(&buffer).cloned() else {
        return Err(helia_error("Not a helia query buffer"));
    };
    let program = ed.buf(buffer)?.text();
    // Removing it picks what its windows show next, as kill-buffer does
    // (spec/core/windows.md#R45).
    ed.remove_buffer(buffer)?;
    if run {
        helia_run_query(ed, &root, &program);
    }
    Ok(())
}

/// The status after `current` in the cycle; an unknown one starts it (`helia--next-status`).
pub(crate) fn next_status(current: &str) -> &'static str {
    let at = STATUS_CYCLE.iter().position(|s| *s == current);
    STATUS_CYCLE[at.map_or(0, |i| (i + 1) % STATUS_CYCLE.len())]
}

/// Every tag of `entries`, sorted, once each.
pub(crate) fn all_tags(entries: &[Entry]) -> Vec<String> {
    let mut tags: Vec<String> = entries.iter().flat_map(|e| e.tags.clone()).collect();
    tags.sort();
    tags.dedup();
    tags
}

/// The rows of `entry.backlinks` (ids) or of its query fallback, as query rows.
fn normalize_backlinks(rows: &Value) -> Vec<Value> {
    rows.as_array()
        .map(|rows| {
            rows.iter()
                .map(|r| match r {
                    Value::String(id) => json!({ "from": { "id": id } }),
                    Value::Object(o) if o.contains_key("id") => json!({ "from": r }),
                    other => other.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Define the commands and layers.
fn install(ed: &mut Ed) {
    use Effect::External;
    ed.define_command(
        Command::new(
            "helia-notes-find",
            External,
            "Visit a helia entry, or create one titled by the input when nothing matches. \
             Candidates show title, id, kind and tags, recently visited first.",
            here!(),
        )
        .run(|ed, inv| helia_notes_find(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-new",
            External,
            "Create a helia entry with a title and a kind read in the minibuffer, and visit it.",
            here!(),
        )
        .run(|ed, inv| helia_notes_new(ed, inv.buffer, string_arg(inv, 0))),
    );
    ed.define_command(
        Command::new(
            "helia-notes-insert",
            External,
            "Insert a link to an entry or a URL. Pick an entry: a link (@id) or, with a prefix \
             argument, a transclusion (#helia.transclude); without one, ask which. Or type a URL \
             (or take the clipboard's, offered first): #link(\"URL\")[text], the text asked for \
             (none makes #link(\"URL\")). The selection is the link's text; a selection or a \
             bare URL at point that is a URL becomes #link(\"URL\")[] with point in the brackets.",
            here!(),
        )
        .run(|ed, inv| helia_notes_insert(ed, inv.buffer, inv.prefix_arg.is_some())),
    );
    ed.define_command(
        Command::new(
            "helia-notes-append",
            External,
            "Visit an entry at its end, on a fresh paragraph, in insert state.",
            here!(),
        )
        .run(|ed, inv| helia_notes_append(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-daily",
            External,
            "Visit today's daily entry, creating it when there is none.",
            here!(),
        )
        .run(|ed, inv| helia_notes_daily(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-todo-here",
            External,
            "Create a pending todo titled by what is read and transclude it at point; the \
             buffer is saved and the todo is not visited.",
            here!(),
        )
        .run(|ed, inv| helia_notes_todo_here(ed, inv.buffer, string_arg(inv, 0))),
    );
    ed.define_command(
        Command::new(
            "helia-notes-capture",
            External,
            "Capture a titled todo, note or definition, today's daily entry, or a reference.",
            here!(),
        )
        .run(|ed, inv| helia_notes_capture(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-add-reference",
            External,
            "Add a reference entry from an arXiv id, DOI, dblp:KEY or URL (`helia ref add`).",
            here!(),
        )
        .run(|ed, inv| helia_notes_add_reference(ed, inv.buffer, string_arg(inv, 0))),
    );
    ed.define_command(
        Command::new(
            "helia-notes-add-tag",
            External,
            "Add a tag to the current entry (or the list row), completing over the project's tags.",
            here!(),
        )
        .run(|ed, inv| helia_notes_add_tag(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-set-visibility",
            External,
            "Set the current entry's visibility (public, shared, collab, private, agent), picked \
             with the current level first; the header's visibility field is rewritten or added.",
            here!(),
        )
        .run(|ed, inv| helia_notes_set_visibility(ed, inv.buffer, string_arg(inv, 0))),
    );
    for (command, level) in VISIBILITY_COMMANDS {
        ed.define_command(
            Command::new(
                command,
                External,
                format!("Set the current entry's visibility to {level}."),
                here!(),
            )
            .run(move |ed, inv| helia_notes_set_visibility(ed, inv.buffer, Some(level.to_owned()))),
        );
    }
    ed.define_command(
        Command::new(
            "helia-format-buffer",
            Effect::Reversible,
            "Format the entry: its #helia.meta header one field per line, every line indented by \
             bracket depth (raw blocks, strings, comments and math left alone), trailing blanks \
             removed and runs of blank lines made one. One undo step; point stays on its text.",
            here!(),
        )
        .run(|ed, inv| helia_format_buffer(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-set-due",
            External,
            "Set the current entry's due date (YYYY-MM-DD).",
            here!(),
        )
        .run(|ed, inv| helia_notes_set_field(ed, inv.buffer, "due", "Due (YYYY-MM-DD): ", &[])),
    );
    ed.define_command(
        Command::new(
            "helia-notes-set-priority",
            External,
            "Set the current entry's priority: high, medium or low.",
            here!(),
        )
        .run(|ed, inv| {
            helia_notes_set_field(
                ed,
                inv.buffer,
                "priority",
                "Priority: ",
                &["high", "medium", "low"],
            )
        }),
    );
    ed.define_command(
        Command::new(
            "helia-notes-cycle-status",
            External,
            "Cycle the todo status of the current entry or list row: pending, in-progress, done.",
            here!(),
        )
        .run(|ed, inv| helia_notes_cycle_status(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-toggle-unlisted",
            Effect::Local,
            "Show or hide unlisted (agent-authored) entries in pickers and lists.",
            here!(),
        )
        .run(|ed, _| {
            helia_toggle_unlisted(ed);
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-backlinks",
            External,
            "List the entries that link to the current entry.",
            here!(),
        )
        .run(|ed, inv| helia_backlinks(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-preview",
            External,
            "Show the current entry rendered by the daemon in a browsable view buffer; without \
             a daemon, open its `helia serve' page in the browser.",
            here!(),
        )
        .run(|ed, inv| helia_preview(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-preview-browser",
            External,
            "Open the current entry's page from `helia serve' in the browser, starting the server \
             first (and waiting for it, in the background) when none answers.",
            here!(),
        )
        .run(|ed, inv| helia_preview_browser(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-query",
            External,
            "Write a Datalog program in a buffer and run it with C-c C-c; the rows are shown in a \
             table. Given a program as its argument, run that.",
            here!(),
        )
        .run(|ed, inv| helia_query(ed, inv.buffer, string_arg(inv, 0))),
    );
    ed.define_layer(QUERY_LAYER, edom_api::NODE_PRECEDENCE);
    ed.define_command(
        Command::new(
            "helia-query-edit-run",
            External,
            "Run the Datalog program in this buffer and remove the buffer.",
            here!(),
        )
        .keys(&[(QUERY_LAYER, "C-c C-c")])
        .run(|ed, inv| helia_query_finish(ed, inv.buffer, true)),
    );
    ed.define_command(
        Command::new(
            "helia-query-edit-abort",
            Effect::Local,
            "Leave the Datalog program unrun and remove the buffer.",
            here!(),
        )
        .keys(&[(QUERY_LAYER, "C-c C-k")])
        .run(|ed, inv| helia_query_finish(ed, inv.buffer, false)),
    );
    ed.define_command(
        Command::new(
            "helia-fetch-pdf",
            External,
            "Fetch the PDF of a reference entry (this .hel buffer, the list row at point, or one \
             picked): open access first (arXiv, OpenAlex, Semantic Scholar, Unpaywall when an \
             address is set for it, the DOI page's citation_pdf_url), saved where `helia ref add' \
             saves PDFs and set as the entry's pdf field. With none, the DOI's page opens in the \
             default profile and the next PDF it shows becomes the entry's. With a prefix \
             argument, also for an entry that has a PDF.",
            here!(),
        )
        .run(|ed, inv| helia_fetch_pdf(ed, inv.buffer, inv.prefix_arg.is_some())),
    );
    ed.define_command(
        Command::new(
            "helia-fetch-pdf-cancel",
            Effect::Local,
            "Stop waiting for the PDF a page would show for helia-fetch-pdf.",
            here!(),
        )
        .run(|ed, _| {
            helia_fetch_pdf_cancel(ed);
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-open-pdf",
            External,
            "Open the PDF of an entry (this .hel buffer, the list row at point, or one picked): \
             the asset its pdf field names in a PDF buffer, or the buffer that already shows it; \
             a PDF only on the web (pdf-url) in a page of the default profile. An entry without \
             one says so; helia-fetch-pdf looks for one.",
            here!(),
        )
        .run(|ed, inv| helia_open_pdf(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-insert-link",
            External,
            "Insert a link (@id) to an entry chosen by completion.",
            here!(),
        )
        .run(|ed, inv| helia_insert_link(ed, inv.buffer)),
    );
    list::install(ed);
    view::install(ed);
    xref::install(ed);
    // helia-mode-map in helia.el, in every state.
    ed.keys(HELIA_MODE_LAYER, &MODE_KEYS)
        .expect("valid bindings");
    run::install(ed);
    sync::install(ed);
    // Every notes command that runs helia in a project asks for the project to be trusted
    // first, and runs once it is (HEL-0010).
    let mode = MODE_KEYS.iter().map(|(_, c)| *c);
    let more = ["helia-fetch-pdf", "helia-notes-set-priority"];
    for command in GATED.into_iter().chain(mode).chain(more) {
        if UNGATED.contains(&command) {
            continue;
        }
        // Its own commands: advising them needs no power (edom decision 0187).
        ed.advise(
            command,
            edom_api::AdviceHow::Around,
            |ed, inv, run| {
                if helia_gate(ed, inv)? {
                    run(ed, inv)
                } else {
                    Ok(edom_api::Value::nil())
                }
            },
            edom_api::AdviceProps::default(),
        )
        .expect("helia gates its own commands");
    }
}

/// The keys of buffers visiting an entry (helia.el's `helia-mode-map`), with edom's
/// commands for them: `helia-new` reads the kind before the title and `helia-todos` lists
/// pending todos by due date; `helia-notes-new` and `helia-notes-agenda` are the nearest.
const MODE_KEYS: [(&str, &str); 8] = [
    ("C-c C-n", "helia-notes-new"),
    ("C-c C-f", "helia-notes-find"),
    ("C-c C-q", "helia-query"),
    ("C-c C-s", "helia-notes-cycle-status"),
    ("C-c C-p", "helia-preview"),
    ("C-c C-l", "helia-insert-link"),
    ("C-c C-b", "helia-backlinks"),
    ("C-c C-t", "helia-notes-agenda"),
];

/// The notes commands that need no trusted project: they run no helia.
const UNGATED: [&str; 4] = [
    "helia-notes-toggle-unlisted",
    "helia-format-buffer",
    "helia-notes-serve-status",
    "helia-notes-serve-stop",
];

/// The layer of a buffer a query is written in.
pub const QUERY_LAYER: &str = "helia-query-edit";

/// Which helia buffers a layer applies in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    List,
    View,
    Query,
    /// A buffer visiting an entry's file.
    Entry,
}

/// The kind of the layer named `base` (without its state), if it is a helia one.
pub(crate) fn layer_kind(base: &str) -> Option<Kind> {
    match base {
        HELIA_LIST_LAYER => Some(Kind::List),
        HELIA_VIEW_LAYER => Some(Kind::View),
        QUERY_LAYER => Some(Kind::Query),
        HELIA_MODE_LAYER => Some(Kind::Entry),
        _ => None,
    }
}

/// Whether `buffer` is a helia buffer of `kind`.
pub(crate) fn helia_is(ed: &Ed, buffer: BufferId, kind: Kind) -> bool {
    match kind {
        Kind::List => helia_ref(ed).lists.contains_key(&buffer),
        Kind::View => helia_ref(ed).views.contains_key(&buffer),
        Kind::Query => helia_ref(ed).queries.contains_key(&buffer),
        Kind::Entry => ed.buffer_file(buffer).is_some_and(is_entry_file),
    }
}

/// helia's `SPC r` keys. Called when evil defines its layers.
pub(crate) fn bind_evil(ed: &mut Ed) {
    xref::bind_evil(ed);
}

/// `helia-notes-visibility-LEVEL`: the visibility levels as commands of their own.
const VISIBILITY_COMMANDS: [(&str, &str); 5] = [
    ("helia-notes-visibility-public", "public"),
    ("helia-notes-visibility-shared", "shared"),
    ("helia-notes-visibility-collab", "collab"),
    ("helia-notes-visibility-private", "private"),
    ("helia-notes-visibility-agent", "agent"),
];

/// The notes commands the owner's `SPC r` keys run (his init file binds them): each
/// waits for its project to be trusted (HEL-0010) unless it is [`UNGATED`].
const GATED: [&str; 39] = [
    "helia-notes-find",
    "helia-goto-definition",
    "helia-backlinks",
    "helia-notes-new",
    "helia-notes-capture",
    "helia-notes-insert",
    "helia-notes-append",
    "helia-notes-daily",
    "helia-notes-todo-here",
    "helia-notes-agenda",
    "helia-notes-query-todos",
    "helia-notes-query-pending",
    "helia-notes-query-in-progress",
    "helia-notes-query-definitions",
    "helia-notes-query-all-todos",
    "helia-notes-query-by-tag",
    "helia-notes-query-by-kind",
    "helia-query",
    "helia-notes-sync",
    "helia-preview",
    "helia-notes-preview-browser",
    "helia-notes-add-tag",
    "helia-notes-set-visibility",
    "helia-notes-visibility-public",
    "helia-notes-visibility-shared",
    "helia-notes-visibility-collab",
    "helia-notes-visibility-private",
    "helia-notes-visibility-agent",
    "helia-format-buffer",
    "helia-notes-toggle-unlisted",
    "helia-notes-set-due",
    "helia-open-pdf",
    "helia-notes-cycle-status",
    "helia-notes-add-reference",
    "helia-notes-serve-start",
    "helia-notes-serve-stop",
    "helia-notes-serve-restart",
    "helia-notes-serve-status",
    "helia-notes-build",
];

// ----- the package -------------------------------------------------------------------------

/// The package's name, and its principal's (SEC-0069: it runs `helia` and a trusted tree's
/// `sync.sh`).
pub const NAME: &str = "edom-helia";

/// The helia package, for [`Ed::register_package`].
pub fn package() -> NativePackage {
    NativePackage {
        manifest,
        enable,
        disable: None,
        on_set: Some(on_set),
    }
}

fn manifest() -> Manifest {
    let mut manifest = Manifest::new(
        NAME,
        env!("CARGO_PKG_VERSION"),
        "Notes with helia: its commands, lists, reader, xref, build, serve and sync",
    );
    // Notes trees: their files and the daemon's and the sync's sockets in .helia/.
    manifest = manifest.power(edom_api::package::Power::file(
        "/",
        edom_api::package::Access::Write,
    ));
    // `helia serve` on this machine.
    manifest = manifest.power(edom_api::package::Power::net("127.0.0.1"));
    // Forgets a tree the owner declined to trust (HEL-0010).
    manifest = manifest.power(edom_api::package::Power::hook("trust-declined-functions"));
    manifest = manifest.power(edom_api::package::Power::service("buffer-job"));
    manifest = manifest.power(edom_api::package::Power::service("focus-layer"));
    manifest = manifest.power(edom_api::package::Power::service("hold-quit"));
    manifest = manifest.power(edom_api::package::Power::service("save"));
    manifest = manifest.power(edom_api::package::Power::service("watches-file"));
    // Named edom-helia since decision 0182; the old name works for one version.
    manifest.formerly = Some("helia");
    manifest.provides = vec![edom_api::package::Feature::new("helia").settings(&[
        ("helia-notes-default-root", "edom-helia-default-root"),
        ("helia-executable", "edom-helia-executable"),
        ("helia-serve-port", "edom-helia-serve-port"),
    ])];
    // It needs the helia program and a notes tree: off until an init file asks for it
    // (`(use-package edom-helia)`, decision 0128).
    manifest.enabled_by_default = false;
    // A notes tree's own sync script, run only in a trusted tree (SEC-0005).
    manifest = manifest
        .power(edom_api::package::Power::process("helia"))
        .power(edom_api::package::Power::process("sync.sh"));
    // `helia lsp` is one of the lsp package's servers (HEL-0012).
    manifest.depends = vec![edom_lsp::PACKAGE];
    // Nothing is fetched from the web here: references' PDFs are the daemon's
    // `ref.fetch_pdf` (HEL-0024).
    manifest.settings = vec![
        SettingSpec::new(
            "default-root",
            SettingKind::Path,
            edom_protocol::Value::nil(),
            "The notes project used outside any helia project (helia-notes-default-root).",
        ),
        SettingSpec::new(
            "executable",
            SettingKind::Program,
            edom_protocol::Value::Str("helia".to_owned()),
            "The helia program: a name looked up on PATH, or a path (HEL-0010). Its \
             language server (`helia lsp`) is the lsp package's to run.",
        )
        .programs_for(&[edom_lsp::PACKAGE]),
        SettingSpec::new(
            "serve-port",
            SettingKind::Int,
            edom_protocol::Value::Int(i64::from(HELIA_SERVE_PORT)),
            "The port `helia serve` listens on (helia-serve-port).",
        ),
        SettingSpec::new(
            "serve-allow-edit",
            SettingKind::Bool,
            edom_protocol::Value::Bool(false),
            "Start `helia serve` with --allow-edit, so pages it serves on this machine can \
             write the notes (a todo marked done in a widget, HEL-0023). Off: read-only.",
        )
        .owner_only(),
        SettingSpec::new(
            "author",
            SettingKind::Str,
            edom_protocol::Value::nil(),
            "Who new entries are by (their header's author field) when the project's helia.toml \
             names no [project] author; the login name when neither does.",
        ),
        SettingSpec::new(
            "unpaywall-email",
            SettingKind::Str,
            edom_protocol::Value::nil(),
            "The address Unpaywall is asked with when an entry's PDF is looked for.",
        ),
    ];
    manifest
}

/// A setting changed. The values are read where they are used; these need more at once.
fn on_set(ed: &mut Ed, key: &str) -> Result<(), WireError> {
    match key {
        "executable" => ed.helia_executable_changed(),
        "serve-port" => {
            let port = ed
                .setting::<i64>("edom-helia-serve-port")
                .unwrap_or_default();
            if u16::try_from(port).is_err() {
                return Err(WireError::new(BAD_INPUT, format!("helia: no port {port}")));
            }
        }
        _ => {}
    }
    Ok(())
}

/// What helia does at startup, once the init files have loaded (decision 0151), in the
/// owner's session only: find the program, which may be in a nix profile an application
/// opened from the Finder does not have on its `PATH` (HEL-0010), unless the init named
/// one; and fetch the notes' entries, so the first `helia-notes-find` has them.
fn startup(ed: &mut Ed) {
    if ed.noninteractive() {
        return;
    }
    let named = ed
        .setting::<String>("edom-helia-executable")
        .is_some_and(|p| !p.is_empty() && p != "helia");
    if !named {
        // Emacs's `executable-find` on edom's own exec-path: its `PATH`, then the places
        // nix, Homebrew and cargo install programs (edom decision 0195). Not a project's
        // environment: the program is looked for once, for every project (R31).
        let found = ed.processes().executable_find("helia", None);
        if found.is_some() {
            helia_mut(ed).found = found;
            ed.helia_executable_changed();
        }
    }
    ed.helia_prefetch();
}

fn enable(ed: &mut Ed) -> Result<(), WireError> {
    ed.set_package_state(HeliaState::default());
    // The reader's link targets, in the colour hashes have in version control buffers.
    ed.define_face(
        edom_api::FaceSpec::new(
            html::face::TARGET,
            "Link targets in a helia entry read here.",
        )
        .foreground(edom_api::FaceColor::theme("diff-changed")),
    )?;
    install(ed);
    ed.add_hook::<event::AfterInit>(startup)?;
    // Enabled after the init files loaded (M-x package-enable): now.
    if ed.init_done() {
        startup(ed);
    }

    ed.add_hook::<event::BackgroundPoll>(helia_poll)?;
    ed.add_hook::<event::KillBuffer>(|ed, buffer| helia_mut(ed).forget(buffer))?;
    ed.add_hook::<event::VisitFile>(|ed, buffer| {
        // Sync mode is the file's it was turned on for: a buffer written to another name
        // stops syncing first (R93). A file in a synced helia tree is edited live with the
        // other devices.
        helia_sync_follow(ed, buffer);
        // Its file known now: `helia lsp` for it (HEL-0025).
        if let Some(path) = ed
            .buffer_file(buffer)
            .filter(|p| is_entry_file(p))
            .map(Path::to_owned)
        {
            helia_lsp_ensure(ed, buffer, &path);
        }
        helia_sync_maybe_enable(ed, buffer)
    })?;
    ed.add_hook::<event::RenameFile>(|ed, buffer| {
        helia_sync_follow(ed, buffer);
        helia_sync_maybe_enable(ed, buffer)
    })?;
    ed.provide::<service::Save>(|ed, buffer| {
        // A file of a synced helia tree is saved through the device's replica, which
        // merges it with the other devices' changes and writes it (HEL-0014).
        ed.helia_sync_mode(buffer)
            .then(|| helia_sync_save(ed, buffer))
    })?;
    // The replica writes a synced file with other devices' changes: auto-revert's watcher
    // hands what it finds to this package (FILES-0016, edom decision 0196), which brings it
    // into the buffer beside unsaved edits.
    ed.provide::<service::WatchesFile>(|ed, buffer| ed.helia_sync_mode(buffer))?;
    ed.add_hook::<event::FileChangedOnDisk>(sync::helia_sync_file_changed)?;
    ed.add_hook::<event::AfterWrite>(helia_sync_settled)?;
    ed.add_hook::<event::AfterSave>(helia_saved)?;
    bind_evil(ed);
    ed.add_hook::<event::TrustChanged>(helia_trust_changed)?;
    ed.add_hook::<event::TrustDeclined>(helia_trust_declined)?;
    ed.provide::<service::HoldQuit>(helia_sync_saving)?;
    ed.provide::<service::BufferJob>(|ed, buffer| {
        let (what, root) = ed.helia_job_running()?;
        let file = ed.buffer_file(buffer)?;
        file.starts_with(root).then(|| ModeLineJob {
            text: what.to_owned(),
            fraction: None,
        })
    })?;
    ed.provide::<service::FocusLayer>(|ed, base, buffer| {
        layer_kind(base).map(|kind| helia_is(ed, buffer, kind))
    })?;
    // An entry's major mode, as helia.el's: derived from typst-ts-mode, so it highlights and
    // indents as Typst (decision 0061).
    ed.define_major_mode(
        MajorMode::new(
            "helia-mode",
            "A mode for helia's entries: Typst, with helia's links and commands.",
            here!(),
        )
        .parent("typst-ts-mode")
        .mode_name("Helia"),
    )?;
    ed.add_hook::<event::AutoMode>(|ed, buffer, path| {
        if is_entry_file(path) {
            let _ = ed.set_major_mode(buffer, "helia-mode");
        }
    })?;
    // Entries visited before the package was enabled.
    let entries: Vec<BufferId> = ed
        .buffers()
        .into_iter()
        .filter(|b| ed.buffer_file(*b).is_some_and(is_entry_file))
        .collect();
    for buffer in entries {
        ed.set_major_mode(buffer, "helia-mode")?;
        if let Some(path) = ed.buffer_file(buffer).map(Path::to_owned) {
            helia_lsp_ensure(ed, buffer, &path);
        }
    }
    functions::define(ed)
}

/// `helia lsp` for an entry's buffer in a trusted project, whether or not
/// `global-lsp-mode` is on (eglot-ensure in `helia-mode-hook`, HEL-0025). An untrusted
/// project's entry gets it when a command that needs it is run there (after trust).
fn helia_lsp_ensure(ed: &mut Ed, buffer: BufferId, path: &Path) {
    let trusted = path
        .parent()
        .and_then(|dir| ed.helia_root(dir))
        .is_some_and(|root| ed.is_trusted(&root));
    // Without the program nothing would serve it: said when a command needs it, not at
    // every visit.
    let program = ed.helia_executable();
    let absent = ed.processes().installed(&ProcessCommand::new(program)) == Some(false);
    if trusted && !absent {
        ed.lsp_ensure(buffer);
    }
}

/// Where the package keeps its state: in the editor, as package state.
pub(crate) fn helia_mut<'e>(ed: &'e mut Ed<'_>) -> &'e mut HeliaState {
    ed.package_state_or_default::<HeliaState>()
}

pub(crate) fn helia_ref<'e>(ed: &'e Ed<'_>) -> &'e HeliaState {
    static NONE: std::sync::OnceLock<HeliaState> = std::sync::OnceLock::new();
    ed.package_state::<HeliaState>()
        .unwrap_or_else(|| NONE.get_or_init(HeliaState::default))
}

/// The editor methods every module of the package adds, in scope with one `use`.
pub mod prelude {
    pub use crate::index::HeliaIndex;
    pub use crate::list::HeliaList;
    pub use crate::pdf::HeliaPdf;
    pub use crate::run::HeliaRun;
    pub use crate::sync::HeliaSync;
    pub use crate::view::HeliaView;
    pub use crate::Helia;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path helia gives is visited only under the project's root.
    // spec: packages/helia#R49
    #[test]
    fn paths_from_helia_stay_under_the_root() {
        let root = Path::new("/notes");
        assert_eq!(
            under_root(root, "entries/a.hel").unwrap(),
            PathBuf::from("/notes/entries/a.hel")
        );
        assert_eq!(
            under_root(root, "entries/../kinds/b.hel").unwrap(),
            PathBuf::from("/notes/kinds/b.hel")
        );
        for bad in ["/etc/passwd", "../outside.hel", "entries/../../x", "", "."] {
            let error = under_root(root, bad).unwrap_err();
            assert!(
                error.message.contains("is outside /notes"),
                "{bad}: {error}"
            );
        }
    }

    // spec: packages/helia#R14
    #[test]
    fn statuses_cycle_and_unknown_ones_start_over() {
        assert_eq!(next_status("pending"), "in-progress");
        assert_eq!(next_status("in-progress"), "done");
        assert_eq!(next_status("done"), "pending");
        assert_eq!(next_status("cancelled"), "pending");
    }

    // spec: packages/helia#R7
    #[test]
    fn entries_read_from_the_daemon_and_match_on_everything() {
        let value = json!([{"id": "me-1", "title": "Monoid", "kind": "definition",
            "tags": ["algebra", "x"], "path": "entries/me-1.hel", "mtime": 5},
            {"id": "me-2", "title": null, "kind": "todo"}]);
        let entries = entries_of(&value);
        assert_eq!(
            entries[0].candidate(),
            "Monoid  me-1  definition  :algebra:x"
        );
        assert_eq!(entries[0].path.as_deref(), Some("entries/me-1.hel"));
        assert_eq!(entries[1].title, "me-2");
        assert_eq!(all_tags(&entries), ["algebra", "x"]);
        assert_eq!(
            row_entry_ref(&json!({"S": "pending", "X": {"id": "me-2", "title": "T"}})),
            Some("me-2".to_owned())
        );
        assert_eq!(
            normalize_backlinks(&json!(["a"])),
            vec![json!({"from": {"id": "a"}})]
        );
    }
}
