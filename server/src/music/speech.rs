//! HTTP mapping for the shared Core and controller speech client.
use crate::http::{ApiError, TtsSynthesizeRequest};
use axum::http::StatusCode;
use gh_protocol::TtsConfigSyncPayload;
use gh_tts::speech::{Speech, SpeechError, SpeechInput};

fn error(e: SpeechError) -> ApiError {
    let code = match e {
        SpeechError::Invalid(_) => StatusCode::BAD_REQUEST,
        SpeechError::Timeout => StatusCode::GATEWAY_TIMEOUT,
        SpeechError::Busy => StatusCode::SERVICE_UNAVAILABLE,
        SpeechError::Upstream => StatusCode::BAD_GATEWAY,
    };
    ApiError::new(code, e.to_string())
}

pub(crate) async fn synthesize(
    cfg: TtsConfigSyncPayload,
    input: TtsSynthesizeRequest,
) -> Result<Speech, ApiError> {
    gh_tts::speech::synthesize(
        cfg,
        SpeechInput {
            text: input.text,
            style: input.style,
            voice: input.voice,
            rate: input.rate,
            pitch: input.pitch,
        },
    )
    .await
    .map_err(error)
}

pub(crate) async fn online_voices(
    cfg: &TtsConfigSyncPayload,
    locale: &str,
) -> Result<Vec<gh_tts::TtsVoiceInfo>, ApiError> {
    gh_tts::speech::online_voices(cfg, locale)
        .await
        .map_err(error)
}
