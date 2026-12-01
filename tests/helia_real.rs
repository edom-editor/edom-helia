//! helia support against the real helia (HEL-0024): header edits through the daemon's
//! `meta.edit`, lists through `entries.list` with fields, going to a definition and
//! formatting through `helia lsp` (the lsp package), and `helia daemon` started where none
//! answers. Each test makes its notes in a temporary directory and runs its own daemon
//! (or has edom start one) on that project's socket; no real notes are touched.

use std::path::Path;
use std::time::{Duration, Instant};

use edom_api::host::Host;
use edom_core::Editor;
use edom_helia::prelude::*;
use edom_lsp::Lsp;
use edom_test_support::{keys, type_str};

use crate::helia::{answer, candidates, goto, prompt, ran, settle, wait_for};
use crate::real::{helia, Daemon, Notes};

const MONOID: &str = "#import \"@base/definition\": definition\n#show: definition\n\
#helia.meta(title: [Monoid], tags: (\"algebra\",))\n\nA monoid <unit-law> with @me-2.\n\n\
#let unit = 1\nUse #unit here.\n";
const TODO: &str = "#import \"@base/todo\": todo\n#show: todo\n\
#helia.meta(title: [Write proof], status: \"pending\")\n";

/// Notes with a definition (`me-1`) and two todos (`me-2`, `me-4`).
fn notes(name: &str) -> Notes {
    let notes = Notes::new(name);
    notes.write("entries/me-1.hel", MONOID);
    notes.write("entries/me-2.hel", TODO);
    notes.write(
        "entries/me-4.hel",
        &TODO
            .replace("Write proof", "Older")
            .replace("pending", "in-progress"),
    );
    notes
}

fn text(ed: &Editor, buffer: edom_protocol::BufferId) -> String {
    ed.buffer(buffer).unwrap().text()
}

// ----- the header, through meta.edit ------------------------------------------------------

// spec: packages/helia#R13, packages/helia#R54
#[test]
fn add_tag_appends_to_the_header_in_the_buffer_keeping_the_others() {
    let Some(helia) = helia() else { return };
    let notes = notes("tag");
    // An unlisted entry (agent-authored) with a header over several lines, as the owner
    // writes them: the tags it has are kept.
    let path = notes.write(
        "entries/me-3.hel",
        "#helia.meta(title: [Ring Theory], \n  visibility: \"private\",\n  \
         tags : (\"agent-authored\", \"rings\"),\n  date: \"2026-11-17\")\n\nText.\n",
    );
    let _daemon = Daemon::start(&helia, &notes, &[]);
    let mut ed = notes.editor(&helia);
    let buffer = ed.open_file(&path).unwrap();
    // Unsaved text survives the edit.
    keys(&mut ed, "G o");
    type_str(&mut ed, "More.");
    keys(&mut ed, "ESC");
    assert_eq!(keys(&mut ed, "SPC r h"), ran("helia-notes-add-tag"));
    // The prompt opens at once; the tags arrive in the background, every entry's.
    assert_eq!(prompt(&ed), "Tag (loading): ");
    settle(&mut ed);
    assert_eq!(candidates(&ed), ["agent-authored", "algebra", "rings"]);
    answer(&mut ed, "category-theory");
    settle(&mut ed);
    let after = text(&ed, buffer);
    assert!(
        after.contains("  tags : (\"agent-authored\", \"rings\", \"category-theory\"),\n"),
        "{after}"
    );
    assert!(
        after.contains("Text.\n") && after.contains("More."),
        "{after}"
    );
    assert_eq!(ed.message(), Some("helia: tagged category-theory"));
    // The file is not written: the buffer is.
    assert!(!std::fs::read_to_string(&path)
        .unwrap()
        .contains("category-theory"));
    // One undo takes it back.
    keys(&mut ed, "u");
    assert!(text(&ed, buffer).contains("tags : (\"agent-authored\", \"rings\"),"));
    assert!(text(&ed, buffer).contains("More."));
    // A tag the entry has is said, and nothing changes; the tags are kept now.
    ed.save_buffer(buffer).unwrap();
    keys(&mut ed, "SPC r h");
    assert_eq!(prompt(&ed), "Tag: ");
    answer(&mut ed, "rings");
    settle(&mut ed);
    assert_eq!(ed.message(), Some("helia: already tagged rings"));
    assert!(!ed.buffer(buffer).unwrap().is_modified());
}

