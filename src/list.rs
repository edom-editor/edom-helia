//! The list buffers: entries and todos with their status, due date and priority
//! (`helia-notes-list-mode`), and the rows of a query or of backlinks (`helia-rows-mode`).
//!
//! Like a dired listing (DIRED-0001) the buffer is read-only and written without a
//! transaction. Its text is made of the version control buffers' sections
//! ([`edom_api::section`]): a header, a line of column names, and a section per row; a list
//! grouped by tag has a foldable section per tag with its rows inside. Each row's section
//! key says which row it is, so the commands find the entry and the cell at point.

use crate::view::helia_view_entry;
use crate::{
    helia_call, helia_entries, helia_fail, helia_mut, helia_project, helia_read_kind, helia_record,
    helia_ref, helia_socket_of, helia_visit,
};
use std::path::{Path, PathBuf};

use edom_protocol::{BufferId, Effect, WireError};
use serde_json::{json, Value};

use super::{helia_error, row_entry_ref, Entry, TODO_STATUSES};
use edom_api::here;
use edom_api::section::Line;
use edom_api::tabulated::{
    Cell, Column, Entry as TableEntry, PrintPoint, Row as TableRow, Sort, TabulatedList,
};
use edom_api::Command;
use edom_api::Direction;
use edom_api::Ed;
use edom_api::NODE_PRECEDENCE;
use edom_api::{AfterPrompt, Candidate, Prompt};

/// The layer of every helia list buffer, in every input state.
pub const HELIA_LIST_LAYER: &str = "helia-list";
/// Its evil normal-state keys (helia-notes.el's `evil-define-key*`).
pub const HELIA_LIST_NORMAL_LAYER: &str = "helia-list/normal";
/// Its keys when evil is off.
pub const HELIA_LIST_EMACS_LAYER: &str = "helia-list/emacs";

/// Tags that do not make a group (`helia-notes-ungrouped-tags`), besides `status-*`.
const UNGROUPED_TAGS: [&str; 5] = ["private", "draft", "todo", "done", "icebox"];

pub(crate) mod face {
    pub const TITLE: &str = edom_api::section::face::HEADING;
    pub const HINT: &str = edom_api::section::face::DIM;
    pub const COLUMNS: &str = edom_api::section::face::DIM;
    pub const GROUP: &str = "keyword";
    pub const PENDING: &str = "number";
    pub const IN_PROGRESS: &str = "function";
    pub const CLOSED: &str = edom_api::section::face::DIM;
    pub const ID: &str = "comment";
}

/// Which entries a list shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Filter {
    /// Open todos: pending or in progress.
    Active,
    /// Todos of any status.
    AnyTodo,
    Status(String),
    Kind(String),
    Tag(String),
    Priority(String),
    Due(String),
    Both(Box<Filter>, Box<Filter>),
}

impl Filter {
    fn keeps(&self, row: &Row) -> bool {
        match self {
            Filter::Active => matches!(row.status.as_deref(), Some("pending" | "in-progress")),
            Filter::AnyTodo => row.status.is_some(),
            Filter::Status(s) => row.status.as_deref() == Some(s.as_str()),
            Filter::Kind(k) => row.entry.kind == *k,
            Filter::Tag(t) => row.entry.tags.contains(t),
            Filter::Priority(p) => row.priority.as_deref() == Some(p.as_str()),
            Filter::Due(d) => row.due.as_deref() == Some(d.as_str()),
            Filter::Both(a, b) => a.keeps(row) && b.keeps(row),
        }
    }
}

/// An entry with its todo status, due date and priority (`helia-notes--rows`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Row {
    pub entry: Entry,
    pub status: Option<String>,
    pub due: Option<String>,
    pub priority: Option<String>,
}

/// What a list buffer shows.
#[derive(Debug, Clone)]
pub(crate) enum Content {
    /// Entries of the project that pass a filter.
    Entries {
        title: String,
        filter: Filter,
        grouped: bool,
        rows: Vec<Row>,
    },
    /// The rows of a query, with a column for each of the first row's keys.
    Rows { rows: Vec<Value> },
}

#[derive(Debug, Clone)]
pub(crate) struct List {
    pub root: PathBuf,
    pub content: Content,
    pub loaded: bool,
}

