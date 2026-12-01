//! References' PDFs (HEL-0013): `helia-fetch-pdf` and `helia-open-pdf`.
//!
//! Looking for an open-access PDF is the daemon's `ref.fetch_pdf` (arXiv, the landing
//! page's `citation_pdf_url`, Unpaywall, OpenAlex's and Semantic Scholar's copies checked
//! against the title), which writes it where `helia ref add` writes PDFs and sets the
//! entry's `pdf` field (HEL-0024). What is edom's: with no open-access copy, the landing
//! page opens in a web page of the default profile (the owner's logins), and the next PDF
//! that page shows becomes the entry's PDF ([`Ed::web_capture_pdf`], WV-0053), handed to
//! `ref.fetch_pdf` as a file; `helia-fetch-pdf-cancel` stops waiting. `helia-open-pdf`
//! opens the asset in a PDF buffer.

use crate::{helia_call, helia_current, helia_fail, helia_mut, helia_project, helia_ref};
use std::path::{Component, Path};

use edom_protocol::{BufferId, WireError};
use serde_json::{json, Value};
use url::Url;

use edom_api::Ed;
use edom_api::PdfArrived;

use super::helia_error;

/// The largest PDF a page may give.
pub const PDF_MAX_BYTES: u64 = 100 * 1024 * 1024;

/// The page waiting for an entry's PDF.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Armed {
    pub buffer: BufferId,
    pub id: String,
}

/// Methods of this module on the editor (the package's interface).
pub trait HeliaPdf {
    fn set_helia_unpaywall_email(&mut self, email: Option<String>);
    fn helia_pdf_waiting(&self) -> Option<(BufferId, &str)>;
}

impl HeliaPdf for Ed<'_> {
    /// The address Unpaywall is asked with (it requires one). None, the default, leaves
    /// it to the project's `helia.toml` (`[references] unpaywall-email`).
    fn set_helia_unpaywall_email(&mut self, email: Option<String>) {
        let email = match email {
            Some(email) => edom_protocol::Value::Str(email),
            None => edom_protocol::Value::nil(),
        };
        let _ = self.set_setting(&format!("{}-unpaywall-email", crate::NAME), email);
    }

    /// The page waiting for an entry's PDF, and the entry.
    fn helia_pdf_waiting(&self) -> Option<(BufferId, &str)> {
        let armed = helia_ref(self).pdf_armed.as_ref()?;
        self.web_capturing_pdf(armed.buffer)?;
        Some((armed.buffer, armed.id.as_str()))
    }
}

