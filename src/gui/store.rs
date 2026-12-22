//! What the sidebar lists, and the window's settings.
//!
//! The settings are the Python window's, in the shared config.json: `web_theme`, `show_thinking` and
//! `web_projects` ({"added": [...], "hidden": [...]}), so both windows show the same projects and look. The list
//! follows the Python server's `projects` and `overview` (server.py): interactive sessions only, grouped by their
//! project folder, the folder written to last first.

use crate::session::{self, Info};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

/// The Python window's theme when none is set.
pub const DEFAULT_THEME: &str = "dark";
/// The Python window shows thoughts as text when nothing is set.
pub const DEFAULT_THINKING: &str = "full";
/// How many rows the sidebar shows before "View all" (app.js `RECENT`).
pub const RECENT_CONVERSATIONS: usize = 3;
pub const RECENT_SESSIONS: usize = 6;
pub const RECENT_PROJECTS: usize = 4;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct WebProjects {
    pub added: Vec<String>,
    pub hidden: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    /// "system", "light" or "dark".
    pub theme: String,
    /// "off", "titles" or "full".
    pub thinking: String,
    pub projects: WebProjects,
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
        let wp = data.get("web_projects");
        Settings {
            theme: pick("web_theme", &["system", "light", "dark"], DEFAULT_THEME),
            thinking: pick("show_thinking", &["off", "titles", "full"], DEFAULT_THINKING),
            projects: WebProjects {
                added: strings(wp.and_then(|w| w.get("added"))),
                hidden: strings(wp.and_then(|w| w.get("hidden"))),
            },
        }
    }

    pub fn load() -> Settings {
        Settings::from_map(&session::load_settings())
    }
}

/// The value of `web_projects` after putting a folder on the list (*listed*) or taking it off, as the Python
/// server's `list_project`: an added folder goes last, a hidden one is remembered so its sessions stay out of sight.
pub fn listed(p: &WebProjects, path: &str, listed: bool) -> Value {
    let added: Vec<&String> = p.added.iter().filter(|x| *x != path).collect();
    let hidden: Vec<&String> = p.hidden.iter().filter(|x| *x != path).collect();
    if listed {
        json!({"added": added.iter().map(|s| s.as_str()).chain([path]).collect::<Vec<_>>(), "hidden": hidden})
    } else {
        json!({"added": added, "hidden": hidden.iter().map(|s| s.as_str()).chain([path]).collect::<Vec<_>>()})
    }
}

/// Put a folder on the sidebar or take it off; its sessions are not touched.
pub fn list_project(path: &Path, on: bool) -> Result<(), String> {
    let current = Settings::load().projects;
    session::save_setting("web_projects", listed(&current, &path.to_string_lossy(), on))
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

fn folder_name(p: &str) -> String {
    Path::new(p).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.to_string())
}

/// The sidebar's projects (Python `projects`): folders with interactive sessions, the one written to last first,
/// then *cwd* and the added folders without a session yet (the last added first); hidden folders are left out,
/// except *cwd*. Archived sessions are not listed; pinned ones come first in their project. *sessions* come newest
/// first, as `session::all_sessions` gives them.
pub fn projects(sessions: &[Info], saved: &WebProjects, cwd: Option<&Path>) -> Vec<Project> {
    let mut order: Vec<String> = vec![];
    let mut rows: std::collections::HashMap<String, Vec<Row>> = Default::default();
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
    let names: Vec<String> = shown.iter().map(|p| folder_name(p)).collect();
    shown
        .iter()
        .zip(&names)
        .map(|(p, n)| {
            // two folders of one name (~/a/proj, ~/b/proj): the folder above tells them apart
            let twice = names.iter().filter(|x| *x == n).count() > 1;
            let parent = Path::new(p).parent().and_then(|x| x.file_name()).map(|x| x.to_string_lossy().into_owned());
            let name = match parent {
                Some(par) if twice && !par.is_empty() => format!("{par}/{n}"),
                _ => n.clone(),
            };
            Project {
                path: Some(PathBuf::from(p)),
                name,
                sessions: rows.remove(p).unwrap_or_default(),
                missing: !Path::new(p).is_dir(),
            }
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
            if !p.name.to_lowercase().contains(&q) {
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
        let saved = WebProjects { added: vec![s(&b), s(&c), "/no/such/folder".into()], hidden: vec![s(&a), s(&c)] };
        assert_eq!(names(&projects(&sessions, &saved, None)), ["b"]);
        assert_eq!(names(&projects(&sessions, &saved, Some(&c))), ["c", "b"], "the folder in use is listed");
    }

    #[test]
    fn two_folders_of_one_name_show_the_folder_above() {
        let sessions =
            [info("/s/2", Some("/x/proj"), "t", 2.0, json!({})), info("/s/1", Some("/y/proj"), "t", 1.0, json!({}))];
        assert_eq!(names(&projects(&sessions, &WebProjects::default(), None)), ["x/proj", "y/proj"]);
    }

    #[test]
    fn listing_and_hiding_a_folder_writes_what_the_python_server_writes() {
        let p = WebProjects { added: vec!["/a".into(), "/b".into()], hidden: vec!["/c".into()] };
        assert_eq!(listed(&p, "/c", true), json!({"added": ["/a", "/b", "/c"], "hidden": []}));
        assert_eq!(listed(&p, "/a", false), json!({"added": ["/b"], "hidden": ["/c", "/a"]}));
    }

    #[test]
    fn settings_fall_back_to_the_python_defaults() {
        let s = Settings::from_map(&Map::new());
        assert_eq!((s.theme.as_str(), s.thinking.as_str()), ("dark", "full"));
        let data = json!({"web_theme": "light", "show_thinking": "bogus", "web_projects": {"added": ["/a"]}});
        let s = Settings::from_map(data.as_object().unwrap());
        assert_eq!((s.theme.as_str(), s.thinking.as_str()), ("light", "full"));
        assert_eq!(s.projects.added, ["/a"]);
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
