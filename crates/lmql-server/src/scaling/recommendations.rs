//! Scale recommendation engine
//!
//! Generates actionable recommendations based on scale status and triggers.

use serde::Serialize;

use super::triggers::{ScaleAssessment, ScaleStage, ScaleStatus, TriggerState};

/// Priority level for recommendations
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Priority {
    /// Informational - no action required
    Info,
    /// Low priority - consider for future
    Low,
    /// Medium priority - plan for soon
    Medium,
    /// High priority - act within hours
    High,
    /// Critical - immediate action required
    Critical,
}

impl Priority {
    /// Get human-readable description
    pub fn description(&self) -> &'static str {
        match self {
            Priority::Info => "Informational",
            Priority::Low => "Low priority - consider for future planning",
            Priority::Medium => "Medium priority - plan for the near term",
            Priority::High => "High priority - act within hours",
            Priority::Critical => "Critical - immediate action required",
        }
    }
}

/// Recommended scaling action
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleAction {
    /// No action needed
    NoAction,
    /// Increase memory limits
    IncreaseMemory {
        current_gb: f64,
        recommended_gb: f64,
    },
    /// Add an ingest worker
    AddIngestWorker { reason: String },
    /// Add a query worker
    AddQueryWorker { reason: String },
    /// Transition to next stage
    TransitionStage { from: ScaleStage, to: ScaleStage },
    /// Enable sharding
    EnableSharding { recommended_shards: u32 },
    /// Add replica for HA
    AddReplica { shard_id: u32 },
    /// Scale down workers
    ScaleDown {
        worker_type: String,
        current: u32,
        recommended: u32,
    },
    /// Optimize configuration
    OptimizeConfig {
        setting: String,
        current: String,
        recommended: String,
    },
}

/// A scaling recommendation
#[derive(Debug, Clone, Serialize)]
pub struct ScaleRecommendation {
    /// The recommended action
    pub action: ScaleAction,
    /// Human-readable reason
    pub reason: String,
    /// Priority level
    pub priority: Priority,
    /// CLI commands to execute (if applicable)
    pub commands: Vec<String>,
    /// Impact description
    pub impact: String,
}

/// Engine for generating scaling recommendations
pub struct RecommendationEngine {
    /// Current number of ingest workers
    ingest_workers: u32,
    /// Current number of query workers
    query_workers: u32,
    /// Current memory allocation in GB
    memory_gb: f64,
    /// Whether distributed mode is enabled
    distributed: bool,
}

impl RecommendationEngine {
    /// Create a new recommendation engine
    pub fn new() -> Self {
        Self {
            ingest_workers: 1,
            query_workers: 1,
            memory_gb: 4.0,
            distributed: false,
        }
    }

    /// Set current worker counts
    pub fn with_workers(mut self, ingest: u32, query: u32) -> Self {
        self.ingest_workers = ingest;
        self.query_workers = query;
        self
    }

    /// Set current memory allocation
    pub fn with_memory(mut self, memory_gb: f64) -> Self {
        self.memory_gb = memory_gb;
        self
    }

    /// Set distributed mode
    pub fn with_distributed(mut self, distributed: bool) -> Self {
        self.distributed = distributed;
        self
    }

    /// Generate recommendations based on scale status
    pub fn recommend(&self, status: &ScaleStatus) -> Vec<ScaleRecommendation> {
        let mut recommendations = Vec::new();

        match status.assessment {
            ScaleAssessment::Stable => {
                // No scaling needed, but might have optimization suggestions
                recommendations.push(ScaleRecommendation {
                    action: ScaleAction::NoAction,
                    reason: "System is operating within normal parameters.".to_string(),
                    priority: Priority::Info,
                    commands: vec![],
                    impact: "No changes recommended at this time.".to_string(),
                });
            }
            ScaleAssessment::ScaleUpRecommended => {
                recommendations.extend(self.generate_scale_up_recommendations(status, false));
            }
            ScaleAssessment::ScaleUpUrgent => {
                recommendations.extend(self.generate_scale_up_recommendations(status, true));
            }
            ScaleAssessment::ScaleDownPossible => {
                recommendations.extend(self.generate_scale_down_recommendations(status));
            }
        }

        // Add stage transition recommendations if applicable
        if let Some(stage_rec) = self.recommend_stage_transition(status) {
            recommendations.push(stage_rec);
        }

        recommendations
    }

