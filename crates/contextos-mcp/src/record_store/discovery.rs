//! Looking through a vault's folders for the files a base is made of. Links are not followed and folders whose name
//! starts with a dot are not entered. A folder that cannot be read is passed over: no record can be written into it
//! either.

use std::path::Path;

/// The most folders below the starting one that are entered.
const MAX_DEPTH: usize = 64;

/// Every `.base` file below `folder`, by its path below it, with `/` separators.
pub(super) fn discover(folder: &Path) -> Vec<String> {
    files(folder)
        .into_iter()
        .filter(|path| has_extension(path, "base"))
        .collect()
}

/// Every `.md` file below `folder` with no `.base` file of its name beside it, by its path below it.
pub(super) fn unpaired_notes(folder: &Path) -> Vec<String> {
    files(folder)
        .into_iter()
        .filter(|path| has_extension(path, "md") && !folder.join(path).with_extension("base").is_file())
        .collect()
}

/// Whether `relative` is a file below `root` under exactly that name, which a file system that ignores case would
/// otherwise say of a file since renamed only in case.
pub(super) fn exists_exactly(root: &Path, relative: &str) -> bool {
    let mut folder = root.to_path_buf();
    for name in relative.split('/') {
        let named =
            std::fs::read_dir(&folder).is_ok_and(|entries| entries.flatten().any(|entry| entry.file_name() == name));
        if !named {
            return false;
        }
        folder.push(name);
    }
    folder.is_file()
}

fn has_extension(path: &str, wanted: &str) -> bool {
    Path::new(path).extension().is_some_and(|extension| extension == wanted)
}

fn files(root: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((folder, prefix, depth)) = folders.pop() {
        let entries = match std::fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                tracing::warn!(kind = %error.kind(), "a folder could not be searched for bases");
                continue;
            }
        };
        for entry in entries.flatten() {
            let (Ok(kind), Ok(name)) = (entry.file_type(), entry.file_name().into_string()) else {
                continue;
            };
            let relative = format!("{prefix}{name}");
            if kind.is_dir() && !name.starts_with('.') && depth < MAX_DEPTH {
                folders.push((entry.path(), format!("{relative}/"), depth + 1));
            } else if kind.is_file() {
                found.push(relative);
            }
        }
    }
    found
}