/// Whether `text` is an `http:` or `https:` URL.
fn is_web_url(text: &str) -> bool {
    Url::parse(text.trim()).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// Ask `ref.fetch_pdf` for entry `id` with `params` added; the PDF is opened when there
/// is one, the landing page armed when there is none.
fn helia_ref_fetch_pdf(ed: &mut Ed, root: &Path, id: &str, params: Value, from: BufferId) {
    let mut request = json!({ "id": id });
    if let (Some(to), Some(more)) = (request.as_object_mut(), params.as_object()) {
        to.extend(more.clone());
    }
    if let Some(email) = ed
        .setting::<String>("edom-helia-unpaywall-email")
        .filter(|e| !e.trim().is_empty())
    {
        request["email"] = json!(email);
    }
    let (at, entry) = (root.to_owned(), id.to_owned());
    helia_call(ed, root, "ref.fetch_pdf", request, move |ed, reply| {
        let answer = match reply {
            Ok(answer) => answer,
            Err(message) => return helia_fail(ed, message),
        };
        let text = |k: &str| answer.get(k).and_then(Value::as_str).map(str::to_owned);
        match text("status").as_deref() {
            Some("exists") => {
                let shown = text("path").map(|p| ed.abbreviate_path(Path::new(&p)));
                ed.set_message(format!(
                    "helia: {entry} has a PDF already: {} (C-u helia-fetch-pdf fetches it \
                     again)",
                    shown.unwrap_or_default()
                ));
            }
            Some("fetched") => {
                let source = text("source").unwrap_or_default();
                let file = text("path").unwrap_or_default();
                helia_pdf_written(ed, &entry, Path::new(&file), &source, from);
            }
            _ => {
                let notes: Vec<String> = answer
                    .get("notes")
                    .and_then(Value::as_array)
                    .map(|n| {
                        n.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                helia_pdf_paywalled(ed, &at, &entry, text("landing"), &notes);
            }
        }
    });
}

/// `helia-fetch-pdf`: the PDF of the reference entry in `buffer`, the list row at
/// point, or one picked. With `again`, also for an entry that has one.
pub(crate) fn helia_fetch_pdf(ed: &mut Ed, buffer: BufferId, again: bool) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let at = root.clone();
    helia_current(ed, buffer, &root, move |ed, id| {
        ed.set_message(format!("helia: looking for an open-access PDF of {id}..."));
        helia_ref_fetch_pdf(ed, &at, &id, json!({ "force": again }), buffer);
        Ok(())
    });
    Ok(())
}

/// `helia-open-pdf`: show the PDF of the entry in `buffer`, the list row at point, or
/// one picked. Its asset opens in a PDF buffer (the one that shows it, if there is
/// one); a PDF only on the web opens in a page of the default profile.
pub(crate) fn helia_open_pdf(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let at = root.clone();
    helia_current(ed, buffer, &root, move |ed, id| {
        let root = at.clone();
        helia_call(
            ed,
            &at,
            "entry.get",
            json!({ "id": id }),
            move |ed, reply| {
                let entry = match reply {
                    Ok(entry) => entry,
                    Err(message) => return helia_fail(ed, message),
                };
                let at = root.clone();
                helia_call(ed, &root, "config.get", json!({}), move |ed, reply| {
                    let opened = reply
                        .map_err(helia_error)
                        .and_then(|config| helia_open_pdf_of(ed, &at, &id, &entry, &config));
                    if let Err(error) = opened {
                        helia_fail(ed, error.message);
                    }
                });
            },
        );
        Ok(())
    });
    Ok(())
}

/// Open entry `id`'s PDF, from `entry.get`'s answer `entry` and `config.get`'s `config`.
pub(crate) fn helia_open_pdf_of(
    ed: &mut Ed,
    root: &Path,
    id: &str,
    entry: &Value,
    config: &Value,
) -> Result<(), WireError> {
    let meta = entry.get("meta").cloned().unwrap_or(Value::Null);
    let field = |name: &str| meta.get(name).and_then(Value::as_str).map(str::to_owned);
    // An asset helia says is missing is looked for all the same: the message says so.
    let asset = match meta.get("pdf") {
        Some(Value::Object(asset)) => asset.get("name").and_then(Value::as_str).map(str::to_owned),
        Some(Value::String(name)) if !name.is_empty() && !is_web_url(name) => Some(name.clone()),
        _ => None,
    };
    let mut missing = None;
    if let Some(asset) = &asset {
        // An asset is below the asset directory, never beside or above it (R84).
        let below = Path::new(asset)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        let dir = config
            .get("assets")
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(|d| edom_api::fs::normalize(Path::new(d)))
            .filter(|d| d.starts_with(edom_api::fs::normalize(root)));
        let Some(dir) = dir.filter(|_| below) else {
            return Err(helia_error(format!(
                "helia: {id}'s PDF asset {asset} is not below the asset directory"
            )));
        };
        let file = dir.join(asset);
        if ed.files().metadata(&file).is_ok() {
            ed.open_file(&file)?;
            return Ok(());
        }
        missing = Some(file);
    }
    let web = field("pdf-url")
        .filter(|u| is_web_url(u))
        .or_else(|| field("pdf").filter(|u| is_web_url(u)));
    if let Some(url) = web {
        let parsed = Url::parse(&url).map_err(|e| helia_error(format!("helia: {url}: {e}")))?;
        if !ed.web_shows(&parsed) {
            return Err(helia_error(format!(
                "helia: {id}'s PDF is at {url}; edom has no web view here to open it in"
            )));
        }
        let page = ed.browse_in_new_buffer(&url, edom_api::DEFAULT_PROFILE)?;
        ed.switch_to_buffer(page)?;
        ed.set_message(format!("helia: {id}'s PDF, from {url}"));
        return Ok(());
    }
    Err(helia_error(match missing {
        Some(file) => format!(
            "helia: {id}'s PDF {} is not there; M-x helia-fetch-pdf fetches it again",
            ed.abbreviate_path(&file)
        ),
        None => format!("helia: {id} has no PDF; M-x helia-fetch-pdf looks for one"),
    }))
}

/// The PDF is at `file`: say so and show it in a PDF buffer, as `helia-open-pdf` does.
/// `from` is the buffer the owner asked from (the entry, or the page that gave the PDF):
/// if another buffer is current by then, the PDF buffer is made without taking the
/// window and the message names it.
pub(crate) fn helia_pdf_written(ed: &mut Ed, id: &str, file: &Path, source: &str, from: BufferId) {
    let message = format!(
        "helia: PDF of {id} from {source}: {}",
        ed.abbreviate_path(file)
    );
    if ed.current_buffer() == from {
        match ed.open_file(file) {
            Ok(_) => ed.set_message(message),
            Err(e) => ed.set_message(format!("{message} (not opened: {})", e.message)),
        }
        return;
    }
    match ed.visit_file(file) {
        Ok(pdf) => {
            let name = ed.buffer_name(pdf).unwrap_or_default().to_owned();
            ed.set_message(format!("{message}, in buffer {name} (C-x b {name})"));
        }
        Err(e) => ed.set_message(format!("{message} (not opened: {})", e.message)),
    }
}

/// No open-access copy: open the landing page in the owner's profile and wait for the
/// PDF it shows.
pub(crate) fn helia_pdf_paywalled(
    ed: &mut Ed,
    root: &Path,
    id: &str,
    landing: Option<String>,
    notes: &[String],
) {
    let tried = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join("; "))
    };
    let Some(landing) = landing.filter(|l| is_web_url(l)) else {
        ed.set_message(format!("helia: no open-access PDF of {id} found{tried}"));
        return;
    };
    let shows = Url::parse(&landing).is_ok_and(|u| ed.web_shows(&u));
    if !shows {
        ed.set_message(format!(
            "helia: no open-access PDF of {id} found{tried}; edom has no web view here to \
             open {landing} in"
        ));
        return;
    }
    let buffer = match ed.browse_in_new_buffer(&landing, edom_api::DEFAULT_PROFILE) {
        Ok(buffer) => buffer,
        Err(error) => {
            ed.set_message(format!("helia: cannot open {landing}: {}", error.message));
            return;
        }
    };
    let _ = ed.switch_to_buffer(buffer);
    helia_arm_pdf(ed, root, buffer, id);
    ed.set_message(format!(
        "helia: no open-access PDF of {id}; open the paper's PDF on this page (log in if \
         asked) and it becomes {id}'s PDF. M-x helia-fetch-pdf-cancel to stop{tried}"
    ));
}