/// `(name, width)` of the columns of an entry list (`helia-notes-list-refresh`).
const ENTRY_COLUMNS: [(&str, usize); 6] = [
    ("Due", 11),
    ("Status", 12),
    ("Prio", 7),
    ("Kind", 11),
    ("Title", 60),
    ("ID", 14),
];

fn status_face(status: &str) -> Option<&'static str> {
    match status {
        "pending" => Some(face::PENDING),
        "in-progress" => Some(face::IN_PROGRESS),
        "done" | "cancelled" => Some(face::CLOSED),
        _ => None,
    }
}

/// The tags of `row` that make groups, or `Other` (`helia-notes--group-of`).
fn groups_of(row: &Row) -> Vec<String> {
    let groups: Vec<String> = row
        .entry
        .tags
        .iter()
        .filter(|t| !UNGROUPED_TAGS.contains(&t.as_str()) && !t.starts_with("status-"))
        .cloned()
        .collect();
    if groups.is_empty() {
        vec!["Other".to_owned()]
    } else {
        groups
    }
}

fn entry_cells(row: &Row) -> TableEntry {
    let status = row.status.clone().unwrap_or_default();
    let closed = matches!(status.as_str(), "done" | "cancelled");
    TableEntry::new(
        row.entry.id.clone(),
        vec![
            Cell::from(row.due.clone().unwrap_or_default()),
            Cell::new(status.clone(), status_face(&status)),
            Cell::from(row.priority.clone().unwrap_or_default()),
            Cell::from(row.entry.kind.clone()),
            Cell::new(row.entry.title.clone(), closed.then_some(face::CLOSED)),
            Cell::new(row.entry.id.clone(), Some(face::ID)),
        ],
    )
}

/// Order by due date, undated last (`helia-notes--due<`).
fn due_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.is_empty(), b.is_empty()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Greater,
        (false, true) => std::cmp::Ordering::Less,
        (false, false) => a.cmp(b),
    }
}

/// Groups in their order: by name, case aside, `Other` last.
fn group_order(a: &str, b: &str) -> std::cmp::Ordering {
    match (a, b) {
        _ if a == b => std::cmp::Ordering::Equal,
        ("Other", _) => std::cmp::Ordering::Greater,
        (_, "Other") => std::cmp::Ordering::Less,
        _ => a.to_lowercase().cmp(&b.to_lowercase()),
    }
}

impl List {
    pub(crate) fn new(root: &Path, content: Content) -> List {
        List {
            root: root.to_owned(),
            content,
            loaded: false,
        }
    }

    fn title(&self) -> String {
        match &self.content {
            Content::Entries { title, .. } => title.clone(),
            Content::Rows { .. } => "Rows".to_owned(),
        }
    }

    /// The table's columns: an entry list's sorts by due date, undated last.
    fn columns(&self) -> Vec<Column> {
        match &self.content {
            Content::Entries { .. } => ENTRY_COLUMNS
                .iter()
                .map(|(n, w)| {
                    let column = Column::new(*n, *w);
                    match *n {
                        "Due" => column.sort(Sort::By(due_order)),
                        _ => column,
                    }
                })
                .collect(),
            Content::Rows { rows } => match rows.first().and_then(Value::as_object) {
                Some(first) => first.keys().map(|k| Column::new(k.clone(), 24)).collect(),
                None => vec![Column::new("Result", 60)],
            },
        }
    }

    /// The table's rows, a grouped list's in its groups' order.
    fn entries(&self) -> Vec<TableEntry> {
        match &self.content {
            Content::Entries {
                filter,
                grouped,
                rows,
                ..
            } => {
                let mut out: Vec<TableEntry> = rows
                    .iter()
                    .filter(|r| filter.keeps(r))
                    .flat_map(|r| {
                        let groups = if *grouped {
                            groups_of(r).into_iter().map(Some).collect()
                        } else {
                            vec![None]
                        };
                        groups.into_iter().map(move |group| TableEntry {
                            group,
                            ..entry_cells(r)
                        })
                    })
                    .collect();
                out.sort_by(|a, b| match (&a.group, &b.group) {
                    (Some(x), Some(y)) => group_order(x, y),
                    _ => std::cmp::Ordering::Equal,
                });
                out
            }
            Content::Rows { rows } => {
                let keys: Vec<String> = rows
                    .first()
                    .and_then(Value::as_object)
                    .map(|o| o.keys().cloned().collect())
                    .unwrap_or_default();
                rows.iter()
                    .map(|row| TableEntry {
                        id: row_entry_ref(row),
                        cells: keys
                            .iter()
                            .map(|k| {
                                Cell::from(row.get(k).map(super::display_text).unwrap_or_default())
                            })
                            .collect(),
                        ..TableEntry::default()
                    })
                    .collect()
            }
        }
    }

