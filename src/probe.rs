use std::error::Error as _;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, HeaderName, HeaderValue};
use reqwest::{Client, Response};
use tokio::net::TcpStream;

use crate::config::{ChildConfig, PROBE_ATTEMPTS, StatusSpec, TargetConfig, validate_name};
use crate::model::{
    MAX_REMOTE_TARGETS, RAW_HISTORY_POINTS, RAW_PASSWORD_HEADER, RawExport, TargetKind,
};
use crate::util::{round2, truncate_chars};

/// Upper bound for a child `/raw` response body (protects memory against a
/// misbehaving or malicious child probe).
pub const MAX_RAW_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
pub enum ProbeOutcome {
    Success {
        average_ms: f64,
        samples_ms: Vec<f64>,
    },
    Failure {
        error: String,
    },
}

/// One probe round = three sequential attempts. Every attempt is always
/// executed, so failures are reported as a real `failed/total` count instead of
/// always stopping at `1/3`. The target is up only when all three attempts
/// succeed; the reported latency is their arithmetic mean.
pub async fn probe_target(client: &Client, target: &TargetConfig) -> ProbeOutcome {
    let timeout = Duration::from_millis(target.timeout_ms);
    let status_spec = if target.kind == TargetKind::Http && target.check_status {
        match StatusSpec::parse(&target.expected_status) {
            Ok(spec) => Some(spec),
            Err(error) => {
                return ProbeOutcome::Failure {
                    error: format!("期望状态码配置无效：{error}"),
                };
            }
        }
    } else {
        None
    };
    let mut raw_samples = Vec::with_capacity(PROBE_ATTEMPTS);
    let mut samples_ms = Vec::with_capacity(PROBE_ATTEMPTS);
    let mut failures = Vec::new();

    for attempt in 1..=PROBE_ATTEMPTS {
        let started = Instant::now();
        let result = match target.kind {
            TargetKind::Http => {
                let url = target.url.as_deref().unwrap_or_default();
                http_attempt(client, url, timeout, status_spec.as_ref()).await
            }
            TargetKind::Tcp => {
                let host = target.host.as_deref().unwrap_or_default();
                let port = target.port.unwrap_or(0);
                tcp_attempt(host, port, timeout).await
            }
        };
        let elapsed_ms = started.elapsed().as_secs_f64() * 1_000.0;
        match result {
            Ok(()) => {
                raw_samples.push(elapsed_ms);
                samples_ms.push(round2(elapsed_ms));
            }
            Err(error) => failures.push(format!(
                "第 {attempt} 次：{error}（耗时 {:.0} ms）",
                elapsed_ms
            )),
        }
    }

    if !failures.is_empty() {
        return ProbeOutcome::Failure {
            error: truncate_chars(
                &format!(
                    "{}/{} 次探测失败（{}）",
                    failures.len(),
                    PROBE_ATTEMPTS,
                    failures.join("；")
                ),
                400,
            ),
        };
    }

    let average_ms = round2(raw_samples.iter().sum::<f64>() / raw_samples.len() as f64);
    ProbeOutcome::Success {
        average_ms,
        samples_ms,
    }
}

async fn http_attempt(
    client: &Client,
    url: &str,
    timeout: Duration,
    status_spec: Option<&StatusSpec>,
) -> Result<(), String> {
    let send = client.get(url).timeout(timeout).send();
    let response = match tokio::time::timeout(timeout, send).await {
        Err(_) => return Err(timeout_error(timeout)),
        Ok(Err(err)) => return Err(reqwest_error(err, timeout)),
        Ok(Ok(response)) => response,
    };

    let status = response.status().as_u16();
    // The client is built with `redirect::Policy::none()`, so responses are
    // never followed. Dropping the response without reading the body keeps
    // the probe limited to DNS/TCP/TLS/response headers.
    drop(response);
    if let Some(spec) = status_spec
        && !spec.matches(status)
    {
        return Err(format!(
            "HTTP 状态码 {status} 不符合期望状态码 {}",
            spec.display()
        ));
    }
    Ok(())
}

async fn tcp_attempt(host: &str, port: u16, timeout: Duration) -> Result<(), String> {
    match tokio::time::timeout(timeout, TcpStream::connect((host, port))).await {
        Err(_) => Err(timeout_error(timeout)),
        Ok(Err(err)) => Err(format!("TCP 连接失败：{err}")),
        Ok(Ok(stream)) => {
            drop(stream);
            Ok(())
        }
    }
}

