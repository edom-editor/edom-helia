//! The entries of each project, kept between uses (HEL-0011): `SPC r f` and the other
//! pickers open at once on what is kept, and the list is fetched again in the background
//! when it may have changed. Fetching it (the daemon's `entries.list`) and turning it into
//! candidates happen off the editor's thread; the editor's thread only swaps the finished
//! list in.
//!
//! The list is known to be current while edom holds a `watch.subscribe` on the project's
//! daemon: every `ready` and `rebuilt` the daemon sends fetches it again. Without a
//! subscription every use fetches it again, and the picker shows what was kept meanwhile. Creating or changing an entry from edom, and saving an
//! entry's file, mark it stale too.

use crate::prelude::*;
use crate::{helia_call, helia_fail, helia_job, helia_mut, helia_ref, helia_socket_of};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use edom_protocol::WireError;
use serde_json::{json, Value};

use super::{entries_of, helia_error, Entry};
use edom_api::Ed;
use edom_api::{AfterPrompt, Candidate, Prompt};

/// One entry with its candidate text, made once when the list arrives.
#[derive(Debug, Clone)]
pub(crate) struct Indexed {
    pub entry: Entry,
    pub candidate: String,
    /// `candidate` in lower case, which the minibuffer matches against.
    pub folded: String,
}

/// The entries of one project.
#[derive(Default)]
pub(crate) struct Index {
    /// Newest first (by `mtime`). Empty until the first list arrives.
    pub entries: Arc<Vec<Indexed>>,
    pub loaded: bool,
    /// The list may be out of date: fetch it again before it is trusted to be current.
    pub stale: bool,
    pub loading: bool,
    /// Marked stale while loading: fetch once more when this fetch is done.
    pub again: bool,
    /// A `watch.subscribe` on the daemon is live: its notifications keep the list current.
    pub subscribed: bool,
    /// Who waits for the list (callers that need it current, not a picker).
    waiters: Vec<Waiter>,
    /// Entries edom created that the daemon's list did not have yet: kept in `entries`
    /// until a list arrives that has them (HEL-0021).
    pending: Vec<Indexed>,
}

type Waiter = Box<dyn FnOnce(&mut Ed, Result<Arc<Vec<Indexed>>, String>) + Send + Sync>;

/// A picker over a project's entries that is open now.
pub(crate) struct Picking {
    pub serial: u64,
    pub root: PathBuf,
    pub prompt: String,
    /// Candidates shown before the entries (a URL from the clipboard, HEL-0018); choosing
    /// one hands its text on as if typed.
    pub extra: Vec<Candidate>,
}

/// What a picker hands its caller: the chosen entry, or the text typed.
pub(crate) type Chosen =
    Box<dyn FnOnce(&mut Ed, Result<Entry, String>) -> Result<(), WireError> + Send + Sync>;

/// Turn `entries.list`'s result into the index, newest first. Off the editor's thread.
pub(crate) fn build(value: &Value) -> Vec<Indexed> {
    let mut entries = entries_of(value);
    entries.sort_by_key(|e| std::cmp::Reverse(e.mtime));
    entries
        .into_iter()
        .map(|entry| {
            let candidate = entry.candidate();
            let folded = candidate.to_lowercase();
            Indexed {
                entry,
                candidate,
                folded,
            }
        })
        .collect()
}

/// `extra` before the entries' candidates.
fn with_extra(
    extra: &[Candidate],
    (candidates, folded): (Vec<Candidate>, Vec<String>),
) -> (Vec<Candidate>, Vec<String>) {
    if extra.is_empty() {
        return (candidates, folded);
    }
    (
        extra.iter().cloned().chain(candidates).collect(),
        extra
            .iter()
            .map(|c| c.text.to_lowercase())
            .chain(folded)
            .collect(),
    )
}

fn loading_prompt(prompt: &str) -> String {
    let base = prompt.trim_end().trim_end_matches(':');
    format!("{base} (loading): ")
}

/// Methods of this module on the editor (the package's interface).
pub trait HeliaIndex {
    fn helia_index_current(&self, root: &Path) -> bool;
    fn helia_index_len(&self, root: &Path) -> usize;
    fn helia_prefetch(&mut self);
}

