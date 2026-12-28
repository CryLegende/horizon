//! Explicit Home version changes. An install, preparation and even a successful
//! native build are inputs, not permission to move the instance independently.
use super::{backend, Instance};
use crate::backend::{installation::Pending, prepare_job::Preparation, Msg};
use crate::browser::horizon::wanted::{Stamp, Wanted};
use crate::i18n::{tr, trf};
use crate::{browser, native_mods, native_status, version_groups};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::Duration;

mod selection;
pub use selection::{Choice, Stop};

/// The exact set this offer was made for. A changed set needs a fresh choice,
/// even if it is smaller, or has the same ids and version numbers.
#[derive(Clone)]
pub struct Offer {
    pub choice: Choice,
    files: Arc<Stamp>,
}

fn changed() -> String {
    tr("The instance, version or enabled mods changed. Choose a version again.").into()
}

fn mismatch(tag: &str) -> String {
    trf(
        "Not all enabled mods work with {version}. Your version and mods haven't changed.",
        &[("version", tag)],
    )
}

fn cancelled() -> String {
    tr("Version change cancelled.").into()
}

impl Choice {
    fn files(&self, unpublished: bool) -> Result<(), String> {
        let dir = backend::version_dir(&self.tag);
        if !dir.join(backend::CLIENT).is_file()
            || (!unpublished && !backend::is_installed(&self.tag))
        {
            return Err(backend::version_gone(&self.tag));
        }
        if let Some(error) = backend::game_architecture_launch_error(&self.tag) {
            return Err(error);
        }
        if let (Some(expected), Some(actual)) =
            (&self.minecraft, version_groups::installed_minecraft(&dir))
        {
            if expected != &actual {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn fits(&self, wanted: &Wanted) -> Result<bool, String> {
        if self.installed {
            self.files(false)?;
        }
        wanted.fits(&self.tag, self.minecraft.as_deref())
    }
}

/// Worker only. This is a read, not an update plan; no builds are installed
/// and no mod releases are downloaded or replaced to manufacture a match.
pub fn suggest(
    home: &Path,
    choices: &[Choice],
    current: Option<&str>,
    stop: &Stop,
) -> Option<Offer> {
    let wanted = Wanted::load(home).ok()?;
    if wanted.empty() || stop.check().is_err() {
        return None;
    }
    let choice = selection::matching(choices, current, |candidate| {
        stop.check()?;
        candidate.fits(&wanted)
    })?;
    if stop.check().is_err() || !wanted.unchanged(home).ok()? {
        return None;
    }
    Some(Offer {
        choice: choice.clone(),
        files: Arc::new(wanted.files),
    })
}

impl Stop {
    fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            Err(cancelled())
        } else {
            Ok(())
        }
    }

    fn answer<T>(&self, rx: &Receiver<T>) -> Result<T, String> {
        loop {
            self.check()?;
            match rx.recv_timeout(Duration::from_millis(100)) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(cancelled()),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
            }
        }
    }
}

pub enum Event {
    Progress(String),
    /// A queued completion cannot win over an intervening cancel or selection.
    Ready(Sender<()>),
    Finished(Result<String, String>),
}

pub struct Request {
    pub instance: Instance,
    pub current: Option<String>,
    pub choice: Choice,
    pub offer: Option<Offer>,
}

impl Request {
    fn check_selection(
        &self,
        actual: &Instance,
        installed: &[String],
        selected: Option<&str>,
    ) -> Result<(), String> {
        if actual != &self.instance || actual.installed_version(installed, selected) != self.current
        {
            return Err(changed());
        }
        actual.horizon()
    }

    fn prepare(&self, stop: &Stop, pending: bool, messages: &Sender<Msg>) -> Result<(), String> {
        let tag = &self.choice.tag;
        let minecraft = backend::Settings::load_checked()?
            .minecraft_dir
            .unwrap_or_else(|| horizon_platform::prepare::artifacts::minecraft_dir(None));
        let (tx, rx) = mpsc::channel();
        let job = if pending {
            Preparation::pending(tag.clone(), minecraft, tx)
        } else {
            Preparation::start(tag.clone(), minecraft, backend::MinecraftFrom::Install, tx)
        };
        loop {
            match stop.answer(&rx)? {
                Msg::Exit(backend::Job::Prepare, result) => {
                    if job.cancelled() {
                        return Err(cancelled());
                    }
                    return result.map_err(String::from);
                }
                line @ Msg::Line(backend::Job::Prepare, _) => {
                    let _ = messages.send(line);
                }
                _ => unreachable!("private preparation channel"),
            }
        }
    }

