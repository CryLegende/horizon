//! Which settings directory a player is using. The game chooses once at startup and
//! records it for launcher operations such as enabling a pack and crash recovery.
//! Neither a change of mods while playing nor a pending switch redirects live writes.
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub const FILE: &str = "horizon-settings-profiles.json";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Vanilla,
    Modded,
}

/// The first mode keeps the original files, including when sharing is turned back on.
/// The other mode never replaces or moves them.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Profiles {
    pub primary: Mode,
    pub separate: bool,
    pub active: Option<Mode>,
}

impl Profiles {
    pub fn read(player: &Path) -> io::Result<Option<Self>> {
        let path = player.join(FILE);
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Err(io::Error::new(io::ErrorKind::InvalidData, FILE)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
        let file = fs::File::open(&path)?;
        let mut contents = Vec::new();
        file.take(1025).read_to_end(&mut contents)?;
        if contents.len() > 1024 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, FILE));
        }
        serde_json::from_slice(&contents)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{FILE}: {e}")))
    }

    pub fn save(&self, player: &Path) -> io::Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        horizon_core::settings_file::write_atomic(&player.join(FILE), &text)
    }

    /// The profile the game opened most recently. Only fixed names may be used.
    pub fn directory(&self, player: &Path) -> PathBuf {
        match self.active.filter(|&mode| mode != self.primary) {
            None => player.to_owned(),
            Some(Mode::Vanilla) => player.join("horizon-settings-vanilla"),
            Some(Mode::Modded) => player.join("horizon-settings-modded"),
        }
    }
}

/// The settings a launcher operation should affect. Installed packs and worlds
/// remain in the game directory regardless of which profile last ran.
pub fn active_directory(player: &Path) -> io::Result<PathBuf> {
    let dir = Profiles::read(player)?.map_or_else(|| player.to_owned(), |p| p.directory(player));
    if dir != player && !fs::symlink_metadata(&dir)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            dir.display().to_string(),
        ));
    }
    Ok(dir)
}
