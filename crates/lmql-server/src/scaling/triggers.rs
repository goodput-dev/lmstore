//! Scale trigger detection
//!
//! Monitors system metrics and detects when scaling thresholds are exceeded.

use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

// Local humantime_serde for Duration serialization
mod humantime_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::time::Duration;

    pub fn serialize<S>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let millis = duration.as_millis();
        if millis < 1000 {
            format!("{}ms", millis).serialize(serializer)
        } else {
            format!("{}s", duration.as_secs()).serialize(serializer)
        }
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        let s = String::deserialize(deserializer)?;
        // Handle 'ms' suffix for milliseconds
        if s.ends_with("ms") {
            let num: u64 = s[..s.len() - 2]
                .parse()
                .map_err(serde::de::Error::custom)?;
            return Ok(Duration::from_millis(num));
        }
        // Simple parsing: look for 's', 'm', 'h', 'd' suffix
        let (num, unit) = s.split_at(s.len() - 1);
        let num: u64 = num.parse().map_err(serde::de::Error::custom)?;
        let secs = match unit {
            "s" => num,
            "m" => num * 60,
            "h" => num * 3600,
            "d" => num * 86400,
            _ => return Err(serde::de::Error::custom("unknown duration unit")),
        };
        Ok(Duration::from_secs(secs))
    }
}

/// Scale stage representing deployment complexity
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScaleStage {
    /// Stage 0: Single-node local mode
    Stage0,
    /// Stage 1: Single-node with S3 backend
    Stage1,
    /// Stage 2: Multi-node with coordinator
    Stage2,
    /// Stage 3: Sharded distributed deployment
    Stage3,
}

impl ScaleStage {
    /// Get numeric stage value (0-3)
    pub fn as_u8(&self) -> u8 {
        match self {
            ScaleStage::Stage0 => 0,
            ScaleStage::Stage1 => 1,
            ScaleStage::Stage2 => 2,
            ScaleStage::Stage3 => 3,
        }
    }

    /// Get human-readable description
    pub fn description(&self) -> &'static str {
        match self {
            ScaleStage::Stage0 => "Single-node local mode",
            ScaleStage::Stage1 => "Single-node with S3 backend",
            ScaleStage::Stage2 => "Multi-node with coordinator",
            ScaleStage::Stage3 => "Sharded distributed deployment",
        }
    }
}

impl Default for ScaleStage {
    fn default() -> Self {
        ScaleStage::Stage0
    }
}

/// Configuration for scale triggers
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScaleTriggerConfig {
    /// Memory usage threshold (0.0-1.0, default: 0.80)
    pub memory_threshold: f64,
    /// Query latency P95 threshold in milliseconds (default: 5000)
    pub query_latency_p95_ms: u64,
    /// Ingest queue depth threshold (default: 1000)
    pub ingest_queue_threshold: u64,
    /// Evaluation window for metrics (default: 5 minutes)
    #[serde(with = "humantime_serde")]
    pub evaluation_window: Duration,
    /// Cooldown between scale assessments (default: 10 minutes)
    #[serde(with = "humantime_serde")]
    pub cooldown: Duration,
    /// Minimum sustained duration for trigger activation (default: 2 minutes)
    #[serde(with = "humantime_serde")]
    pub sustained_duration: Duration,
}

impl Default for ScaleTriggerConfig {
    fn default() -> Self {
        Self {
            memory_threshold: 0.80,
            query_latency_p95_ms: 5000,
            ingest_queue_threshold: 1000,
            evaluation_window: Duration::from_secs(300),
            cooldown: Duration::from_secs(600),
            sustained_duration: Duration::from_secs(120),
        }
    }
}

/// State of a specific trigger
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TriggerState {
    /// Trigger is not active
    Normal,
    /// Trigger is warning (approaching threshold)
    Warning,
    /// Trigger is active (threshold exceeded)
    Active,
    /// Trigger is critical (significantly exceeded)
    Critical,
}

