//! References' PDFs (docs/design/decisions/helia.md HEL-0013, HEL-0024): `helia-fetch-pdf`
//! through the real daemon's `ref.fetch_pdf`, every service it asks pointed at an HTTP
//! server in the test; a paywalled paper's page armed in the default profile and the PDF it
//! shows handed to the daemon; `helia-open-pdf`. Each test makes its notes in a temporary
//! directory and runs its own daemon on them; no request leaves the machine.

use edom_api::host::Host;
use std::path::{Path, PathBuf};

use edom_core::{Editor, PdfSource, WebCommand, WebDownload, WebEvent};

use edom_helia::prelude::*;

use crate::helia::settle;
use crate::real::{helia, Daemon, Http, Notes};

const PDF: &[u8] =
    b"%PDF-1.4\n1 0 obj << /Type /Catalog >> endobj\ntrailer << /Root 1 0 R >>\n%%EOF\n";

/// Notes with one reference, `id`, whose header has `fields`; a daemon on them that asks
/// `http` for everything; an editor visiting the reference, with a web host.
struct Refs {
    notes: Notes,
    http: Http,
    _daemon: Daemon,
    id: String,
}

impl Refs {
    fn new(name: &str, id: &str, fields: &str) -> Option<Refs> {
        Refs::with(name, id, fields, &[])
    }

    /// [`Refs::new`] with more files, `(path, text)`, written before the daemon starts.
    fn with(name: &str, id: &str, fields: &str, more: &[(&str, &str)]) -> Option<Refs> {
        let helia = helia()?;
        let notes = Notes::new(name);
        for (path, text) in more {
            notes.write(path, text);
        }
        notes.write(
            &format!("entries/refs/{id}/{id}.hel"),
            &format!(
                "#import \"@base/reference\": reference\n#show: reference\n\
                 #helia.meta(title: [An example paper], {fields})\n"
            ),
        );
        let http = Http::start();
        let daemon = Daemon::start(&helia, &notes, &http.env());
        Some(Refs {
            notes,
            http,
            _daemon: daemon,
            id: id.to_owned(),
        })
    }

    fn editor(&self) -> Editor {
        let mut ed = self
            .notes
            .editor(&helia().expect("found when the notes were made"));
        ed.set_web_host(true);
        let id = &self.id;
        ed.open_file(self.notes.root.join(format!("entries/refs/{id}/{id}.hel")))
            .unwrap();
        ed
    }

    fn pdf_file(&self) -> PathBuf {
        self.notes.root.join(format!("assets/pdfs/{}.pdf", self.id))
    }

    /// The entry's file says its PDF is the asset.
    fn field_set(&self) -> bool {
        let id = &self.id;
        let text =
            std::fs::read_to_string(self.notes.root.join(format!("entries/refs/{id}/{id}.hel")))
                .unwrap();
        text.contains(&format!("pdf: helia.asset(\"pdfs/{id}.pdf\")"))
    }
}

fn fetch(ed: &mut Editor) {
    ed.run_command("helia-fetch-pdf", None);
    settle(ed);
}

fn said(ed: &Editor) -> String {
    ed.message().unwrap_or_default().to_owned()
}

fn opened(commands: &[WebCommand]) -> Vec<(String, String)> {
    commands
        .iter()
        .filter_map(|c| match c {
            WebCommand::Open { url, profile, .. } => Some((url.clone(), profile.clone())),
            _ => None,
        })
        .collect()
}

fn shows_the_pdf(ed: &Editor, file: &Path) {
    let shown = ed.current_buffer();
    assert!(ed.is_pdf(shown), "{}", said(ed));
    assert_eq!(
        ed.pdf_info(shown).unwrap().source,
        PdfSource::File(file.to_owned())
    );
}

// spec: packages/helia#R26
#[test]
fn an_arxiv_reference_gets_its_pdf_from_arxiv() {
    let Some(refs) = Refs::new("arxiv", "abel-2024-x", "eprint: \"2101.00001\"") else {
        return;
    };
    refs.http
        .route("/arxiv/pdf/2101.00001", "application/pdf", PDF);
    let mut ed = refs.editor();
    fetch(&mut ed);
    assert_eq!(std::fs::read(refs.pdf_file()).unwrap(), PDF);
    assert!(refs.field_set());
    let message = said(&ed);
    assert!(message.contains("PDF of abel-2024-x from"), "{message}");
    assert!(message.contains("arxiv/pdf/2101.00001"), "{message}");
    assert!(message.contains("assets/pdfs/abel-2024-x.pdf"), "{message}");
    // Shown in a PDF buffer of the file, as `helia-open-pdf` shows it; no page is opened.
    shows_the_pdf(&ed, &refs.pdf_file());
    assert!(opened(&ed.take_web_commands()).is_empty());
}

