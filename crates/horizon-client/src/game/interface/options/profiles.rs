//! Horizon Extras: keep the settings in use when the player first opts in,
//! and choose a different set on starts with the opposite mod selection.
use horizon_client::settings::profile::Profile;
use horizon_hooks::pages::{Act, Label, Page, Place, Row};
use horizon_mod_package::settings_profile::{Mode, Profiles};
use std::{
    fs, io,
    path::PathBuf,
    sync::{Mutex, OnceLock},
};

static SESSION: OnceLock<Session> = OnceLock::new();

struct Session {
    player: PathBuf,
    profiles: Mutex<Preferences>,
}

struct Preferences {
    layout: Profiles,
    failed: bool,
}

impl Session {
    fn open(player: PathBuf, game: PathBuf, mode: Mode) -> io::Result<(Self, Option<Profile>)> {
        let previous = Profiles::read(&player)?;
        let mut layout = previous.unwrap_or(Profiles {
            primary: mode,
            separate: false,
            active: None,
        });
        layout.active = layout.separate.then_some(mode);
        let directory = layout.directory(&player);
        let profile = if directory == player {
            None
        } else {
            match fs::create_dir(&directory) {
                Ok(()) => {}
                Err(e)
                    if e.kind() == io::ErrorKind::AlreadyExists
                        && fs::symlink_metadata(&directory)?.is_dir() => {}
                Err(e) => return Err(e),
            }
            Some(Profile::new(directory, player.clone(), game, shared))
        };
        if previous.is_some_and(|before| before != layout) {
            layout.save(&player)?;
        }
        let profiles = Mutex::new(Preferences {
            layout,
            failed: false,
        });
        Ok((Self { player, profiles }, profile))
    }

    fn toggle(&self) {
        let mut prefs = self.profiles.lock().unwrap();
        let next = Profiles {
            separate: !prefs.layout.separate,
            ..prefs.layout
        };
        match next.save(&self.player) {
            Ok(()) => {
                prefs.layout = next;
                prefs.failed = false;
            }
            Err(e) => {
                log::warn!("Horizon: could not save settings profile choice: {e}");
                prefs.failed = true;
            }
        }
    }
}

/// The mod loader reads the switches and resource limits before settings load.
/// A mod's key bindings, like the game's, are specific to the selected profile.
/// Consent, account visibility and controls the launcher also offers stay with
/// the player, so changing profiles cannot silently opt them into a service.
fn shared(file: &str, key: &str) -> bool {
    match file {
        horizon_client::mod_list::FILE => !key.starts_with("key."),
        horizon_client::extras::FILE => {
            key.starts_with("cosmetics")
                || key.starts_with("splitscreen")
                || matches!(
                    key,
                    horizon_core::no_ai::KEY
                        | "agentControl"
                        | "reproKeys"
                        | "discordPresence"
                        | "horizonMarks"
                        | "horizonListed"
                )
        }
        "options.txt" => matches!(
            key,
            "allowServerListing"
                | "chatLinks"
                | "chatLinksPrompt"
                | "chatVisibility"
                | "hideMatchedNames"
                | "hideServerAddress"
                | "horizonAllowModScreenReplacement"
                | "joinedFirstServer"
                | "lang"
                | "narrator"
                | "onboardAccessibility"
                | "onlyShowSecureChat"
                | "sharePresence"
                | "telemetryOptInExtra"
                | "tutorialStep"
                | "wasm.compile_timeout_secs"
        ),
        _ => false,
    }
}

pub(in crate::game) fn start(
    mods: &crate::game::mods::ModsState,
    disabled: &std::collections::BTreeSet<String>,
) -> io::Result<()> {
    let external = !mods.selected.is_empty()
        || mods.native.packages().iter().any(|package| {
            let m = &package.manifest;
            !m.builtin && !disabled.contains(&m.id) && !crate::entry::code_startup_refused(&m.id)
        });
    let mode = if external {
        Mode::Modded
    } else {
        Mode::Vanilla
    };
    let (session, profile) = Session::open(
        horizon_client::logging::player_dir(),
        std::env::current_dir()?,
        mode,
    )?;
    if let Some(profile) = profile {
        profile.install();
    }
    assert!(
        SESSION.set(session).is_ok(),
        "settings profiles already started"
    );
    Ok(())
}

