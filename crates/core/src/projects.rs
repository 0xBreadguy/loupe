//! Opt-in per-project identity and lookup shared by Recap and Tools reports.
//!
//! Queries `projection_projects` only when `--by-project` (`ProjectMode::ByProject`) is
//! requested, selecting strictly `project_id` and `title`—never `workspace_root` or any
//! filesystem path. Deleted project rows remain readable so historical titles still resolve.
use crate::terminal;
use rusqlite::Connection;
use std::{
    cmp::Ordering,
    collections::{BTreeMap, HashMap, HashSet},
};

const P: &str = "orchestration_v2_projection_";

/// Check whether `projection_projects` exists before reading titles.
pub const TABLE_EXISTS_SQL: &str =
    "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name='projection_projects')";

/// Opt-in project title lookup. Reads only `project_id` and `title` (never `workspace_root`),
/// including deleted rows so historical project titles still resolve.
pub const TITLES_SQL: &str = "SELECT project_id, title FROM projection_projects";

/// Whether a report includes a per-project breakdown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProjectMode {
    #[default]
    Global,
    ByProject,
}

impl ProjectMode {
    pub fn is_by_project(self) -> bool {
        matches!(self, Self::ByProject)
    }
}

/// Deterministic project bucket key: real project IDs ascending first, `None` (projectless) last.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProjectKey(pub Option<String>);

impl ProjectKey {
    pub fn new(raw: Option<&str>) -> Self {
        Self(normalize_id(raw))
    }

    pub fn as_deref(&self) -> Option<&str> {
        self.0.as_deref()
    }
}

