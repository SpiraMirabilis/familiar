//! Saving the config without undoing what someone else saved.
//!
//! Every client reads `config.toml` when it starts and writes it whenever something changes,
//! and several can be running: the desktop app beside the terminal one, or two windows of
//! either. Each writing its own copy whole would take back whatever the others had saved since
//! it started (a world one of them added, say). So a save is a three-way merge instead:
//!
//! - the *base* is the config as this process last read or wrote it;
//! - *mine* is the config being saved;
//! - *theirs* is the file as it is on disk now.
//!
//! What differs between the base and mine is what this process changed, and only that is
//! changed in theirs. Tables are merged key by key, and lists of named things (worlds, their
//! characters, puppets, agents) entry by entry, by name; anything else that both sides changed
//! is this process's, the last to save. Since theirs is the file as it's written rather than
//! as this version reads it, keys this version doesn't know are kept too.
//!
//! A lock file is held from reading the file to replacing it, so two saves can't interleave.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use toml::{Table, Value};

use crate::{Config, Error, paths};

/// The config as this process last read or wrote it, by the file's path.
static BASES: Mutex<Option<HashMap<PathBuf, Table>>> = Mutex::new(None);

fn set_base(path: &Path, base: Option<Table>) {
    if let Ok(mut bases) = BASES.lock() {
        let bases = bases.get_or_insert_with(HashMap::new);
        match base {
            Some(base) => bases.insert(path.to_path_buf(), base),
            None => bases.remove(path),
        };
    }
}

/// `config` is what was read from `path` (or the default, for a file that isn't there yet).
pub(crate) fn loaded(path: &Path, config: &Config) {
    set_base(path, Table::try_from(config).ok());
}

/// The file at `path` couldn't be read as a config, so there's nothing to tell changes from.
pub(crate) fn forget(path: &Path) {
    set_base(path, None);
}

