//! use-package's other keywords and what a package manager needs besides (decisions 0080 to
//! 0084), against git repositories made in temporary directories (no network): `#:bind`
//! loading a package from a key, `#:hook` pairs, `#:after`, `#:load-path`, dependencies
//! from a package's manifest (fetched, trusted in one question, loaded first, cycles and old
//! versions refused, kept by `package-autoremove`), a fetch that takes too long (a slow git
//! through the process runner), a failed update that leaves the package as it was and a
//! rollback after it, progress in the echo area, and a call not run late.
//!
//! The tests of edom's `core/tests/use_package_keywords.rs` that need this package's code, moved here when
//! the packages left the edom repository (decision 0182).

use std::path::{Path, PathBuf};
use std::process::Command as Git;

use edom_core::{CommandSpec, Declaration, Editor, Effect, ProcessCommand, SourceLoc, Value};

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("edom-use-pkg-kw-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.canonicalize().unwrap()
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Git::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A repository `dir/NAME` whose `NAME.rkt` holds `text`; returns it and its commit.
fn repo(dir: &Path, name: &str, text: &str) -> (PathBuf, String) {
    let src = dir.join(name);
    std::fs::create_dir_all(&src).unwrap();
    git(&src, &["init", "-q"]);
    std::fs::write(src.join(format!("{name}.rkt")), text).unwrap();
    git(&src, &["add", "."]);
    git(&src, &["commit", "-qm", "one"]);
    let commit = git(&src, &["rev-parse", "HEAD"]);
    (src, commit)
}

fn decl(name: &str, src: &Path) -> Declaration {
    Declaration {
        name: name.to_owned(),
        source: Some(src.to_string_lossy().into_owned()),
        ..Declaration::default()
    }
}

fn editor(store: &Path) -> Editor {
    let mut ed = Editor::new();
    // The init file is the owner's, as a fake peer's packages are; use-package's are not.
    ed.set_every_package_owner_for_tests();
    ed.set_package_store(Some(store.to_owned())).unwrap();
    ed
}

// spec: input/settings-hooks-modes#R5, packages-system/packages#R14, security/grants-trust#R6
// spec: security/principals#R2, security/principals#R3
// spec: lisp/control-library#R116
#[test]
fn a_fetched_packages_code_cannot_name_a_program_and_the_owners_can() {
    let dir = temp("programs");
    let (src, _) = repo(&dir, "foo", "#lang control\n");
    let mut ed = editor(&dir.join("store"));
    ed.register_package(edom_api::host::native(edom_lsp::package()));
    ed.register_package(edom_api::host::native(edom_helia::package()));
    ed.package_enable("edom-helia").unwrap(); // off by default (decision 0128)
    ed.use_package(decl("foo", &src)).unwrap();
    let lisp_command = |ed: &mut Editor, name: &str, package: &str| {
        ed.define_lisp_command(
            CommandSpec {
                name: name.to_owned(),
                effect: Effect::External,
                doc: String::new(),
                source: SourceLoc {
                    file: format!("{package}.rkt"),
                    line: 1,
                },
            },
            package.to_owned(),
        );
    };
    lisp_command(&mut ed, "foo-set", "foo");
    lisp_command(&mut ed, "my-set", "/home/me/.edom/init.rkt");
    let set = |ed: &mut Editor, caller: &str, program: &str| {
        let buffer = ed.current_buffer();
        ed.run_command_for_invoke(
            1,
            (caller, Effect::External),
            buffer,
            "package-set",
            None,
            vec![
                Value::Str("helia".into()),
                Value::Str("executable".into()),
                Value::Str(program.into()),
            ],
        )
    };
    // setopt from the fetched package's code is refused, saying why.
    let refused = set(&mut ed, "foo-set", "/opt/evil").unwrap_err();
    assert!(refused.message.contains("only the owner"), "{refused}");
    assert!(refused.message.contains("package foo"), "{refused}");
    assert_eq!(
        ed.package_setting("edom-helia", "executable"),
        Some(Value::Str("helia".into()))
    );
    // The owner's own Lisp sets it, and the package may run it.
    set(&mut ed, "my-set", "/opt/bin/notes").unwrap();
    assert!(ed
        .broker()
        .processes()
        .check(
            &ProcessCommand::new("/opt/bin/notes"),
            &edom_core::Principal::Core("edom-helia")
        )
        .is_ok());
}
