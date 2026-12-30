# Keeping a base's records in SQLite

A base's records are ordinary notes unless its sidecar says otherwise. A base can instead keep them in the vault's SQLite database. Each record keeps the folder and `<key>.md` path it would have as a note, and the usual file, note, frontmatter, and query tools work on that path.

Upgrade every `contextos` and `contextos-web` that serves the vault first: an older version reads the base as a base of notes.

## Example

The template, `templates/reading.md`. It needs a literal `type`, like any series template, and its `columns` map:

```markdown
---
type: book
columns:
  state: {type: text, required: true}
  pages: {type: integer}
  authors: {type: list}
  due: {type: date}
---
```

The base, `memory/reading.base`:

```yaml
filters: file.inFolder("memory/reading") && file.basename != "index"
views:
- type: table
  name: All
  order: [id, title, state, pages]
```

The sidecar, `memory/reading.md`:

```markdown
---
key_prefix: BOOK
key_format: '{key_prefix}-{key_id}'
key_prefixes: [BOOK]
last_create: 2026-09-28T09:00:00Z
last_update: 2026-09-28T09:00:00Z
primary: sqlite
secondary: notes
template: '[[templates/reading]]'
---
![[reading.base|reading]]
```

`base_record_create` with `{"path": "memory/reading.base", "frontmatter": {"state": "next", "title": "Dune"}, "content": ""}` then creates the record `memory/reading/book-001.md` with the key `BOOK-001`. Because `secondary` is `notes`, a note of the same text is written there too.

Column types are `text`, `integer`, `number`, `boolean`, `date`, `datetime`, and `list`. The standard note fields (`id`, `title`, `status`, `tags`, and so on) are built in, so leave them out. A field that is not declared, or a value of the wrong type, is refused.

`secondary: none` keeps the records in the database only. Obsidian, `rg`, and Git then see no file for them.

## Moving a base of notes to SQLite

1. Give the template a `columns` map covering every field the notes use, then add `template` and `secondary: sqlite` to the sidecar. The notes stay in charge while the server fills a copy.
2. Correct each note named in a `records/note-unfit` warning.
3. In one edit, set `primary: sqlite` and `secondary: notes` (or `none`), leaving `base_id` as it is. The server checks every note again before it switches over, and deletes none.

If a note still does not fit, the call reports `records/import-incomplete` and the notes stay in charge. Set `primary: notes` and `secondary: sqlite` again, correct the note, and repeat step 3.

## Where the database lives

Every SQLite base of a vault shares one file, `~/.contextos/sqlite/<vault key>/bases.sqlite`. [`sqlite_directory`](configuration.md#vault) puts it somewhere else.

It is kept apart from the vault's state directory, `~/.contextos/vaults/<vault key>`, on purpose: the indexes there can be deleted and rebuilt, and the database cannot.

**Back it up separately.** It is the only full copy of the records, and it is outside Git and outside a backup of the vault. Copy it while no `contextos` process is writing to the vault.

The server adds `base_id` to the sidecar to find the base's records. Leave it as it is.

## Doctor and rebuilding a lost database

If `bases.sqlite` is missing or damaged, its bases are refused rather than shown as empty, and `doctor` says so. In order of preference:

1. Restore your backup. If the vault was moved, its key has changed: set `sqlite_directory` to the folder that holds its `bases.sqlite`.
2. Otherwise, rebuild one base. Call `doctor_resolve` with `path` set to its `.base` file and `dry_run: true`, read what would be lost, and call it again without `dry_run` to go ahead.

From a damaged database, every base whose rows can all still be read is carried across as it was, and one that cannot be is refused until you rebuild it from its notes. From a missing one, each base is rebuilt from its notes, one at a time. A rebuild from notes loses every change made after a record's note was last written, and every record that has no note.

Each refusal carries a stable code, a message, and a remediation that says what to do.