/// Status of a specific trigger
#[derive(Debug, Clone, Serialize)]
pub struct TriggerStatus {
    /// Trigger name
    pub name: String,
    /// Current state
    pub state: TriggerState,
    /// Current value
    pub current_value: f64,
    /// Threshold value
    pub threshold: f64,
    /// Percentage of threshold (current/threshold * 100)
    pub percentage: f64,
    /// Time since trigger became active (if active)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_since: Option<Duration>,
}

/// Overall scale assessment
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleAssessment {
    /// System is stable, no scaling needed
    Stable,
    /// Consider scaling up soon
    ScaleUpRecommended,
    /// Scaling up is urgent
    ScaleUpUrgent,
    /// System is over-provisioned, consider scaling down
    ScaleDownPossible,
}

/// Current scale status
#[derive(Debug, Clone, Serialize)]
pub struct ScaleStatus {
    /// Current deployment stage
    pub current_stage: ScaleStage,
    /// Individual trigger statuses
    pub triggers: Vec<TriggerStatus>,
    /// Overall assessment
    pub assessment: ScaleAssessment,
    /// Summary message
    pub summary: String,
    /// Time until next evaluation
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_evaluation_in: Option<Duration>,
}

/// Service for evaluating scale triggers
pub struct ScaleTriggerService {
    config: ScaleTriggerConfig,
    current_stage: ScaleStage,
    last_evaluation: Option<Instant>,
    trigger_activation_times: TriggerActivationTimes,
}

/// Tracks when triggers became active
#[derive(Debug, Default)]
struct TriggerActivationTimes {
    memory: Option<Instant>,
    query_latency: Option<Instant>,
    ingest_queue: Option<Instant>,
}

impl ScaleTriggerService {
    /// Create a new trigger service with default configuration
    pub fn new() -> Self {
        Self::with_config(ScaleTriggerConfig::default())
    }

    /// Create a new trigger service with custom configuration
    pub fn with_config(config: ScaleTriggerConfig) -> Self {
        Self {
            config,
            current_stage: ScaleStage::Stage0,
            last_evaluation: None,
            trigger_activation_times: TriggerActivationTimes::default(),
        }
    }

    /// Set the current deployment stage
    pub fn set_stage(&mut self, stage: ScaleStage) {
        self.current_stage = stage;
    }

    /// Get the current configuration
    pub fn config(&self) -> &ScaleTriggerConfig {
        &self.config
    }

    /// Evaluate current metrics and return scale status
    pub fn evaluate(&mut self, metrics: &SystemMetrics) -> ScaleStatus {
        let now = Instant::now();

        // Check cooldown
        let next_evaluation_in = self.last_evaluation.and_then(|last| {
            let elapsed = now.duration_since(last);
            if elapsed < self.config.cooldown {
                Some(self.config.cooldown - elapsed)
            } else {
                None
            }
        });

        // Evaluate individual triggers
        let memory_trigger = self.evaluate_memory_trigger(metrics.memory_usage, now);
        let latency_trigger = self.evaluate_latency_trigger(metrics.query_latency_p95_ms, now);
        let queue_trigger = self.evaluate_queue_trigger(metrics.ingest_queue_depth, now);

        let triggers = vec![memory_trigger, latency_trigger, queue_trigger];

        // Determine overall assessment
        let assessment = self.compute_assessment(&triggers);

        // Generate summary
        let summary = self.generate_summary(&triggers, assessment);

        // Update last evaluation time
        self.last_evaluation = Some(now);

        ScaleStatus {
            current_stage: self.current_stage,
            triggers,
            assessment,
            summary,
            next_evaluation_in,
        }
    }

