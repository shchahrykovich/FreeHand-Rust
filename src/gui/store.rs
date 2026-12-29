//! What the sidebar lists, and the window's settings.
//!
//! The settings are the Python window's, in the shared config.json: `web_theme`, `show_thinking`,
//! `web_sidebar_limits` and `web_projects` ({"added": [...], "hidden": [...], "names": {folder: name}}), so both
//! windows show the same projects and look. The list follows the Python server's `projects` and `overview`
//! (server.py): interactive sessions only, grouped by their project folder, the folder written to last first.

use crate::session::{self, Info};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The Python window's theme when none is set.
pub const DEFAULT_THEME: &str = "dark";
/// The Python window shows thoughts as text when nothing is set.
pub const DEFAULT_THINKING: &str = "full";
/// The most rows a short list may be set to show (Python `MAX_LISTED`).
const MAX_LISTED: u64 = 60;

/// How many rows the sidebar shows before "View all" (`web_sidebar_limits`), for each list on its own.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub conversations: usize,
    pub sessions: usize,
    pub projects: usize,
}

impl Limits {
    /// A missing or wrong number is 8, as on the Python page.
    fn from_value(v: Option<&Value>) -> Limits {
        let get = |key: &str| {
            let n = v.and_then(|v| v.get(key)).and_then(Value::as_u64);
            n.filter(|n| (1..=MAX_LISTED).contains(n)).unwrap_or(8) as usize
        };
        Limits { conversations: get("conversations"), sessions: get("sessions"), projects: get("projects") }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WebProjects {
    pub added: Vec<String>,
    pub hidden: Vec<String>,
    /// The person's own names for folders, by path. The folder itself keeps its name.
    pub names: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// "system", "light" or "dark".
    pub theme: String,
    /// "off", "titles" or "full".
    pub thinking: String,
    /// Preferences for every conversation: `progress_updates` and `request_user_input`.
    pub progress: bool,
    pub questions: bool,
    pub projects: WebProjects,
    pub limits: Limits,
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

impl Settings {
    pub fn from_map(data: &Map<String, Value>) -> Settings {
        let pick = |key: &str, allowed: &[&str], default: &str| {
            data.get(key).and_then(Value::as_str).filter(|v| allowed.contains(v)).unwrap_or(default).to_string()
        };
        let on = |key: &str| data.get(key).and_then(Value::as_bool).unwrap_or(true);
        let wp = data.get("web_projects");
        let names = wp.and_then(|w| w.get("names")).and_then(Value::as_object);
        let names = names.into_iter().flatten().filter_map(|(path, name)| Some((path.clone(), name.as_str()?.into())));
        Settings {
            theme: pick("web_theme", &["system", "light", "dark"], DEFAULT_THEME),
            thinking: pick("show_thinking", &["off", "titles", "full"], DEFAULT_THINKING),
            progress: on("progress_updates"),
            questions: on("request_user_input"),
            projects: WebProjects {
                added: strings(wp.and_then(|w| w.get("added"))),
                hidden: strings(wp.and_then(|w| w.get("hidden"))),
                names: names.collect(),
            },
            limits: Limits::from_value(data.get("web_sidebar_limits")),
        }
    }

    pub fn load() -> Settings {
        Settings::from_map(&session::load_settings())
    }
}

/// Put a folder on the list in `web_projects` (*listed*) or take it off, as the Python server's `list_project`: an
/// added folder goes last, a hidden one is remembered so its sessions stay out of sight.
fn set_listed(saved: &mut Map<String, Value>, path: &str, listed: bool) {
    for key in ["added", "hidden"] {
        let others: Vec<String> = strings(saved.get(key)).into_iter().filter(|x| x != path).collect();
        saved.insert(key.into(), json!(others));
    }
    if let Some(Value::Array(list)) = saved.get_mut(if listed { "added" } else { "hidden" }) {
        list.push(json!(path));
    }
}

/// Put a folder on the sidebar or take it off; its sessions are not touched.
pub fn list_project(path: &Path, on: bool) -> Result<(), String> {
    session::change_setting("web_projects", |saved| set_listed(saved, &path.to_string_lossy(), on))
}

/// Give a project a name of its own; an empty one brings back the folder's name. The folder is not renamed.
pub fn rename_project(path: &Path, name: &str) -> Result<(), String> {
    let (path, name) = (path.to_string_lossy().into_owned(), name.trim());
    session::change_setting("web_projects", |saved| {
        let names = saved.entry("names").or_insert_with(|| json!({}));
        if !names.is_object() {
            *names = json!({});
        }
        let Value::Object(names) = names else { unreachable!() };
        if name.is_empty() {
            names.shift_remove(&path);
        } else {
            names.insert(path, json!(name));
        }
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub dir: PathBuf,
    pub title: String,
    /// When the person last wrote in it (seconds since the epoch).
    pub asked: f64,
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Project {
    /// None: the conversations started outside a project folder.
    pub path: Option<PathBuf>,
    pub name: String,
    pub sessions: Vec<Row>,
    pub missing: bool,
}

fn flag(s: &Info, key: &str) -> bool {
    s.data.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn row(s: &Info) -> Row {
    Row { dir: s.path.clone(), title: s.title.clone(), asked: s.asked, pinned: flag(s, "pinned") }
}

/// The names of folders (Python `project_names`): the person's own, or just enough of the path to tell the folders
/// apart (~/a/proj and ~/b/proj: "a/proj" and "b/proj").
fn project_names(paths: &[String], own: &HashMap<String, String>) -> Vec<String> {
    let parts: Vec<Vec<_>> = paths.iter().map(|p| Path::new(p).components().collect()).collect();
    // The renamed folders count too, so that a new name for one does not change the others.
    let mut ends: HashMap<&[_], usize> = HashMap::new();
    for folders in &parts {
        for i in 0..folders.len() {
            *ends.entry(&folders[i..]).or_default() += 1;
        }
    }
    let name = |(path, folders): (&String, &Vec<std::path::Component>)| {
        if let Some(name) = own.get(path).filter(|n| !n.is_empty()) {
            return name.clone();
        }
        let start = (0..folders.len()).rev().find(|i| ends[&folders[*i..]] == 1).unwrap_or(0);
        folders[start..].iter().collect::<PathBuf>().to_string_lossy().into_owned()
    };
    paths.iter().zip(&parts).map(name).collect()
}

/// The name a folder has on the sidebar, listed there or not.
pub fn project_name(sessions: &[Info], saved: &WebProjects, folder: &Path) -> String {
    let listed = projects(sessions, saved, Some(folder)).into_iter().find(|p| p.path.as_deref() == Some(folder));
    let own = || folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    listed.map(|p| p.name).unwrap_or_else(own)
}

/// The sidebar's projects (Python `projects`): folders with interactive sessions, the one written to last first,
/// then *cwd* and the added folders without a session yet (the last added first); hidden folders are left out,
/// except *cwd*. Archived sessions are not listed; pinned ones come first in their project. *sessions* come newest
/// first, as `session::all_sessions` gives them.
pub fn projects(sessions: &[Info], saved: &WebProjects, cwd: Option<&Path>) -> Vec<Project> {
    let mut order: Vec<String> = vec![];
    let mut rows: HashMap<String, Vec<Row>> = Default::default();
    for s in sessions.iter().filter(|s| flag(s, "interactive")) {
        let Some(folder) = s.project() else { continue };
        if !rows.contains_key(&folder) {
            order.push(folder.clone());
        }
        let list = rows.entry(folder).or_default();
        if !flag(s, "archived") {
            list.push(row(s));
        }
    }
    for list in rows.values_mut() {
        list.sort_by_key(|r| !r.pinned); // stable: pinned first, each part newest first
    }
    let cwd = cwd.map(|c| c.to_string_lossy().into_owned());
    let mut fresh: Vec<String> = vec![];
    for p in cwd.iter().chain(saved.added.iter().rev()) {
        if !rows.contains_key(p) && !fresh.contains(p) && Path::new(p).is_dir() {
            fresh.push(p.clone());
        }
    }
    let shown: Vec<String> =
        order.into_iter().chain(fresh).filter(|p| Some(p) == cwd.as_ref() || !saved.hidden.contains(p)).collect();
    let names = project_names(&shown, &saved.names);
    shown
        .iter()
        .zip(names)
        .map(|(p, name)| Project {
            path: Some(PathBuf::from(p)),
            name,
            sessions: rows.remove(p).unwrap_or_default(),
            missing: !Path::new(p).is_dir(),
        })
        .collect()
}

/// The conversations started outside a project folder (Python `overview`'s "No project").
pub fn loose(sessions: &[Info]) -> Vec<Row> {
    let mut out: Vec<Row> = sessions
        .iter()
        .filter(|s| flag(s, "interactive") && s.project().is_none() && !flag(s, "archived"))
        .map(row)
        .collect();
    out.sort_by_key(|r| !r.pinned);
    out
}

/// What a search keeps: the sessions whose title or project name has *query* in it, ignoring case. The Python
/// window also searches the conversations' text; this one looks at the names it lists.
pub fn filter(projects: Vec<Project>, query: &str) -> Vec<Project> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return projects;
    }
    projects
        .into_iter()
        .filter_map(|mut p| {
            if !project_matches(&p, &q) {
                p.sessions.retain(|r| r.title.to_lowercase().contains(&q));
                if p.sessions.is_empty() {
                    return None;
                }
            }
            Some(p)
        })
        .collect()
}

/// The first *limit* items, with the selected one in the last place when it comes later (app.js `recent`): it stays
/// in sight without every row before it.
pub fn recent<T>(items: &[T], limit: usize, selected: impl Fn(&T) -> bool) -> Vec<&T> {
    let mut rows: Vec<&T> = items.iter().take(limit).collect();
    if let (Some(at), Some(last)) = (items.iter().position(selected), rows.last_mut()) {
        if at >= limit {
            *last = &items[at];
        }
    }
    rows
}

/// Whether a search in a list of all projects, sessions or conversations keeps this name.
pub fn matches(name: &str, query: &str) -> bool {
    name.to_lowercase().contains(&query.trim().to_lowercase())
}

/// The same for a project: its name on the sidebar or its folder's own name.
pub fn project_matches(g: &Project, query: &str) -> bool {
    let folder = g.path.as_deref().and_then(Path::file_name);
    matches(&g.name, query) || folder.is_some_and(|f| matches(&f.to_string_lossy(), query))
}

/// The heading a conversation stands under in the list of all of them (app.js `sidebarPeriod`), by calendar days.
pub fn period(row: &Row, today: chrono::NaiveDate) -> &'static str {
    if row.pinned {
        return "Pinned";
    }
    let day = chrono::DateTime::from_timestamp(row.asked as i64, 0)
        .map(|t| t.with_timezone(&chrono::Local).date_naive())
        .unwrap_or_default();
    match (today - day).num_days() {
        ..=0 => "Today",
        1 => "Yesterday",
        2..=7 => "Previous 7 days",
        _ => "Earlier",
    }
}

/// "now", "5m", "3h", "2d", "4w": how long ago, for the sidebar.
pub fn age(now: f64, then: f64) -> String {
    let s = (now - then).max(0.0) as i64;
    match s {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m", s / 60),
        3600..=86_399 => format!("{}h", s / 3600),
        86_400..=604_799 => format!("{}d", s / 86_400),
        _ => format!("{}w", s / 604_800),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(dir: &str, project: Option<&str>, title: &str, asked: f64, extra: Value) -> Info {
        let mut data = Map::new();
        data.insert("project".into(), project.map(|p| json!(p)).unwrap_or(Value::Null));
        data.insert("interactive".into(), json!(true));
        if let Value::Object(e) = extra {
            data.extend(e);
        }
        Info {
            data,
            meta: Map::new(),
            path: PathBuf::from(dir),
            turns: 1,
            updated: asked,
            asked,
            has_messages: true,
            title: title.into(),
        }
    }

    fn names(p: &[Project]) -> Vec<&str> {
        p.iter().map(|p| p.name.as_str()).collect()
    }

    #[test]
    fn interactive_sessions_are_grouped_by_project_newest_first() {
        let sessions = [
            info("/s/3", Some("/code/textkit"), "Add word_count", 30.0, json!({})),
            info("/s/2", Some("/code/api"), "Fix login", 20.0, json!({})),
            info("/s/h", Some("/code/api"), "Headless run", 15.0, json!({"interactive": false})),
            info("/s/1", Some("/code/textkit"), "Old", 10.0, json!({})),
            info("/s/0", None, "Loose task", 5.0, json!({})),
        ];
        let g = projects(&sessions, &WebProjects::default(), None);
        assert_eq!(names(&g), ["textkit", "api"]);
        assert_eq!(g[0].sessions.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["Add word_count", "Old"]);
        assert_eq!(g[1].sessions.len(), 1, "a headless (-p) session is not listed, as in the Python window");
        assert_eq!(loose(&sessions).len(), 1);
    }

    #[test]
    fn pinned_sessions_come_first_and_archived_ones_are_left_out() {
        let sessions = [
            info("/s/3", Some("/p"), "new", 30.0, json!({})),
            info("/s/2", Some("/p"), "pinned", 20.0, json!({"pinned": true})),
            info("/s/1", Some("/p"), "archived", 10.0, json!({"archived": true})),
        ];
        let g = projects(&sessions, &WebProjects::default(), None);
        assert_eq!(g[0].sessions.iter().map(|r| r.title.as_str()).collect::<Vec<_>>(), ["pinned", "new"]);
    }

    #[test]
    fn added_folders_follow_hidden_ones_are_left_out_and_the_current_one_is_always_there() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (dir.path().join("a"), dir.path().join("b"), dir.path().join("c"));
        for d in [&a, &b, &c] {
            std::fs::create_dir(d).unwrap();
        }
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let sessions = [info("/s/1", Some(&s(&a)), "t", 1.0, json!({}))];
        let saved = WebProjects {
            added: vec![s(&b), s(&c), "/no/such/folder".into()],
            hidden: vec![s(&a), s(&c)],
            ..Default::default()
        };
        assert_eq!(names(&projects(&sessions, &saved, None)), ["b"]);
        assert_eq!(names(&projects(&sessions, &saved, Some(&c))), ["c", "b"], "the folder in use is listed");
    }

    #[test]
    fn two_folders_of_one_name_show_the_folder_above() {
        let sessions =
            [info("/s/2", Some("/x/proj"), "t", 2.0, json!({})), info("/s/1", Some("/y/proj"), "t", 1.0, json!({}))];
        assert_eq!(names(&projects(&sessions, &WebProjects::default(), None)), ["x/proj", "y/proj"]);
        let of =
            |paths: &[&str]| project_names(&paths.iter().map(|p| p.to_string()).collect::<Vec<_>>(), &HashMap::new());
        assert_eq!(of(&["/x/a/proj", "/y/a/proj", "/y/b/proj"]), ["x/a/proj", "y/a/proj", "b/proj"]);
        assert_eq!(of(&["/", "/a", "/x/a"]), ["/", "/a", "x/a"]);
    }

    #[test]
    fn listing_a_folder_keeps_what_else_the_python_window_saved() {
        // Upstream #1165 saves project names beside the two lists.
        session::tests::with_home(|_| {
            let saved = json!({"names": {"/a": "Alpha"}, "added": ["/a"], "later": 1});
            session::save_setting("web_projects", saved).unwrap();
            list_project(Path::new("/a"), false).unwrap();
            let expected = json!({"names": {"/a": "Alpha"}, "added": [], "later": 1, "hidden": ["/a"]});
            assert_eq!(session::load_settings()["web_projects"], expected);
        });
    }

    #[test]
    fn listing_and_hiding_a_folder_writes_what_the_python_server_writes() {
        let change = |path: &str, listed: bool| {
            let mut saved = json!({"added": ["/a", "/b"], "hidden": ["/c"]}).as_object().unwrap().clone();
            set_listed(&mut saved, path, listed);
            Value::Object(saved).to_string()
        };
        assert_eq!(change("/c", true), r#"{"added":["/a","/b","/c"],"hidden":[]}"#);
        assert_eq!(change("/a", false), r#"{"added":["/b"],"hidden":["/c","/a"]}"#);
    }

    #[test]
    fn settings_fall_back_to_the_python_defaults() {
        let s = Settings::from_map(&Map::new());
        assert_eq!((s.theme.as_str(), s.thinking.as_str()), ("dark", "full"));
        assert!(s.progress && s.questions, "both are on unless they are turned off");
        let data = json!({"web_theme": "light", "show_thinking": "bogus", "web_projects": {"added": ["/a"]}});
        let s = Settings::from_map(data.as_object().unwrap());
        assert_eq!((s.theme.as_str(), s.thinking.as_str()), ("light", "full"));
        assert_eq!(s.projects.added, ["/a"]);
    }

    #[test]
    fn a_wrong_sidebar_limit_does_not_change_the_other_lists() {
        // Upstream 2de0397.
        let limits = |v: Value| {
            let data = json!({"web_sidebar_limits": v});
            let l = Settings::from_map(data.as_object().unwrap()).limits;
            (l.conversations, l.sessions, l.projects)
        };
        assert_eq!(limits(Value::Null), (8, 8, 8));
        assert_eq!(limits(json!([2, 3, 4])), (8, 8, 8));
        assert_eq!(limits(json!({"conversations": 1, "projects": 60})), (1, 8, 60));
        for wrong in [json!(0), json!(-1), json!(61), json!(true), json!("5"), json!(5.0), Value::Null] {
            assert_eq!(limits(json!({"conversations": wrong, "sessions": 3})), (8, 3, 8), "{wrong}");
        }
    }

    #[test]
    fn a_project_is_renamed_on_the_sidebar_only() {
        // Upstream #1165.
        session::tests::with_home(|_| {
            session::save_setting("web_projects", json!({"added": ["/x/proj"], "hidden": []})).unwrap();
            let sessions = [
                info("/s/3", Some("/x/proj"), "t", 3.0, json!({})),
                info("/s/2", Some("/y/proj"), "t", 2.0, json!({})),
                info("/s/1", Some("/code/api"), "t", 1.0, json!({})),
            ];
            let listed = || projects(&sessions, &Settings::load().projects, None);
            rename_project(Path::new("/x/proj"), "  Größe ").unwrap();
            assert_eq!(names(&listed()), ["Größe", "y/proj", "api"], "the other folder keeps its longer name");
            assert_eq!(listed()[0].path.as_deref(), Some(Path::new("/x/proj")));
            assert_eq!(project_name(&sessions, &Settings::load().projects, Path::new("/x/proj")), "Größe");
            assert_eq!(project_name(&sessions, &Settings::load().projects, Path::new("/not/there")), "there");
            assert_eq!(names(&filter(listed(), "größe")), ["Größe"]);
            assert_eq!(names(&filter(listed(), "PROJ")), ["Größe", "y/proj"], "the folder's own name is found too");
            list_project(Path::new("/x/proj"), false).unwrap();
            assert_eq!(names(&listed()), ["proj", "api"], "a hidden folder no longer needs telling apart");
            list_project(Path::new("/x/proj"), true).unwrap();
            assert_eq!(names(&listed()), ["Größe", "y/proj", "api"], "the name comes back with the folder");
            rename_project(Path::new("/x/proj"), " ").unwrap();
            assert_eq!(names(&listed()), ["x/proj", "y/proj", "api"]);
            let saved = json!({"added": ["/x/proj"], "hidden": [], "names": {}});
            assert_eq!(session::load_settings()["web_projects"], saved);
        });
    }

    #[test]
    fn a_setting_that_is_not_an_object_is_not_replaced() {
        session::tests::with_home(|_| {
            session::save_setting("web_projects", json!(["/a"])).unwrap();
            assert!(rename_project(Path::new("/a"), "A").unwrap_err().contains("must be an object"));
            assert_eq!(session::load_settings()["web_projects"], json!(["/a"]));
        });
    }

    #[test]
    fn search_keeps_matching_titles_and_projects() {
        let sessions = [info("/s/1", Some("/code/textkit"), "Add word_count", 1.0, json!({}))];
        let g = projects(&sessions, &WebProjects::default(), None);
        assert_eq!(filter(g.clone(), "WORD")[0].sessions.len(), 1);
        assert_eq!(filter(g.clone(), "textkit")[0].sessions.len(), 1, "the project name matches too");
        assert!(filter(g, "nothing").is_empty());
    }

    #[test]
    fn a_short_list_keeps_the_selected_row_in_its_last_place() {
        let items = [1, 2, 3, 4, 5];
        assert_eq!(recent(&items, 3, |_| false), [&1, &2, &3]);
        assert_eq!(recent(&items, 3, |i| *i == 2), [&1, &2, &3]);
        assert_eq!(recent(&items, 3, |i| *i == 5), [&1, &2, &5]);
        assert_eq!(recent(&items[..2], 3, |i| *i == 2), [&1, &2]);
        assert!(recent(&items[..0], 3, |_| true).is_empty());
    }

    #[test]
    fn a_list_search_ignores_case_and_outer_spaces() {
        assert!(matches("Fix Login", " login "));
        assert!(matches("Fix Login", ""));
        assert!(!matches("Fix Login", "logout"));
    }

    #[test]
    fn conversations_stand_under_calendar_days() {
        use chrono::TimeZone;
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap();
        let at = |days: i64, hour: u32, pinned: bool| {
            let day = today - chrono::Duration::days(days);
            let asked = chrono::Local.from_local_datetime(&day.and_hms_opt(hour, 30, 0).unwrap()).unwrap();
            period(&Row { dir: "/s".into(), title: String::new(), asked: asked.timestamp() as f64, pinned }, today)
        };
        assert_eq!(at(0, 3, false), "Today");
        assert_eq!(at(-1, 3, false), "Today", "a clock that is ahead");
        assert_eq!(at(1, 23, false), "Yesterday");
        assert_eq!((at(2, 12, false), at(7, 12, false)), ("Previous 7 days", "Previous 7 days"));
        assert_eq!(at(8, 12, false), "Earlier");
        assert_eq!(at(8, 12, true), "Pinned");
    }

    #[test]
    fn ages_are_short() {
        assert_eq!(age(100.0, 90.0), "now");
        assert_eq!(age(1000.0, 400.0), "10m");
        assert_eq!(age(10_000.0, 0.0), "2h");
        assert_eq!(age(200_000.0, 0.0), "2d");
        assert_eq!(age(2_000_000.0, 0.0), "3w");
    }
}
