//! Settings and reports, as plain JSON files in `~/.ai-shredder`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Days, Local, NaiveDate, NaiveTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const KEEP_DAYS: u64 = 90;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub folders: Vec<String>,
    /// Time of day, "13:00".
    pub at: String,
    pub older_than_days: u32,
    pub start_at_login: bool,
    pub include_external: bool,
    pub paused: bool,
    pub trusted: Vec<String>,
    /// Daily runs due up to this moment are done with.
    pub handled_until: DateTime<Local>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            folders: Vec::new(),
            at: "13:00".into(),
            older_than_days: 1,
            start_at_login: true,
            include_external: false,
            paused: false,
            trusted: Vec::new(),
            handled_until: Local::now(),
        }
    }
}

impl Settings {
    fn on(&self, day: NaiveDate) -> Option<DateTime<Local>> {
        let time = NaiveTime::parse_from_str(&self.at, "%H:%M").ok()?;
        day.and_time(time).and_local_timezone(Local).earliest()
    }

    /// True when a daily run has come due and not been done: at its time, or
    /// later if the computer was asleep or off then. Missed days count once.
    pub fn is_due(&self, now: DateTime<Local>) -> bool {
        if self.paused || self.folders.is_empty() {
            return false;
        }
        let today = now.date_naive();
        [Some(today), today.checked_sub_days(Days::new(1))]
            .into_iter()
            .flatten()
            .filter_map(|day| self.on(day))
            .find(|time| *time <= now)
            .is_some_and(|time| self.handled_until < time)
    }
}

/// A folder that may be cleaned, in its full form, or why it may not.
pub fn check_folder(folder: &Path, home: &Path) -> Result<String, String> {
    let full = folder.canonicalize().map_err(|error| format!("{} can't be opened: {error}.", folder.display()))?;
    let home = home.canonicalize().unwrap_or_else(|_| home.to_path_buf());
    if !full.is_dir() {
        return Err(format!("{} is not a folder.", full.display()));
    }
    if home.starts_with(&full) {
        return Err("Choose the folders your code is in, not your whole home folder.".into());
    }
    full.to_str().map(str::to_string).ok_or_else(|| "That folder's name can't be stored.".into())
}

/// One run: the script's JSON as it came, when it ran, and with what.
#[derive(Clone, Serialize, Deserialize)]
pub struct Report {
    pub at: DateTime<Local>,
    pub settings: Settings,
    pub problems: Vec<String>,
    pub result: Option<Value>,
}

pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(dir: PathBuf) -> io::Result<Store> {
        fs::create_dir_all(dir.join("reports"))?;
        Ok(Store { dir })
    }

    /// Written beside the file and moved over it, so a crash can't leave half.
    fn write<T: Serialize>(&self, name: &str, value: &T) -> io::Result<()> {
        let path = self.dir.join(name);
        let draft = path.with_extension("tmp");
        fs::write(&draft, serde_json::to_vec_pretty(value)?)?;
        fs::rename(draft, path)
    }

    /// `Ok(None)` when there are no settings yet.
    pub fn settings(&self) -> Result<Option<Settings>, String> {
        let path = self.dir.join("settings.json");
        match fs::read(&path) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(format!("{} can't be read: {error}.", path.display())),
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| format!("{} is damaged: {error}. Fix or delete it, then open AI Shredder again.", path.display())),
        }
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), String> {
        self.write("settings.json", settings).map_err(|error| format!("The settings could not be saved: {error}."))
    }

    pub fn save_look(&self, report: &Report) -> io::Result<()> {
        self.write("look.json", report)
    }

    pub fn look(&self) -> Option<Report> {
        serde_json::from_slice(&fs::read(self.dir.join("look.json")).ok()?).ok()
    }

    /// Stores a cleanup and lets go of those older than 90 days.
    pub fn add_cleanup(&self, report: &Report) -> io::Result<()> {
        self.write(&format!("reports/{}.json", report.at.format("%Y-%m-%dT%H-%M-%S")), report)?;
        let Some(oldest) = report.at.date_naive().checked_sub_days(Days::new(KEEP_DAYS)) else {
            return Ok(());
        };
        for (day, path) in self.cleanup_files() {
            if day < oldest {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }

    /// Only files named the way `add_cleanup` names them.
    fn cleanup_files(&self) -> Vec<(NaiveDate, PathBuf)> {
        let Ok(entries) = fs::read_dir(self.dir.join("reports")) else { return Vec::new() };
        let mut files: Vec<_> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let day = NaiveDate::parse_from_str(name.strip_suffix(".json")?.split('T').next()?, "%Y-%m-%d").ok()?;
                Some((day, entry.path()))
            })
            .collect();
        files.sort();
        files
    }

    /// Every stored cleanup, oldest first.
    pub fn cleanups(&self) -> Vec<Report> {
        self.cleanup_files().into_iter().filter_map(|(_, path)| serde_json::from_slice(&fs::read(path).ok()?).ok()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, day, hour, minute, 0).unwrap()
    }

    fn daily(handled_until: DateTime<Local>) -> Settings {
        Settings { folders: vec!["/code".into()], handled_until, ..Settings::default() }
    }

    #[test]
    fn runs_once_at_its_time() {
        assert!(!daily(at(16, 12, 0)).is_due(at(16, 12, 59)));
        assert!(daily(at(16, 12, 0)).is_due(at(16, 13, 0)));
        assert!(!daily(at(16, 13, 0)).is_due(at(16, 13, 1)));
    }

    #[test]
    fn a_missed_time_runs_on_wake_and_only_once() {
        let missed = daily(at(10, 13, 1));
        assert!(missed.is_due(at(16, 9, 0)));
        assert!(!daily(at(16, 9, 0)).is_due(at(16, 9, 1)));
    }

    #[test]
    fn turning_it_on_in_the_evening_does_not_clean_at_once() {
        assert!(!daily(at(16, 19, 0)).is_due(at(16, 19, 1)));
    }

    #[test]
    fn never_due_when_paused_or_without_folders() {
        assert!(!Settings { paused: true, ..daily(at(10, 0, 0)) }.is_due(at(16, 14, 0)));
        assert!(!Settings { folders: vec![], ..daily(at(10, 0, 0)) }.is_due(at(16, 14, 0)));
    }

    #[test]
    fn the_home_folder_and_anything_above_it_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        fs::create_dir_all(home.join("code")).unwrap();
        std::os::unix::fs::symlink(&home, home.join("code/loop")).unwrap();
        assert!(check_folder(&home, &home).is_err());
        assert!(check_folder(root.path(), &home).is_err());
        assert!(check_folder(Path::new("/"), &home).is_err());
        assert!(check_folder(&home.join("code/loop"), &home).is_err());
        assert!(check_folder(&home.join("code/.."), &home).is_err());
        assert!(check_folder(&home.join("code"), &home).is_ok());
    }

    #[test]
    fn keeps_ninety_days() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into()).unwrap();
        let report = |at| Report { at, settings: Settings::default(), problems: vec![], result: None };
        let now = at(16, 13, 0);
        store.add_cleanup(&report(now - Days::new(120))).unwrap();
        store.add_cleanup(&report(now - Days::new(80))).unwrap();
        store.add_cleanup(&report(now)).unwrap();
        assert_eq!(store.cleanups().len(), 2);
    }

    #[test]
    fn damaged_settings_are_an_error_not_a_fresh_start() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().into()).unwrap();
        assert!(store.settings().unwrap().is_none());
        fs::write(dir.path().join("settings.json"), "{").unwrap();
        assert!(store.settings().is_err());
    }
}
