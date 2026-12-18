use crate::database::repositories::{
    meeting::MeetingsRepository, setting::SettingsRepository, summary::SummaryProcessesRepository,
};
use crate::summary::llm_client::LLMProvider;
use crate::summary::language_detection::detect_summary_language;
use crate::summary::metadata::read_detected_summary_language_from_metadata;
use crate::summary::processor::{
    clean_llm_markdown_detailed, extract_meeting_name_from_markdown, generate_meeting_summary,
    language_name_from_code, require_visible_markdown,
};
use crate::summary::templates::{self, Template};
use crate::ollama::metadata::ModelMetadataCache;
use crate::utils::url_origin_for_log;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio_util::sync::CancellationToken;
use log::{error, info, warn};

static METADATA_CACHE: LazyLock<ModelMetadataCache> =
    LazyLock::new(|| ModelMetadataCache::new(Duration::from_secs(300)));

#[derive(Clone)]
struct RegisteredCancellation {
    started_at: DateTime<Utc>,
    token: CancellationToken,
}

static CANCELLATION_REGISTRY: LazyLock<Arc<Mutex<HashMap<String, RegisteredCancellation>>>> =
    LazyLock::new(|| Arc::new(Mutex::new(HashMap::new())));

/// Strips the first `#` heading line; returns "" if no `#` is found.
fn strip_leading_title(markdown: &str) -> String {
    if let Some(hash_pos) = markdown.find('#') {
        let body_start = markdown[hash_pos..]
            .find('\n')
            .map_or(markdown.len(), |line_end| hash_pos + line_end);
        markdown[body_start..].trim_start().to_string()
    } else {
        String::new()
    }
}

/// Strips the leading H1 (`# Title\n...`) only when the markdown starts with one.
/// No-op on already-stripped values, values starting with `## Subheading`, or values
/// without any heading. Avoids the silent-empty-return case where `strip_leading_title`
/// returns "" for input lacking a leading `#`.
fn strip_title_if_present(markdown: &str) -> String {
    if markdown.trim_start().starts_with("# ") {
        strip_leading_title(markdown)
    } else {
        markdown.to_string()
    }
}

