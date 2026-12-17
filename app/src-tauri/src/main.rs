#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! A tray app around `shred.py`: it runs the script on a schedule, keeps its
//! reports and shows them.

mod engine;
mod report;
mod store;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use chrono::{DateTime, Local, NaiveDate, NaiveTime, TimeDelta};
use serde::{Deserialize, Serialize};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{include_image, AppHandle, Emitter, Manager, State, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

use engine::Mode;
use report::{Day, Summary};
use store::{Report, Settings, Store};

const LOOK_EVERY: TimeDelta = TimeDelta::hours(6);
const IDLE: Image<'_> = include_image!("icons/tray-idle.png");
const WORKING: Image<'_> = include_image!("icons/tray-working.png");
const WAITING: Image<'_> = include_image!("icons/tray-waiting.png");

struct Shredder {
    store: Store,
    scripts: PathBuf,
    home: PathBuf,
    settings: Mutex<Settings>,
    /// The newest run of either kind: how things stand now.
    look: Mutex<Option<Report>>,
    /// Problems with the app itself, from starting up.
    problems: Mutex<Vec<String>>,
    /// Set when the settings file is damaged: it is then never written over.
    read_only: Option<String>,
    /// Held while the script runs, so there is only ever one.
    run: Mutex<()>,
    working: AtomicBool,
    clean_asked: AtomicBool,
}

impl Shredder {
    fn settings(&self) -> Settings {
        self.settings.lock().unwrap().clone()
    }

    /// Changes the settings and stores them; on an error nothing changed.
    fn change(&self, edit: impl FnOnce(&mut Settings)) -> Result<(), String> {
        if let Some(why) = &self.read_only {
            return Err(why.clone());
        }
        let mut settings = self.settings.lock().unwrap();
        let mut changed = settings.clone();
        edit(&mut changed);
        self.store.save_settings(&changed)?;
        *settings = changed;
        Ok(())
    }
}

// ---- Running ----

fn run(app: &AppHandle, mode: Mode) {
    let shredder = app.state::<Shredder>();
    let _only_one = shredder.run.lock().unwrap();
    let settings = shredder.settings();
    if settings.folders.is_empty() {
        *shredder.look.lock().unwrap() = None;
        refresh(app);
        return;
    }
    shredder.working.store(true, Ordering::SeqCst);
    refresh(app);

    let outcome = engine::run(&shredder.scripts, &settings, mode);
    let report = Report { at: Local::now(), settings, problems: outcome.problems, result: outcome.result };
    let mut unsaved = shredder.store.save_look(&report).err();
    if mode == Mode::Clean {
        let before = shredder.store.cleanups().last().map(Summary::of).unwrap_or_default();
        unsaved = shredder.store.add_cleanup(&report).err().or(unsaved);
        // Kept in memory even if it can't be stored, or it would run again at once.
        shredder.settings.lock().unwrap().handled_until = report.at;
        let _ = shredder.change(|_| ());
        let notice = Summary::of(&report).notice(&before).or_else(|| report.problems.first().cloned());
        if let Some(body) = notice {
            let _ = app.notification().builder().title("AI Shredder").body(body).show();
        }
    }
    if let Some(error) = unsaved {
        shredder.problems.lock().unwrap().push(format!("The last report could not be stored: {error}."));
    }
    *shredder.look.lock().unwrap() = Some(report);
    shredder.working.store(false, Ordering::SeqCst);
    refresh(app);
}

fn look_soon(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || run(&app, Mode::Look));
}

/// Cleans once, however often it is asked for before it is done.
fn clean(app: &AppHandle) {
    let asked = &app.state::<Shredder>().clean_asked;
    if !asked.swap(true, Ordering::SeqCst) {
        run(app, Mode::Clean);
        asked.store(false, Ordering::SeqCst);
    }
}

fn clean_soon(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || clean(&app));
}