pub(in crate::game) struct Section;

impl Page for Section {
    fn id(&self) -> &'static str {
        "horizon.settings_profiles"
    }

    fn title(&self) -> &'static str {
        "horizon.extras.profiles"
    }

    fn place(&self) -> Place {
        Place::Extras
    }

    fn rows(&self, rows: &mut Vec<Row>) {
        let Some(session) = SESSION.get().filter(|_| horizon_hooks::seat() == 0) else {
            return;
        };
        let prefs = session.profiles.lock().unwrap();
        rows.push(Row::Toggle {
            label: "horizon.extras.profiles.separate",
            on: prefs.layout.separate,
        });
        let active = match prefs.layout.active {
            None => "horizon.extras.profiles.shared",
            Some(Mode::Vanilla) => "horizon.extras.profiles.vanilla",
            Some(Mode::Modded) => "horizon.extras.profiles.modded",
        };
        rows.push(Row::read(
            "horizon.extras.profiles.active",
            Label::Key(active),
        ));
        if prefs.failed {
            rows.push(Row::text(horizon_client::lang::get(
                "horizon.extras.profiles.failed",
            )));
        }
    }

    fn act(&self, row: usize, act: Act) {
        if row == 0
            && matches!(act, Act::Press | Act::PressBack)
            && horizon_hooks::seat() == 0
            && let Some(session) = SESSION.get()
        {
            session.toggle();
        }
    }

    fn tooltip(&self, _: usize) -> Option<Label> {
        Some(Label::Key("horizon.extras.profiles.tooltip"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::settings::Settings;
    use horizon_mod_package::settings_profile::active_directory;

    #[test]
    fn profile_switching_waits_for_restart_and_keeps_both_sets() {
        let folder = tempfile::tempdir().unwrap();
        let player = folder.path();
        let open = |mode| Session::open(player.to_owned(), player.to_owned(), mode).unwrap();
        let (first, profile) = open(Mode::Modded);
        assert!(profile.is_none());
        assert_eq!(fs::read_dir(player).unwrap().count(), 0);
        first.toggle();
        assert_eq!(active_directory(player).unwrap(), player);
        let (other, profile) = open(Mode::Vanilla);
        assert!(profile.is_some());
        let vanilla = active_directory(player).unwrap();
        assert_ne!(vanilla, player);
        fs::write(vanilla.join("options.txt"), "renderDistance:8\n").unwrap();
        other.toggle();
        assert_eq!(active_directory(player).unwrap(), vanilla);
        let (shared, profile) = open(Mode::Vanilla);
        assert!(profile.is_none());
        assert_eq!(active_directory(player).unwrap(), player);
        shared.toggle();
        assert!(open(Mode::Modded).1.is_none());
        assert!(open(Mode::Vanilla).1.is_some());
        let settings = active_directory(player).unwrap().join("options.txt");
        assert_eq!(fs::read_to_string(settings).unwrap(), "renderDistance:8\n");
    }

    #[test]
    #[ignore = "daily"]
    fn modded_options_round_trip_without_moving_privacy_or_mod_switches() {
        // Installing a profile is process-wide, as is the --player-dir override.
        const CHILD: &str = "HORIZON_TEST_MODDED_PROFILE";
        if std::env::var_os(CHILD).is_none() {
            let folder = tempfile::tempdir().unwrap();
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--ignored",
                    "modded_options_round_trip_without_moving_privacy_or_mod_switches",
                ])
                .env(CHILD, folder.path())
                .current_dir(folder.path())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let game = std::env::current_dir().unwrap();
        assert_eq!(
            game.canonicalize().unwrap(),
            PathBuf::from(std::env::var_os(CHILD).unwrap())
                .canonicalize()
                .unwrap()
        );
        let player = game.join("player");
        horizon_client::logging::set_player_dir(player.clone());
        let original = "renderDistance:7\nlang:de_de\nsharePresence:\"none\"\n";
        let graphics = "lodDistance:32\n";
        let extras = "fullbright:true\nnoAi:true\n";
        let switches =
            "mod.example:true\nkey.example.zoom:key.keyboard.x\nwasm.memory_cap_mib:128\n";
        fs::write(player.join("options.txt"), original).unwrap();
        fs::write(player.join("horizon-graphics.txt"), graphics).unwrap();
        fs::write(player.join("horizon-extras.txt"), extras).unwrap();
        fs::write(game.join("horizon-mods.txt"), switches).unwrap();
        let open = |mode| Session::open(player.clone(), game.clone(), mode).unwrap();
        open(Mode::Vanilla).0.toggle();
        let (session, alternate) = open(Mode::Modded);
        alternate.unwrap().install();
        assert!(SESSION.set(session).is_ok());
        check_shader_preferences(&game);
        let path = crate::game::Game::options_path();
        let mut rows = Vec::new();
        Section.rows(&mut rows);
        assert!(rows.contains(&Row::read(
            "horizon.extras.profiles.active",
            Label::Key("horizon.extras.profiles.modded")
        )));
        let mut s = Settings::load(&path);
        assert_eq!(s.language, "de_de");
        assert_eq!(s.file.int("sharePresence"), 0);
        assert!(s.extras.no_ai);
        assert!(!s.extras.fullbright);
        assert_eq!(s.horizon.lod_distance, 0);
        assert!(s.mods.enabled.contains("example"));
        assert_eq!(s.mods.wasm_memory_cap(), 128);
        assert!(s.mods.keys_of("example").is_empty());
        s.render_distance = 9;
        s.horizon.lod_distance = 64;
        s.mods.set_binding("example", "zoom", "key.keyboard.z", 0);
        s.save(&path);
        assert_eq!(
            fs::read_to_string(player.join("options.txt")).unwrap(),
            original
        );
        assert_eq!(
            fs::read_to_string(player.join("horizon-graphics.txt")).unwrap(),
            graphics
        );
        assert_eq!(
            fs::read_to_string(player.join("horizon-extras.txt")).unwrap(),
            extras
        );
        assert_eq!(
            fs::read_to_string(game.join("horizon-mods.txt")).unwrap(),
            switches
        );
        let mut restored = Settings::load(&path);
        assert_eq!(restored.render_distance, 9);
        assert_eq!(restored.horizon.lod_distance, 64);
        assert_eq!(
            restored.mods.keys_of("example"),
            [("zoom", "key.keyboard.z")]
        );
        // A launcher edit between load and save survives a change to another key.
        fs::write(
            player.join("horizon-extras.txt"),
            "fullbright:true\nnoAi:false\n",
        )
        .unwrap();
        restored.mods.enabled.remove("example");
        restored.mods.disabled.insert("example".into());
        restored.language = "fr_fr".into();
        restored.save(&path);
        let vanilla = Settings::load(&player.join("options.txt"));
        assert_eq!(vanilla.render_distance, 7);
        assert_eq!(vanilla.horizon.lod_distance, 32);
        assert_eq!(vanilla.language, "fr_fr");
        assert!(vanilla.extras.fullbright);
        assert!(!vanilla.extras.no_ai);
        assert!(vanilla.mods.disabled.contains("example"));
        assert_eq!(
            vanilla.mods.keys_of("example"),
            [("zoom", "key.keyboard.x")]
        );
    }

    fn check_shader_preferences(game: &std::path::Path) {
        let packs = game.join("shaderpacks");
        let warm = packs.join("warm");
        fs::create_dir_all(&warm).unwrap();
        fs::write(
            warm.join("horizon-shaders.toml"),
            "schema = 1\nid = 'warm'\nname = 'Warm'\nversion = '1'\napi = '0.2'\n\
            [[post]]\nfile = 'p.wgsl'\n[[options]]\nid = 'strength'\nname = 'Strength'\n\
            type = 'float'\ndefault = 1.0\nmin = 0.0\nmax = 2.0\nstep = 0.5\n",
        )
        .unwrap();
        let sidecar = packs.join("warm.txt");
        fs::write(&sidecar, "strength=1.5\n").unwrap();
        let scan = || horizon_client::shader_pack_list::scan(&packs).remove(0);
        let mut entry = scan();
        assert_eq!(entry.values, [1.0]);
        entry.values[0] = 0.5;
        entry.save_values(&packs);
        assert_eq!(scan().values, [0.5]);
        assert_eq!(fs::read_to_string(sidecar).unwrap(), "strength=1.5\n");
        assert!(!packs.join(".horizon-options/warm.txt").exists());
    }
}