// spec: packages/helia#R26
#[test]
fn the_landing_pages_citation_pdf_url_is_followed() {
    let Some(refs) = Refs::new("citation", "x-2020-y", "doi: \"10.1/xy\"") else {
        return;
    };
    refs.http.route(
        "/doi/10.1/xy",
        "text/html",
        b"<html><head><meta name=\"citation_pdf_url\" content=\"/files/xy.pdf\"></head></html>",
    );
    refs.http.route("/files/xy.pdf", "application/pdf", PDF);
    let mut ed = refs.editor();
    fetch(&mut ed);
    assert!(said(&ed).contains("/files/xy.pdf"), "{}", said(&ed));
    assert_eq!(std::fs::read(refs.pdf_file()).unwrap(), PDF);
    assert!(refs.field_set());
}

/// A paywalled paper: its landing page names a PDF that is a login page.
fn paywalled(name: &str) -> Option<Refs> {
    let refs = Refs::new(name, "doe-2010-example", "doi: \"10.1000/xyz123\"")?;
    refs.http.route(
        "/doi/10.1000/xyz123",
        "text/html",
        b"<html><head><meta name=\"citation_pdf_url\" content=\"/doi/pdf/10.1000/xyz123\">\
          </head></html>",
    );
    refs.http.route(
        "/doi/pdf/10.1000/xyz123",
        "text/html",
        b"<html>Log in</html>",
    );
    Some(refs)
}

fn downloaded(dir: &Path, name: &str, body: &[u8]) -> WebDownload {
    let temp = dir.join("edom-downloads").join("one");
    std::fs::create_dir_all(&temp).unwrap();
    let path = temp.join(name);
    std::fs::write(&path, body).unwrap();
    WebDownload {
        page: None,
        url: Some("https://pub.example.org/doi/pdf/10.1000/xyz123".to_owned()),
        path,
        content_type: Some("application/pdf".to_owned()),
        name: name.to_owned(),
    }
}

// spec: packages/helia#R27, packages/helia#R88
#[test]
fn a_paywalled_paper_opens_its_page_and_the_pdf_it_shows_is_kept() {
    let Some(refs) = paywalled("paywalled") else {
        return;
    };
    let id = "doe-2010-example";
    let mut ed = refs.editor();
    fetch(&mut ed);
    let message = said(&ed);
    assert!(
        message.contains("no open-access PDF of doe-2010-example"),
        "{message}"
    );
    assert!(message.contains("helia-fetch-pdf-cancel"), "{message}");
    assert!(message.contains("not a PDF"), "{message}");
    assert!(!refs.pdf_file().exists());
    let page = ed.current_buffer();
    assert!(ed.is_web_page(page));
    assert_eq!(ed.api().helia_pdf_waiting(), Some((page, id)));
    let commands = ed.take_web_commands();
    assert_eq!(
        opened(&commands),
        [(
            "https://doi.org/10.1000/xyz123".to_owned(),
            "default".to_owned()
        )]
    );
    assert!(commands.contains(&WebCommand::CapturePdf {
        buffer: page,
        on: true
    }));

    // Something that is not a PDF is refused, and the page still waits.
    let temp = refs.notes.root.join("tmp");
    let download = downloaded(&temp, "a.pdf", b"<html>Log in</html>");
    let refused = download.path.clone();
    ed.web_event(page, WebEvent::Downloaded(download));
    settle(&mut ed);
    assert!(said(&ed).contains("refused"), "{}", said(&ed));
    assert!(said(&ed).contains("still waiting"), "{}", said(&ed));
    assert!(!refused.exists());
    assert_eq!(ed.api().helia_pdf_waiting(), Some((page, id)));
    assert!(!refs.field_set());

    // The PDF the owner opens after logging in becomes the entry's.
    let download = downloaded(&temp, "paper.pdf", PDF);
    let temp_file = download.path.clone();
    ed.take_web_commands();
    ed.web_event(page, WebEvent::Downloaded(download));
    settle(&mut ed);
    assert_eq!(std::fs::read(refs.pdf_file()).unwrap(), PDF);
    assert!(!temp_file.exists());
    assert!(refs.field_set());
    let message = said(&ed);
    assert!(
        message.contains("PDF of doe-2010-example from the page at pub.example.org"),
        "{message}"
    );
    assert_eq!(ed.api().helia_pdf_waiting(), None);
    let commands = ed.take_web_commands();
    assert!(commands.contains(&WebCommand::CapturePdf {
        buffer: page,
        on: false
    }));
    // The PDF opens in a PDF buffer of the file; the page is not asked to load it again.
    assert!(opened(&commands).is_empty());
    shows_the_pdf(&ed, &refs.pdf_file());
    assert!(ed.is_web_page(page));
}

