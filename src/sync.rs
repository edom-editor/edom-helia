//! Editing in a tree kept in sync by `helia sync run` (helia-sync.el): a buffer visiting a
//! file there is saved through the device's replica instead of being written directly. On
//! save (`save-buffer`, `:w`, `:wq`, `:wall`, ...) it sends the buffer with the text it was
//! based on and takes the merged result the replica wrote; until then the buffer stays
//! modified and nothing is sent (HEL-0014). A change from another device comes into the
//! buffer as it arrives, keeping point, as one transaction: into an unmodified buffer as it
//! is, and beside unsaved edits when the two are apart (the buffer stays modified, and the
//! save sends both); where they overlap the buffer keeps the edits and the replica merges
//! them at the save. When the replica does not answer, the save writes the file directly
//! and says so.
//!
//! The older live behaviour (HEL-0009: the buffer also sent after a pause in typing) was
//! rejected in HEL-0014 and is gone.
//!
//! The replica's socket is named in `<root>/.helia/sync/socket`; the exchange is one JSON
//! line each way (`{op: "edit", path, base, text}`, answered `{ok, text}` or `{ok: false,
//! error}`), made on a worker thread ([`edom_api::net::NetAccess::json_exchange`]). The files
//! are watched by the core's auto-revert watcher, which hands a synced buffer's file to this
//! package when it changes (`file-changed-on-disk-functions`, edom decision 0196) instead of
//! reverting it.

use crate::{helia_fail, helia_job, helia_mut, helia_ref};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use edom_protocol::{BufferId, Effect, TxnSource, WireError};
use serde_json::{json, Value};

use super::helia_error;
use edom_api::here;
use edom_api::Command;
use edom_api::Ed;
use edom_api::LineEnding;
use edom_api::Mode;

/// How long the replica may take to answer (`helia-sync-timeout`).
pub const HELIA_SYNC_TIMEOUT: Duration = Duration::from_secs(5);

/// A buffer in sync mode.
#[derive(Debug, Clone)]
struct Synced {
    root: PathBuf,
    path: PathBuf,
    /// What the buffer last had from the replica.
    base: String,
    /// The text of a request out, while one is.
    sent: Option<String>,
    /// Saved again when the request out is answered.
    again: bool,
    /// The buffer's saved state before a save marked it saved while the replica writes,
    /// put back if the save fails.
    unsaved: Option<Option<usize>>,
}

pub(crate) struct SyncState {
    buffers: HashMap<BufferId, Synced>,
    /// Exchanges with the replica waiting for an answer.
    out: usize,
    /// How long an exchange with the replica may take in all ([`HELIA_SYNC_TIMEOUT`]).
    timeout: Duration,
}

impl Default for SyncState {
    fn default() -> SyncState {
        SyncState {
            buffers: HashMap::new(),
            out: 0,
            timeout: HELIA_SYNC_TIMEOUT,
        }
    }
}

impl SyncState {
    pub(crate) fn forget(&mut self, buffer: BufferId) {
        self.buffers.remove(&buffer);
    }
}

