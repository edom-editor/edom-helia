//! The reader (`helia-view-mode`): an entry as the daemon renders it (`entry.render`), or a
//! listing of entries, in a read-only buffer where everything followable is a target
//! ([`html::Target`]). `RET` follows an entry link to that entry in the same buffer, an
//! author, tag, status, kind or date to the listing of entries sharing it, the source path to
//! the file, a definition of the footer to its `#let`, and any other link to the browser.
//! Listings are pages too, so the history (`C-o`/`H`, `L`) goes through both.

use crate::{
    helia_call, helia_fail, helia_find_file, helia_job, helia_mut, helia_preview_url, helia_ref,
    helia_visit,
};
use std::path::{Path, PathBuf};

use edom_protocol::{BufferId, Effect, Value as PropValue, WireError};
use serde_json::{json, Value};

use super::html::{self, Target};
use super::{helia_error, row_entry_ref};
use edom_api::here;
use edom_api::text::escape_html as escape;
use edom_api::Command;
use edom_api::Ed;
use edom_api::NODE_PRECEDENCE;
use edom_api::{Direction, DisplayAction};

/// The layer of view buffers, in every input state.
pub const HELIA_VIEW_LAYER: &str = "helia-view";
/// Its evil keys (helia-view.el's normal and motion state keys).
pub const HELIA_VIEW_NORMAL_LAYER: &str = "helia-view/normal";
/// Its keys when evil is off.
pub const HELIA_VIEW_EMACS_LAYER: &str = "helia-view/emacs";

/// The buffer `p` in a list previews entries in.
const PREVIEW_BUFFER: &str = "*helia: preview*";
/// A page's HTML larger than this is not rendered (spec R65).
pub const HELIA_PAGE_LIMIT: usize = 8 * 1024 * 1024;
/// Back and forward history hold at most this many pages each, the oldest dropped (spec R65).
pub const HELIA_VIEW_HISTORY: usize = 100;

/// Whether `buffer` is a view still waiting for page `serial` (spec R63).
fn showing(ed: &Ed, buffer: BufferId, serial: u64) -> bool {
    helia_ref(ed)
        .views
        .get(&buffer)
        .is_some_and(|view| view.serial == serial)
}

/// Put `page` on the end of a history, dropping the oldest past [`HELIA_VIEW_HISTORY`].
fn push_history(history: &mut Vec<Page>, page: Page) {
    history.push(page);
    if history.len() > HELIA_VIEW_HISTORY {
        let over = history.len() - HELIA_VIEW_HISTORY;
        history.drain(..over);
    }
}

