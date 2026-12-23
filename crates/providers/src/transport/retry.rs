use std::time::Duration;

use anyhow::{Context, Result, bail};
use reqwest::{RequestBuilder, Response, StatusCode};

const MAX_RETRIES: usize = 3;

/// Sends an HTTP request with exponential backoff for transient network errors,
/// HTTP 429 rate limits, and 5xx/529 overloaded responses.
pub async fn send_with_retry<F>(label: &str, mut make_req: F) -> Result<Response>
where
    F: FnMut() -> RequestBuilder,
{
    let mut attempt = 0usize;

    loop {
        if attempt > 0 {
            rustcode_core::agent::budget::model_attempt()?;
        }
        let resp_res = make_req().send().await;
        match resp_res {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => {
                let status = resp.status();
                let retry_after = parse_retry_after(&resp);
                let err_text = resp.text().await.unwrap_or_default();

                if is_retryable_status(status) && attempt < MAX_RETRIES {
                    attempt += 1;
                    let delay = retry_after.unwrap_or_else(|| backoff_delay(attempt));
                    tokio::time::sleep(delay).await;
                    continue;
                }

                bail!("{label} API error ({status}): {err_text}");
            }
            Err(err) => {
                if attempt < MAX_RETRIES && (err.is_timeout() || err.is_connect()) {
                    attempt += 1;
                    tokio::time::sleep(backoff_delay(attempt)).await;
                    continue;
                }
                return Err(err).with_context(|| format!("Failed to reach {label} API endpoint"));
            }
        }
    }
}

pub fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::REQUEST_TIMEOUT
        || status.is_server_error()
        || status.as_u16() == 529
}

fn parse_retry_after(resp: &Response) -> Option<Duration> {
    let raw = resp.headers().get("retry-after")?.to_str().ok()?.trim();
    let secs = raw.parse::<f64>().ok()?;
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    Some(Duration::from_secs_f64(secs.clamp(0.5, 30.0)))
}

fn backoff_delay(attempt: usize) -> Duration {
    let shift = attempt.saturating_sub(1).min(4);
    let base_ms = 500u64.saturating_mul(1u64 << shift);
    let jitter_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| (d.subsec_nanos() % 250) as u64)
        .unwrap_or(0);
    Duration::from_millis((base_ms + jitter_ms).min(15_000))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retryable_statuses_match_expected_codes() {
        assert!(is_retryable_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_retryable_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_retryable_status(StatusCode::from_u16(529).unwrap()));
        assert!(!is_retryable_status(StatusCode::BAD_REQUEST));
        assert!(!is_retryable_status(StatusCode::UNAUTHORIZED));
    }
}
