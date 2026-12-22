use std::fs;
use std::net::SocketAddr;
use std::path::Path;

use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::model::{MAX_REMOTE_TARGETS, TargetKind};
use crate::util::{random_hex, random_password, write_private_json};

pub const DEFAULT_CONFIG_FILE: &str = "oxyprobe.json";
/// Bind host (IP only). Ports are configured separately via `http_port` and
/// `https_port`. `::` is the IPv6 wildcard and is opened dual-stack (IPv4 +
/// IPv6) on platforms that support it.
pub const DEFAULT_BIND: &str = "::";
pub const DEFAULT_HTTP_PORT: u16 = 8787;
pub const DEFAULT_HTTPS_PORT: u16 = 8443;
/// Default probe interval: one round per hour.
pub const DEFAULT_PROBE_INTERVAL_SECS: u64 = 3_600;
pub const DEFAULT_CHILD_POLL_INTERVAL_SECS: u64 = 30;
pub const DEFAULT_TIMEOUT_MS: u64 = 5_000;
/// Default HTTP status matcher: any 2xx or 3xx response (3xx are not followed).
pub const DEFAULT_EXPECTED_STATUS: &str = "200-399";

pub const MIN_TIMEOUT_MS: u64 = 10;
pub const MAX_TIMEOUT_MS: u64 = 600_000;
pub const MIN_INTERVAL_SECS: u64 = 1;
pub const MAX_INTERVAL_SECS: u64 = 86_400;
pub const PROBE_ATTEMPTS: usize = 3;
pub const DEFAULT_HSTS_MAX_AGE_SECS: u64 = 31_536_000;
pub const MAX_HSTS_MAX_AGE_SECS: u64 = 63_072_000;

fn default_bind() -> String {
    DEFAULT_BIND.to_owned()
}

fn default_http_port() -> u16 {
    DEFAULT_HTTP_PORT
}

fn default_https_port() -> u16 {
    DEFAULT_HTTPS_PORT
}

fn default_hsts() -> bool {
    true
}

fn default_hsts_max_age_secs() -> u64 {
    DEFAULT_HSTS_MAX_AGE_SECS
}

fn default_probe_name() -> String {
    "local".to_owned()
}

fn default_probe_interval_secs() -> u64 {
    DEFAULT_PROBE_INTERVAL_SECS
}

fn default_child_poll_interval_secs() -> u64 {
    DEFAULT_CHILD_POLL_INTERVAL_SECS
}

fn default_timeout_ms() -> u64 {
    DEFAULT_TIMEOUT_MS
}

fn default_check_status() -> bool {
    true
}

fn default_expected_status() -> String {
    DEFAULT_EXPECTED_STATUS.to_owned()
}

/// Everything persisted to the single JSON config file. Probe history lives in
/// a sidecar file next to it (see `history_path_for`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Listen IP address (IPv4 or IPv6). Ports live in `http_port`/`https_port`.
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_http_port")]
    pub http_port: u16,
    /// HTTPS listens on this port only when both `https_cert` and `https_key`
    /// are configured.
    #[serde(default = "default_https_port")]
    pub https_port: u16,
    /// HTTPS certificate chain: either a PEM file path or inline PEM content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_cert: Option<String>,
    /// HTTPS private key: either a PEM file path or inline PEM content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub https_key: Option<String>,
    /// Send HSTS on HTTPS (or `X-Forwarded-Proto: https`) responses.
    #[serde(default = "default_hsts")]
    pub hsts: bool,
    #[serde(default = "default_hsts_max_age_secs")]
    pub hsts_max_age_secs: u64,
    #[serde(default)]
    pub hsts_include_subdomains: bool,
    #[serde(default = "default_probe_name")]
    pub probe_name: String,
    /// Plain text in the local JSON file (created with mode 0600), because the
    /// same password is also sent by child probes when `/raw` auth is enabled.
    pub admin_password: String,
    #[serde(default)]
    pub raw_requires_auth: bool,
    /// Default interval applied to newly added targets; existing targets keep
    /// their own `TargetConfig::interval_secs`.
    #[serde(default = "default_probe_interval_secs")]
    pub probe_interval_secs: u64,
    #[serde(default = "default_child_poll_interval_secs")]
    pub child_poll_interval_secs: u64,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub targets: Vec<TargetConfig>,
    #[serde(default)]
    pub children: Vec<ChildConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetConfig {
    pub id: String,
    pub name: String,
    pub kind: TargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Per-target probe interval. Old configs without this field default to 1h.
    #[serde(default = "default_probe_interval_secs")]
    pub interval_secs: u64,
    pub timeout_ms: u64,
    /// HTTP only: whether the response status code is validated. When false,
    /// any HTTP response (including 4xx/5xx) counts as reachable.
    #[serde(default = "default_check_status")]
    pub check_status: bool,
    /// HTTP only: accepted status codes such as `200-399` or `200,204,301-308`.
    /// Used only when `check_status` is true.
    #[serde(default = "default_expected_status")]
    pub expected_status: String,
}