impl HeliaIndex for Ed<'_> {
    /// Whether the entries of `root` are kept and known to be current.
    fn helia_index_current(&self, root: &Path) -> bool {
        helia_ref(self)
            .index
            .get(root)
            .is_some_and(|i| i.loaded && !i.stale && i.subscribed)
    }

    /// How many entries of `root` are kept.
    fn helia_index_len(&self, root: &Path) -> usize {
        helia_ref(self)
            .index
            .get(root)
            .map_or(0, |i| i.entries.len())
    }

    /// Fetch the entries of the default project in the background, so that the first
    /// `SPC r f` has them. Does nothing outside a trusted project.
    fn helia_prefetch(&mut self) {
        let Some(root) = self.helia_default_root().and_then(|d| self.helia_root(&d)) else {
            return;
        };
        if self.is_trusted(&root) && !helia_ref(self).index.get(&root).is_some_and(|i| i.loaded) {
            helia_index_refresh(self, &root);
        }
    }
}

/// The index of `root`, made empty when there is none.
pub(crate) fn helia_index_mut<'e>(ed: &'e mut Ed<'_>, root: &Path) -> &'e mut Index {
    helia_mut(ed).index.entry(root.to_owned()).or_default()
}

/// The entries of `root` may have changed.
pub(crate) fn helia_index_stale(ed: &mut Ed, root: &Path) {
    if let Some(index) = helia_mut(ed).index.get_mut(root) {
        index.stale = true;
        if index.loading {
            index.again = true;
        }
    }
}

/// An entry's file was saved: its project's entries may have changed.
pub(crate) fn helia_saved(ed: &mut Ed, buffer: edom_protocol::BufferId) {
    let Some(path) = ed.buffer_file(buffer).map(Path::to_owned) else {
        return;
    };
    if !super::is_entry_file(&path) {
        return;
    }
    if let Some(root) = path.parent().and_then(|d| ed.helia_root(d)) {
        helia_index_stale(ed, &root);
    }
}

/// The daemon at `socket` rebuilt (or finished its first build): fetch the entries of
/// the projects it serves again.
pub(crate) fn helia_index_rebuilt(ed: &mut Ed, socket: &Path) {
    let roots: Vec<PathBuf> = helia_ref(ed)
        .index
        .keys()
        .filter(|root| helia_socket_of(ed, root) == socket)
        .cloned()
        .collect();
    for root in roots {
        helia_index_stale(ed, &root);
        helia_index_refresh(ed, &root);
    }
}

/// The connection to the daemon at `socket` ended: nothing keeps its lists current now.
pub(crate) fn helia_index_unsubscribed(ed: &mut Ed, socket: &Path) {
    let roots: Vec<PathBuf> = helia_ref(ed)
        .index
        .keys()
        .filter(|root| helia_socket_of(ed, root) == socket)
        .cloned()
        .collect();
    for root in roots {
        let index = helia_index_mut(ed, &root);
        index.subscribed = false;
        index.stale = true;
    }
}

/// A `watch.subscribe` for `root` was answered.
pub(crate) fn helia_index_subscribed(ed: &mut Ed, root: &Path) {
    helia_index_mut(ed, root).subscribed = true;
}

/// Fetch the entries of `root` in the background, unless that is under way.
pub(crate) fn helia_index_refresh(ed: &mut Ed, root: &Path) {
    let index = helia_index_mut(ed, root);
    if index.loading {
        return;
    }
    index.loading = true;
    index.again = false;
    let root_owned = root.to_owned();
    helia_call(ed, root, "entries.list", json!({}), move |ed, reply| {
        let value = match reply {
            Ok(value) => value,
            Err(message) => {
                helia_index_failed(ed, &root_owned, message);
                return;
            }
        };
        // Making thousands of candidates is work that grows with the notes: a worker
        // does it, and the editor's thread takes the finished list.
        let made: Arc<Mutex<Option<Vec<Indexed>>>> = Arc::new(Mutex::new(None));
        let slot = made.clone();
        let root = root_owned.clone();
        helia_job(
            ed,
            move || {
                let built = build(&value);
                *slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(built);
                Ok(Value::Null)
            },
            move |ed, reply| {
                let built = made.lock().unwrap_or_else(PoisonError::into_inner).take();
                match (reply, built) {
                    (Ok(_), Some(built)) => helia_index_arrived(ed, &root, built),
                    (Err(message), _) => helia_index_failed(ed, &root, message),
                    (Ok(_), None) => helia_index_failed(
                        ed,
                        &root,
                        "helia: the entries could not be read".to_owned(),
                    ),
                }
            },
        );
    });
}

