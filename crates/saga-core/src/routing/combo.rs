//! Model combo data structures and rotation strategies.
//!
//! Mirrors upstream `open-sse/services/combo.js`.

use serde::{Deserialize, Serialize};

/// Strategy used by a combo to order and fallback between member models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ComboStrategy {
    /// Try member models in top-down order on each request.
    #[default]
    Fallback,
    /// Rotate starting member model across requests using sticky limit.
    RoundRobin,
    /// Intelligent routing (System One router).
    Smart,
}

/// Definition of a model combo (virtual model routing to an ordered list of targets).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComboDefinition {
    /// Unique identifier for the combo.
    pub id: String,
    /// Display / alias name for the combo (e.g. "claude-all").
    pub name: String,
    /// Optional combo kind or classification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Ordered member models (e.g. `["anthropic/claude-3-5-sonnet", "openai/gpt-4o"]`).
    pub models: Vec<String>,
}

/// In-memory per-combo rotation tracker for round-robin strategies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ComboRotationState {
    /// Current model index within the combo's model list.
    pub index: usize,
    /// Number of consecutive requests served by the current model index.
    pub consecutive_use_count: u32,
}

impl ComboRotationState {
    /// Create a new, uninitialized rotation state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset rotation back to the first model.
    pub fn reset(&mut self) {
        self.index = 0;
        self.consecutive_use_count = 0;
    }

    /// Rotate model list based on strategy and sticky limit, updating rotation state.
    pub fn get_rotated_models(
        &mut self,
        models: &[String],
        strategy: ComboStrategy,
        sticky_limit: u32,
    ) -> Vec<String> {
        if models.len() <= 1 || strategy != ComboStrategy::RoundRobin {
            return models.to_vec();
        }

        let normalized_sticky_limit = sticky_limit.max(1);
        let current_index = self.index % models.len();

        let mut rotated = Vec::with_capacity(models.len());
        rotated.extend_from_slice(&models[current_index..]);
        rotated.extend_from_slice(&models[..current_index]);

        let next_use_count = self.consecutive_use_count + 1;
        if next_use_count >= normalized_sticky_limit {
            self.index = (current_index + 1) % models.len();
            self.consecutive_use_count = 0;
        } else {
            self.index = current_index;
            self.consecutive_use_count = next_use_count;
        }

        rotated
    }
}

/// Helper function to rotate model list using a mutable reference to rotation state.
pub fn get_rotated_models(
    state: &mut ComboRotationState,
    models: &[String],
    strategy: ComboStrategy,
    sticky_limit: u32,
) -> Vec<String> {
    state.get_rotated_models(models, strategy, sticky_limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_combo_strategy_serde() {
        assert_eq!(
            serde_json::to_string(&ComboStrategy::Fallback).unwrap(),
            "\"fallback\""
        );
        assert_eq!(
            serde_json::to_string(&ComboStrategy::RoundRobin).unwrap(),
            "\"round-robin\""
        );
        assert_eq!(
            serde_json::to_string(&ComboStrategy::Smart).unwrap(),
            "\"smart\""
        );

        let parsed: ComboStrategy = serde_json::from_str("\"round-robin\"").unwrap();
        assert_eq!(parsed, ComboStrategy::RoundRobin);
    }

    #[test]
    fn test_combo_definition_serde() {
        let combo = ComboDefinition {
            id: "combo-1".into(),
            name: "fast-models".into(),
            kind: Some("llm".into()),
            models: vec!["openai/gpt-4o-mini".into(), "anthropic/claude-3-haiku".into()],
        };

        let json = serde_json::to_string(&combo).unwrap();
        let deserialized: ComboDefinition = serde_json::from_str(&json).unwrap();
        assert_eq!(combo, deserialized);
    }

    #[test]
    fn test_fallback_strategy_does_not_rotate() {
        let mut state = ComboRotationState::new();
        let models = vec!["m1".into(), "m2".into(), "m3".into()];

        for _ in 0..5 {
            let res = state.get_rotated_models(&models, ComboStrategy::Fallback, 1);
            assert_eq!(res, models);
            assert_eq!(state.index, 0);
            assert_eq!(state.consecutive_use_count, 0);
        }
    }

    #[test]
    fn test_round_robin_rotation_sticky_limit_1() {
        let mut state = ComboRotationState::new();
        let models = vec!["m1".into(), "m2".into(), "m3".into()];

        // Call 1: yields [m1, m2, m3], next index advances to 1
        let r1 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 1);
        assert_eq!(r1, vec!["m1", "m2", "m3"]);
        assert_eq!(state.index, 1);
        assert_eq!(state.consecutive_use_count, 0);

        // Call 2: yields [m2, m3, m1], next index advances to 2
        let r2 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 1);
        assert_eq!(r2, vec!["m2", "m3", "m1"]);
        assert_eq!(state.index, 2);
        assert_eq!(state.consecutive_use_count, 0);

        // Call 3: yields [m3, m1, m2], next index wraps to 0
        let r3 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 1);
        assert_eq!(r3, vec!["m3", "m1", "m2"]);
        assert_eq!(state.index, 0);
        assert_eq!(state.consecutive_use_count, 0);

        // Call 4: back to [m1, m2, m3]
        let r4 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 1);
        assert_eq!(r4, vec!["m1", "m2", "m3"]);
        assert_eq!(state.index, 1);
    }

    #[test]
    fn test_round_robin_rotation_sticky_limit_2() {
        let mut state = ComboRotationState::new();
        let models = vec!["m1".into(), "m2".into()];

        // Call 1: yields [m1, m2], count becomes 1, index remains 0
        let r1 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 2);
        assert_eq!(r1, vec!["m1", "m2"]);
        assert_eq!(state.index, 0);
        assert_eq!(state.consecutive_use_count, 1);

        // Call 2: yields [m1, m2], count reaches limit (2), index advances to 1, count resets
        let r2 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 2);
        assert_eq!(r2, vec!["m1", "m2"]);
        assert_eq!(state.index, 1);
        assert_eq!(state.consecutive_use_count, 0);

        // Call 3: yields [m2, m1], count becomes 1, index remains 1
        let r3 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 2);
        assert_eq!(r3, vec!["m2", "m1"]);
        assert_eq!(state.index, 1);
        assert_eq!(state.consecutive_use_count, 1);

        // Call 4: yields [m2, m1], count reaches limit, index wraps to 0, count resets
        let r4 = state.get_rotated_models(&models, ComboStrategy::RoundRobin, 2);
        assert_eq!(r4, vec!["m2", "m1"]);
        assert_eq!(state.index, 0);
        assert_eq!(state.consecutive_use_count, 0);
    }

    #[test]
    fn test_empty_or_single_model_list() {
        let mut state = ComboRotationState::new();
        let empty: Vec<String> = vec![];
        assert_eq!(
            state.get_rotated_models(&empty, ComboStrategy::RoundRobin, 1),
            empty
        );

        let single = vec!["only".to_string()];
        assert_eq!(
            state.get_rotated_models(&single, ComboStrategy::RoundRobin, 1),
            single
        );
        assert_eq!(state.index, 0);
    }
}
