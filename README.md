# beth-file-search

Offline Rust/eframe desktop GUI that searches Beth's local file + content
index (two JSONL files built by her `index_files.py`) without any network
or LLM calls. The ranking logic is a deliberate, tested, line-for-line port
of her `search.py`.

## Layout

- `core/` — `beth-search-core`: index loading + ranking, no GUI
  dependencies. This is what's unit tested (12 tests mirroring search.py's
  behaviour: name > path > content scoring, recency tie-break, extension
  and `--days` filters, `--recent` mode, result limiting, malformed-line
  tolerance, excerpt building, size/path formatting).
- `app/` — `beth-search-app`: the `eframe`/`egui` desktop GUI binary
  (`beth-file-search`), built on `beth-search-core`.

## Index format

Two JSONL files, one object per line, matching `index_files.py`'s output:

- `~/beth-file-index.jsonl` — `path`, `name`, `extension`, `size_bytes`,
  `modified`, `created`
- `~/beth-content-index.jsonl` — the above plus `text` (extracted document
  text, ~4000 chars)

The GUI defaults to these paths under the current user's home directory
(`%USERPROFILE%` on Windows, `$HOME` elsewhere) and lets you override both
paths and reload at runtime.

## Ranking (ported from search.py)

For each file, in order:

1. All search terms match the **filename** (case-insensitive) → score 3.
2. Else all terms match the **full path** → score 2.
3. Else, when "Search content" is checked, all terms match the extracted
   **body text** → score 1, and a ~240-character excerpt around the first
   term is shown.
4. Otherwise the file is not a match.

Results are sorted by score (descending), then by modified time
(most recent first). "Recent only" mode ignores the search terms entirely
and lists files by modified time. Extension (`--ext`) and age (`--days`)
filters apply before scoring, exactly as in `search.py`.

One deliberate behavioural difference from the Python original: excerpt
slicing is done on Unicode scalar (char) boundaries rather than raw bytes,
so multi-byte UTF-8 text never panics. Everything else — including the
`B`/`KB`/`MB`/`GB` size formatting and the `~`-collapsed folder display —
matches the original.

## Building

```sh
cargo build -p beth-search-app
cargo run -p beth-search-app
```

Run the ranking tests (fast, no GUI dependencies required):

```sh
cargo test -p beth-search-core
```

## Open containing folder

Each result has an "Open containing folder" button: Explorer with the file
pre-selected on Windows, Finder on macOS, and the default file manager via
`xdg-open` on Linux.