pub(crate) fn helia_index_failed(ed: &mut Ed, root: &Path, message: String) {
    let index = helia_index_mut(ed, root);
    index.loading = false;
    let waiters = std::mem::take(&mut index.waiters);
    let picking = helia_ref(ed)
        .picking
        .as_ref()
        .is_some_and(|p| p.root == root && helia_picking_open(ed, p.serial));
    // Said whenever someone waits; a fetch nobody waits for (a prefetch, a refresh after
    // a rebuild) fails quietly and the next use tries again.
    if picking || !waiters.is_empty() {
        helia_fail(ed, message.clone());
    }
    if picking {
        if let Some(p) = helia_ref(ed).picking.as_ref() {
            let (serial, prompt) = (p.serial, p.prompt.clone());
            let still_loading = !helia_ref(ed).index.get(root).is_some_and(|i| i.loaded);
            if still_loading {
                let failed = format!("{} (failed): ", prompt.trim_end().trim_end_matches(':'));
                ed.minibuffer_replace_candidates(serial, failed, Vec::new(), Vec::new());
            }
        }
    }
    for waiter in waiters {
        waiter(ed, Err(message.clone()));
    }
}

pub(crate) fn helia_index_arrived(ed: &mut Ed, root: &Path, mut built: Vec<Indexed>) {
    let index = helia_index_mut(ed, root);
    // An entry made a moment ago may not be in the daemon's list yet (it indexes the
    // new file on its own time): it stays first until a list has it (HEL-0021).
    index
        .pending
        .retain(|p| !built.iter().any(|b| b.entry.id == p.entry.id));
    for pending in index.pending.iter().rev() {
        built.insert(0, pending.clone());
    }
    index.entries = Arc::new(built);
    index.loaded = true;
    index.loading = false;
    index.stale = index.again;
    let again = index.again;
    let waiters = std::mem::take(&mut index.waiters);
    let entries = index.entries.clone();
    for waiter in waiters {
        waiter(ed, Ok(entries.clone()));
    }
    // An open picker over these entries takes them, keeping what is typed.
    let picking = helia_ref(ed)
        .picking
        .as_ref()
        .filter(|p| p.root == root)
        .map(|p| (p.serial, p.prompt.clone(), p.extra.clone()));
    if let Some((serial, prompt, extra)) = picking {
        if helia_picking_open(ed, serial) {
            let (candidates, folded) = with_extra(&extra, helia_candidates(ed, &entries));
            ed.minibuffer_replace_candidates(serial, prompt, candidates, folded);
        }
    }
    if again {
        helia_index_refresh(ed, root);
    }
}

/// An entry edom just created: listed at once, newest first, and shown in a picker
/// open over its project, without waiting for the daemon's list (HEL-0021).
pub(crate) fn helia_index_add(ed: &mut Ed, root: &Path, entry: Entry) {
    let candidate = entry.candidate();
    let folded = candidate.to_lowercase();
    let indexed = Indexed {
        entry,
        candidate,
        folded,
    };
    let index = helia_index_mut(ed, root);
    let mut entries: Vec<Indexed> = index
        .entries
        .iter()
        .filter(|i| i.entry.id != indexed.entry.id)
        .cloned()
        .collect();
    entries.insert(0, indexed.clone());
    index.entries = Arc::new(entries);
    index.pending.retain(|p| p.entry.id != indexed.entry.id);
    index.pending.push(indexed);
    let entries = index.entries.clone();
    let picking = helia_ref(ed)
        .picking
        .as_ref()
        .filter(|p| p.root == root)
        .map(|p| (p.serial, p.prompt.clone(), p.extra.clone()));
    if let Some((serial, prompt, extra)) = picking {
        if helia_picking_open(ed, serial) {
            let (candidates, folded) = with_extra(&extra, helia_candidates(ed, &entries));
            ed.minibuffer_replace_candidates(serial, prompt, candidates, folded);
        }
    }
}

pub(crate) fn helia_picking_open(ed: &Ed, serial: u64) -> bool {
    ed.minibuffer().is_some_and(|m| m.serial() == serial)
}

/// Hand the entries of `root` to `then`: at once when they are kept and current, else
/// once they have been fetched.
pub(crate) fn helia_index_get(
    ed: &mut Ed,
    root: &Path,
    then: impl FnOnce(&mut Ed, Result<Arc<Vec<Indexed>>, String>) + Send + Sync + 'static,
) {
    if ed.helia_index_current(root) {
        let entries = helia_mut(ed).index[root].entries.clone();
        then(ed, Ok(entries));
        return;
    }
    helia_index_mut(ed, root).waiters.push(Box::new(then));
    helia_index_refresh(ed, root);
}

