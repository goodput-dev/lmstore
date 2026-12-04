//! Scale automation module
//!
//! This module provides tooling for monitoring scale triggers
//! and generating recommendations for scaling operations.
//!
//! Key components:
//! - `ScaleTriggerConfig` - Configures thresholds for scale triggers
//! - `ScaleTriggerService` - Evaluates current metrics against triggers
//! - `RecommendationEngine` - Generates actionable scaling recommendations

mod recommendations;
mod triggers;

pub use recommendations::{Priority, RecommendationEngine, ScaleAction, ScaleRecommendation};
pub use triggers::{
    ScaleAssessment, ScaleStage, ScaleStatus, ScaleTriggerConfig, ScaleTriggerService,
    SystemMetrics, TriggerState, TriggerStatus,
};
