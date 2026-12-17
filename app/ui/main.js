// Names of repositories, branches and folders come from places nobody
// vetted: they only ever reach the page as text, through `el` and `plain`.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

let state = null;
let page = "report";
let openDay = null;
let asking = null; // The repository whose "trust" question is open.
let lastShown = null;

// Characters that are invisible or reverse the text around them could make
// one name look like another.
const plain = (text) => String(text).replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu, "?");

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key in node) node[key] = value;
    else node.setAttribute(key, value);
  }
  node.append(...children.flat().filter((child) => child != null && child !== false).map((child) => (child instanceof Node ? child : plain(child))));
  return node;
}

const short = (path) => (path === state.home || path.startsWith(state.home + "/") ? "~" + path.slice(state.home.length) : path);
const plural = (count, one, many) => `${count} ${count === 1 ? one : many}`;
const time = (stamp) => new Date(stamp).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
const dayName = (day) => new Date(`${day}T12:00`).toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" });

function size(bytes) {
  if (!bytes) return "";
  const units = ["KB", "MB", "GB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < 2) {
    value /= 1024;
    unit += 1;
  }
  return `${value.toFixed(unit === 2 ? 1 : 0)} ${units[unit]}`;
}

async function ask(command, args) {
  const error = document.getElementById("error");
  error.hidden = true;
  try {
    await invoke(command, args);
  } catch (why) {
    error.textContent = plain(why);
    error.hidden = false;
  }
  await load();
}

// ---- Pieces ----

/** One strip for each thing removed: the sheet is cut as often as that. */
function strips(count, fresh) {
  const row = el("div", { className: fresh ? "strips fresh" : "strips", ariaHidden: "true" });
  for (let i = 0; i < Math.min(count, 48); i += 1) {
    const strip = el("i");
    strip.style.height = `${26 + ((i * 37) % 23)}px`;
    row.append(strip);
  }
  return row;
}

function sheet(title, lines, count, fresh) {
  return el(
    "section",
    { className: "brief" },
    el("div", { className: count ? "sheet cut" : "sheet" }, el("h1", {}, title), lines.map((line) => el("p", {}, line))),
    count ? strips(count, fresh) : null,
  );
}

function byRepo(items) {
  const groups = new Map();
  for (const item of items) {
    if (!groups.has(item.repo)) groups.set(item.repo, []);
    groups.get(item.repo).push(item);
  }
  return groups;
}

function trustQuestion(repo) {
  if (asking !== repo) {
    return el("button", { onclick: () => { asking = repo; draw(); } }, "Trust this repository…");
  }
  return el(
    "div",
    { className: "question" },
    el("p", {}, "Its settings can make git run programs on this Mac when it is checked. Trust it only if it is yours."),
    el("button", { className: "main", onclick: () => { asking = null; ask("trust", { repo }); } }, "Trust"),
    el("button", { onclick: () => { asking = null; draw(); } }, "Cancel"),
  );
}

function itemList(items, live) {
  return [...byRepo(items)].map(([repo, group]) =>
    el(
      "section",
      { className: "repo" },
      el("h3", {}, short(repo)),
      el(
        "ul",
        {},
        group.map((item) =>
          el(
            "li",
            {},
            el(
              "div",
              { className: "what" },
              item.kind !== "repository" && el("strong", {}, short(item.name)),
              el("span", { className: "why" }, item.why.charAt(0).toUpperCase() + item.why.slice(1)),
            ),
            el("span", { className: "size" }, size(item.size)),
            live && item.path && el("button", { onclick: () => ask("reveal", { path: item.path }) }, "Show folder"),
          ),
        ),
      ),
      live && group.some((item) => item.can_trust) && trustQuestion(repo),
    ),
  );
}

function kept(summary, live) {
  const total = summary.external.reduce((sum, item) => sum + item.size, 0);
  return [
    summary.failed.length > 0 && [el("h2", {}, "Could not be removed"), itemList(summary.failed, false)],
    el("h2", {}, live ? "Waiting for you" : "Was waiting for you"),
    summary.waiting.length
      ? itemList(summary.waiting, live)
      : el("p", { className: "quiet" }, "Nothing. Every worktree is either finished or still in use."),
    summary.busy > 0 && el("p", { className: "quiet" }, `${plural(summary.busy, "worktree", "worktrees")} left alone: still in use, or worked in too recently.`),
    summary.external.length > 0 &&
      el("p", { className: "quiet" }, `${plural(summary.external.length, "finished worktree", "finished worktrees")} (${size(total)}) in another app's folder, left alone. Settings can include them.`),
  ];
}

function problems(list) {
  return list.length > 0 && el("section", { className: "problems", role: "alert" }, el("h2", {}, "Needs fixing"), list.map((line) => el("p", {}, line)));
}

// ---- Pages ----