/// Parsed HTTP status-code matcher, accepting comma-separated single codes
/// and inclusive ranges (for example `200,204,301-308`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusSpec {
    ranges: Vec<(u16, u16)>,
}

impl StatusSpec {
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        if trimmed.is_empty() {
            return Err("期望状态码不能为空".to_owned());
        }
        if trimmed.len() > 256 {
            return Err("期望状态码过长（最多 256 个字符）".to_owned());
        }
        let mut ranges = Vec::new();
        for (index, part) in trimmed.split(',').enumerate() {
            let token = part.trim();
            if token.is_empty() {
                return Err(format!("期望状态码第 {} 项为空", index + 1));
            }
            let (start, end) = match token.split_once('-') {
                Some((start, end)) => {
                    let start = parse_status_code(start.trim(), token)?;
                    let end = parse_status_code(end.trim(), token)?;
                    if start > end {
                        return Err(format!("期望状态码范围 {token:?} 的起始值不能大于结束值"));
                    }
                    (start, end)
                }
                None => {
                    let code = parse_status_code(token, token)?;
                    (code, code)
                }
            };
            ranges.push((start, end));
        }
        if ranges.is_empty() {
            return Err("期望状态码不能为空".to_owned());
        }
        Ok(Self { ranges })
    }

    pub fn matches(&self, code: u16) -> bool {
        self.ranges
            .iter()
            .any(|(start, end)| (*start..=*end).contains(&code))
    }

    pub fn display(&self) -> String {
        self.ranges
            .iter()
            .map(|(start, end)| {
                if start == end {
                    start.to_string()
                } else {
                    format!("{start}-{end}")
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn parse_status_code(value: &str, token: &str) -> Result<u16, String> {
    let code = value.parse::<u16>().map_err(|_| {
        format!("期望状态码 {token:?} 格式无效（应为 100-599、逗号分隔列表或范围）")
    })?;
    if !(100..=599).contains(&code) {
        return Err(format!(
            "期望状态码 {token:?} 超出范围（应在 100-599 之间）"
        ));
    }
    Ok(code)
}

impl TargetConfig {
    pub fn destination(&self) -> String {
        match self.kind {
            TargetKind::Http => self.url.clone().unwrap_or_default(),
            TargetKind::Tcp => {
                let host = self.host.as_deref().unwrap_or_default();
                let port = self.port.unwrap_or_default();
                if host.parse::<std::net::Ipv6Addr>().is_ok() {
                    format!("[{host}]:{port}")
                } else {
                    format!("{host}:{port}")
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChildConfig {
    pub id: String,
    pub name: String,
    pub raw_url: String,
    /// Optional password for the remote probe's `/raw`, sent only as the
    /// `X-Admin-Password` request header (never in the URL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

impl Config {
    pub fn generated() -> Self {
        Self {
            bind: DEFAULT_BIND.to_owned(),
            http_port: DEFAULT_HTTP_PORT,
            https_port: DEFAULT_HTTPS_PORT,
            https_cert: None,
            https_key: None,
            hsts: true,
            hsts_max_age_secs: DEFAULT_HSTS_MAX_AGE_SECS,
            hsts_include_subdomains: false,
            probe_name: default_probe_name(),
            admin_password: random_password(24),
            raw_requires_auth: false,
            probe_interval_secs: DEFAULT_PROBE_INTERVAL_SECS,
            child_poll_interval_secs: DEFAULT_CHILD_POLL_INTERVAL_SECS,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            targets: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn https_enabled(&self) -> bool {
        self.https_cert
            .as_deref()
            .is_some_and(|v| !v.trim().is_empty())
            && self
                .https_key
                .as_deref()
                .is_some_and(|v| !v.trim().is_empty())
    }

    /// Parse `bind`, accepting both `::` and the URL-style `[::]` spelling.
    pub fn bind_ip(&self) -> Result<std::net::IpAddr, String> {
        let trimmed = self.bind.trim();
        let unwrapped = trimmed
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(trimmed);
        unwrapped.parse().map_err(|_| {
            format!(
                "配置项 bind 无效：{:?}（应为监听 IP，例如 ::（默认，双栈）、0.0.0.0 或 127.0.0.1；端口请用 http_port/https_port 配置）",
                self.bind
            )
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        self.bind_ip()?;
        validate_port("http_port", self.http_port)?;
        validate_port("https_port", self.https_port)?;
        let has_cert = self
            .https_cert
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        let has_key = self
            .https_key
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty());
        match (has_cert, has_key) {
            (true, true) => {
                if self.http_port == self.https_port {
                    return Err(format!(
                        "http_port 与 https_port 不能相同（当前均为 {}）",
                        self.http_port
                    ));
                }
            }
            (false, false) => {}
            (true, false) => {
                return Err(
                    "已填写 https_cert，但缺少 https_key（启用 HTTPS 需要同时提供证书和私钥）"
                        .to_owned(),
                );
            }
            (false, true) => {
                return Err(
                    "已填写 https_key，但缺少 https_cert（启用 HTTPS 需要同时提供证书和私钥）"
                        .to_owned(),
                );
            }
        }
        if self.hsts
            && (self.hsts_max_age_secs == 0 || self.hsts_max_age_secs > MAX_HSTS_MAX_AGE_SECS)
        {
            return Err(format!(
                "hsts_max_age_secs 必须在 1..={MAX_HSTS_MAX_AGE_SECS} 秒之间（已开启 hsts）"
            ));
        }
        validate_name("probe_name（探针名称）", &self.probe_name, 64)?;
        validate_password("admin_password（管理密码）", &self.admin_password)?;
        validate_timeout("timeout_ms", self.timeout_ms)?;
        validate_interval("probe_interval_secs", self.probe_interval_secs)?;
        validate_interval("child_poll_interval_secs", self.child_poll_interval_secs)?;

        let mut ids = std::collections::HashSet::new();
        for (index, target) in self.targets.iter().enumerate() {
            validate_target(target)
                .map_err(|e| format!("targets[{index}]（{}）：{e}", target.name))?;
            if !ids.insert(target.id.as_str()) {
                return Err(format!("targets[{index}] 的 id 重复：{}", target.id));
            }
        }

        let mut child_ids = std::collections::HashSet::new();
        for (index, child) in self.children.iter().enumerate() {
            validate_child(child)
                .map_err(|e| format!("children[{index}]（{}）：{e}", child.name))?;
            if !child_ids.insert(child.id.as_str()) {
                return Err(format!("children[{index}] 的 id 重复：{}", child.id));
            }
        }

        if self.targets.len() > 10_000 {
            return Err("targets 数量过多（上限 10000）".to_owned());
        }
        if self.children.len() > MAX_REMOTE_TARGETS {
            return Err(format!("children 数量过多（上限 {MAX_REMOTE_TARGETS}）"));
        }

        Ok(())
    }
}

pub fn validate_name(label: &str, value: &str, max_chars: usize) -> Result<(), String> {
    if value.trim().is_empty() {
        return Err(format!("{label} 不能为空"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{label} 不能包含控制字符或换行"));
    }
    if value.chars().count() > max_chars {
        return Err(format!("{label} 过长（最多 {max_chars} 个字符）"));
    }
    Ok(())
}

pub fn validate_port(label: &str, port: u16) -> Result<(), String> {
    if port == 0 {
        return Err(format!("{label} 必须在 1..=65535 之间"));
    }
    Ok(())
}

pub fn validate_timeout(label: &str, timeout_ms: u64) -> Result<(), String> {
    if !(MIN_TIMEOUT_MS..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
        return Err(format!(
            "{label} 必须在 {MIN_TIMEOUT_MS}..={MAX_TIMEOUT_MS} ms 之间"
        ));
    }
    Ok(())
}

pub fn validate_interval(label: &str, secs: u64) -> Result<(), String> {
    if !(MIN_INTERVAL_SECS..=MAX_INTERVAL_SECS).contains(&secs) {
        return Err(format!(
            "{label} 必须在 {MIN_INTERVAL_SECS}..={MAX_INTERVAL_SECS} 秒之间"
        ));
    }
    Ok(())
}

/// Admin passwords are sent as HTTP header values for `/raw` auth, so they
/// must be visible ASCII without spaces. Minimum length is 8 characters.
pub fn validate_password(label: &str, password: &str) -> Result<(), String> {
    let len = password.len();
    if !(8..=128).contains(&len) {
        return Err(format!("{label} 长度必须在 8..=128 个字符之间"));
    }
    if !password.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err(format!(
            "{label} 只能包含 ASCII 可见字符且不能含空格（密码会作为请求头发送）"
        ));
    }
    Ok(())
}

pub fn validate_target(target: &TargetConfig) -> Result<(), String> {
    if target.id.is_empty() || target.id.len() > 64 {
        return Err("id 不能为空且长度不能超过 64".to_owned());
    }
    if target
        .id
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("id 不能包含空白或控制字符".to_owned());
    }
    validate_name("name", &target.name, 100)?;
    validate_interval("interval_secs", target.interval_secs)?;
    validate_timeout("timeout_ms", target.timeout_ms)?;

    match target.kind {
        TargetKind::Http => {
            let url = target
                .url
                .as_deref()
                .ok_or_else(|| "HTTP 目标需要 url 字段".to_owned())?;
            validate_http_url("url", url)?;
            if target.check_status {
                StatusSpec::parse(&target.expected_status)
                    .map_err(|err| format!("expected_status 无效：{err}"))?;
            } else if !target.expected_status.trim().is_empty() {
                StatusSpec::parse(&target.expected_status).map_err(|err| {
                    format!("expected_status 无效（即使暂不校验也应保持合法，或留空）：{err}")
                })?;
            }
            Ok(())
        }
        TargetKind::Tcp => {
            let host = target
                .host
                .as_deref()
                .ok_or_else(|| "TCP 目标需要 host 字段".to_owned())?;
            validate_tcp_host(host)?;
            match target.port {
                Some(1..=65535) => Ok(()),
                Some(0) | None => Err("TCP 目标的 port 必须在 1..=65535 之间".to_owned()),
            }
        }
    }
}

pub fn validate_child(child: &ChildConfig) -> Result<(), String> {
    if child.id.is_empty() || child.id.len() > 64 {
        return Err("id 不能为空且长度不能超过 64".to_owned());
    }
    if child
        .id
        .chars()
        .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("id 不能包含空白或控制字符".to_owned());
    }
    validate_name("name", &child.name, 100)?;
    validate_http_url("raw_url", &child.raw_url)?;
    // Child credentials travel in the X-Admin-Password header. Reject query
    // strings and fragments as well so no secret can accidentally end up in a
    // URL that gets logged by proxies.
    let url = Url::parse(&child.raw_url).map_err(|e| format!("raw_url 不是合法 URL：{e}"))?;
    if url.query().is_some() || url.fragment().is_some() {
        return Err(
            "raw_url 不能包含查询参数或片段（密码请使用单独的密码字段，通过请求头发送）".to_owned(),
        );
    }
    if let Some(password) = &child.password {
        validate_password("password", password)?;
    }
    Ok(())
}

pub fn validate_http_url(label: &str, raw: &str) -> Result<(), String> {
    if raw.is_empty() {
        return Err(format!("{label} 不能为空"));
    }
    if raw.len() > 2048 {
        return Err(format!("{label} 过长（最多 2048 字节）"));
    }
    if raw.chars().any(char::is_control) {
        return Err(format!("{label} 不能包含控制字符"));
    }
    let url = Url::parse(raw).map_err(|e| format!("{label} 不是合法 URL：{e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{label} 仅支持 http:// 或 https://"));
    }
    if url.host_str().is_none() {
        return Err(format!("{label} 缺少主机名"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{label} 不能内嵌用户名或密码"));
    }
    Ok(())
}

pub fn validate_tcp_host(host: &str) -> Result<(), String> {
    if host.is_empty() {
        return Err("TCP 目标的 host 不能为空".to_owned());
    }
    if host != host.trim() {
        return Err("host 不能以空白开头或结尾".to_owned());
    }
    if host.len() > 253 {
        return Err("host 过长（最多 253 字节）".to_owned());
    }
    if host.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("host 不能包含空白或控制字符".to_owned());
    }
    if host.parse::<std::net::IpAddr>().is_ok() {
        return Ok(());
    }
    if host.starts_with('[') || host.ends_with(']') {
        return Err("IPv6 地址请直接填写 ::1 这类形式，不要加方括号".to_owned());
    }
    if host.contains(':') || host.contains('/') {
        return Err("host 只能是主机名或 IP，不能包含端口、协议或路径".to_owned());
    }
    let domain = host.strip_suffix('.').unwrap_or(host);
    if domain.is_empty() {
        return Err("host 不是合法的主机名".to_owned());
    }
    for label in domain.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err("host 不是合法的主机名（标签长度需为 1..=63）".to_owned());
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err("host 标签不能以连字符开头或结尾".to_owned());
        }
        if !bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        {
            return Err("host 只支持 ASCII 主机名、IPv4 或 IPv6".to_owned());
        }
    }
    Ok(())
}

/// Generate a fresh, collision-free id with a namespace prefix (`t_`/`c_`).
pub fn new_id(prefix: &str, exists: impl Fn(&str) -> bool) -> String {
    loop {
        let candidate = format!("{prefix}_{}", random_hex(8));
        if !exists(&candidate) {
            return candidate;
        }
    }
}

/// Old configs stored `"bind": "127.0.0.1:8787"`; split that into the new bind
/// host plus `http_port` so upgrading does not require hand editing.
fn migrate_legacy_bind(value: &mut serde_json::Value) -> bool {
    let Some(object) = value.as_object_mut() else {
        return false;
    };
    if object.contains_key("http_port") {
        return false;
    }
    let Some(bind) = object.get("bind").and_then(|v| v.as_str()) else {
        return false;
    };
    let Ok(addr) = bind.parse::<SocketAddr>() else {
        return false;
    };
    object.insert("bind".to_owned(), serde_json::json!(addr.ip().to_string()));
    object.insert("http_port".to_owned(), serde_json::json!(addr.port()));
    true
}

/// Read the config from `path`, or atomically create a secure starter config
/// if it does not exist yet. Returns `(config, created)`.
pub fn load_or_create(path: &Path) -> Result<(Config, bool), String> {
    match fs::read(path) {
        Ok(bytes) => {
            let mut value: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|e| format!("解析配置文件 {} 失败：{e}", path.display()))?;
            let migrated = migrate_legacy_bind(&mut value);
            let config: Config = serde_json::from_value(value)
                .map_err(|e| format!("解析配置文件 {} 失败：{e}", path.display()))?;
            config
                .validate()
                .map_err(|e| format!("配置文件 {} 校验失败：{e}", path.display()))?;
            if migrated {
                save_config(path, &config)
                    .map_err(|e| format!("迁移旧配置 {} 失败：{e}", path.display()))?;
            }
            Ok((config, false))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::generated();
            save_config(path, &config)
                .map_err(|e| format!("写入初始配置 {} 失败：{e}", path.display()))?;
            Ok((config, true))
        }
        Err(err) => Err(format!("读取配置文件 {} 失败：{err}", path.display())),
    }
}

/// Validate and atomically persist the config. On Unix the new file is created
/// with mode 0600 because it contains the admin password and child passwords.
pub fn save_config(path: &Path, config: &Config) -> Result<(), String> {
    config.validate()?;
    write_private_json(path, config, "配置")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp_target(host: &str, port: u16) -> TargetConfig {
        TargetConfig {
            id: "t_1".to_owned(),
            name: "tcp".to_owned(),
            kind: TargetKind::Tcp,
            url: None,
            host: Some(host.to_owned()),
            port: Some(port),
            interval_secs: 3600,
            timeout_ms: 1000,
            check_status: true,
            expected_status: DEFAULT_EXPECTED_STATUS.to_owned(),
        }
    }

    #[test]
    fn host_validation_accepts_ip_and_domains() {
        for host in [
            "127.0.0.1",
            "::1",
            "example.com",
            "sub.example.com",
            "localhost",
        ] {
            if let Err(err) = validate_tcp_host(host) {
                panic!("{host} should be valid: {err}");
            }
        }
    }

    #[test]
    fn host_validation_rejects_bad_values() {
        for host in [
            "",
            " example.com",
            "http://example.com",
            "example.com:80",
            "[::1]",
            "a..b",
            "-bad.com",
            "bad-.com",
            "a b",
        ] {
            assert!(
                validate_tcp_host(host).is_err(),
                "{host:?} should be invalid"
            );
        }
    }

    #[test]
    fn target_and_url_validation() {
        assert!(validate_target(&tcp_target("example.com", 443)).is_ok());
        assert!(validate_target(&tcp_target("example.com", 0)).is_err());

        let mut http = tcp_target("ignored", 80);
        http.kind = TargetKind::Http;
        http.host = None;
        http.port = None;
        http.url = Some("https://example.com/health".to_owned());
        assert!(validate_target(&http).is_ok());

        for bad in [
            "ftp://example.com",
            "https://user:pass@example.com",
            "not-a-url",
            "http://",
        ] {
            http.url = Some(bad.to_owned());
            assert!(
                validate_target(&http).is_err(),
                "{bad:?} should be rejected"
            );
        }
    }

    #[test]
    fn expected_status_spec_parses_lists_and_ranges() {
        let spec = StatusSpec::parse("200, 204,300-399").unwrap();
        assert!(spec.matches(200));
        assert!(spec.matches(204));
        assert!(spec.matches(300));
        assert!(spec.matches(399));
        assert!(!spec.matches(299));
        assert!(!spec.matches(400));
        assert_eq!(spec.display(), "200,204,300-399");

        for bad in [
            "", "abc", "99", "600", "300-200", "200,,204", "200-", "-200",
        ] {
            assert!(StatusSpec::parse(bad).is_err(), "{bad:?} should be invalid");
        }
    }

    #[test]
    fn http_status_check_is_optional_and_defaults_to_2xx_3xx() {
        let mut http = tcp_target("ignored", 80);
        http.kind = TargetKind::Http;
        http.host = None;
        http.port = None;
        http.url = Some("https://example.com/health".to_owned());
        assert!(http.check_status);
        assert_eq!(http.expected_status, "200-399");
        http.check_status = false;
        http.expected_status = String::new();
        validate_target(&http).unwrap();
        http.expected_status = "bad".to_owned();
        assert!(validate_target(&http).is_err());
        http.check_status = true;
        http.expected_status = "200,302-304".to_owned();
        validate_target(&http).unwrap();

        let legacy: TargetConfig = serde_json::from_str(
            r#"{"id":"t","name":"old","kind":"http","url":"https://example.com","timeout_ms":1000}"#,
        )
        .unwrap();
        assert!(legacy.check_status);
        assert_eq!(legacy.expected_status, "200-399");
    }

    #[test]
    fn generated_config_is_valid_and_has_unique_password() {
        let config = Config::generated();
        config.validate().unwrap();
        assert_eq!(config.admin_password.len(), 24);
        assert_eq!(config.probe_interval_secs, 3_600);
        assert_eq!(config.bind, "::");
        assert_eq!(
            config.bind_ip().unwrap(),
            "::".parse::<std::net::IpAddr>().unwrap()
        );
        // URL-style bracketed IPv6 is accepted and normalized when binding.
        let mut bracketed = config.clone();
        bracketed.bind = "[::]".to_owned();
        bracketed.validate().unwrap();
        assert_eq!(
            bracketed.bind_ip().unwrap(),
            "::".parse::<std::net::IpAddr>().unwrap()
        );
        bracketed.bind = "not-an-ip".to_owned();
        assert!(bracketed.validate().is_err());
        assert_eq!(config.http_port, 8787);
        assert_eq!(config.https_port, 8443);
        assert!(!config.https_enabled());
        assert!(config.hsts);
        assert!(
            config
                .admin_password
                .bytes()
                .all(|b| b.is_ascii_alphanumeric())
        );
        assert!(config.validate().is_ok());
    }

    #[test]
    fn https_pem_pair_and_ports_are_validated() {
        let mut config = Config::generated();
        config.https_cert = Some("cert.pem".to_owned());
        assert!(config.validate().is_err(), "cert without key must fail");
        config.https_cert = None;
        config.https_key = Some("key.pem".to_owned());
        assert!(config.validate().is_err(), "key without cert must fail");

        config.https_cert = Some("cert.pem".to_owned());
        config.https_port = config.http_port;
        assert!(config.validate().is_err(), "ports must differ");
        config.https_port = 8443;
        config.validate().unwrap();
        assert!(config.https_enabled());

        config.http_port = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn legacy_bind_with_port_is_migrated_to_http_port() {
        let dir = std::env::temp_dir().join(format!(
            "oxyprobe-config-migrate-{}",
            crate::util::random_hex(8)
        ));
        let path = dir.join("oxyprobe.json");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            &path,
            r#"{
                "bind": "0.0.0.0:9001",
                "probe_name": "old",
                "admin_password": "old-password-123"
            }"#,
        )
        .unwrap();
        let (config, created) = load_or_create(&path).expect("migrate legacy bind");
        assert!(!created);
        assert_eq!(config.bind, "0.0.0.0");
        assert_eq!(config.http_port, 9001);
        assert_eq!(config.https_port, DEFAULT_HTTPS_PORT);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(saved["bind"], "0.0.0.0");
        assert_eq!(saved["http_port"], 9001);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn older_target_configs_default_to_one_hour_interval() {
        let target: TargetConfig = serde_json::from_str(
            r#"{
                "id": "t_legacy",
                "name": "旧目标",
                "kind": "http",
                "url": "https://example.com/",
                "timeout_ms": 5000,
                "failure_limit": 3
            }"#,
        )
        .expect("legacy target should parse");
        assert_eq!(target.interval_secs, 3_600);
        validate_target(&target).unwrap();

        let mut bad = target;
        bad.interval_secs = 0;
        assert!(validate_target(&bad).is_err());
    }

    #[test]
    fn child_raw_url_rejects_credentials_and_query_strings() {
        let base = ChildConfig {
            id: "c_1".to_owned(),
            name: "child".to_owned(),
            raw_url: "https://example.com/raw".to_owned(),
            password: Some("secret-pass".to_owned()),
        };
        assert!(validate_child(&base).is_ok());

        for raw_url in [
            "https://user:pass@example.com/raw",
            "https://example.com/raw?password=secret",
            "https://example.com/raw#secret",
        ] {
            let child = ChildConfig {
                raw_url: raw_url.to_owned(),
                ..base.clone()
            };
            assert!(
                validate_child(&child).is_err(),
                "{raw_url:?} should be rejected"
            );
        }
    }

    #[test]
    fn password_policy_matches_header_constraints() {
        assert!(validate_password("p", "12345678").is_ok());
        assert!(validate_password("p", "short").is_err());
        assert!(validate_password("p", "has space").is_err());
        assert!(validate_password("p", "密码密码密码").is_err());
    }

    #[test]
    fn load_or_create_writes_secure_config_and_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "oxyprobe-config-test-{}",
            crate::util::random_hex(8)
        ));
        let path = dir.join("nested").join("oxyprobe.json");

        let (generated, created) = load_or_create(&path).expect("create starter config");
        assert!(created);
        assert_eq!(generated.bind, DEFAULT_BIND);
        assert_eq!(generated.admin_password.len(), 24);
        assert!(!generated.raw_requires_auth);
        generated.validate().unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "config with passwords must be owner-only");
        }

        let (loaded, created_again) = load_or_create(&path).expect("load existing config");
        assert!(!created_again);
        assert_eq!(loaded.admin_password, generated.admin_password);
        assert_eq!(loaded.probe_name, "local");

        let mut updated = loaded;
        updated.probe_name = "华东-01".to_owned();
        updated.raw_requires_auth = true;
        save_config(&path, &updated).expect("save updated config");
        let (reloaded, created_third) = load_or_create(&path).expect("reload config");
        assert!(!created_third);
        assert_eq!(reloaded.probe_name, "华东-01");
        assert!(reloaded.raw_requires_auth);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Invalid updates are rejected before touching the file on disk.
        let mut invalid = reloaded;
        invalid.raw_requires_auth = false;
        invalid.admin_password = "short".to_owned();
        assert!(save_config(&path, &invalid).is_err());
        let (unchanged, _) = load_or_create(&path).expect("config still valid");
        assert!(unchanged.raw_requires_auth);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
