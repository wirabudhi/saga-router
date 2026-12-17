//! Account selection, filtering, and priority/round-robin rotation.
//!
//! Mirrors upstream `open-sse/services/accountFallback.js` and `src/sse/services/auth.js`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::error_rules::{
    build_model_lock_key, is_model_lock_active, parse_iso_to_epoch_ms, MODEL_LOCK_ALL,
};

/// Fallback / load balancing strategy across multiple accounts of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AccountStrategy {
    /// Always prefer the highest priority (or first) available account.
    #[default]
    FillFirst,
    /// Distribute requests across accounts using sticky limits and recency.
    RoundRobin,
}

/// Helper to inspect connection properties relevant to availability filtering.
pub trait ConnectionFilter {
    /// Whether the connection is active.
    fn is_active(&self) -> bool;
    /// Identifier of the connection.
    fn id(&self) -> Option<&str>;
    /// Whether the connection has an active model lock for `model` or globally.
    fn is_model_locked(&self, model: Option<&str>, now_epoch_ms: i64) -> bool;
}

fn get_conn_str_field<'a>(conn: &'a Value, key: &str) -> Option<&'a str> {
    conn.get(key)
        .and_then(Value::as_str)
        .or_else(|| conn.get("data").and_then(|d| d.get(key)).and_then(Value::as_str))
}

impl ConnectionFilter for Value {
    fn is_active(&self) -> bool {
        match self.get("isActive") {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_i64() == Some(1),
            None => true,
            _ => false,
        }
    }

    fn id(&self) -> Option<&str> {
        self.get("id").and_then(Value::as_str)
    }

    fn is_model_locked(&self, model: Option<&str>, now_epoch_ms: i64) -> bool {
        if let Some(m) = model {
            let model_key = build_model_lock_key(m);
            let model_expiry = get_conn_str_field(self, &model_key);
            if is_model_lock_active(model_expiry, now_epoch_ms) {
                return true;
            }
        }

        let all_expiry = get_conn_str_field(self, MODEL_LOCK_ALL);
        is_model_lock_active(all_expiry, now_epoch_ms)
    }
}

/// Check if a connection is currently available:
/// - isActive == true
/// - id not in excluded_connection_ids
/// - neither requested model lock nor global model lock is active
pub fn is_connection_available(
    conn: &Value,
    excluded_connection_ids: &[&str],
    model: Option<&str>,
    now_epoch_ms: i64,
) -> bool {
    if !conn.is_active() {
        return false;
    }
    if let Some(id) = conn.id() {
        if excluded_connection_ids.contains(&id) {
            return false;
        }
    }
    if conn.is_model_locked(model, now_epoch_ms) {
        return false;
    }
    true
}

/// Filter connections returning only those currently available.
pub fn filter_available_connections<'a>(
    connections: &'a [Value],
    excluded_connection_ids: &[&str],
    model: Option<&str>,
    now_epoch_ms: i64,
) -> Vec<&'a Value> {
    connections
        .iter()
        .filter(|c| is_connection_available(c, excluded_connection_ids, model, now_epoch_ms))
        .collect()
}

/// Select the best connection from a list according to strategy, locks, and preferences.
pub fn select_connection<'a>(
    connections: &'a [Value],
    strategy: AccountStrategy,
    sticky_limit: u32,
    preferred_id: Option<&str>,
    model: &str,
    now_epoch_ms: i64,
) -> Option<&'a Value> {
    select_connection_with_exclusions(
        connections,
        strategy,
        sticky_limit,
        preferred_id,
        &[],
        model,
        now_epoch_ms,
    )
}

