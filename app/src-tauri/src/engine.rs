//! Runs the bundled `shred.py`. Every decision about what may go, and every
//! deletion, is the script's: nothing here looks inside a repository.

use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use crate::store::Settings;

/// A menu bar app gets a bare PATH; git may live in one of these.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin:/opt/homebrew/bin:/usr/local/bin";

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Look,
    Clean,
}

/// What one run of the script came to.
pub struct Outcome {
    pub result: Option<Value>,
    /// Things the person has to put right, in plain words.
    pub problems: Vec<String>,
}

fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env("PATH", PATH);
    command
}

fn succeeds(program: &str, args: &[&str]) -> bool {
    command(program).args(args).output().is_ok_and(|done| done.status.success())
}

/// The Python to use, or what is missing. On macOS `/usr/bin/python3` and
/// `/usr/bin/git` are stand-ins that open an installer when the Command Line
/// Tools are absent, so that is asked first.
pub fn find_python() -> Result<String, String> {
    let install = if cfg!(target_os = "macos") {
        "Open Terminal and run: xcode-select --install"
    } else {
        "Install it with your system's package manager."
    };
    let has_tools = !cfg!(target_os = "macos") || succeeds("/usr/bin/xcode-select", &["-p"]);
    if !has_tools || !succeeds("git", &["--version"]) {
        return Err(format!("Git is not installed, so nothing can be checked or cleaned. {install}"));
    }
    ["/usr/bin/python3", "/opt/homebrew/bin/python3", "/usr/local/bin/python3"]
        .into_iter()
        .find(|program| succeeds(program, &["-I", "-c", "import sys; sys.exit(sys.version_info < (3, 9))"]))
        .map(str::to_string)
        .ok_or_else(|| format!("Python 3.9 or newer is not installed, so nothing can be checked or cleaned. {install}"))
}

/// The script's arguments. A clean always leaves recent work alone, whoever
/// asked for it, and a look uses the same rule so both give the same answer.
pub fn arguments(settings: &Settings, folders: &[PathBuf], mode: Mode) -> Vec<String> {
    let mut args: Vec<String> = folders.iter().map(|folder| folder.display().to_string()).collect();
    args.push("--json".into());
    args.push("--older-than".into());
    args.push(settings.older_than_days.max(1).to_string());
    if settings.include_external {
        args.push("--include-external".into());
    }
    for repo in &settings.trusted {
        args.push("--trust".into());
        args.push(repo.clone());
    }
    if mode == Mode::Clean {
        args.push("--apply".into());
    }
    args
}

