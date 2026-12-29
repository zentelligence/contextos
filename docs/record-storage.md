# Keeping a base's records in SQLite

A base's records are ordinary notes unless its sidecar says otherwise. A base can instead keep them in a SQLite database, or keep a SQLite copy of its notes. A record held in SQLite has the same folder and `<key>.md` path it would have as a note, and the file, note, frontmatter, and query tools work on that path. No tool is added for it.

Upgrade every `contextos` and `contextos-web` that serves the vault before declaring SQLite: a version without this support reads the base as a base of notes.

## Declaring it

Three keys in the base's `<name>.md` sidecar decide where records are kept. They are written by hand, for example with `fs_edit_file` after `base_create`.

| Key | Values | Meaning |
| --- | --- | --- |
| `primary` | `notes` (default), `sqlite` | The store that holds the records |
| `secondary` | `none` (default), `notes`, `sqlite` | A store rebuilt from the primary. It must differ from `primary` |
| `template` | one link | Required when either store is `sqlite`: the one template whose `columns` map declares the table |

| `primary` | `secondary` | What you get |
| --- | --- | --- |
| `notes` | `none` | A base of notes |
| `notes` | `sqlite` | A base of notes with a copy in SQLite. A stage on the way to SQLite, see [Moving a base of notes to SQLite](#moving-a-base-of-notes-to-sqlite) |
| `sqlite` | `none` | Records in the database only |
| `sqlite` | `notes` | Records in the database, each also written as a note |

The base's own top-level `filters` must name a folder, with `file.inFolder("...")` or `file.folder == "..."`. Every `.md` path in that folder is a record path, except each folder's `index.md`, a base's sidecar, and the paths of a SQLite base with a narrower folder. Other files in the folder stay ordinary files. Two SQLite bases cannot share a folder, and the events base cannot use SQLite.

### A working example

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

### Columns

`columns` maps a field name to `type` and, optionally, `required`.

| Type | Holds |
| --- | --- |
| `text` | A string |
| `integer` | A whole number that fits in signed 64 bits |
| `number` | A whole or decimal number |
| `boolean` | `true` or `false` |
| `date` | A calendar date such as `2026-09-28` |
| `datetime` | A moment with its offset such as `2026-09-28T10:00:00+10:00` |
| `list` | A list of strings, such as links |

The standard fields are built in and must not be declared: `id`, `type`, `title`, `entity`, `status`, `created`, `updated`, `tags`, `aliases`, `description`, `summary`, `excerpt`, and `base`. `tags` and `aliases` are lists and the rest are text.

One table holds every series, so its columns come from `template` alone. A series that needs another fixed `type` can still name its own template under `series_templates`; that template's fixed fields are stamped, and its `columns`, if any, are not used, so `template` must declare the fields of every series.

Declare every other field a record may carry, including the fields named under `link_fields` (as `list`, or `text` for a single-valued link) and `fixed_fields`. A template declares between 1 and 128 columns. A column name is ASCII letters, digits, underscores, and hyphens, starting with a letter, at most 64 characters, and unique without regard to case.

A field that is not declared, a value of another type, and a missing required field are refused with `io/record-field`. Nothing is dropped or coerced. A template whose `columns` cannot be used is refused with `format/record-columns`.

Adding a column to the template is picked up by the existing database. Removing a column, or changing its type, is refused with `records/column-changed` while the database holds it.

## Using records

Address a record by its path, as you would the note.

| Job | Tools | Notes |
| --- | --- | --- |
| Read | `fs_read_text_file`, `fs_read_multiple_files`, `fs_attach_file`, `frontmatter_read`, `fs_get_file_info`, `links_read` | The text is rendered from the stored fields and body |
| Create | `base_record_create`, `note_create`, `fs_write_file` | The text needs frontmatter with a non-empty `id` and must fit the columns |
| Change | `fs_edit_file`, `fs_write_file`, `frontmatter_update`, `note_update`, `frontmatter_link` | Conflict checks use `content_hash`, as for files. Binary content is refused (`records/binary-content`) |
| Find | `fs_list_directory`, `fs_directory_tree`, `fs_search_files`, `base_query`, `query_text`, `query_semantic`, `query_blended`, `query_graph` | Records appear whether or not a note exists |
| Move | `fs_move_file` | Within the base's own records only. A folder of records moves with them. Across that edge is refused (`records/move-unsupported`) |
| Delete | `fs_delete_file` | By default a copy of the record's text goes to the platform trash. A hard delete follows `destructive_delete`, as for files |

A recursive delete of a folder of records first renames the folder into a temporary folder beside it, then removes the records, then the files. A folder that cannot be renamed, or a database that refuses, leaves everything as it was. If the records are removed and some file then cannot be, the delete succeeds with the warning `records/folder-left`, which names what is left for you to remove. A server stopped part way through can leave the folder's files in a `.tmp` folder beside where they were.

The text you read back is rendered in one order: the standard fields first, then the declared fields by name, with unset fields left out. It can therefore differ from the text you wrote, so take the next `expected_hash` from the write's result or a fresh read. YAML comments and layout are not held in a record. A note that becomes a record loses them the next time the record changes.

A `.md` file put into the records folder from outside the server is not a record. It reads as the file it is, and a write to it is refused with `records/unrecorded-file`.

Records keep their paths. If the base's `filters` are changed so that their folder no longer holds every record, the base and the folder its records are in are refused with `records/folder-changed` until the filters are put back. To use another folder, let the filters name one that holds both, move the records, and then narrow the filters.

When one SQLite base cannot be served, its own folder refuses every call with the reason. Listings and searches of the wider vault carry on without its records, so a record missing from them may belong to a base that needs attention: run `doctor`.

Moving a folder at, above, or inside the records folder of such a base is refused with the same reason, since the notes would move and the records would stay. The folder is the one the filters name or, when the `.base` file cannot be read, the one the database records. When neither can be read, every move of a folder holding a note other than `index.md` is refused until one of them can.

## Keys

When SQLite is primary, the database holds the key counters, one for each prefix. A record's key is counted in the same transaction that stores it, so a refused create spends no number. Any record stored with an `id` of the form `PREFIX-number` raises that prefix's counter, including one written by path. Counters are never lowered, so a deleted record's key is not assigned again. `base_record_create` does not rewrite the sidecar.

The sidecar only declares the prefixes, the default (`key_prefix`), and the template. `key_prefixes` takes either form:

```yaml
key_prefixes: [A, D]        # a list, only beside primary: sqlite
key_prefixes: {A: 12, D: 3} # a map, in any base
```

A map's numbers count when the database is first filled: each counter starts at least at the sidecar's number and at the highest key among the notes taken in. Once the database is primary they are not read again.

A base with no key scheme (`key_format: FILEPATH`) assigns no `id`, so supply one in `frontmatter`: a record must have an `id`, unique within the base without regard to case.

When notes are primary, the counters stay in the sidecar as for any base of notes.

## Where the database lives

Each SQLite base has one file, `records/<database_id>.sqlite`, in the vault's state directory: `~/.contextos/vaults/<key of the vault's path>/` unless `[[vault]] state_directory` says otherwise (see [`configuration.md`](configuration.md#vault)).

**When SQLite is primary, that file is the only full copy of the records.** It is outside Git, and a backup of the vault does not include it. Back up the `records` folder of the state directory separately, while no `contextos` process is writing to the vault. Generated notes are not a full backup: see [what a rebuild can lose](#what-a-rebuild-can-lose).

The server writes `database_id` to the sidecar when it creates the database. Do not edit or remove it (see [Giving the records up](#giving-the-records-up)). The key `database_role: secondary` marks a database that only copies notes, and the server adds and removes it.

Beside each primary database is its marker, `records/<database_id>.primary`, holding the vault path of its `.base` file. The server writes it before the database becomes primary, rewrites it when a renamed base is next written to, and writes it again at the next write to the base if it is gone. It is what tells a lost primary database apart from a base that never had one when the sidecar has lost `database_id` (a whole-file write, `git_restore`, a hand edit) or says `database_role: secondary` again. A base whose marked database is missing, damaged, locked, or otherwise unusable is refused for reads, writes, and server start with the database's own code. A base whose sidecar names its database as primary does not read markers. A marker that cannot be read refuses, with `records/invalid-marker` or `records/storage`, the bases that have to consult it.

While a primary database cannot be used, a tool write or `git_restore` to the sidecar that drops or changes `database_id`, or adds `database_role: secondary`, is refused before anything is written, with the database's own code. While the database can be used such a write goes on, since the database is found again by its base's path.

The state directory is keyed to the vault's path. If the vault folder is moved or renamed, its databases are reported missing (`records/database-missing`) until you move the old `records` folder to the new state directory, or set `state_directory`.

A missing or damaged primary database is an error, never an empty base, and only an approved rebuild puts another in its place. One case cannot be detected: the marker is not there to be read (the vault was moved to a new path or host without its state directory) and the sidecar has since been edited outside the tools to drop `database_id` or add `database_role: secondary`. The base then reads as one that has no database: a new one is made from its notes, or it starts empty and assigns its keys again. The same applies to a base renamed outside the server that loses `database_id` and its database before the next write to it, since its marker still names the old path.

### Giving the records up

To abandon a primary database that cannot be restored or rebuilt, in a text editor and not through the tools, remove `database_id` and `database_role` from the sidecar. In the same place give up its marker: delete `records/<database_id>.primary` from the state directory, along with `records/<database_id>.sqlite` and any journal if they are still there. The base then takes its notes in afresh. With no notes it starts empty and its keys start again, so set `key_prefixes` as a map holding the highest number used in each series first.

## Generated notes

With `secondary: notes`, each change is stored in the database first and then written to the note. Turning `secondary: notes` on writes notes for the records already there at the next write to the base or the next server start.

Reading a record's path always returns the database's record, whatever the note file says.

A note edited outside the tools, for example in Obsidian, cannot be prevented. The server notices when it next writes or removes that note: it sends the edited text to the platform trash, writes the note again from the record (or removes it with the record), and returns `records/note-edited`. The edit is not copied into the record. If the text cannot be trashed, the note is left as it is (`records/note-kept`). A file the server did not generate is never overwritten (`records/note-not-ours`). A note that could not be written is a warning on a change that stands (`records/note-failed`), and is tried again at the next write to the base.

With `secondary: none`, notes written earlier stay on disk and are no longer updated. They still move and are deleted with their records. Obsidian, `rg`, and other plain file readers see that old text.

## Renaming, moving, copying, and deleting a base

The database is found by the `database_id` in the sidecar, so a base keeps its records while its `.base` file and sidecar stay together. The records stay in the folder the filters name.

| Action | Result |
| --- | --- |
| `fs_move_file` on the `.base` file | The sidecar moves with it. The destination must keep the `.base` extension, stay in the vault, and be outside dot folders |
| Renaming or moving both files outside the server | Works. The database records the new path at the next write |
| Renaming the `.base` file alone | The folder is refused (`records/sidecar-stranded`) until the sidecar has the same name beside it |
| Losing the sidecar, or its `primary` and `database_id` | The folder is refused (`records/database-unnamed`) while the database holds records, or with the database's own code while it cannot be used |
| Moving or deleting the sidecar alone with a tool | Refused (`records/sidecar-move-unsupported`, `records/sidecar-delete-unsupported`) |
| Copying the `.base` file and sidecar | The copy is refused (`records/database-shared`) and the original keeps working |
| Deleting the `.base` file with a tool | Refused while the database holds records (`records/base-holds-records`). Delete the records, then the `.base` file, then the sidecar |
| Moving a folder that holds a base together with its records | Refused (`records/base-move-unsupported`) |
| Deleting the `.base` file and sidecar outside the server | The database stays in the state directory and the folder reads as notes. A new base at the same path takes the database up again, and is refused while that database cannot be used |

No tool deletes a primary database file.

## Moving a base of notes to SQLite

Move in two stages, so that every note is checked while the notes still hold the records.

1. Give the template a `columns` map that covers every field the notes use. Set the sidecar's `template` to it, and add `secondary: sqlite`. The server copies the notes into a database, at once if the edit was made with a tool, otherwise at the next write to the base or server start. It adds `database_id` and `database_role: secondary` to the sidecar.
2. Fix the notes that do not fit. Each is reported as `records/note-unfit`, with its path and why: an undeclared field, a value of the wrong type, no `id`, an `id` or path shared with another note without regard to case, and so on. Notes are still primary, so the tools can edit them. A failure to keep the copy is `records/copy-failed`; the change to the note stands.
3. Set `primary: sqlite` and `secondary: notes` (or `none`) in one edit. Leave `database_id` and `database_role` as they are. The server scans the notes, copies them, compares every record with its note, and makes the database primary. No note is deleted or rewritten by the move itself.

One note that does not fit stops the promotion (`records/import-incomplete`, naming up to ten). Until it succeeds the notes remain the records: they are read as files, and every change under the base is refused. Correct the notes outside the server, or set `primary: notes` and `secondary: sqlite` again so the tools can write, then repeat step 3.

Declaring `primary: sqlite` straight away on a base of notes does the same scan and promotion without the first stage. Keep `key_prefixes` as a map until the base has been promoted: changing it to a list in the same edit discards the sidecar's numbers.

While a copy is kept (`primary: notes`, `secondary: sqlite`), every note of the base is read again at each write. On a large base, treat it as a stage to pass through.

### Going back

Before promotion, set `primary: notes` (or remove the key). Remove `secondary` too to stop keeping the copy.

After promotion, `primary` cannot simply be changed back: the folder is refused with `records/primary-changed`. Deleting a record also deletes its note, so first copy the text you want to keep to somewhere outside the records folder. Then, with `primary: sqlite` in place, delete the records; remove `primary`, `secondary`, and `database_id` from the sidecar; write `key_prefixes` as a map holding the highest number used in each series; and put the notes back. Then delete `records/<database_id>.sqlite` and `records/<database_id>.primary` from the state directory: a marker left behind refuses the base if its database is later lost or damaged.

## Doctor and rebuilding a lost database

`doctor` looks at every SQLite base and every database in the state directory, and changes nothing. A vault with neither gets no record check.

| `kind` | Reports |
| --- | --- |
| `record_databases` | Every database can be read, or the databases could not be checked |
| `record_database_missing`, `record_database_damaged` | A primary database is gone or damaged, how many notes a rebuild would use, and which do not fit |
| `record_database_unreadable` | A database that is locked, part-way through a write, empty, of another layout, unreadable, or a damaged copy of the notes |
| `record_database_shared` | A base that is a copy of another |
| `record_sidecar_stranded` | A sidecar with no `.base` file of its name |
| `record_database_unnamed` | A database holds records and the sidecar does not say so |
| `record_database_ambiguous` | Two databases name the same base and its sidecar names neither |
| `record_folder_changed` | A base whose filters no longer hold all its records |
| `record_import_incomplete` | A base declaring SQLite whose records are still its notes |
| `record_database_unused` | A database no base names. It may be removed by hand, along with its marker |

A base refused because of its marker is reported under the kind that matches its database. If its sidecar no longer declares `primary: sqlite` and its `template`, put them back before asking for a rebuild.

None is marked auto-fixable. `doctor_resolve` can act on one thing: a missing or damaged primary database, when `path` names that base's `.base` file.

1. Restore a backup of the database if you can. That keeps every record. If the vault was moved, restore its state directory.
2. Otherwise call `doctor_resolve` with `path` set to `{vault}://<path>.base` and `dry_run: true`, and read what it would do.
3. With the loss approved, call it again without `dry_run`. The call rebuilds that database and does nothing else. A damaged file and its journals are renamed aside and kept. A sidecar that had lost `database_id`, or called the database a copy, is given the id back.

Nothing else rebuilds a primary database (but for the case named under [Where the database lives](#where-the-database-lives), which cannot be detected): no read, write, or server start, no `doctor_resolve` without that path, and not the CLI (`contextos doctor --resolve` takes no path). The rebuild needs at least one note and every note must fit. Refusals are returned as an outcome with `resolved: false`, saying why and giving the code. If the report that closes a `doctor_resolve` call cannot be made, the outcomes are still returned, each with a warning.

### What a rebuild can lose

The rebuild reads the notes, so it loses every change made to a record after its note was last written and every record with no note. Keys of deleted records are unknown afterwards, so such a key can be assigned again. A base that declares `secondary: none` may have old notes, or none.

## Limits

- YAML comments and layout in a note are not held in a record.
- Git history covers only real files, so a record with no generated note has none. `git_restore` of a generated note puts the restored text into the record, and the note is written again from it.
- Obsidian, `rg`, and other plain file readers do not see a record with no generated note, and Obsidian shows links to it as unresolved.
- A folder that holds a base together with its records cannot be moved.
- The events base cannot use SQLite.
- A SQLite copy beside notes rereads every note at each write.
- The CLI cannot rebuild a database.

## Codes

Each error carries its own `message` and `remediation`. Act on the remediation.

### Declaration and setup

| Code | Meaning | Remedy |
| --- | --- | --- |
| `format/base-sidecar` | The sidecar is malformed: for example an unknown `primary`, no single `template`, or a list of `key_prefixes` without `primary: sqlite` | Correct the sidecar |
| `format/series-template` | The template cannot be used | Correct the template the sidecar links |
| `format/record-columns` | The template's `columns` map cannot be used | Correct the map |
| `records/invalid-declaration` | The `.base` file or sidecar cannot be read, so where records are kept is unknown | Correct both files |
| `records/no-folder` | The base's filters name no folder | Add `file.inFolder` or `file.folder ==` to the filters, or remove `primary: sqlite` |
| `records/folder-changed` | The base's filters name a folder that does not hold all its records | Put back the folder in the filters |
| `records/folder-shared` | Two SQLite bases claim one folder | Give each its own folder |
| `records/secondary-unsupported` | `secondary` is unknown or the same as `primary` | Use `none`, or the other store |
| `records/events-unsupported` | The events base declares SQLite | Remove `primary` and `secondary` |
| `records/invalid-database-id` | `database_id` is not an id | Put back the id, which is the database's file name |
| `records/stamp-failed` | The sidecar could not be written | Check the file can be written |

### Records

| Code | Meaning | Remedy |
| --- | --- | --- |
| `io/record-field` | A field is undeclared, of the wrong type, or required and missing | Fit the record to the columns, or add the column |
| `io/conflict` | The record changed since it was read | Read it again and reapply |
| `records/not-found` | No record at the path (the file tools report `path/not-found`) | Check the path |
| `records/duplicate-id` | Another record of the base has the `id` | Use another id, or update that record |
| `records/duplicate-path` | Another record is at the path, compared without regard to case | Use another path, or update that record |
| `records/outside-scope` | `base_record_create` would place a record outside the base's own record paths | Omit `folder` and `filename`, or name a path among its records |
| `records/unrecorded-file` | A file with no record is at the path | Read it, delete it or move it out of the folder, then write the record |
| `records/unrepresentable` | The text would not read back as written | Simplify the frontmatter values |
| `records/binary-content` | Binary content was written to a record path | Write text |
| `records/move-unsupported` | The move crosses the edge of the base's records | Move within the base; otherwise read, write to the new path, and delete |
| `records/folder-spans-bases` | A folder operation covers the records of more than one base | Do one base at a time |
| `records/folder-left` | A warning: the records of a folder were deleted, but not all of the folder could be removed | Remove by hand what is no longer wanted where it says |

### Identity and base files

| Code | Meaning | Remedy |
| --- | --- | --- |
| `records/database-shared` | This base is a copy of one that holds the database | Delete the copy's `.base` then sidecar, or remove its `database_id` and give its filters their own folder |
| `records/database-ambiguous` | Two databases name this base and the sidecar names neither | Set `database_id` to the one to use |
| `records/database-unnamed` | A database holds this base's records and the sidecar does not say so | Restore the sidecar with `primary: sqlite` and its `template` |
| `records/sidecar-stranded` | A sidecar with a database has no `.base` file beside it | Give the two files the same name |
| `records/primary-changed` | A base with a primary database no longer declares it | Restore `primary: sqlite`; see [Going back](#going-back) |
| `records/base-move-unsupported` | The move would part a base from its sidecar or records | Move the `.base` file itself, and records separately |
| `records/base-unstamped` | The sidecar does not name the database yet | Write any record of the base, then move |
| `records/sidecar-move-unsupported` | A sidecar was moved on its own | Move the `.base` file |
| `records/sidecar-delete-unsupported` | A sidecar was deleted on its own | Delete the records, the `.base` file, then the sidecar |
| `records/base-holds-records` | A `.base` file was deleted while its database holds records | Delete the records first |

### Database

| Code | Meaning | Remedy |
| --- | --- | --- |
| `records/database-missing` | The primary database is not there | Restore it, or the state directory; or rebuild with approval |
| `records/database-damaged` | The database is damaged | Restore it, or rebuild with approval. A damaged copy of notes is moved aside by hand and built again |
| `records/database-incompatible` | Another version's layout, another base's file, or an empty file | Run one version of `contextos` on the host, or restore |
| `records/database-busy` | Another process has it locked | Retry |
| `records/database-interrupted` | A write was left part-way; the next use finishes it | Use the base, then run `doctor` again |
| `records/database-exists` | A database is already where one would be created | Move it aside if its records are not wanted |
| `records/database-primary` | An operation would replace a primary database | Declare `primary: sqlite` again |
| `records/column-changed` | A stored column was removed or retyped in the template | Put the column back as it was |
| `records/storage` | The state directory could not be read or written | Check permissions and space |
| `records/invalid-marker` | A `.primary` marker does not hold the path of a `.base` file | Correct it to the vault path of the base that holds the database, or delete it if the database is not wanted |

### Moving to SQLite, rebuilding, and notes

| Code | Kind | Meaning |
| --- | --- | --- |
| `records/import-incomplete` | Error or warning | The base declares SQLite and its records are still its notes |
| `records/note-unfit` | Warning | A note could not be copied into the database |
| `records/copy-failed` | Warning | The copy could not be brought up to date; tried again at the next write |
| `records/note-edited` | Warning | An edited note was trashed, then written again or removed |
| `records/note-kept` | Warning | An edited note could not be trashed, so it was left |
| `records/note-not-ours` | Warning | A file the server did not generate is at a record's path |
| `records/note-failed` | Warning | A note could not be written or removed; tried again at the next write |
| `records/not-in-database` | Rebuild refusal | The base named does not keep its records in a database |
| `records/database-not-lost` | Rebuild refusal | The database can be read |
| `records/rebuild-no-notes` | Rebuild refusal | There are no notes to rebuild from |

A rebuild can also be refused with `records/import-incomplete`, or with a database or identity code above.

A warning means the change that raised it was made. Do not repeat the call.