/// Wait for the next PDF page `buffer` shows, for entry `id`.
pub(crate) fn helia_arm_pdf(ed: &mut Ed, root: &Path, buffer: BufferId, id: &str) {
    let at = root.to_owned();
    let entry = id.to_owned();
    helia_mut(ed).pdf_armed = Some(Armed {
        buffer,
        id: id.to_owned(),
    });
    ed.web_capture_pdf(buffer, format!("the PDF of {id}"), move |ed, arrived| {
        helia_pdf_captured(ed, &at, &entry, arrived);
    });
}

/// The page gave a PDF for entry `id`: `ref.fetch_pdf` takes it (checks it, writes it in
/// place and sets the field); its temporary file is removed whatever the outcome.
pub(crate) fn helia_pdf_captured(ed: &mut Ed, root: &Path, id: &str, arrived: PdfArrived) {
    if helia_ref(ed)
        .pdf_armed
        .as_ref()
        .is_some_and(|a| a.buffer == arrived.buffer)
    {
        helia_mut(ed).pdf_armed = None;
    }
    let source = arrived
        .url
        .as_deref()
        .and_then(|u| Url::parse(u).ok())
        .and_then(|u| u.host_str().map(str::to_owned))
        .map_or_else(
            || "the page".to_owned(),
            |host| format!("the page at {host}"),
        );
    let temp = arrived.path.clone();
    let size = ed.files().metadata(&temp).map(|m| m.len).unwrap_or(0);
    let refused = |ed: &mut Ed, why: String| {
        let files = ed.files().clone();
        let _ = files.remove_file(&temp);
        edom_api::remove_download_dir(&files, &temp);
        // Still waiting: the owner may find the right link next.
        if ed.is_web_page(arrived.buffer) {
            helia_arm_pdf(ed, root, arrived.buffer, id);
            ed.set_message(format!(
                "helia: what the page gave is refused ({why}); still waiting for the PDF of \
                 {id} (helia-fetch-pdf-cancel to stop)"
            ));
        } else {
            ed.set_message(format!("helia: what the page gave is refused ({why})"));
        }
    };
    if size > PDF_MAX_BYTES {
        return refused(
            ed,
            format!("it is larger than {} MB", PDF_MAX_BYTES / (1024 * 1024)),
        );
    }
    ed.set_message(format!("helia: checking the PDF for {id}..."));
    let request = json!({ "id": id, "force": true, "from": temp.display().to_string() });
    let (at, entry, page) = (root.to_owned(), id.to_owned(), arrived.buffer);
    helia_call(ed, root, "ref.fetch_pdf", request, move |ed, reply| {
        let files = ed.files().clone();
        let _ = files.remove_file(&temp);
        edom_api::remove_download_dir(&files, &temp);
        match reply {
            Ok(answer) => {
                let file = answer
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                helia_pdf_written(ed, &entry, Path::new(file), &source, page);
            }
            Err(why) => {
                if ed.is_web_page(page) {
                    helia_arm_pdf(ed, &at, page, &entry);
                    ed.set_message(format!(
                        "helia: what the page gave is refused ({why}); still waiting for \
                         the PDF of {entry} (helia-fetch-pdf-cancel to stop)"
                    ));
                } else {
                    ed.set_message(format!("helia: what the page gave is refused ({why})"));
                }
            }
        }
    });
}

/// `helia-fetch-pdf-cancel`.
pub(crate) fn helia_fetch_pdf_cancel(ed: &mut Ed) {
    let Some(armed) = helia_mut(ed).pdf_armed.take() else {
        ed.set_message("helia: no page is waiting for a PDF");
        return;
    };
    if ed.web_capture_pdf_cancel(armed.buffer).is_some() {
        ed.set_message(format!(
            "helia: no longer waiting for the PDF of {}",
            armed.id
        ));
    } else {
        ed.set_message("helia: no page is waiting for a PDF");
    }
}
