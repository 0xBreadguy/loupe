//! Read only quota metadata from recent Codex rollout token-count events.
//! The session format comes from Codex's rollout token_count and RateLimitSnapshot types.
use crate::{
    overview::{Limit, Provider},
    platform, recap,
};
use serde::Deserialize;
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const DAY_MS: f64 = 86_400_000.;
const FAST_TAIL_BYTES: u64 = 128 * 1024;
const MAX_TAIL_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct Event {
    timestamp: String,
    #[serde(rename = "type")]
    kind: String,
    payload: Payload,
}

#[derive(Deserialize)]
struct Payload {
    #[serde(rename = "type")]
    kind: String,
    rate_limits: Option<Quota>,
}

#[derive(Deserialize)]
struct Quota {
    limit_id: Option<String>,
    plan_type: Option<String>,
    primary: Option<Window>,
    secondary: Option<Window>,
}

#[derive(Deserialize)]
struct Window {
    used_percent: f64,
    window_minutes: u32,
    resets_at: i64,
}

impl Quota {
    fn provider(self, now: f64, at: f64) -> Option<Provider> {
        let mut limits = Vec::new();
        for window in [self.primary, self.secondary].into_iter().flatten() {
            let label = match window.window_minutes {
                300 => "5-hour",
                10_080 => "Weekly",
                _ => continue,
            };
            let duration = f64::from(window.window_minutes) * 60_000.;
            let reset = window.resets_at as f64 * 1000.;
            if reset <= now
                || reset > at + duration + 60_000.
                || !window.used_percent.is_finite()
                || window.used_percent < 0.
                || limits.iter().any(|limit: &Limit| limit.label == label)
            {
                continue;
            }
            limits.push(Limit {
                label: label.into(),
                percent: (window.used_percent / 100.).min(1.),
                resets_at: Some(reset),
                window_ms: Some(duration),
                elapsed: Some((1. - (reset - now) / duration).clamp(0., 1.)),
                ..Limit::default()
            });
        }
        limits.sort_by_key(|limit| limit.label == "Weekly");
        (!limits.is_empty()).then(|| Provider {
            id: "codex".into(),
            name: "Codex".into(),
            tier: self
                .plan_type
                .as_deref()
                .and_then(super::daily_usage::name)
                .unwrap_or_default(),
            limits,
            stale: now - at > 15. * 60_000.,
            ..Provider::default()
        })
    }
}

fn latest(tail: &[u8], now: f64) -> Option<(f64, Quota)> {
    tail.rsplit(|b| *b == b'\n')
        .filter(|line| {
            line.windows(b"\"rate_limits\"".len())
                .any(|w| w == b"\"rate_limits\"")
        })
        .filter_map(|line| {
            let event: Event = serde_json::from_slice(line).ok()?;
            let at = recap::ms(&event.timestamp)?;
            let quota = event.payload.rate_limits?;
            (event.kind == "event_msg"
                && event.payload.kind == "token_count"
                && quota.limit_id.as_deref().is_none_or(|id| id == "codex")
                && (now - 8. * DAY_MS..=now + 60_000.).contains(&at))
            .then_some((at, quota))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
}

fn tail(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let start = file.metadata().ok()?.len().saturating_sub(max_bytes);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes).ok()?;
    Some(bytes)
}

fn read_latest_from_file(path: &Path, now: f64) -> Option<(f64, Quota)> {
    let fast = tail(path, FAST_TAIL_BYTES)?;
    if let Some(found) = latest(&fast, now) {
        return Some(found);
    }
    if fast.len() < FAST_TAIL_BYTES as usize {
        return None;
    }
    latest(&tail(path, MAX_TAIL_BYTES)?, now)
}

pub(crate) fn read(database: &Path, now: f64) -> Option<Provider> {
    let home = PathBuf::from(platform::home_dir()?);
    // A snapshot from another machine or an explicit fixture has no local quota identity.
    if database != home.join(".t3").join("userdata").join("statev2.sqlite") {
        return None;
    }
    let codex = std::env::var_os("CODEX_HOME")
        .filter(|p| !p.is_empty())
        .map_or_else(|| home.join(".codex"), PathBuf::from);
    if !codex.is_absolute() {
        return None;
    }
    let root = codex.join("sessions");
    let mut files = Vec::new();
    for day in 0..=7 {
        let date = recap::local_date(&platform::local_time, now - f64::from(day) * DAY_MS);
        let folder = date
            .split('-')
            .fold(root.clone(), |path, part| path.join(part));
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        files.extend(entries.flatten().filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            if !name.starts_with("rollout-")
                || !name.ends_with(".jsonl")
                || !entry.file_type().ok()?.is_file()
            {
                return None;
            }
            Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        }));
    }
    files.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    files.dedup_by(|a, b| a.1 == b.1);
    let mut best: Option<(f64, Quota)> = None;
    for (modified, path) in files.iter().take(12) {
        if let Some((best_at, _)) = &best {
            if let Ok(since_epoch) = modified.duration_since(std::time::UNIX_EPOCH) {
                let mtime_ms = since_epoch.as_secs_f64() * 1000.;
                if mtime_ms + 60_000. < *best_at {
                    break;
                }
            }
        }
        if let Some(found) = read_latest_from_file(path, now) {
            if best.as_ref().is_none_or(|(at, _)| found.0 > *at) {
                best = Some(found);
            }
        }
    }
    let (at, quota) = best?;
    quota.provider(now, at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_windows_by_duration_and_ignores_expired_or_model_limits() {
        let at = recap::ms("2026-11-28T12:00:00Z").unwrap();
        let event = |id: &str, used: f64| {
            json!({
                "timestamp": "2026-11-28T12:00:00Z", "type": "event_msg",
                "payload": {"type": "token_count", "rate_limits": {"limit_id": id,
                    "primary": {"used_percent": 40, "window_minutes": 10080, "resets_at": (at / 1000.) as i64 + 86400},
                    "secondary": {"used_percent": used, "window_minutes": 300, "resets_at": (at / 1000.) as i64 + 3600}
                }}
            })
        };
        let data = format!(
            "partial line\n{}\n{}\n",
            event("codex", 25.),
            event("spark", 99.)
        );
        let (stamp, quota) = latest(data.as_bytes(), at).unwrap();
        let limits = quota.provider(at, stamp).unwrap().limits;
        assert_eq!(
            (limits[0].label.as_str(), limits[0].percent),
            ("5-hour", 0.25)
        );
        assert_eq!(
            (limits[1].label.as_str(), limits[1].percent),
            ("Weekly", 0.4)
        );
        let (_, quota) = latest(data.as_bytes(), at).unwrap();
        assert_eq!(quota.provider(at + 3_600_000., at).unwrap().limits.len(), 1);
    }
}
