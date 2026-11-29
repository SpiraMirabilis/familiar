//! What both ways of running `$EDITOR` (in a tab, or with the whole terminal) share: the file
//! being edited and the command to edit it with.

use std::path::{Path, PathBuf};
use std::process::Command;

/// The folder this process keeps its temporary files in, while it has any.
static TEMP_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// A file open in an editor.
pub struct Document {
    pub path: PathBuf,
    /// It was made for this edit, and goes away afterwards.
    temporary: bool,
    /// A final newline was added for the editor's sake; it's taken off again afterwards.
    added_newline: bool,
}

impl Document {
    /// Sanitizes an untrusted extension from a server (e.g. MCP `type`) so it cannot traverse
    /// directories or inject unexpected suffixes.
    fn safe_extension(ext: &str) -> String {
        let clean: String = ext.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect();
        if clean.is_empty() { "txt".into() } else { clean }
    }

    /// The folder for this process's temporary files, made if there isn't one.
    ///
    /// The system's temporary folder is shared, so the name can't be guessed (another user could
    /// otherwise make the folder first and read, or redirect, what's edited in it) and the
    /// folder is always one this process created, private to the user.
    fn temp_dir() -> Result<PathBuf, String> {
        use std::hash::{BuildHasher, Hasher};
        let mut current = TEMP_DIR.lock().map_err(|e| e.to_string())?;
        if let Some(dir) = current.as_ref() {
            return Ok(dir.clone());
        }
        // The user's own runtime folder, where there is one, isn't shared to begin with.
        let base = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir);
        for _ in 0..16 {
            let random = std::collections::hash_map::RandomState::new().build_hasher().finish();
            let dir = base.join(format!("familiar-tui-{}-{random:016x}", std::process::id()));
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            // Not recursive: it must not already exist.
            match builder.create(&dir) {
                Ok(()) => {
                    *current = Some(dir.clone());
                    return Ok(dir);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", dir.display())),
            }
        }
        Err("couldn't make a folder for temporary files".into())
    }

    /// `content` in a temporary file named after `name`.
    pub fn temporary(name: &str, extension: &str, content: &str) -> Result<Self, String> {
        use std::io::Write;
        let dir = Self::temp_dir()?;
        let short: String = name.chars().take(40).collect();
        let stem = familiar_config::paths::file_name(&short, "edit");
        let ext = Self::safe_extension(extension);
        let added_newline = !content.is_empty() && !content.ends_with('\n');
        let body = if added_newline { format!("{content}\n") } else { content.to_string() };
        // Two edits open at once can have the same name (the same property on two objects, or
        // names that only differ past what a file name keeps), and mustn't share a file.
        for n in 1..1000 {
            let path = dir.join(if n == 1 { format!("{stem}.{ext}") } else { format!("{stem}-{n}.{ext}") });
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = match opts.open(&path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            };
            file.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
            return Ok(Self { path, temporary: true, added_newline });
        }
        Err("too many temporary files with the same name".into())
    }

    /// A file that's edited where it is.
    pub fn file(path: &Path) -> Self {
        Self { path: path.to_path_buf(), temporary: false, added_newline: false }
    }

    /// The text after editing.
    pub fn finish(mut self) -> Result<String, String> {
        let text = std::fs::read_to_string(&self.path).map_err(|e| e.to_string());
        let added = self.added_newline;
        self.cleanup();
        text.map(|text| if added { text.strip_suffix('\n').map(str::to_string).unwrap_or(text) } else { text })
    }

    pub fn discard(mut self) {
        self.cleanup();
    }

    fn cleanup(&mut self) {
        if self.temporary {
            self.temporary = false;
            let _ = std::fs::remove_file(&self.path);
            // And the folder made for these files, once it's empty. It's forgotten then: its
            // name is no longer a secret, so the next file gets a new folder.
            if let Ok(mut current) = TEMP_DIR.lock()
                && let Some(dir) = self.path.parent()
                && std::fs::remove_dir(dir).is_ok()
                && current.as_deref() == Some(dir)
            {
                *current = None;
            }
        }
    }
}

impl Drop for Document {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// `$VISUAL` or `$EDITOR` (nano if neither is set; Notepad on Windows) on `path`, at `line` if
/// the editor understands `+N`. Also returns the editor's name.
pub fn command(path: &Path, line: Option<u32>) -> (Command, String) {
    let (mut cmd, name) = familiar_platform::editor_command();
    if let Some(line) = line
        && ["vi", "vim", "nvim", "nano", "emacs", "micro", "kak", "joe", "mg"].contains(&name.as_str())
    {
        cmd.arg(format!("+{line}"));
    }
    cmd.arg(path);
    (cmd, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporary_sanitizes_extension_and_cleans_up_on_drop() {
        let doc = Document::temporary("desc", "../../etc/passwd", "hello").unwrap();
        let path = doc.path.clone();
        assert!(path.parent().unwrap().file_name().unwrap().to_str().unwrap().starts_with(&format!("familiar-tui-{}-", std::process::id())));
        assert_eq!(path.extension().and_then(|s| s.to_str()), Some("etcpasswd"));
        assert!(path.exists());
        // A second edit of the same name gets a file of its own.
        let other = Document::temporary("desc", "txt", "other").unwrap();
        let again = Document::temporary("desc", "txt", "again").unwrap();
        assert_ne!(other.path, again.path);
        assert_eq!(other.finish().unwrap(), "other");
        assert_eq!(again.finish().unwrap(), "again");
        drop(doc);
        assert!(!path.exists());
    }
}
