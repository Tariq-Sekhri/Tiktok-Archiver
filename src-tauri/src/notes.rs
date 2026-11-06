//! A local scratchpad, independent of the archiver engine and its config.
use anyhow::{bail, Result};
use archiver_engine::db::{atomic_write_text, data_exists, read_text};
use std::path::Path;
#[cfg(test)]
use std::fs;

pub fn load(root: &Path) -> Result<String> {
    let path = root.join("todo-notes.txt");
    if !data_exists(&path)? {
        atomic_write_text(&path, include_str!("../../todo.md"))?;
    }
    read_text(path)
}
pub fn save(root: &Path, text: &str) -> Result<()> {
    if text.len() > 1_000_000 {
        bail!("Notes must be smaller than 1 MB");
    }
    let path = root.join("todo-notes.txt");
    if archiver_engine::db::storage::managed(&path) {
        return archiver_engine::db::storage::save_notes(root, text);
    }
    // Preserve the last successful on-disk version before replacing it.
    if data_exists(&path)? {
        atomic_write_text(&root.join("todo-notes.previous.txt"), &read_text(&path)?)?;
    }
    atomic_write_text(&path, text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notes_survive_reload_and_preserve_the_previous_save() {
        let root = std::env::temp_dir().join(format!("tta-notes-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        archiver_engine::db::storage::initialize(&root).unwrap();
        save(&root, "* High\n  * GUI\n").unwrap();
        assert_eq!(load(&root).unwrap(), "* High\n  * GUI\n");
        save(&root, "* High\n  * Review GUI\n").unwrap();
        assert_eq!(load(&root).unwrap(), "* High\n  * Review GUI\n");
        assert_eq!(
            read_text(root.join("todo-notes.previous.txt")).unwrap(),
            "* High\n  * GUI\n"
        );
        assert!(save(&root, &"x".repeat(1_000_001)).is_err());
        assert_eq!(load(&root).unwrap(), "* High\n  * Review GUI\n");
        save(&root, "").unwrap();
        assert_eq!(
            load(&root).unwrap(),
            "",
            "An intentionally empty note must not recopy todo.md"
        );
        fs::remove_dir_all(root).unwrap();
    }
}
