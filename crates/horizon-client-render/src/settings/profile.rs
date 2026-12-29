//! An optional settings directory for the primary player. The caller chooses it
//! once, before the first options load. Some preferences (for example consent)
//! still belong to the player across all profiles.
use super::Settings;
use horizon_core::settings_file;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

static ACTIVE: OnceLock<Profile> = OnceLock::new();

type Lines = BTreeMap<String, String>;

pub struct Profile {
    directory: PathBuf,
    player: PathBuf,
    game: PathBuf,
    shared: fn(&str, &str) -> bool,
    // Save only shared preferences actually edited here. Saving a slider must
    // not put back a privacy setting the launcher has since changed.
    loaded: Mutex<BTreeMap<&'static str, Lines>>,
}

impl Profile {
    pub fn new(
        directory: PathBuf,
        player: PathBuf,
        game: PathBuf,
        shared: fn(&str, &str) -> bool,
    ) -> Self {
        Self {
            directory,
            player,
            game,
            shared,
            loaded: Mutex::default(),
        }
    }

    pub fn install(self) {
        assert!(
            ACTIVE.set(self).is_ok(),
            "settings profile already selected"
        );
    }

    pub(crate) fn game(&self) -> &Path {
        &self.game
    }

    fn common(&self, file: &str) -> PathBuf {
        let dir = if file == crate::mod_list::FILE {
            &self.game
        } else {
            &self.player
        };
        dir.join(file)
    }

    fn is_shared(&self, file: &str, line: &str) -> bool {
        line.split_once(':')
            .is_some_and(|(key, _)| (self.shared)(file, key.trim()))
    }

    fn shared_lines(&self, file: &str, text: &str) -> Lines {
        text.lines()
            .filter(|line| self.is_shared(file, line))
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.trim().to_owned(), value.to_owned()))
            .collect()
    }

    pub(super) fn read(&self, file: &str) -> io::Result<String> {
        let mut text = String::new();
        for (path, common) in [
            (self.directory.join(file), false),
            (self.common(file), true),
        ] {
            match fs::read(&path) {
                Ok(bytes) => {
                    for line in String::from_utf8_lossy(&bytes).lines() {
                        if self.is_shared(file, line) == common {
                            text.push_str(line);
                            text.push('\n');
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(text)
    }

    fn remember(&self, file: &'static str, text: &str) {
        self.loaded
            .lock()
            .unwrap()
            .insert(file, self.shared_lines(file, text));
    }

    pub(super) fn write(&self, file: &'static str, text: &str) -> io::Result<()> {
        let local: String = text
            .split_inclusive('\n')
            .filter(|line| !self.is_shared(file, line))
            .collect();
        let path = self.directory.join(file);
        if !local.is_empty() || path.exists() {
            settings_file::write(&path, &local)?;
        }
        let mut loaded = self.loaded.lock().unwrap();
        let old = loaded.entry(file).or_default();
        let current = self.shared_lines(file, text);
        if *old == current {
            return Ok(());
        }
        let path = self.common(file);
        let previous = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let changed = |key: &str| old.get(key) != current.get(key);
        let mut updated: String = previous
            .split_inclusive('\n')
            .filter(|line| {
                !line
                    .split_once(':')
                    .is_some_and(|(key, _)| changed(key.trim()))
            })
            .collect();
        for (key, value) in &current {
            if changed(key) {
                if !updated.is_empty() && !updated.ends_with('\n') {
                    updated.push('\n');
                }
                updated.push_str(&format!("{key}:{value}\n"));
            }
        }
        settings_file::write(&path, &updated)?;
        *old = current;
        Ok(())
    }

    pub(super) fn remember_settings(&self, settings: &Settings) {
        self.remember("options.txt", &settings.serialize());
        self.remember(crate::extras::FILE, &settings.extras.with_stores().0);
        self.remember(crate::mod_list::FILE, &settings.mods.serialize());
    }
}

/// Only the primary player's selected settings move. A separate seat's settings
/// and the files of unrelated saves still use their own paths.
pub fn directory() -> PathBuf {
    alternate_directory().map_or_else(crate::logging::player_dir, Path::to_owned)
}

/// For preferences normally kept in the game directory even with `--player-dir`.
pub fn alternate_directory() -> Option<&'static Path> {
    ACTIVE.get().map(|profile| profile.directory.as_path())
}

pub(crate) fn at(dir: &Path) -> Option<&'static Profile> {
    ACTIVE.get().filter(|profile| profile.directory == dir)
}

pub(super) fn read(dir: &Path, file: &str) -> io::Result<String> {
    if let Some(profile) = at(dir) {
        profile.read(file)
    } else {
        fs::read_to_string(dir.join(file))
    }
}

pub(crate) fn write(dir: &Path, file: &'static str, text: &str) -> io::Result<()> {
    if let Some(profile) = at(dir) {
        profile.write(file, text)
    } else {
        settings_file::write(&dir.join(file), text)
    }
}
