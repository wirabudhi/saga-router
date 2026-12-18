//! Which accounts are resting, kept in memory and mirrored to `state.sqlite`.

use std::collections::HashMap;
use std::sync::Mutex;

use saga_store::Cooldown;

/// Model name used for cooldowns that cover every model of an account.
pub const ALL_MODELS: &str = "*";

type Key = (String, String, String);

pub struct Health {
    cooldowns: Mutex<HashMap<Key, Cooldown>>,
    /// Round-robin cursor per provider id.
    cursors: Mutex<HashMap<String, usize>>,
    /// Round-robin combos by name: `(start index, requests sent to it so far)`.
    combo_turns: Mutex<HashMap<String, (usize, u32)>>,
}

fn key(provider: &str, account: &str, model: &str) -> Key {
    (provider.to_string(), account.to_string(), model.to_string())
}

impl Health {
    pub fn new(loaded: Vec<Cooldown>) -> Health {
        let map = loaded
            .into_iter()
            .map(|c| (key(&c.provider, &c.account, &c.model), c))
            .collect();
        Health {
            cooldowns: Mutex::new(map),
            cursors: Mutex::new(HashMap::new()),
            combo_turns: Mutex::new(HashMap::new()),
        }
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Cooldown>> {
        self.cooldowns.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// When this account may serve this model again, if it is resting now.
    pub fn resting_until(&self, provider: &str, account: &str, model: &str, now_ms: i64) -> Option<i64> {
        let map = self.map();
        [model, ALL_MODELS]
            .iter()
            .filter_map(|m| map.get(&key(provider, account, m)))
            .map(|c| c.until_ms)
            .filter(|until| *until > now_ms)
            .max()
    }

    /// Current backoff level for this account and model.
    pub fn backoff_level(&self, provider: &str, account: &str, model: &str) -> u32 {
        self.map().get(&key(provider, account, model)).map(|c| c.backoff_level).unwrap_or(0)
    }

    pub fn set(&self, c: Cooldown) {
        self.map().insert(key(&c.provider, &c.account, &c.model), c);
    }

    /// Forget a model cooldown after a success. Returns true if one existed.
    pub fn clear(&self, provider: &str, account: &str, model: &str) -> bool {
        self.map().remove(&key(provider, account, model)).is_some()
    }

    /// Forget every cooldown of one account.
    pub fn clear_account(&self, provider: &str, account: &str) {
        self.map().retain(|(p, a, _), _| !(p == provider && a == account));
    }

    pub fn snapshot(&self) -> Vec<Cooldown> {
        self.map().values().cloned().collect()
    }

    /// Next round-robin start offset for a provider.
    pub fn next_cursor(&self, provider: &str) -> usize {
        let mut cursors = self.cursors.lock().unwrap_or_else(|e| e.into_inner());
        let c = cursors.entry(provider.to_string()).or_insert(0);
        let now = *c;
        *c = c.wrapping_add(1);
        now
    }

    /// Where a round-robin combo of `len` models starts this request. Each
    /// model serves `sticky` requests in a row before the next takes over.
    pub fn combo_start(&self, combo: &str, len: usize, sticky: u32) -> usize {
        if len <= 1 {
            return 0;
        }
        let mut turns = self.combo_turns.lock().unwrap_or_else(|e| e.into_inner());
        let (index, used) = turns.entry(combo.to_string()).or_insert((0, 0));
        let start = *index % len;
        *used += 1;
        if *used >= sticky.max(1) {
            *index = (start + 1) % len;
            *used = 0;
        } else {
            *index = start;
        }
        start
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cd(model: &str, until: i64, level: u32) -> Cooldown {
        Cooldown {
            provider: "p".into(),
            account: "a".into(),
            model: model.into(),
            until_ms: until,
            backoff_level: level,
            last_error: None,
        }
    }

    #[test]
    fn model_and_account_wide_cooldowns() {
        let h = Health::new(vec![cd("m", 100, 2)]);
        assert_eq!(h.resting_until("p", "a", "m", 50), Some(100));
        assert_eq!(h.resting_until("p", "a", "other", 50), None);
        assert_eq!(h.resting_until("p", "a", "m", 150), None);
        assert_eq!(h.backoff_level("p", "a", "m"), 2);
        h.set(cd(ALL_MODELS, 300, 0));
        assert_eq!(h.resting_until("p", "a", "other", 150), Some(300));
        assert!(h.clear("p", "a", "m"));
        assert!(!h.clear("p", "a", "m"));
    }

    #[test]
    fn combo_turns_respect_sticky_limit() {
        let h = Health::new(vec![]);
        let starts: Vec<_> = (0..6).map(|_| h.combo_start("a", 3, 2)).collect();
        assert_eq!(starts, vec![0, 0, 1, 1, 2, 2]);
        assert_eq!(h.combo_start("b", 2, 1), 0);
        assert_eq!(h.combo_start("b", 2, 1), 1);
        assert_eq!(h.combo_start("b", 2, 1), 0);
        assert_eq!(h.combo_start("c", 1, 1), 0);
    }

    #[test]
    fn cursors_advance() {
        let h = Health::new(vec![]);
        assert_eq!((h.next_cursor("b"), h.next_cursor("b"), h.next_cursor("a")), (0, 1, 0));
        assert_eq!(h.next_cursor("z"), 0);
    }
}