    fn generate_scale_up_recommendations(
        &self,
        status: &ScaleStatus,
        urgent: bool,
    ) -> Vec<ScaleRecommendation> {
        let mut recommendations = Vec::new();
        let priority = if urgent {
            Priority::Critical
        } else {
            Priority::Medium
        };

        // Check each trigger and generate specific recommendations
        for trigger in &status.triggers {
            match trigger.name.as_str() {
                "memory_usage"
                    if matches!(trigger.state, TriggerState::Active | TriggerState::Critical) =>
                {
                    let recommended_gb = (self.memory_gb * 1.5).ceil();
                    recommendations.push(ScaleRecommendation {
                        action: ScaleAction::IncreaseMemory {
                            current_gb: self.memory_gb,
                            recommended_gb,
                        },
                        reason: format!(
                            "Memory usage at {:.0}% of threshold. Current: {:.1}GB",
                            trigger.percentage, self.memory_gb
                        ),
                        priority,
                        commands: vec![
                            format!("# Increase memory allocation to {:.0}GB", recommended_gb),
                            "# For Kubernetes: kubectl set resources deployment/lmql --limits=memory=...".to_string(),
                            "# For Docker: docker update --memory=... container".to_string(),
                        ],
                        impact: format!(
                            "Increase memory from {:.1}GB to {:.1}GB to handle current load.",
                            self.memory_gb, recommended_gb
                        ),
                    });
                }
                "query_latency_p95"
                    if matches!(trigger.state, TriggerState::Active | TriggerState::Critical) =>
                {
                    recommendations.push(ScaleRecommendation {
                        action: ScaleAction::AddQueryWorker {
                            reason: format!("P95 latency at {}ms", trigger.current_value as u64),
                        },
                        reason: format!(
                            "Query latency P95 at {:.0}ms ({:.0}% of threshold)",
                            trigger.current_value, trigger.percentage
                        ),
                        priority,
                        commands: vec![
                            "# Add a query worker to distribute query load".to_string(),
                            "LMQL_DISTRIBUTED_ENABLED=true LMQL_DISTRIBUTED_NODE_MODE=query_only LMQL_DISTRIBUTED_REDIS_URL=redis://... lmstore server".to_string(),
                        ],
                        impact: format!(
                            "Adding a query worker should reduce P95 latency by ~{:.0}%.",
                            100.0 / (self.query_workers + 1) as f64
                        ),
                    });
                }
                "ingest_queue_depth"
                    if matches!(trigger.state, TriggerState::Active | TriggerState::Critical) =>
                {
                    recommendations.push(ScaleRecommendation {
                        action: ScaleAction::AddIngestWorker {
                            reason: format!("Queue depth at {}", trigger.current_value as u64),
                        },
                        reason: format!(
                            "Ingest queue depth at {:.0} ({:.0}% of threshold)",
                            trigger.current_value, trigger.percentage
                        ),
                        priority,
                        commands: vec![
                            "# Add an ingest worker to handle incoming spans".to_string(),
                            "LMQL_DISTRIBUTED_ENABLED=true LMQL_DISTRIBUTED_NODE_MODE=ingest_only LMQL_DISTRIBUTED_REDIS_URL=redis://... lmstore server".to_string(),
                        ],
                        impact: format!(
                            "Adding an ingest worker should reduce queue depth by ~{:.0}%.",
                            100.0 / (self.ingest_workers + 1) as f64
                        ),
                    });
                }
                _ => {}
            }
        }

        recommendations
    }

