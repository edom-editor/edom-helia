# The helia package

The package `helia` (`packages/helia`) is the client of the owner's notes tool, helia, in
the manner of its Emacs client (`helia.el`, `helia-notes.el`, `helia-view.el`,
`helia-sync.el`, `helia-xref.el`), whose behaviour it follows and whose code it does not use
(`docs/design/decisions/helia.md`, HEL-0001 to HEL-0021).

## 1. Scope

In scope: finding a project and the helia program; the daemon client, and starting a daemon
where none answers;
the `SPC r` commands; entry creation from templates with an author; the entries index;
header edits (tags, visibility, due, priority, status) and `helia-format-buffer`; links and
transclusions; go to definition; list buffers; the reader; queries; `helia serve`,
`helia build`, `sync.sh`; the synced tree's replica; references' PDFs; `helia-mode`.

Not in scope: helia itself (its daemon, CLI, language server, renderer and sync replica,
which are the helia project's); the language-server client (`spec/packages/lsp.md`, which
runs `helia lsp` for `helia-mode` buffers); PDF buffers and web capture (the core's).

## 2. Terms

- **Project** of a directory: the nearest directory at or above it with `helia.toml` (or
  `forest.toml`); outside one, `helia-default-root` if set and a project.
- **Entry**: a file with extension `.hel` or `.fx` in a project; its id, title, kind, tags,
  path (relative to the root) and mtime as `entries.list` gives them.
- **Header**: the entry's `#helia.meta(...)` call, as helia reads it on the syntax tree
  (`meta.edit`).
- **Daemon**: `helia daemon`, reached by JSON-RPC over the Unix socket
  `ROOT/.helia/daemon.sock` (or one socket for every project, set from Rust).
- **Synced tree**: a project kept by `helia sync run`, with a replica socket named in
  `ROOT/.helia/sync/socket`.
- **Visibility**: one of `public`, `shared`, `collab`, `private`, `agent`.
- **Todo status**: `pending`, `in-progress`, `done`, `cancelled`; the cycle is
  `pending` → `in-progress` → `done` → `pending` (any other → `pending`).

## 3. Interface

Manifest: `edom-helia`, **off by default** (decision 0128); depends on `lsp`; programs
`helia`, `sync.sh`; no hosts (HEL-0024); paths `<project>/.helia/daemon.sock`,
`<project>/.helia/sync/socket`.

| Setting | Kind | Default | Set by |
|---|---|---|---|
| `helia-default-root` | path | nil | any setter |
| `helia-executable` | program (lent to `lsp`) | `"helia"` | the owner only |
| `helia-serve-port` | int (a port, 0..=65535) | 1313 | any setter |
| `helia-serve-allow-edit` | bool | `#f` | the owner only |
| `helia-author` | string | nil | any setter |
| `helia-unpaywall-email` | string | nil | any setter |

Leader keys (evil leader, the owner's): `SPC r f` `helia-notes-find`, `SPC r d`
`helia-goto-definition`, `SPC r b` `helia-backlinks`, `SPC r t` `helia-notes-new`, `SPC r c`
`helia-notes-capture`, `SPC r i` `helia-notes-insert`, `SPC r l` `helia-notes-append`,
`SPC r j` `helia-notes-daily`, `SPC r T` `helia-notes-todo-here`, `SPC r a`
`helia-notes-agenda`, `SPC r q t|p|i|d|a|g|x|q` `helia-notes-query-todos`, `-pending`,
`-in-progress`, `-definitions`, `-all-todos`, `-by-tag`, `-by-kind`, `helia-query`,
`SPC r s` `helia-notes-sync`, `SPC r p` `helia-preview`, `SPC r B`
`helia-notes-preview-browser`, `SPC r h` `helia-notes-add-tag`, `SPC r v v`
`helia-notes-set-visibility`, `SPC r v p|s|c|P|a` `helia-notes-visibility-public`,
`-shared`, `-collab`, `-private`, `-agent`, `SPC r =` `helia-format-buffer`, `SPC r u`
`helia-notes-toggle-unlisted`, `SPC r D` `helia-notes-set-due`, `SPC r P` `helia-open-pdf`,
`SPC r x` `helia-notes-cycle-status`, `SPC r r` `helia-notes-add-reference`, `SPC r S s|k|r|l|b`
`helia-notes-serve-start`, `-stop`, `-restart`, `-status`, `helia-notes-build`.

Commands without keys of their own: `helia-notes-set-priority`, `helia-fetch-pdf`,
`helia-fetch-pdf-cancel` (`local`), `helia-insert-link`, `helia-sync-push`.

Effects: every command is `external`, except `helia-format-buffer` (`reversible`),
`helia-notes-toggle-unlisted`, `helia-query-edit-abort`, `helia-fetch-pdf-cancel`, the
list's sort, fold, narrow, grouping and quit commands, and the reader's target moves and quit
(`local`), and `helia-notes-serve-status` (`pure`).

Mode and layer keys:

| Layer | Keys |
|---|---|
| `helia-mode` (alias `helia-mode-map`) / `helia-mode/normal` | `M-.` / `g d` `helia-goto-definition` |
| `helia-list/normal` / `helia-list/emacs` | `RET`/`RET` `-list-dwim`, `C-RET`/`C-RET` `-list-open`, `o`/`o` `-list-open-other-window`, `p`/`p` `-list-preview`, `g r`/`g` `-list-refresh`, `g t` `-list-toggle-grouping`, `f t` `-list-narrow-tag`, `f s` `-list-narrow-status`, `s`/`S` `-list-sort`, `TAB`/`TAB` `-list-fold`, `q`/`q` `-list-quit` (all `helia-notes-list-*`) |
| `helia-view/normal` / `helia-view/emacs` | `RET` `helia-view-dwim`; `C-RET`, `e` `-edit`; `g d` / `M-.` `-goto-definition`; `TAB` `-next-target`; `S-TAB` `-previous-target`; `C-o`, `H` / `l` `-back`; `L` / `r` `-forward`; `B` / `b` `-backlinks`; `o` `-browse`; `g r` / `g` `-refresh`; `q` `-quit` |
| `helia-query-edit` | `C-c C-c` `helia-query-edit-run`, `C-c C-k` `helia-query-edit-abort` |

Major mode `helia-mode` (parent `typst-ts-mode`, name `Helia`) for entry files.

Events used: `AfterInit`, `PostCommand`, `BackgroundPoll`, `KillBuffer`, `VisitFile`,
`AutoMode`, `AfterWrite`, `AfterSave`, `TrustChanged`, `TrustDeclined`. Services provided:
`Save` and `WatchesFile` (synced buffers), `HoldQuit` (a save out to the replica),
`BufferJob`, `FocusLayer`.

Rust (for front ends and tests): traits `Helia`, `HeliaIndex`, `HeliaList`, `HeliaPdf`,
`HeliaRun`, `HeliaSync`, `HeliaView` (e.g. `set_helia_socket`, `set_helia_timeout`);
`HELIA_ERROR = "helia-error"`, `HELIA_REQUEST_TIMEOUT` (10 s),
`HELIA_FETCH_TIMEOUT` (120 s), `HELIA_DAEMON_START` (120 s), `HELIA_SERVE_PORT` (1313),
`HELIA_PDF_MAX_BYTES` (100 MiB).

Functions of the registry (edom decision 0184), under the package's own prefix, which any
language calls: `edom-helia-root`, `edom-helia-recent` (R104, R105).

### helia.el's options, hooks, modes and commands

The audit of step 11 of edom's package model (2026-11-30), completed against helia.el's
source (`clients/emacs/helia.el` in the owner's helianthus tree, `master` of 2026-11-30;
read, never changed): every user option, hook, mode, key and command it defines, then its
companion files a file to a row. **Provided**: edom has it under the upstream name or an
alias of it (the manifest's feature `helia`, edom design §8.7). **Matched**: edom has the
same behaviour under the name given. **Differs**: edom has something nearby, and why it is
not the same. **Hard-coded**: what the package does instead of an option, on purpose.
**Missing**: edom has nothing; the row says whether to add it.

| helia.el | Status | What edom does, or why not |
|---|---|---|
| `helia-executable` | provided | `edom-helia-executable`, the owner's to set (R94); found with the core's `executable-find` when unset (R1). helia.el uses it for a CLI fallback with no daemon; edom starts `helia daemon` with it (R102) and runs `helia lsp` (HEL-0024, HEL-0025) |
| `helia-daemon-socket` | hard-coded | `ROOT/.helia/daemon.sock` (section 2), helia's own default; one socket for every project only from Rust (`set_helia_socket`). Missing as a setting; not to add: helia.el's function form would be Lisp code run for every call, and the owner's configuration sets neither |
| `helia-serve-port` | provided | `edom-helia-serve-port` (R32) |
| `helia-pretty-urls` | missing | `helia-preview` with no daemon opens `http://localhost:PORT/ID.html` always. To add, from the project's `helia.toml` through the daemon's `config.get` rather than as an option (a daemon is started for every command, HEL-0024, so the fallback is rare) |
| `helia-todo-statuses` | hard-coded | the schema's `pending`, `in-progress`, `done`, `cancelled` (`TODO_STATUSES`, section 2) |
| `helia-status-cycle` | hard-coded | `pending` → `in-progress` → `done` (`STATUS_CYCLE`, section 2); a project's schema is helia's, not an editor option |
| `helia-mode-hook` | provided | the core runs a major mode's `MODE-hook` for `helia-mode` as for any mode (the owner's `eglot-ensure` there is R103's `helia lsp`) |
| `helia-mode-hook`'s `helia-bullets-mode` | missing | helia-bullets.el's row |
| `helia-mode-hook`'s `auto-fill-mode` | missing | edom has `auto-fill-mode`; `helia-mode` does not turn it on. Not to add by default (it changes typing in every entry); the owner adds it to `helia-mode-hook` if he wants it |
| `helia-mode` | matched | major mode for `.hel` and `.fx`, parent `typst-ts-mode`, name `Helia` (R29); helia.el falls back to `typst-mode` or `prog-mode` without a grammar, edom always has its typst grammar |
| `helia-mode-map` `C-c C-f`, `C-c C-q`, `C-c C-p`, `C-c C-l`, `C-c C-b` | matched | `helia-notes-find`, `helia-query`, `helia-preview`, `helia-insert-link`, `helia-backlinks` (`MODE_KEYS`) |
| `helia-mode-map` `C-c C-n`, `C-c C-s`, `C-c C-t` | differs | bound to `helia-notes-new`, `helia-notes-cycle-status`, `helia-notes-agenda`, the nearest commands (the rows of `helia-new`, `helia-set-status`, `helia-todos`) |
| `helia-mode-map` `M-q` | matched | `fill-paragraph` is the core's `M-q` everywhere; no `prog-mode` re-indent to undo |
| `helia-mode-map` `C-c C-x C-l`, `C-b`, `C-c`, `C-a` | missing | helia-preview.el's row |
| `helia-new` | differs | `helia-notes-new` (helia-notes.el's): a template's kind, then the title (R9 to R12). helia.el's reads a kind, a skeleton and a title; edom's templates are helia-notes.el's. Not to add: two commands for one thing |
| `helia-find` | matched | `helia-notes-find` (helia-notes.el's name; recent entries first, R47) |
| `helia-query` | matched | R20, with its `*helia-query-input*` buffer; given a program as its argument, runs it. Missing: running the active region; to add once the package API reads a buffer's region (it has none) |
| `helia-query-edit-mode`, `helia-query-edit-run`, `helia-query-edit-abort` | matched | the layer `helia-query-edit`, `C-c C-c` and `C-c C-k` |
| `helia-rows-mode`, `helia-rows-preview-entry`, `helia-rows-visit-entry` | matched | a query's and backlinks' rows (`list.rs`): `RET` previews, `C-RET` visits, `q` quits, in normal state too |
| `helia-set-status` | differs | `helia-notes-cycle-status` (helia-notes.el's, the same cycle through `entry.set`), on the current entry only: helia.el's optional ID is for Lisp callers, which edom's `run-command` gives none |
| `helia-preview` | matched | the reader (R19) over `entry.render`; with no daemon, the `helia serve` page |
| `helia-insert-link` | matched | inserts `@id` chosen by completion |
| `helia-backlinks` | matched | rows of the entries linking here |
| `helia-todos` | differs | `helia-notes-agenda` (helia-notes.el's) lists the open todos, soonest due first, in a list buffer rather than a table (in-progress ones too); `helia-notes-query-pending` the pending ones. Not to add: the same list a third time |
| `helia-daemon-request-timeout` (helia-daemon.el) | hard-coded | 10 s (`HELIA_REQUEST_TIMEOUT`, R4), settable only from Rust (`set_helia_timeout`): calls are answered off the editor's thread, so a longer wait buys nothing but a later error |
| helia-daemon.el's `helia-daemon-framing`, `helia-daemon-connect-timeout` | hard-coded | newline framing (helia's default); connecting is off the editor's thread |
| helia-daemon.el's `helia-daemon-notification-functions` | missing | the package hears `watch.subscribe`'s `ready` and `rebuilt` itself (R8); no hook for other code. To add as a package hook (edom decision 0186) when something else needs the daemon's notifications |
| helia-notes.el | matched | every command (`helia-notes-find`, `-new`, `-insert`, `-append`, `-daily`, `-todo-here`, `-capture`, `-add-reference`, `-add-tag`, `-set-due`, `-set-priority`, `-cycle-status`, `-toggle-unlisted`, `-agenda`, the `-query-*`, `-list-*`, `-serve-*`, `-sync`, `-build`, `-preview-browser`) and `helia-notes-list-mode`; `helia-notes-default-root` provided as `edom-helia-default-root`; `-default-kind` (`note`), `-recent-max` (50), `-ungrouped-tags` and `-unlisted-tags` hard-coded to helia-notes.el's defaults |
| helia-view.el | matched | `helia-view-mode` and its commands (R19, the layer table above), except `helia-view-mouse-dwim`: missing; to add when the package API hands a click in a buffer to a package (it hands only the mode line's, `ModeLineClick`) |
| helia-xref.el | matched | `helia-goto-definition` through `helia lsp` (HEL-0024, HEL-0025) |
| helia-complete.el | differs | `helia-complete-mode` and its options: edom's lsp package runs `helia lsp` for `helia-mode` (R103) and completes through it; no company or eglot options to set |
| helia-fill.el | differs | `helia-format-buffer` (helia fmt's rules, HEL-0017 revised) and the core's `fill-paragraph` |
| helia-preview.el | missing | fragment previews (`helia-preview-dwim`, `-buffer`, `-region`, `-fragment-at-point`, `-clear`, `-auto-mode`, nine options): images of math drawn inline in the buffer. To add after the core can show an image inline in a text buffer; a package cannot now |
| helia-actions.el | missing | `helia-run-action`, `helia-action-list` (a project's actions, their edits previewed). To add; a package of its own size (helia's `actions` methods, a preview buffer) |
| helia-structure.el | missing | `helia-extract-section`, `helia-inline-transclusion`, `helia-refile-section`, `helia-archive-done`, two options. To add with the daemon's structure methods; each rewrites several files |
| helia-bullets.el | missing | `helia-bullets-mode` (heading bullets, folding, promote and demote), three options. To add after the core can hide and replace text in a buffer's display for a package |
| helia-clock.el | missing | clocking in and out of todos, a mode-line clock, two options. To add if the owner clocks in edom; nothing of it is needed by the rest |
| helia-babel.el | missing | evaluating code blocks (`helia-babel-eval`, `-clear`). Not to add without a question to the owner: it runs code from an entry |
| helia-crypt.el | missing | `helia-crypt-enable`, `-disable`, `helia-crypt-use-daemon`. To add through the daemon's `crypt` methods; it needs the core's secret buffers (edom's queued ideas) |
| helia-edits.el | missing | `helia-apply-edits`, `helia-edits-default-file`. To add with helia-actions.el's row (the same edits format) |
| helia-reminders.el | out | `helia-reminders-sync`, `helia-siri-today`, `helia-siri-add` bridge to macOS Reminders and Siri through AppleScript, outside what a package may run |

Totals: helia.el's 6 options, 1 hook (and the 2 functions it adds), 3 modes, 12 commands and
its keys in 24 rows: 3 provided, 10 matched (one with a missing part, the region), 4
differs, 3 hard-coded, 4 missing; helia-daemon.el's options and hook and the companion files
in 17 rows: 5 matched or hard-coded, 2 differs, 9 missing, 1 out. Nothing was added in this
pass: each missing piece needs something the package API lacks or is a package's worth of
work. The functions of R104 and R105 besides.

## 4. Behaviour

### Program, project and trust

- **R1.** At startup (after the init files; or at enabling if they have loaded), in an
  interactive session only, when `helia-executable` is unset or `helia`, the program MUST be
  looked for with the core's `executable-find` (edom's processes R87: `PATH`, then
  `/run/current-system/sw/bin`, `/etc/profiles/per-user/$USER/bin`, `~/.nix-profile/bin`, the
  default nix profile, Homebrew, `/usr/local/bin` and `~/.cargo/bin`), and the path found
  used for the CLI and for `helia lsp`. Then the default project's entries
  are fetched.
- **R2.** A command outside a project and without a default project MUST fail with
  `helia: not in a helia project, and the default notes directory is not one`.
- **R3.** Every command that runs helia MUST check the project's trust first: untrusted, the
  trust question is asked at once, the echo area says
  `DIR is not trusted, so helia does not run there: trust it and COMMAND goes on`, and the
  command runs again on yes; declined, it says `DIR stays untrusted until edom quits, so
  COMMAND did not run`, and later tries fail with the reason. The trust reason is
  `helia would build its notes, whose code blocks can run`.

### Daemon and CLI

- **R4.** Every project question MUST go to the daemon (JSON-RPC over the socket, each
  request timing out after 10 s, `ref.add` and `ref.fetch_pdf` after 120 s); where none
  answers, one is started (R102). The methods used are `entries.list` (with `fields`),
  `query.run`, `entry.backlinks`, `entry.get`, `entry.set`, `entry.create`, `entry.render`,
  `kinds.list`, `watch.subscribe`, `meta.edit`, `config.get`, `ref.add` and `ref.fetch_pdf`.
  Nothing here parses an entry. Nothing waits on the editor's thread: each answer is handled
  from `BackgroundPoll`.
- **R5.** Withdrawn (2026-11-29, HEL-0024): the CLI fallback (`helia query`, `get`, `set`, `new` standing in for
  the daemon's methods) is gone; where no daemon answers one is started instead (R102).
- **R6.** With neither a daemon nor the program: `helia: no \`PROGRAM' program found on
  edom's PATH, and no daemon answers (start \`helia daemon' in the notes, or put helia on
  PATH)`. A daemon edom started that ends before it answered fails the calls waiting for it
  with `helia: helia daemon ended (STATUS) before it answered; see *helia daemon ROOT*`
  (`killed` for a signal).

### Entries and the index

- **R7.** Each project's entries MUST be kept with their candidate text
  (`TITLE  ID  KIND  :tag1:tag2`), made on a worker thread; a picker over all entries
  (`find`, `insert`, `append`, `backlinks`, `preview`, `insert-link`) opens at once on what is
  kept (or as `Entry (loading): `) and takes a new list when it comes, keeping what was typed
  and the selection. An answer given before any list arrived is asked again with the same
  text.
- **R8.** While a daemon `watch.subscribe` holds, each `ready` or `rebuilt` MUST fetch the list
  again in the background; without one, each picker fetches again and shows the kept list
  meanwhile. `entry.create`, `entry.set` and saving an entry mark it stale.
- **R9.** An entry edom creates MUST be put first in its project's index at once, shown in a
  picker open over it, and kept first in every list that arrives without it until a list has
  it (HEL-0021).
- **R10.** Recently visited entries (at most 50) come first in `helia-notes-find`; unlisted
  (agent-authored) entries are hidden from pickers and lists until
  `helia-notes-toggle-unlisted` shows them.

### Creating entries

- **R11.** `helia-notes-find` MUST visit the entry picked, or create one titled by the input
  when nothing matches. `-new` reads a title and a kind; `-daily` visits today's daily entry
  (today in the system's local time zone, R99, else UTC), creating it;
  `-todo-here` creates a pending todo and transcludes it at point (the buffer is saved, the
  todo not visited); `-capture` captures a titled todo, note, definition, today's daily entry
  or a reference; `-append` visits an entry at its end on a fresh paragraph, in insert state.
- **R12.** Every command that makes an entry from a kind's template MUST pass an `author`
  field: the project's `[project] author` in `helia.toml`, else `helia-author`, else the login
  name; a field the command gives already is kept. `helia-notes-add-reference` (`helia ref
  add`) MUST NOT pass one.

### Header edits and formatting

- **R13.** `helia-notes-add-tag`, `-set-visibility` (and the five `-visibility-*` keys) MUST edit
  the header in the buffer as one transaction, keeping everything else it has and its unsaved
  text: the daemon's `meta.edit` is asked with the buffer's text and gives the byte ranges
  to replace (a tag appended to `tags`, or a `tags` field added in the header's layout; the
  visibility field replaced or added); a tag already there is reported. The file is not
  written by it. They work from a list row too. The tags `add-tag` offers are the kept
  entries' (R7): the prompt opens at once on them and takes a fresh list when it comes.
- **R14.** `-set-due` (YYYY-MM-DD), `-set-priority` (high, medium, low) and `-cycle-status`
  MUST set the field through `entry.set`.
- **R15.** `helia-format-buffer` MUST be `helia lsp`'s formatting of the buffer (helia-fmt:
  the header one `key: value,` per line, lines over the width filled, everything else kept),
  asked through the `lsp` package, which makes its edits as one transaction with point on
  its text; whether or not `global-lsp-mode` is on (R103).

### Links and definitions

- **R16.** `helia-notes-insert` MUST insert `@ID`, or with a prefix argument a transclusion,
  for an entry picked; for a URL typed or on the clipboard (offered first), a Typst link whose
  text is the selection or is asked for; a bare URL at point, or a selection that is a URL,
  becomes a link in place. One transaction; no page is fetched.
- **R17.** `helia-goto-definition` (`g d`, `M-.` in `helia-mode`) MUST be `helia lsp`'s
  definition, asked through the `lsp` package: from `@id` or `@id:label` to that entry (at
  `<label>`); from `@label` to `<label>` here; from the string of `helia.link`,
  `helia.transclude`, `#import`, `#export` to that entry; from a name bound by `#let` to its
  `#let` here or in entries imported, transitively. An `@base` entry is its file in helia's
  base library. It works whether or not `global-lsp-mode` is on (R103); with no language
  server for the buffer (the lsp package off, or a buffer that visits no entry) it fails
  saying so.

### Lists, reader and queries

- **R18.** Lists (entries and todos with status, due date and priority; query and backlink
  rows) MUST be read-only section buffers written without a transaction; grouping by tag folds
  per tag; sorting by the column at point toggles direction; rows join todo facts and
  priorities.
- **R19.** The reader MUST show `entry.render`'s HTML as text: blocks on their own lines,
  bulleted items, headings and code in faces, whitespace collapsed outside `pre`, scripts,
  styles and SVG left out, images as their `alt`; followable targets from helia's `data-*`
  attributes and classes; `RET` follows an entry link in the same buffer, an author, tag,
  status, kind or date to a listing, the source path to the file, a footer definition to its
  `#let`, any other link to the browser; listings are pages of the history. Without a daemon,
  `helia-preview` opens the `helia serve` page instead.
- **R20.** `helia-query` MUST open a buffer for a Datalog program; `C-c C-c` runs it and
  shows the rows in a table, one column per key; `C-c C-k` leaves.

### serve, build, sync.sh, preview

- **R21.** `helia serve` (port `helia-serve-port`), `helia build` and the project's `sync.sh`
  MUST run through the choke point with output in `*helia serve*`, `*helia build*`,
  `*helia-sync*`, read-only, appended from reader threads; `sync.sh` only in a trusted tree.
- **R22.** `helia-notes-preview-browser` MUST probe `http://127.0.0.1:PORT/` on a worker;
  answering, open the page; else start `helia serve` (unless one started here has not
  answered yet), say `helia: starting the notes server...`, probe every 200 ms, and give up,
  saying so, after 30 s or when the server's process ends.

### The synced tree

- **R23.** A buffer visiting a file of a synced tree MUST be saved through the replica: the
  save sends `{op: "edit", path, base, text}` as one JSON line on a worker and takes
  `{ok, text}` (the merged text, written by the replica) or `{ok: false, error}`; until then
  the buffer stays modified. Typing sends nothing until a save. (Live sync, HEL-0009's send
  after a pause in typing, was rejected in HEL-0014 and removed on 2026-11-28 with its
  settings `helia-sync-live` and `helia-sync-idle`.)
- **R24.** Another device's change MUST come into the buffer as it arrives, as one
  transaction keeping point: into an unmodified buffer as it is; beside unsaved edits when they
  are apart (the buffer stays modified); where they overlap the buffer keeps its edits and the
  replica merges at the save. Only what differs is replaced.
- **R25.** When the replica does not answer, the save MUST write the file directly and say so.
  A quit MUST wait while a save is out to the replica (`HoldQuit`). The core's file watcher
  MUST leave a synced buffer to the replica (`WatchesFile`): it does not revert it, and hands
  what it sees change on disk to this package (`file-changed-on-disk-functions`, edom
  decision 0196), which is how R24's changes arrive; the package watches nothing itself.

### PDFs

- **R26.** `helia-fetch-pdf` MUST ask the daemon's `ref.fetch_pdf` for the entry (with
  `force` when asked again, and `email` when `helia-unpaywall-email` is set), which refuses an
  entry that is not a reference, leaves one that has a PDF alone unless forced, and otherwise
  tries arXiv, the landing page's `citation_pdf_url`, Unpaywall and the aggregators' copies,
  writes the PDF to `FIRST-ASSET-DIR/PDF-DIR/ID.pdf` and sets the entry's `pdf` field to its
  asset. A PDF written opens in a PDF buffer (R27's rule on the window); none found arms the
  landing page the answer names (R27); a refusal is said in the echo area. The package
  itself fetches nothing from the web.
- **R27.** With no open-access copy, the landing page MUST open in a page of the default
  profile, and the next PDF it shows becomes the entry's PDF; `helia-fetch-pdf-cancel` stops
  waiting; a PDF that arrives after the owner moved on does not take the window.
- **R28.** `helia-open-pdf` MUST open the asset the `pdf` field names in a PDF buffer (the same
  buffer again); without one, say to fetch one; an asset outside the asset directory is
  refused; a PDF only on the web opens in a page of the default profile.

### helia-mode

- **R29.** Entry files MUST be in `helia-mode` (derived from `typst-ts-mode`), with the
  `helia-mode` layers and `helia lsp` as their language server (the `lsp` package's default
  entry); evil's indent and newline follow brackets.

### Lifecycle

- **R30.** Settings MUST be read from the registry and kept across disabling and enabling.

### Settled cases

- **R31.** R1's search MUST use edom's own process environment (its `USER`, `HOME` and
  `PATH`, what the app was started with), not a project's (direnv's is per directory, and
  the program is looked for once, for every project): `executable_find("helia", None)`.
  Finding it is the core's and needs no file power; running it is held to the manifest's
  `(process "helia")` (edom decision 0195).
- **R32.** helia is a package (decision 0039, HEL-0001 revised), not part of the core.
  `helia-serve-port` outside 0..=65535 is refused (`bad-input` `helia: no port N`).

### Trust, in every path (hardening, 2026-11-21)

- **R33.** The trust check MUST come before any prompt of the command's own: in an untrusted
  project no `Title: `, `Kind: `, `Entry: ` or other prompt of the command is shown before the
  trust question, and on yes the command runs from its start (HEL-0010: the title and kind
  were read first, the run refused after, and trusting made nothing).
- **R33a.** A command that needs a trusted project MUST NOT ask the trust question when the
  project has no daemon socket and no `helia` program is installed (`installed` says no):
  it fails with R6's message instead, as the language client does for a server not
  installed (LSP-0012).
- **R34.** Nothing MUST start `helia` (the daemon included), start `sync.sh`, or connect to a
  project's daemon or replica socket while the project (the synced tree, for the replica) is
  not trusted, whichever path asks: a gated command, a list refresh, a picker, a query
  buffer's `C-c C-c`, the reader, a trust re-run. A call whose project is untrusted asks the
  trust question (unless declined this session) and fails with the untrusted error; no
  socket is connected and no daemon started (F-19). Startup's prefetch (R1) and
  `VisitFile`'s sync check (R79) MUST NOT ask the question: in an untrusted project they do
  nothing.
- **R35.** Waiting commands: at most one per (project, command name); a second press
  replaces the first's buffer, prefix argument and arguments. When a directory becomes
  trusted each waiting command under it runs once with what it was given, unless its buffer
  has been killed (then it is dropped silently). On decline every waiting command whose
  project is at or under the declined directory (as given or resolved) is dropped and the
  echo area names them, comma-separated (R3).
- **R36.** Only these run without the trust check: `helia-notes-toggle-unlisted`,
  `helia-format-buffer`, `helia-notes-serve-status`, `helia-notes-serve-stop`,
  `helia-fetch-pdf-cancel`, `helia-query-edit-abort`, the list's and the reader's `local`
  commands, and `helia-sync-push` (which needs sync mode, R79). None of them starts a
  program or connects a socket except through R34's paths.

### Daemon and CLI, bounded (hardening)

- **R37.** A daemon socket MUST be connected only if it is a socket owned by the user and
  its peer runs as the user (core `connect_own_socket`, SEC-0074); else the call is
  `Unreachable`. Error outcomes of a daemon call:
  `Unreachable` (nothing was sent) MUST start a daemon, or wait for the one edom started
  (R102); a JSON-RPC error answer MUST fail `helia-daemon: MESSAGE (CODE)`; a timeout (R4's)
  or a connection that closed after the request was sent MUST fail `helia-daemon: MESSAGE
  (METHOD)` and MUST NOT be sent again (the daemon may have applied it). Notifications other
  than `ready` and `rebuilt` are ignored.
- **R38.** When a daemon connection closes, every project whose socket it was MUST become
  unsubscribed and stale (R44); the next use connects again and subscribes again.
- **R39.** Withdrawn (2026-11-29, HEL-0024): a CLI run; there is no CLI path (R5).
- **R40.** Withdrawn (2026-11-29, HEL-0024): a CLI run's bounds; there is no CLI path (R5).
- **R41.** Withdrawn (2026-11-29, HEL-0024): arguments of a CLI run; there is no CLI path (R5).
- **R42.** Withdrawn (2026-11-29, HEL-0024): the CLI's results; there is no CLI path (R5).
- **R43.** A line from the daemon longer than 64 MiB MUST close the connection: its requests
  fail as closed (R37) and nothing is parsed.

### The index as a state machine (hardening)

- **R44.** Each project's index has: `loaded` (a list has arrived), `loading` (a fetch is
  out), `stale`, `again` (marked stale while loading), `subscribed` (R8), and `pending`
  (R9). It is current only when loaded, not stale and subscribed. At most one
  `entries.list` fetch per project MUST be out at a time; a stale mark while one is out MUST
  cause exactly one more fetch after it lands. An arrived list replaces the kept one whole
  (built on a worker, swapped on the editor's thread), clears `loading`, and hands it to
  every waiter. A failed fetch clears `loading`, leaves the kept list, hands the error to
  every waiter, says it in the echo area only if someone waits or a picker over the project
  is open, and turns a picker opened before any list into `PROMPT (failed): ` with no
  candidates.
- **R45.** Every entry edom creates, by any command (`-find`, `-new`, `-capture`, `-daily`,
  `-todo-here`), MUST be first in its project's index and in a picker open over the project
  from the moment `entry.create` answers, with its id, title, kind and path (relative to the
  root when under it), and MUST stay in every list that arrives without it, until a list has
  it or edom quits (HEL-0021: a created note was missing from `SPC r f` until a later
  `rebuilt`). `entry.create`, `entry.set` and saving an entry's file MUST mark the index
  stale.
- **R46.** Unlisted entries (R10) are those tagged `agent-authored` or `unlisted`. The
  toggle is one switch for the editor, every project; it says `helia: unlisted entries
  shown` or `... hidden` and refreshes every list.
- **R47.** The recent list (R10) is one for the editor, not per project, at most 50 ids, an
  id moved to the front each time it is visited; it is kept in memory only.

### Creating entries, files and paths (hardening)

- **R48.** After `entry.create`, point MUST go to its `cursor` (a byte offset into the file,
  or `{offset}`), clamped to the text and moved back to a character boundary; without one,
  to a `$CURSOR` in the text, which is removed (one transaction); else to the end.
- **R49.** A path helia gives (`entries.list`'s and `entry.get`'s `path`, `entry.create`'s
  `path`, the reader's source path, R19) MUST be joined to the project's root and, with `.`
  and `..` resolved lexically, lie under the root; one that does not MUST be refused with
  `helia: PATH is outside ROOT`, and no file is visited or read.
- **R50.** Withdrawn (2026-11-29, HEL-0024): an entry's file is the path `entry.get` gives; with none, the
  command fails `helia: could not locate a file for entry \`ID' under ROOT`. No directory is
  searched.
- **R51.** `-todo-here`: when `entry.create` fails nothing is inserted; the transclusion is
  one transaction at point, preceded by a newline unless point is at a line start; the
  buffer is saved only if it visits a file. The todo's id is the reply's `id`, else the
  stem of its `path`.
- **R52.** Today's date (R11) is the C library's local time (R99), UTC's if it cannot
  convert the time; no file is read for it. `-daily` queries for a `daily` entry dated today,
  visits the first row's entry, and with none creates one of kind `daily` titled the date.

### Header edits (hardening)

- **R53.** The header is the `helia.meta(..)` call `meta.edit` finds on the entry's syntax
  tree (its answer's `meta`). A command that needs one and finds none MUST fail `helia: this
  entry has no #helia.meta(...) header` and change nothing; so does one whose buffer changed
  while the daemon read it (`helia: the entry changed while helia read it; try again`).
- **R54.** `-add-tag`: a blank answer does nothing; the tag is written by helia as a Typst
  string; a tag already in `tags` is reported `helia: already tagged TAG` and makes no
  transaction.
- **R55.** The visibility set (by key, prompt or Lisp argument) MUST be one of the five of
  section 2; any
  other MUST be refused with `bad-input` `helia: no visibility LEVEL`, changing nothing.
- **R56.** A header edit from a list row MUST visit the row's entry file; when the file had
  no buffer, or an unmodified one, it is saved after the edit; a buffer opened only for the
  edit MUST be closed again whether the edit succeeded or failed.
- **R57.** Withdrawn (2026-11-29, HEL-0024): `helia-format-buffer`'s own layout rules; the formatting is
  helia-fmt's (R15).
- **R58.** `-set-due` MUST take only a valid date `YYYY-MM-DD` (Gregorian, month 01..12,
  day within the month); anything else MUST be refused with `bad-input` `helia: no date
  TEXT` and no `entry.set` sent. `-set-priority` takes only `high`, `medium` or `low`.
- **R59.** After `entry.set` succeeds: the index is stale, every unmodified buffer visiting
  the entry's file is reverted (a synced one's base settled, R23), a modified one is left as
  it is, then every list is refreshed. A failure says helia's message and changes nothing.

### Links, definitions and the reader (hardening)

- **R60.** The text of an inserted link MUST appear as the content block's text: the markup
  parses with the block closing at its last `]`, so `\` and `]` in the text are escaped and
  the URL is a Typst string (`"` and `\` escaped). Ids in transclusions and in Datalog
  programs are quoted the same way, so no id or value changes the program or the markup
  around it.
- **R61.** Withdrawn (2026-11-29, HEL-0024): the bounds of edom's own definition search; it is `helia lsp`'s
  (R17).
- **R62.** Withdrawn (2026-11-29, HEL-0024): the sources edom read for a definition, and `*helia source: ID*`
  for an entry with no file; `helia lsp` gives the `@base` entry's file (R17).
- **R63.** Each view MUST count the pages asked for: an answer for a page other than the
  last asked MUST be dropped. An answer for a killed view is dropped.
- **R64.** Only `href`s with scheme `http`, `https` or `mailto` become URL targets; any other
  link is plain text. A URL target opens through `browse` (`spec/web/browser.md`).
- **R65.** `entry.render`'s HTML MUST be rendered off the editor's thread, and HTML over
  8 MiB MUST be refused (`helia: the page of ID is larger than 8 MiB`). Back and forward
  history MUST hold at most 100 pages each, the oldest dropped.
- **R66.** Every list cell (title, id, kind, tag, status, date, query value) MUST be shown
  on its row's line: a newline, carriage return or other control character in it is shown
  as a space, so that each row is one line and R18's row and cell lookup stays right.
- **R67.** A list refresh MUST be one `entries.list` with `fields` `status`, `due` and
  `priority` (a todo's status and due date as its `todo` fact has them); any failure says the
  error and leaves the rows as they were; an answer for a killed list is dropped; a due date
  is its first 10 characters; an empty field is none.

### Buffers and workspaces (hardening)

- **R68.** A buffer the package makes MUST be made in the current workspace only. Lists
  (`*helia: TITLE*`), views (`*helia: ID*`) and the preview buffer (`*helia: preview*`) are
  reused only within the workspace they are in; `*helia serve*`, `*helia build*` and
  `*helia-sync*` are one each for the editor, made where the first run was asked and reused
  from then on, emptied at each start; `*helia-query-input*` is made anew each time and
  removed by `C-c C-c` and `C-c C-k`; query results are `*helia-query: FIRST 30 CHARACTERS*`.
  No helia buffer is added to another workspace.

### serve, build and sync.sh (hardening)

- **R69.** At most one run of each of `serve`, `build`, `sync.sh` per editor, whatever the
  project: `-serve-start` with one running says `helia: already serving`; `-sync` with one
  running says `helia: already syncing`; `-build` kills a running build and starts anew;
  `-serve-restart` kills the server and, once it has ended, starts it again in the same
  project (with none running it starts one); `-serve-stop` with none says `helia: not
  serving`. At exit: `helia: sync done` or `helia: sync failed (see *helia-sync*)`,
  `helia: build finished` or `helia: build failed (see *helia build*)`; exit 0 is success.
- **R70.** Output of a run MUST be appended only while that run is the job's current one:
  once a newer run of the job started, the older run's output is dropped.
- **R71.** Output is decoded as UTF-8 with a character split between reads kept back and
  `\r\n` made `\n`; each program buffer MUST keep at most its last 4 MiB of characters,
  dropping from the start.
- **R72.** `sync.sh` MUST be `ROOT/sync.sh`, a regular file with an execute bit (or whose
  mode is unknown), run with no arguments in ROOT; else `helia: no executable sync.sh in
  ROOT` and nothing runs.
- **R73.** The runs started from the package MUST be killed when its state is dropped
  (disable, a new enable).
- **R74.** R22's probe is `GET http://127.0.0.1:PORT/` with a 1 s timeout and a 1 MiB limit;
  any HTTP answer, error statuses included, counts as answering.

### The synced tree, hardened

- **R75.** A buffer MUST be in sync mode only when its file is under a directory D with
  `D/.helia/sync/socket` and D is trusted, whether by visiting (R34) or by turning
  `helia-sync-mode` on from a key or Lisp; turning it on in an untrusted tree MUST ask the
  trust question and fail with the untrusted error.
- **R76.** The pointer file MUST be read at most 4096 bytes and trimmed; empty, unreadable or
  naming a relative path, the replica is not answering (R25).
- **R77.** At most one exchange per buffer MUST be out at a time. A save while one is out
  is recorded, marks the buffer saved and says `helia sync: saving NAME once the replica
  has answered`. After the answer exactly one more save is made if one was recorded.
- **R78.** An answer `{ok: true, text}` (no `text`: the text sent) is the base: with no typing
  since the send the buffer is made to read it (R24's minimal replace, one transaction);
  with typing, both are kept when apart, else the typing alone, and the typing stays
  unsaved. `{ok: false, error}` MUST be handled as not answering (written directly, R25)
  and MUST turn sync mode off for the buffer. An empty answer, a failed connection or a
  timeout is not answering.
- **R79.** A direct write that fails MUST put the buffer's modified state back and say
  `helia sync: WHAT; and writing NAME failed: ERROR`. A save whose buffer was killed while it
  was out MUST still write the text sent (with the buffer's line ending) atomically when the
  replica does not take it.
- **R80.** A watched file that is gone MUST turn sync mode off for its buffer and say
  `helia sync: NAME was removed or moved on another device`; a read that fails otherwise
  (including larger than 8 MiB) is ignored until the file changes again, as the core's
  watcher reports it (every `auto-revert-interval`, 1 s by default).
- **R81.** Sync mode MUST NOT be turned on for a file that cannot be read within 8 MiB (the
  base would be empty and the replica would take the whole buffer as new).
- **R82.** The replica exchange MUST end within `HELIA_SYNC_TIMEOUT` (5 s) in total, not per
  read, and an answer line over 16 MiB MUST fail as not answering.

### PDFs, hardened

- **R83.** Every fetch made for a reference's PDF (`ref.fetch_pdf` and `ref.add`, every
  service they ask, every URL an answer or a landing page names, every redirect hop) MUST
  never reach this machine or the local network: loopback, link-local, private (RFC 1918,
  ULA `fc00::/7`), shared (`100.64.0.0/10`), unspecified, multicast, broadcast and reserved
  addresses and their IPv4-mapped, -compatible and NAT64 forms, checked on the addresses
  actually connected to (a name is resolved once and connected to as checked), with no
  proxy; nor a scheme other than `http` and `https`. API answers and landing pages are read
  at most 8 MiB in 20 s, PDFs at most 100 MiB in 120 s. Since HEL-0024 this is helia's
  client's to keep (helianthus `helia-external` `http.rs`, a guarded client); the package
  fetches nothing itself. A test lets helia reach its own mock server only through the
  process environment `HELIA_TEST_LOOPBACK_ALLOW` (loopback `ip:port` only).
- **R84.** `helia-open-pdf` MUST open an asset only below the first asset directory
  `config.get` gives, itself under the root: an asset name with `..`, or an absolute one, is
  refused (`helia: ID's PDF asset A is not below the asset directory`). Where a PDF is
  written is the daemon's.
- **R85.** Withdrawn (2026-11-29, HEL-0024): `helia.toml` is not read by the package; the project's author and
  asset directories are `config.get`'s.
- **R86.** The Unpaywall address is the setting `helia-unpaywall-email`, passed to
  `ref.fetch_pdf` as `email`; without it helia uses `helia.toml`'s.
- **R87.** Asked again (`C-u`), a valid PDF already where it would go is taken without
  fetching (`ref.fetch_pdf`'s rule), and the message says so.
- **R88.** A captured PDF's temporary file MUST be refused when larger than 100 MiB (by its
  size, unread), else handed to `ref.fetch_pdf` as `from` (with `force`), which takes it only
  if it is a PDF; the file and its download directory are removed whatever the outcome; a
  refused one leaves the page armed again if it is still a page. At most one page waits for
  a PDF per editor; arming another replaces the wait.
- **R89.** The landing page opened in the default profile and `pdf-url` MUST be `http` or
  `https` URLs; without a web view the echo area says so and nothing opens.

### Trust withdrawn, re-runs and the buffer's file (third pass, 2026-11-21)

- **R90.** When trust is withdrawn (`TrustChanged` after `untrust-directory`,
  `spec/security/grants-trust.md#R22`), for every project or synced tree no longer trusted:
  sync mode MUST be turned off for each buffer in it, saying `helia sync: DIR is no longer
  trusted; sync is off for NAME` (a save meanwhile is then the core's, R25); every daemon
  connection whose socket serves only untrusted projects MUST be closed; and a `serve`,
  `build` or `sync.sh` run started there MUST be killed (as the `lsp` package stops its
  servers, `spec/packages/lsp.md#R38`). Each replica exchange MUST check its tree's trust
  just before it connects; untrusted, nothing is sent and the exchange is not answering.
- **R91.** Only a command the owner invoked MAY ask the trust question (R3, R33). A fetch
  that nobody invoked (R1's prefetch, a refresh after a daemon's `ready` or `rebuilt`, a
  reconnection, R59's list refresh) MUST do nothing in an untrusted project: no question, no
  program, no socket (extending R34 from the prefetch to every background fetch).
- **R92.** A command that waited for trust (R35) MUST run again with the buffer it was
  invoked in as its buffer (its project, point and list row), not whatever buffer is current
  when the answer comes; a command whose buffer is gone is dropped (R35).
- **R93.** Sync mode belongs to a buffer and the file it visited when it was turned on. When
  a synced buffer comes to visit another file or none (`write-file`, a rename,
  `set-visited-file-name`), sync mode MUST be turned off for it before anything more is
  sent, and comes back only by R75's checks for the new file. Nothing MUST be sent to a
  replica, or written by R79, for a path the buffer no longer visits while it is live; R79's
  direct write of the text sent is only for a buffer that was killed.
- **R94.** `helia-default-root` and `helia-author` MUST be the owner's to
  set (an init file, `M-x package-set`, the owner's keys): from a guarded package, a
  guarded hook or timer, or a remote-control client they are refused (`not-granted`
  `helia-NAME is the owner's to set ...`). They choose which notes the commands outside a
  project write to and whom new entries name as author.
- **R95.** Withdrawn (2026-11-29, HEL-0024): R50's search is gone.
- **R96.** `helia-notes-preview-browser` MUST NOT open an entry's page from a `helia serve`
  this editor runs for another project (R69's one run per editor): it says `helia: serving
  ROOT, not this project` and opens nothing.
- **R97.** Arming a page for a PDF (R27, R88) MUST first stop the wait of any page armed
  before (its capture cancelled), so that only the last page armed gives an entry its PDF;
  `helia-fetch-pdf-cancel` cancels that one.
- **R98.** A PDF's file is written whole before the entry's `pdf` field is set
  (`ref.fetch_pdf`'s order), so that a crash or a failed set leaves at most a file that R87
  takes next time, never a field naming a file that is not there.

### Hardening, third pass (2026-11-22)

- **R99.** Today's date (daily notes, R58's defaults) MUST be the date in the time zone
  the rest of the system uses: `TZ` when it is set, else `/etc/localtime`; past the zone
  file's last transition the offset MUST come from the file's footer rule (TZif version 2
  and later, the POSIX `TZ` string) and not stay at the last transition's, so that summer
  time is kept in years the file lists no transitions for (zone files are compiled "slim"
  by default since tzdata 2020b, and even "fat" ones end in 2037).

### Ninth pass (2026-11-24)

- **R100.** Only a command the owner invoked MAY wait for trust (R3, R92). The same
  command invoked by another principal (a guarded package's command, hook or timer, or a
  remote-control client) in an untrusted project MUST fail with the core's untrusted
  message for `helia` and MUST NOT be kept to run again; nothing it asked for runs when
  the project is later trusted, and it does not put the trust question (R91). A command
  that waited MUST run again, when it does, as the owner's only because the owner invoked
  it, never because nobody is acting when the answer comes.

### Tenth pass (2026-11-25)

- **R101.** `helia serve` MUST be started with `--allow-edit` exactly when
  `helia-serve-allow-edit` is on, and without it otherwise (the default). The setting MUST
  be the owner's to set: from a guarded package, a guarded hook or timer, or a
  remote-control client it is refused. It decides whether pages the server serves on this
  machine may write the notes (helia answers such writes from loopback hosts only).

### Thin client (2026-11-29, HEL-0024)

- **R102.** Where no daemon answers a call (no socket file, or `Unreachable`, R37), in a
  trusted project, the package MUST start `helia daemon --socket SOCKET` in the project's
  root through the choke point as principal `helia`, its output kept in the buffer
  `*helia daemon ROOT*` (not shown, at most 1 MiB of characters), and send the call when the
  socket is there; calls made meanwhile wait with it. At most one daemon per socket is
  started while it runs. A daemon that has not answered within 120 s fails the calls
  waiting (`helia: helia daemon did not answer within 120 s; see *helia daemon ROOT*`); one
  that ends first fails them by R6. The first calls sent to it may take the rest of the
  120 s (its first build). It is killed when its project is no longer trusted (R90).
- **R103.** An entry's buffer visiting a file in a trusted project MUST be served by `helia
  lsp` whether or not `global-lsp-mode` is on, as `eglot-ensure` in `helia-mode-hook`
  (`Lsp::lsp_ensure`, lsp R64), when its file is visited and when a command that needs the
  server runs; no other language's buffers are served by this. Without the `helia` program
  nothing is started at a visit (the commands say why when run).

### Functions (audit, 2026-11-30)

What the package already computes that other code asks for. helia.el's helpers for these
are internal (`helia-notes--root`), so they keep the package's prefix (edom decision 0184;
spec/packages/model.md R8). They change nothing (`pure`).

- **R104.** `edom-helia-root` MUST give the current buffer's project as section 2 and R2 find
  it (a list's, reader's or query's own project first), as a directory name ending in `/`,
  and fail as R2 does outside one.
- **R105.** `edom-helia-recent` MUST give the ids of R47's recent entries, the most recent
  first, nil when there are none. Either function given an argument MUST fail with
  `bad-input` `NAME takes no argument`.

## 5. State and persistence

In memory: daemon connections and pending calls (by socket and id), jobs (by number), each
project's index (R44, with pending created entries), the daemons edom started and the calls
waiting for them (R102), recent entries (R47), the unlisted switch (R46),
list, view and query buffers, the commands waiting for trust (R35), the found program, the
runs (R69), the sync's buffers (R77), the armed PDF page (R88). Nothing of
this is saved: after a restart the index is fetched again and the recent list is empty.

On disk the package writes only: entries through their buffers; a synced buffer's text
directly when the replica does not take it (R25, R79), atomically when its buffer has gone.
It reads `.helia/sync/socket` (R76) and synced files (R80);
each unreadable or oversized file is treated as absent, as each rule says. helia writes
everything else.

## 6. Errors

| Kind | Message | When |
|---|---|---|
| `helia-error` | `helia: not in a helia project, and the default notes directory is not one` | R2 |
| `helia-error` | `helia: no entries found`, `helia: no entry or URL "X"`, `helia: entry.create returned no path`, `helia: could not locate a file for entry `ID' under ROOT`, `No such entry` | R7, R11, R16, R50 |
| `helia-error` | `helia: this entry has no #helia.meta(...) header`, `helia: the entry changed while helia read it; try again` | R53 |
| `helia-error` | `helia: going to a definition is helia lsp's, ...`, `helia: formatting is helia lsp's, ...` | R15, R17 |
| `helia-error` | `Not a helia list buffer`, `Not a helia entry list`, `No entry on this line`, `helia: no entry reference in this row`, `No column here`, `Not a helia view buffer`, `Nothing to follow here`, `Not on an entry`, `Not on an entry page`, `No more targets`, `No previous page`, `No next page`, `Not a helia query buffer` | R18 to R20 |
| `helia-error` | `helia: no executable sync.sh in ROOT` | R72 |
| `helia-error` | `helia sync: not in sync mode`, `helia sync: not in a synced tree` | R75, R77 |
| `helia-error` | `helia: ID's PDF asset A is not below the asset directory`, `helia: ID has no PDF; M-x helia-fetch-pdf looks for one`, `helia: ID's PDF FILE is not there; ...`, `helia: ID's PDF is at URL; edom has no web view here to open it in` | R26 to R28, R84 |
| `helia-error` | `helia: PATH is outside ROOT` | R49 |
| (reply text) | `helia-daemon: MESSAGE (CODE)` (a reference refused by `ref.fetch_pdf` among them), `helia-daemon: MESSAGE (METHOD)`, `helia: helia daemon ended (STATUS) before it answered; ...`, `helia: helia daemon did not answer within 120 s; ...`, `helia: no daemon answers in ROOT, and `PROGRAM daemon' could not start: E` | R6, R37, R102 |
| `bad-input` | `helia: no port N` | R32 |
| `bad-input` | `edom-helia-root takes no argument`, `edom-helia-recent takes no argument` | R105 |
| `bad-input` | `helia: no visibility LEVEL`, `helia: no date TEXT` | R55, R58 |
| `not-granted` | `helia-NAME is the owner's to set ...` | R94 |
| (echo area) | `helia sync: DIR is no longer trusted; sync is off for NAME`, `helia: serving ROOT, not this project` | R90, R96 |
| (echo area) | R3's, R6's, R22's, R25's and R69's messages; `helia sync: ...` (R77 to R80); the PDF progress messages | as cited |

## 7. Security

The package runs as principal `helia`, which may run `helia` (or the owner's
`helia-executable`, which the `lsp` package may also run; `helia daemon` among its runs,
R102) and a trusted tree's `sync.sh`. It fetches nothing from the web.

What reaches it, and its bounds:

- **A notes tree's code** (Typst code blocks run by `helia build`, `serve`, the daemon's
  builds; `sync.sh`): runs only in a trusted tree (R3, R33 to R36; SEC-0005).
- **The tree's files** (`helia.toml`, `.helia/daemon.sock`, `.helia/sync/socket`, entries
  edited by collaborators or other devices): a socket is used only in a trusted tree and only
  if it is the user's (R34, R37, R75, R76); paths from `helia.toml` and from helia's answers
  stay under the root (R49, R84); files are read bounded (R62, R76, R80, R85).
- **helia's answers** (the daemon, the replica): sizes bounded (R43, R82),
  rendered off the editor's thread and bounded (R65), shown one row per line (R66), their
  links limited to web schemes (R64); a replica's merged text replaces the buffer only as
  one undoable transaction (R24, R78).
- **Trust withdrawn** (`untrust-directory`): sync stops, daemon connections close and the
  runs end in the tree (R90); nothing in the background asks the question (R91); a command
  re-run after trust acts on the buffer it was given (R92).
- **A guarded package or a remote-control client**: runs none of the `external` commands
  without the owner (`spec/security/principals.md`), and cannot set the settings that
  choose where notes are written, who their author is or whether unsaved text is sent
  (R94).
- **A collaborator's entries and the tree's links**: no path from helia leaves the root
  (R49); an asset opened is below the asset directory (R84).
- **Arguments** go to helia only as JSON-RPC parameters (and `helia daemon --socket` as
  argv, never through a shell); Datalog and Typst values are quoted (R60).
- **The web**: the package reaches none. Looking for a reference's PDF is the daemon's
  (`ref.fetch_pdf`, R26), with helia's own HTTP client and its bounds, not edom's network
  choke point: helia, not edom, decides which hosts an answer may send it to (HEL-0024
  records this). A PDF a page of the default profile gave is checked for size here and
  handed to helia as a file (R88).

## 8. Performance

- **P1.** Nothing waits on the editor's thread (R4); candidates are made on a worker (R7).
  HEL-0011 measured 60 to 100 ms for `entries.list` of 4 510 entries and 0.9 to 3.5 ms per key
  in the picker (debug build; `docs/design/measurements.md`). No test bounds them.
- **P2.** The editor's thread MAY read these files, each bounded: the sync pointer (4 KiB,
  R76), a synced file at enable (8 MiB, R81), and the metadata of each ancestor directory
  looking for `helia.toml` or `.helia/sync/socket` (and of a starting daemon's socket each
  poll, R102). Nothing else blocks it.
- **P3.** A synced buffer's merge (`common_ends`, `merge_apart`) runs on the editor's thread
  in time linear in the buffer's characters (at most 8 MiB, R81).
- **P4.** `entry.set`'s refresh (R59) costs one helia call per open list (R67); a header
  edit costs one `meta.edit` round trip (HEL-0024: 1 to 5 ms).

## 9. Conformance

Tests in `tests/helia.rs` (H), `tests/helia_pdf.rs` (P), `tests/helia_real.rs` (T), unit
tests in `src/` (U). P and T run the real `helia` (its daemon and language server, from
helianthus's `edom-thin` branch on); without one on PATH they skip, and
`EDOM_REQUIRE=helia` makes that a failure.

| Rule | Test |
|---|---|
| R1 | H `helia_is_looked_for_on_edoms_exec_path_at_startup` |
| R2 | unchecked |
| R3 | H `an_untrusted_project_is_asked_about_at_once_and_the_command_goes_on_when_trusted`, `declining_trust_says_the_command_did_not_run_and_then_why` |
| R4 | H `a_new_entry_is_made_by_the_daemon_and_shown_in_the_window`; T `without_a_daemon_one_is_started_and_answers` |
| R5 | withdrawn |
| R6 | H `without_a_daemon_or_a_helia_program_the_echo_area_says_why`; T `a_daemon_that_cannot_start_says_why` |
| R7 | H `the_picker_opens_at_once_and_its_entries_are_kept_current_by_the_daemon`, `an_answer_given_before_the_entries_arrive_is_asked_again_with_them`; U `lib.rs::entries_read_from_the_daemon_and_match_on_everything` |
| R8 | H `the_picker_opens_at_once_and_its_entries_are_kept_current_by_the_daemon`, `without_a_subscription_the_kept_entries_show_at_once_and_are_fetched_again` |
| R9 | H `find_lists_entries_recent_first_and_visits_or_creates` (HEL-0021's check), `a_new_entry_is_made_by_the_daemon_and_shown_in_the_window` |
| R10 | H `find_lists_entries_recent_first_and_visits_or_creates` (recent first and `SPC r u`) |
| R11 | H `find_lists_entries_recent_first_and_visits_or_creates`, `insert_todo_here_and_backlinks_edit_through_transactions` |
| R12 | H `every_template_writes_the_author_from_the_project_the_setting_or_the_login` |
| R13 | T `add_tag_appends_to_the_header_in_the_buffer_keeping_the_others`, `add_tag_adds_the_field_to_a_header_without_tags_and_works_from_a_list_row`, `visibility_is_picked_or_set_by_key_as_one_undo_step` (the header edits themselves: helianthus's meta_edit unit tests and its daemon contract test) |
| R14 | H `the_agenda_lists_todos_and_its_keys_act_on_rows`; U `lib.rs::statuses_cycle_and_unknown_ones_start_over` |
| R15 | T `format_buffer_is_helia_lsps_formatting_in_one_step`, `without_a_language_server_formatting_and_definitions_say_why` |
| R16 | H `a_typed_or_clipboard_url_inserts_a_typst_link`, `a_selection_is_the_links_text_and_a_bare_url_becomes_a_link_in_place`, `insert_link_puts_an_at_reference_at_point`; U `link.rs::urls_and_markup`, `a_bare_url_at_point` |
| R17 | T `go_to_definition_is_helia_lsps`, `without_a_language_server_formatting_and_definitions_say_why` (the definitions themselves: helianthus's helia-lsp tests) |
| R18 | H `the_agenda_lists_todos_and_its_keys_act_on_rows`; T `the_agenda_is_one_entries_list_with_status_due_and_priority`; U `list.rs::entry_lists_sort_by_due_date_and_group_by_tag`, `query_rows_have_a_column_per_key`, `rows_have_the_fields_entries_list_gives` |
| R19 | H `a_preview_follows_links_with_history_and_backlinks`; U `html.rs::an_entry_renders_as_text_with_targets`, `authors_linked_to_their_entry_win_and_markup_is_decoded`, `view.rs::targets_lead_to_listings`, `xref.rs::a_let_is_found_by_its_name` |
| R20 | unchecked (query rows by U `list.rs::query_rows_have_a_column_per_key`) |
| R21 | H `serve_build_and_sync_run_with_their_output_in_buffers` |
| R22 | H `preview_in_browser_starts_the_server_and_opens_the_page_when_it_answers`, `preview_in_browser_gives_up_when_the_server_exits_or_never_answers` |
| R23 | H `typing_in_a_synced_buffer_sends_nothing_until_it_is_saved` |
| R24 | H `another_devices_change_comes_into_an_unmodified_buffer_as_one_undo_step`, `another_devices_change_merges_beside_unsaved_edits`; U `sync.rs::only_what_differs_is_replaced`, `typing_and_a_merge_apart_are_both_kept` |
| R25 | H `saving_with_the_replica_down_writes_the_file_and_says_so`, `a_quit_waits_for_a_save_out_to_the_replica`, `the_generic_watcher_leaves_a_synced_buffer_to_the_replica` |
| R26 | P `an_arxiv_reference_gets_its_pdf_from_arxiv`, `the_landing_pages_citation_pdf_url_is_followed`, `entries_that_are_not_references_are_refused_and_untrusted_projects_asked_about`, `an_entry_with_a_pdf_is_left_alone_unless_asked_again`, `a_failed_fetch_says_why` (the search itself: helianthus's e2e test ref_fetch_pdf_through_the_daemon) |
| R27 | P `a_paywalled_paper_opens_its_page_and_the_pdf_it_shows_is_kept`, `a_pdf_fetched_after_the_owner_moved_on_does_not_take_the_window`, `waiting_for_a_pdf_can_be_cancelled` |
| R28 | P `an_entrys_pdf_asset_opens_in_a_pdf_buffer_and_again_in_the_same_one`, `an_entry_without_a_pdf_says_to_fetch_one`, `a_pdf_only_on_the_web_opens_in_a_page_of_the_default_profile`, `an_asset_outside_the_asset_directory_is_refused` |
| R29 | H `entries_are_in_helia_mode_with_its_keys_and_helia_lsp`, `evil_indent_and_newline_follow_brackets_in_entries` |
| R30 | H `settings_are_read_from_the_registry_and_kept_across_disable_and_enable` |
| R31 | H `helia_is_looked_for_on_edoms_exec_path_at_startup` (no project's environment; the places are edom's processes R87's tests) |
| R32 | the distribution's every_package_but_those_off_by_default_is_enabled_in_a_new_session (off by default); the port check unchecked |
| R33 | H `an_untrusted_project_is_asked_about_at_once_and_the_command_goes_on_when_trusted` |
| R33a | H `no_trust_question_when_there_is_neither_a_daemon_nor_a_helia_program` |
| R34 | `tests/core_trust.rs::helia_runs_nothing_in_an_untrusted_notes_tree`; P `tests/helia_pdf.rs::entries_that_are_not_references_are_refused_and_untrusted_projects_asked_about`; T `no_daemon_is_started_in_an_untrusted_project`; the daemon socket not connected and the sync check unchecked |
| R35 | H `an_untrusted_project_is_asked_about_at_once_and_the_command_goes_on_when_trusted`, `declining_trust_says_the_command_did_not_run_and_then_why`; one per command and a killed buffer unchecked |
| R36 | unchecked |
| R37 | T `without_a_daemon_one_is_started_and_answers` (no socket); `core/src/net.rs` socket owner tests; the error forms unchecked |
| R38 | unchecked |
| R39 | withdrawn |
| R40 | withdrawn |
| R41 | withdrawn |
| R42 | withdrawn |
| R43 | U `core/src/jsonrpc.rs::tests::a_daemon_line_over_the_limit_closes_the_connection` |
| R44 | H `the_picker_opens_at_once_and_its_entries_are_kept_current_by_the_daemon`, `without_a_subscription_the_kept_entries_show_at_once_and_are_fetched_again`; the failure path unchecked |
| R45 | H `find_lists_entries_recent_first_and_visits_or_creates` (`-find` only) |
| R46 | H `find_lists_entries_recent_first_and_visits_or_creates` |
| R47 | H `find_lists_entries_recent_first_and_visits_or_creates` (order); the cap unchecked |
| R48 | H `find_lists_entries_recent_first_and_visits_or_creates` (a `cursor`); `$CURSOR` unchecked |
| R49 | U `lib.rs::paths_from_helia_stay_under_the_root` |
| R50 | withdrawn |
| R51 | H `insert_todo_here_and_backlinks_edit_through_transactions` |
| R52 | |
| R53 | T `a_failed_header_edit_from_a_list_row_closes_the_buffer_it_opened`; the buffer changed meanwhile unchecked |
| R54 | T `add_tag_appends_to_the_header_in_the_buffer_keeping_the_others` |
| R55 | H `a_visibility_from_lisp_must_be_one_of_the_five`; T `visibility_is_picked_or_set_by_key_as_one_undo_step` |
| R56 | T `add_tag_adds_the_field_to_a_header_without_tags_and_works_from_a_list_row` (success), `a_failed_header_edit_from_a_list_row_closes_the_buffer_it_opened` (failure) |
| R57 | withdrawn |
| R58 | U `date.rs::only_real_dates_are_dates`; H `a_due_date_that_is_no_date_is_refused_and_nothing_is_sent`; the priority's choices unchecked |
| R59 | H `the_agenda_lists_todos_and_its_keys_act_on_rows` |
| R60 | U `link.rs::urls_and_markup`, `link_text_ending_in_a_backslash_or_with_brackets_stays_in_its_block` |
| R61 | withdrawn |
| R62 | withdrawn |
| R63, R68, R73, R74 | unchecked |
| R67 | T `the_agenda_is_one_entries_list_with_status_due_and_priority`; U `list.rs::rows_have_the_fields_entries_list_gives` |
| R64 | U `html.rs::only_web_and_mail_links_become_url_targets` |
| R65 | H `a_page_over_8_mib_is_refused_and_history_keeps_100_pages` (the size and the history; off the editor's thread by reading) |
| R66 | U `list.rs::a_cell_with_a_line_break_stays_on_its_row` |
| R69, R72 | H `serve_build_and_sync_run_with_their_output_in_buffers` (R69's `helia: already serving`, R72's missing script); the rest unchecked |
| R70 | H `a_killed_builds_last_output_does_not_reach_the_next_build` |
| R71 | H `a_program_buffer_keeps_only_its_last_four_mib` (the cap; the decoding unchecked) |
| R75 | H `sync_mode_is_not_turned_on_in_an_untrusted_tree` |
| R78 to R80 | unchecked |
| R76 | H `a_relative_replica_pointer_names_no_replica` |
| R77 | |
| R81 | H `a_synced_file_too_large_to_read_is_not_synced` |
| R82 | H `a_replica_trickling_its_answer_is_not_answering_after_the_timeout` (the total time), U `core/src/net.rs::tests::an_exchange_is_bounded_in_size_and_in_time` (the exchange's time and the 16 MiB answer) |
| R83 | P `a_pdf_on_this_machine_or_the_local_network_is_never_fetched` (end to end through the real daemon); helianthus's http unit tests (every address form, a name resolving to a private address, a redirect to this machine) and e2e tests ref_fetch_pdf_never_fetches_this_machine_or_the_local_network and without_the_test_allowance_this_machine_is_never_fetched (ref.add too); the sizes and times unchecked |
| R84 | P `an_asset_outside_the_asset_directory_is_refused` |
| R85 | withdrawn |
| R86 | unchecked (the setting passed as `email`) |
| R87 | P `an_entry_with_a_pdf_is_left_alone_unless_asked_again` |
| R88 | P `a_paywalled_paper_opens_its_page_and_the_pdf_it_shows_is_kept`, `waiting_for_a_pdf_can_be_cancelled`, `a_page_pdf_over_the_size_limit_is_refused` |
| R89 | P `a_pdf_only_on_the_web_opens_in_a_page_of_the_default_profile` |
| R90 to R92 | untested (third pass, 2026-11-21) |
| R93 | `a_synced_buffer_written_elsewhere_stops_syncing` (write-file; a rename through `after-rename-file-hook` untested) |
| R94 | untested (third pass, 2026-11-21) |
| R95 | withdrawn |
| R96 to R98 | untested (third pass, 2026-11-21) |
| R100 | the distribution's a_helia_command_remote_control_ran_does_not_wait_for_trust (through remote control's socket) |
| R101 | H `serve_takes_allow_edit_only_when_the_owner_turns_it_on` (the arguments; the owner-only refusal untested) |
| R103 | T `go_to_definition_is_helia_lsps`, `format_buffer_is_helia_lsps_formatting_in_one_step` (both with `global-lsp-mode` off), `without_a_language_server_formatting_and_definitions_say_why` |
| R102 | T `without_a_daemon_one_is_started_and_answers`, `a_daemon_that_cannot_start_says_why`, `no_daemon_is_started_in_an_untrusted_project`; the 120 s wait and the kill on lost trust unchecked |
| R104 | H `the_root_and_the_recent_entries_are_functions_of_the_registry` |
| R105 | H `the_root_and_the_recent_entries_are_functions_of_the_registry` |

Keys: H `the_owners_spc_r_keys_reach_defined_commands`.

Unchecked: R2, R20's edit buffer, R32's port check, R36, R38, R43, R49, R63, R64,
R68, R73 to R75, R78 to R80, R86, R90 to R94, R96 to R98, P1 to P4, and the parts the table
names. Withdrawn (2026-11-29, HEL-0024): R5, R39 to R42, R50, R57, R61, R62, R85, R95.

Third pass (2026-11-22): R99 untested.

Ninth pass (2026-11-24): R100 unchecked. Of the security rules, R3's test
(`an_untrusted_project_is_asked_about_at_once_and_the_command_goes_on_when_trusted`) runs
the command as the owner, in the core, and never as a guarded package through the Lisp
host or as a remote-control client through its socket, so it cannot see who the re-run
is for (divergence 34); R94 (settings the owner's) has no test at all, through any
boundary (test does not cross the boundary).

### Tests to tag

The tests the table cites carry `// spec:` comments for those rules (tagged 2026-11-21,
and the P and T tests 2026-11-29).

## 10. Divergences

Paths are under `src/` unless they say otherwise.

1. **R40** (resolved 2026-11-21): a CLI run reads at most 64 MiB and is killed after 120 s
   by a watchdog thread (`lib.rs`, `HELIA_CLI_OUTPUT_LIMIT`, `HELIA_CLI_TIMEOUT`); H
   `a_cli_run_that_hangs_or_prints_too_much_is_killed`.
2. **R41** (resolved 2026-11-21): every argument taken from the owner or an entry goes
   through `cli::operand`, which refuses a leading `-`, and so does `ref add`'s input; U
   `cli.rs::arguments_that_look_like_options_are_refused`.
3. **R43** (resolved 2026-11-22, leftovers): the daemon reader reads at most
   `MAX_MESSAGE` (64 MiB) and its newline, and a longer line closes the connection
   (`core/src/jsonrpc.rs`); U `core/src/jsonrpc.rs::tests::a_daemon_line_over_the_limit_closes_the_connection`.
4. **R49** (resolved 2026-11-22, leftovers): every path helia gives goes through
   `under_root` (`lib.rs`, `xref.rs`, `view.rs`), which refuses one that leaves the root; U
   `lib.rs::paths_from_helia_stay_under_the_root`.
5. **R55** (resolved 2026-11-21): a level given by Lisp is refused with `bad-input` unless
   it is one of the five (`edit.rs`); H `a_visibility_from_lisp_must_be_one_of_the_five`.
6. **R56** (resolved 2026-11-21): a buffer opened only for the edit is removed when the
   edit fails too (`edit.rs`); H
   `a_failed_header_edit_from_a_list_row_closes_the_buffer_it_opened`.
7. **R58** (resolved 2026-11-21): the due date must be a real `YYYY-MM-DD` date
   (`date::valid_date`) or nothing is sent; U `date.rs::only_real_dates_are_dates`, H
   `a_due_date_that_is_no_date_is_refused_and_nothing_is_sent`.
8. **R60** (resolved 2026-11-21): `escape_text` escapes `\`, `[` and `]` (`link.rs`); U
   `link.rs::link_text_ending_in_a_backslash_or_with_brackets_stays_in_its_block`. `[` is
   escaped too so that an unbalanced one cannot take the closing bracket either.
9. **R61** (resolved 2026-11-21): one search keeps every entry's source once asked and the
   (entry, name) pairs looked for, across all import paths, and asks for at most 64 entries
   (`xref.rs`, `XREF_MAX_ENTRIES`); H
   `go_to_definition_asks_for_each_entry_once_and_for_at_most_64`. A second name looked
   for in an entry already read uses the source kept, so `import "b": f as g` beside
   `import "b": *` still finds either.
10. **R64** (resolved 2026-11-22, leftovers): only `http:`, `https:` and `mailto:`
    links become URL targets (`html.rs`); U `html.rs::only_web_and_mail_links_become_url_targets`.
11. **R65** (resolved 2026-11-21): HTML over 8 MiB is refused and the rest rendered on a
    worker, the result dropped if another page was asked meanwhile; each history keeps 100
    pages (`view.rs`, `HELIA_PAGE_LIMIT`, `HELIA_VIEW_HISTORY`); H
    `a_page_over_8_mib_is_refused_and_history_keeps_100_pages`.
12. **R66** (resolved 2026-11-21): every cell and group line has its control characters
    shown as spaces (`list.rs`, `one_line`); U `list.rs::a_cell_with_a_line_break_stays_on_its_row`.
13. **R70** (resolved 2026-11-21): output is appended only while its run is the job's current
    one (`run.rs`); H `a_killed_builds_last_output_does_not_reach_the_next_build`.
14. **R71** (resolved 2026-11-21): each program buffer keeps its last 4 MiB of characters
    (`run.rs`, `HELIA_RUN_BUFFER_LIMIT`); H `a_program_buffer_keeps_only_its_last_four_mib`.
15. **R75** (resolved 2026-11-22, leftovers): turning `helia-sync-mode` on asks the
    trust question in an untrusted tree and fails (`sync.rs`); H
    `sync_mode_is_not_turned_on_in_an_untrusted_tree`.
16. **R76** (resolved 2026-11-21): a pointer that is not an absolute path names no replica
    (`sync.rs`, `helia_sync_socket`); H `a_relative_replica_pointer_names_no_replica`. The
    test checks the rule; the old failure (a socket found relative to edom's working
    directory) depends on the test process's directory and was not reproduced.
17. **R81** (resolved 2026-11-21): a synced file that cannot be read within 8 MiB leaves
    sync mode off (`helia-sync-mode` says `helia sync: cannot read NAME: ERROR`); H
    `a_synced_file_too_large_to_read_is_not_synced`.
18. **R82** (resolved 2026-11-22, leftovers): the package waits at most the timeout
    on a thread of its own, and the exchange itself (`json_exchange`) now reads within the
    timeout in all and at most 16 MiB (`EXCHANGE_ANSWER_LIMIT`), so its thread ends too; H
    `a_replica_trickling_its_answer_is_not_answering_after_the_timeout`, U
    `core/src/net.rs::tests::an_exchange_is_bounded_in_size_and_in_time`.
19. **R84** (resolved 2026-11-22, leftovers): `PdfConfig::file` refuses an `assets`
    or `pdf-dir` that is absolute or climbs out and an id with `/`, `\` or `..`, before
    anything is fetched or written, and `helia-open-pdf` holds the asset directory to it; U
    `pdf.rs::a_pdf_is_written_only_under_the_asset_directory`.
20. **P2**: R4's "nothing waits on the editor's thread" is not met to the letter: the files
    listed in P2 are read on it (`lib.rs:1436`, `pdf.rs:759`, `sync.rs:440`,
    `sync.rs:505`, `xref.rs:416`). P2 now allows these, bounded.
21. **R6** (wording, resolved 2026-11-21 in the spec): R6 now gives the whole message.
22. **R26 and section 7** (before this pass) said the fetch is held to the five hosts; the
    code and HEL-0013 add each host an answer names, for that run (`pdf.rs:393`). R83 states
    it; whether vouching should be narrowed (a compromised API answer admits any public host
    for one `GET` of up to 100 MiB) is open.
23. **R33a** (resolved 2026-11-22, leftovers, the owner's decision): with neither a
    daemon socket nor an installed `helia`, the trust question is not asked and the command
    fails with R6's message, as lsp does (`helia_gate`); H
    `no_trust_question_when_there_is_neither_a_daemon_nor_a_helia_program`.

Found in the third pass (2026-11-21); the rules stand, the code is to follow. The resolved
items above were checked against the code and their tests (each test asserts its rule;
R82's and R76's are as their notes say).

Resolved on 2026-11-22 (branch `data-and-packages`): 24 in part (R90: `helia_trust_changed`
kills the `serve`, `build` and `sync.sh` runs of a tree no longer trusted, not to be
restarted, and turns sync mode off for its buffers, saying so; daemon connections are not
closed and `helia_sync_send` still does not check trust, untested); 27 (R93: the core runs
`after-set-visited-file-name-hook` after `write-file` to a new name, `spec/core/files.md#R85`;
helia turns sync off for a buffer that no longer visits its synced file, and the direct
write is only for a buffer that is gone); 29 (R95: the core's `RealFs::read_dir` no longer
follows a link to tell a directory, `spec/security/broker.md#R57`, so `find_entry_file`
does not descend one; untested, `MemFs` has no links). The texts as found:

24. **R90**: `helia_trust_changed` (`lib.rs:944` to `:956`) only runs the commands that
    waited; nothing turns sync mode off, closes a daemon connection or kills a run when a
    tree is untrusted, and `helia_sync_send` (`sync.rs:651` to `:745`) never checks trust:
    after `untrust-directory` a synced buffer goes on sending its text (live, with
    `helia-sync-live`, at every pause) to the socket the tree names, and `helia serve` goes
    on building the tree's code.
25. **R91**: a daemon's `rebuilt` or `ready` (`lib.rs:886`, `index.rs:212` to `:223`) calls
    `helia_index_refresh`, whose `helia_call` (`lib.rs:648`) takes an untrusted project to
    the CLI path, and `helia_cli` (`lib.rs:722`) asks the trust question: an open daemon
    connection to a tree untrusted meanwhile makes the question appear with no command
    pressed. R59's refresh does the same.
26. **R92**: the re-run is `run_command_with_args(command, prefix, args)` (`lib.rs:953`),
    which runs in the current buffer; `again.buffer` is only checked to be alive
    (`lib.rs:950`). Answering the question from another buffer makes `-add-tag`,
    `-todo-here` or a list-row command act on that buffer, possibly in another (trusted)
    project.
27. **R93**: no hook follows a synced buffer's file (no `RenameFile` hook, nothing after
    `write-file`, `lib.rs:2604` to `:2626`); `Synced.path` keeps the old path
    (`sync.rs:528`), so the next save sends the buffer's text to the replica as the old
    entry's (`sync.rs:694`), and the direct write treats a buffer visiting another file as
    killed and writes the text to the old path (`sync.rs:764` to `:775`). A buffer written
    out of the tree with `write-file` thus still writes into the synced tree, and every
    device gets its text.
28. **R94**: met by the core, not the package: the manifest's settings (`lib.rs:2497` to
    `:2545`) have no check of their own, but a guarded package's or remote-control client's
    only path to them, `package-set`, is refused for any package not its own
    (`core/src/principal.rs:476` to `:488`; spec/packages/api.md#R44). The message is the
    core's (`package-set: only the owner sets the settings of a package other than the
    code's own: ...`), not R94's, and no test sets a helia setting so.
29. **R95**: `find_entry_file` (`lib.rs:1449` to `:1471`) descends every `is_dir` entry,
    and `DirEntry::is_dir` follows symbolic links (`core/src/fs.rs:127`, `:850`): a link in
    the notes to `/` or `~` makes an id's file found, visited and saved outside the root.
30. **R96**: `helia_when_serving` (`run.rs:393` to `:455`) probes the port and opens the page
    whichever project the running server is for (`Running.root` is not compared).
31. **R97**: `helia_arm_pdf` (`pdf.rs:980` to `:991`) replaces `pdf_armed` without
    cancelling the earlier page's capture, which the core keeps per page
    (`core/src/web/download.rs:152`): the earlier page's next PDF still becomes its entry's
    PDF, and `helia-fetch-pdf-cancel` (`pdf.rs:1054`) cancels only the last.
32. **R98**: met (`search_and_write` writes before `helia_pdf_written` sets the field,
    `pdf.rs:648`, `:912`); listed so that a change keeps it. Untested.

Found in the third pass of 2026-11-22, by reading the code; the rule stands, the code is
to follow:

33. **R99** (resolved in the fourth round, untested: the date depends on the machine's zone): `helia_today` asks the system's `localtime_r` (`edom_api::time::local_date`), which follows `TZ` and the zone file's footer rule, and gives UTC where that answers nothing (the package's own zone-file reader was removed on 2026-11-28). As found: `helia_today` reads only `/etc/localtime` (`lib.rs:1485-1495`), never `TZ`,
    and `utc_offset` takes the last transition before now (`date.rs:56-63`) and ignores the
    footer: with a slim zone file, or after 2037, a summer evening's daily note gets the
    next day's or the previous day's date. Today's macOS ships fat files to 2037
    (`/var/db/timezone/zoneinfo/America/New_York` ends `2037-11-01`), so not serious now.

### Ninth pass (2026-11-24)

Item 26 (R92) was checked against the code and is still open: `helia_trust_changed`
(`lib.rs:996-1006`) checks only that `again.buffer` is alive and runs
`run_command_with_args`, which acts on the current buffer.

34. **R100, R91, R3 (medium: another principal's command runs as the owner).**
    `helia_gate` (`lib.rs:932-978`) parks every command that meets an untrusted project,
    whoever invoked it: it puts the trust question (`:961`) and keeps the command name,
    prefix and arguments in `AfterTrust` (`:964-970`), which records no principal.
    When the owner trusts the tree, `helia_trust_changed` runs each one again with
    `run_command_with_args` (`:1005`) from the trust hook, where no principal acts, so
    the command runs as the owner's, in whatever buffer is current then (item 26). A
    guarded package granted `external`, or a remote-control client whose `run` the owner
    allowed once, thus has `helia-notes-sync` (the tree's `sync.sh`: pull, commit,
    push), `helia-notes-build` or `helia-notes-new TITLE` run later as the owner, by an
    answer the owner gave to a question about trusting a directory, not about the
    command; the echo area naming the command went to the moment of the package's
    invoke. It is the one place among the packages that defers a command's run
    (`grep run_command packages/*/src`). Found by reading, ninth pass (looking for a
    missing principal that falls back to the owner).

### Resolution, ninth pass (round 9, 2026-11-24)

- Item 34 resolved: `helia_gate` keeps a command for after trust only when the owner acts
  (`Ed::acting_principal` is `None`, package API 27); another principal's fails with the
  untrusted message, puts no question and is not kept.
- Item 26 resolved: a command that waited runs again only if the buffer it was asked from
  is current; otherwise the echo area says to run it there again.
- R94 (settings the owner's) is still untested at any boundary.

### Tenth pass (2026-11-24)

Item 34's resolution was checked against the code and holds: `helia_gate` refuses, with
no question and nothing kept, whenever `acting_principal` is set (`lib.rs:945-947`),
which counts remote control's serving (`core/src/principal.rs:383-388`); since protocol 21
a hook's or timer's request that names no init file acts as its package or `(unknown)`
(`lisp-host/src/host.rs:536-554`), so a guarded package's timer cannot park a command for
the owner. Item 26's holds: the command runs again only in the buffer it was asked from
(`lib.rs:1008-1020`). A command parked by the owner's own hook function or timer runs
again as the owner, which is his code's choice. Not checked through the boundary: no test
has a guarded package's command, hook or timer reach `helia_gate` through the host (the
round-9 test is remote control's,
`tests/integration/tests/boundary.rs::a_helia_command_remote_control_ran_does_not_wait_for_trust`).

### Thin client (2026-11-29, HEL-0024)

Resolved by removal: the divergences above about the CLI path (its bounds, its argument
check, its trust question, `helia_cli`), the header reader (`header.rs`), the formatter
(`format.rs`), the definition search (`xref.rs`, `XREF_MAX_ENTRIES`), the file search by
id (R50, R95), `helia.toml`'s line scanner (R85) and the PDF fetcher's hosts (R83) name
code that no longer exists; their rules are withdrawn or rewritten (R4 to R6, R13, R15,
R17, R26, R34, R37, R53, R54, R67, R84, R86 to R88, R98, R102). New open points:

- The PDF search reaches the web through helia's own HTTP client, not edom's choke point;
  R83 holds it there (a guarded client: resolved addresses checked, redirects included, no
  proxy, the old size and time bounds), tested end to end here and in helianthus. Not
  guarded: helia's external-source refresh (`helia external refresh`, not reached from
  edom) and the test-only `endpoints` path of an action's `ref.add` (Rust API, no daemon
  parameter reaches it).
- `ref.add` and `ref.fetch_pdf` hold helia's project lock while `ref.add` fetches
  (`ref.fetch_pdf` fetches without it); a list refresh during a slow `ref.add` waits.
- A daemon edom started stops when edom kills its run (trust withdrawn, R90; the
  package's runs at quit); one the owner started is never stopped by edom.
