//! A local scratchpad, independent of the archiver engine and its config.
use anyhow::{bail, Result};
use archiver_engine::db::atomic_write_text;
use std::{fs, path::Path};

pub fn load(root: &Path) -> Result<String> {
    let path = root.join("todo-notes.txt");
    if !path.exists() {
        atomic_write_text(&path, include_str!("../../todo.md"))?;
    }
    Ok(fs::read_to_string(path)?)
}
pub fn save(root: &Path, text: &str) -> Result<()> {
    if text.len() > 1_000_000 {
        bail!("Notes must be smaller than 1 MB");
    }
    let path = root.join("todo-notes.txt");
    // Preserve the last successful on-disk version before replacing it.
    if path.exists() {
        fs::copy(&path, root.join("todo-notes.previous.txt"))?;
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
        save(&root, "* High\n  * GUI\n").unwrap();
        assert_eq!(load(&root).unwrap(), "* High\n  * GUI\n");
        save(&root, "* High\n  * Review GUI\n").unwrap();
        assert_eq!(load(&root).unwrap(), "* High\n  * Review GUI\n");
        assert_eq!(
            fs::read_to_string(root.join("todo-notes.previous.txt")).unwrap(),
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