    fn generate_scale_down_recommendations(
        &self,
        _status: &ScaleStatus,
    ) -> Vec<ScaleRecommendation> {
        let mut recommendations = Vec::new();

        if self.query_workers > 1 {
            recommendations.push(ScaleRecommendation {
                action: ScaleAction::ScaleDown {
                    worker_type: "query".to_string(),
                    current: self.query_workers,
                    recommended: self.query_workers - 1,
                },
                reason: "System is under-utilized. Query workers can be reduced.".to_string(),
                priority: Priority::Low,
                commands: vec![
                    "# Drain and remove a query worker".to_string(),
                    "lmstore admin drain-worker --server <worker-url> --wait".to_string(),
                    "# Then terminate the worker instance".to_string(),
                ],
                impact: format!(
                    "Reduce query workers from {} to {} to save resources.",
                    self.query_workers,
                    self.query_workers - 1
                ),
            });
        }

        if self.ingest_workers > 1 {
            recommendations.push(ScaleRecommendation {
                action: ScaleAction::ScaleDown {
                    worker_type: "ingest".to_string(),
                    current: self.ingest_workers,
                    recommended: self.ingest_workers - 1,
                },
                reason: "System is under-utilized. Ingest workers can be reduced.".to_string(),
                priority: Priority::Low,
                commands: vec![
                    "# Drain and remove an ingest worker".to_string(),
                    "lmstore admin drain-worker --server <worker-url> --wait".to_string(),
                    "# Then terminate the worker instance".to_string(),
                ],
                impact: format!(
                    "Reduce ingest workers from {} to {} to save resources.",
                    self.ingest_workers,
                    self.ingest_workers - 1
                ),
            });
        }

        recommendations
    }

    fn recommend_stage_transition(&self, status: &ScaleStatus) -> Option<ScaleRecommendation> {
        let current = status.current_stage;

        // Check if we should recommend transitioning to next stage
        match (current, status.assessment) {
            (
                ScaleStage::Stage0,
                ScaleAssessment::ScaleUpRecommended | ScaleAssessment::ScaleUpUrgent,
            ) => Some(ScaleRecommendation {
                action: ScaleAction::TransitionStage {
                    from: ScaleStage::Stage0,
                    to: ScaleStage::Stage1,
                },
                reason: "Current single-node local setup is reaching capacity.".to_string(),
                priority: if matches!(status.assessment, ScaleAssessment::ScaleUpUrgent) {
                    Priority::High
                } else {
                    Priority::Medium
                },
                commands: vec![
                    "# Configure S3 backend for durable storage".to_string(),
                    "export LMQL_STORAGE_BACKEND=s3".to_string(),
                    "export LMQL_S3_BUCKET=your-bucket".to_string(),
                    "export LMQL_S3_REGION=us-east-1".to_string(),
                    "lmstore server --config config.toml".to_string(),
                ],
                impact: "Stage 1 provides durable storage and prepares for multi-node deployment."
                    .to_string(),
            }),
            (
                ScaleStage::Stage1,
                ScaleAssessment::ScaleUpRecommended | ScaleAssessment::ScaleUpUrgent,
            ) => Some(ScaleRecommendation {
                action: ScaleAction::TransitionStage {
                    from: ScaleStage::Stage1,
                    to: ScaleStage::Stage2,
                },
                reason: "Single-node deployment is reaching capacity. Multi-node recommended."
                    .to_string(),
                priority: if matches!(status.assessment, ScaleAssessment::ScaleUpUrgent) {
                    Priority::High
                } else {
                    Priority::Medium
                },
                commands: vec![
                    "# Deploy Redis for coordination".to_string(),
                    "# Start coordinator node".to_string(),
                    "LMQL_DISTRIBUTED_ENABLED=true LMQL_DISTRIBUTED_NODE_MODE=full LMQL_DISTRIBUTED_REDIS_URL=redis://... lmstore server".to_string(),
                    "# Add workers as needed".to_string(),
                    "LMQL_DISTRIBUTED_ENABLED=true LMQL_DISTRIBUTED_NODE_MODE=ingest_only LMQL_DISTRIBUTED_REDIS_URL=redis://... lmstore server"
                        .to_string(),
                    "LMQL_DISTRIBUTED_ENABLED=true LMQL_DISTRIBUTED_NODE_MODE=query_only LMQL_DISTRIBUTED_REDIS_URL=redis://... lmstore server"
                        .to_string(),
                ],
                impact:
                    "Stage 2 enables horizontal scaling with separate ingest and query workers."
                        .to_string(),
            }),
            (ScaleStage::Stage2, ScaleAssessment::ScaleUpUrgent)
                if self.ingest_workers >= 4 || self.query_workers >= 4 =>
            {
                Some(ScaleRecommendation {
                    action: ScaleAction::TransitionStage {
                        from: ScaleStage::Stage2,
                        to: ScaleStage::Stage3,
                    },
                    reason:
                        "Multi-node deployment is reaching horizontal limits. Sharding recommended."
                            .to_string(),
                    priority: Priority::High,
                    commands: vec![
                        "# Enable sharding for larger scale".to_string(),
                        "# Configure shard count based on data volume".to_string(),
                        "export LMQL_SHARD_COUNT=4".to_string(),
                        "lmstore server  # sharding is not implemented yet".to_string(),
                    ],
                    impact: "Stage 3 enables data sharding for very large deployments.".to_string(),
                })
            }
            _ => None,
        }
    }
}

