use crate::database::models::{Setting, TranscriptSetting};
use crate::summary::CustomOpenAIConfig;
use sqlx::SqlitePool;

pub struct SettingsRepository;

// Only these fixed column names may appear in generated SQL.
fn summary_key(provider: &str) -> Result<Option<&'static str>, sqlx::Error> {
    Ok(Some(match provider {
        "openai" => "openaiApiKey",
        "claude" => "anthropicApiKey",
        "ollama" => "ollamaApiKey",
        "groq" => "groqApiKey",
        "openrouter" => "openRouterApiKey",
        "builtin-ai" => return Ok(None),
        _ => {
            return Err(sqlx::Error::Protocol(format!(
                "Invalid provider: {provider}"
            )))
        }
    }))
}

fn transcript_key(provider: &str) -> Result<Option<&'static str>, sqlx::Error> {
    Ok(Some(match provider {
        "localWhisper" => "whisperApiKey",
        "parakeet" | "funasr" | "nemotron" | "cohere" => return Ok(None),
        "deepgram" => "deepgramApiKey",
        "elevenLabs" => "elevenLabsApiKey",
        "groq" => "groqApiKey",
        "openai" => "openaiApiKey",
        _ => {
            return Err(sqlx::Error::Protocol(format!(
                "Invalid provider: {provider}"
            )))
        }
    }))
}

impl SettingsRepository {
    pub async fn get_model_config(pool: &SqlitePool) -> Result<Option<Setting>, sqlx::Error> {
        let setting = sqlx::query_as::<_, Setting>("SELECT * FROM settings LIMIT 1")
            .fetch_optional(pool)
            .await?;
        Ok(setting)
    }

    pub async fn save_model_config(
        pool: &SqlitePool,
        provider: &str,
        model: &str,
        whisper_model: &str,
        ollama_endpoint: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        // Using id '1' for backward compatibility
        sqlx::query(
            r#"
            INSERT INTO settings (id, provider, model, whisperModel, ollamaEndpoint)
            VALUES ('1', $1, $2, $3, $4)
            ON CONFLICT(id) DO UPDATE SET
                provider = excluded.provider,
                model = excluded.model,
                whisperModel = excluded.whisperModel,
                ollamaEndpoint = excluded.ollamaEndpoint
            "#,
        )
        .bind(provider)
        .bind(model)
        .bind(whisper_model)
        .bind(ollama_endpoint)
        .execute(pool)
        .await?;

        Ok(())
    }

    pub async fn save_api_key(
        pool: &SqlitePool,
        provider: &str,
        api_key: &str,
    ) -> Result<(), sqlx::Error> {
        // Custom OpenAI uses JSON config (customOpenAIConfig) instead of a separate API key column
        if provider == "custom-openai" {
            return Err(sqlx::Error::Protocol(
                "custom-openai provider should use save_custom_openai_config() instead of save_api_key()".into(),
            ));
        }

        let Some(api_key_column) = summary_key(provider)? else {
            return Ok(());
        };
        let query = format!(
            r#"
            INSERT INTO settings (id, provider, model, whisperModel, "{}")
            VALUES ('1', 'openai', 'gpt-4o-2024-11-20', 'large-v3', $1)
            ON CONFLICT(id) DO UPDATE SET
                "{}" = $1
            "#,
            api_key_column, api_key_column
        );
        sqlx::query(&query).bind(api_key).execute(pool).await?;

        Ok(())
    }

    pub async fn get_api_key(
        pool: &SqlitePool,
        provider: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        // Custom OpenAI uses JSON config - extract API key from there
        if provider == "custom-openai" {
            let config = Self::get_custom_openai_config(pool).await?;
            return Ok(config.and_then(|c| c.api_key));
        }

        let Some(api_key_column) = summary_key(provider)? else {
            return Ok(None);
        };
        let query = format!(
            "SELECT {} FROM settings WHERE id = '1' LIMIT 1",
            api_key_column
        );
        let api_key: Option<Option<String>> =
            sqlx::query_scalar(&query).fetch_optional(pool).await?;
        Ok(api_key.flatten())
    }

