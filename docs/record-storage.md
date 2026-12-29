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

A recursive delete of a folder of records first renames the folder into a temporary folder beside it, then removes the records, then the files. A folder that cannot be renamed, or a database that refuses, leaves everything as it was; if the folder then cannot be renamed back, the call fails with `fs/left-moved`, which names where its files are. If the records are removed and some file then cannot be, the delete succeeds with the warning `records/folder-left`, which names what is left for you to remove. A server stopped part way through can leave the folder's files in a `.tmp` folder beside where they were.

The text you read back is rendered in one order: the standard fields first, then the declared fields by name, with unset fields left out. It can therefore differ from the text you wrote, so take the next `expected_hash` from the write's result or a fresh read. YAML comments and layout are not held in a record. A note that becomes a record loses them the next time the record changes.

A `.md` file put into the records folder from outside the server is not a record. It reads as the file it is, and a write to it is refused with `records/unrecorded-file`.

A `base_query` or an index rebuild reads many notes of a folder at a time. It asks once for each folder whether a SQLite base, or one that is refused, reaches the files directly in it, and reads those of a folder none reaches as plain files. A base declared, changed, or damaged while such a call is running is therefore seen by the next call. A note that has gone by the time it is read is asked about after all.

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

### Markers

Beside each primary database is its marker, `records/<database_id>.primary`. It is three lines of text naming the database's `.base` file, its records folder, and whether subfolders count:

```text
base: memory/reading.base
folder: memory/reading
subfolders: true
```

The server writes it before the database becomes primary, and again at the next write to the base if it is gone or out of date. A tool move of the `.base` file, or of a folder that holds it, records the new path in the database and in the marker as part of the move. While the database cannot be read such a move is refused with the database's code, and if the new path cannot be recorded the files are put back (`fs/left-moved`, naming where they are, if they cannot be). A marker left by a promotion that stopped before the database became primary is removed once the sidecar declares notes primary again and the database is seen to be a copy.

A tool delete of the `.base` file removes the marker too, when the database can be read, holds no record, and records that base. It is removed only once the `.base` file has gone, so a delete that fails keeps it, and a marker that cannot be removed is a warning on a delete that stands. The database file stays, with its key counters. A new base at the same path takes it up again. A new base at another path does not, so its keys start from its own sidecar's numbers.

A marker speaks for a base unless the base's sidecar names that database as its primary, when:

- the marker names the base's own path; or
- the `.base` file the marker names is no longer in the vault, and the marker's folder is the base's folder.

A marker whose database another base's sidecar names does not speak for a base, with two exceptions. It names this base's path, and this base claims the marker's folder, has notes in its folder, or has counted keys in its sidecar: it may then be the original and the other the copy. Or the `.base` file it names is no longer in the vault, its folder is this base's folder, and no base holding the database claims that folder: this base may then be the original, renamed.

A database that can be read, holds no record, and has never counted a key has nothing to lose once the `.base` file its marker names is gone, so its marker then speaks for no other base.

When a marker speaks for a base:

- if its database is only a copy of notes, the marker says nothing;
- if its database can be read and records this base's path as its owner, and the sidecar has no `database_id`, the base takes the database up again;
- otherwise the base is refused for reads, writes, and server start: with the database's own code when it cannot be read, and with `records/database-unnamed` (or `records/database-ambiguous` for two) when it can.

When the marker names a `.base` file that is no longer in the vault, the refusal names that file, the database, and the marker. Put that base and its sidecar back; or, if the base refused is that one renamed, set the keys the remedy names in its sidecar; or, if the records are not wanted, stop the server and remove `records/<database_id>.sqlite`, with any journal beside it, and `records/<database_id>.primary`.

A sidecar that names a different database, whether or not it says `database_role: secondary`, does not escape this. A base whose sidecar names a primary database that records that base as its owner consults no marker, and a database is opened for a base only when its marker speaks for that base. A marker that cannot be read refuses, with `records/invalid-marker` or `records/storage`, the bases that have to consult it.

