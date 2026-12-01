//! Workspace trust (docs/design/decisions/security.md, SEC-0001 to SEC-0005): nothing that runs
//! code from a directory starts there until the owner has trusted it. A repository with a
//! `.git/config` whose `core.fsmonitor` writes a marker, an `.envrc` that writes one and a
//! "language server" that writes one is opened untrusted, and no marker appears; trusted,
//! all three do. Scripted programs (MemProcesses) check the questions, the answers and the
//! other features. Temporary directories only: the owner's trust file is never touched.
//!
//! The tests of edom's `core/tests/trust.rs` that need this package's code, moved here when
//! the packages left the edom repository (decision 0182).

use edom_example_config as example_config;

use edom_api::host::Host;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use edom_core::{Editor, FakePiped, FakeRun, KeyOutcome, KeySeq, MemFs, MemProcesses};
use edom_helia::prelude::*;
use edom_lsp::Lsp;

fn keys(ed: &mut Editor, seq: &str) -> KeyOutcome {
    let seq: KeySeq = seq.parse().unwrap();
    let mut last = KeyOutcome::Pending;
    for chord in seq.chords() {
        last = ed.handle_key(*chord);
    }
    last
}

fn type_str(ed: &mut Editor, text: &str) {
    for c in text.chars() {
        ed.handle_key(edom_core::KeyChord::char(c));
    }
}

fn answer(ed: &mut Editor, answer: &str) {
    assert!(ed.minibuffer().is_some(), "a prompt is open");
    type_str(ed, answer);
    keys(ed, "RET");
}

fn prompt(ed: &Editor) -> Option<String> {
    ed.minibuffer().map(|m| m.prompt().to_owned())
}

/// Poll for `time`, then say whether `done` held at some point.
fn wait_for(ed: &mut Editor, time: Duration, done: impl Fn(&Editor) -> bool) -> bool {
    let start = Instant::now();
    loop {
        ed.poll_background();
        if done(ed) {
            return true;
        }
        if start.elapsed() > time {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn scripted() -> (Editor, Arc<MemFs>, Arc<MemProcesses>) {
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    fs.set_current_dir("/home/me");
    fs.add_dir("/home/me/src/foo/.git");
    fs.add_file("/home/me/src/foo/Cargo.toml", "[package]\n");
    fs.add_file("/home/me/src/foo/src/main.rs", "fn main() {}\n");
    fs.add_file("/home/me/src/foo/src/lib.rs", "\n");
    fs.add_file("/home/me/src/foo/A.agda", "module A where\n");
    let processes = Arc::new(MemProcesses::new());
    processes.piped_program("rust-analyzer", |_| FakePiped::new(|_| Default::default()));
    processes.piped_program("agda", |_| FakePiped::new(|_| Default::default()));
    processes.program("git", |_| FakeRun::prints(""));
    let mut ed = example_config::editor_with(crate::packages());
    ed.set_file_system(fs.clone());
    ed.set_process_runner(processes.clone());
    ed.api().set_lsp(true);
    ed.set_evil(true);
    (ed, fs, processes)
}

fn started(processes: &MemProcesses, program: &str) -> usize {
    processes
        .spawned()
        .iter()
        .filter(|c| c.program == program)
        .count()
}

// spec: security/grants-trust#R28
// spec: packages/helia#R34
#[test]
fn helia_runs_nothing_in_an_untrusted_notes_tree() {
    let (mut ed, fs, processes) = scripted();
    fs.add_file("/home/me/notes/helia.toml", "[project]\n");
    fs.add_file("/home/me/notes/entries/a.hel", "= A\n");
    // `helia daemon`, started where none answers (HEL-0024).
    processes.piped_program("helia", |_| FakePiped::new(|_| Default::default()));
    // The notes commands are the helia package's (decision 0039).
    ed.register_package(edom_api::host::native(edom_helia::package()));
    ed.package_enable("edom-helia").unwrap(); // off by default (decision 0128)
    ed.api()
        .set_helia_default_root(Some(PathBuf::from("/home/me/notes")));
    keys(&mut ed, "SPC r f");
    // The call is refused, and the question follows.
    wait_for(&mut ed, Duration::from_millis(200), |_| false);
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(said.contains("~/notes is not trusted"), "{said}");
    let question = prompt(&ed).unwrap_or_default();
    assert!(
        question.starts_with("~/notes is not trusted: helia would build its notes"),
        "{question}"
    );
    assert_eq!(started(&processes, "helia"), 0);
    answer(&mut ed, "session");
    keys(&mut ed, "SPC r f");
    ed.poll_background();
    assert!(wait_for(&mut ed, Duration::from_secs(5), |_| started(
        &processes, "helia"
    ) > 0));
}