/// The prefix and suffix `old` and `new` share, in characters, so that only what differs is
/// replaced.
fn common_ends(old: &str, new: &str) -> (usize, usize) {
    let (a, b): (Vec<char>, Vec<char>) = (old.chars().collect(), new.chars().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let room = a.len().min(b.len()) - prefix;
    let suffix = a
        .iter()
        .rev()
        .zip(b.iter().rev())
        .take(room)
        .take_while(|(x, y)| x == y)
        .count();
    (prefix, suffix)
}

/// `sent` changed one way into `merged` and another into `now`: both changes, when they do
/// not overlap.
fn merge_apart(sent: &str, merged: &str, now: &str) -> Option<String> {
    let s: Vec<char> = sent.chars().collect();
    let (m, n): (Vec<char>, Vec<char>) = (merged.chars().collect(), now.chars().collect());
    let (pu, su) = common_ends(sent, now);
    let (pr, sr) = common_ends(sent, merged);
    let (l, lm, ln) = (s.len(), m.len(), n.len());
    let typed: String = n[pu..ln - su].iter().collect();
    let theirs: String = m[pr..lm - sr].iter().collect();
    let piece = |a: usize, b: usize| s[a..b].iter().collect::<String>();
    if l - su <= pr {
        Some(format!(
            "{}{typed}{}{theirs}{}",
            piece(0, pu),
            piece(l - su, pr),
            piece(l - sr, l)
        ))
    } else if l - sr <= pu {
        Some(format!(
            "{}{theirs}{}{typed}{}",
            piece(0, pr),
            piece(l - sr, pu),
            piece(l - su, l)
        ))
    } else {
        None
    }
}

/// What a save sent, kept so that it can be written directly if the replica does not take
/// it, even when the buffer has gone meanwhile.
pub(crate) struct Sent {
    path: PathBuf,
    text: String,
    line_ending: LineEnding,
}

/// Methods of this module on the editor (the package's interface).
pub trait HeliaSync {
    fn set_helia_sync_timeout(&mut self, timeout: Duration);
    fn helia_sync_mode(&self, buffer: BufferId) -> bool;
}

impl HeliaSync for Ed<'_> {
    /// How long an exchange with the replica may take in all, not per read
    /// ([`HELIA_SYNC_TIMEOUT`]; for tests).
    fn set_helia_sync_timeout(&mut self, timeout: Duration) {
        helia_mut(self).sync.timeout = timeout;
    }

    /// Whether `buffer` is in sync mode.
    fn helia_sync_mode(&self, buffer: BufferId) -> bool {
        helia_ref(self).sync.buffers.contains_key(&buffer)
    }
}

pub(crate) fn helia_sync_busy(ed: &Ed) -> bool {
    helia_ref(ed).sync.out > 0
}

/// The synced tree `path` is in: the nearest directory above with
/// `.helia/sync/socket` (`helia-sync--find-root`).
pub(crate) fn helia_sync_root(ed: &Ed, path: &Path) -> Option<PathBuf> {
    path.parent()?
        .ancestors()
        .find(|d| ed.files().metadata(&d.join(".helia/sync/socket")).is_ok())
        .map(Path::to_owned)
}

/// The replica's socket, named in the pointer file.
pub(crate) fn helia_sync_socket(ed: &Ed, root: &Path) -> Option<PathBuf> {
    let bytes = ed
        .files()
        .read(&root.join(".helia/sync/socket"), 4096)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes).trim().to_owned();
    // A relative path would be read against edom's working directory: no replica
    // (spec R76).
    let socket = PathBuf::from(text);
    socket.is_absolute().then_some(socket)
}

/// Turn sync mode on for `buffer` when the file it visits is in a synced tree
/// (`helia-sync-maybe-enable`).
pub(crate) fn helia_sync_maybe_enable(ed: &mut Ed, buffer: BufferId) {
    if ed.helia_sync_mode(buffer) {
        return;
    }
    let Some(path) = ed.buffer_file(buffer).map(Path::to_owned) else {
        return;
    };
    let Some(root) = helia_sync_root(ed, &path) else {
        return;
    };
    // The tree names the socket the whole buffer is sent to, and the reply replaces the
    // buffer (F-19, audit A-06): only in a tree the owner trusts. Not asked here: a
    // picker's preview visits files too; the helia commands ask.
    if !ed.is_trusted(&root) {
        return;
    }
    let _ = helia_sync_enable(ed, buffer, root, path);
}

pub(crate) fn helia_sync_enable(
    ed: &mut Ed,
    buffer: BufferId,
    root: PathBuf,
    path: PathBuf,
) -> Result<(), WireError> {
    // Without the file's text the base would be empty and the replica would take the
    // whole buffer as new (spec R81): sync mode stays off.
    let base = ed
        .files()
        .read(&path, edom_api::DEFAULT_MAX_FILE_SIZE)
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .map_err(|e| {
            helia_error(format!(
                "helia sync: cannot read {}: {}",
                helia_sync_name(&path),
                e.message
            ))
        })?;
    helia_mut(ed).sync.buffers.insert(
        buffer,
        Synced {
            root,
            path,
            base,
            sent: None,
            again: false,
            unsaved: None,
        },
    );
    Ok(())
}