/// What a view shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Page {
    Entry(String),
    /// A title, the program that finds the entries, and an entry to link to above them.
    Listing {
        title: String,
        program: String,
        link: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct View {
    pub root: PathBuf,
    pub page: Option<Page>,
    pub back: Vec<Page>,
    pub forward: Vec<Page>,
    pub rendered: html::Rendered,
    /// Counts the pages asked for, so that a late answer for an earlier one is dropped.
    serial: u64,
}

// A Datalog string literal (`helia-view--quote`).
use super::quote;

/// The listing page `target` leads to, or the entry (`helia-view--target-page`).
fn page_of(target: &Target) -> Option<Page> {
    let listing = |title: String, program: String, link: Option<String>| Page::Listing {
        title,
        program,
        link,
    };
    Some(match target {
        Target::Entry(id) => Page::Entry(id.clone()),
        Target::Tag(v) => listing(
            format!("Tag: {v}"),
            format!("?X -: tag ?X {}", quote(v)),
            None,
        ),
        Target::Author(v) => listing(
            format!("Author: {v}"),
            format!("?X -: author ?X {}", quote(v)),
            Some(v.clone()),
        ),
        Target::Status(v) => listing(
            format!("Status: {v}"),
            format!("?X -: meta ?X \"status\" {}", quote(v)),
            None,
        ),
        Target::Kind(v) => listing(
            format!("Kind: {v}"),
            format!("?X -: kind ?X {}", quote(v)),
            None,
        ),
        Target::Date(v) => listing(
            format!("Date: {v}"),
            format!(
                "?X -: date ?X ?D, ?D >= date-add {q} 0, ?D < date-add {q} 1",
                q = quote(v)
            ),
            None,
        ),
        Target::Path(_) | Target::Def(_) | Target::Url(_) => return None,
    })
}

/// The HTML of a listing: its title, a link, and the entries the rows refer to
/// (`helia-view--listing-html`).
fn listing_html(title: &str, rows: &[Value], link: Option<&str>) -> String {
    let refs: Vec<(String, String)> = rows
        .iter()
        .filter_map(|row| {
            let id = row_entry_ref(row)?;
            let title = row
                .as_object()?
                .values()
                .find(|v| v.get("id").and_then(Value::as_str) == Some(id.as_str()))
                .and_then(|v| v.get("title"))
                .and_then(Value::as_str)
                .map_or_else(|| id.clone(), str::to_owned);
            Some((id, title))
        })
        .collect();
    let mut out = format!("<h2>{}</h2>", escape(title));
    if let Some(link) = link {
        out.push_str(&format!(
            "<p><a class=\"helia-entry-link\" data-entry=\"{0}\">{0}</a></p>",
            escape(link)
        ));
    }
    out.push_str(&format!(
        "<p>{} {}</p><ul>",
        refs.len(),
        if refs.len() == 1 { "entry" } else { "entries" }
    ));
    for (id, title) in &refs {
        out.push_str(&format!(
            "<li><a class=\"helia-entry-link\" data-entry=\"{0}\">{1}</a> <code>{0}</code></li>",
            escape(id),
            escape(title)
        ));
    }
    out.push_str("</ul>");
    out
}

/// Methods of this module on the editor (the package's interface).
pub trait HeliaView {
    fn is_helia_view(&self, buffer: BufferId) -> bool;
    fn helia_view_page(&self, buffer: BufferId) -> Option<String>;
}

impl HeliaView for Ed<'_> {
    /// Whether `buffer` is a helia view.
    fn is_helia_view(&self, buffer: BufferId) -> bool {
        helia_ref(self).views.contains_key(&buffer)
    }

    /// The page a view shows: `entry ID`, or the listing's title.
    fn helia_view_page(&self, buffer: BufferId) -> Option<String> {
        match helia_ref(self).views.get(&buffer)?.page.as_ref()? {
            Page::Entry(id) => Some(format!("entry {id}")),
            Page::Listing { title, .. } => Some(title.clone()),
        }
    }
}

pub(crate) fn helia_view<'e>(ed: &'e Ed<'_>, buffer: BufferId) -> Result<&'e View, WireError> {
    helia_ref(ed)
        .views
        .get(&buffer)
        .ok_or_else(|| helia_error("Not a helia view buffer"))
}

/// Show entry `id` of `root` in a view (`helia-view-entry`): the current buffer when it
/// is one, else a new one. With `beside`, in the preview buffer in a window on the right,
/// leaving `beside`'s window selected (`helia-notes-list-preview`).
pub(crate) fn helia_view_entry(ed: &mut Ed, root: &Path, id: &str, beside: Option<BufferId>) {
    let result = (|| -> Result<(), WireError> {
        let current = ed.current_buffer();
        let buffer = if beside.is_none() && ed.is_helia_view(current) {
            current
        } else {
            let name = if beside.is_some() {
                PREVIEW_BUFFER.to_owned()
            } else {
                format!("*helia: {id}*")
            };
            helia_view_buffer(ed, root, &name, beside.is_some())?
        };
        match beside {
            Some(_) => {
                let right = DisplayAction::new().side(Direction::Right).share(0.45);
                ed.display_buffer(buffer, &right)?;
            }
            None => ed.switch_to_buffer(buffer)?,
        }
        if let Some(view) = helia_mut(ed).views.get_mut(&buffer) {
            view.root = root.to_owned();
        }
        helia_view_go(ed, buffer, Page::Entry(id.to_owned()));
        Ok(())
    })();
    if let Err(error) = result {
        helia_fail(ed, error.message);
    }
}

