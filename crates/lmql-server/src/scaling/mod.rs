//! Scale automation module
//!
//! This module provides tooling for monitoring scale triggers
//! and generating recommendations for scaling operations.
//!
//! Key components:
//! - `ScaleTriggerConfig` - Configures thresholds for scale triggers
//! - `ScaleTriggerService` - Evaluates current metrics against triggers
//! - `RecommendationEngine` - Generates actionable scaling recommendations

mod triggers;
mod recommendations;

pub use triggers::{
    ScaleTriggerConfig, ScaleTriggerService, ScaleStatus, ScaleAssessment,
    TriggerStatus, TriggerState, ScaleStage, SystemMetrics,
};
pub use recommendations::{
    RecommendationEngine, ScaleRecommendation, ScaleAction, Priority,
};
