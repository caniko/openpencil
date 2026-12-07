//! Production-visible stub provider implementations for the vision
//! validation pipeline (S3c) and visual-ref pipeline (S4).
//!
//! Hosts use these to skip optional validation and visual-reference work.
//! With these stubs, `run_post_generation_validation` short-circuits:
//!
//! - `SkippedPreValidator::run_pre_validation_fixes` → zero fixes,
//!   no side effects.
//! - `SkippedScreenshotProvider::capture_root_frame` → `None`, so the
//!   loop exits before any vision round.
//! - `SkippedVisionLlmClient::validate` → `VisionResponse::Skipped`
//!   (defensive in case `capture_root_frame` ever returns `Some`).
//! - `SkippedIconResolver::resolve` → `None` for every icon name.
//! - `SkippedVisualRefProvider::render_html_to_screenshot` → `None`,
//!   so the visual-ref pipeline skips immediately to plain orchestration.
//!
//! Net result: the Progress stream emits `ValidationStarted` →
//! `ValidationPreCheckDone { applied: 0, .. }` →
//! `ValidationDone { total_applied: 0 }` and the document is untouched.
//! Hosts can ship the orchestrator end-to-end and swap real
//! implementations in piecewise.

use crate::types::{
    DocSink, IconResolver, PreValidationResult, PreValidator, ResolvedIcon, ScreenshotProvider,
    VisionCallRequest, VisionLlmClient, VisionResponse, VisualRefProvider,
};
use op_editor_core::EditorState;

/// Stub `PreValidator` — always returns zero fixes; no side effects.
pub struct SkippedPreValidator;

impl PreValidator for SkippedPreValidator {
    fn run_pre_validation_fixes(&self, _sink: &mut dyn DocSink) -> PreValidationResult {
        PreValidationResult::default()
    }
}

/// Stub `ScreenshotProvider` — always returns `None`. Vision loop
/// exits after pre-validation with zero rounds.
pub struct SkippedScreenshotProvider;

impl ScreenshotProvider for SkippedScreenshotProvider {
    fn capture_root_frame(&self, _state: &EditorState) -> Option<String> {
        None
    }
}

/// Stub `VisionLlmClient` — always returns `VisionResponse::Skipped`.
pub struct SkippedVisionLlmClient;

impl VisionLlmClient for SkippedVisionLlmClient {
    fn validate(&self, _req: VisionCallRequest) -> VisionResponse {
        VisionResponse::Skipped { reason: None }
    }
}

/// Stub `IconResolver` — leaves named paths unresolved.
pub struct SkippedIconResolver;

impl IconResolver for SkippedIconResolver {
    fn resolve(&self, _name: &str) -> Option<ResolvedIcon> {
        None
    }
}

/// Stub `VisualRefProvider` — always returns `None`. Visual-ref pipeline
/// short-circuits to plain orchestration without rendering any HTML.
pub struct SkippedVisualRefProvider;

impl VisualRefProvider for SkippedVisualRefProvider {
    fn render_html_to_screenshot(&self, _html: &str, _width: f64, _height: f64) -> Option<String> {
        None
    }
}
