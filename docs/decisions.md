# Decisions

Decisions about edom-helia since it has had a repository of its own (edom decision 0182).
Those made before are in edom's `docs/design/decisions/helia.md` (HEL-0001 to HEL-0023),
whose numbering these continue.

## HEL-0024 helia does helia's work; the package is a thin client (2026-11-29)

**Context.** The package had grown second implementations of what helia does: a reader of
the `#helia.meta(...)` header and a formatter (`header.rs`, `format.rs`, HEL-0016,
HEL-0017), a go-to-definition search over entries' sources (`xref.rs`, HEL-0007, HEL-0012),
a PDF fetcher with its own arXiv, OpenAlex, Semantic Scholar, Unpaywall and landing-page
chain (`pdf.rs`, HEL-0013), a line scanner of `helia.toml`, a CLI fallback that answered six
daemon methods by running `helia query/get/set/new` (`cli.rs`, the cause of HEL-0016's
lost tags), a directory walk to find an entry's file, three chained queries joined
client-side for a list refresh, and a tag cache with its own query. helianthus's own
documentation says editor modes are thin clients of its API that never parse entry files.
The owner approved changing helianthus for this.

**Decision.** Everything that understands a project is helia's, through its daemon and its
language server; the package keeps only what is edom's.

- helianthus gained, on its `edom-thin` branch: `meta.edit` (the byte-range edits
  that set a field or add or remove a tag in a text's header, by syntax tree, writing
  nothing), `config.get`, `ref.fetch_pdf` (with `from`, a local file to take, and `email`),
  and `entries.list`'s `fields`. Its `helia lsp` already gave `@base` entries' files as
  definitions; a test there now says so.
- Header edits ask `meta.edit` with the buffer's text and make its edits as one
  transaction (HEL-0016's reasons, unsaved text and one undo, hold: `meta.edit` is pure). A
  round trip is 1 to 5 ms, and the prompt still opens at once.
- `helia-goto-definition` and `helia-format-buffer` are `helia lsp`'s definition and
  formatting (helia-fmt) through the lsp package; without the language client they say so.
  helia-fmt's rules replace HEL-0017's (it fills long lines and does not re-indent or
  collapse blank lines).
- Where no daemon answers, the package starts `helia daemon` in the project (trusted only)
  and sends the call when its socket is there (R102), instead of running the CLI. Its output
  goes to a hidden buffer, `*helia daemon ROOT*`; it is killed when trust is withdrawn.
  `ref.add` goes to the daemon too, so nothing runs `helia` with arguments taken from an
  entry or the owner.
- References' PDFs are `ref.fetch_pdf`'s; edom keeps `helia-open-pdf` and the armed page of
  the default profile (WV-0053), whose PDF is handed to `ref.fetch_pdf` as `from`.
- The tags `add-tag` offers are the kept index's (every entry's, from `entries.list`),
  not a cache of their own; a list refresh is one `entries.list` with `fields`.

**Consequences.** About 2 600 lines go from the package (src 10 203 to about 7 600). The
PDF search now runs in helia, with helia's HTTP client instead of edom's network choke
point. edom's refusal of this machine and the local network moved with it (R83, kept):
the importer's client is guarded (every resolved address checked, the connection made to
the checked address, every redirect hop, no proxy), with edom's bounds (8 MiB in 20 s for
an API's answer or a page, 100 MiB in 120 s for a PDF). Tests let helia reach their mock
server only through `HELIA_TEST_LOOPBACK_ALLOW` in the daemon's environment, which takes
loopback `ip:port` only and which no configuration file or request reaches. The package's tests of header edits, definitions, formatting, the daemon start and
PDFs run the real `helia` from that helianthus branch on (`EDOM_REQUIRE=helia` makes a
missing one a failure), so edom's `helia` must be rebuilt from it before they pass.

**Alternatives.** Keeping the CLI fallback for a machine without a daemon (rejected: it
was a second, lossy implementation; starting the daemon serves the same case). A
`tags.list` method in helia (not needed: `entries.list` has every entry's tags, unlisted
ones included, since unlisted is the package's notion). Making header edits an LSP code
action (rejected: the daemon is already the package's channel, and the lsp client may be
off).

## HEL-0025 Entries have helia lsp whether or not global-lsp-mode is on (2026-11-29)

**Context.** With HEL-0024, `g d`, `M-.` and `SPC r =` in entries are `helia lsp`'s, and the
lsp package served a buffer only while `global-lsp-mode` is on, which the owner's
configuration leaves off.

**Decision.** The package serves its own entries, as `eglot-ensure` in `helia-mode-hook`
would: when an entry's file is visited in a trusted project with the `helia` program
installed, and when one of those commands runs, it calls the lsp package's new
`Lsp::lsp_ensure(buffer)` (edom-lsp R64, branch `thin`), which keeps that buffer served
with the mode off and touches no other buffer.

**Alternatives.** Turning `global-lsp-mode` on from the package (rejected: it starts
servers for every language). Keeping edom's own definition search (rejected in HEL-0024).

## HEL-0026 The sync's changes come from the core's watcher (2026-11-30)

**Context.** The sync read every synced file whole every 0.5 s on a thread of its own, because
the core's auto-revert left a `WatchesFile` buffer alone and told no package what it saw.

**Decision.** edom decision 0196: the core watches a synced buffer's file for this package
and runs `file-changed-on-disk-functions` with what it holds now (or nothing when it is
gone); `helia_sync_file_changed` takes it as the thread's findings were taken. The thread,
`HELIA_SYNC_POLL` and the tests' clock are gone; a change arrives within
`auto-revert-interval` (1 s by default).

**Alternatives.** Keeping the thread (a second watcher of the same files, reading them whole).