// spec: packages/helia#R13, packages/helia#R56
#[test]
fn add_tag_adds_the_field_to_a_header_without_tags_and_works_from_a_list_row() {
    let Some(helia) = helia() else { return };
    let notes = notes("tag2");
    let _daemon = Daemon::start(&helia, &notes, &[]);
    let mut ed = notes.editor(&helia);
    let buffer = ed.open_file(notes.root.join("entries/me-2.hel")).unwrap();
    keys(&mut ed, "SPC r h");
    settle(&mut ed);
    answer(&mut ed, "urgent");
    settle(&mut ed);
    assert_eq!(
        text(&ed, buffer),
        "#import \"@base/todo\": todo\n#show: todo\n#helia.meta(title: [Write proof], \
         status: \"pending\", tags: (\"urgent\",))\n"
    );
    ed.remove_buffer(buffer).unwrap();
    // From the agenda's row of me-4: its file is edited and saved, and closed again.
    keys(&mut ed, "SPC r a");
    settle(&mut ed);
    goto(&mut ed, "Older");
    keys(&mut ed, "SPC r h");
    settle(&mut ed);
    answer(&mut ed, "algebra");
    settle(&mut ed);
    let path = notes.root.join("entries/me-4.hel");
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert!(on_disk.contains("tags: (\"algebra\",)"), "{on_disk}");
    assert!(ed.find_file_buffer(&path).is_none());
    assert!(
        ed.message()
            .unwrap_or_default()
            .starts_with("helia: tagged algebra"),
        "{:?}",
        ed.message()
    );
}

// spec: packages/helia#R53, packages/helia#R56
#[test]
fn a_failed_header_edit_from_a_list_row_closes_the_buffer_it_opened() {
    let Some(helia) = helia() else { return };
    let notes = notes("tag3");
    // A todo without a header.
    let text = "#import \"@base/todo\": todo\n#show: todo\nNo header here.\n";
    let path = notes.write("entries/me-4.hel", text);
    let _daemon = Daemon::start(&helia, &notes, &[]);
    let mut ed = notes.editor(&helia);
    keys(&mut ed, "SPC r a");
    settle(&mut ed);
    goto(&mut ed, "me-4");
    keys(&mut ed, "SPC r h");
    settle(&mut ed);
    answer(&mut ed, "algebra");
    settle(&mut ed);
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(said.contains("has no #helia.meta"), "{said}");
    assert!(ed.find_file_buffer(&path).is_none());
    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
}

// spec: packages/helia#R13, packages/helia#R55
#[test]
fn visibility_is_picked_or_set_by_key_as_one_undo_step() {
    let Some(helia) = helia() else { return };
    let notes = notes("vis");
    let path = notes.write(
        "entries/me-5.hel",
        "#helia.meta(\n  title: [A],\n  visibility: \"shared\",\n)\n\nText.\n",
    );
    let _daemon = Daemon::start(&helia, &notes, &[]);
    let mut ed = notes.editor(&helia);
    let buffer = ed.open_file(&path).unwrap();
    assert_eq!(
        keys(&mut ed, "SPC r v v"),
        ran("helia-notes-set-visibility")
    );
    settle(&mut ed);
    assert_eq!(prompt(&ed), "Visibility: ");
    // The current level first, marked; then the others in helia's order.
    assert_eq!(
        candidates(&ed),
        ["shared", "public", "collab", "private", "agent"]
    );
    assert_eq!(
        ed.minibuffer().unwrap().candidates()[0]
            .annotation
            .as_deref(),
        Some("current")
    );
    answer(&mut ed, "collab");
    settle(&mut ed);
    let after = text(&ed, buffer);
    assert!(after.contains("  visibility: \"collab\",\n"), "{after}");
    assert_eq!(
        keys(&mut ed, "SPC r v P"),
        ran("helia-notes-visibility-private")
    );
    settle(&mut ed);
    assert!(text(&ed, buffer).contains("visibility: \"private\""));
    keys(&mut ed, "u");
    assert!(text(&ed, buffer).contains("visibility: \"collab\""));
    // A header without the field gets it.
    let path = notes.write("entries/me-6.hel", "#helia.meta(title: [B])\n");
    let other = ed.open_file(&path).unwrap();
    keys(&mut ed, "SPC r v a");
    settle(&mut ed);
    assert_eq!(
        text(&ed, other),
        "#helia.meta(title: [B], visibility: \"agent\")\n"
    );
    keys(&mut ed, "SPC r v a");
    settle(&mut ed);
    assert_eq!(ed.message(), Some("helia: visibility is agent already"));
}