    pub async fn get_transcript_config(
        pool: &SqlitePool,
    ) -> Result<Option<TranscriptSetting>, sqlx::Error> {
        let mut setting =
            sqlx::query_as::<_, TranscriptSetting>("SELECT * FROM transcript_settings LIMIT 1")
                .fetch_optional(pool)
                .await?;
        if let Some(setting) = &mut setting {
            // Q2_0_M replaces Q2_0_L. Return the current model ID so Settings,
            // live recording and Enhance all require the new, verified file.
            if setting.provider == "nemotron" && setting.model == "nemotron-3.5-transcribe-q2_0_l" {
                setting.model = "nemotron-3.5-transcribe-q2_0_m".into();
            }
        }
        Ok(setting)
    }

    pub async fn save_transcript_config(
        pool: &SqlitePool,
        provider: &str,
        model: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            r#"
            INSERT INTO transcript_settings (id, provider, model)
            VALUES ('1', $1, $2)
            ON CONFLICT(id) DO UPDATE SET
                provider = excluded.provider,
                model = excluded.model
            "#,
        )
        .bind(provider)
        .bind(model)
        .execute(pool)
        .await?;

        Ok(())
    }

    pub async fn save_transcript_api_key(
        pool: &SqlitePool,
        provider: &str,
        api_key: &str,
    ) -> Result<(), sqlx::Error> {
        let Some(api_key_column) = transcript_key(provider)? else {
            return Ok(());
        };
        let query = format!(
            r#"
            INSERT INTO transcript_settings (id, provider, model, "{}")
            VALUES ('1', 'parakeet', '{}', $1)
            ON CONFLICT(id) DO UPDATE SET
                "{}" = $1
            "#,
            api_key_column,
            crate::config::DEFAULT_PARAKEET_MODEL,
            api_key_column
        );
        sqlx::query(&query).bind(api_key).execute(pool).await?;

        Ok(())
    }

    pub async fn get_transcript_api_key(
        pool: &SqlitePool,
        provider: &str,
    ) -> Result<Option<String>, sqlx::Error> {
        let Some(api_key_column) = transcript_key(provider)? else {
            return Ok(None);
        };
        let query = format!(
            "SELECT {} FROM transcript_settings WHERE id = '1' LIMIT 1",
            api_key_column
        );
        let api_key = sqlx::query_scalar(&query).fetch_optional(pool).await?;
        Ok(api_key)
    }

    pub async fn delete_api_key(pool: &SqlitePool, provider: &str) -> Result<(), sqlx::Error> {
        let Some(api_key_column) = summary_key(provider)? else {
            return Ok(());
        };
        let query = format!(
            "UPDATE settings SET {} = NULL WHERE id = '1'",
            api_key_column
        );
        sqlx::query(&query).execute(pool).await?;

        Ok(())
    }

    pub async fn get_custom_openai_config(
        pool: &SqlitePool,
    ) -> Result<Option<CustomOpenAIConfig>, sqlx::Error> {
        let json: Option<Option<String>> =
            sqlx::query_scalar("SELECT customOpenAIConfig FROM settings WHERE id = '1' LIMIT 1")
                .fetch_optional(pool)
                .await?;
        json.flatten()
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .map_err(|e| sqlx::Error::Protocol(format!("Invalid JSON in customOpenAIConfig: {e}")))
    }

    pub async fn save_custom_openai_config(
        pool: &SqlitePool,
        config: &CustomOpenAIConfig,
    ) -> Result<(), sqlx::Error> {
        // Serialize config to JSON
        let config_json = serde_json::to_string(config).map_err(|e| {
            sqlx::Error::Protocol(format!("Failed to serialize config to JSON: {}", e).into())
        })?;

        // Upsert into settings table
        sqlx::query(
            r#"
            INSERT INTO settings (id, provider, model, whisperModel, customOpenAIConfig)
            VALUES ('1', 'custom-openai', $1, 'large-v3', $2)
            ON CONFLICT(id) DO UPDATE SET
                customOpenAIConfig = excluded.customOpenAIConfig
            "#,
        )
        .bind(&config.model)
        .bind(config_json)
        .execute(pool)
        .await?;

        Ok(())
    }
}
