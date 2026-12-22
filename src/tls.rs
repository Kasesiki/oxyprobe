use std::fs;
use std::io::BufReader;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::net::TcpStream;
use tokio_rustls::TlsAcceptor;

use crate::config::Config;

/// Build the HTTPS acceptor only when both cert and key are configured. Values
/// may be inline PEM text or paths to PEM files; any read/parse/mismatch error
/// fails startup with a clear message.
pub fn load_acceptor(config: &Config) -> Result<Option<TlsAcceptor>, String> {
    let Some(cert_input) = config
        .https_cert
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let Some(key_input) = config
        .https_key
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };

    let cert_pem = load_pem(cert_input, "https_cert")?;
    let key_pem = load_pem(key_input, "https_key")?;
    let certs = parse_certs(&cert_pem)?;
    let key = parse_key(&key_pem)?;

    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut server_config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| format!("初始化 HTTPS 协议版本失败：{err}"))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| format!("HTTPS 证书与私钥不合法或不匹配：{err}"))?;
    // HTTP/2 is preferred over TLS (ALPN h2), with HTTP/1.1 as fallback.
    server_config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(Some(TlsAcceptor::from(Arc::new(server_config))))
}

fn load_pem(input: &str, label: &str) -> Result<Vec<u8>, String> {
    if input.contains("-----BEGIN ") {
        return Ok(input.as_bytes().to_vec());
    }
    let path = Path::new(input);
    fs::read(path).map_err(|err| format!("读取 {label} 文件 {} 失败：{err}", path.display()))
}

fn parse_certs(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, String> {
    let mut reader = BufReader::new(pem);
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut reader)
        .collect::<Result<_, _>>()
        .map_err(|err| format!("解析 https_cert PEM 失败：{err}"))?;
    if certs.is_empty() {
        return Err("https_cert 中没有找到合法的 PEM 证书".to_owned());
    }
    Ok(certs)
}

fn parse_key(pem: &[u8]) -> Result<PrivateKeyDer<'static>, String> {
    let mut reader = BufReader::new(pem);
    let key = rustls_pemfile::private_key(&mut reader)
        .map_err(|err| format!("解析 https_key PEM 失败：{err}"))?;
    key.ok_or_else(|| "https_key 中没有找到合法的 PEM 私钥".to_owned())
}

/// TLS handshakes get a short timeout so half-open connections cannot pin tasks.
pub async fn accept(
    acceptor: &TlsAcceptor,
    stream: TcpStream,
) -> Result<tokio_rustls::server::TlsStream<TcpStream>, String> {
    match tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(err)) => Err(format!("TLS 握手失败：{err}")),
        Err(_) => Err("TLS 握手超时".to_owned()),
    }
}