/// Select connection with an explicit list of connection IDs to exclude (e.g. during retries).
pub fn select_connection_with_exclusions<'a>(
    connections: &'a [Value],
    strategy: AccountStrategy,
    sticky_limit: u32,
    preferred_id: Option<&str>,
    excluded_connection_ids: &[&str],
    model: &str,
    now_epoch_ms: i64,
) -> Option<&'a Value> {
    let available = filter_available_connections(
        connections,
        excluded_connection_ids,
        Some(model),
        now_epoch_ms,
    );

    if available.is_empty() {
        return None;
    }

    // Pin to preferred connection if specified and available
    if let Some(pref_id) = preferred_id {
        if let Some(conn) = available.iter().find(|c| c.id() == Some(pref_id)) {
            return Some(*conn);
        }
    }

    match strategy {
        AccountStrategy::FillFirst => {
            // Sort by priority ascending (lower number = higher priority, default 999)
            let mut sorted = available;
            sorted.sort_by_key(|c| match c.get("priority") {
                Some(Value::Number(n)) => n.as_i64().unwrap_or(999),
                Some(Value::String(s)) => s.parse::<i64>().unwrap_or(999),
                _ => 999,
            });
            Some(sorted[0])
        }
        AccountStrategy::RoundRobin => {
            if available.len() == 1 {
                return Some(available[0]);
            }

            struct Candidate<'a> {
                conn: &'a Value,
                last_used_ms: Option<i64>,
                consecutive_count: u32,
                priority: i64,
                original_index: usize,
            }

            let candidates: Vec<Candidate<'a>> = available
                .iter()
                .enumerate()
                .map(|(idx, &c)| {
                    let last_used_ms = c
                        .get("lastUsedAt")
                        .and_then(Value::as_str)
                        .and_then(parse_iso_to_epoch_ms);
                    let consecutive_count = match c.get("consecutiveUseCount") {
                        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) as u32,
                        Some(Value::String(s)) => s.parse::<u32>().unwrap_or(0),
                        _ => 0,
                    };
                    let priority = match c.get("priority") {
                        Some(Value::Number(n)) => n.as_i64().unwrap_or(999),
                        Some(Value::String(s)) => s.parse::<i64>().unwrap_or(999),
                        _ => 999,
                    };
                    Candidate {
                        conn: c,
                        last_used_ms,
                        consecutive_count,
                        priority,
                        original_index: idx,
                    }
                })
                .collect();

            // 1. Sort by recency (most recent first) to find current candidate
            let mut by_recency = candidates;
            by_recency.sort_by(|a, b| {
                match (a.last_used_ms, b.last_used_ms) {
                    (None, None) => a
                        .priority
                        .cmp(&b.priority)
                        .then_with(|| a.original_index.cmp(&b.original_index)),
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (Some(a_t), Some(b_t)) => {
                        b_t.cmp(&a_t).then_with(|| a.priority.cmp(&b.priority))
                    }
                }
            });

            let current = &by_recency[0];
            let effective_sticky = sticky_limit.max(1);

            if current.last_used_ms.is_some() && current.consecutive_count < effective_sticky {
                // Stay with current account
                return Some(current.conn);
            }

            // 2. Pick least recently used (unused accounts first, then oldest lastUsedAt)
            let mut by_oldest = by_recency;
            by_oldest.sort_by(|a, b| {
                match (a.last_used_ms, b.last_used_ms) {
                    (None, None) => a
                        .priority
                        .cmp(&b.priority)
                        .then_with(|| a.original_index.cmp(&b.original_index)),
                    (None, Some(_)) => std::cmp::Ordering::Less, // Unused accounts come first
                    (Some(_), None) => std::cmp::Ordering::Greater,
                    (Some(a_t), Some(b_t)) => {
                        a_t.cmp(&b_t).then_with(|| a.priority.cmp(&b.priority))
                    }
                }
            });

            Some(by_oldest[0].conn)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_account_strategy_serde() {
        assert_eq!(
            serde_json::to_string(&AccountStrategy::FillFirst).unwrap(),
            "\"fill-first\""
        );
        assert_eq!(
            serde_json::to_string(&AccountStrategy::RoundRobin).unwrap(),
            "\"round-robin\""
        );

        let parsed: AccountStrategy = serde_json::from_str("\"fill-first\"").unwrap();
        assert_eq!(parsed, AccountStrategy::FillFirst);
    }

    #[test]
    fn test_filtering_inactive_connections() {
        let conns = vec![
            json!({ "id": "c1", "isActive": false }),
            json!({ "id": "c2", "isActive": 0 }),
            json!({ "id": "c3", "isActive": true }),
            json!({ "id": "c4", "isActive": 1 }),
            json!({ "id": "c5" }), // missing isActive defaults to true
        ];

        let available = filter_available_connections(&conns, &[], None, 1000);
        let ids: Vec<&str> = available.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["c3", "c4", "c5"]);
    }

    #[test]
    fn test_filtering_excluded_connection_ids() {
        let conns = vec![
            json!({ "id": "c1", "isActive": true }),
            json!({ "id": "c2", "isActive": true }),
            json!({ "id": "c3", "isActive": true }),
        ];

        let available = filter_available_connections(&conns, &["c2"], None, 1000);
        let ids: Vec<&str> = available.iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["c1", "c3"]);
    }

    #[test]
    fn test_filtering_model_locks() {
        let now = 1_700_000_000_000i64;
        let future = "2026-11-07T12:00:00Z";
        let future_ms = parse_iso_to_epoch_ms(future).unwrap();
        assert!(future_ms > now);

        let conns = vec![
            // c1: locked specifically for gpt-4o
            json!({ "id": "c1", "isActive": true, "modelLock_gpt-4o": future }),
            // c2: locked for all models
            json!({ "id": "c2", "isActive": true, "modelLock___all": future }),
            // c3: locked for claude-3, but NOT gpt-4o
            json!({ "id": "c3", "isActive": true, "modelLock_claude-3": future }),
            // c4: unlocked
            json!({ "id": "c4", "isActive": true }),
        ];

        // For gpt-4o, c1 (model lock) and c2 (all lock) are filtered out
        let available_gpt4o = filter_available_connections(&conns, &[], Some("gpt-4o"), now);
        let ids_gpt4o: Vec<&str> = available_gpt4o
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids_gpt4o, vec!["c3", "c4"]);

        // For claude-3, c3 (model lock) and c2 (all lock) are filtered out
        let available_claude = filter_available_connections(&conns, &[], Some("claude-3"), now);
        let ids_claude: Vec<&str> = available_claude
            .iter()
            .map(|c| c["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids_claude, vec!["c1", "c4"]);
    }

    #[test]
    fn test_select_preferred_connection() {
        let conns = vec![
            json!({ "id": "c1", "priority": 1 }),
            json!({ "id": "c2", "priority": 2 }),
            json!({ "id": "c3", "priority": 3 }),
        ];

        // Even though c1 has highest priority, preferred_id = c2 wins
        let selected = select_connection(
            &conns,
            AccountStrategy::FillFirst,
            1,
            Some("c2"),
            "gpt-4o",
            1000,
        );
        assert_eq!(selected.unwrap()["id"], "c2");
    }

    #[test]
    fn test_select_fill_first_priority() {
        let conns = vec![
            json!({ "id": "c3", "priority": 3 }),
            json!({ "id": "c1", "priority": 1 }),
            json!({ "id": "c2", "priority": 2 }),
        ];

        let selected = select_connection(
            &conns,
            AccountStrategy::FillFirst,
            1,
            None,
            "gpt-4o",
            1000,
        );
        assert_eq!(selected.unwrap()["id"], "c1");
    }

    #[test]
    fn test_select_round_robin_sticky_and_switch() {
        let t1 = "2026-11-07T10:00:00Z";
        let t2 = "2026-11-07T11:00:00Z"; // more recent

        // c2 is most recent, with consecutiveUseCount = 1, sticky_limit = 2
        let conns = vec![
            json!({ "id": "c1", "lastUsedAt": t1, "consecutiveUseCount": 1 }),
            json!({ "id": "c2", "lastUsedAt": t2, "consecutiveUseCount": 1 }),
        ];

        // Should stick with c2
        let selected1 = select_connection(
            &conns,
            AccountStrategy::RoundRobin,
            2,
            None,
            "gpt-4o",
            1000,
        );
        assert_eq!(selected1.unwrap()["id"], "c2");

        // Now c2 reached sticky limit (count = 2)
        let conns_limit_reached = vec![
            json!({ "id": "c1", "lastUsedAt": t1, "consecutiveUseCount": 1 }),
            json!({ "id": "c2", "lastUsedAt": t2, "consecutiveUseCount": 2 }),
        ];

        // Should switch to least recently used (c1)
        let selected2 = select_connection(
            &conns_limit_reached,
            AccountStrategy::RoundRobin,
            2,
            None,
            "gpt-4o",
            1000,
        );
        assert_eq!(selected2.unwrap()["id"], "c1");
    }

    #[test]
    fn test_select_round_robin_prefers_unused_account() {
        let t1 = "2026-11-07T10:00:00Z";

        // c1 was used, reached sticky limit 1. c2 has never been used (lastUsedAt null).
        let conns = vec![
            json!({ "id": "c1", "lastUsedAt": t1, "consecutiveUseCount": 1 }),
            json!({ "id": "c2" }),
        ];

        let selected = select_connection(
            &conns,
            AccountStrategy::RoundRobin,
            1,
            None,
            "gpt-4o",
            1000,
        );
        assert_eq!(selected.unwrap()["id"], "c2");
    }

    #[test]
    fn test_select_with_no_available_returns_none() {
        let conns = vec![json!({ "id": "c1", "isActive": false })];
        assert!(select_connection(&conns, AccountStrategy::FillFirst, 1, None, "gpt-4o", 1000).is_none());
    }
}