// spec: packages/helia#R27
#[test]
fn a_pdf_fetched_after_the_owner_moved_on_does_not_take_the_window() {
    let Some(refs) = Refs::new("moved-on", "abel-2024-z", "eprint: \"2101.00002\"") else {
        return;
    };
    refs.http
        .route("/arxiv/pdf/2101.00002", "application/pdf", PDF);
    let mut ed = refs.editor();
    ed.run_command("helia-fetch-pdf", None);
    // The owner goes on to another buffer while the fetch runs.
    let other = ed.create_buffer("elsewhere");
    ed.switch_to_buffer(other).unwrap();
    settle(&mut ed);
    assert_eq!(std::fs::read(refs.pdf_file()).unwrap(), PDF);
    assert_eq!(ed.current_buffer(), other);
    // The PDF buffer is there, and the message says which it is.
    let pdfs = ed.pdf_buffers();
    assert_eq!(pdfs.len(), 1);
    let name = ed.buffer_name(pdfs[0]).unwrap().to_owned();
    let message = said(&ed);
    assert!(message.contains("PDF of abel-2024-z from"), "{message}");
    assert!(message.contains(&format!("in buffer {name}")), "{message}");
}

// spec: packages/helia#R27, packages/helia#R88
#[test]
fn waiting_for_a_pdf_can_be_cancelled() {
    let Some(refs) = paywalled("cancel") else {
        return;
    };
    let mut ed = refs.editor();
    fetch(&mut ed);
    let page = ed.current_buffer();
    ed.take_web_commands();
    ed.run_command("helia-fetch-pdf-cancel", None);
    assert_eq!(
        said(&ed),
        "helia: no longer waiting for the PDF of doe-2010-example"
    );
    assert_eq!(
        ed.take_web_commands(),
        [WebCommand::CapturePdf {
            buffer: page,
            on: false
        }]
    );
    // A PDF the page shows now is an ordinary download: with no downloads directory it is
    // not kept, and the entry is not changed.
    let download = downloaded(&refs.notes.root.join("tmp"), "paper.pdf", PDF);
    let temp = download.path.clone();
    ed.web_event(page, WebEvent::Downloaded(download));
    settle(&mut ed);
    assert!(!temp.exists());
    assert!(said(&ed).contains("not kept"), "{}", said(&ed));
    assert!(!refs.field_set());
    ed.run_command("helia-fetch-pdf-cancel", None);
    assert_eq!(said(&ed), "helia: no page is waiting for a PDF");
}

// spec: packages/helia#R88
#[test]
fn a_page_pdf_over_the_size_limit_is_refused() {
    let Some(refs) = paywalled("big") else {
        return;
    };
    let mut ed = refs.editor();
    fetch(&mut ed);
    let page = ed.current_buffer();
    let download = downloaded(&refs.notes.root.join("tmp"), "big.pdf", PDF);
    // Larger than the limit, without writing it all: a sparse file.
    std::fs::OpenOptions::new()
        .write(true)
        .open(&download.path)
        .unwrap()
        .set_len(edom_helia::HELIA_PDF_MAX_BYTES + 1)
        .unwrap();
    let temp = download.path.clone();
    ed.web_event(page, WebEvent::Downloaded(download));
    settle(&mut ed);
    let message = said(&ed);
    assert!(message.contains("larger than 100 MB"), "{message}");
    assert!(message.contains("still waiting"), "{message}");
    assert!(!temp.exists());
    assert!(!refs.pdf_file().exists());
    assert!(!refs.field_set());
}

