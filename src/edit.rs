//! Editing an entry's header in its buffer (HEL-0016): `helia-notes-add-tag` and
//! `helia-notes-set-visibility`. The daemon's `meta.edit` says, from the buffer's text,
//! which bytes to replace (helia reads the header on its syntax tree; nothing here parses
//! it); the edits are made as one transaction, so unsaved text survives and one undo
//! reverts them. The tags `add-tag` completes over are the kept entries' (the index,
//! HEL-0011): the prompt opens at once on them and takes the fresh list when it comes.
//! `helia-format-buffer` is `helia lsp`'s formatting (helia-fmt), through the lsp package.

use crate::index::{helia_index_get, Indexed};
use crate::list::helia_lists_refresh;
use crate::prelude::*;
use crate::{
    all_tags, helia_call, helia_current, helia_entry_of_buffer, helia_entry_path, helia_error,
    helia_fail, helia_project, helia_ref, Entry,
};
use std::path::Path;

use edom_protocol::{BufferId, TxnSource, WireError};
use serde_json::{json, Value};

use edom_api::{AfterPrompt, Candidate, Ed, Prompt};
use edom_lsp::Lsp;

/// The visibility levels of helia's notes, lowest first (helia's `visibility_le`:
/// public < shared < collab < private; `agent` is below `private` only).
pub const VISIBILITY_LEVELS: [&str; 5] = ["public", "shared", "collab", "private", "agent"];

/// The tags of the kept entries of `root`, if a list has arrived.
fn kept_tags(ed: &Ed, root: &Path) -> Option<Vec<String>> {
    let index = helia_ref(ed).index.get(root).filter(|i| i.loaded)?;
    Some(tags_of(&index.entries))
}

fn tags_of(entries: &[Indexed]) -> Vec<String> {
    let entries: Vec<Entry> = entries.iter().map(|i| i.entry.clone()).collect();
    all_tags(&entries)
}

fn tag_candidates(tags: &[String]) -> (Vec<Candidate>, Vec<String>) {
    (
        tags.iter().map(Candidate::new).collect(),
        tags.iter().map(|t| t.to_lowercase()).collect(),
    )
}

/// `helia-notes-add-tag`: add a tag to the current entry (or the list row's), completing
/// over the project's tags. The prompt opens at once on the tags kept; they are fetched
/// again in the background when they may be out of date.
pub(crate) fn helia_notes_add_tag(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    let root = helia_project(ed, buffer)?;
    let kept = kept_tags(ed, &root);
    let prompt = if kept.is_some() {
        "Tag: "
    } else {
        "Tag (loading): "
    };
    let at = root.clone();
    let p = Prompt::call(prompt, move |ed, tag| {
        let tag = tag.trim().to_owned();
        if tag.is_empty() {
            return Ok(AfterPrompt::Done);
        }
        let shown = tag.clone();
        helia_header_edit(ed, buffer, &at, json!({ "add_tag": tag }), move |answer| {
            if edits_of(answer).is_empty() {
                format!("helia: already tagged {shown}")
            } else {
                format!("helia: tagged {shown}")
            }
        });
        Ok(AfterPrompt::Done)
    })
    .candidates(
        kept.clone()
            .unwrap_or_default()
            .iter()
            .map(Candidate::new)
            .collect(),
    )
    .sorted_by_use("helia-tags");
    ed.prompt(p)?;
    if kept.is_none() || !ed.helia_index_current(&root) {
        let serial = ed.minibuffer().map(|m| m.serial());
        helia_index_get(ed, &root, move |ed, entries| {
            let (Ok(entries), Some(serial)) = (entries, serial) else {
                // A fetch nobody waits for fails quietly; the prompt keeps what it has.
                return;
            };
            let (candidates, folded) = tag_candidates(&tags_of(&entries));
            ed.minibuffer_replace_candidates(serial, "Tag: ".to_owned(), candidates, folded);
        });
    }
    Ok(())
}