// ----- the lists, through entries.list with fields ------------------------------------------

// spec: packages/helia#R18, packages/helia#R67
#[test]
fn the_agenda_is_one_entries_list_with_status_due_and_priority() {
    let Some(helia) = helia() else { return };
    let notes = notes("agenda");
    notes.write(
        "entries/me-7.hel",
        "#import \"@base/todo\": todo\n#show: todo\n#helia.meta(title: [Due soon], \
         status: \"pending\", due: \"2026-12-01\", priority: \"high\")\n",
    );
    let _daemon = Daemon::start(&helia, &notes, &[]);
    let mut ed = notes.editor(&helia);
    keys(&mut ed, "SPC r a");
    settle(&mut ed);
    let shown = ed.text();
    let line = shown.lines().find(|l| l.contains("Due soon")).unwrap();
    assert!(line.contains("2026-12-01"), "{shown}");
    assert!(line.contains("pending") && line.contains("high"), "{shown}");
    let older = shown.lines().find(|l| l.contains("Older")).unwrap();
    assert!(older.contains("in-progress"), "{shown}");
    // The definition is no todo.
    assert!(!shown.contains("Monoid"), "{shown}");
}

// ----- helia lsp: definitions and formatting -------------------------------------------------

/// An editor visiting `rel` of `notes`, its `helia lsp` ready. `global-lsp-mode` stays
/// off, as in the owner's session: the package starts `helia lsp` for its entries itself.
fn with_lsp(notes: &Notes, helia: &Path, rel: &str) -> (Editor, edom_protocol::BufferId) {
    let mut ed = notes.editor(helia);
    assert!(!ed.api().lsp_enabled());
    let buffer = ed.open_file(notes.root.join(rel)).unwrap();
    wait_for(&mut ed, "helia lsp to start", |ed| {
        ed.view().lsp_ready(buffer)
    });
    (ed, buffer)
}

fn visiting(ed: &Editor) -> String {
    ed.buffer_file(ed.current_buffer())
        .map(|p| p.display().to_string())
        .unwrap_or_default()
}

// spec: packages/helia#R17, packages/helia#R103
#[test]
fn go_to_definition_is_helia_lsps() {
    let Some(helia) = helia() else { return };
    let notes = notes("xref");
    let (mut ed, monoid) = with_lsp(&notes, &helia, "entries/me-1.hel");
    // An @id: that entry.
    goto(&mut ed, "@me-2");
    assert_eq!(keys(&mut ed, "g d"), ran("helia-goto-definition"));
    wait_for(&mut ed, "me-2", |ed| {
        visiting(ed).ends_with("entries/me-2.hel")
    });
    // A name: its #let.
    ed.switch_to_buffer(monoid).unwrap();
    goto(&mut ed, "unit here");
    keys(&mut ed, "M-.");
    wait_for(&mut ed, "the #let", |ed| {
        crate::helia::line_at_point(ed).starts_with("#let unit")
    });
    // An @base entry, which has no file in the notes: its file in helia's base library.
    goto(&mut ed, "@base/definition");
    keys(&mut ed, "l l");
    keys(&mut ed, "g d");
    // (Visiting it may ask whether to trust the base library's tree for its own server.)
    let base = |ed: &Editor| {
        ed.buffers()
            .into_iter()
            .filter_map(|b| ed.buffer_file(b).map(Path::to_owned))
            .find(|p| p.ends_with("entries/definition.hel"))
    };
    wait_for(&mut ed, "@base/definition", |ed| base(ed).is_some());
    assert!(!base(&ed).unwrap().starts_with(&notes.root));
}