    /// The list as the core prints it: a title, the column names, the rows (in groups
    /// for a grouped list); an entry list in due order until sorted otherwise.
    fn table(&self) -> TabulatedList {
        let mut title = Line::new();
        title.push(" ", None);
        title.push(self.title(), Some(face::TITLE));
        let entries = matches!(self.content, Content::Entries { .. });
        if entries {
            title.push(
                "   RET follow  C-RET source  o other window  p preview  t cycle  ft/fs narrow  gt group  gu unlisted  gr refresh",
                Some(face::HINT),
            );
        }
        TabulatedList {
            format: self.columns(),
            entries: self.entries(),
            padding: 1,
            preamble: vec![title],
            header: Some(Some(face::COLUMNS)),
            placeholder: (!self.loaded).then(|| (Line::of(" Loading…", Some(face::HINT)), true)),
            group_face: Some(face::GROUP),
            default_sort: entries.then_some(0),
            ..TabulatedList::default()
        }
    }
}
/// Methods of this module on the editor (the package's interface).
pub trait HeliaList {
    fn is_helia_list(&self, buffer: BufferId) -> bool;
}

impl HeliaList for Ed<'_> {
    /// Whether `buffer` is a helia list.
    fn is_helia_list(&self, buffer: BufferId) -> bool {
        helia_ref(self).lists.contains_key(&buffer)
    }
}

pub(crate) fn helia_list<'e>(ed: &'e Ed<'_>, buffer: BufferId) -> Result<&'e List, WireError> {
    helia_ref(ed)
        .lists
        .get(&buffer)
        .ok_or_else(|| helia_error("Not a helia list buffer"))
}

/// The entry of the row at point in a list buffer.
pub(crate) fn helia_list_id_at_point(ed: &Ed, buffer: BufferId) -> Option<String> {
    helia_ref(ed).lists.get(&buffer)?;
    ed.tabulated_list_get_id(buffer)
}

pub(crate) fn helia_list_line(ed: &Ed, buffer: BufferId) -> Result<(usize, usize), WireError> {
    let leaf = ed.buf(buffer)?;
    let line = leaf.line_of(leaf.point());
    Ok((line, leaf.point() - leaf.line_start(line)))
}

/// Show the entries passing `filter` in the list buffer named after `title`
/// (`helia-notes--show-list`).
pub(crate) fn helia_show_list(
    ed: &mut Ed,
    root: &Path,
    title: &str,
    filter: Filter,
    grouped: bool,
) -> Result<BufferId, WireError> {
    let content = Content::Entries {
        title: title.to_owned(),
        filter,
        grouped,
        rows: Vec::new(),
    };
    let name = format!("*helia: {title}*");
    let id = helia_list_buffer(ed, root, &name, content)?;
    helia_list_refresh(ed, id)?;
    Ok(id)
}

/// Show query `rows` in a table buffer named `name` (`helia--show-rows`).
pub(crate) fn helia_show_rows(
    ed: &mut Ed,
    root: &Path,
    rows: Vec<Value>,
    name: &str,
) -> Result<BufferId, WireError> {
    let id = helia_list_buffer(ed, root, name, Content::Rows { rows })?;
    if let Some(list) = helia_mut(ed).lists.get_mut(&id) {
        list.loaded = true;
    }
    helia_list_render(ed, id, false);
    Ok(id)
}

/// The list buffer named `name` in this workspace, made if there is none, showing
/// `content`, made current.
pub(crate) fn helia_list_buffer(
    ed: &mut Ed,
    root: &Path,
    name: &str,
    content: Content,
) -> Result<BufferId, WireError> {
    let workspace = ed.current_workspace();
    let existing = helia_ref(ed)
        .lists
        .keys()
        .copied()
        .filter(|id| {
            ed.buffer_name(*id) == Some(name) && ed.buffer_workspace(*id) == Some(workspace)
        })
        .min();
    let id = match existing {
        Some(id) => id,
        None => {
            let id = ed.create_text_node(workspace, name, "")?;
            ed.set_buffer_read_only(id, true)?;
            id
        }
    };
    let list = List::new(root, content);
    helia_mut(ed).lists.insert(id, list);
    helia_list_render(ed, id, false);
    ed.switch_to_buffer(id)?;
    Ok(id)
}

