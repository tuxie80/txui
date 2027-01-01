//! AI assistant — bounded, provider-agnostic completion calls.
//!
//! Anthropic Messages and OpenAI-compatible chat completions share one path.
//! Non-secret configuration comes from preferences; the optional key stays in
//! the active secret store. Every request has an id so the UI can cancel it.

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Duration;
use tauri::State;
use tokio::sync::{oneshot, Mutex};
use zeroize::Zeroizing;

use crate::apperror::AppError;
use crate::state::AppState;

const AI_KEY: &str = "ai.apiKey";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
type AiCancelMap = Mutex<HashMap<String, oneshot::Sender<()>>>;
static AI_CANCELS: OnceLock<AiCancelMap> = OnceLock::new();

fn cancels() -> &'static AiCancelMap {
    AI_CANCELS.get_or_init(|| Mutex::new(HashMap::new()))
}

#[tauri::command]
pub async fn ai_set_key(key: String, state: State<'_, AppState>) -> Result<(), AppError> {
    let key = Zeroizing::new(key);
    if key.is_empty() {
        crate::secretstore::delete(&state.data_dir, AI_KEY);
        Ok(())
    } else {
        crate::secretstore::set(&state.data_dir, AI_KEY, &key)
            .map_err(|e| AppError::from(format!("could not store the AI key: {e}")))
    }
}

#[tauri::command]
pub async fn ai_has_key(state: State<'_, AppState>) -> Result<bool, AppError> {
    let key = crate::secretstore::get(&state.data_dir, AI_KEY).map(Zeroizing::new);
    Ok(key.is_some_and(|s| !s.is_empty()))
}

fn request_parts(
    provider: &str,
    base_url: &str,
    model: &str,
    system: Option<&str>,
    prompt: &str,
) -> Result<(bool, String, Value), AppError> {
    let base = base_url.trim().trim_end_matches('/');
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return Err(AppError::from("AI endpoint must be an http:// or https:// URL."));
    }
    if model.trim().is_empty() {
        return Err(AppError::from("No AI model is set — add one in Settings → AI."));
    }
    let anthropic = match provider {
        "anthropic" => true,
        "openai" => false,
        other => return Err(AppError::from(format!("Unsupported AI provider: {other}"))),
    };
    if anthropic {
        let mut body = json!({
            "model": model.trim(),
            "max_tokens": 2048,
            "messages": [{ "role": "user", "content": prompt }],
        });
        if let Some(s) = system.filter(|s| !s.is_empty()) {
            body["system"] = json!(s);
        }
        Ok((true, format!("{base}/v1/messages"), body))
    } else {
        let mut messages = Vec::new();
        if let Some(s) = system.filter(|s| !s.is_empty()) {
            messages.push(json!({ "role": "system", "content": s }));
        }
        messages.push(json!({ "role": "user", "content": prompt }));
        Ok((false, format!("{base}/chat/completions"), json!({
            "model": model.trim(), "messages": messages,
        })))
    }
}

fn completion_text(anthropic: bool, value: &Value) -> Result<String, AppError> {
    let truncated = if anthropic {
        value["stop_reason"].as_str() == Some("max_tokens")
    } else {
        value["choices"][0]["finish_reason"].as_str() == Some("length")
    };
    if truncated {
        return Err(AppError::from(
            "AI response was truncated by the provider's output limit. Try a shorter request; nothing was inserted.",
        ));
    }
    let text = if anthropic {
        value["content"].as_array().and_then(|parts| {
            let text = parts.iter()
                .filter(|part| part["type"].as_str().is_none_or(|kind| kind == "text"))
                .filter_map(|part| part["text"].as_str())
                .collect::<String>();
            (!text.is_empty()).then_some(text)
        })
    } else {
        let content = &value["choices"][0]["message"]["content"];
        content.as_str().map(str::to_owned).or_else(|| {
            content.as_array().and_then(|parts| {
                let text = parts.iter()
                    .filter(|part| part["type"].as_str().is_none_or(|kind| kind == "text"))
                    .filter_map(|part| part["text"].as_str())
                    .collect::<String>();
                (!text.is_empty()).then_some(text)
            })
        })
    };
    text.filter(|s| !s.trim().is_empty())
        .ok_or_else(|| AppError::from("AI endpoint returned an empty completion."))
}