/// A view buffer named `name` in this workspace, made if there is none. With `reuse`, an
/// existing view of that name.
pub(crate) fn helia_view_buffer(
    ed: &mut Ed,
    root: &Path,
    name: &str,
    reuse: bool,
) -> Result<BufferId, WireError> {
    if reuse {
        let workspace = ed.current_workspace();
        let found = helia_ref(ed)
            .views
            .keys()
            .copied()
            .filter(|b| {
                ed.buffer_name(*b) == Some(name) && ed.buffer_workspace(*b) == Some(workspace)
            })
            .min();
        if let Some(found) = found {
            return Ok(found);
        }
    }
    let id = ed.create_text_node(ed.current_workspace(), name, "")?;
    ed.set_buffer_read_only(id, true)?;
    helia_mut(ed).views.insert(
        id,
        View {
            root: root.to_owned(),
            page: None,
            back: Vec::new(),
            forward: Vec::new(),
            rendered: html::Rendered::default(),
            serial: 0,
        },
    );
    Ok(id)
}

/// Show `page`, putting the page shown on the back history (`helia-view--go`).
pub(crate) fn helia_view_go(ed: &mut Ed, buffer: BufferId, page: Page) {
    let Some(view) = helia_mut(ed).views.get_mut(&buffer) else {
        return;
    };
    if let Some(old) = view.page.take() {
        push_history(&mut view.back, old);
    }
    view.forward.clear();
    helia_view_render(ed, buffer, page, false);
}

/// Fetch `page` and show it; with `keep`, point stays where it is.
pub(crate) fn helia_view_render(ed: &mut Ed, buffer: BufferId, page: Page, keep: bool) {
    let Some(view) = helia_mut(ed).views.get_mut(&buffer) else {
        return;
    };
    view.serial += 1;
    let serial = view.serial;
    let root = view.root.clone();
    view.page = Some(page.clone());
    if !keep {
        helia_view_write(ed, buffer, html::render("<p>Loading…</p>"), false);
    }
    let shown = move |ed: &mut Ed, html: Result<String, String>, name: String, what: String| {
        if !showing(ed, buffer, serial) {
            return;
        }
        // Large pages are refused, and the rest rendered off the editor's thread (spec
        // R65).
        let html = html.and_then(|html| {
            if html.len() > HELIA_PAGE_LIMIT {
                Err(format!("helia: the page of {what} is larger than 8 MiB"))
            } else {
                Ok(html)
            }
        });
        match html {
            Ok(html) => {
                let slot = std::sync::Arc::new(std::sync::Mutex::new(None));
                let fill = slot.clone();
                helia_job(
                    ed,
                    move || {
                        let rendered = html::render(&html);
                        *fill
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rendered);
                        Ok(Value::Null)
                    },
                    move |ed, _| {
                        if !showing(ed, buffer, serial) {
                            return;
                        }
                        let rendered = slot
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take();
                        if let Some(rendered) = rendered {
                            helia_view_write(ed, buffer, rendered, keep);
                            ed.rename_node(buffer, &name);
                        }
                    },
                );
            }
            Err(message) => {
                let text = format!("<p>{}</p>", escape(&message));
                helia_view_write(ed, buffer, html::render(&text), false);
                helia_fail(ed, message);
            }
        }
    };
    match page {
        Page::Entry(id) => {
            helia_call(
                ed,
                &root,
                "entry.render",
                json!({ "id": id }),
                move |ed, reply| {
                    let html = reply.and_then(|v| match v {
                        Value::String(s) => Ok(s),
                        v => v
                            .get("html")
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .ok_or_else(|| format!("helia: unexpected entry.render result: {v}")),
                    });
                    shown(ed, html, format!("*helia: {id}*"), id);
                },
            );
        }
        Page::Listing {
            title,
            program,
            link,
        } => {
            let at = root.clone();
            let find = move |ed: &mut Ed, link: Option<String>| {
                helia_call(
                    ed,
                    &at,
                    "query.run",
                    json!({ "program": program, "shape": {} }),
                    move |ed, reply| {
                        let html = reply.map(|rows| {
                            let rows = rows.as_array().cloned().unwrap_or_default();
                            listing_html(&title, &rows, link.as_deref())
                        });
                        shown(ed, html, format!("*helia: {title}*"), title);
                    },
                );
            };
            match link {
                // An author links to their entry when there is one
                // (`helia-view--existing-entry`).
                Some(id) => {
                    let program = format!("?X -: entry ?X, ?X = {}", quote(&id));
                    helia_call(
                        ed,
                        &root,
                        "query.run",
                        json!({ "program": program, "shape": {} }),
                        move |ed, reply| {
                            let exists = reply
                                .ok()
                                .and_then(|v| v.as_array().map(|a| !a.is_empty()))
                                .unwrap_or(false);
                            find(ed, exists.then_some(id));
                        },
                    );
                }
                None => find(ed, None),
            }
        }
    }
}