/// Write the text of a list (`tabulated-list-print`). With `keep`, point stays on the
/// same line; else it goes to the first row.
pub(crate) fn helia_list_render(ed: &mut Ed, buffer: BufferId, keep: bool) {
    let Some(list) = helia_ref(ed).lists.get(&buffer) else {
        return;
    };
    let table = list.table();
    let point = if keep {
        PrintPoint::Line
    } else {
        PrintPoint::First
    };
    let _ = ed.tabulated_list_print(buffer, table, point);
}

/// Read a list's rows again (`helia-notes-list-refresh`): one `entries.list` with each
/// entry's status, due date and priority.
pub(crate) fn helia_list_refresh(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let list = helia_list(ed, buffer)?;
    if !matches!(list.content, Content::Entries { .. }) {
        return Ok(());
    }
    let root = list.root.clone();
    let params = json!({ "fields": ["status", "due", "priority"] });
    helia_call(ed, &root, "entries.list", params, move |ed, reply| {
        let listed = match reply {
            Ok(v) => v,
            Err(message) => return helia_fail(ed, message),
        };
        let rows: Vec<Row> = rows_of(&listed)
            .into_iter()
            .filter(|r| helia_ref(ed).show_unlisted || !helia_ref(ed).unlisted(&r.entry))
            .collect();
        let Some(list) = helia_mut(ed).lists.get_mut(&buffer) else {
            return;
        };
        if let Content::Entries { rows: old, .. } = &mut list.content {
            *old = rows;
        }
        let keep = list.loaded;
        list.loaded = true;
        helia_list_render(ed, buffer, keep);
    });
    Ok(())
}

/// Refresh every entry list (after a status, tag or priority changed).
pub(crate) fn helia_lists_refresh(ed: &mut Ed) {
    let mut ids: Vec<BufferId> = helia_ref(ed).lists.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        let _ = helia_list_refresh(ed, id);
    }
}

/// `RET` (`helia-notes-list-dwim`): on a tag, status, kind, priority or due date, list
/// the entries sharing it; elsewhere preview the row's entry. In a table of query rows,
/// preview the entry the row refers to (`helia-rows-preview-entry`).
pub(crate) fn helia_list_dwim(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let (line, _) = helia_list_line(ed, buffer)?;
    let list = helia_list(ed, buffer)?;
    let root = list.root.clone();
    let group = match ed.tabulated_list_row(buffer, line) {
        Some(TableRow::Group(group)) => Some(group),
        _ => None,
    };
    if let Some(tag) = group.filter(|t| t != "Other") {
        helia_show_list(ed, &root, &format!("Tag: {tag}"), Filter::Tag(tag), false)?;
        return Ok(());
    }
    let rows = matches!(list.content, Content::Rows { .. });
    let cell = ed
        .tabulated_list_cell(buffer)
        .and_then(|(i, text)| Some((ed.tabulated_list(buffer)?.format.get(i)?.name.clone(), text)));
    let id = ed.tabulated_list_get_id(buffer).ok_or_else(|| {
        helia_error(if rows {
            "helia: no entry reference in this row"
        } else {
            "No entry on this line"
        })
    })?;
    if !rows {
        let by = match cell {
            Some((name, value)) if !value.is_empty() => match name.as_str() {
                "Status" => Some((format!("Status: {value}"), Filter::Status(value))),
                "Kind" => Some((format!("Kind: {value}"), Filter::Kind(value))),
                "Prio" => Some((format!("Priority: {value}"), Filter::Priority(value))),
                "Due" => Some((format!("Due: {value}"), Filter::Due(value))),
                _ => None,
            },
            _ => None,
        };
        if let Some((title, filter)) = by {
            helia_show_list(ed, &root, &title, filter, false)?;
            return Ok(());
        }
        helia_record(ed, &id);
    }
    let socket = helia_socket_of(ed, &root);
    if !rows || ed.files().metadata(&socket).is_ok() {
        helia_view_entry(ed, &root, &id, None);
    } else {
        helia_visit(ed, &root, &id, None, |_, _| Ok(()));
    }
    Ok(())
}

