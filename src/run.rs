//! `helia serve`, `helia build` and the project's `sync.sh`, each run through the process
//! choke point with what it prints going to a read-only buffer of its own (`*helia serve*`,
//! `*helia build*`, `*helia-sync*`), as helia-notes.el runs them with `start-process` and
//! `compile`: the core's process buffers ([`Ed::compilation_start`]) read and keep the
//! output; this module says how each run ended.

use crate::prelude::*;
use crate::{helia_fail, helia_job, helia_mut, helia_project, helia_ref};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use edom_protocol::{BufferId, Effect, WireError};

use super::helia_error;
use edom_api::compile::{Compile, Streams};
use edom_api::here;
use edom_api::process::{Principal, ProcessCommand};
use edom_api::Command;
use edom_api::Ed;

/// What runs: `helia serve`, `helia build` or `sync.sh`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Job {
    Serve,
    Build,
    Sync,
}

impl Job {
    fn buffer_name(self) -> &'static str {
        match self {
            Job::Serve => "*helia serve*",
            Job::Build => "*helia build*",
            Job::Sync => "*helia-sync*",
        }
    }
}

struct Running {
    /// The project it runs in.
    root: PathBuf,
    /// Start it again once it has ended (`helia-notes-serve-restart`).
    restart: bool,
}

#[derive(Default)]
pub(crate) struct RunState {
    running: HashMap<Job, Running>,
    /// Waits for `helia serve` to answer, told when it ends (HEL-0020).
    serve_waits: Vec<Arc<AtomicBool>>,
    /// How long a wait for `helia serve` lasts before it gives up.
    serve_wait: Option<Duration>,
}

/// How long `helia-notes-preview-browser` waits for a server it started (HEL-0020).
pub const HELIA_SERVE_WAIT: Duration = Duration::from_secs(30);
/// A program buffer keeps at most its last this many characters (spec R71): `helia serve`
/// runs for hours.
pub const HELIA_RUN_BUFFER_LIMIT: usize = 4 * 1024 * 1024;
/// How often the server is tried while it starts.
const SERVE_POLL: Duration = Duration::from_millis(200);

/// Whether `helia serve` answers at `url`: any HTTP answer, even an error status.
fn serve_answers(net: &edom_api::net::NetAccess, url: &url::Url) -> bool {
    use edom_api::net::{NetErrorKind, NetPrincipal, Request};
    let request = Request {
        url: url.clone(),
        max_len: 1 << 20,
        timeout: Duration::from_secs(1),
    };
    let principal = NetPrincipal::CoreOrigin {
        what: "helia serve",
        origin: url.clone(),
    };
    match net.fetch_as(&request, &principal.into()) {
        Ok(_) => true,
        Err(e) => matches!(e.kind, NetErrorKind::Status(_)),
    }
}

// The runs stop with the package: their jobs are cancelled (spec/packages/model.md#R30).
impl RunState {
    /// The projects the runs are in.
    pub(crate) fn roots(&self) -> Vec<PathBuf> {
        self.running.values().map(|r| r.root.clone()).collect()
    }

    /// The runs in `root` (trust withdrawn, R90), not to be started again: the names of
    /// their buffers, to be killed.
    pub(crate) fn stop_in(&mut self, root: &Path) -> Vec<&'static str> {
        let mut stopped = Vec::new();
        for (job, running) in &mut self.running {
            if running.root == root {
                running.restart = false;
                stopped.push(job.buffer_name());
            }
        }
        stopped
    }
}

/// Methods of this module on the editor (the package's interface).
pub trait HeliaRun {
    fn helia_serving(&self) -> bool;
    fn set_helia_serve_wait(&mut self, wait: Duration);
    fn helia_job_running(&self) -> Option<(&'static str, &std::path::Path)>;
}

impl HeliaRun for Ed<'_> {
    /// Whether `helia serve` started from here runs.
    fn helia_serving(&self) -> bool {
        helia_ref(self).run.running.contains_key(&Job::Serve)
    }

    /// How long a wait for a starting `helia serve` lasts ([`HELIA_SERVE_WAIT`]).
    fn set_helia_serve_wait(&mut self, wait: Duration) {
        helia_mut(self).run.serve_wait = Some(wait);
    }

    /// The `helia build` or `sync.sh` started from here that runs now, for the mode lines
    /// of the project's buffers: what it does (`building`, `syncing`) and the project.
    fn helia_job_running(&self) -> Option<(&'static str, &std::path::Path)> {
        [(Job::Build, "building"), (Job::Sync, "syncing")]
            .into_iter()
            .find_map(|(job, what)| {
                let running = helia_ref(self).run.running.get(&job)?;
                Some((what, running.root.as_path()))
            })
    }
}

