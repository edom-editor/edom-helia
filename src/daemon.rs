//! Starting `helia daemon` in a project where none answers: every question about a
//! project is the daemon's (HEL-0024), so a call made where no daemon listens starts one,
//! waits for its socket, and is sent then.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use edom_api::compile::{Compile, Streams};
use edom_api::process::{Principal, ProcessCommand};
use edom_api::Ed;

use crate::{helia_call, helia_mut, helia_ref, Call, Helia};

/// How long a daemon edom started may take before its socket answers and its first
/// answers come (its first build of the notes).
pub const HELIA_DAEMON_START: Duration = Duration::from_secs(120);
/// The output of a daemon edom started is kept, at most this many characters.
const DAEMON_OUTPUT: usize = 1 << 20;

/// A daemon edom started, while it runs.
pub(crate) struct Started {
    root: PathBuf,
    since: Instant,
}

/// The buffer a daemon edom started in `root` writes to (not shown; `C-x b` finds it).
pub(crate) fn daemon_buffer(root: &Path) -> String {
    format!("*helia daemon {}*", root.display())
}

/// Send `call` once a daemon answers at `socket`: start `helia daemon` in its project
/// unless edom started one there that still runs. The project is trusted (the caller
/// checked).
pub(crate) fn helia_daemon_wait(ed: &mut Ed, socket: &Path, call: Call) {
    if !helia_ref(ed).daemons.contains_key(socket) {
        let root = call.root.clone();
        let program = ed.helia_executable();
        let command = ProcessCommand::new(program.clone())
            .args(vec![
                "daemon".to_owned(),
                "--socket".to_owned(),
                socket.display().to_string(),
            ])
            .dir(&root)
            .runs_code_from(&root);
        let mut run = Compile::new(daemon_buffer(&root), command, Principal::Core(crate::NAME));
        run.streams = Streams::Merged;
        run.cap = DAEMON_OUTPUT;
        run.show = false;
        let at = socket.to_owned();
        let started = ed.compilation_start(
            run,
            |_| (),
            move |ed, end, ()| {
                daemon_ended(ed, &at, end.code);
            },
        );
        if let Err(error) = started {
            let absent = ed
                .processes()
                .installed(&ProcessCommand::new(program.clone()))
                == Some(false);
            let message = if absent {
                format!(
                    "helia: no `{program}' program found on edom's PATH, and no daemon \
                     answers (start `helia daemon' in the notes, or put helia on PATH)"
                )
            } else {
                format!(
                    "helia: no daemon answers in {}, and `{program} daemon' could not start: {}",
                    ed.abbreviate_path(&root),
                    error.message
                )
            };
            ed.run_soon(move |ed| (call.then)(ed, Err(message)));
            return;
        }
        ed.set_message(format!(
            "helia: starting helia daemon in {}...",
            ed.abbreviate_path(&root)
        ));
        helia_mut(ed).daemons.insert(
            socket.to_owned(),
            Started {
                root,
                since: Instant::now(),
            },
        );
    }
    helia_mut(ed)
        .starting
        .entry(socket.to_owned())
        .or_default()
        .push(call);
}

/// The daemon edom started at `socket` ended: the calls waiting for it fail.
fn daemon_ended(ed: &mut Ed, socket: &Path, code: Option<i32>) {
    let Some(started) = helia_mut(ed).daemons.remove(socket) else {
        return;
    };
    let calls = helia_mut(ed).starting.remove(socket).unwrap_or_default();
    let status = code.map_or_else(|| "killed".to_owned(), |c| c.to_string());
    let message = format!(
        "helia: helia daemon ended ({status}) before it answered; see {}",
        daemon_buffer(&started.root)
    );
    for call in calls {
        (call.then)(ed, Err(message.clone()));
    }
}

/// Send the waiting calls whose daemon's socket is there now (one that does not answer
/// yet sends them back here); fail those that waited too long. From
/// [`crate::helia_poll`]: whether anything happened.
pub(crate) fn helia_daemon_poll(ed: &mut Ed) -> bool {
    if helia_ref(ed).starting.is_empty() {
        return false;
    }
    let sockets: Vec<PathBuf> = helia_ref(ed).starting.keys().cloned().collect();
    let mut changed = false;
    for socket in sockets {
        let there = ed.files().metadata(&socket).is_ok();
        let late = helia_ref(ed)
            .daemons
            .get(&socket)
            .is_none_or(|d| d.since.elapsed() > HELIA_DAEMON_START);
        if !there && !late {
            continue;
        }
        let calls = helia_mut(ed).starting.remove(&socket).unwrap_or_default();
        changed = true;
        if !late {
            for call in calls {
                helia_call(ed, &call.root, &call.method, call.params, call.then);
            }
            continue;
        }
        let shown = helia_ref(ed)
            .daemons
            .get(&socket)
            .map_or_else(String::new, |d| format!("; see {}", daemon_buffer(&d.root)));
        let message = format!(
            "helia: helia daemon did not answer within {} s{shown}",
            HELIA_DAEMON_START.as_secs()
        );
        for call in calls {
            (call.then)(ed, Err(message.clone()));
        }
    }
    changed
}

/// When a daemon edom started at `socket` may take long to answer (its first build):
/// the time it has left of [`HELIA_DAEMON_START`].
pub(crate) fn helia_daemon_patience(ed: &Ed, socket: &Path) -> Option<Duration> {
    let d = helia_ref(ed).daemons.get(socket)?;
    HELIA_DAEMON_START.checked_sub(d.since.elapsed())
}

/// The daemons edom started in projects no longer trusted stop (R90).
pub(crate) fn helia_daemons_untrusted(ed: &mut Ed) {
    let roots: Vec<PathBuf> = helia_ref(ed)
        .daemons
        .values()
        .map(|d| d.root.clone())
        .collect();
    for root in roots {
        if !ed.is_trusted(&root) {
            ed.compilation_kill(&daemon_buffer(&root));
        }
    }
}