/// `C-RET` and `o`: visit the row's entry, here or in another window.
pub(crate) fn helia_list_open(
    ed: &mut Ed,
    buffer: BufferId,
    other_window: bool,
) -> Result<(), WireError> {
    let root = helia_list(ed, buffer)?.root.clone();
    let id =
        helia_list_id_at_point(ed, buffer).ok_or_else(|| helia_error("No entry on this line"))?;
    if other_window {
        let window = helia_other_window(ed)?;
        ed.select_window(window)?;
    }
    helia_visit(ed, &root, &id, None, |_, _| Ok(()));
    Ok(())
}

/// Another window to show something in: one already there, else a new one below.
pub(crate) fn helia_other_window(ed: &mut Ed) -> Result<edom_api::WindowId, WireError> {
    let selected = ed.selected_window();
    if let Some(other) = ed.windows().into_iter().find(|w| *w != selected) {
        return Ok(other);
    }
    ed.split_window(selected, Direction::Down, None)
}

/// `p`: preview the row's entry in a window on the right, keeping this one selected
/// (`helia-notes-list-preview`).
pub(crate) fn helia_list_preview(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_list(ed, buffer)?.root.clone();
    let id =
        helia_list_id_at_point(ed, buffer).ok_or_else(|| helia_error("No entry on this line"))?;
    helia_view_entry(ed, &root, &id, Some(buffer));
    Ok(())
}

/// `gt`: group the rows by tag, or stop.
pub(crate) fn helia_list_toggle_grouping(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let list = helia_mut(ed)
        .lists
        .get_mut(&buffer)
        .ok_or_else(|| helia_error("Not a helia list buffer"))?;
    if let Content::Entries { grouped, .. } = &mut list.content {
        *grouped = !*grouped;
    }
    helia_list_render(ed, buffer, false);
    Ok(())
}

/// `ft` and `fs`: keep only the rows that also pass `filter`, and say so in the title
/// and the buffer's name.
pub(crate) fn helia_list_narrow(
    ed: &mut Ed,
    buffer: BufferId,
    filter: Filter,
    what: &str,
) -> Result<(), WireError> {
    let list = helia_mut(ed)
        .lists
        .get_mut(&buffer)
        .ok_or_else(|| helia_error("Not a helia list buffer"))?;
    let Content::Entries {
        title, filter: old, ..
    } = &mut list.content
    else {
        return Err(helia_error("Not a helia entry list"));
    };
    *title = format!("{title} [{what}]");
    *old = Filter::Both(Box::new(old.clone()), Box::new(filter));
    let name = format!("*helia: {title}*");
    ed.rename_node(buffer, &name);
    helia_list_render(ed, buffer, false);
    Ok(())
}

/// `s`: sort by the column at point; again on the same column, the other way
/// (`tabulated-list-sort`).
pub(crate) fn helia_list_sort(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    helia_list(ed, buffer)?;
    let (name, reversed) = ed.tabulated_list_sort(buffer)?;
    ed.set_message(format!(
        "Sorted by {name}{}",
        if reversed { ", reversed" } else { "" }
    ));
    Ok(())
}

/// `TAB` on a group: fold it or show it again.
pub(crate) fn helia_list_fold(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    helia_list(ed, buffer)?;
    ed.tabulated_list_fold(buffer)
}

/// The rows of `entries.list`'s answer, with the fields asked for: status, due date (its
/// first 10 characters) and priority; an empty one is none.
fn rows_of(listed: &Value) -> Vec<Row> {
    let field = |row: &Value, name: &str| {
        row.get("fields")
            .and_then(|f| f.get(name))
            .map(super::display_text)
            .filter(|v| !v.is_empty())
    };
    listed
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            Some(Row {
                entry: Entry::from_json(row)?,
                status: field(row, "status"),
                due: field(row, "due").map(|d| d.chars().take(10).collect()),
                priority: field(row, "priority"),
            })
        })
        .collect()
}

