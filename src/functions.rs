//! What the package already knows that other code asks for, exported to the registry
//! (edom decision 0184, docs/spec/packages/helia.md R104 and R105). helia.el's own helpers
//! for these are internal (`helia-notes--root`), so they are exported under the package's
//! own prefix, which any language calls by name.

use edom_api::{here, Ed, Effect, Function, Value, WireError, BAD_INPUT};

use crate::{helia_project, Helia};

fn no_arguments(name: &str, args: &[Value]) -> Result<(), WireError> {
    match args.is_empty() {
        true => Ok(()),
        false => Err(WireError::new(
            BAD_INPUT,
            format!("{name} takes no argument"),
        )),
    }
}

pub(crate) fn define(ed: &mut Ed) -> Result<(), WireError> {
    ed.define_function(
        Function::new(
            "edom-helia-root",
            "The helia project of the current buffer, as a directory name ending in a slash: \
             its list's or reader's project, the nearest directory above its own with \
             helia.toml or forest.toml, else the default notes directory's. Fails outside a \
             project.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            no_arguments("edom-helia-root", args)?;
            let root = helia_project(ed, ed.current_buffer())?;
            let mut text = root.to_string_lossy().into_owned();
            if !text.ends_with('/') {
                text.push('/');
            }
            Ok(Value::Str(text))
        }),
    )?;
    ed.define_function(
        Function::new(
            "edom-helia-recent",
            "The ids of the entries visited in this session, the most recent first.",
            here!(),
        )
        .effect(Effect::Pure)
        .run(|ed, args| {
            no_arguments("edom-helia-recent", args)?;
            Ok(Value::List(
                ed.helia_recent()
                    .iter()
                    .map(|id| Value::Str(id.clone()))
                    .collect(),
            ))
        }),
    )?;
    Ok(())
}