pub(crate) fn helia_view_write(
    ed: &mut Ed,
    buffer: BufferId,
    rendered: html::Rendered,
    keep: bool,
) {
    let drawn = ed.draw_buffer(buffer, |leaf| {
        let point = leaf.point();
        leaf.replace_all(&rendered.text);
        for (start, end, face) in &rendered.faces {
            leaf.set_prop_raw(*start, *end, "face", &PropValue::Str((*face).to_owned()));
        }
        let len = rendered.text.chars().count();
        leaf.set_point(if keep { point.min(len) } else { 0 });
    });
    if drawn.is_none() {
        return;
    }
    if let Some(view) = helia_mut(ed).views.get_mut(&buffer) {
        view.rendered = rendered;
    }
}

pub(crate) fn helia_view_target(ed: &Ed, buffer: BufferId) -> Result<Option<Target>, WireError> {
    let point = ed.buf(buffer)?.point();
    Ok(helia_view(ed, buffer)?.rendered.target_at(point).cloned())
}

/// The entry of the page shown, if it is an entry.
pub(crate) fn helia_view_entry_id(ed: &Ed, buffer: BufferId) -> Option<String> {
    match helia_ref(ed).views.get(&buffer)?.page.as_ref()? {
        Page::Entry(id) => Some(id.clone()),
        Page::Listing { .. } => None,
    }
}

/// `RET` (`helia-view-dwim`).
pub(crate) fn helia_view_dwim(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_view(ed, buffer)?.root.clone();
    match helia_view_target(ed, buffer)? {
        None => Err(helia_error("Nothing to follow here")),
        Some(Target::Path(p)) => {
            helia_find_file(ed, &crate::under_root(&root, &p)?)?;
            Ok(())
        }
        Some(Target::Url(url)) => ed.browse(&url).map(|_| ()),
        Some(Target::Def(_)) => helia_view_goto_definition(ed, buffer),
        Some(target) => {
            if let Some(page) = page_of(&target) {
                helia_view_go(ed, buffer, page);
            }
            Ok(())
        }
    }
}

/// `C-RET` and `e`: the source of the entry link at point, else of the page's entry.
pub(crate) fn helia_view_edit(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_view(ed, buffer)?.root.clone();
    let id = match helia_view_target(ed, buffer)? {
        Some(Target::Entry(id)) => id,
        _ => helia_view_entry_id(ed, buffer).ok_or_else(|| helia_error("Not on an entry"))?,
    };
    helia_visit(ed, &root, &id, None, |_, _| Ok(()));
    Ok(())
}