### Writes to the sidecar

A tool write or `git_restore` to the sidecar may not give a primary database's sidecar another `database_id`, or add `database_role: secondary`. It may drop `database_id` only while the database can be read and records that base's path as its owner, since it is then found again by that path. Anything else is refused before anything is written: `records/database-primary` for another id or the copy role, `records/database-unnamed` for dropping the id of a database that records another path, and the database's own code while it cannot be used. A copy that is gone and has no marker is built again from the notes, so it is not guarded.

A sidecar that holds the wrong id can be put right with a tool. The write may set `database_id` to a database whose marker or recorded owner is this base, without calling a primary a copy, when the sidecar still declares `primary: sqlite` and the id it holds is plainly not the base's own. That is so when no marker for the held id names this base, its database does not record this base, and one of these holds: the database is a copy of notes; another base holds it; it holds no record, and either never counted a key or records another folder; it is missing and has no marker, or its marker's base holds it; or it cannot be read and its marker's base holds it. `database_role: secondary` may be removed from a sidecar that keeps its id. The refusals `records/database-unnamed`, `records/database-primary`, and a guarded database's own code name the id and what to set or remove.

Edits made outside the tools cannot be refused; the marker rule above is what meets them.

### When the state directory is lost or left behind

The state directory is keyed to the vault's path. If the vault folder is moved or renamed, its databases are reported missing (`records/database-missing`) until you move the old `records` folder to the new state directory, or set `state_directory`.

A missing or damaged primary database is an error, never an empty base, and only an approved rebuild puts another in its place.

### What cannot be detected

In the first two cases a base reads as one that has no database: a new one is made from its notes, or it starts empty and assigns its keys again. Each case needs `database_id` to be dropped, changed, or called a copy by an edit made outside the tools.

- The marker is not there to be read: the vault was moved to a new path or host without its state directory, or the marker was deleted.
- The base was renamed or moved outside the server, before the next write to it recorded its new path, and either its filters now name a different folder, or another `.base` file has taken the old path (which the marker then speaks for).
- The sidecar is given the id of another database that also records this base's path as its owner. It is taken at its word, and that database is served.

### A state directory inside the vault

