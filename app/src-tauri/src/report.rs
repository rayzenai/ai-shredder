//! Turns the script's JSON into what the tray and the window show.

use std::collections::BTreeSet;

use chrono::{DateTime, Local, NaiveDate};
use serde::Serialize;
use serde_json::Value;

use crate::store::Report;

#[derive(Clone, Serialize, PartialEq, Debug)]
pub struct Item {
    /// "worktree", "record", "branch", "folder" or "repository".
    pub kind: &'static str,
    pub repo: String,
    pub name: String,
    /// Where it is on disk, when it is.
    pub path: Option<String>,
    pub size: u64,
    pub why: String,
    /// The repository was not looked into, and trusting it would change that.
    pub can_trust: bool,
}

#[derive(Clone, Serialize, Default)]
pub struct Summary {
    pub removed: Vec<Item>,
    /// Called safe, but still there after the cleanup tried.
    pub failed: Vec<Item>,
    /// Kept, and only a person can decide.
    pub waiting: Vec<Item>,
    /// Finished, but in another app's folder.
    pub external: Vec<Item>,
    /// Kept for now: worked in too recently, or an agent is still in it.
    pub busy: usize,
    /// Finished, and goes at the next cleanup.
    pub next: usize,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

pub fn summarize(result: &Value) -> Summary {
    let mut summary = Summary::default();
    for report in list(&result["repositories"]) {
        let repo = text(&report["repo"]);
        if let Some(why) = report["skipped"].as_str() {
            summary.waiting.push(Item {
                kind: "repository",
                name: repo.clone(),
                path: Some(repo.clone()),
                repo,
                size: 0,
                why: format!("not inspected: {why}"),
                can_trust: true,
            });
            continue;
        }
        let mut place = |item: Item, action: &str, done: &Value| match (action, done.as_bool()) {
            ("remove" | "prune" | "delete", Some(true)) => summary.removed.push(item),
            ("remove" | "prune" | "delete", Some(false)) => summary.failed.push(item),
            ("remove" | "prune" | "delete", None) => summary.next += 1,
            ("external", _) => summary.external.push(item),
            // The script gives its reasons as text only; a test below runs
            // the real script and fails if these two ever change.
            _ if item.why.ends_with("worked in too recently") || item.why.starts_with("locked: ") => summary.busy += 1,
            _ => summary.waiting.push(item),
        };
        for tree in list(&report["worktrees"]) {
            let action = text(&tree["action"]);
            let why = text(&tree["why"]);
            let path = text(&tree["path"]);
            let item = Item {
                kind: if action == "prune" { "record" } else { "worktree" },
                repo: repo.clone(),
                name: tree["branch"].as_str().unwrap_or(&path).to_string(),
                path: Some(path),
                size: tree["size"].as_u64().unwrap_or(0),
                can_trust: why.starts_with("not inspected: "),
                why,
            };
            place(item, &action, &tree["done"]);
        }
        for (kind, key) in [("branch", "branches"), ("folder", "junk")] {
            for entry in list(&report[key]) {
                let path = entry["path"].as_str().map(str::to_string);
                let item = Item {
                    kind,
                    repo: repo.clone(),
                    name: path.clone().unwrap_or_else(|| text(&entry["name"])),
                    path,
                    size: entry["size"].as_u64().unwrap_or(0),
                    why: text(&entry["why"]),
                    can_trust: false,
                };
                place(item, &text(&entry["action"]), &entry["done"]);
            }
        }
    }
    summary
}

impl Summary {
    pub fn of(report: &Report) -> Summary {
        report.result.as_ref().map(summarize).unwrap_or_default()
    }

    /// "19 branches, 7 folders, 38 MB", or None when nothing was removed.
    pub fn brief(&self) -> Option<String> {
        let count = |kinds: &[&str]| self.removed.iter().filter(|item| kinds.contains(&item.kind)).count();
        let mut parts = Vec::new();
        for (number, one, many) in [
            (count(&["branch"]), "branch", "branches"),
            (count(&["worktree", "folder"]), "folder", "folders"),
            (count(&["record"]), "old record", "old records"),
        ] {
            if number > 0 {
                parts.push(format!("{number} {}", if number == 1 { one } else { many }));
            }
        }
        let size: u64 = self.removed.iter().map(|item| item.size).sum();
        if size > 0 {
            parts.push(human(size));
        }
        (!parts.is_empty()).then(|| parts.join(", "))
    }

    fn waiting_keys(&self) -> BTreeSet<(&str, &str)> {
        self.waiting.iter().map(|item| (item.repo.as_str(), item.name.as_str())).collect()
    }