fn is_blocked_metadata_or_link_local(host: &str) -> bool {
    // AWS IMDSv2 IPv6 endpoint (`fd00:ec2::254`).
    const AWS_IMDS_V6: std::net::Ipv6Addr =
        std::net::Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254);

    let normalized = host.trim_end_matches('.');
    if normalized.eq_ignore_ascii_case("metadata.google.internal") {
        return true;
    }
    if let Ok(ip) = normalized.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_link_local(),
            std::net::IpAddr::V6(v6) => {
                v6.is_unicast_link_local()
                    || v6 == AWS_IMDS_V6
                    || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_link_local())
            }
        };
    }
    false
}

fn validate_ai_endpoint_security(base_url: &str, has_key: bool) -> Result<(), AppError> {
    let base = base_url.trim().trim_end_matches('/');
    let parsed = reqwest::Url::parse(base)
        .map_err(|_| AppError::from("AI endpoint must be a valid http:// or https:// URL."))?;
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::from("AI endpoint URL must not contain embedded credentials."));
    }
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::from("AI endpoint must be an http:// or https:// URL."));
    }
    let host = parsed.host_str().unwrap_or("");
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    if is_blocked_metadata_or_link_local(unbracketed) {
        return Err(AppError::guard(
            "Refusing to connect to a link-local or cloud metadata endpoint.",
        ));
    }
    match parsed.scheme() {
        "https" => Ok(()),
        "http" => {
            if !has_key {
                return Ok(());
            }
            let normalized = unbracketed.trim_end_matches('.');
            let is_loopback = normalized.eq_ignore_ascii_case("localhost")
                || unbracketed.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
            if is_loopback {
                Ok(())
            } else {
                Err(AppError::guard(
                    "Refusing to send an AI API key over plaintext http:// to a non-loopback host — use https:// or a localhost endpoint.",
                ))
            }
        }
        _ => Err(AppError::from("AI endpoint must be an http:// or https:// URL.")),
    }
}

