//! Grants (P-16, SEC-0069): core features run only their own programs; a Lisp package runs
//! only what the owner allowed, asked in the minibuffer and answered only by a typed key;
//! what is allowed always is kept in a sealed file. And the owner's init file: a change is
//! reported once the seal is in (SEC-0072).
//!
//! The tests of edom's `core/tests/grants.rs` that need this package's code, moved here when
//! the packages left the edom repository (decision 0182).

use edom_api::host::Host;
use std::sync::Arc;

use edom_core::{Editor, FakePiped, MemFs, MemProcesses, Principal, ProcessCommand, Value};

fn files() -> Arc<MemFs> {
    let fs = Arc::new(MemFs::new());
    fs.set_home_dir("/home/me");
    fs.set_current_dir("/home/me");
    fs.add_dir("/home/me/edom");
    fs
}

fn editor(fs: &Arc<MemFs>) -> (Editor, Arc<MemProcesses>) {
    let mut ed = Editor::new();
    ed.set_file_system(fs.clone());
    let processes = Arc::new(MemProcesses::new());
    processes.piped_program("curl", |_| FakePiped::cat());
    ed.set_process_runner(processes.clone());
    (ed, processes)
}

// spec: packages-system/packages#R14, packages-system/packages#R15, security/grants-trust#R1
// spec: security/grants-trust#R6
#[test]
fn a_program_is_granted_by_the_owners_setting_and_never_by_a_package() {
    let (mut ed, _) = editor(&files());
    ed.register_package(edom_api::host::native(edom_lsp::package()));
    ed.register_package(edom_api::host::native(edom_helia::package()));
    ed.package_enable("edom-helia").unwrap(); // off by default (decision 0128)
    let curl = || ProcessCommand::new("/opt/bin/curl");
    assert!(ed
        .start_process(&curl(), &Principal::Core("edom-helia"))
        .is_err());
    // A package's code cannot name a program: what it would run is the owner's to say.
    let refused = ed
        .api()
        .set_setting("edom-helia-executable", Value::Str("/opt/bin/curl".into()))
        .unwrap_err();
    assert!(refused.message.contains("only the owner"), "{refused}");
    assert!(ed
        .start_process(&curl(), &Principal::Core("edom-helia"))
        .is_err());
    assert!(!ed
        .broker()
        .may_run(&Principal::Core("edom-helia"), "/opt/bin/curl"));
    // The owner's setting (an init file, M-x customize, the front end) grants it, to the
    // package and to those it lends it to (helia's server is the lsp package's to run).
    ed.package_set(
        "edom-helia",
        "executable",
        Value::Str("/opt/bin/curl".into()),
    )
    .unwrap();
    assert!(ed
        .broker()
        .may_run(&Principal::Core("edom-helia"), "/opt/bin/curl"));
    assert!(ed
        .broker()
        .may_run(&Principal::Core("edom-lsp"), "/opt/bin/curl"));
    // Another value takes the old one away; the manifest's programs stay.
    ed.package_set(
        "edom-helia",
        "executable",
        Value::Str("/opt/bin/other".into()),
    )
    .unwrap();
    assert!(!ed.broker().may_run(&Principal::Core("edom-helia"), "curl"));
    assert!(
        ed.broker().may_run(&Principal::Core("edom-helia"), "other")
            && ed.broker().may_run(&Principal::Core("edom-helia"), "helia")
    );
    // Disabled, the package lends nothing.
    ed.package_disable("edom-helia").unwrap();
    assert!(!ed.broker().may_run(&Principal::Core("edom-lsp"), "other"));
    assert!(ed
        .broker()
        .may_run(&Principal::Core("edom-lsp"), "rust-analyzer"));
}