    /// What to say after a cleanup: nothing when it changed nothing.
    pub fn notice(&self, before: &Summary) -> Option<String> {
        let new = self.waiting_keys().difference(&before.waiting_keys()).count();
        let mut parts: Vec<String> = self.brief().map(|brief| format!("Removed {brief}.")).into_iter().collect();
        if new > 0 {
            parts.push(format!("{new} new {} waiting for you.", if new == 1 { "thing is" } else { "things are" }));
        }
        if !self.failed.is_empty() {
            parts.push(format!("{} could not be removed.", self.failed.len()));
        }
        (!parts.is_empty()).then(|| parts.join(" "))
    }
}

pub fn human(size: u64) -> String {
    let mut value = size as f64 / 1024.0;
    for unit in ["KB", "MB"] {
        if value < 1024.0 {
            return format!("{value:.0} {unit}");
        }
        value /= 1024.0;
    }
    format!("{value:.1} GB")
}

/// All the cleanups of one day, as one report.
#[derive(Serialize)]
pub struct Day {
    pub day: NaiveDate,
    pub last: DateTime<Local>,
    pub runs: usize,
    pub brief: Option<String>,
    pub problems: Vec<String>,
    /// Removed over the whole day; everything else as the last run left it.
    pub summary: Summary,
}

/// Newest day first. Expects the cleanups oldest first.
pub fn days(cleanups: &[Report]) -> Vec<Day> {
    let mut days: Vec<Day> = Vec::new();
    for report in cleanups {
        let mut summary = Summary::of(report);
        let mut runs = 1;
        if days.last().is_some_and(|last| last.day == report.at.date_naive()) {
            let earlier = days.pop().expect("just looked at it");
            summary.removed.splice(0..0, earlier.summary.removed);
            runs += earlier.runs;
        }
        days.push(Day {
            day: report.at.date_naive(),
            last: report.at,
            runs,
            brief: summary.brief(),
            problems: report.problems.clone(),
            summary,
        });
    }
    days.reverse();
    days
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{self, Mode};
    use crate::store::Settings;
    use std::fs;
    use std::path::Path;
    use std::process::Command;

    fn sh(dir: &Path, script: &str) {
        let done = Command::new("/bin/sh").args(["-ec", script]).current_dir(dir).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    }

    /// The brief's own check: through the app's path to the real script, a
    /// dirty, an unmerged and a just-created worktree all survive a cleanup,
    /// and only the finished one goes.
    #[test]
    fn a_cleanup_removes_only_what_is_finished() {
        let root = tempfile::tempdir().unwrap();
        let code = root.path().canonicalize().unwrap().join("code");
        fs::create_dir_all(code.join("odd")).unwrap();
        sh(
            &code,
            "export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@t GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@t
             git init -q -b main repo; git init -q odd; git -C odd config filter.x.clean cat
             cd repo; git commit -q --allow-empty -m first
             for name in done dirty unmerged fresh locked; do git worktree add -q -b claude/$name ../../code/trees/$name; done
             echo work > ../trees/dirty/file
             git -C ../trees/unmerged commit -q --allow-empty -m work
             git worktree lock --reason mine ../trees/locked
             git branch claude/merged; git branch my-own
             for name in done dirty unmerged locked; do
               touch -t 202601010000 .git/worktrees/$name/HEAD .git/worktrees/$name/index .git/worktrees/$name/logs/HEAD ../trees/$name
             done",
        );
        let settings = Settings { folders: vec![code.display().to_string()], ..Settings::default() };
        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");

        let look = engine::run(&scripts, &settings, Mode::Look);
        assert_eq!(look.problems, Vec::<String>::new());
        let look = summarize(&look.result.unwrap());
        assert!(look.removed.is_empty() && look.next >= 2);
        assert!(code.join("trees/done").exists(), "a look changes nothing");

        let clean = summarize(&engine::run(&scripts, &settings, Mode::Clean).result.unwrap());
        assert!(!code.join("trees/done").exists());
        for kept in ["dirty", "unmerged", "fresh", "locked"] {
            assert!(code.join("trees").join(kept).exists(), "{kept} must survive");
        }
        let names = |items: &[Item]| items.iter().map(|item| item.name.clone()).collect::<BTreeSet<_>>();
        assert_eq!(names(&clean.removed), BTreeSet::from(["claude/done".into(), "claude/merged".into()]));
        assert_eq!(
            names(&clean.waiting),
            BTreeSet::from(["claude/dirty".into(), "claude/unmerged".into(), code.join("odd").display().to_string()])
        );
        assert_eq!(clean.busy, 2, "the fresh and the locked one");
        assert!(clean.waiting.iter().find(|item| item.kind == "repository").unwrap().can_trust);
        sh(&code.join("repo"), "git rev-parse -q --verify my-own && git rev-parse -q --verify claude/unmerged");
    }

    fn removed(kind: &'static str, size: u64) -> Item {
        Item { kind, repo: "/r".into(), name: "n".into(), path: None, size, why: String::new(), can_trust: false }
    }

    #[test]
    fn the_brief_reads_like_a_sentence() {
        let summary =
            Summary { removed: vec![removed("branch", 0), removed("folder", 38 << 20), removed("worktree", 0)], ..Summary::default() };
        assert_eq!(summary.brief().unwrap(), "1 branch, 2 folders, 38 MB");
        assert_eq!(Summary::default().brief(), None);
    }

    #[test]
    fn a_run_that_changed_nothing_says_nothing() {
        let waiting = Summary { waiting: vec![removed("worktree", 0)], ..Summary::default() };
        assert_eq!(waiting.notice(&waiting), None);
        assert_eq!(waiting.notice(&Summary::default()).unwrap(), "1 new thing is waiting for you.");
    }

    #[test]
    fn a_day_adds_up_its_cleanups() {
        let result = |name: &str| {
            serde_json::json!({"repositories": [{"repo": "/r", "skipped": null, "worktrees": [], "junk": [],
            "branches": [{"name": name, "action": "delete", "why": "merged", "done": true}]}]})
        };
        let report = |name| Report { at: Local::now(), settings: Settings::default(), problems: vec![], result: Some(result(name)) };
        let days = days(&[report("claude/a"), report("claude/b")]);
        assert_eq!((days.len(), days[0].runs), (1, 2));
        assert_eq!(days[0].brief.as_deref(), Some("2 branches"));
    }
}