const ENGLISH_CACHE_FIELD: &str = "english_cache";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct SummaryCacheSource {
    transcript_fingerprint: String,
    custom_prompt_fingerprint: String,
    template_id: String,
    template_fingerprint: String,
    token_threshold: usize,
    model_provider: String,
    model_name: String,
    ollama_endpoint: Option<String>,
    custom_openai_endpoint: Option<String>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct EnglishSummaryCache {
    markdown: String,
    source: SummaryCacheSource,
    output_language: Option<String>,
}

fn stable_text_fingerprint(text: &str) -> String {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x100000001b3;

    let mut hash = FNV_OFFSET;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    format!("{:016x}:{}", hash, text.len())
}

#[allow(clippy::too_many_arguments)]
fn build_summary_cache_source(
    text: &str,
    custom_prompt: &str,
    template_id: &str,
    template_fingerprint: &str,
    token_threshold: usize,
    model_provider: &str,
    model_name: &str,
    ollama_endpoint: Option<&str>,
    custom_openai_endpoint: Option<&str>,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
) -> SummaryCacheSource {
    SummaryCacheSource {
        transcript_fingerprint: stable_text_fingerprint(text),
        custom_prompt_fingerprint: stable_text_fingerprint(custom_prompt),
        template_id: template_id.to_string(),
        template_fingerprint: template_fingerprint.to_string(),
        token_threshold,
        model_provider: model_provider.to_string(),
        model_name: model_name.to_string(),
        ollama_endpoint: ollama_endpoint.map(str::to_string),
        custom_openai_endpoint: custom_openai_endpoint.map(str::to_string),
        max_tokens,
        temperature,
        top_p,
    }
}

fn template_cache_fingerprint(template: &Template) -> String {
    let rendered_template = format!(
        "{}\n---SECTION-INSTRUCTIONS---\n{}",
        template.to_markdown_structure(),
        template.to_section_instructions()
    );
    stable_text_fingerprint(&rendered_template)
}

fn normalise_summary_language_for_cache(summary_language: Option<&str>) -> Option<String> {
    language_name_from_code(summary_language?.trim()).map(str::to_string)
}

fn build_summary_result_json(
    final_markdown: &str,
    english_markdown: &str,
    source: SummaryCacheSource,
    output_language: Option<&str>,
    reasoning_stripped: bool,
    normalization_fallback: bool,
) -> Result<serde_json::Value, String> {
    let cleaned_final = clean_llm_markdown_detailed(final_markdown);
    require_visible_markdown("Final summary", &cleaned_final)?;
    let markdown = strip_title_if_present(&cleaned_final.markdown);
    if markdown.trim().is_empty() {
        return Err("Final summary contains no visible content after title removal".to_string());
    }

    let cleaned_english = clean_llm_markdown_detailed(english_markdown);
    require_visible_markdown("English summary", &cleaned_english)?;

    Ok(serde_json::json!({
        "markdown": markdown,
        ENGLISH_CACHE_FIELD: EnglishSummaryCache {
            markdown: cleaned_english.markdown,
            source,
            output_language: normalise_summary_language_for_cache(output_language),
        },
        "reasoning_stripped": reasoning_stripped
            || cleaned_final.reasoning_stripped
            || cleaned_english.reasoning_stripped,
        "normalization_fallback": normalization_fallback,
    }))
}

/// Parses a `summary_processes.result` JSON blob and extracts a cached English
/// summary only when it was produced from exactly the same source inputs and
/// the user is switching to a different non-English target language.
fn extract_cached_english_markdown(
    raw: &str,
    expected_source: &SummaryCacheSource,
    requested_language: Option<&str>,
) -> Result<Option<String>, serde_json::Error> {
    let requested_language = match normalise_summary_language_for_cache(requested_language) {
        Some(language) if language != "English" => language,
        _ => return Ok(None),
    };

    let value: serde_json::Value = serde_json::from_str(raw)?;
    let Some(cache_value) = value.get(ENGLISH_CACHE_FIELD) else {
        return Ok(None);
    };

    let cache: EnglishSummaryCache = match serde_json::from_value(cache_value.clone()) {
        Ok(cache) => cache,
        Err(_) => return Ok(None),
    };

    if cache.source != *expected_source {
        return Ok(None);
    }

    if cache.output_language.as_deref() == Some(requested_language.as_str()) {
        return Ok(None);
    }

    let markdown = cache.markdown.trim();
    if markdown.is_empty() {
        Ok(None)
    } else {
        Ok(Some(cache.markdown))
    }
}

/// Summary service - handles all summary generation logic
pub struct SummaryService;

impl SummaryService {
    /// Registers a new cancellation token for a meeting.
    pub(crate) fn register_cancellation_token(
        meeting_id: &str,
        started_at: DateTime<Utc>,
    ) -> CancellationToken {
        let token = CancellationToken::new();
        let mut registry = CANCELLATION_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(previous) = registry.insert(
            meeting_id.to_string(),
            RegisteredCancellation {
                started_at,
                token: token.clone(),
            },
        ) {
            previous.token.cancel();
        }
        info!("Registered cancellation token for meeting: {}", meeting_id);
        token
    }

    /// Cancels only the active generation identified by `started_at`.
    pub fn cancel_summary(meeting_id: &str, started_at: DateTime<Utc>) -> bool {
        let registry = CANCELLATION_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = registry.get(meeting_id).filter(|entry| entry.started_at == started_at)
        {
            info!("Cancelling summary generation for meeting: {}", meeting_id);
            entry.token.cancel();
            true
        } else {
            warn!("No active summary generation found for meeting: {}", meeting_id);
            false
        }
    }

    /// Cleans up only the matching generation token after processing completes.
    fn cleanup_cancellation_token(meeting_id: &str, started_at: DateTime<Utc>) {
        let mut registry = CANCELLATION_REGISTRY
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if registry
            .get(meeting_id)
            .is_some_and(|entry| entry.started_at == started_at)
        {
            registry.remove(meeting_id);
            info!("Cleaned up cancellation token for meeting: {}", meeting_id);
        }
    }

    async fn read_detected_summary_language(pool: &SqlitePool, meeting_id: &str) -> Option<String> {
        let meeting = MeetingsRepository::get_meeting_metadata(pool, meeting_id).await.ok()??;
        let folder_path = meeting.folder_path.filter(|p| !p.trim().is_empty())?;
        read_detected_summary_language_from_metadata(Path::new(&folder_path))
            .map_err(|e| warn!("Failed to read detected summary language metadata for meeting_id={}: {}", meeting_id, e))
            .ok()
            .flatten()
    }

    pub async fn process_transcript_background<R: tauri::Runtime>(
        app: AppHandle<R>,
        pool: SqlitePool,
        meeting_id: String,
        started_at: DateTime<Utc>,
        cancellation_token: CancellationToken,
        text: String,
        model_provider: String,
        model_name: String,
        custom_prompt: String,
        template_id: String,
        summary_language: Option<String>,
    ) {
        let start_time = Instant::now();
        let outcome = Self::run_background(
            &app, &pool, &meeting_id, &cancellation_token, &text, &model_provider, &model_name,
            &custom_prompt, &template_id, summary_language.as_deref(),
        )
        .await;
        let duration = start_time.elapsed().as_secs_f64();

        match outcome {
            Ok((result_json, chunks, title)) => {
                match SummaryProcessesRepository::update_process_completed(
                    &pool, &meeting_id, started_at, result_json, title.as_deref(), chunks, duration,
                )
                .await
                {
                    Ok(true) => info!("Summary saved for meeting_id: {} ({:.2}s)", meeting_id, duration),
                    Ok(false) => warn!("Skipped stale summary completion for meeting_id: {}", meeting_id),
                    Err(e) => error!("Failed to save completed process for {}: {}", meeting_id, e),
                }
            }
            Err(_) if cancellation_token.is_cancelled() => {
                if let Err(e) = SummaryProcessesRepository::update_process_cancelled(&pool, &meeting_id, started_at).await {
                    error!("Failed to update DB status to cancelled for {}: {}", meeting_id, e);
                }
            }
            Err(error) => {
                Self::update_process_failed(&pool, &meeting_id, started_at, &error).await;
            }
        }
        Self::cleanup_cancellation_token(&meeting_id, started_at);
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_background<R: tauri::Runtime>(
        app: &AppHandle<R>,
        pool: &SqlitePool,
        meeting_id: &str,
        cancellation_token: &CancellationToken,
        text: &str,
        model_provider: &str,
        model_name: &str,
        custom_prompt: &str,
        template_id: &str,
        summary_language: Option<&str>,
    ) -> Result<(serde_json::Value, i64, Option<String>), String> {
        let provider = LLMProvider::from_str(model_provider)?;
        let mut final_api_key = if matches!(provider, LLMProvider::Ollama | LLMProvider::BuiltInAI | LLMProvider::CustomOpenAI) {
            String::new()
        } else {
            SettingsRepository::get_api_key(pool, model_provider)
                .await
                .map_err(|e| format!("Failed to retrieve API key for {}: {}", model_provider, e))?
                .filter(|k| !k.is_empty())
                .ok_or_else(|| format!("API key not found for {}", model_provider))?
        };

        let ollama_endpoint = if provider == LLMProvider::Ollama {
            SettingsRepository::get_model_config(pool).await.ok().flatten().and_then(|c| c.ollama_endpoint)
        } else {
            None
        };

        let (custom_endpoint, custom_max_tokens, custom_temperature, custom_top_p) =
            if provider == LLMProvider::CustomOpenAI {
                let config = SettingsRepository::get_custom_openai_config(pool)
                    .await
                    .map_err(|e| format!("Failed to retrieve custom OpenAI config: {}", e))?
                    .ok_or_else(|| "Custom OpenAI provider selected but no configuration found".to_string())?;
                info!("Using custom OpenAI endpoint_origin={}", url_origin_for_log(&config.endpoint));
                final_api_key = config.api_key.unwrap_or_default();
                (Some(config.endpoint), config.max_tokens.map(|t| t as u32), config.temperature, config.top_p)
            } else {
                (None, None, None, None)
            };

        let token_threshold = match provider {
            LLMProvider::Ollama => METADATA_CACHE
                .get_or_fetch(model_name, ollama_endpoint.as_deref())
                .await
                .map(|m| m.context_size.saturating_sub(300))
                .unwrap_or(4000),
            LLMProvider::BuiltInAI => crate::summary::summary_engine::models::get_model_by_name(model_name)
                .map(|m| m.context_size.saturating_sub(300) as usize)
                .unwrap_or(1748),
            _ => 100000,
        };

        let app_data_dir = app.path().app_data_dir().ok();
        let detected_summary_language = Self::read_detected_summary_language(pool, meeting_id)
            .await
            .or_else(|| detect_summary_language(&[text.to_string()]).language);
        let template = templates::get_template(template_id)
            .map_err(|e| format!("Failed to load template '{}': {}", template_id, e))?;
        let template_fingerprint = template_cache_fingerprint(&template);
        let cache_source = build_summary_cache_source(
            text, custom_prompt, template_id, &template_fingerprint, token_threshold,
            model_provider, model_name, ollama_endpoint.as_deref(), custom_endpoint.as_deref(),
            custom_max_tokens, custom_temperature, custom_top_p,
        );
        let cached_english = SummaryProcessesRepository::get_summary_data(pool, meeting_id)
            .await
            .ok()
            .flatten()
            .and_then(|p| p.result)
            .and_then(|raw| extract_cached_english_markdown(&raw, &cache_source, summary_language).ok().flatten());

        let generated = generate_meeting_summary(
            crate::http::api_client(), &provider, model_name, &final_api_key, text, custom_prompt,
            template_id, &template, token_threshold, ollama_endpoint.as_deref(), custom_endpoint.as_deref(),
            custom_max_tokens, custom_temperature, custom_top_p, app_data_dir.as_ref(),
            Some(cancellation_token), summary_language, detected_summary_language.as_deref(),
            cached_english.as_deref(),
        )
        .await?;

        let result_json = build_summary_result_json(
            &generated.final_markdown,
            &generated.english_markdown,
            cache_source,
            summary_language,
            generated.reasoning_stripped,
            generated.normalization_fallback,
        )?;
        let title = extract_meeting_name_from_markdown(&generated.final_markdown);
        Ok((result_json, generated.successful_chunk_count, title))
    }

    async fn update_process_failed(
        pool: &SqlitePool,
        meeting_id: &str,
        started_at: DateTime<Utc>,
        error_msg: &str,
    ) {
        error!("Processing failed for meeting_id={}; error_bytes={}", meeting_id, error_msg.len());
        match SummaryProcessesRepository::update_process_failed(pool, meeting_id, started_at, error_msg).await {
            Ok(false) => warn!("Skipped stale summary failure for meeting_id: {}", meeting_id),
            Ok(true) => {}
            Err(e) => error!("Failed to update DB status to failed for {}: {}", meeting_id, e),
        }
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_strip_title_if_present_mid_document_h1_preserved() {
        let input = "Some paragraph\n\n# H1 on line 3\n## Section\nbody";
        assert_eq!(strip_title_if_present(input), input);
        assert_eq!(extract_meeting_name_from_markdown(input), None);
    }

    #[test]
    fn only_a_nonempty_leading_title_can_name_a_meeting() {
        assert_eq!(
            extract_meeting_name_from_markdown("  # Launch plan  \n## Actions").as_deref(),
            Some("Launch plan")
        );
        for input in [
            "## Actions",
            "#   \nBody",
            "Body",
            "",
            "# <Add Title here>",
            "# [AI-Generated Title]",
        ] {
            assert_eq!(extract_meeting_name_from_markdown(input), None);
        }
    }
}