/// `helia-notes-set-visibility`: set the entry's `visibility`, to `level` or to the one
/// picked (the current level first).
pub(crate) fn helia_notes_set_visibility(
    ed: &mut Ed,
    buffer: BufferId,
    level: Option<String>,
) -> Result<(), WireError> {
    // A level given by Lisp is one of the five, as one picked is (spec R55).
    if let Some(level) = level.as_deref() {
        if !VISIBILITY_LEVELS.contains(&level) {
            return Err(WireError::new(
                edom_api::BAD_INPUT,
                format!("helia: no visibility {level}"),
            ));
        }
    }
    let root = helia_project(ed, buffer)?;
    let set = move |ed: &mut Ed, level: String| {
        let shown = level.clone();
        helia_header_edit(
            ed,
            buffer,
            &root,
            json!({ "field": "visibility", "value": level, "expr": false }),
            move |answer| {
                if edits_of(answer).is_empty() {
                    format!("helia: visibility is {shown} already")
                } else {
                    format!("helia: visibility {shown}")
                }
            },
        );
    };
    if let Some(level) = level {
        set(ed, level);
        return Ok(());
    }
    let pick = move |ed: &mut Ed, current: Option<String>| {
        let mut levels: Vec<Candidate> = Vec::new();
        if let Some(current) = current.as_deref() {
            levels.push(Candidate::annotated(current, "current"));
        }
        for level in VISIBILITY_LEVELS {
            if Some(level) != current.as_deref() {
                levels.push(Candidate::new(level));
            }
        }
        let set = crate::once(set);
        ed.prompt(
            Prompt::call("Visibility: ", move |ed, level| {
                if !level.is_empty() {
                    set(ed, level.to_owned());
                }
                Ok(AfterPrompt::Done)
            })
            .candidates(levels)
            .require_match(true)
            .keep_order(),
        )
    };
    // The current level, when the buffer is the entry's.
    if helia_entry_of_buffer(ed, buffer).is_none() {
        return pick(ed, None);
    }
    let text = ed.buf(buffer)?.text();
    let root = helia_project(ed, buffer)?;
    let params = json!({ "text": text, "field": "visibility" });
    helia_call(ed, &root, "meta.edit", params, move |ed, reply| {
        let current = reply.ok().and_then(|a| {
            let v = a.get("value")?.as_str()?;
            Some(v.trim().trim_matches('"').to_owned())
        });
        if let Err(error) = pick(ed, current) {
            helia_fail(ed, error.message);
        }
    });
    Ok(())
}