pub(crate) fn install(ed: &mut Ed) {
    use Effect::{External, Local};
    const N: &str = HELIA_LIST_NORMAL_LAYER;
    const E: &str = HELIA_LIST_EMACS_LAYER;
    for layer in [HELIA_LIST_LAYER, N, E] {
        ed.define_layer(layer, NODE_PRECEDENCE);
    }
    ed.define_command(
        Command::new(
            "helia-notes-list-dwim",
            External,
            "Follow what is at point: on a tag group, status, kind, priority or due date, list \
             the entries sharing it; elsewhere preview the row's entry in a view buffer.",
            here!(),
        )
        .keys(&[(N, "RET"), (E, "RET")])
        .run(|ed, inv| helia_list_dwim(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-open",
            External,
            "Visit the source of the row's entry.",
            here!(),
        )
        .keys(&[(N, "C-RET"), (E, "C-RET")])
        .run(|ed, inv| helia_list_open(ed, inv.buffer, false)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-open-other-window",
            External,
            "Visit the source of the row's entry in another window.",
            here!(),
        )
        .keys(&[(N, "o"), (E, "o")])
        .run(|ed, inv| helia_list_open(ed, inv.buffer, true)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-preview",
            External,
            "Preview the row's entry in a window on the right; this window stays selected.",
            here!(),
        )
        .keys(&[(N, "p"), (E, "p")])
        .run(|ed, inv| helia_list_preview(ed, inv.buffer)),
    );
    ed.keys(
        N,
        &[
            ("t", "helia-notes-cycle-status"),
            ("g u", "helia-notes-toggle-unlisted"),
        ],
    )
    .expect("valid");
    ed.keys(E, &[("t", "helia-notes-cycle-status")])
        .expect("valid");
    ed.define_command(
        Command::new(
            "helia-notes-list-refresh",
            External,
            "Read the list again from the project.",
            here!(),
        )
        .keys(&[(N, "g r"), (E, "g")])
        .run(|ed, inv| helia_list_refresh(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-toggle-grouping",
            Local,
            "Group the rows by tag, or stop. A group folds with TAB.",
            here!(),
        )
        .keys(&[(N, "g t")])
        .run(|ed, inv| helia_list_toggle_grouping(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-narrow-tag",
            Local,
            "Keep only the rows tagged with a tag read in the minibuffer.",
            here!(),
        )
        .keys(&[(N, "f t")])
        .run(|ed, inv| {
            let buffer = inv.buffer;
            let tags = match &helia_list(ed, buffer)?.content {
                Content::Entries { rows, .. } => {
                    let entries: Vec<Entry> = rows.iter().map(|r| r.entry.clone()).collect();
                    super::all_tags(&entries)
                }
                Content::Rows { .. } => Vec::new(),
            };
            ed.prompt(
                Prompt::call("Tag: ", move |ed, tag| {
                    helia_list_narrow(ed, buffer, Filter::Tag(tag.to_owned()), tag)?;
                    Ok(AfterPrompt::Done)
                })
                .candidates(tags.into_iter().map(Candidate::new).collect())
                .sorted_by_use("helia-tags"),
            )
        }),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-narrow-status",
            Local,
            "Keep only the rows whose todo status is one read in the minibuffer.",
            here!(),
        )
        .keys(&[(N, "f s")])
        .run(|ed, inv| {
            let buffer = inv.buffer;
            helia_list(ed, buffer)?;
            ed.prompt(
                Prompt::call("Status: ", move |ed, status| {
                    helia_list_narrow(ed, buffer, Filter::Status(status.to_owned()), status)?;
                    Ok(AfterPrompt::Done)
                })
                .candidates(TODO_STATUSES.iter().map(|s| Candidate::new(*s)).collect())
                .require_match(true),
            )
        }),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-sort",
            Local,
            "Sort the rows by the column at point; again on the same column, the other way.",
            here!(),
        )
        .keys(&[(N, "s"), (E, "S")])
        .run(|ed, inv| helia_list_sort(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-fold",
            Local,
            "Fold the tag group at point to its heading, or show it again.",
            here!(),
        )
        .keys(&[(N, "TAB"), (E, "TAB")])
        .run(|ed, inv| helia_list_fold(ed, inv.buffer)),
    );
    ed.define_command(
        Command::new(
            "helia-notes-list-quit",
            Local,
            "Show in this window the buffer it showed before. The list stays.",
            here!(),
        )
        .keys(&[(N, "q"), (E, "q")])
        .run(|ed, _| ed.quit_window()),
    );

    let lists: [(&str, &str, Filter, bool); 6] = [
        ("helia-notes-agenda", "Agenda", Filter::Active, false),
        ("helia-notes-query-todos", "Todos", Filter::Active, true),
        (
            "helia-notes-query-pending",
            "Pending",
            Filter::Status("pending".to_owned()),
            false,
        ),
        (
            "helia-notes-query-in-progress",
            "In progress",
            Filter::Status("in-progress".to_owned()),
            false,
        ),
        (
            "helia-notes-query-all-todos",
            "All todos",
            Filter::AnyTodo,
            false,
        ),
        (
            "helia-notes-query-definitions",
            "Definitions",
            Filter::Kind("definition".to_owned()),
            false,
        ),
    ];
    for (name, title, filter, grouped) in lists {
        let doc = match name {
            "helia-notes-agenda" => "Open todos, soonest due first.",
            "helia-notes-query-todos" => "Open todos grouped by tag (`gt' toggles grouping).",
            "helia-notes-query-pending" => "Pending todos.",
            "helia-notes-query-in-progress" => "Todos in progress.",
            "helia-notes-query-all-todos" => "Every todo, whatever its status.",
            _ => "Entries of the `definition' kind.",
        };
        ed.define_command(
            Command::new(name, External, doc, here!()).run(move |ed, inv| {
                let root = helia_project(ed, inv.buffer)?;
                helia_show_list(ed, &root, title, filter.clone(), grouped)?;
                Ok(())
            }),
        );
    }
    ed.define_command(
        Command::new(
            "helia-notes-query-by-tag",
            External,
            "Entries with a tag read in the minibuffer.",
            here!(),
        )
        .run(|ed, inv| {
            let root = helia_project(ed, inv.buffer)?;
            let at = root.clone();
            helia_entries(ed, &root, move |ed, entries| {
                let at = at.clone();
                let p = Prompt::call("Tag: ", move |ed, tag| {
                    helia_show_list(
                        ed,
                        &at,
                        &format!("Tag: {tag}"),
                        Filter::Tag(tag.to_owned()),
                        false,
                    )?;
                    Ok(AfterPrompt::Done)
                })
                .candidates(
                    super::all_tags(&entries)
                        .into_iter()
                        .map(Candidate::new)
                        .collect(),
                )
                .sorted_by_use("helia-tags");
                if let Err(e) = ed.prompt(p) {
                    helia_fail(ed, e.message);
                }
            });
            Ok(())
        }),
    );
    ed.define_command(
        Command::new(
            "helia-notes-query-by-kind",
            External,
            "Entries of a kind read in the minibuffer.",
            here!(),
        )
        .run(|ed, inv| {
            let root = helia_project(ed, inv.buffer)?;
            let at = root.clone();
            helia_read_kind(ed, &root, "note", move |ed, kind| {
                helia_show_list(ed, &at, &format!("Kind: {kind}"), Filter::Kind(kind), false)?;
                Ok(())
            });
            Ok(())
        }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use edom_api::section::Rendered;

    /// A list as the core prints it, read as the commands read it.
    struct Printed {
        table: TabulatedList,
        rendered: Rendered<TableRow>,
    }

    fn printed(list: &List) -> Printed {
        let table = list.table();
        let rendered =
            edom_api::section::render(&table.sections(), &std::collections::HashMap::new());
        Printed { table, rendered }
    }

    impl Printed {
        fn entry(&self, line: usize) -> Option<&TableEntry> {
            match self.rendered.heading_at(line)?.thing {
                TableRow::Entry(i) => self.table.entries.get(i),
                _ => None,
            }
        }

        fn id_at(&self, line: usize) -> Option<String> {
            self.entry(line)?.id.clone()
        }

        fn cell_at(&self, line: usize, column: usize) -> Option<(String, String)> {
            let i = self.table.column_at(column)?;
            Some((
                self.table.format[i].name.clone(),
                self.entry(line)?.cells.get(i)?.text.trim().to_owned(),
            ))
        }

        fn group_at(&self, line: usize) -> Option<String> {
            match &self.rendered.heading_at(line)?.thing {
                TableRow::Group(g) => Some(g.clone()),
                _ => None,
            }
        }
    }

    fn row(id: &str, tags: &[&str], status: Option<&str>, due: Option<&str>) -> Row {
        Row {
            entry: Entry {
                id: id.to_owned(),
                title: format!("T {id}"),
                kind: "todo".to_owned(),
                tags: tags.iter().map(|t| (*t).to_owned()).collect(),
                ..Entry::default()
            },
            status: status.map(str::to_owned),
            due: due.map(str::to_owned),
            priority: None,
        }
    }

    // spec: packages/helia#R18
    #[test]
    fn entry_lists_sort_by_due_date_and_group_by_tag() {
        let rows = vec![
            row("a", &["math", "todo"], Some("pending"), None),
            row("b", &[], Some("in-progress"), Some("2026-01-02")),
            row("c", &["math"], Some("done"), Some("2026-01-01")),
        ];
        let mut list = List::new(
            Path::new("/p"),
            Content::Entries {
                title: "Agenda".to_owned(),
                filter: Filter::Active,
                grouped: false,
                rows: rows.clone(),
            },
        );
        list.loaded = true;
        let p = printed(&list);
        let lines: Vec<&str> = p.rendered.text.lines().collect();
        assert!(lines[0].starts_with(" Agenda   RET follow"));
        assert!(lines[1].starts_with(" Due         Status       Prio"));
        assert!(
            lines[2].starts_with(" 2026-01-02  in-progress"),
            "{lines:?}"
        );
        assert!(lines[3].starts_with("             pending"));
        assert_eq!(lines.len(), 4, "done is not active");
        assert_eq!(
            p.cell_at(2, 14),
            Some(("Status".to_owned(), "in-progress".to_owned()))
        );
        assert_eq!(p.cell_at(3, 1), Some(("Due".to_owned(), String::new())));
        assert_eq!(p.id_at(3).as_deref(), Some("a"));

        list.content = Content::Entries {
            title: "Todos".to_owned(),
            filter: Filter::AnyTodo,
            grouped: true,
            rows,
        };
        let p = printed(&list);
        let lines: Vec<&str> = p.rendered.text.lines().collect();
        assert_eq!(lines[2], "math");
        assert!(lines[3].starts_with(" 2026-01-01  done"));
        assert!(lines[4].starts_with("             pending"));
        assert_eq!(lines[5], "Other");
        assert_eq!(p.group_at(2).as_deref(), Some("math"));
        assert_eq!(p.group_at(5).as_deref(), Some("Other"));
    }

    // spec: packages/helia#R18, packages/helia#R20
    #[test]
    fn query_rows_have_a_column_per_key() {
        let mut list = List::new(
            Path::new("/p"),
            Content::Rows {
                rows: vec![json!({"X": {"id": "me-1", "title": "One"}, "D": "2026"})],
            },
        );
        list.loaded = true;
        let p = printed(&list);
        let lines: Vec<&str> = p.rendered.text.lines().collect();
        assert_eq!(lines[0], " Rows");
        // Columns in the order the daemon sent the keys (serde_json keeps it, LSP-0009).
        assert!(lines[1].starts_with(" X "), "{lines:?}");
        assert!(lines[2].contains("One"));
        assert_eq!(p.id_at(2).as_deref(), Some("me-1"));
    }

    // spec: packages/helia#R66
    #[test]
    fn a_cell_with_a_line_break_stays_on_its_row() {
        let mut list = List::new(
            Path::new("/p"),
            Content::Rows {
                rows: vec![
                    json!({"X": {"id": "me-1", "title": "One\nInjected"}, "D": "a\r\tb\u{1b}"}),
                    json!({"X": {"id": "me-2", "title": "Two"}, "D": "c"}),
                ],
            },
        );
        list.loaded = true;
        let p = printed(&list);
        let lines: Vec<&str> = p.rendered.text.lines().collect();
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert!(lines[2].contains("One Injected"), "{lines:?}");
        assert!(lines[2].contains("a  b"), "{lines:?}");
        assert_eq!(p.id_at(2).as_deref(), Some("me-1"));
        assert_eq!(p.id_at(3).as_deref(), Some("me-2"));
    }

    // spec: packages/helia#R18, packages/helia#R67
    #[test]
    fn rows_have_the_fields_entries_list_gives() {
        let listed = json!([
            {"id": "t", "title": "T", "kind": "todo", "tags": [],
             "fields": {"status": "pending", "due": "2026-03-04T10:00", "priority": "high"}},
            {"id": "n", "title": "N", "kind": "note", "tags": [], "fields": {"due": ""}},
        ]);
        let rows = rows_of(&listed);
        assert_eq!(rows[0].status.as_deref(), Some("pending"));
        assert_eq!(rows[0].due.as_deref(), Some("2026-03-04"));
        assert_eq!(rows[0].priority.as_deref(), Some("high"));
        assert_eq!((rows[1].status.clone(), rows[1].due.clone()), (None, None));
    }
}