/// `gd`: on a definition of the footer, its `#let` in the entry's source; elsewhere as
/// `e` (`helia-view-goto-definition`).
pub(crate) fn helia_view_goto_definition(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let Some(Target::Def(name)) = helia_view_target(ed, buffer)? else {
        return helia_view_edit(ed, buffer);
    };
    let root = helia_view(ed, buffer)?.root.clone();
    let id = helia_view_entry_id(ed, buffer).ok_or_else(|| helia_error("Not on an entry page"))?;
    let entry = id.clone();
    helia_visit(ed, &root, &id, None, move |ed, source| {
        let text = ed.buf(source)?.text();
        match super::xref::find_let(&text, &name) {
            Some(pos) => ed.set_point(source, pos),
            None => {
                ed.set_message(format!("helia: no `#let {name}' in {entry}"));
                Ok(())
            }
        }
    });
    Ok(())
}

/// `TAB` and `S-TAB`: the start of the next or previous target.
pub(crate) fn helia_view_next_target(
    ed: &mut Ed,
    buffer: BufferId,
    forward: bool,
) -> Result<(), WireError> {
    let point = ed.buf(buffer)?.point();
    let view = helia_view(ed, buffer)?;
    let mut starts: Vec<usize> = view.rendered.targets.iter().map(|(s, _, _)| *s).collect();
    starts.sort_unstable();
    starts.dedup();
    let here = view.rendered.target_run(point).map(|(s, _)| s);
    let found = if forward {
        starts.into_iter().find(|s| *s > point)
    } else {
        starts
            .into_iter()
            .rev()
            .find(|s| *s < here.unwrap_or(point))
    };
    match found {
        Some(pos) => ed.set_point(buffer, pos),
        None => Err(helia_error("No more targets")),
    }
}

/// `C-o`/`H` and `L`: the previous or the next page.
pub(crate) fn helia_view_history(
    ed: &mut Ed,
    buffer: BufferId,
    back: bool,
) -> Result<(), WireError> {
    let view = helia_mut(ed)
        .views
        .get_mut(&buffer)
        .ok_or_else(|| helia_error("Not a helia view buffer"))?;
    let page = if back {
        view.back
            .pop()
            .ok_or_else(|| helia_error("No previous page"))?
    } else {
        view.forward
            .pop()
            .ok_or_else(|| helia_error("No next page"))?
    };
    if let Some(current) = view.page.take() {
        if back {
            push_history(&mut view.forward, current);
        } else {
            push_history(&mut view.back, current);
        }
    }
    helia_view_render(ed, buffer, page, false);
    Ok(())
}

/// `B`: the entries that link to the page's entry.
pub(crate) fn helia_view_backlinks(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let id = helia_view_entry_id(ed, buffer).ok_or_else(|| helia_error("Not on an entry page"))?;
    let page = Page::Listing {
        title: format!("Backlinks: {id}"),
        program: format!("?X -: link ?X {}", quote(&id)),
        link: Some(id),
    };
    helia_view_go(ed, buffer, page);
    Ok(())
}