pub(crate) fn save(config: &Config, path: &Path) -> Result<(), Error> {
    let io_err = |source| Error::Io { path: path.into(), source };
    let mine = Table::try_from(config)?;
    let base = BASES.lock().ok().and_then(|bases| bases.as_ref()?.get(path).cloned());
    let _lock = lock_for_update(path).map_err(io_err)?;
    let table = match base {
        // Never loaded here (a config made from scratch): there are no changes to tell apart.
        None => mine.clone(),
        Some(base) => match std::fs::read_to_string(path) {
            Ok(text) => {
                // Not overwritten: it holds someone's changes, which a merge can't read.
                let theirs: Table = toml::from_str(&text).map_err(|source| Error::parse(path, &text, source))?;
                merge_tables(Some(&base), &mine, &theirs)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => mine.clone(),
            Err(e) => return Err(io_err(e)),
        },
    };
    let text = toml::to_string_pretty(&table)?;
    paths::write_atomic_private(path, text.as_bytes()).map_err(io_err)?;
    set_base(path, Some(mine));
    Ok(())
}

/// Theirs, with what changed from the base to mine changed in it too.
fn merge(base: Option<&Value>, mine: Option<&Value>, theirs: Option<&Value>) -> Option<Value> {
    if mine == base {
        return theirs.cloned();
    }
    // Serde omits empty collections. Remove only the entries we knew about.
    match (base, mine, theirs) {
        (Some(Value::Array(old)), None, Some(Value::Array(other))) if named(old) && named(other) => {
            let kept = merge_named(old, &[], other);
            return (!kept.is_empty()).then_some(Value::Array(kept));
        }
        (Some(Value::Table(old)), None, Some(Value::Table(other))) => {
            let kept = merge_tables(Some(old), &Table::new(), other);
            return (!kept.is_empty()).then_some(Value::Table(kept));
        }
        _ => {}
    }
    match (mine, theirs) {
        (Some(Value::Table(mine)), Some(Value::Table(theirs))) => Some(Value::Table(merge_tables(base.and_then(Value::as_table), mine, theirs))),
        (Some(Value::Array(mine)), Some(Value::Array(theirs))) if named(mine) && named(theirs) => {
            let base = base.and_then(Value::as_array).filter(|base| named(base));
            Some(Value::Array(merge_named(base.map_or(&[], Vec::as_slice), mine, theirs)))
        }
        _ => mine.cloned(),
    }
}

fn merge_tables(base: Option<&Table>, mine: &Table, theirs: &Table) -> Table {
    let mut out = Table::new();
    // In the file's order, with what's new here after it.
    for key in theirs.keys().chain(mine.keys().filter(|key| !theirs.contains_key(*key))) {
        if let Some(value) = merge(base.and_then(|b| b.get(key)), mine.get(key), theirs.get(key)) {
            out.insert(key.clone(), value);
        }
    }
    out
}

fn name(entry: &Value) -> Option<&str> {
    entry.get("name")?.as_str()
}

/// Whether a list is of tables with names, no two the same: one that can be merged by name.
fn named(list: &[Value]) -> bool {
    let mut seen = std::collections::HashSet::new();
    list.iter().all(|entry| entry.is_table() && name(entry).is_some_and(|name| seen.insert(name)))
}

fn merge_named(base: &[Value], mine: &[Value], theirs: &[Value]) -> Vec<Value> {
    let find = |list: &'_ [Value], wanted: Option<&str>| list.iter().find(|entry| name(entry) == wanted).cloned();
    let mut out = Vec::new();
    // In this process's order: it may have just reordered them.
    for entry in mine {
        let wanted = name(entry);
        // One they removed is gone unless it was changed here; one renamed here isn't in
        // theirs under its new name, and is this process's as it is.
        if let Some(merged) = merge(find(base, wanted).as_ref(), Some(entry), find(theirs, wanted).as_ref()) {
            out.push(merged);
        }
    }
    // What they added. One that's in the base but not in mine was removed (or renamed) here.
    for entry in theirs {
        let wanted = name(entry);
        if find(mine, wanted).is_none() && find(base, wanted).is_none() {
            out.push(entry.clone());
        }
    }
    out
}

/// Hold this file beside a shared document until its read-modify-write completes.
pub fn lock_for_update(path: &Path) -> std::io::Result<std::fs::File> {
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
    name.push(".lock");
    let lock_path = path.with_file_name(name);
    if let Some(dir) = lock_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(lock_path)?;
    for _ in 0..40 {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(50)),
            Err(std::fs::TryLockError::Error(e)) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::WouldBlock, format!("{} is busy", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Character, Settings, World};

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("familiar-sync-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn world(name: &str) -> World {
        World { name: name.into(), host: "h".into(), ..World::default() }
    }

    /// What another client does: reads the file, changes it and writes it, without this
    /// process's base being touched.
    fn elsewhere(path: &Path, change: impl FnOnce(&mut Config)) {
        let mut config: Config = toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        change(&mut config);
        std::fs::write(path, toml::to_string_pretty(&config).unwrap()).unwrap();
    }

    #[test]
    fn process_contention() {
        if let Some(path) = std::env::var_os("FAMILIAR_TEST_LOCK_PATH") {
            let path = PathBuf::from(path);
            let mut mine = Config::load(&path).unwrap();
            mine.rules.variables.insert("child".into(), "1".into());
            assert!(mine.save(&path).is_err());
            std::fs::write(path.with_extension("ready"), "").unwrap();
            mine.save(&path).unwrap();
            return;
        }
        let path = dir("contention").join("config.toml");
        Config::default().save(&path).unwrap();
        let lock = lock_for_update(&path).unwrap();
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "sync::tests::process_contention"])
            .env("FAMILIAR_TEST_LOCK_PATH", &path).spawn().unwrap();
        let start = std::time::Instant::now();
        while !path.with_extension("ready").exists() {
            assert!(start.elapsed() < Duration::from_secs(15));
            std::thread::sleep(Duration::from_millis(20));
        }
        elsewhere(&path, |c| c.settings.font = "Parent".into());
        drop(lock);
        assert!(child.wait().unwrap().success());
        let saved = Config::load(&path).unwrap();
        assert_eq!(saved.settings.font, "Parent");
        assert_eq!(saved.rules.variables["child"], "1");
    }

    #[test]
    fn migration_leaves_ambiguous_world_and_restore_files_alone() {
        let root = dir("names");
        let mut config = Config { worlds: vec![world("Foo!"), world("Foo_"), world("Bar!"), world("a"), world("a-b")], ..Config::default() };
        config.worlds[3].characters.push(Character { name: "b-c".into(), ..Character::default() });
        config.worlds[4].characters.push(Character { name: "c".into(), ..Character::default() });
        std::fs::create_dir_all(root.join("maps")).unwrap();
        std::fs::create_dir_all(root.join("restore")).unwrap();
        for file in ["maps/Foo_.json", "maps/Bar_.json", "restore/a-b-c.txt"] {
            std::fs::write(root.join(file), "old").unwrap();
        }
        crate::migrate_names(&config, &root).unwrap();
        assert!(root.join("maps/Foo_.json").exists());
        assert!(root.join("restore/a-b-c.txt").exists());
        let (bar, _) = paths::unique_file_name("Bar!", "map");
        assert!(root.join(format!("maps/{bar}.json")).exists());
        config.worlds.remove(1);
        crate::migrate_names(&config, &root).unwrap();
        assert!(root.join("maps/Foo_.json").exists());
    }

    #[test]
    fn removing_last_local_entry_keeps_remote_additions() {
        let path = dir("last").join("config.toml");
        let mut mine = Config { worlds: vec![world("A")], ..Config::default() };
        mine.rules.variables.insert("a".into(), "1".into());
        mine.save(&path).unwrap();
        elsewhere(&path, |c| {
            c.worlds.push(world("B"));
            c.rules.variables.insert("b".into(), "2".into());
        });
        mine.worlds.clear();
        mine.rules.variables.clear();
        mine.save(&path).unwrap();
        let saved = Config::load(&path).unwrap();
        assert_eq!(saved.worlds, [world("B")]);
        assert_eq!(saved.rules.variables.len(), 1);
        assert_eq!(saved.rules.variables["b"], "2");
    }

    #[test]
    fn a_save_keeps_what_another_client_saved() {
        let dir = dir("merge");
        let path = dir.join("config.toml");
        Config { worlds: vec![world("A"), world("B")], ..Config::default() }.save(&path).unwrap();
        let mut mine = Config::load(&path).unwrap();

        elsewhere(&path, |c| {
            c.worlds.push(world("Theirs"));
            c.worlds[0].characters.push(Character { name: "Bob".into(), ..Character::default() });
            c.settings.font = "Their Font 10".into();
            c.worlds.retain(|w| w.name != "B");
        });
        mine.worlds[0].port = 1234;
        mine.worlds.push(world("Mine"));
        mine.settings.scrollback_lines = 5;
        mine.rules.variables.insert("x".into(), "1".into());
        mine.save(&path).unwrap();

        // Read without `Config::load`, which would make what's on disk this process's base.
        let on_disk = |path: &Path| toml::from_str::<Config>(&std::fs::read_to_string(path).unwrap()).unwrap();
        let merged = on_disk(&path);
        let names: Vec<&str> = merged.worlds.iter().map(|w| w.name.as_str()).collect();
        assert_eq!(names, ["A", "Mine", "Theirs"], "B was removed there and not changed here");
        assert_eq!((merged.worlds[0].port, merged.worlds[0].characters.len()), (1234, 1), "both changes to A");
        assert_eq!((merged.settings.font.as_str(), merged.settings.scrollback_lines), ("Their Font 10", 5));
        assert_eq!(merged.rules.variables["x"], "1");

        // This process still doesn't know of Theirs, and saving again mustn't remove it.
        mine.worlds.retain(|w| w.name != "Mine");
        mine.save(&path).unwrap();
        let names: Vec<String> = on_disk(&path).worlds.into_iter().map(|w| w.name).collect();
        assert_eq!(names, ["A", "Theirs"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rename_here_replaces_the_world_there() {
        let dir = dir("rename");
        let path = dir.join("config.toml");
        Config { worlds: vec![world("A"), world("B")], ..Config::default() }.save(&path).unwrap();
        let mut mine = Config::load(&path).unwrap();
        mine.worlds[1].name = "Bee".into();
        mine.save(&path).unwrap();
        let names: Vec<String> = Config::load(&path).unwrap().worlds.into_iter().map(|w| w.name).collect();
        assert_eq!(names, ["A", "Bee"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keys_this_version_does_not_know_are_kept() {
        let dir = dir("unknown");
        let path = dir.join("config.toml");
        let text = "from_the_future = 1\n\n[settings]\nfont = \"F 1\"\nnew_setting = \"x\"\n\n[later]\nkey = true\n\n[[world]]\nname = \"A\"\nhost = \"h\"\nshiny = 2\n";
        std::fs::write(&path, text).unwrap();
        let mut config = Config::load(&path).unwrap();
        config.settings.local_echo = false;
        config.worlds[0].port = 23;
        config.worlds.push(world("B"));
        config.save(&path).unwrap();

        let saved: Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["from_the_future"].as_integer(), Some(1));
        assert_eq!(saved["later"]["key"].as_bool(), Some(true));
        assert_eq!(saved["settings"]["new_setting"].as_str(), Some("x"));
        assert_eq!(saved["settings"]["local_echo"].as_bool(), Some(false));
        assert_eq!((saved["world"][0]["shiny"].as_integer(), saved["world"][0]["port"].as_integer()), (Some(2), Some(23)));
        assert_eq!(Config::load(&path).unwrap(), config);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_plain_save_is_written_as_the_config_is() {
        let dir = dir("plain");
        let path = dir.join("config.toml");
        let config = Config {
            settings: Settings { agents: vec![crate::Agent::builtin().remove(0)], agent_order: vec!["x".into()], ..Settings::default() },
            worlds: vec![World { characters: vec![Character { name: "C".into(), login: "connect c pw".into(), ..Character::default() }], ..world("A") }],
            ..Config::default()
        };
        // Loaded (as the default) and then saved, and saved without ever being loaded.
        assert_eq!(Config::load(&path).unwrap(), Config::default());
        config.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), toml::to_string_pretty(&config).unwrap());
        let other = dir.join("other.toml");
        config.save(&other).unwrap();
        assert_eq!(Config::load(&other).unwrap(), config);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_no_longer_parses_is_not_overwritten() {
        let dir = dir("broken");
        let path = dir.join("config.toml");
        Config { worlds: vec![world("A")], ..Config::default() }.save(&path).unwrap();
        let config = Config::load(&path).unwrap();
        let broken = "[[world]]\nname = \"A\"\nlogin = \"connect bob pa\"ss\"\n";
        std::fs::write(&path, broken).unwrap();
        let error = config.save(&path).unwrap_err().to_string();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        assert!(error.contains("line 3") && !error.contains("bob"), "{error}");
        let error = Config::load(&path).unwrap_err().to_string();
        assert!(error.contains("line 3") && !error.contains("bob"), "{error}");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