/// Start `command` as `job`, its output going to the job's buffer.
pub(crate) fn helia_run(
    ed: &mut Ed,
    job: Job,
    root: &Path,
    command: &ProcessCommand,
) -> Result<BufferId, WireError> {
    // `helia serve` and `helia build` run a project's code blocks and `sync.sh` is the
    // project's own script: not in a project the owner has not trusted (SEC-0005).
    let reason = match job {
        Job::Sync => "helia would run its sync.sh",
        Job::Serve | Job::Build => super::HELIA_TRUST_REASON,
    };
    if !ed.trusted_or_ask(root, reason) {
        return Err(ed.untrusted_error(root, "helia"));
    }
    let command = command.clone().runs_code_from(root);
    let program = command.program.clone();
    // Only the job's current run writes to its buffer, at most its last
    // HELIA_RUN_BUFFER_LIMIT characters (spec R70, R71).
    let mut run = Compile::new(job.buffer_name(), command, Principal::Core(crate::NAME));
    run.streams = Streams::Merged;
    run.cap = HELIA_RUN_BUFFER_LIMIT;
    ed.compilation_start(run, |_| (), move |ed, end, ()| run_ended(ed, job, end.code))
        .map_err(|e| helia_error(format!("helia: cannot run {program}: {}", e.message)))?;
    helia_mut(ed).run.running.insert(
        job,
        Running {
            root: root.to_owned(),
            restart: false,
        },
    );
    ed.compilation_show(job.buffer_name())
}

/// `helia-notes-serve-start`.
pub(crate) fn helia_serve_start(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    if ed.helia_serving() {
        ed.set_message("helia: already serving");
        return Ok(());
    }
    let root = helia_project(ed, buffer)?;
    helia_serve_start_in(ed, &root)
}

pub(crate) fn helia_serve_start_in(ed: &mut Ed, root: &Path) -> Result<(), WireError> {
    let port = ed.helia_serve_port();
    let mut args = vec!["serve".to_owned(), "--port".to_owned(), port.to_string()];
    // Pages may write the notes only when the owner said so (HEL-0023).
    if ed
        .setting::<bool>("edom-helia-serve-allow-edit")
        .unwrap_or(false)
    {
        args.push("--allow-edit".to_owned());
    }
    let command = ProcessCommand::new(ed.helia_executable())
        .args(args)
        .dir(root);
    helia_run(ed, Job::Serve, root, &command)?;
    ed.set_message(format!("helia: serving http://localhost:{port}/"));
    Ok(())
}

/// `helia-notes-serve-stop`.
pub(crate) fn helia_serve_stop(ed: &mut Ed) {
    if helia_ref(ed).run.running.contains_key(&Job::Serve) {
        ed.compilation_kill(Job::Serve.buffer_name());
        ed.set_message("helia: stopped serving");
    } else {
        ed.set_message("helia: not serving");
    }
}

/// Run `then` once `helia serve` answers on its port: at once when it does, else after
/// starting it (unless edom runs it already) and trying it in the background every
/// [`SERVE_POLL`]. Gives up, saying why, when it has not answered within the wait or
/// its process has ended.
pub(crate) fn helia_when_serving(
    ed: &mut Ed,
    root: &Path,
    then: impl FnOnce(&mut Ed) + Send + Sync + 'static,
) {
    let port = ed.helia_serve_port();
    let Ok(url) = url::Url::parse(&format!("http://127.0.0.1:{port}/")) else {
        return;
    };
    let net = ed.net().clone();
    let (probe_net, probe_url) = (net.clone(), url.clone());
    let root = root.to_owned();
    helia_job(
        ed,
        move || {
            Ok(serde_json::Value::Bool(serve_answers(
                &probe_net, &probe_url,
            )))
        },
        move |ed, reply| {
            if reply.ok().and_then(|v| v.as_bool()) == Some(true) {
                then(ed);
                return;
            }
            if !ed.helia_serving() {
                if let Err(e) = helia_serve_start_in(ed, &root) {
                    helia_fail(ed, e.message);
                    return;
                }
            }
            ed.set_message("helia: starting the notes server...");
            let gone = Arc::new(AtomicBool::new(false));
            helia_mut(ed).run.serve_waits.push(gone.clone());
            let wait = helia_ref(ed).run.serve_wait.unwrap_or(HELIA_SERVE_WAIT);
            helia_job(
                ed,
                move || {
                    let started = Instant::now();
                    loop {
                        if serve_answers(&net, &url) {
                            return Ok(serde_json::Value::Null);
                        }
                        if gone.load(Ordering::SeqCst) {
                            return Err("helia: the notes server exited before it was \
                                        ready (see *helia serve*)"
                                .to_owned());
                        }
                        if started.elapsed() >= wait {
                            return Err(format!(
                                "helia: the notes server did not answer within {} s \
                                 (see *helia serve*)",
                                wait.as_secs_f64()
                            ));
                        }
                        std::thread::sleep(SERVE_POLL);
                    }
                },
                move |ed, reply| match reply {
                    Ok(_) => then(ed),
                    Err(message) => ed.set_message(message),
                },
            );
        },
    );
}