pub(crate) fn helia_sync_disable(ed: &mut Ed, buffer: BufferId) {
    helia_mut(ed).sync.forget(buffer);
}

/// Trust was withdrawn: sync mode goes off for every buffer whose tree is no longer
/// trusted (R90).
pub(crate) fn helia_sync_untrusted(ed: &mut Ed) {
    let synced: Vec<(BufferId, PathBuf)> = helia_ref(ed)
        .sync
        .buffers
        .iter()
        .map(|(id, s)| (*id, s.root.clone()))
        .collect();
    for (buffer, root) in synced {
        if ed.is_trusted(&root) {
            continue;
        }
        helia_sync_disable(ed, buffer);
        let name = ed.buffer_name(buffer).unwrap_or("").to_owned();
        ed.set_message(format!(
            "helia sync: {} is no longer trusted; sync is off for {name}",
            root.display()
        ));
    }
}

/// The buffer visits another file than the one sync mode was turned on for (or
/// none): sync mode goes off before anything more is sent (R93).
pub(crate) fn helia_sync_follow(ed: &mut Ed, buffer: BufferId) {
    let Some(synced) = helia_ref(ed).sync.buffers.get(&buffer) else {
        return;
    };
    if ed.buffer_file(buffer) == Some(synced.path.as_path()) {
        return;
    }
    let name = helia_sync_name(&synced.path);
    helia_sync_disable(ed, buffer);
    ed.set_message(format!(
        "helia sync: this buffer no longer visits {name}; sync is off for it"
    ));
}

/// The buffer and its file both read `text` (`helia-sync--settle`).
pub(crate) fn helia_sync_settle(ed: &mut Ed, buffer: BufferId, text: String) {
    if let Some(s) = helia_mut(ed).sync.buffers.get_mut(&buffer) {
        s.base = text;
    }
    let same = ed.buffer(buffer).is_some_and(|b| {
        helia_ref(ed)
            .sync
            .buffers
            .get(&buffer)
            .is_some_and(|s| b.text() == s.base)
    });
    if same {
        ed.mark_saved(buffer);
    }
}

/// A buffer was reverted from its file, or written to it: that is the base now.
pub(crate) fn helia_sync_settled(ed: &mut Ed, buffer: BufferId) {
    if let Some(text) = ed.buffer(buffer).map(edom_api::Buffer::text) {
        if ed.helia_sync_mode(buffer) {
            helia_sync_settle(ed, buffer, text);
        }
    }
}

/// Make `buffer` read `new`, changing only what differs; point stays
/// (`helia-sync--replace`). One transaction, so undo takes the other device's change back.
pub(crate) fn helia_sync_replace(
    ed: &mut Ed,
    buffer: BufferId,
    new: &str,
) -> Result<(), WireError> {
    let old = ed.buf(buffer)?.text();
    if old == new {
        return Ok(());
    }
    let (prefix, suffix) = common_ends(&old, new);
    let (old_len, new_len) = (old.chars().count(), new.chars().count());
    let middle: String = new
        .chars()
        .skip(prefix)
        .take(new_len - prefix - suffix)
        .collect();
    let point = ed.buf(buffer)?.point();
    let point = if point <= prefix {
        point
    } else if point >= old_len - suffix {
        point + new_len - old_len
    } else {
        point.min(new_len - suffix)
    };
    let read_only = ed.buf(buffer)?.is_read_only();
    ed.set_buffer_read_only(buffer, false)?;
    let result = ed.edit(buffer, TxnSource::Native, None, |rec| {
        rec.delete(prefix, old_len - suffix)?;
        rec.insert(prefix, &middle)?;
        rec.set_point(point)
    });
    ed.set_buffer_read_only(buffer, read_only)?;
    result.map(|_| ())
}