    fn evaluate_memory_trigger(&mut self, current: f64, now: Instant) -> TriggerStatus {
        let threshold = self.config.memory_threshold;
        let percentage = (current / threshold) * 100.0;

        let state = if current >= threshold * 1.2 {
            TriggerState::Critical
        } else if current >= threshold {
            TriggerState::Active
        } else if current >= threshold * 0.8 {
            TriggerState::Warning
        } else {
            TriggerState::Normal
        };

        // Track activation time
        let active_since = Self::track_activation(
            state,
            &mut self.trigger_activation_times.memory,
            now,
        );

        TriggerStatus {
            name: "memory_usage".to_string(),
            state,
            current_value: current,
            threshold,
            percentage,
            active_since,
        }
    }

    fn evaluate_latency_trigger(&mut self, current_ms: u64, now: Instant) -> TriggerStatus {
        let threshold = self.config.query_latency_p95_ms as f64;
        let current = current_ms as f64;
        let percentage = (current / threshold) * 100.0;

        let state = if current >= threshold * 2.0 {
            TriggerState::Critical
        } else if current >= threshold {
            TriggerState::Active
        } else if current >= threshold * 0.7 {
            TriggerState::Warning
        } else {
            TriggerState::Normal
        };

        let active_since = Self::track_activation(
            state,
            &mut self.trigger_activation_times.query_latency,
            now,
        );

        TriggerStatus {
            name: "query_latency_p95".to_string(),
            state,
            current_value: current,
            threshold,
            percentage,
            active_since,
        }
    }

    fn evaluate_queue_trigger(&mut self, current: u64, now: Instant) -> TriggerStatus {
        let threshold = self.config.ingest_queue_threshold as f64;
        let current_f = current as f64;
        let percentage = (current_f / threshold) * 100.0;

        let state = if current_f >= threshold * 2.0 {
            TriggerState::Critical
        } else if current_f >= threshold {
            TriggerState::Active
        } else if current_f >= threshold * 0.7 {
            TriggerState::Warning
        } else {
            TriggerState::Normal
        };

        let active_since = Self::track_activation(
            state,
            &mut self.trigger_activation_times.ingest_queue,
            now,
        );

        TriggerStatus {
            name: "ingest_queue_depth".to_string(),
            state,
            current_value: current_f,
            threshold,
            percentage,
            active_since,
        }
    }

    fn track_activation(
        state: TriggerState,
        activation_time: &mut Option<Instant>,
        now: Instant,
    ) -> Option<Duration> {
        match state {
            TriggerState::Active | TriggerState::Critical => {
                if activation_time.is_none() {
                    *activation_time = Some(now);
                }
                activation_time.map(|t| now.duration_since(t))
            }
            _ => {
                *activation_time = None;
                None
            }
        }
    }

    fn compute_assessment(&self, triggers: &[TriggerStatus]) -> ScaleAssessment {
        let critical_count = triggers
            .iter()
            .filter(|t| t.state == TriggerState::Critical)
            .count();
        let active_count = triggers
            .iter()
            .filter(|t| t.state == TriggerState::Active)
            .count();
        let warning_count = triggers
            .iter()
            .filter(|t| t.state == TriggerState::Warning)
            .count();

        // Check for sustained active triggers
        let sustained_active = triggers.iter().any(|t| {
            t.active_since
                .map(|d| d >= self.config.sustained_duration)
                .unwrap_or(false)
        });

        if critical_count > 0 || (active_count >= 2 && sustained_active) {
            ScaleAssessment::ScaleUpUrgent
        } else if active_count > 0 && sustained_active {
            ScaleAssessment::ScaleUpRecommended
        } else if warning_count >= 2 {
            ScaleAssessment::ScaleUpRecommended
        } else if triggers.iter().all(|t| t.percentage < 30.0) {
            ScaleAssessment::ScaleDownPossible
        } else {
            ScaleAssessment::Stable
        }
    }