impl Default for RecommendationEngine {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scaling::triggers::{ScaleTriggerService, SystemMetrics};

    #[test]
    fn test_stable_recommendations() {
        let engine = RecommendationEngine::new();
        let mut trigger_service = ScaleTriggerService::new();

        let metrics = SystemMetrics {
            memory_usage: 0.50,
            query_latency_p95_ms: 2000,
            ingest_queue_depth: 500,
        };

        let status = trigger_service.evaluate(&metrics);
        let recommendations = engine.recommend(&status);

        assert_eq!(recommendations.len(), 1);
        assert!(matches!(recommendations[0].action, ScaleAction::NoAction));
        assert_eq!(recommendations[0].priority, Priority::Info);
    }

    #[test]
    fn test_scale_up_recommendations() {
        let engine = RecommendationEngine::new().with_memory(4.0);
        let mut trigger_service = ScaleTriggerService::new();

        // Critical metrics
        let metrics = SystemMetrics {
            memory_usage: 0.98,
            query_latency_p95_ms: 12000,
            ingest_queue_depth: 2500,
        };

        let status = trigger_service.evaluate(&metrics);
        let recommendations = engine.recommend(&status);

        // Should have multiple recommendations for critical state
        assert!(recommendations.len() >= 2);

        // Check that we have a memory recommendation
        let has_memory_rec = recommendations
            .iter()
            .any(|r| matches!(r.action, ScaleAction::IncreaseMemory { .. }));
        assert!(has_memory_rec);
    }

    #[test]
    fn test_scale_down_recommendations() {
        let engine = RecommendationEngine::new().with_workers(3, 3);
        let mut trigger_service = ScaleTriggerService::new();

        // Very low usage
        let metrics = SystemMetrics {
            memory_usage: 0.20,
            query_latency_p95_ms: 500,
            ingest_queue_depth: 100,
        };

        let status = trigger_service.evaluate(&metrics);
        let recommendations = engine.recommend(&status);

        // Should have scale down recommendations
        let has_scale_down = recommendations
            .iter()
            .any(|r| matches!(r.action, ScaleAction::ScaleDown { .. }));
        assert!(has_scale_down);
    }

    #[test]
    fn test_stage_transition_recommendation() {
        let engine = RecommendationEngine::new();
        let mut trigger_service = ScaleTriggerService::new();
        trigger_service.set_stage(ScaleStage::Stage0);

        // High usage should trigger stage transition
        let metrics = SystemMetrics {
            memory_usage: 0.98,
            query_latency_p95_ms: 12000,
            ingest_queue_depth: 2500,
        };

        let status = trigger_service.evaluate(&metrics);
        let recommendations = engine.recommend(&status);

        // Should have a stage transition recommendation
        let has_transition = recommendations.iter().any(|r| {
            matches!(
                r.action,
                ScaleAction::TransitionStage {
                    from: ScaleStage::Stage0,
                    to: ScaleStage::Stage1
                }
            )
        });
        assert!(has_transition);
    }

    #[test]
    fn test_priority_descriptions() {
        assert!(!Priority::Info.description().is_empty());
        assert!(!Priority::Critical.description().is_empty());
    }
}