/// The name the messages give the buffer's file.
pub(crate) fn helia_sync_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Save a synced buffer: through the replica, or directly when it is not answering.
/// From [`Ed::save_buffer`].
/// Send the buffer to the replica and take the merged result (`helia-sync-push`).
pub(crate) fn helia_sync_save(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let Some(synced) = helia_ref(ed).sync.buffers.get(&buffer).cloned() else {
        return Err(helia_error("helia sync: not in sync mode"));
    };
    let name = helia_sync_name(&synced.path);
    if synced.sent.is_some() {
        if let Some(s) = helia_mut(ed).sync.buffers.get_mut(&buffer) {
            s.again = true;
        }
        helia_sync_mark_saving(ed, buffer);
        ed.set_message(format!(
            "helia sync: saving {name} once the replica has answered"
        ));
        return Ok(());
    }
    let text = ed.buf(buffer)?.text();
    if text == synced.base {
        ed.mark_saved(buffer);
        ed.set_message("(No changes need to be saved)");
        return Ok(());
    }
    let Some(socket) = helia_sync_socket(ed, &synced.root) else {
        let sent = Sent {
            path: synced.path.clone(),
            text,
            line_ending: ed.buffer_line_ending(buffer).unwrap_or(LineEnding::Lf),
        };
        helia_sync_unsaved(ed, buffer, &sent, "the replica is not answering");
        return Ok(());
    };
    let rel = synced
        .path
        .strip_prefix(&synced.root)
        .unwrap_or(&synced.path)
        .to_string_lossy()
        .into_owned();
    let request = json!({ "op": "edit", "path": rel, "base": synced.base, "text": text });
    if let Some(s) = helia_mut(ed).sync.buffers.get_mut(&buffer) {
        s.sent = Some(text.clone());
    }
    // Saved as far as quitting and killing the buffer are concerned while the replica
    // writes; put back if neither it nor edom does.
    helia_sync_mark_saving(ed, buffer);
    ed.set_message(format!("helia sync: saving {name} through the replica..."));
    let sent = Sent {
        path: synced.path.clone(),
        text,
        line_ending: ed.buffer_line_ending(buffer).unwrap_or(LineEnding::Lf),
    };
    helia_mut(ed).sync.out += 1;
    let net = ed.net().clone();
    let timeout = helia_ref(ed).sync.timeout;
    helia_job(
        ed,
        move || {
            // The exchange ends within the timeout in all, not per read (spec R82): a
            // replica trickling bytes is not answering. Its thread ends when the read
            // does.
            let (answer, answered) = std::sync::mpsc::channel();
            let spawned = std::thread::Builder::new()
                .name("edom-helia-replica".to_owned())
                .spawn(move || {
                    let _ = answer.send(net.json_exchange(&socket, &request, timeout));
                });
            if let Err(error) = spawned {
                return Err(format!("Cannot start a thread: {error}"));
            }
            match answered.recv_timeout(timeout) {
                Ok(reply) => reply
                    .map(|v| v.unwrap_or(Value::Null))
                    .map_err(|e| e.message),
                Err(_) => Err(format!("no answer within {} s", timeout.as_secs_f64())),
            }
        },
        move |ed, reply| {
            helia_mut(ed).sync.out -= 1;
            helia_sync_answered(ed, buffer, &sent, reply);
        },
    );
    Ok(())
}

/// Mark `buffer` saved while a save is out, keeping what to put back.
pub(crate) fn helia_sync_mark_saving(ed: &mut Ed, buffer: BufferId) {
    let before = ed.buffer(buffer).map(edom_api::Buffer::saved_state);
    if let (Some(before), Some(s)) = (before, helia_mut(ed).sync.buffers.get_mut(&buffer)) {
        s.unsaved.get_or_insert(before);
    }
    ed.mark_saved(buffer);
}

/// The replica did not take what was saved (`what` says why): the file is written
/// directly instead.
pub(crate) fn helia_sync_unsaved(ed: &mut Ed, buffer: BufferId, sent: &Sent, what: &str) {
    let unsaved = helia_mut(ed)
        .sync
        .buffers
        .get_mut(&buffer)
        .and_then(|s| s.unsaved.take());
    let name = helia_sync_name(&sent.path);
    let written = if ed.buffer_file(buffer) == Some(sent.path.as_path()) {
        ed.write_visited(buffer).map_err(|e| e.message)
    } else if ed.buffer(buffer).is_some() {
        // Visiting another file now: its text is not the old path's (R93).
        Err("its buffer visits another file now".to_owned())
    } else {
        // The buffer has gone since: write what was saved.
        let text = match sent.line_ending {
            LineEnding::Lf => sent.text.clone(),
            LineEnding::Crlf => sent.text.replace('\n', "\r\n"),
        };
        ed.files()
            .write_atomic(&sent.path, text.as_bytes())
            .map_err(|e| e.message)
    };
    match written {
        Ok(()) => ed.set_message(format!("helia sync: {what}; saved {name} directly")),
        Err(error) => {
            if let Some(before) = unsaved {
                ed.draw_buffer(buffer, |leaf| leaf.set_saved_state(before));
            }
            ed.set_message(format!(
                "helia sync: {what}; and writing {name} failed: {error}"
            ));
        }
    }
}