/// The edits of `meta.edit`'s answer: byte ranges of the text asked about, and their
/// replacements.
fn edits_of(answer: &Value) -> Vec<(usize, usize, String)> {
    answer
        .get("edits")
        .and_then(Value::as_array)
        .map(|edits| {
            edits
                .iter()
                .filter_map(|e| {
                    let at = |k: &str| e.get(k).and_then(Value::as_u64).map(|n| n as usize);
                    Some((
                        at("start")?,
                        at("end")?,
                        e.get("text")?.as_str()?.to_owned(),
                    ))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Make `edits` (byte ranges of `text`, the buffer's text they were made for) as one
/// transaction. A range that is not on character boundaries of `text` is refused.
fn helia_apply_edits(
    ed: &mut Ed,
    buffer: BufferId,
    text: &str,
    edits: &[(usize, usize, String)],
) -> Result<(), WireError> {
    let mut chars = Vec::new();
    for (start, end, new) in edits {
        if start > end || !text.is_char_boundary(*start) || !text.is_char_boundary(*end) {
            return Err(helia_error(
                "helia: meta.edit gave an edit outside the text",
            ));
        }
        let from = text[..*start].chars().count();
        chars.push((from, from + text[*start..*end].chars().count(), new.clone()));
    }
    // Last first, so that the earlier ranges stay where they were.
    chars.sort_by_key(|(start, _, _)| std::cmp::Reverse(*start));
    ed.edit(buffer, TxnSource::Native, None, |rec| {
        for (start, end, new) in &chars {
            if end > start {
                rec.delete(*start, *end)?;
            }
            rec.insert(*start, new)?;
        }
        Ok(())
    })?;
    Ok(())
}

/// What to do once a header edit is made (or failed): the message for the echo area.
type After = Box<dyn FnOnce(&mut Ed, Result<String, WireError>) + Send + Sync>;

/// Ask `meta.edit` with `params` about the header of the current entry (`buffer` when it
/// visits one, else the list row's, visited for this, saved after if it had no unsaved
/// changes, and closed again if it was not open), and make its edits there as one
/// transaction. `said` words the answer for the echo area.
pub(crate) fn helia_header_edit(
    ed: &mut Ed,
    buffer: BufferId,
    root: &Path,
    params: Value,
    said: impl FnOnce(&Value) -> String + Send + Sync + 'static,
) {
    let edit = move |ed: &mut Ed, target: BufferId, after: After| {
        let text = match ed.buf(target) {
            Ok(b) => b.text(),
            Err(e) => return after(ed, Err(e)),
        };
        let root = match helia_project(ed, target) {
            Ok(root) => root,
            Err(e) => return after(ed, Err(e)),
        };
        let mut params = params;
        params["text"] = json!(text);
        helia_call(ed, &root, "meta.edit", params, move |ed, reply| {
            let result = (|| {
                let answer = reply.map_err(helia_error)?;
                if answer.get("meta") != Some(&Value::Bool(true)) {
                    return Err(helia_error(
                        "helia: this entry has no #helia.meta(...) header",
                    ));
                }
                if ed.buf(target)?.text() != text {
                    return Err(helia_error(
                        "helia: the entry changed while helia read it; try again",
                    ));
                }
                let edits = edits_of(&answer);
                if !edits.is_empty() {
                    helia_apply_edits(ed, target, &text, &edits)?;
                }
                Ok(said(&answer))
            })();
            after(ed, result);
        });
    };
    if helia_entry_of_buffer(ed, buffer).is_some() {
        edit(
            ed,
            buffer,
            Box::new(|ed, result| match result {
                Ok(message) => ed.set_message(message),
                Err(error) => helia_fail(ed, error.message),
            }),
        );
        return;
    }
    let at = root.to_owned();
    helia_current(ed, buffer, root, move |ed, id| {
        let path = helia_ref(ed)
            .index
            .get(&at)
            .and_then(|i| i.entries.iter().find(|e| e.entry.id == id))
            .and_then(|e| e.entry.path.clone());
        let named = id.clone();
        helia_entry_path(ed, &at, &named, path.as_deref(), move |ed, path| {
            let existed = ed.find_file_buffer(&path);
            let save = existed.is_none_or(|b| ed.buffer(b).is_some_and(|b| !b.is_modified()));
            let target = ed.visit_file(&path)?;
            edit(
                ed,
                target,
                Box::new(move |ed, result| {
                    // A buffer opened only for the edit is closed again when it fails,
                    // too (spec R56).
                    let done = result.and_then(|message| {
                        if save {
                            ed.save_buffer(target)?;
                        }
                        Ok(message)
                    });
                    if existed.is_none() {
                        let _ = ed.remove_buffer(target);
                    }
                    match done {
                        Ok(message) => {
                            helia_lists_refresh(ed);
                            ed.set_message(format!("{message} ({id})"));
                        }
                        Err(error) => helia_fail(ed, error.message),
                    }
                }),
            );
            Ok(())
        });
        Ok(())
    });
}

/// `helia-format-buffer`: `helia lsp`'s formatting of the buffer (helia-fmt: the header
/// one field per line, long paragraphs filled), made by the lsp package as one
/// transaction.
pub(crate) fn helia_format_buffer(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    // `helia lsp` serves entries whether or not `global-lsp-mode` is on (HEL-0025).
    if !ed.lsp_attached(buffer) {
        ed.lsp_ensure(buffer);
    }
    if !ed.lsp_attached(buffer) {
        return Err(helia_error(
            "helia: formatting is helia lsp's, and no language server serves this buffer \
             (the lsp package is off, or the buffer visits no entry)",
        ));
    }
    ed.lsp_format_buffer()
}