/// Deterministic ordering for `by_project` entries: real projects (`Some(id)`) ascending by
/// `project_id` (stable across renames), followed by the projectless bucket (`None`) last.
pub fn cmp_project_id(a: Option<&str>, b: Option<&str>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => a.cmp(b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

impl Ord for ProjectKey {
    fn cmp(&self, other: &Self) -> Ordering {
        cmp_project_id(self.0.as_deref(), other.0.as_deref())
    }
}

impl PartialOrd for ProjectKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Normalize a raw project id from T3's projections.
/// Missing, `NULL`, or blank ids normalize to `None` (the projectless bucket).
pub fn normalize_id(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    (!raw.trim().is_empty()).then(|| raw.to_owned())
}

/// Sanitize a project title for output: replace terminal controls with spaces and treat
/// empty or whitespace-only titles as absent (`null`).
pub fn clean_title(raw: Option<&str>) -> Option<String> {
    let cleaned = terminal::clean(raw?);
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Look up a sanitized project title for a bucket key.
pub fn title_for(titles: &BTreeMap<String, String>, project_id: Option<&str>) -> Option<String> {
    project_id.and_then(|id| titles.get(id).cloned())
}

/// Read `(project_id -> sanitized title)` from `projection_projects` using a custom statement
/// preparer (used by Recap's query-plan test hook).
pub(crate) fn read_titles_with<'db>(
    db: &'db Connection,
    mut prepare: impl FnMut(&'db Connection, &str) -> rusqlite::Result<rusqlite::Statement<'db>>,
) -> rusqlite::Result<BTreeMap<String, String>> {
    let exists: bool = prepare(db, TABLE_EXISTS_SQL)?.query_row([], |r| r.get(0))?;
    if !exists {
        return Ok(BTreeMap::new());
    }
    let mut stmt = prepare(db, TITLES_SQL)?;
    let mut rows = stmt.query([])?;
    let mut titles = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let id: Option<String> = row.get(0)?;
        let title: Option<String> = row.get(1)?;
        if let (Some(id), Some(title)) = (normalize_id(id.as_deref()), clean_title(title.as_deref())) {
            titles.insert(id, title);
        }
    }
    Ok(titles)
}

/// Read `(project_id -> sanitized title)` from `projection_projects` on an open connection.
pub fn read_titles(db: &Connection) -> rusqlite::Result<BTreeMap<String, String>> {
    read_titles_with(db, |db, sql| db.prepare(sql))
}

/// Thread-to-project resolution and sanitized project titles read live from one transaction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectLookup {
    /// Thread id -> normalized project id (`None` = projectless).
    pub thread_projects: HashMap<String, Option<String>>,
    /// Project id -> sanitized non-empty title from `projection_projects`.
    pub titles: BTreeMap<String, String>,
}

impl ProjectLookup {
    pub fn project_for(&self, thread_id: &str) -> ProjectKey {
        ProjectKey(
            self.thread_projects
                .get(thread_id)
                .and_then(|project| project.clone()),
        )
    }

    pub fn title_for(&self, key: &ProjectKey) -> Option<String> {
        title_for(&self.titles, key.as_deref())
    }
}

/// Read thread -> project mappings (falling back to parent thread for missing native child
/// thread rows, matching `source::assemble`) and project titles on the caller's transaction.
pub fn read_thread_lookup(
    db: &Connection,
    child_column: &str,
) -> rusqlite::Result<ProjectLookup> {
    let mut thread_projects = HashMap::new();
    {
        let mut stmt = db.prepare(&format!(
            "SELECT thread_id, json_extract(payload_json,'$.projectId') FROM {P}threads"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let thread_id: String = row.get(0)?;
            let raw_project: Option<String> = row.get(1)?;
            thread_projects.insert(thread_id, normalize_id(raw_project.as_deref()));
        }
    }
    // If a native child's thread row is missing from `{P}threads`, inherit its parent thread's
    // project via `{P}subagents` (ordered by `subagent_id` for deterministic resolution).
    let mut child_parents: HashMap<String, String> = HashMap::new();
    {
        let mut stmt = db.prepare(&format!(
            "SELECT {child_column}, thread_id FROM {P}subagents WHERE {child_column} IS NOT NULL ORDER BY subagent_id"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let child: Option<String> = row.get(0)?;
            let parent: Option<String> = row.get(1)?;
            if let (Some(child), Some(parent)) = (child, parent) {
                if !child.is_empty() && !parent.is_empty() {
                    child_parents.entry(child).or_insert(parent);
                }
            }
        }
    }
    let missing_children: Vec<String> = child_parents
        .keys()
        .filter(|child| !thread_projects.contains_key(child.as_str()))
        .cloned()
        .collect();
    for child in missing_children {
        let mut current = child.as_str();
        let mut seen = HashSet::new();
        seen.insert(current);
        let mut resolved = None;
        while let Some(parent) = child_parents.get(current) {
            if let Some(project) = thread_projects.get(parent.as_str()) {
                resolved = project.clone();
                break;
            }
            if !seen.insert(parent.as_str()) {
                break;
            }
            current = parent.as_str();
        }
        thread_projects.insert(child, resolved);
    }
    let titles = read_titles(db)?;
    Ok(ProjectLookup {
        thread_projects,
        titles,
    })
}

/// Synthetic `projection_projects` rows for `--demo --json --by-project`.
pub(crate) const DEMO_PROJECTS: &[(&str, &str)] = &[
    ("p0", "No project"),
    ("p1", "Loupe"),
    ("p2", "Web App"),
    ("p3", "API Server"),
    ("p4", "Mobile"),
    ("p5", "CLI Tools"),
    ("p6", "Docs"),
    ("p7", "Infra"),
    ("p8", "Design System"),
];

/// Populate synthetic `projection_projects` rows in a demo database.
/// Includes a sentinel `workspace_root` so privacy checks verify it is never selected.
pub(crate) fn fill_demo_projects(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS projection_projects(project_id TEXT PRIMARY KEY,title TEXT NOT NULL,workspace_root TEXT NOT NULL,deleted_at TEXT);",
    )?;
    let mut stmt = db.prepare(
        "INSERT OR REPLACE INTO projection_projects(project_id,title,workspace_root,deleted_at) VALUES(?1,?2,?3,NULL)",
    )?;
    for &(id, title) in DEMO_PROJECTS {
        stmt.execute(rusqlite::params![id, title, format!("/demo/never-read/{id}")])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_key_sorts_real_ids_ascending_and_projectless_last() {
        let mut keys = vec![
            ProjectKey(None),
            ProjectKey(Some("p2".into())),
            ProjectKey(Some("p10".into())),
            ProjectKey(Some("p1".into())),
        ];
        keys.sort();
        assert_eq!(
            keys,
            vec![
                ProjectKey(Some("p1".into())),
                ProjectKey(Some("p10".into())),
                ProjectKey(Some("p2".into())),
                ProjectKey(None),
            ]
        );
    }

    #[test]
    fn normalize_id_and_clean_title_handle_blank_and_controls() {
        assert_eq!(normalize_id(None), None);
        assert_eq!(normalize_id(Some("")), None);
        assert_eq!(normalize_id(Some("   \t\n ")), None);
        assert_eq!(normalize_id(Some("p1")), Some("p1".into()));

        assert_eq!(clean_title(None), None);
        assert_eq!(clean_title(Some("")), None);
        assert_eq!(clean_title(Some("  \n\t\x1b ")), None);
        assert_eq!(clean_title(Some("  Loupe\tCore\n ")), Some("Loupe Core".into()));
        assert_eq!(clean_title(Some("No project")), Some("No project".into()));
    }

    #[test]
    fn titles_sql_never_mentions_workspace_root() {
        assert!(!TITLES_SQL.contains("workspace_root"));
        assert!(!TITLES_SQL.contains("deleted_at"));
    }

    #[test]
    fn read_titles_handles_missing_table_deleted_rows_and_sanitization() {
        let db = Connection::open_in_memory().unwrap();
        assert!(read_titles(&db).unwrap().is_empty());

        db.execute_batch(
            "CREATE TABLE projection_projects(project_id TEXT PRIMARY KEY, title TEXT NOT NULL, workspace_root TEXT NOT NULL, deleted_at TEXT);
             INSERT INTO projection_projects VALUES('p1', 'Loupe', '/secret/never-read/loupe', NULL);
             INSERT INTO projection_projects VALUES('p2', 'Archived\x1bApp', '/secret/never-read/old', '2026-11-01T00:00:00.000Z');
             INSERT INTO projection_projects VALUES('p3', '   ', '/secret/never-read/blank', NULL);
             INSERT INTO projection_projects VALUES('p0', 'No project', '/secret/never-read/scratch', NULL);",
        )
        .unwrap();

        let titles = read_titles(&db).unwrap();
        assert_eq!(title_for(&titles, Some("p0")), Some("No project".into()));
        assert_eq!(title_for(&titles, Some("p1")), Some("Loupe".into()));
        assert_eq!(title_for(&titles, Some("p2")), Some("Archived App".into()));
        assert_eq!(title_for(&titles, Some("p3")), None);
        assert_eq!(title_for(&titles, Some("p-missing")), None);
        assert_eq!(title_for(&titles, None), None);
    }
}
