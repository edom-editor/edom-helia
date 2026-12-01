//! Going to the definition of what is at point in an entry: `helia lsp`'s (through the lsp
//! package), which knows `@id`, `@id:label`, `@label`, the strings of `helia.link`,
//! `helia.transclude`, `#import` and `#export`, and names bound by `#let` here or in the
//! entries they are imported from, transitively; an `@base` entry is its file in helia's
//! base library (HEL-0024).

use edom_protocol::{BufferId, Effect, WireError};

use super::helia_error;
use edom_api::here;
use edom_api::Command;
use edom_api::Ed;
use edom_api::NODE_PRECEDENCE;
use edom_lsp::Lsp;

/// The layer of buffers visiting an entry (`helia-mode-map`).
pub const HELIA_MODE_LAYER: &str = "helia-mode";
/// Its evil normal-state keys: `gd`.
pub const HELIA_MODE_NORMAL_LAYER: &str = "helia-mode/normal";

/// The character offset of the line where `#let NAME` binds `name` (the reader's footer
/// definitions, R19), if one does.
pub(crate) fn find_let(text: &str, name: &str) -> Option<usize> {
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let rest = line.trim_start_matches([' ', '\t']);
        if let Some(after) = rest.strip_prefix("#let ") {
            let after = after.trim_start();
            let is_name = |word: &str| word.trim() == name;
            let named = match after.strip_prefix('(') {
                // `#let (a, NAME) = ..`
                Some(pattern) => pattern
                    .split(')')
                    .next()
                    .is_some_and(|names| names.split(',').any(is_name)),
                None => after.strip_prefix(name).is_some_and(|tail| {
                    !tail.starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-')
                }),
            };
            if named {
                return Some(offset + (line.chars().count() - rest.chars().count()));
            }
        }
        offset += line.chars().count();
    }
    None
}

/// `helia-goto-definition`: `lsp-find-definition` in an entry, its server attached first.
pub(crate) fn helia_goto_definition(ed: &mut Ed, buffer: BufferId) -> Result<(), WireError> {
    // `helia lsp` serves entries whether or not `global-lsp-mode` is on (HEL-0025).
    if !ed.lsp_attached(buffer) {
        ed.lsp_ensure(buffer);
    }
    if !ed.lsp_attached(buffer) {
        return Err(helia_error(
            "helia: going to a definition is helia lsp's, and no language server serves this buffer \
             (the lsp package is off, or the buffer visits no entry)",
        ));
    }
    ed.lsp_find_definition()
}

pub(crate) fn install(ed: &mut Ed) {
    for layer in [HELIA_MODE_LAYER, HELIA_MODE_NORMAL_LAYER] {
        ed.define_layer(layer, NODE_PRECEDENCE);
    }
    // Emacs's name of the keymap (decision 0125).
    ed.alias_layer("helia-mode-map", HELIA_MODE_LAYER);
    ed.define_command(
        Command::new(
            "helia-goto-definition",
            Effect::External,
            "Go to the definition of the entry reference, label or name at point, as helia lsp \
             finds it: an @id or the string of helia.link, helia.transclude or #import to that \
             entry, @label to its <label>, a name to its #let here or in the entry it is \
             imported from.",
            here!(),
        )
        .keys(&[(HELIA_MODE_LAYER, "M-.")])
        .run(|ed, inv| helia_goto_definition(ed, inv.buffer)),
    );
}

/// `gd` in entries. Called when evil defines its layers.
pub(crate) fn bind_evil(ed: &mut Ed) {
    ed.keys(HELIA_MODE_NORMAL_LAYER, &[("g d", "helia-goto-definition")])
        .expect("valid binding");
}

#[cfg(test)]
mod tests {
    use super::*;

    // spec: packages/helia#R19
    #[test]
    fn a_let_is_found_by_its_name() {
        let text = "Intro\n  #let unit = 1\n#let units(x) = x\n#let (a, b) = (1, 2)\n";
        assert_eq!(find_let(text, "unit"), Some(8));
        assert_eq!(find_let(text, "units"), Some(22));
        assert_eq!(find_let(text, "uni"), None);
        assert_eq!(find_let(text, "b"), Some(40));
    }
}
