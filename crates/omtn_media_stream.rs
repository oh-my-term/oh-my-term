//! Tauri in-process custom URI scheme bridge (`omt-media://`) shared by
//! `omtn-desktop` and `omtn-android` via `#[path = "../../omtn_media_stream.rs"]`.
//!
//! No TCP port is opened; only this WebView process can reach `omt-media://`.

use base64::Engine as _;
use omt_common::media_stream::MediaStreamManager;
use serde::Serialize;
use tauri::{Emitter, Manager};

#[derive(Clone, Default)]
pub struct MediaStreamState(pub MediaStreamManager);

#[derive(Debug, Serialize)]
pub struct MediaStreamOpenReply {
    pub stream_id: String,
    pub url: String,
    pub mime: &'static str,
    pub total_size: u64,
}

pub fn platform_stream_url(stream_id: &str) -> String {
    #[cfg(any(target_os = "windows", target_os = "android"))]
    {
        format!("http://omt-media.localhost/{stream_id}")
    }
    #[cfg(not(any(target_os = "windows", target_os = "android")))]
    {
        format!("omt-media://localhost/{stream_id}")
    }
}

pub fn handle_protocol<R: tauri::Runtime>(
    ctx: tauri::UriSchemeContext<'_, R>,
    request: tauri::http::Request<Vec<u8>>,
    responder: tauri::UriSchemeResponder,
) {
    let app = ctx.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<MediaStreamState>();
        let uri = request.uri().to_string();
        let method = request.method().as_str().to_string();
        let range = request
            .headers()
            .get(tauri::http::header::RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let app_emit = app.clone();
        let resp = state
            .0
            .handle_request(&uri, &method, range.as_deref(), move |fetch| {
                let _ = app_emit.emit_to(
                    &fetch.owner_label,
                    "omt-media-range-req",
                    serde_json::json!({
                        "stream_id": fetch.stream_id,
                        "req_id": fetch.req_id,
                        "offset": fetch.offset,
                        "length": fetch.length,
                    }),
                );
            })
            .await;

        let mut builder = tauri::http::Response::builder()
            .status(resp.status)
            .header(tauri::http::header::CONTENT_TYPE, resp.content_type)
            .header(
                tauri::http::header::CONTENT_LENGTH,
                resp.content_length.to_string(),
            )
            .header(tauri::http::header::CACHE_CONTROL, "no-store")
            .header("X-Content-Type-Options", "nosniff");
        if resp.accept_ranges {
            builder = builder.header(tauri::http::header::ACCEPT_RANGES, "bytes");
        }
        if let Some(cr) = resp.content_range {
            builder = builder.header(tauri::http::header::CONTENT_RANGE, cr);
        }
        let http_resp = builder.body(resp.body).unwrap_or_else(|_| {
            tauri::http::Response::builder()
                .status(500)
                .body(Vec::new())
                .unwrap()
        });
        responder.respond(http_resp);
    });
}

#[tauri::command]
pub fn media_stream_open(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, MediaStreamState>,
    total_size: u64,
    mime: String,
) -> Result<MediaStreamOpenReply, String> {
    let info = state.0.open_stream(window.label(), total_size, &mime)?;
    let url = platform_stream_url(&info.stream_id);
    Ok(MediaStreamOpenReply {
        stream_id: info.stream_id,
        url,
        mime: info.mime,
        total_size: info.total_size,
    })
}

#[tauri::command]
pub fn media_stream_respond(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, MediaStreamState>,
    stream_id: String,
    req_id: String,
    data_b64: Option<String>,
    error: Option<String>,
) -> Result<(), String> {
    let result = if let Some(err) = error {
        Err(err)
    } else if let Some(b64) = data_b64 {
        base64::engine::general_purpose::STANDARD
            .decode(b64.as_bytes())
            .map_err(|e| format!("invalid base64 media range: {e}"))
    } else {
        Ok(Vec::new())
    };
    let _ = state
        .0
        .complete_range(window.label(), &stream_id, &req_id, result);
    Ok(())
}

#[tauri::command]
pub fn media_stream_close(
    window: tauri::WebviewWindow,
    state: tauri::State<'_, MediaStreamState>,
    stream_id: String,
) -> Result<(), String> {
    let _ = state.0.close_stream(window.label(), &stream_id);
    Ok(())
}