function todayPage() {
  const { settings, look, today } = state;
  if (!settings.folders.length) {
    return [
      problems(state.problems),
      sheet("Choose the folders your code is in", ["AI Shredder looks for finished agent worktrees and merged agent branches there, and removes them every day. Anything with unsaved or unmerged work stays."], 0),
      el("button", { className: "main", onclick: () => ask("add_folder") }, "Choose a folder…"),
    ];
  }
  const day = state.days.find((one) => one.day === today);
  const next = settings.paused ? "Daily cleaning is paused." : `Cleans every day at ${settings.at}.`;
  const ready = look?.summary.next ? `${plural(look.summary.next, "finished thing goes", "finished things go")} at the next cleanup.` : null;
  const fresh = day && lastShown !== null && lastShown !== day.last;
  lastShown = day ? day.last : "";
  const title = day ? (day.brief ? `Removed ${day.brief}` : day.problems.length ? "The last cleanup could not finish" : "Nothing needed removing today") : "No cleanup yet today";
  const ran = day && `${day.runs > 1 ? `${day.runs} cleanups, the last` : "Cleaned"} at ${time(day.last)}.`;
  return [
    problems(state.problems),
    sheet(state.working ? "Checking your folders…" : title, [[ran, next, ready].filter(Boolean).join(" ")], day ? day.summary.removed.length : 0, fresh),
    look && kept(look.summary, true),
    day?.summary.removed.length > 0 && el("details", {}, el("summary", {}, "What was removed today"), itemList(day.summary.removed, false)),
  ];
}

function historyPage() {
  const day = state.days.find((one) => one.day === openDay);
  if (day) {
    return [
      el("button", { onclick: () => { openDay = null; draw(); } }, "Back to all days"),
      problems(day.problems),
      sheet(day.brief ? `Removed ${day.brief}` : "Nothing needed removing", [`${dayName(day.day)}, ${time(day.last)}`], day.summary.removed.length),
      day.summary.removed.length > 0 && [el("h2", {}, "Removed"), itemList(day.summary.removed, false)],
      kept(day.summary, false),
    ];
  }
  if (!state.days.length) return el("p", { className: "quiet" }, "Each day's cleanup will be listed here, for 90 days.");
  return el(
    "ul",
    { className: "days" },
    state.days.map((one) =>
      el(
        "li",
        {},
        el(
          "button",
          { onclick: () => { openDay = one.day; draw(); } },
          el("strong", {}, one.day === state.today ? "Today" : dayName(one.day)),
          el("span", {}, one.brief ?? (one.problems.length ? "Could not finish" : "Nothing to remove")),
        ),
      ),
    ),
  );
}

function settingsPage() {
  const { settings } = state;
  const save = (change) =>
    ask("save_choices", {
      choices: {
        at: settings.at,
        olderThanDays: settings.older_than_days,
        startAtLogin: settings.start_at_login,
        includeExternal: settings.include_external,
        paused: settings.paused,
        ...change,
      },
    });
  const box = (label, checked, change, note) =>
    el("label", { className: "row" }, el("input", { type: "checkbox", checked, onchange: (event) => save(change(event.target.checked)) }), el("span", {}, label, note && el("small", {}, note)));
  const paths = (list, command, key, action) =>
    el("ul", { className: "paths" }, list.map((path) => el("li", {}, el("span", {}, short(path)), el("button", { onclick: () => ask(command, { [key]: path }) }, action))));

  return [
    problems(state.problems),
    el("h2", {}, "Folders to clean"),
    settings.folders.length ? paths(settings.folders, "remove_folder", "folder", "Remove") : el("p", { className: "quiet" }, "None yet. Nothing is cleaned until you choose one."),
    el("button", { onclick: () => ask("add_folder") }, "Add a folder…"),
    el("h2", {}, "Schedule"),
    box("Clean every day", !settings.paused, (on) => ({ paused: !on })),
    el("label", { className: "row" }, el("span", {}, "Time of day"), el("input", { type: "time", value: settings.at, onchange: (event) => save({ at: event.target.value }) })),
    el(
      "label",
      { className: "row" },
      el("span", {}, "Leave alone anything worked in during the last (days)"),
      el("input", { type: "number", min: 1, max: 365, value: settings.older_than_days, onchange: (event) => save({ olderThanDays: Math.trunc(Number(event.target.value)) || 0 }) }),
    ),
    box("Start at login", settings.start_at_login, (on) => ({ startAtLogin: on })),
    el("h2", {}, "Other apps' worktrees"),
    box("Also remove finished worktrees outside these folders", settings.include_external, (on) => ({ includeExternal: on }), "Another app may still keep track of them."),
    el("h2", {}, "Trusted repositories"),
    settings.trusted.length ? paths(settings.trusted, "stop_trusting", "repo", "Stop trusting") : el("p", { className: "quiet" }, "None. A repository with unusual git settings is left alone until you trust it from the Today page."),
  ];
}

function draw() {
  const pages = { report: todayPage, history: historyPage, settings: settingsPage };
  document.getElementById("page").replaceChildren(...[pages[page]()].flat(Infinity).filter(Boolean));
  for (const button of document.querySelectorAll("nav button")) {
    if (button.dataset.page === page) button.setAttribute("aria-current", "page");
    else button.removeAttribute("aria-current");
  }
  const clean = document.getElementById("clean");
  clean.disabled = state.working || !state.settings.folders.length;
  clean.textContent = state.working ? "Working…" : "Clean now";
}

async function load() {
  state = await invoke("view");
  draw();
}

function show(next) {
  page = next;
  openDay = null;
  draw();
  scrollTo(0, 0);
}

for (const button of document.querySelectorAll("nav button")) button.onclick = () => show(button.dataset.page);
document.getElementById("clean").onclick = () => ask("clean_now");
listen("changed", load);
listen("open", (event) => state && show(event.payload));
load();