A relative `state_directory` puts the databases inside the vault. No tool can then read, write, move, or delete anything in its `records` or `rebuild` folders, or move or delete a folder that holds them (`path/sealed`); the managed indexes and resource listings leave them out, and Git ignores them. A database that was already committed to Git stays tracked: remove it from the repository by hand, with the server stopped. Programs outside the server are not restrained: one that copies or opens a database while the server writes to it can leave it damaged.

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
| `fs_move_file` on the `.base` file | The sidecar moves with it, and the database and its marker record the new path. The destination must keep the `.base` extension, stay in the vault, and be outside dot folders |
| `fs_move_file` on a folder that holds the `.base` file but none of its records | The database and its marker record the new path |
| Renaming or moving both files outside the server | Works. The database and its marker record the new path at the next write |
| Renaming the `.base` file alone | The folder is refused (`records/sidecar-stranded`) until the sidecar has the same name beside it |
| Losing the sidecar, or its `primary` and `database_id`, outside the tools | A database that records the base's path is taken up again if the sidecar still declares SQLite. Otherwise the folder is refused (`records/database-unnamed`), or with the database's own code while it cannot be used (see [Markers](#markers)) |
| Moving or deleting the sidecar alone with a tool | Refused (`records/sidecar-move-unsupported`, `records/sidecar-delete-unsupported`) |
| Copying the `.base` file and sidecar | The copy is refused (`records/database-shared`) and the original keeps working |
| Deleting the `.base` file with a tool | Refused while the database holds records (`records/base-holds-records`). Delete the records, then the `.base` file, then the sidecar. The marker goes with the `.base` file (see [Markers](#markers)), so another base may then use the folder |
| Moving a folder that holds a base together with its records | Refused (`records/base-move-unsupported`) |
| Deleting the `.base` file and sidecar outside the server | The database stays in the state directory and the folder reads as notes. A new base at the same path takes the database up again, and is refused while that database cannot be used. A new base at another path over the same folder is refused, unless the database never held a record or counted a key (see [Markers](#markers)) |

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

After promotion, `primary` cannot simply be changed back: removing it alone leaves the folder refused with `records/primary-changed`. Deleting a record also deletes its note, so first copy the text you want to keep to somewhere outside the records folder. Then:

1. With `primary: sqlite` in place, delete the records.
2. In one write, remove `primary`, `secondary`, and `database_id` from the sidecar, and write `key_prefixes` as a map holding the highest number used in each series. A tool may do this once the database holds no record and records this base's path, and the base is then a base of notes. While the database still holds records, the same write leaves the folder refused with `records/database-unnamed`.
3. Delete `records/<database_id>.sqlite` and `records/<database_id>.primary` from the state directory. The marker stays until you do, and refuses the base if that database is later lost or damaged. The database would also stand in the way of declaring `secondary: sqlite` again (`records/database-primary`).
4. Put the notes back.

## Doctor and rebuilding a lost database

`doctor` looks at every SQLite base and every database in the state directory, and changes nothing: it opens databases read-only, so a write that a process left part-way is reported and not finished. A vault with neither gets no record check.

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
| `record_database_unused` | A database no base names. It may be removed by hand, along with its marker. Also a marker whose `.base` file is no longer in the vault, whether or not its database is still there: the finding names both and what to do |

A base refused because of its marker is reported under the kind that matches its database. If its sidecar no longer declares `primary: sqlite` and its `template`, put them back before asking for a rebuild.

None is marked auto-fixable. `doctor_resolve` can act on one thing: a missing or damaged primary database, when `path` names that base's `.base` file.

1. Restore a backup of the database if you can. That keeps every record. If the vault was moved, restore its state directory.
2. Otherwise call `doctor_resolve` with `path` set to `{vault}://<path>.base` and `dry_run: true`, and read what it would do.
3. With the loss approved, call it again without `dry_run`. The call rebuilds that database and does nothing else. A damaged file and its journals are renamed aside and kept. A sidecar that had lost `database_id`, or called the database a copy, is given the id back.

Nothing else rebuilds a primary database (but for the cases named under [What cannot be detected](#what-cannot-be-detected)): no read, write, or server start, no `doctor_resolve` without that path, and not the CLI (`contextos doctor --resolve` takes no path). The rebuild needs at least one note and every note must fit. Refusals are returned as an outcome with `resolved: false`, saying why and giving the code. If the report that closes a `doctor_resolve` call cannot be made, the outcomes are still returned, each with a warning.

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
| `records/database-unnamed` | A database holds this base's records, or those of a base that had its folder, and the sidecar does not say so | Set the `database_id` the remedy names, with `primary: sqlite` and the `template`, and remove `database_role` |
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
| `records/database-interrupted` | A write was left part-way; the next use finishes it | Read or change a record of the base, then run `doctor` again |
| `records/database-exists` | A database is already where one would be created | Move it aside if its records are not wanted |
| `records/database-primary` | An operation would replace a primary database | Keep the `database_id` the remedy names, with `primary: sqlite`, and add no `database_role` |
| `records/column-changed` | A stored column was removed or retyped in the template | Put the column back as it was |
| `records/storage` | The state directory could not be read or written | Check permissions and space |
| `records/invalid-marker` | A `.primary` marker is not the three lines described under [Markers](#markers) | Correct it, or delete it if the database is not wanted |
| `path/sealed` | The path is in the folders that hold the databases | Leave them to the server |
| `fs/left-moved` | Something could not be put back after a failure | The message says whether files or only records are left, and where. Put right what it names, then move them back |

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