/// Fetch and validate another probe's `/raw` with GET. Credentials, when
/// configured, are sent only in the `X-Admin-Password` request header (never in
/// the URL). The whole exchange (send, status check, body download and parse)
/// is bounded by `timeout`.
pub async fn fetch_child_raw(
    client: &Client,
    child: &ChildConfig,
    timeout: Duration,
) -> Result<RawExport, String> {
    let exchange = async {
        let mut request = client
            .get(&child.raw_url)
            .timeout(timeout)
            .header(ACCEPT, "application/json");

        if let Some(password) = &child.password {
            let value = HeaderValue::from_str(password)
                .map_err(|_| "子探针密码无法编码为 HTTP 请求头".to_owned())?;
            request = request.header(HeaderName::from_static(RAW_PASSWORD_HEADER), value);
        }

        let response = request
            .send()
            .await
            .map_err(|err| reqwest_error(err, timeout))?;
        let status = response.status();
        if !status.is_success() {
            return Err(match status.as_u16() {
                401 | 403 => format!(
                    "子探针 /raw 拒绝访问（HTTP {}），请检查子探针密码与对方的“/raw 需要认证”设置",
                    status.as_u16()
                ),
                code => format!("子探针 /raw 返回 HTTP {code}"),
            });
        }

        let bytes = read_limited_body(response, MAX_RAW_RESPONSE_BYTES).await?;
        let export: RawExport = serde_json::from_slice(&bytes)
            .map_err(|err| format!("解析子探针 /raw 响应失败：{err}"))?;
        validate_raw_export(export)
    };

    match tokio::time::timeout(timeout, exchange).await {
        Err(_) => Err(timeout_error(timeout)),
        Ok(result) => result,
    }
}

async fn read_limited_body(mut response: Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    if let Some(length) = response.content_length()
        && length > max_bytes as u64
    {
        return Err(format!(
            "子探针响应过大（{length} 字节，上限 {max_bytes} 字节）"
        ));
    }

    let mut body = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if body.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(format!("子探针响应超过上限（{max_bytes} 字节）"));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(err) => return Err(format!("读取子探针响应失败：{}", error_text(&err))),
        }
    }
    Ok(body)
}

fn validate_raw_export(mut export: RawExport) -> Result<RawExport, String> {
    validate_name("子探针 probe_name", &export.probe_name, 64)?;
    if export.targets.len() > MAX_REMOTE_TARGETS {
        return Err(format!(
            "子探针返回的目标数量过多（{}，上限 {MAX_REMOTE_TARGETS}）",
            export.targets.len()
        ));
    }

    for target in &export.targets {
        if target.id.is_empty() || target.id.len() > 64 {
            return Err("子探针返回了非法目标 id".to_owned());
        }
        validate_name("子探针目标名称", &target.name, 100)?;
        if let Some(latency) = target.latency_ms
            && (!latency.is_finite() || latency < 0.0)
        {
            return Err("子探针返回了非法延迟值".to_owned());
        }
    }

    // Bound display strings from remote nodes even within the body-size limit.
    export.probe_name = export.probe_name.trim().to_owned();
    for target in &mut export.targets {
        target.name = truncate_chars(target.name.trim(), 100);
        target.last_error = target
            .last_error
            .take()
            .map(|error| truncate_chars(error.trim(), 400))
            .filter(|error| !error.is_empty());
        if target.history.len() > RAW_HISTORY_POINTS {
            return Err(format!(
                "子探针返回的历史样本过多（上限 {RAW_HISTORY_POINTS} 个/目标）"
            ));
        }
        for point in &target.history {
            if let Some(latency) = point.latency_ms
                && (!latency.is_finite() || latency < 0.0)
            {
                return Err("子探针返回了非法历史延迟值".to_owned());
            }
        }
    }
    Ok(export)
}

fn timeout_error(timeout: Duration) -> String {
    format!("超时（{} ms）", timeout.as_millis())
}

fn reqwest_error(err: reqwest::Error, timeout: Duration) -> String {
    if err.is_timeout() {
        timeout_error(timeout)
    } else {
        format!("请求失败：{}", error_text(&err))
    }
}

fn error_text(err: &reqwest::Error) -> String {
    // `without_url` exists on owned errors; rebuild by cloning is not
    // available, so render the error kind without leaking the destination URL.
    let message = if err.is_connect() {
        "连接失败"
    } else if err.is_timeout() {
        "超时"
    } else if err.is_body() {
        "读取响应体失败"
    } else if err.is_decode() {
        "解码响应失败"
    } else if err.is_builder() {
        "请求参数无效"
    } else {
        "网络请求失败"
    };
    let detail = err
        .source()
        .map(|source| source.to_string())
        .unwrap_or_default();
    let detail = truncate_chars(detail.trim(), 200);
    if detail.is_empty() || detail == message {
        message.to_owned()
    } else {
        format!("{message}（{detail}）")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_schema_and_bad_targets() {
        let base = RawExport {
            probe_name: "remote".to_owned(),
            generated_at: 1,
            targets: Vec::new(),
        };

        let mut bad = base.clone();
        bad.probe_name = "  ".to_owned();
        assert!(validate_raw_export(bad).is_err());

        let mut bad = base;
        bad.targets.push(crate::model::RawTarget {
            id: "t1".to_owned(),
            name: "示例".to_owned(),
            kind: TargetKind::Tcp,
            status: crate::model::TargetState::Up,
            latency_ms: Some(f64::NAN),
            last_checked_at: Some(1),
            last_error: None,
            history: Vec::new(),
        });
        assert!(validate_raw_export(bad).is_err());
    }
}