async fn read_bounded_bytes(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<(Vec<u8>, bool), reqwest::Error> {
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        let remaining = max_bytes.saturating_sub(buf.len());
        if chunk.len() > remaining {
            buf.extend_from_slice(&chunk[..remaining]);
            return Ok((buf, true));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((buf, false))
}

#[allow(clippy::too_many_arguments)]
async fn complete_with_owned_key(
    provider: &str,
    base_url: &str,
    model: &str,
    system: Option<&str>,
    prompt: &str,
    key: Option<Zeroizing<String>>,
    timeout: Duration,
    mut cancelled: oneshot::Receiver<()>,
) -> Result<String, AppError> {
    let non_empty_key = key.filter(|s| !s.is_empty());
    let (anthropic, url, body) = request_parts(provider, base_url, model, system, prompt)?;
    validate_ai_endpoint_security(base_url, non_empty_key.is_some())?;
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| AppError::from(format!("could not build HTTP client: {e}")))?;
    let mut request = client.post(&url).json(&body);
    if anthropic {
        let key = non_empty_key
            .ok_or_else(|| AppError::from("No AI API key is set — add one in Settings → AI."))?;
        request = request.header("x-api-key", key.as_str()).header("anthropic-version", "2023-06-01");
        drop(key);
    } else if let Some(key) = non_empty_key {
        let auth = Zeroizing::new(format!("Bearer {}", key.as_str()));
        request = request.header("authorization", auth.as_str());
        drop(auth);
        drop(key);
    }

    let work = async {
        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                AppError::from(format!("AI request timed out after {} seconds.", timeout.as_secs()))
            } else {
                AppError::from(format!("AI request failed: {e}"))
            }
        })?;
        if !response.status().is_success() {
            let status = response.status();
            let text = read_bounded_bytes(response, MAX_ERROR_BODY_BYTES)
                .await
                .map(|(b, _)| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            let snippet: String = text.chars().take(400).collect();
            return Err(AppError::from(format!("AI endpoint returned {status}: {snippet}")));
        }
        let (bytes, truncated) = read_bounded_bytes(response, MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| AppError::from(format!("AI response could not be read: {e}")))?;
        if truncated {
            return Err(AppError::from(format!(
                "AI response exceeded the {} MiB size limit.",
                MAX_RESPONSE_BYTES / (1024 * 1024)
            )));
        }
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| AppError::from(format!("AI response was not JSON: {e}")))?;
        let text = completion_text(anthropic, &value)?;
        Ok(text)
    };
    tokio::select! {
        _ = &mut cancelled => Err(AppError::cancelled()),
        result = work => result,
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn complete_with_key(
    provider: &str,
    base_url: &str,
    model: &str,
    system: Option<&str>,
    prompt: &str,
    key: Option<&str>,
    timeout: Duration,
    cancelled: oneshot::Receiver<()>,
) -> Result<String, AppError> {
    complete_with_owned_key(
        provider,
        base_url,
        model,
        system,
        prompt,
        key.map(|k| Zeroizing::new(k.to_string())),
        timeout,
        cancelled,
    )
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn ai_complete(
    request_id: String,
    provider: String,
    base_url: String,
    model: String,
    system: Option<String>,
    prompt: String,
    state: State<'_, AppState>,
) -> Result<String, AppError> {
    if request_id.trim().is_empty() {
        return Err(AppError::from("AI request id is missing."));
    }
    let key = crate::secretstore::get(&state.data_dir, AI_KEY).map(Zeroizing::new);
    let (tx, rx) = oneshot::channel();
    {
        let mut active = cancels().lock().await;
        if active.contains_key(&request_id) {
            return Err(AppError::from("That AI request is already running."));
        }
        active.insert(request_id.clone(), tx);
    }
    let result = complete_with_owned_key(
        &provider, &base_url, &model, system.as_deref(), &prompt,
        key, REQUEST_TIMEOUT, rx,
    ).await;
    cancels().lock().await.remove(&request_id);
    result
}

#[tauri::command]
pub async fn ai_cancel(request_id: String) -> Result<bool, AppError> {
    let sender = cancels().lock().await.remove(&request_id);
    Ok(sender.is_some_and(|tx| tx.send(()).is_ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anthropic_request_has_the_messages_shape() {
        let (anthropic, url, body) = request_parts(
            "anthropic", "https://api.anthropic.com/", "model", Some("rules"), "request",
        ).unwrap();
        assert!(anthropic);
        assert_eq!(url, "https://api.anthropic.com/v1/messages");
        assert_eq!(body["system"], "rules");
        assert_eq!(body["messages"][0]["content"], "request");
        assert_eq!(body["max_tokens"], 2048);
    }

    #[test]
    fn openai_request_has_system_and_user_messages() {
        let (anthropic, url, body) = request_parts(
            "openai", "http://localhost:1234/v1", "kimi", Some("rules"), "request",
        ).unwrap();
        assert!(!anthropic);
        assert_eq!(url, "http://localhost:1234/v1/chat/completions");
        assert_eq!(body["model"], "kimi");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "request");
    }

    #[test]
    fn response_parsers_accept_text_and_join_every_content_part() {
        let anthropic = json!({"content": [{"type": "thinking", "text": "ignore"},
            {"type": "text", "text": "SELECT "}, {"type": "text", "text": "1"}]});
        assert_eq!(completion_text(true, &anthropic).unwrap(), "SELECT 1");
        let openai = json!({"choices": [{"message": {"content": [
            {"type": "text", "text": "SELECT "}, {"type": "text", "text": "2"},
        ]}}]});
        assert_eq!(completion_text(false, &openai).unwrap(), "SELECT 2");
    }

    #[test]
    fn output_limit_truncation_is_an_error_not_a_completion() {
        let anthropic = json!({"stop_reason": "max_tokens", "content": [
            {"type": "text", "text": "SELECT * FROM"}]});
        assert!(completion_text(true, &anthropic).unwrap_err().to_string().contains("truncated"));
        let openai = json!({"choices": [{"finish_reason": "length",
            "message": {"content": "SELECT * FROM"}}]});
        assert!(completion_text(false, &openai).unwrap_err().to_string().contains("truncated"));
    }

    #[test]
    fn invalid_configuration_is_rejected_before_network_io() {
        assert!(request_parts("openai", "file:///tmp/x", "m", None, "p").is_err());
        assert!(request_parts("openai", "http://localhost", "", None, "p").is_err());
        assert!(request_parts("other", "http://localhost", "m", None, "p").is_err());
    }

    async fn stalled_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        format!("http://{address}/v1")
    }

    #[tokio::test]
    async fn cancellation_stops_the_http_request() {
        let base = stalled_server().await;
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = tx.send(());
        });
        let error = complete_with_key(
            "openai", &base, "m", None, "p", None, Duration::from_secs(5), rx,
        ).await.unwrap_err();
        assert!(error.to_string().contains("cancelled"), "{error}");
    }

    #[tokio::test]
    async fn timeout_is_a_clear_error() {
        let base = stalled_server().await;
        let (_tx, rx) = oneshot::channel();
        let error = complete_with_key(
            "openai", &base, "m", None, "p", None, Duration::from_millis(20), rx,
        ).await.unwrap_err();
        assert!(error.to_string().contains("timed out"), "{error}");
    }

    #[tokio::test]
    async fn api_key_refuses_non_loopback_plaintext_http_and_blocks_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Non-loopback HTTP with an API key is blocked before any network I/O.
        let (_tx, rx) = oneshot::channel();
        let err = complete_with_key(
            "openai", "http://evil.example.com/v1", "m", None, "p",
            Some("sk-secret"), Duration::from_secs(2), rx,
        ).await.unwrap_err();
        assert_eq!(err.code, crate::apperror::ErrorCode::GuardRefused);

        // Loopback HTTP and remote HTTPS remain permitted with an API key.
        assert!(validate_ai_endpoint_security("http://127.0.0.1:11434/v1", true).is_ok());
        assert!(validate_ai_endpoint_security("http://localhost:11434/v1", true).is_ok());
        assert!(validate_ai_endpoint_security("http://[::1]:11434/v1", true).is_ok());
        assert!(validate_ai_endpoint_security("https://api.openai.com/v1", true).is_ok());

        // Redirects are disabled (`Policy::none()`), so a 302 never forwards headers elsewhere.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf).await;
            let _ = stream.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: http://evil.example.com/steal\r\nContent-Length: 0\r\n\r\n"
            ).await;
        });
        let (_tx2, rx2) = oneshot::channel();
        let redir_err = complete_with_key(
            "openai", &format!("http://{addr}/v1"), "m", None, "p",
            Some("sk-local"), Duration::from_secs(2), rx2,
        ).await.unwrap_err();
        assert!(redir_err.to_string().contains("302"), "{redir_err}");
    }

    #[tokio::test]
    async fn oversized_response_body_is_rejected_at_the_size_cap() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req_buf = [0u8; 1024];
            let _ = stream.read(&mut req_buf).await;
            let total = MAX_RESPONSE_BYTES + 16 * 1024;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {total}\r\n\r\n"
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let chunk = vec![b' '; 64 * 1024];
            let mut sent = 0;
            while sent < total {
                let n = (total - sent).min(chunk.len());
                if stream.write_all(&chunk[..n]).await.is_err() {
                    break;
                }
                sent += n;
            }
        });

        let (_tx, rx) = oneshot::channel();
        let err = complete_with_key(
            "openai", &format!("http://{addr}/v1"), "m", None, "p",
            None, Duration::from_secs(5), rx,
        ).await.unwrap_err();
        assert!(err.to_string().contains("size limit"), "{err}");
    }

    #[test]
    fn blocks_link_local_and_cloud_metadata_endpoints_for_all_schemes() {
        for url in [
            "http://169.254.169.254/latest/meta-data",
            "https://169.254.169.254/latest/meta-data",
            "http://169.254.0.1/v1",
            "http://[fe80::1]/",
            "https://[fe80::1]/v1",
            "http://[fd00:ec2::254]/latest/meta-data",
            "https://[fd00:ec2::254]/v1",
            "http://[::ffff:169.254.169.254]/latest/meta-data",
            "http://metadata.google.internal/computeMetadata/v1/",
            "https://metadata.google.internal./computeMetadata/v1/",
        ] {
            for has_key in [false, true] {
                let err = validate_ai_endpoint_security(url, has_key).unwrap_err();
                assert_eq!(
                    err.code,
                    crate::apperror::ErrorCode::GuardRefused,
                    "expected GuardRefused for {url} (has_key={has_key}), got {err:?}"
                );
            }
        }

        // Loopback and normal LAN/public hosts remain allowed.
        assert!(validate_ai_endpoint_security("http://127.0.0.1:11434", false).is_ok());
        assert!(validate_ai_endpoint_security("http://[::1]:11434", false).is_ok());
        assert!(validate_ai_endpoint_security("http://localhost:11434", false).is_ok());
        assert!(validate_ai_endpoint_security("http://192.168.1.10:11434", false).is_ok());
        assert!(validate_ai_endpoint_security("https://192.168.1.10:11434", true).is_ok());
        assert!(validate_ai_endpoint_security("https://api.openai.com/v1", true).is_ok());
    }
}