/// The listed entries of `entries`, recently visited first, then newest first, as
/// candidates with their folded texts.
pub(crate) fn helia_candidates(ed: &Ed, entries: &[Indexed]) -> (Vec<Candidate>, Vec<String>) {
    let shown = |i: &&Indexed| helia_ref(ed).show_unlisted || !helia_ref(ed).unlisted(&i.entry);
    let rank: HashMap<&str, usize> = helia_ref(ed)
        .recent
        .iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i))
        .collect();
    let mut recent: Vec<(usize, &Indexed)> = entries
        .iter()
        .filter(shown)
        .filter_map(|i| rank.get(i.entry.id.as_str()).map(|r| (*r, i)))
        .collect();
    recent.sort_by_key(|(r, _)| *r);
    let rest = entries
        .iter()
        .filter(shown)
        .filter(|i| !rank.contains_key(i.entry.id.as_str()));
    let ordered: Vec<&Indexed> = recent.into_iter().map(|(_, i)| i).chain(rest).collect();
    (
        ordered
            .iter()
            .map(|i| Candidate::new(i.candidate.clone()))
            .collect(),
        ordered.iter().map(|i| i.folded.clone()).collect(),
    )
}

/// Read an entry of `root` with `prompt`: the picker opens at once on the entries kept,
/// and takes the current ones when they arrive. `then` gets the entry chosen, or,
/// without `require_match`, the text typed when it matches none.
pub(crate) fn helia_pick(
    ed: &mut Ed,
    root: &Path,
    prompt: &str,
    require_match: bool,
    initial: String,
    then: Arc<Mutex<Option<Chosen>>>,
) {
    let index = helia_ref(ed).index.get(root);
    let loaded = index.is_some_and(|i| i.loaded);
    if !ed.helia_index_current(root) {
        helia_index_refresh(ed, root);
    }
    let entries = helia_ref(ed)
        .index
        .get(root)
        .map(|i| i.entries.clone())
        .unwrap_or_default();
    let shown_prompt = if loaded {
        prompt.to_owned()
    } else {
        loading_prompt(prompt)
    };
    let extra = std::mem::take(&mut helia_mut(ed).pick_extra);
    let (root_owned, prompt_owned) = (root.to_owned(), prompt.to_owned());
    let then_cell = then.clone();
    let extra_texts: Vec<String> = extra.iter().map(|c| c.text.clone()).collect();
    let p = Prompt::call(shown_prompt.clone(), move |ed, answer| {
        helia_mut(ed).picking = None;
        if extra_texts.iter().any(|t| t == answer) {
            let then = then_cell
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(then) = then {
                then(ed, Err(answer.to_owned()))?;
            }
            return Ok(AfterPrompt::Done);
        }
        let index = helia_ref(ed).index.get(&root_owned);
        if !index.is_some_and(|i| i.loaded) {
            // Nothing to choose from yet: ask again with what was typed, and say why.
            let answer = answer.to_owned();
            let (root, prompt, cell) =
                (root_owned.clone(), prompt_owned.clone(), then_cell.clone());
            helia_pick(ed, &root, &prompt, require_match, answer, cell);
            ed.set_message("helia: the entries are still loading");
            return Ok(AfterPrompt::Done);
        }
        let chosen = index
            .and_then(|i| i.entries.iter().find(|e| e.candidate == answer))
            .map(|i| i.entry.clone());
        let Some(then) = then_cell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            return Ok(AfterPrompt::Done);
        };
        match chosen {
            Some(entry) => then(ed, Ok(entry))?,
            None if require_match => return Err(helia_error("No such entry")),
            None => then(ed, Err(answer.to_owned()))?,
        }
        Ok(AfterPrompt::Done)
    })
    .require_match(require_match && loaded)
    .candidates(extra.clone())
    .sorted_by_use("helia-entries")
    .initial_input(initial);
    if let Err(error) = ed.prompt(p) {
        helia_fail(ed, error.message);
        return;
    }
    let Some(serial) = ed.minibuffer().map(edom_api::Minibuffer::serial) else {
        return;
    };
    helia_mut(ed).picking = Some(Picking {
        serial,
        root: root.to_owned(),
        prompt: prompt.to_owned(),
        extra: extra.clone(),
    });
    if loaded {
        let (candidates, folded) = with_extra(&extra, helia_candidates(ed, &entries));
        ed.minibuffer_replace_candidates(serial, shown_prompt, candidates, folded);
    }
}

/// Wrap `then` for [`helia_pick`].
pub(crate) fn helia_chosen(
    then: impl FnOnce(&mut Ed, Result<Entry, String>) -> Result<(), WireError> + Send + Sync + 'static,
) -> Arc<Mutex<Option<Chosen>>> {
    Arc::new(Mutex::new(Some(Box::new(then))))
}