// spec: packages/helia#R26, packages/helia#R34
#[test]
fn entries_that_are_not_references_are_refused_and_untrusted_projects_asked_about() {
    let monoid = "#import \"@base/definition\": definition\n#show: definition\n\
                  #helia.meta(title: [Monoid])\n";
    let Some(refs) = Refs::with(
        "kind",
        "r-0",
        "eprint: \"1\"",
        &[("entries/me-1.hel", monoid)],
    ) else {
        return;
    };
    let mut ed = refs.editor();
    ed.open_file(refs.notes.root.join("entries/me-1.hel"))
        .unwrap();
    fetch(&mut ed);
    let message = said(&ed);
    assert!(
        message.contains("`me-1` is not a reference (definition): only references have PDFs"),
        "{message}"
    );
    assert!(refs.http.seen().is_empty());

    ed.untrust_directory(&refs.notes.root).unwrap();
    ed.run_command("helia-fetch-pdf", None);
    settle(&mut ed);
    assert!(said(&ed).contains("is not trusted"), "{}", said(&ed));
    assert!(refs.http.seen().is_empty());
}

// spec: packages/helia#R26, packages/helia#R87
#[test]
fn an_entry_with_a_pdf_is_left_alone_unless_asked_again() {
    // The PDF is in the project before the daemon starts: one written after it is seen
    // only when the daemon's watcher reports it, and until then the field's asset is
    // missing to it.
    let Some(refs) = Refs::with(
        "has",
        "r-2",
        "eprint: \"1234.56789\", pdf: helia.asset(\"pdfs/r-2.pdf\")",
        &[("assets/pdfs/r-2.pdf", "%PDF-1.4 old")],
    ) else {
        return;
    };
    refs.http
        .route("/arxiv/pdf/1234.56789", "application/pdf", PDF);
    let mut ed = refs.editor();
    let entry = ed.current_buffer();
    fetch(&mut ed);
    assert!(said(&ed).contains("has a PDF already"), "{}", said(&ed));
    assert!(refs.http.seen().is_empty());
    // Asked again: a valid PDF where it would go is taken without fetching (R87).
    ed.switch_to_buffer(entry).unwrap();
    ed.run_command("helia-fetch-pdf", Some(4));
    settle(&mut ed);
    assert!(
        said(&ed).contains("from the file already in the project"),
        "{}",
        said(&ed)
    );
    assert!(refs.http.seen().is_empty());
    // One that is not a PDF is fetched again.
    std::fs::write(refs.pdf_file(), b"<html>broken</html>").unwrap();
    ed.switch_to_buffer(entry).unwrap();
    ed.run_command("helia-fetch-pdf", Some(4));
    settle(&mut ed);
    assert!(said(&ed).contains("arxiv/pdf/1234.56789"), "{}", said(&ed));
    assert_eq!(std::fs::read(refs.pdf_file()).unwrap(), PDF);
}

// spec: packages/helia#R26
#[test]
fn a_failed_fetch_says_why() {
    let Some(refs) = Refs::new("fail", "f-1", "eprint: \"2109.00009\"") else {
        return;
    };
    let mut ed = refs.editor();
    fetch(&mut ed);
    let message = said(&ed);
    assert!(
        message.contains("no open-access PDF of f-1 found"),
        "{message}"
    );
    assert!(message.contains("HTTP 404"), "{message}");
    assert!(!refs.pdf_file().exists());
}

// spec: packages/helia#R83
#[test]
fn a_pdf_on_this_machine_or_the_local_network_is_never_fetched() {
    let Some(refs) = Refs::new("local", "l-1", "doi: \"10.1/local\"") else {
        return;
    };
    // A server on this machine with the PDF, which helia is not let reach.
    let inside = Http::start();
    inside.route("/p.pdf", "application/pdf", PDF);
    let port = inside.base.rsplit(':').next().unwrap().to_owned();
    let answer = serde_json::json!({
        "title": "An example paper",
        "best_oa_location": {"is_oa": true, "pdf_url": "http://192.168.1.5/p.pdf"},
        "locations": [
            {"is_oa": true, "pdf_url": format!("http://localhost:{port}/p.pdf")},
            {"is_oa": true, "pdf_url": format!("http://127.0.0.1:{port}/p.pdf")},
            {"is_oa": true, "pdf_url": "file:///etc/passwd"},
            {"is_oa": true, "pdf_url": "http://169.254.169.254/latest"},
        ],
    });
    // OpenAlex is asked with a query: every one this server sees answers so.
    refs.http.route(
        "/openalex/works/doi:10.1/local?select=title,best_oa_location,locations",
        "application/json",
        answer.to_string().as_bytes(),
    );
    // The DOI's landing page names this machine's PDF.
    refs.http.route(
        "/doi/10.1/local",
        "text/html",
        format!(
            "<meta name=\"citation_pdf_url\" content=\"{}/p.pdf\">",
            inside.base
        )
        .as_bytes(),
    );
    let mut ed = refs.editor();
    fetch(&mut ed);
    let message = said(&ed);
    assert!(message.contains("no open-access PDF of l-1"), "{message}");
    assert!(message.contains("local network"), "{message}");
    assert!(inside.seen().is_empty(), "{:?}", inside.seen());
    assert!(!refs.pdf_file().exists());
    assert!(!refs.field_set());
    // The services were asked: what they named was refused.
    assert!(refs.http.seen().iter().any(|p| p.starts_with("/doi/")));
}

