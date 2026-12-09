//! Today's token totals from T3 Code's completed provider turns, used when Omarchy's
//! usage files are absent.
use super::PREFIX;
use crate::{
    overview::{ModelUsage, Provider},
    platform,
    recap::{iso, midnight},
    terminal::{self, ProviderFamily},
};
use rusqlite::{Connection, params};
use std::{collections::BTreeMap, sync::Arc};

/// Minimum interval between re-reads while the database version is advancing.
/// When the database version is unchanged on the same local day, no SQL runs at all.
const REFRESH_MS: f64 = 15_000.;

pub const SOURCE_LABEL: &str = "T3 Code turn totals";

#[derive(Clone, Debug, Default)]
pub struct DailyUsage {
    pub providers: Vec<Provider>,
    pub source: &'static str,
}

#[derive(Default)]
pub(crate) struct Tracker {
    has_tables: Option<bool>,
    latest: Option<Report>,
}

struct Report {
    day: i64,
    at: f64,
    version: (i64, i64),
    usage: Arc<DailyUsage>,
}

impl Tracker {
    pub(crate) fn reset(&mut self) {
        self.has_tables = None;
        self.latest = None;
    }

    pub(crate) fn poll(
        &mut self,
        db: &Connection,
        now: f64,
        version: (i64, i64),
    ) -> Arc<DailyUsage> {
        self.poll_with(db, now, version, &platform::local_time)
    }

    fn poll_with(
        &mut self,
        db: &Connection,
        now: f64,
        version: (i64, i64),
        local: &dyn Fn(i64) -> Option<platform::LocalTime>,
    ) -> Arc<DailyUsage> {
        let day = midnight(local, (now / 1000.).floor() as i64);
        if let Some(report) = &self.latest
            && report.day == day
            && (report.version == version || (report.at..report.at + REFRESH_MS).contains(&now))
        {
            return Arc::clone(&report.usage);
        }
        let has_tables = *self.has_tables.get_or_insert_with(|| has_v2_tables(db));
        let providers = if has_tables {
            let from = day as f64 * 1000.;
            let until = now.floor() + 1.;
            read_providers(db, from, until).unwrap_or_default()
        } else {
            Vec::new()
        };
        let usage = Arc::new(DailyUsage {
            providers,
            source: SOURCE_LABEL,
        });
        self.latest = Some(Report {
            day,
            at: now,
            version,
            usage: Arc::clone(&usage),
        });
        usage
    }
}

fn has_v2_tables(db: &Connection) -> bool {
    let required = [
        format!("{PREFIX}threads"),
        format!("{PREFIX}provider_threads"),
        format!("{PREFIX}provider_turns"),
        format!("{PREFIX}nodes"),
        format!("{PREFIX}runs"),
    ];
    let Ok(mut stmt) = db.prepare_cached(
        "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN (?1,?2,?3,?4,?5)",
    ) else {
        return false;
    };
    stmt.query_row(
        params![
            &required[0],
            &required[1],
            &required[2],
            &required[3],
            &required[4]
        ],
        |row| row.get::<_, i64>(0),
    )
    .is_ok_and(|count| count == required.len() as i64)
}

fn turns_sql() -> String {
    // Restrict `provider_turns` to threads whose `threads.updated_at` or
    // `provider_threads.updated_at` is at or after today's local midnight so SQLite
    // uses `orchestration_v2_projection_provider_turns_thread_idx` instead of scanning
    // every historical turn in a large database.
    format!(
        "SELECT json_extract(t.payload_json,'$.model'),
                CASE WHEN json_valid(r.payload_json) THEN json_extract(r.payload_json,'$.modelSelection.model') END,
                COALESCE(NULLIF(p.provider,''), r.provider),
                json_extract(t.payload_json,'$.turnTokenUsage.inputTokens'),
                json_extract(t.payload_json,'$.turnTokenUsage.outputTokens')
         FROM {PREFIX}provider_turns t
         LEFT JOIN {PREFIX}provider_threads p ON p.provider_thread_id = t.provider_thread_id
         LEFT JOIN {PREFIX}nodes n ON n.node_id = t.node_id AND n.thread_id = t.thread_id
         LEFT JOIN {PREFIX}runs r ON r.run_id = n.run_id AND r.thread_id = t.thread_id
                                  AND r.provider_thread_id = t.provider_thread_id
         WHERE t.thread_id IN (
             SELECT thread_id FROM {PREFIX}threads WHERE updated_at >= ?1
             UNION
             SELECT thread_id FROM {PREFIX}provider_threads
             WHERE thread_id IS NOT NULL AND updated_at >= ?1
         )
           AND t.completed_at >= ?1 AND t.completed_at < ?2
           AND CASE WHEN json_valid(t.payload_json) THEN
             COALESCE(json_extract(t.payload_json,'$.turnTokenUsage.usageStatus'),'') <> 'unavailable'
             AND (json_type(t.payload_json,'$.turnTokenUsage.inputTokens') IN ('integer', 'real')
               OR json_type(t.payload_json,'$.turnTokenUsage.outputTokens') IN ('integer', 'real'))
           ELSE 0 END"
    )
}