/// `helia-notes-build`: `helia build` once, its output in `*helia build*`.
pub(crate) fn helia_build(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    // A build that runs is stopped by the new one (R70).
    let command = ProcessCommand::new(ed.helia_executable())
        .arg("build")
        .dir(&root);
    let id = helia_run(ed, Job::Build, &root, &command)?;
    ed.switch_to_buffer(id)?;
    Ok(())
}

/// `helia-notes-sync`: the project's `sync.sh` (pull, commit, push).
pub(crate) fn helia_sync_script(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let script = root.join("sync.sh");
    let executable = ed.files().metadata(&script).is_ok_and(|m| {
        m.kind == edom_api::fs::FileKind::File && m.mode.is_none_or(|m| m & 0o111 != 0)
    });
    if !executable {
        return Err(helia_error(format!(
            "helia: no executable sync.sh in {}",
            root.display()
        )));
    }
    if helia_ref(ed).run.running.contains_key(&Job::Sync) {
        ed.set_message("helia: already syncing");
        return Ok(());
    }
    let command = ProcessCommand::new(script.to_string_lossy().into_owned()).dir(&root);
    helia_run(ed, Job::Sync, &root, &command)?;
    ed.set_message("helia: syncing...");
    Ok(())
}

/// `job`'s current run ended with `code`: say how, and start `helia serve` again when it
/// was restarted.
fn run_ended(ed: &mut Ed, job: Job, code: Option<i32>) {
    let Some(running) = helia_mut(ed).run.running.remove(&job) else {
        return;
    };
    if job == Job::Serve {
        for gone in std::mem::take(&mut helia_mut(ed).run.serve_waits) {
            gone.store(true, Ordering::SeqCst);
        }
    }
    let ok = code == Some(0);
    match job {
        Job::Sync => ed.set_message(if ok {
            "helia: sync done"
        } else {
            "helia: sync failed (see *helia-sync*)"
        }),
        Job::Build => ed.set_message(if ok {
            "helia: build finished"
        } else {
            "helia: build failed (see *helia build*)"
        }),
        Job::Serve if running.restart => {
            if let Err(e) = helia_serve_start_in(ed, &running.root) {
                helia_fail(ed, e.message);
            }
        }
        Job::Serve => {}
    }
}

pub(crate) fn install(ed: &mut Ed) {
    use Effect::External;
    ed.define_command(
        Command::new(
            "helia-notes-serve-start",
            External,
            "Start `helia serve' for the project (build, watch, live reload); what it prints goes \
             to *helia serve*.",
            here!(),
        )
        .run(|ed, inv| helia_serve_start(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-serve-stop",
            External,
            "Stop the `helia serve' started from here.",
            here!(),
        )
        .run(|ed, _| {
            helia_serve_stop(ed);
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-notes-serve-restart",
            External,
            "Restart `helia serve': stop it, and start it again once it has ended.",
            here!(),
        )
        .run(
            |ed, inv| match helia_mut(ed).run.running.get_mut(&Job::Serve) {
                Some(running) => {
                    running.restart = true;
                    ed.compilation_kill(Job::Serve.buffer_name());
                    Ok(())
                }
                None => helia_serve_start(ed, inv.buffer),
            },
        ),
    );
    ed.define_command(
        Command::new(
            "helia-notes-serve-status",
            Effect::Pure,
            "Say whether `helia serve' started from here is running.",
            here!(),
        )
        .run(|ed, _| {
            let port = ed.helia_serve_port();
            ed.set_message(if ed.helia_serving() {
                format!("helia: serving http://localhost:{port}/")
            } else {
                "helia: not serving from edom".to_owned()
            });
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-notes-build",
            External,
            "Build the project once, with what `helia build' prints in *helia build*.",
            here!(),
        )
        .run(|ed, inv| helia_build(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-sync",
            External,
            "Run the project's sync.sh (pull, commit, push); what it prints goes to *helia-sync*.",
            here!(),
        )
        .run(|ed, inv| helia_sync_script(ed, inv.buffer)),
    );
}