// ----- helia-open-pdf --------------------------------------------------------------------------

fn open_pdf(ed: &mut Editor) {
    ed.run_command("helia-open-pdf", None);
    settle(ed);
}

// spec: packages/helia#R28
#[test]
fn an_entrys_pdf_asset_opens_in_a_pdf_buffer_and_again_in_the_same_one() {
    // In the project before the daemon starts, as in the test above.
    let Some(refs) = Refs::with(
        "open",
        "o-1",
        "pdf: helia.asset(\"pdfs/o-1.pdf\")",
        &[("assets/pdfs/o-1.pdf", std::str::from_utf8(PDF).unwrap())],
    ) else {
        return;
    };
    let mut ed = refs.editor();
    let entry = ed.current_buffer();
    open_pdf(&mut ed);
    shows_the_pdf(&ed, &refs.pdf_file());
    let shown = ed.current_buffer();
    // Asked for again from the entry: the same buffer.
    ed.switch_to_buffer(entry).unwrap();
    open_pdf(&mut ed);
    assert_eq!(ed.current_buffer(), shown);
    assert_eq!(ed.pdf_buffers(), [shown]);
    // Nothing was fetched.
    assert!(refs.http.seen().is_empty());
}

// spec: packages/helia#R28
#[test]
fn an_entry_without_a_pdf_says_to_fetch_one() {
    let Some(refs) = Refs::new("open-none", "o-2", "year: 2020") else {
        return;
    };
    let mut ed = refs.editor();
    let entry = ed.current_buffer();
    open_pdf(&mut ed);
    assert_eq!(ed.current_buffer(), entry);
    assert!(ed.pdf_buffers().is_empty());
    assert_eq!(
        said(&ed),
        "helia: o-2 has no PDF; M-x helia-fetch-pdf looks for one"
    );

    // A field naming a file that is not there says so too.
    let Some(refs) = Refs::new("open-lost", "o-3", "pdf: helia.asset(\"pdfs/o-3.pdf\")") else {
        return;
    };
    let mut ed = refs.editor();
    open_pdf(&mut ed);
    assert!(ed.pdf_buffers().is_empty());
    assert!(said(&ed).contains("is not there"), "{}", said(&ed));
    assert!(said(&ed).contains("helia-fetch-pdf"), "{}", said(&ed));
}

// spec: packages/helia#R28, packages/helia#R89
#[test]
fn a_pdf_only_on_the_web_opens_in_a_page_of_the_default_profile() {
    let Some(refs) = Refs::new(
        "open-url",
        "o-4",
        "pdf-url: \"https://pub.example.org/o-4.pdf\"",
    ) else {
        return;
    };
    let mut ed = refs.editor();
    open_pdf(&mut ed);
    assert!(ed.pdf_buffers().is_empty());
    assert_eq!(
        opened(&ed.take_web_commands()),
        [(
            "https://pub.example.org/o-4.pdf".to_owned(),
            "default".to_owned()
        )]
    );
    assert!(ed.is_web_page(ed.current_buffer()));
}

// spec: packages/helia#R28, packages/helia#R84
#[test]
fn an_asset_outside_the_asset_directory_is_refused() {
    let Some(refs) = Refs::new(
        "open-escape",
        "o-6",
        "pdf: helia.asset(\"../../outside.pdf\")",
    ) else {
        return;
    };
    let mut ed = refs.editor();
    open_pdf(&mut ed);
    assert!(ed.pdf_buffers().is_empty());
    assert!(
        said(&ed).contains("not below the asset directory"),
        "{}",
        said(&ed)
    );
}