// spec: packages/helia#R15, packages/helia#R103
#[test]
fn format_buffer_is_helia_lsps_formatting_in_one_step() {
    let Some(helia) = helia() else { return };
    let notes = notes("format");
    let messy = "#import \"@base/definition\": definition\n#show: definition\n\
        #helia.meta(title: [Messy], tags: (\"a\",), date: \"2026-11-17\")\n\nSome text.\n";
    notes.write("entries/me-7.hel", messy);
    // What `helia fmt' makes of it.
    let fmt = std::process::Command::new(&helia)
        .args(["fmt", "--stdin"])
        .current_dir(&notes.root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child.stdin.take().unwrap().write_all(messy.as_bytes())?;
            child.wait_with_output()
        })
        .unwrap();
    let tidy = String::from_utf8(fmt.stdout).unwrap();
    assert!(tidy.contains("#helia.meta(\n  title: [Messy],\n"), "{tidy}");
    let (mut ed, buffer) = with_lsp(&notes, &helia, "entries/me-7.hel");
    goto(&mut ed, "Some text");
    assert_eq!(keys(&mut ed, "SPC r ="), ran("helia-format-buffer"));
    wait_for(&mut ed, "the formatting", |ed| text(ed, buffer) != messy);
    assert_eq!(text(&ed, buffer), tidy);
    // Point is on the same text.
    assert!(crate::helia::line_at_point(&ed).starts_with("Some text"));
    // One undo takes it back.
    keys(&mut ed, "u");
    assert_eq!(text(&ed, buffer), messy);
}

// spec: packages/helia#R15, packages/helia#R17, packages/helia#R103
#[test]
fn without_a_language_server_formatting_and_definitions_say_why() {
    let Some(helia) = helia() else { return };
    let notes = notes("formatoff");
    let mut ed = notes.editor(&helia);
    // A buffer that visits no entry: no `helia lsp` serves it.
    let scratch = ed.create_buffer("scratch");
    ed.switch_to_buffer(scratch).unwrap();
    ed.run_command("helia-format-buffer", None);
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("no language server serves this buffer"),
        "{said}"
    );
    ed.run_command("helia-goto-definition", None);
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("no language server serves this buffer"),
        "{said}"
    );
    // The other languages are not served with the mode off.
    assert!(!ed.api().lsp_attached(scratch));
}

// ----- a daemon started where none answers ---------------------------------------------------

/// Stop the daemon edom started in `notes`, and wait until it has ended.
fn stop_started_daemon(ed: &mut Editor, notes: &Notes) {
    let name = format!("*helia daemon {}*", notes.root.display());
    ed.compilation_kill(&name);
    let started = Instant::now();
    while ed.compilation_running(&name) {
        ed.poll_background();
        assert!(started.elapsed() < Duration::from_secs(30));
        std::thread::sleep(Duration::from_millis(10));
    }
}

// spec: packages/helia#R4, packages/helia#R37, packages/helia#R102
#[test]
fn without_a_daemon_one_is_started_and_answers() {
    let Some(helia) = helia() else { return };
    let notes = notes("start");
    let mut ed = notes.editor(&helia);
    assert!(std::fs::metadata(notes.socket()).is_err());
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    let found = candidates(&ed);
    assert!(
        found.contains(&"Monoid  me-1  definition  :algebra".to_owned()),
        "{found:?} {:?}",
        ed.message()
    );
    // It runs in the notes, its output in a buffer of its own.
    let name = format!("*helia daemon {}*", notes.root.display());
    assert!(ed.compilation_running(&name));
    keys(&mut ed, "C-g");
    // The next calls go to it.
    keys(&mut ed, "SPC r a");
    settle(&mut ed);
    assert!(ed.text().contains("Write proof"), "{}", ed.text());
    goto(&mut ed, "Write proof");
    keys(&mut ed, "RET");
    settle(&mut ed);
    assert!(ed.view().is_helia_view(ed.current_buffer()));
    assert!(ed.text().contains("Write proof"), "{}", ed.text());
    stop_started_daemon(&mut ed, &notes);
}

// spec: packages/helia#R6, packages/helia#R102
#[test]
fn a_daemon_that_cannot_start_says_why() {
    let notes = notes("nostart");
    let mut ed = notes.editor(Path::new("/usr/bin/false"));
    keys(&mut ed, "SPC r f");
    settle(&mut ed);
    let said = ed.message().unwrap_or_default().to_owned();
    assert!(
        said.contains("helia daemon ended (1) before it answered"),
        "{said}"
    );
    assert!(said.contains("*helia daemon"), "{said}");
}

// spec: packages/helia#R34, packages/helia#R102
#[test]
fn no_daemon_is_started_in_an_untrusted_project() {
    let Some(helia) = helia() else { return };
    let notes = notes("untrusted");
    let mut ed = notes.editor(&helia);
    ed.untrust_directory(&notes.root).unwrap();
    ed.api().helia_prefetch();
    settle(&mut ed);
    let name = format!("*helia daemon {}*", notes.root.display());
    assert!(!ed.compilation_running(&name));
    assert!(std::fs::metadata(notes.socket()).is_err());
}
