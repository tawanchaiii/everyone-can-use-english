//! `assessLocally` (`src/main/pronunciation/local-assessment.ts`): transcribe the recording with
//! the local ASR server, force-align the recognized text, then score it against the reference.

use super::score::{TimedWord, score_local_assessment};
use crate::asr::{Format, Options, Provider};
use crate::i18n::t;
use serde_json::{Value, json};

/// The handler's error mapping: the codes the renderer has translations for.
pub fn asr_message(code: &str, message: &str) -> String {
    let key = match code {
        "asr_local_server_unavailable" => "learningAsrLocalServerUnavailable",
        "asr_no_speech" => "learningAsrNoSpeech",
        "asr_timeout" => "learningAsrTimeoutError",
        _ => return message.to_string(),
    };
    t(key, &[])
}

pub struct Local {
    pub scores: Value,
    /// The `result` column: provider, model, recognized text, scores and words.
    pub detail: Value,
}

/// `align` gets the recognized text and returns the word timeline; its failure only costs the
/// pause penalty, so it is best effort like the original.
pub async fn assess_locally(
    provider: &Provider,
    wav: Vec<u8>,
    reference: &str,
    language: &str,
    duration_seconds: f64,
    align: impl FnOnce(String) -> Result<Vec<TimedWord>, String> + Send + 'static,
) -> Result<Local, String> {
    let options = Options {
        format: Format::Wav,
        language,
        duration: duration_seconds,
    };
    let transcript = provider
        .transcribe(&wav, &options)
        .await
        .map_err(|error| asr_message(error.code, &error.message))?
        .transcript;
    let mut timeline = Vec::new();
    if !transcript.trim().is_empty() {
        let text = transcript.clone();
        timeline = tauri::async_runtime::spawn_blocking(move || align(text))
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
    }
    let assessment = score_local_assessment(reference, &transcript, &timeline)
        .map_err(|error| error.trim_start_matches("Error: ").to_string())?;
    let scores = serde_json::to_value(&assessment.scores).map_err(|error| error.to_string())?;
    let words = serde_json::to_value(&assessment.words).map_err(|error| error.to_string())?;
    Ok(Local {
        detail: json!({
            "provider": "local",
            "model": provider.engine_and_model().1,
            "display": transcript,
            "pronunciationAssessment": scores,
            "words": words,
        }),
        scores,
    })
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