    fn generate_summary(&self, triggers: &[TriggerStatus], assessment: ScaleAssessment) -> String {
        match assessment {
            ScaleAssessment::Stable => {
                "System is operating within normal parameters.".to_string()
            }
            ScaleAssessment::ScaleUpRecommended => {
                let active: Vec<_> = triggers
                    .iter()
                    .filter(|t| matches!(t.state, TriggerState::Active | TriggerState::Warning))
                    .map(|t| t.name.as_str())
                    .collect();
                format!(
                    "Consider scaling up. Active triggers: {}",
                    active.join(", ")
                )
            }
            ScaleAssessment::ScaleUpUrgent => {
                let critical: Vec<_> = triggers
                    .iter()
                    .filter(|t| t.state == TriggerState::Critical)
                    .map(|t| t.name.as_str())
                    .collect();
                format!(
                    "Urgent: Scale up required. Critical triggers: {}",
                    critical.join(", ")
                )
            }
            ScaleAssessment::ScaleDownPossible => {
                "System is under-utilized. Consider scaling down to reduce costs.".to_string()
            }
        }
    }
}

impl Default for ScaleTriggerService {
    fn default() -> Self {
        Self::new()
    }
}

/// System metrics for trigger evaluation
#[derive(Debug, Clone, Default)]
pub struct SystemMetrics {
    /// Memory usage (0.0-1.0)
    pub memory_usage: f64,
    /// Query latency P95 in milliseconds
    pub query_latency_p95_ms: u64,
    /// Ingest queue depth
    pub ingest_queue_depth: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = ScaleTriggerConfig::default();
        assert_eq!(config.memory_threshold, 0.80);
        assert_eq!(config.query_latency_p95_ms, 5000);
        assert_eq!(config.ingest_queue_threshold, 1000);
    }

    #[test]
    fn test_stable_assessment() {
        let mut service = ScaleTriggerService::new();
        let metrics = SystemMetrics {
            memory_usage: 0.50,
            query_latency_p95_ms: 2000,
            ingest_queue_depth: 500,
        };

        let status = service.evaluate(&metrics);
        assert_eq!(status.assessment, ScaleAssessment::Stable);
    }

    #[test]
    fn test_scale_up_assessment() {
        let mut service = ScaleTriggerService::new();
        let metrics = SystemMetrics {
            memory_usage: 0.90, // Over threshold
            query_latency_p95_ms: 2000,
            ingest_queue_depth: 500,
        };

        let status = service.evaluate(&metrics);

        // First evaluation - trigger just became active, not sustained yet
        let memory_trigger = status.triggers.iter().find(|t| t.name == "memory_usage").unwrap();
        assert_eq!(memory_trigger.state, TriggerState::Active);
    }

    #[test]
    fn test_critical_assessment() {
        let mut service = ScaleTriggerService::new();
        let metrics = SystemMetrics {
            memory_usage: 0.98, // Critical (>= threshold * 1.2)
            query_latency_p95_ms: 12000, // Critical
            ingest_queue_depth: 2500, // Critical
        };

        let status = service.evaluate(&metrics);
        assert_eq!(status.assessment, ScaleAssessment::ScaleUpUrgent);
    }

    #[test]
    fn test_scale_down_assessment() {
        let mut service = ScaleTriggerService::new();
        let metrics = SystemMetrics {
            memory_usage: 0.20, // Very low
            query_latency_p95_ms: 500, // Very low
            ingest_queue_depth: 100, // Very low
        };

        let status = service.evaluate(&metrics);
        assert_eq!(status.assessment, ScaleAssessment::ScaleDownPossible);
    }

    #[test]
    fn test_scale_stage_description() {
        assert_eq!(ScaleStage::Stage0.description(), "Single-node local mode");
        assert_eq!(ScaleStage::Stage2.description(), "Multi-node with coordinator");
    }

    #[test]
    fn test_trigger_percentage() {
        let mut service = ScaleTriggerService::new();
        let metrics = SystemMetrics {
            memory_usage: 0.40, // 50% of threshold (0.80)
            query_latency_p95_ms: 2500, // 50% of threshold
            ingest_queue_depth: 500, // 50% of threshold
        };

        let status = service.evaluate(&metrics);
        let memory_trigger = status.triggers.iter().find(|t| t.name == "memory_usage").unwrap();
        assert_eq!(memory_trigger.percentage, 50.0);
    }
}
