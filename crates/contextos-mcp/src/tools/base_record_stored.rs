//! `base_record_create` on a base that keeps its records in SQLite. The database counts the keys: the next one is read
//! from it under the vault's write lock, and storing the record raises the count in the same transaction, so a record
//! that is refused spends no key. The sidecar only declares the series and the template.

use contextos_core::{Origin, VaultPath, WriteMutation, WritesVault};
use contextos_fs::{Filesystem, FsError};
use serde_json::Value;

use super::{
    RecordCreateOutcome, RecordCreateRequest, RecordNote, ReservationTarget, SidecarState, note_path_in, read_sidecar,
    refuse_existing, render_note, resolve_filename, stamp_fixed_fields,
};
use crate::tool_error::ToolError;
use crate::tools::note_entity::NoteEntities;

pub(super) fn create<W: WritesVault<Error = FsError>>(
    filesystem: &Filesystem,
    writes: &W,
    request: &RecordCreateRequest<'_>,
    target: &ReservationTarget<'_>,
) -> Result<RecordCreateOutcome, ToolError> {
    let SidecarState { sidecar, .. } = read_sidecar(filesystem, target.sidecar_path)?;
    let key = match sidecar.series_prefix(request.prefix)? {
        Some(prefix) => sidecar.key_after(request.prefix, request.records.last_key(&request.base_path, prefix)?)?,
        None => None,
    };
    match request.frontmatter.get("id") {
        Some(_) if key.is_some() => {
            return Err(ToolError::Invalid(
                "base_record_create assigns id itself; omit it from frontmatter",
            ));
        }
        Some(Value::String(_)) | None => {}
        Some(_) => return Err(ToolError::Invalid("id, when supplied, must be a string")),
    }
    let filename = resolve_filename(request.filename, key.as_deref())?;
    let note_path: VaultPath = note_path_in(request, target.folder, &filename)?;
    request.records.check_placement(&request.base_path, &note_path)?;
    refuse_existing(filesystem, &note_path)?;
    let frontmatter = stamp_fixed_fields(filesystem, request, &sidecar, target.sidecar_path)?;
    let entity = NoteEntities::read(filesystem, request.roots, &request.base_path)?.entity_of(&note_path);
    let note = render_note(
        request,
        &RecordNote {
            key: key.as_deref(),
            filename: &filename,
            base_stamp: target.base_stamp,
            entity: entity.as_deref(),
            frontmatter: &frontmatter,
        },
    )?;
    let note_result = writes.persist(&WriteMutation {
        path: note_path,
        content: note.into(),
        expected_hash: None,
        force: false,
        origin: Origin::Tool("base_record_create".to_owned()),
    })?;
    Ok(RecordCreateOutcome {
        note_result,
        key,
        sidecar_path: target.sidecar_path.portable_relative(),
        sidecar_warnings: Vec::new(),
    })
}