pub(crate) fn helia_sync_answered(ed: &mut Ed, buffer: BufferId, sent: &Sent, reply: super::Reply) {
    let again = match helia_mut(ed).sync.buffers.get_mut(&buffer) {
        Some(synced) => {
            synced.sent = None;
            std::mem::take(&mut synced.again)
        }
        None => false,
    };
    let reply = match reply {
        Ok(Value::Null) | Err(_) => {
            // A save waiting behind this one is covered by writing the buffer now.
            helia_sync_unsaved(ed, buffer, sent, "the replica is not answering");
            return;
        }
        Ok(reply) => reply,
    };
    if reply.get("ok").and_then(Value::as_bool) != Some(true) {
        let error = reply
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("refused")
            .to_owned();
        helia_sync_unsaved(ed, buffer, sent, &error);
        helia_sync_disable(ed, buffer);
        return;
    }
    if !ed.helia_sync_mode(buffer) {
        return;
    }
    if let Some(s) = helia_mut(ed).sync.buffers.get_mut(&buffer) {
        s.unsaved = None;
    }
    let merged = reply
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or(&sent.text)
        .to_owned();
    let now = ed
        .buffer(buffer)
        .map(edom_api::Buffer::text)
        .unwrap_or_default();
    let typed = now != sent.text;
    if !typed {
        if let Err(e) = helia_sync_replace(ed, buffer, &merged) {
            helia_fail(ed, e.message);
        }
        helia_sync_settle(ed, buffer, merged);
    } else {
        // Typing came while the replica merged: when what was typed and what the
        // replica changed are apart, the buffer gets both. The typing is not saved.
        if let Some(both) = merge_apart(&sent.text, &merged, &now) {
            if let Err(e) = helia_sync_replace(ed, buffer, &both) {
                helia_fail(ed, e.message);
            }
        }
        if let Some(s) = helia_mut(ed).sync.buffers.get_mut(&buffer) {
            s.base = merged;
        }
    }
    ed.after_save(buffer);
    let name = helia_sync_name(&sent.path);
    ed.set_message(format!("helia sync: saved {name} through the replica"));
    if again {
        let _ = helia_sync_save(ed, buffer);
    }
}

/// Take a change the replica wrote to `buffer`'s file (`helia-sync--check-buffer`).
pub(crate) fn helia_sync_disk(ed: &mut Ed, buffer: BufferId, disk: String) {
    let Some(synced) = helia_ref(ed).sync.buffers.get(&buffer) else {
        return;
    };
    if synced.sent.is_some() || disk == synced.base {
        return;
    }
    let base = synced.base.clone();
    let name = helia_sync_name(&synced.path);
    let now = ed
        .buffer(buffer)
        .map(edom_api::Buffer::text)
        .unwrap_or_default();
    if now == disk {
        helia_sync_settle(ed, buffer, disk);
        return;
    }
    if now == base {
        if let Err(e) = helia_sync_replace(ed, buffer, &disk) {
            helia_fail(ed, e.message);
        }
        helia_sync_settle(ed, buffer, disk);
        return;
    }
    // Unsaved edits: the other device's change goes beside them when the two are apart,
    // and the buffer stays modified; saving sends both. Where they overlap the buffer
    // keeps the edits, and the replica merges them with the change at the save.
    match merge_apart(&base, &disk, &now) {
        Some(both) => {
            if let Err(e) = helia_sync_replace(ed, buffer, &both) {
                helia_fail(ed, e.message);
                return;
            }
            if let Some(s) = helia_mut(ed).sync.buffers.get_mut(&buffer) {
                s.base = disk;
            }
            ed.set_message(format!(
                "helia sync: {name} changed on another device; merged beside your unsaved \
                 edits"
            ));
        }
        None => ed.set_message(format!(
            "helia sync: {name} changed on another device where you have unsaved edits; \
             saving merges the two"
        )),
    }
}