fn read_providers(db: &Connection, from: f64, until: f64) -> rusqlite::Result<Vec<Provider>> {
    let mut groups = BTreeMap::<String, BTreeMap<String, f64>>::new();
    let mut query = db.prepare_cached(&turns_sql())?;
    let mut rows = query.query(params![iso(from), iso(until)])?;
    while let Some(row) = rows.next()? {
        let count = |column| {
            row.get::<_, f64>(column)
                .ok()
                .filter(|n| n.is_finite() && *n >= 0.)
        };
        let (input, output) = (count(3), count(4));
        if input.is_none() && output.is_none() {
            continue;
        }
        let label = |column| row.get::<_, String>(column).ok().as_deref().and_then(name);
        let model = label(0).or_else(|| label(1));
        let provider = label(2);
        let family = match terminal::family(
            model.as_deref().unwrap_or_default(),
            provider.as_deref(),
        ) {
            ProviderFamily::Claude => "claude",
            ProviderFamily::OpenAi => "codex",
            ProviderFamily::Grok => "grok",
            ProviderFamily::Gemini => "gemini",
            ProviderFamily::Other => "other",
        };
        let model_label = model
            .or(provider)
            .unwrap_or_else(|| "Unattributed".into());
        *groups
            .entry(family.into())
            .or_default()
            .entry(model_label)
            .or_default() += input.unwrap_or_default() + output.unwrap_or_default();
    }
    let mut providers: Vec<_> = groups
        .into_iter()
        .map(|(id, models)| {
            let mut models: Vec<_> = models
                .into_iter()
                .map(|(model, tokens)| ModelUsage { model, tokens })
                .collect();
            models.sort_by(|a, b| b.tokens.total_cmp(&a.tokens).then_with(|| a.model.cmp(&b.model)));
            Provider {
                name: id.clone(),
                id,
                today: models.iter().map(|m| m.tokens).sum(),
                models,
                ..Provider::default()
            }
        })
        .collect();
    providers.sort_by(|a, b| b.today.total_cmp(&a.today).then_with(|| a.id.cmp(&b.id)));
    Ok(providers)
}