pub(crate) fn install(ed: &mut Ed) {
    use Effect::{External, Local};
    const N: &str = HELIA_VIEW_NORMAL_LAYER;
    const E: &str = HELIA_VIEW_EMACS_LAYER;
    for layer in [HELIA_VIEW_LAYER, N, E] {
        ed.define_layer(layer, NODE_PRECEDENCE);
    }
    ed.define_command(
        Command::new(
            "helia-view-dwim",
            External,
            "Follow what is at point: an entry link to that entry here, an author, tag, status, \
             kind or date to the entries sharing it, the source path to its file, a definition to \
             its `#let', any other link to the browser.",
            here!(),
        )
        .keys(&[(N, "RET"), (E, "RET")])
        .run(|ed, inv| helia_view_dwim(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-view-edit",
            External,
            "Visit the source of the entry link at point, or else of the entry shown.",
            here!(),
        )
        .keys(&[(N, "C-RET"), (N, "e"), (E, "C-RET"), (E, "e")])
        .run(|ed, inv| helia_view_edit(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-view-goto-definition",
            External,
            "On a definition of the Definitions footer, go to its `#let' in the entry's source; \
             elsewhere visit the source like helia-view-edit.",
            here!(),
        )
        .keys(&[(N, "g d"), (E, "M-.")])
        .run(|ed, inv| helia_view_goto_definition(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-view-next-target",
            Local,
            "Move to the start of the next followable target.",
            here!(),
        )
        .keys(&[(N, "TAB"), (E, "TAB")])
        .run(|ed, inv| helia_view_next_target(ed, inv.buffer, true)),
    );
    ed.define_command(
        Command::new(
            "helia-view-previous-target",
            Local,
            "Move to the start of the previous followable target.",
            here!(),
        )
        .keys(&[(N, "S-TAB"), (E, "S-TAB")])
        .run(|ed, inv| helia_view_next_target(ed, inv.buffer, false)),
    );
    ed.define_command(
        Command::new(
            "helia-view-back",
            External,
            "Show the previous page of this view.",
            here!(),
        )
        .keys(&[(N, "C-o"), (N, "H"), (E, "l")])
        .run(|ed, inv| helia_view_history(ed, inv.buffer, true)),
    );
    ed.define_command(
        Command::new(
            "helia-view-forward",
            External,
            "Show the next page of this view.",
            here!(),
        )
        .keys(&[(N, "L"), (E, "r")])
        .run(|ed, inv| helia_view_history(ed, inv.buffer, false)),
    );
    ed.define_command(
        Command::new(
            "helia-view-backlinks",
            External,
            "List the entries that link to the entry shown.",
            here!(),
        )
        .keys(&[(N, "B"), (E, "b")])
        .run(|ed, inv| helia_view_backlinks(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-view-browse",
            External,
            "Open the entry shown in the browser, from `helia serve'.",
            here!(),
        )
        .keys(&[(N, "o"), (E, "o")])
        .run(|ed, inv| {
            let id = helia_view_entry_id(ed, inv.buffer)
                .ok_or_else(|| helia_error("Not on an entry page"))?;
            let url = helia_preview_url(ed, &id);
            ed.browse(&url).map(|_| ())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-view-refresh",
            External,
            "Render the page again.",
            here!(),
        )
        .keys(&[(N, "g r"), (E, "g")])
        .run(|ed, inv| {
            let page = helia_view(ed, inv.buffer)?
                .page
                .clone()
                .ok_or_else(|| helia_error("Nothing shown"))?;
            helia_view_render(ed, inv.buffer, page, true);
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-view-quit",
            Local,
            "Show in this window the buffer it showed before. The view stays.",
            here!(),
        )
        .keys(&[(N, "q"), (E, "q")])
        .run(|ed, _| ed.quit_window()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/helia#R19
    #[test]
    fn targets_lead_to_listings() {
        assert_eq!(
            page_of(&Target::Tag("a\"b".to_owned())),
            Some(Page::Listing {
                title: "Tag: a\"b".to_owned(),
                program: "?X -: tag ?X \"a\\\"b\"".to_owned(),
                link: None
            })
        );
        assert_eq!(
            page_of(&Target::Entry("x".to_owned())),
            Some(Page::Entry("x".to_owned()))
        );
        assert_eq!(page_of(&Target::Url("u".to_owned())), None);
        let html = listing_html(
            "Tag: t",
            &[json!({"X": {"id": "me-1", "title": "<One>"}})],
            Some("ada"),
        );
        let r = html::render(&html);
        assert_eq!(r.text, "Tag: t\n\nada\n\n1 entry\n\n• <One> me-1");
    }
}