/// The folders that can be read now, and a sentence for each that can't.
/// The script passes over an unreadable folder in silence, which would look
/// like a clean one.
fn readable(folders: &[String]) -> (Vec<PathBuf>, Vec<String>) {
    let mut good = Vec::new();
    let mut problems = Vec::new();
    for folder in folders {
        match std::fs::read_dir(folder) {
            Ok(_) => good.push(PathBuf::from(folder)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                problems.push(format!("{folder} no longer exists. Remove it in Settings."));
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied && cfg!(target_os = "macos") => {
                problems.push(format!(
                    "macOS does not let AI Shredder read {folder}. Allow it in System Settings, Privacy & Security, Files and Folders."
                ));
            }
            Err(error) => problems.push(format!("{folder} can't be read: {error}.")),
        }
    }
    (good, problems)
}

pub fn run(scripts: &Path, settings: &Settings, mode: Mode) -> Outcome {
    let (folders, mut problems) = readable(&settings.folders);
    if folders.is_empty() {
        return Outcome { result: None, problems };
    }
    let python = match find_python() {
        Ok(python) => python,
        Err(missing) => {
            problems.push(missing);
            return Outcome { result: None, problems };
        }
    };
    let done = command(&python).arg("-I").arg(scripts.join("shred.py")).args(arguments(settings, &folders, mode)).output();
    let result = match done {
        Err(error) => {
            problems.push(format!("The cleanup could not start: {error}."));
            None
        }
        // It exits 1 when something could not be removed, with a full report.
        Ok(done) => serde_json::from_slice(&done.stdout).ok().or_else(|| {
            let said = String::from_utf8_lossy(&done.stderr);
            let last = said.lines().last().unwrap_or("no reason given");
            problems.push(format!("The cleanup stopped early: {last}"));
            None
        }),
    };
    Outcome { result, problems }
}

/// A daily run set up by `schedule.py`: its folders, time and minimum age.
#[derive(Debug, PartialEq)]
pub struct OldSchedule {
    pub folders: Vec<String>,
    pub at: Option<String>,
    pub older_than_days: u32,
}

/// Reads the shell line `schedule.py` writes:
/// `echo; date '...'; python3 .../shred.py FOLDER... --apply --older-than N`
fn parse_shell_line(line: &str, at: Option<String>) -> Option<OldSchedule> {
    let words = shlex::split(line)?;
    let start = words.iter().position(|word| word.ends_with("/shred.py"))? + 1;
    let end = start + words[start..].iter().position(|word| word == "--apply")?;
    let days =
        words[end..].iter().skip_while(|word| *word != "--older-than").nth(1).and_then(|days| days.parse::<f64>().ok()).unwrap_or(1.0);
    Some(OldSchedule { folders: words[start..end].to_vec(), at, older_than_days: days.ceil().max(1.0) as u32 })
}

fn clock(hour: u64, minute: u64) -> Option<String> {
    (hour < 24 && minute < 60).then(|| format!("{hour:02}:{minute:02}"))
}

fn parse_plist_json(plist: &Value) -> Option<OldSchedule> {
    let when = &plist["StartCalendarInterval"];
    let at = clock(when["Hour"].as_u64().unwrap_or(0), when["Minute"].as_u64().unwrap_or(0));
    parse_shell_line(plist["ProgramArguments"][2].as_str()?, at)
}

fn parse_cron_line(entry: &str) -> Option<OldSchedule> {
    let words = shlex::split(entry)?;
    let at = clock(words.get(1)?.parse().ok()?, words.first()?.parse().ok()?);
    let line = words.iter().skip_while(|word| *word != "-c").nth(1)?;
    parse_shell_line(line, at)
}

const OLD_LABEL: &str = "com.rayzenai.ai-shredder";

/// The `schedule.py` job when there is one: `Some(None)` is a job that is
/// there but can't be read.
pub fn old_schedule(home: &Path) -> Option<Option<OldSchedule>> {
    if cfg!(target_os = "macos") {
        let plist = home.join(format!("Library/LaunchAgents/{OLD_LABEL}.plist"));
        if !plist.exists() {
            return None;
        }
        let json = command("/usr/bin/plutil").args(["-convert", "json", "-o", "-"]).arg(&plist).output().ok();
        let parsed = json.and_then(|done| serde_json::from_slice::<Value>(&done.stdout).ok());
        return Some(parsed.and_then(|plist| parse_plist_json(&plist)));
    }
    let table = command("crontab").arg("-l").output().ok()?;
    let table = String::from_utf8_lossy(&table.stdout).into_owned();
    let entry = table.lines().find(|line| line.contains(&format!("# {OLD_LABEL}")))?;
    Some(parse_cron_line(entry))
}

/// Turns the old job off with its own script, then looks that it is gone.
pub fn remove_old_schedule(scripts: &Path, home: &Path) -> Result<(), String> {
    let python = find_python()?;
    let _ = command(&python).arg("-I").arg(scripts.join("schedule.py")).arg("remove").output();
    if old_schedule(home).is_some() {
        return Err("The older daily schedule could not be turned off. Run: schedule.py remove".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings { older_than_days: 0, ..Settings::default() }
    }

    #[test]
    fn every_clean_leaves_recent_work_alone() {
        let args = arguments(&settings(), &[PathBuf::from("/code")], Mode::Clean);
        assert_eq!(args, ["/code", "--json", "--older-than", "1", "--apply"]);
    }

    #[test]
    fn a_look_never_applies_and_extras_are_off_by_default() {
        let args = arguments(&settings(), &[PathBuf::from("/code")], Mode::Look);
        assert_eq!(args, ["/code", "--json", "--older-than", "1"]);
    }

    #[test]
    fn reads_the_job_schedule_py_wrote_for_launchd() {
        let plist = serde_json::json!({
            "StartCalendarInterval": {"Hour": 9, "Minute": 5},
            "ProgramArguments": ["/bin/sh", "-c", "echo; date '+== %Y-%m-%d %H:%M'; /usr/bin/python3 /x/shred.py '/Users/a/my code' /Users/a/work --apply --older-than 2.5"],
        });
        assert_eq!(
            parse_plist_json(&plist),
            Some(OldSchedule {
                folders: vec!["/Users/a/my code".into(), "/Users/a/work".into()],
                at: Some("09:05".into()),
                older_than_days: 3,
            })
        );
    }

    #[test]
    fn reads_the_job_schedule_py_wrote_for_cron() {
        let line = "echo; date '+== %Y-%m-%d %H:%M'; /usr/bin/python3 /x/shred.py '/home/a/my code' --apply --older-than 1";
        let quoted = shlex::try_quote(line).unwrap();
        let entry = format!("30 13 * * * PATH=/usr/bin /bin/sh -c {quoted} >> /home/a/.ai-shredder/log 2>&1 # {OLD_LABEL}");
        let old = parse_cron_line(&entry).unwrap();
        assert_eq!((old.folders, old.at), (vec!["/home/a/my code".to_string()], Some("13:30".to_string())));
    }

    #[test]
    fn a_folder_that_cannot_be_read_is_said_not_skipped() {
        let settings = Settings { folders: vec!["/no/such/folder".into()], ..Settings::default() };
        let outcome = run(Path::new("/nowhere"), &settings, Mode::Look);
        assert!(outcome.result.is_none());
        assert!(outcome.problems[0].contains("/no/such/folder no longer exists"));
    }
}