/// Wall-clock time is asked for every half minute, so a time that passed
/// while the computer slept is noticed right after it wakes.
fn keep_time(app: AppHandle) {
    std::thread::spawn(move || {
        run(&app, Mode::Look);
        loop {
            let shredder = app.state::<Shredder>();
            let looked = shredder.look.lock().unwrap().as_ref().map(|look| look.at);
            if shredder.settings().is_due(Local::now()) {
                clean(&app);
            } else if looked.is_some_and(|at| Local::now() - at > LOOK_EVERY) {
                run(&app, Mode::Look);
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

// ---- What the window can ask for ----

#[derive(Serialize)]
struct Look {
    at: DateTime<Local>,
    summary: Summary,
}

#[derive(Serialize)]
struct View {
    settings: Settings,
    home: PathBuf,
    today: NaiveDate,
    working: bool,
    problems: Vec<String>,
    look: Option<Look>,
    days: Vec<Day>,
}

#[tauri::command(async)]
fn view(shredder: State<Shredder>) -> View {
    let look = shredder.look.lock().unwrap().clone();
    let mut problems = shredder.problems.lock().unwrap().clone();
    problems.extend(look.iter().flat_map(|look| look.problems.clone()));
    View {
        settings: shredder.settings(),
        home: shredder.home.clone(),
        today: Local::now().date_naive(),
        working: shredder.working.load(Ordering::SeqCst),
        problems,
        look: look.map(|look| Look { at: look.at, summary: Summary::of(&look) }),
        days: report::days(&shredder.store.cleanups()),
    }
}

#[tauri::command]
fn clean_now(app: AppHandle) {
    clean_soon(&app);
}

/// The settings a form may change. Folders and trust have commands of their own.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Choices {
    at: String,
    older_than_days: u32,
    start_at_login: bool,
    include_external: bool,
    paused: bool,
}

#[tauri::command(async)]
fn save_choices(app: AppHandle, shredder: State<Shredder>, choices: Choices) -> Result<(), String> {
    NaiveTime::parse_from_str(&choices.at, "%H:%M").map_err(|_| "Enter a time of day, such as 13:00.")?;
    if choices.older_than_days < 1 {
        return Err("Leave alone at least the last 1 day: an agent that has just started looks finished.".into());
    }
    let before = shredder.settings();
    if choices.start_at_login != before.start_at_login {
        start_at_login(&app, choices.start_at_login)?;
    }
    shredder.change(|settings| {
        if settings.at != choices.at || settings.paused && !choices.paused {
            settings.handled_until = Local::now();
        }
        settings.at = choices.at;
        settings.older_than_days = choices.older_than_days;
        settings.start_at_login = choices.start_at_login;
        settings.include_external = choices.include_external;
        settings.paused = choices.paused;
    })?;
    let after = shredder.settings();
    if (before.older_than_days, before.include_external) != (after.older_than_days, after.include_external) {
        look_soon(&app);
    }
    refresh(&app);
    Ok(())
}

#[tauri::command(async)]
fn add_folder(app: AppHandle, window: tauri::WebviewWindow, shredder: State<Shredder>) -> Result<(), String> {
    let picked = app.dialog().file().set_parent(&window).set_title("Choose a folder your code is in").blocking_pick_folder();
    let Some(picked) = picked else { return Ok(()) };
    let folder = picked.into_path().map_err(|error| error.to_string())?;
    let folder = store::check_folder(&folder, &shredder.home)?;
    shredder.change(|settings| {
        if !settings.folders.contains(&folder) {
            settings.folders.push(folder);
            settings.handled_until = Local::now();
        }
    })?;
    look_soon(&app);
    Ok(())
}

#[tauri::command(async)]
fn remove_folder(app: AppHandle, shredder: State<Shredder>, folder: String) -> Result<(), String> {
    shredder.change(|settings| settings.folders.retain(|one| *one != folder))?;
    look_soon(&app);
    Ok(())
}

/// Trusts one repository, and only one the last look says it did not inspect.
#[tauri::command(async)]
fn trust(app: AppHandle, shredder: State<Shredder>, repo: String) -> Result<(), String> {
    let offered = shredder
        .look
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|look| Summary::of(look).waiting.iter().any(|item| item.can_trust && item.repo == repo));
    if !offered {
        return Err("That repository is not in the list any more.".into());
    }
    shredder.change(|settings| {
        if !settings.trusted.contains(&repo) {
            settings.trusted.push(repo);
        }
    })?;
    look_soon(&app);
    Ok(())
}

#[tauri::command(async)]
fn stop_trusting(app: AppHandle, shredder: State<Shredder>, repo: String) -> Result<(), String> {
    shredder.change(|settings| settings.trusted.retain(|one| *one != repo))?;
    look_soon(&app);
    Ok(())
}

/// Shows a kept item in the file manager; never opens it.
#[tauri::command(async)]
fn reveal(shredder: State<Shredder>, path: String) -> Result<(), String> {
    let listed = shredder
        .look
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|look| Summary::of(look).waiting.iter().any(|item| item.path.as_ref() == Some(&path)));
    let path = Path::new(&path);
    if !listed || !path.is_absolute() || !path.exists() {
        return Err("That folder is not there any more.".into());
    }
    let mut command = if cfg!(target_os = "macos") {
        let mut open = std::process::Command::new("/usr/bin/open");
        open.arg("-R").arg(path);
        open
    } else {
        let mut open = std::process::Command::new("xdg-open");
        open.arg(path.parent().unwrap_or(path));
        open
    };
    command.status().map(|_| ()).map_err(|error| format!("The folder could not be shown: {error}."))
}

// ---- Tray ----

fn last_cleanup(days: &[Day], today: NaiveDate) -> String {
    let Some(day) = days.first() else { return "No cleanup yet".into() };
    let when = if day.day == today { "Today".to_string() } else { day.day.format("%-d %b").to_string() };
    let what = match (&day.brief, day.problems.first()) {
        (Some(brief), _) => brief.as_str(),
        (None, Some(_)) => "could not finish",
        (None, None) => "nothing to remove",
    };
    format!("{when} {}: {what}", day.last.format("%H:%M"))
}

fn tray_menu(app: &AppHandle) -> tauri::Result<(Menu<tauri::Wry>, Image<'static>, String)> {
    let shredder = app.state::<Shredder>();
    let settings = shredder.settings();
    let working = shredder.working.load(Ordering::SeqCst);
    let (waiting, problems) = match &*shredder.look.lock().unwrap() {
        Some(look) => (Summary::of(look).waiting.len(), look.problems.len()),
        None => (0, 0),
    };
    let problems = problems + shredder.problems.lock().unwrap().len();
    let status = if working {
        "Working…".to_string()
    } else if problems > 0 {
        "Something needs fixing".into()
    } else if settings.folders.is_empty() {
        "No folders chosen yet".into()
    } else if waiting > 0 {
        format!("{waiting} {} waiting for you", if waiting == 1 { "thing is" } else { "things are" })
    } else {
        "Nothing is waiting for you".into()
    };
    let last = last_cleanup(&report::days(&shredder.store.cleanups()), Local::now().date_naive());
    let pause = if settings.paused { "Resume daily cleaning" } else { "Pause daily cleaning" };
    let item = |id: &str, text: &str, enabled: bool| MenuItem::with_id(app, id, text, enabled, None::<&str>);
    let menu = Menu::with_items(
        app,
        &[
            &item("last", &last, false)?,
            &item("status", &status, false)?,
            &PredefinedMenuItem::separator(app)?,
            &item("clean", "Clean now", !working && !settings.folders.is_empty())?,
            &item("pause", pause, true)?,
            &PredefinedMenuItem::separator(app)?,
            &item("report", "Open report", true)?,
            &item("settings", "Settings…", true)?,
            &PredefinedMenuItem::separator(app)?,
            &item("quit", "Quit AI Shredder", true)?,
        ],
    )?;
    let icon = if working {
        WORKING
    } else if waiting + problems > 0 {
        WAITING
    } else {
        IDLE
    };
    Ok((menu, icon, format!("AI Shredder: {status}")))
}

/// Brings the tray and the window up to date.
fn refresh(app: &AppHandle) {
    if let (Some(tray), Ok((menu, icon, tooltip))) = (app.tray_by_id("main"), tray_menu(app)) {
        let _ = tray.set_menu(Some(menu));
        let _ = tray.set_icon_templated(Some(icon));
        let _ = tray.set_tooltip(Some(tooltip));
    }
    let _ = app.emit("changed", ());
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "clean" => clean_soon(app),
        "pause" => {
            let changed = app.state::<Shredder>().change(|settings| {
                settings.paused = !settings.paused;
                settings.handled_until = Local::now();
            });
            if changed.is_err() {
                open_window(app, "report");
            }
            refresh(app);
        }
        "report" | "settings" => open_window(app, id),
        "quit" => {
            // A cleanup that is under way is finished and recorded first.
            let app = app.clone();
            std::thread::spawn(move || {
                let shredder = app.state::<Shredder>();
                let _done = shredder.run.lock().unwrap();
                app.exit(0);
            });
        }
        _ => {}
    }
}

fn open_window(app: &AppHandle, page: &str) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit("open", page);
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

// ---- Starting ----

/// Only an installed app may start at login: the system remembers the path.
fn start_at_login(app: &AppHandle, on: bool) -> Result<(), String> {
    let installed = std::env::current_exe().is_ok_and(|path| path.components().any(|part| part.as_os_str() == "Applications"));
    if cfg!(target_os = "macos") && !installed {
        return if on { Err("Move AI Shredder to your Applications folder first, then it can start at login.".into()) } else { Ok(()) };
    }
    let login = app.autolaunch();
    if login.is_enabled().unwrap_or(false) == on {
        return Ok(());
    }
    if on { login.enable() } else { login.disable() }.map_err(|error| format!("Starting at login could not be changed: {error}."))
}

/// Takes the daily run over from `schedule.py`, so it never runs twice. If
/// that fails, the app's own schedule is paused and the person is told.
fn take_over(scripts: &Path, home: &Path, store: &Store, settings: &mut Settings) -> Vec<String> {
    let Some(old) = engine::old_schedule(home) else { return Vec::new() };
    let mut problems = Vec::new();
    let Some(old) = old else {
        settings.paused = true;
        return vec!["An older daily schedule is on, but its folders can't be read. Daily cleaning here is paused. Run schedule.py remove, then resume it.".into()];
    };
    if settings.folders.is_empty() {
        for folder in &old.folders {
            match store::check_folder(Path::new(folder), home) {
                Ok(folder) => settings.folders.push(folder),
                Err(why) => problems.push(why),
            }
        }
        settings.at = old.at.unwrap_or_else(|| settings.at.clone());
        settings.older_than_days = old.older_than_days;
        settings.handled_until = Local::now();
    }
    // Its folders are stored here before the old job goes.
    if let Err(why) = store.save_settings(settings).and_then(|()| engine::remove_old_schedule(scripts, home)) {
        settings.paused = true;
        problems.push(format!("{why} Daily cleaning here is paused until then."));
    }
    problems
}

fn load(app: &AppHandle) -> Result<Shredder, Box<dyn std::error::Error>> {
    let home = app.path().home_dir()?;
    let scripts = app.path().resource_dir()?.join("scripts");
    let store = Store::new(home.join(".ai-shredder"))?;
    let (mut settings, read_only) = match store.settings() {
        Ok(settings) => (settings.unwrap_or_default(), None),
        Err(why) => (Settings::default(), Some(why)),
    };
    let mut problems: Vec<String> = read_only.iter().cloned().collect();
    if read_only.is_none() {
        problems.extend(take_over(&scripts, &home, &store, &mut settings));
        store.save_settings(&settings)?;
        if let Err(why) = start_at_login(app, settings.start_at_login) {
            eprintln!("{why}");
        }
    }
    Ok(Shredder {
        look: Mutex::new(store.look()),
        store,
        scripts,
        home,
        settings: Mutex::new(settings),
        problems: Mutex::new(problems),
        read_only,
        run: Mutex::new(()),
        working: AtomicBool::new(false),
        clean_asked: AtomicBool::new(false),
    })
}

fn main() {
    tauri::Builder::default()
        // First, as its documentation asks: a second start only shows the window.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| open_window(app, "report")))
        .plugin(tauri_plugin_autostart::init(tauri_plugin_autostart::MacosLauncher::LaunchAgent, Some(vec!["--at-login"])))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![view, clean_now, save_choices, add_folder, remove_folder, trust, stop_trusting, reveal])
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);
            let handle = app.handle();
            app.manage(load(handle)?);
            let (menu, icon, tooltip) = tray_menu(handle)?;
            TrayIconBuilder::with_id("main")
                .icon_templated(icon)
                .tooltip(tooltip)
                .menu(&menu)
                .show_menu_on_left_click(true)
                .on_menu_event(|app, event| on_menu(app, event.id().as_ref()))
                .build(app)?;
            if !std::env::args().any(|arg| arg == "--at-login") {
                open_window(handle, "report");
            }
            keep_time(handle.clone());
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window leaves the app in the tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .build(tauri::generate_context!())
        .expect("AI Shredder could not start")
        .run(|_app, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                open_window(_app, "report");
            }
        });
}