    /// Run on a worker. `messages` is only for the existing log and consent UI;
    /// no Installed/Native/Exit message can trigger the ordinary auto-select path.
    pub fn run(
        &self,
        stop: &Stop,
        events: &Sender<Event>,
        messages: &Sender<Msg>,
    ) -> Result<String, String> {
        let tag = &self.choice.tag;
        if browser::safe_name(tag).is_none() {
            return Err(changed());
        }
        let say = |line| {
            let _ = events.send(Event::Progress(line));
        };
        stop.check()?;
        let identity = {
            let (_lock, selected) = super::lock_selected()?;
            let settings = backend::Settings::load_checked()?;
            self.check_selection(
                &selected,
                &backend::installed_checked()?,
                settings.selected.as_deref(),
            )?;
            (selected.id != super::DEFAULT)
                .then(|| super::ensure_identity(&selected.work))
                .transpose()?
        };
        let home = &self.instance.home;
        let wanted = Wanted::load(home)?;
        if self
            .offer
            .as_ref()
            .is_some_and(|offer| offer.choice != self.choice || wanted.files != *offer.files)
        {
            return Err(changed());
        }
        stop.check()?;
        if !self.choice.fits(&wanted)? {
            return Err(mismatch(tag));
        }
        let selected_build = native_mods::checked_about(tag)?;
        let build = wanted.native() && selected_build.is_none();
        if build
            && !native_status::unconsented_enabled(&backend::Settings::load_checked()?, home)
                .is_empty()
        {
            return Err(
                tr("Review the enabled native mods in Mods before building this version.").into(),
            );
        }
        stop.check()?;
        let mut pending = if self.choice.installed {
            None
        } else {
            let last = std::cell::Cell::new(None);
            Some(Pending::download(
                tag,
                |progress| {
                    let percent = (progress * 100.) as u32;
                    if last.replace(Some(percent)) != Some(percent) {
                        say(format!("{} {percent}%", tr("Installing")));
                    }
                },
                &|| stop.check(),
            )?)
        };
        let _installed = self
            .choice
            .installed
            .then(|| backend::version_lock(tag, false))
            .transpose()?;
        self.choice.files(pending.is_some())?;
        stop.check()?;
        if !backend::check_prepared(tag) {
            say(tr("Preparing…").into());
            self.prepare(stop, pending.is_some(), messages)?;
        }
        backend::need_prepared(tag)?;
        stop.check()?;
        let finish = |actual: &str| {
            stop.check()?;
            say(tr("Checking enabled mods…").into());
            let now = Wanted::load(home)?;
            if now.files != wanted.files {
                return Err(changed());
            }
            if !now.fits(tag, self.choice.minecraft.as_deref())?
                || (build && !now.built(actual, tag)?)
            {
                return Err(mismatch(tag));
            }
            let (ready, answer) = mpsc::channel();
            events.send(Event::Ready(ready)).map_err(|_| cancelled())?;
            stop.answer(&answer)?;
            Ok(())
        };
        let actual = if build {
            say(tr("Starting the build").into());
            native_mods::build_then(
                tag,
                || {
                    stop.check()?;
                    if !wanted.unchanged(home)? {
                        return Err(changed());
                    }
                    native_mods::stage_for_build(home)
                },
                true,
                &self.instance,
                Some(self.instance.native_profile),
                native_mods::Asked {
                    caller: native_mods::Caller::Window,
                    back_up: native_mods::BackUp::Ask,
                    diagnostics: Default::default(),
                },
                |step| say(step.shown()),
                |inventory| {
                    let (reply, answer) = mpsc::channel();
                    messages
                        .send(Msg::NativeRegistryConsent(inventory.clone(), reply))
                        .is_ok()
                        && stop.answer(&answer).unwrap_or(false)
                },
                Some(&finish),
                |result| result,
            )
            .map_err(|e| e.said(native_mods::Caller::Window))?
        } else {
            finish(tag)?;
            tag.clone()
        };
        stop.check()?;
        let _built = build
            .then(|| backend::version_lock(&actual, false))
            .transpose()?;
        self.choice.files(pending.is_some())?;
        backend::need_prepared(tag)?;
        if wanted.native() {
            let base = selected_build
                .as_ref()
                .map_or(tag.as_str(), |about| about.base.as_str());
            if !backend::is_installed(&actual)
                || !backend::version_dir(&actual)
                    .join(backend::CLIENT)
                    .is_file()
                || native_mods::checked_about(tag)? != selected_build
                || !wanted.built(&actual, base)?
            {
                return Err(mismatch(tag));
            }
        }
        let _mods = browser::lock_home(home).map_err(|e| e.to_string())?;
        if !wanted.unchanged(home)? {
            return Err(changed());
        }
        let data = backend::data_dir();
        let _lock = super::lock_store(&data)?;
        let mut store = super::Store::load(&data)?;
        let settings = backend::Settings::load_checked()?;
        let installed = backend::installed_checked()?;
        let all = super::list_checked_with_store(&backend::game_home(), &mut store)?;
        let selected = super::selected_in(&all, &settings);
        self.check_selection(selected, &installed, settings.selected.as_deref())?;
        if let Some(id) = identity {
            if super::read_identity(&selected.work.join(super::IDENTITY))
                .map_err(|e| e.to_string())?
                != Some(id)
            {
                return Err(changed());
            }
        }
        // A directory sync can still fail after atomic replacement. Keep the
        // former pins and holds until the picker has published both sides.
        let previous = store.clone();
        if pending.is_some() {
            super::mark_followers(
                tag,
                crate::held_update::has_mods,
                &mut store,
                &settings,
                installed,
            )?;
        }
        // Even today's Latest is an explicit pin, never a request to follow a channel.
        let meta = store.instances.entry(selected.id.clone()).or_default();
        meta.version = Some(actual.clone());
        meta.held = Default::default();
        let save = || {
            if !stop.begin_commit() {
                return Err(cancelled());
            }
            store.persist(&data)?;
            if let Err(error) = crate::data_location::sync_dir(&data) {
                previous.persist(&data)?;
                return Err(format!("{}: {error}", super::FILE));
            }
            Ok(())
        };
        match &mut pending {
            Some(download) => download.publish(tag, save)?,
            None => save()?,
        }
        Ok(actual)
    }
}