fn name(value: &str) -> Option<String> {
    let cleaned = terminal::clean(value);
    let name = cleaned.trim();
    (!name.is_empty() && name != "--" && !name.eq_ignore_ascii_case("unknown"))
        .then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recap::ms;
    use serde_json::{Value, json};

    fn utc(seconds: i64) -> Option<platform::LocalTime> {
        let text = iso(seconds as f64 * 1000.);
        let n = |r: std::ops::Range<usize>| text[r].parse::<i32>().unwrap_or(0);
        Some(platform::LocalTime {
            year: n(0..4),
            month0: n(5..7) - 1,
            day: n(8..10),
            hour: n(11..13),
            minute: n(14..16),
            second: n(17..19),
        })
    }

    fn v2_db() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!("../../../../checks/fixtures/t3-schema.sql"))
            .unwrap();
        db
    }

    fn insert_thread(db: &Connection, id: &str, updated_at: &str) {
        db.execute(
            &format!(
                "INSERT INTO {PREFIX}threads
                 (thread_id,project_id,title,default_provider,runtime_mode,interaction_mode,created_at,updated_at,payload_json)
                 VALUES(?1,'p1','T','codex','auto','default',?2,?2,'{{}}')"
            ),
            params![id, updated_at],
        )
        .unwrap();
    }

    fn insert_provider_thread(db: &Connection, pt_id: &str, thread_id: &str, provider: &str, updated_at: &str) {
        db.execute(
            &format!(
                "INSERT INTO {PREFIX}provider_threads
                 (provider_thread_id,thread_id,provider,status,updated_at,payload_json)
                 VALUES(?1,?2,?3,'idle',?4,'{{}}')"
            ),
            params![pt_id, thread_id, provider, updated_at],
        )
        .unwrap();
    }

    fn insert_turn(
        db: &Connection,
        id: &str,
        thread_id: &str,
        pt_id: &str,
        node_id: &str,
        ordinal: i64,
        completed_at: &str,
        payload: Value,
    ) {
        db.execute(
            &format!(
                "INSERT INTO {PREFIX}provider_turns
                 (provider_turn_id,thread_id,provider_thread_id,node_id,ordinal,status,completed_at,payload_json)
                 VALUES(?1,?2,?3,?4,?5,'completed',?6,?7)"
            ),
            params![id, thread_id, pt_id, node_id, ordinal, completed_at, payload.to_string()],
        )
        .unwrap();
    }

    #[test]
    fn uses_reported_turn_totals_in_the_day_once_per_turn() {
        let db = v2_db();
        let day = "2026-11-28T00:00:00.000Z";
        let now = "2026-11-28T12:00:00.000Z";
        insert_thread(&db, "th-codex", "2026-11-28T09:00:00.000Z");
        insert_thread(&db, "th-claude", "2026-11-28T08:00:00.000Z");
        insert_thread(&db, "th-old", "2026-11-27T23:59:59.000Z");
        insert_provider_thread(&db, "pt-codex", "th-codex", "codex", "2026-11-28T09:00:00.000Z");
        insert_provider_thread(&db, "pt-claude", "th-claude", "claude", "2026-11-28T08:00:00.000Z");
        insert_provider_thread(&db, "pt-old", "th-old", "codex", "2026-11-27T23:59:59.000Z");

        // Run supplies modelSelection fallback when the turn payload has no model.
        db.execute(
            &format!(
                "INSERT INTO {PREFIX}runs
                 (run_id,thread_id,ordinal,provider,provider_thread_id,status,requested_at,payload_json)
                 VALUES('r1','th-claude',1,'claude','pt-claude','completed','2026-11-28T07:59:00.000Z',?1)"
            ),
            params![json!({"modelSelection": {"model": "claude-sonnet-4-6"}}).to_string()],
        )
        .unwrap();
        db.execute(
            &format!(
                "INSERT INTO {PREFIX}nodes
                 (node_id,thread_id,run_id,root_node_id,kind,status,payload_json)
                 VALUES('n1','th-claude','r1','n1','turn','completed','{{}}')"
            ),
            [],
        )
        .unwrap();

        // Yesterday's turn: excluded.
        insert_turn(
            &db,
            "t-old",
            "th-old",
            "pt-old",
            "n0",
            1,
            "2026-11-27T23:59:59.000Z",
            json!({"model": "gpt-5.4", "turnTokenUsage": {"inputTokens": 9000, "outputTokens": 1000}}),
        );
        // Unavailable turn: excluded.
        insert_turn(
            &db,
            "t-unavail",
            "th-codex",
            "pt-codex",
            "n-u",
            1,
            "2026-11-28T08:30:00.000Z",
            json!({"model": "gpt-5.4", "turnTokenUsage": {"usageStatus": "unavailable", "inputTokens": 5000}}),
        );
        // Two codex turns today.
        insert_turn(
            &db,
            "t-1",
            "th-codex",
            "pt-codex",
            "n-1",
            2,
            "2026-11-28T08:45:00.000Z",
            json!({"model": "gpt-5.4", "turnTokenUsage": {"inputTokens": 1000, "outputTokens": 250, "cachedInputTokens": 400}}),
        );
        insert_turn(
            &db,
            "t-2",
            "th-codex",
            "pt-codex",
            "n-2",
            3,
            "2026-11-28T09:00:00.000Z",
            json!({"model": "gpt-5.4", "turnTokenUsage": {"inputTokens": 500, "outputTokens": 50}}),
        );
        // Claude turn inheriting model from run.
        insert_turn(
            &db,
            "t-3",
            "th-claude",
            "pt-claude",
            "n1",
            1,
            "2026-11-28T08:00:00.000Z",
            json!({"turnTokenUsage": {"inputTokens": 3000, "outputTokens": 500}}),
        );

        let providers = read_providers(&db, ms(day).unwrap(), ms(now).unwrap() + 1.).unwrap();
        assert_eq!(providers.len(), 2);
        assert_eq!(providers[0].id, "claude");
        assert_eq!(providers[0].today, 3500.);
        assert_eq!(providers[0].models.len(), 1);
        assert_eq!(providers[0].models[0].model, "claude-sonnet-4-6");
        assert_eq!(providers[1].id, "codex");
        assert_eq!(providers[1].today, 1800.);
        assert_eq!(providers[1].models[0].model, "gpt-5.4");
        assert_eq!(providers[1].models[0].tokens, 1800.);
    }

    #[test]
    fn query_plan_uses_provider_turns_thread_index() {
        let db = v2_db();
        let sql = format!("EXPLAIN QUERY PLAN {}", turns_sql());
        let mut stmt = db.prepare(&sql).unwrap();
        let details: Vec<String> = stmt
            .query_map(
                params!["2026-11-28T00:00:00.000Z", "2026-11-28T12:00:00.001Z"],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert!(
            details.iter().any(|d| d.contains("orchestration_v2_projection_provider_turns_thread_idx")),
            "expected provider_turns to use thread_id index, got plan: {details:?}"
        );
        assert!(
            !details.iter().any(|d| d.contains("SCAN t")),
            "provider_turns must not full-table-scan, got plan: {details:?}"
        );
    }

    #[test]
    fn legacy_schema_without_provider_turns_returns_empty() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(include_str!(
            "../../../../checks/fixtures/t3-schema-legacy-054.sql"
        ))
        .unwrap();
        let mut tracker = Tracker::default();
        let usage = tracker.poll_with(&db, ms("2026-11-28T12:00:00.000Z").unwrap(), (1, 1), &utc);
        assert!(usage.providers.is_empty());
        assert_eq!(usage.source, SOURCE_LABEL);
    }

    #[test]
    fn tracker_caches_when_version_unchanged_and_refreshes_on_new_day() {
        let db = v2_db();
        insert_thread(&db, "th-1", "2026-11-28T10:00:00.000Z");
        insert_provider_thread(&db, "pt-1", "th-1", "gemini", "2026-11-28T10:00:00.000Z");
        insert_turn(
            &db,
            "t-1",
            "th-1",
            "pt-1",
            "n-1",
            1,
            "2026-11-28T10:00:00.000Z",
            json!({"model": "gemini-4-neon", "turnTokenUsage": {"inputTokens": 400, "outputTokens": 100}}),
        );
        let mut tracker = Tracker::default();
        let t0 = ms("2026-11-28T10:05:00.000Z").unwrap();
        let first = tracker.poll_with(&db, t0, (1, 1), &utc);
        assert_eq!(first.providers.len(), 1);
        assert_eq!(first.providers[0].today, 500.);

        // Same version hours later on the same day -> cached without re-querying.
        let cached = tracker.poll_with(&db, t0 + 3_600_000., (1, 1), &utc);
        assert!(Arc::ptr_eq(&first, &cached));

        // New version within REFRESH_MS -> still throttled.
        let throttled = tracker.poll_with(&db, t0 + 5_000., (2, 1), &utc);
        assert!(Arc::ptr_eq(&first, &throttled));

        // Next local day -> refreshes immediately even if DB version didn't change.
        let next_day = tracker.poll_with(&db, ms("2026-11-29T00:01:00.000Z").unwrap(), (1, 1), &utc);
        assert!(!Arc::ptr_eq(&first, &next_day));
        assert!(next_day.providers.is_empty());
    }
}