/// Whether a save is out to a replica: quitting waits for it.
pub(crate) fn helia_sync_saving(ed: &Ed) -> bool {
    helia_ref(ed).sync.out > 0
}

/// What the core's watcher found of a synced buffer's file, on the editor's thread
/// (`file-changed-on-disk-functions`): what it holds now, or nothing when it is gone.
pub(crate) fn helia_sync_file_changed(ed: &mut Ed, buffer: BufferId, text: Option<&str>) {
    match text {
        Some(text) => helia_sync_disk(ed, buffer, text.to_owned()),
        None => {
            if let Some(name) = helia_ref(ed)
                .sync
                .buffers
                .get(&buffer)
                .and_then(|s| s.path.file_name())
                .map(|n| n.to_string_lossy().into_owned())
            {
                ed.set_message(format!(
                    "helia sync: {name} was removed or moved on another device"
                ));
                helia_sync_disable(ed, buffer);
            }
        }
    }
}

pub(crate) fn install(ed: &mut Ed) {
    ed.define_command(
        Command::new(
            "helia-sync-push",
            Effect::External,
            "Save the buffer through the replica of its synced tree now and show the merged \
             result, as saving does.",
            here!(),
        )
        .run(|ed, inv| helia_sync_save(ed, inv.buffer)),
    );
    ed.define_mode(
        Mode::new(
            "helia-sync-mode",
            "Save this file through the replica of its synced tree and take the other devices' \
             changes as they come, or stop.",
            here!(),
        )
        .buffer_state(
            |ed, buffer| ed.helia_sync_mode(buffer),
            |ed, buffer, on| {
                if !on {
                    helia_sync_disable(ed, buffer);
                    return Ok(());
                }
                if ed.helia_sync_mode(buffer) {
                    return Ok(());
                }
                let path = ed
                    .buffer_file(buffer)
                    .map(Path::to_owned)
                    .ok_or_else(|| helia_error("helia sync: not in a synced tree"))?;
                let root = helia_sync_root(ed, &path)
                    .ok_or_else(|| helia_error("helia sync: not in a synced tree"))?;
                // The tree names the socket the buffer goes to: only a tree the owner
                // trusts, from a key or Lisp as from a visit (R75, F-19).
                if !ed.trusted_or_ask(&root, crate::HELIA_TRUST_REASON) {
                    return Err(ed.untrusted_error(&root, "helia sync"));
                }
                helia_sync_enable(ed, buffer, root, path)
            },
        )
        .effect(Effect::External)
        .message(|_, _, on| format!("helia sync: {}", if on { "on" } else { "off" })),
    )
    .expect("helia-sync-mode is a mode");
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/helia#R24
    #[test]
    fn only_what_differs_is_replaced() {
        assert_eq!(common_ends("abcdef", "abXdef"), (2, 3));
        assert_eq!(common_ends("aaa", "aaaa"), (3, 0));
        assert_eq!(common_ends("", "x"), (0, 0));
        assert_eq!(common_ends("héllo", "héllo!"), (5, 0));
    }

    // spec: packages/helia#R24
    #[test]
    fn typing_and_a_merge_apart_are_both_kept() {
        let sent = "one\ntwo\nthree\n";
        assert_eq!(
            merge_apart(sent, "one\ntwo\nTHREE\n", "one!\ntwo\nthree\n").as_deref(),
            Some("one!\ntwo\nTHREE\n")
        );
        assert_eq!(
            merge_apart(sent, "ONE\ntwo\nthree\n", "one\ntwo\nthree\nfour\n").as_deref(),
            Some("ONE\ntwo\nthree\nfour\n")
        );
        assert_eq!(
            merge_apart(sent, "one\nTWO\nthree\n", "one\ntwX\nthree\n"),
            None
        );
    }
}
