mod config;
mod history;
mod model;
mod probe;
mod scheduler;
mod state;
mod tls;
mod util;
mod web;

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use clap::Parser;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto;
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;

use crate::config::{DEFAULT_CONFIG_FILE, load_or_create};
use crate::history::{history_path_for, load_history, save_history};
use crate::state::AppState;

#[derive(Debug, Parser)]
#[command(
    name = "oxyprobe",
    version,
    about = "轻量 HTTP/TCP 探针：原生前端 + hyper 服务 + 去中心化 /raw 聚合",
    long_about = "oxyprobe 是一个单进程、低开销的 HTTP/TCP 可用性探针。\n\
前端由 Bun + Vite + 原生 TypeScript + Tailwind CSS 构建并编译进二进制；配置和历史分别保存在同目录的 JSON / MessagePack 文件中。\n\
首次运行且配置文件不存在时会自动生成配置并打印初始管理密码。\n\
在配置文件中填写 https_cert / https_key（PEM 文件路径或内联 PEM）即可同时启用 HTTPS 与 HSTS。"
)]
struct Cli {
    /// JSON 配置文件路径（不存在时自动创建）
    #[arg(
        short,
        long,
        value_name = "FILE",
        default_value = DEFAULT_CONFIG_FILE
    )]
    config: PathBuf,
}

// A probe is I/O-bound: one async runtime thread keeps the footprint minimal
// while still serving HTTP/HTTPS and scheduling all probes concurrently.
#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("[oxyprobe] 启动失败：{err}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<(), String> {
    let (config, created) = load_or_create(&cli.config)?;
    let display_path = absolute_display(&cli.config);
    let history_path = history_path_for(&cli.config);
    let history_display = absolute_display(&history_path);
    let mut history = load_history(&history_path)?;
    if history.prune_to_config(&config)
        && let Err(err) = save_history(&history_path, &history)
    {
        eprintln!("[oxyprobe] 清理旧历史记录后保存失败：{err}");
    }

    let tls_acceptor = tls::load_acceptor(&config)?;

    let user_agent = format!("oxyprobe/{}", env!("CARGO_PKG_VERSION"));
    let probe_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(&user_agent)
        .build()
        .map_err(|err| format!("初始化 HTTP 探测客户端失败：{err}"))?;
    let raw_client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(5))
        .user_agent(&user_agent)
        .build()
        .map_err(|err| format!("初始化子探针客户端失败：{err}"))?;

    let bind_ip = config.bind_ip()?;
    let http_listener = bind_listener(bind_ip, config.http_port, "http").await?;
    let local_http_addr = http_listener
        .local_addr()
        .map_err(|err| format!("读取 HTTP 监听地址失败：{err}"))?;

    let (https_listener, local_https_addr) = if tls_acceptor.is_some() {
        let listener = bind_listener(bind_ip, config.https_port, "https").await?;
        let local = listener
            .local_addr()
            .map_err(|err| format!("读取 HTTPS 监听地址失败：{err}"))?;
        (Some(listener), Some(local))
    } else {
        (None, None)
    };

    let state = Arc::new(AppState::new(
        cli.config.clone(),
        history_path,
        config,
        history,
        probe_client,
        raw_client,
    ));

    {
        let config = state.config.read().await;
        if created {
            println!("[oxyprobe] 已创建初始配置：{display_path}");
            println!(
                "[oxyprobe] 初始管理密码（仅本次显示，请妥善保存）：{}",
                config.admin_password
            );
            println!("[oxyprobe] 可修改配置文件中的 admin_password 后重启来更换密码");
        }
        println!(
            "[oxyprobe] 探针 \"{}\" 正在监听 http://{}（HTTP/1.1 + HTTP/2）",
            config.probe_name, local_http_addr
        );
        if let Some(https_addr) = local_https_addr {
            println!(
                "[oxyprobe] 同时监听 https://{https_addr}（ALPN h2/HTTP1.1，已启用 HSTS{}）",
                if config.hsts { "" } else { "关闭" }
            );
        }
        println!(
            "[oxyprobe] 总览页：http://{local_http_addr}/    管理后台：http://{local_http_addr}/admin"
        );
        println!("[oxyprobe] 探测历史（MessagePack）：{history_display}");
        if local_http_addr.ip().is_unspecified() {
            println!(
                "[oxyprobe] 提示：正在监听通配地址（默认 :: 同时接受 IPv4/IPv6），请使用本机实际 IP 或域名访问；建议填写 https_cert/https_key 直接启用 HTTPS"
            );
        }
    }

    tokio::spawn(scheduler::run(Arc::clone(&state)));
    let http_future = serve_http(http_listener, Arc::clone(&state), false);
    tokio::pin!(http_future);
    if let (Some(https_listener), Some(tls_acceptor)) = (https_listener, tls_acceptor) {
        let https_future = serve_https(https_listener, state, tls_acceptor);
        tokio::pin!(https_future);
        tokio::select! {
            result = &mut http_future => result,
            result = &mut https_future => result,
        }
    } else {
        http_future.await
    }
}

/// Bind a listener for one IP family. When `bind` is the IPv6 wildcard `::`,
/// explicitly disable `IPV6_V6ONLY` so the single socket accepts both IPv6 and
/// IPv4 (IPv4-mapped) connections on Linux, BSD and Windows.
async fn bind_listener(ip: IpAddr, port: u16, scheme: &str) -> Result<TcpListener, String> {
    let addr = SocketAddr::new(ip, port);
    match ip {
        IpAddr::V4(_) => TcpListener::bind(addr)
            .await
            .map_err(|err| format!("监听 {scheme}://{addr} 失败：{err}")),
        IpAddr::V6(v6) => {
            let socket = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))
                .map_err(|err| format!("监听 {scheme}://{addr} 失败：{err}"))?;
            if v6.is_unspecified() {
                socket.set_only_v6(false).map_err(|err| {
                    format!("监听 {scheme}://{addr} 失败：无法启用 IPv4/IPv6 双栈：{err}")
                })?;
            }
            socket
                .set_nonblocking(true)
                .map_err(|err| format!("监听 {scheme}://{addr} 失败：{err}"))?;
            socket
                .bind(&addr.into())
                .map_err(|err| format!("监听 {scheme}://{addr} 失败：{err}"))?;
            socket
                .listen(1024)
                .map_err(|err| format!("监听 {scheme}://{addr} 失败：{err}"))?;
            let std_listener: std::net::TcpListener = socket.into();
            TcpListener::from_std(std_listener)
                .map_err(|err| format!("监听 {scheme}://{addr} 失败：{err}"))
        }
    }
}

async fn serve_http(listener: TcpListener, state: Arc<AppState>, tls: bool) -> Result<(), String> {
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                // Transient accept errors (e.g. EMFILE) should not kill the probe.
                eprintln!("[oxyprobe] accept 失败：{err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            serve_connection(io, state, tls).await;
        });
    }
}

async fn serve_https(
    listener: TcpListener,
    state: Arc<AppState>,
    acceptor: TlsAcceptor,
) -> Result<(), String> {
    loop {
        let (stream, _peer) = match listener.accept().await {
            Ok(accepted) => accepted,
            Err(err) => {
                eprintln!("[oxyprobe] accept 失败：{err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let state = Arc::clone(&state);
        let acceptor = acceptor.clone();
        tokio::spawn(async move {
            match tls::accept(&acceptor, stream).await {
                Ok(tls_stream) => {
                    let io = TokioIo::new(tls_stream);
                    serve_connection(io, state, true).await;
                }
                Err(err) => {
                    // A failed handshake is a per-connection issue; keep serving.
                    let _ = err;
                }
            }
        });
    }
}

async fn serve_connection<I>(io: TokioIo<I>, state: Arc<AppState>, tls: bool)
where
    I: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |req| {
        let state = Arc::clone(&state);
        async move { web::handle(req, state, tls).await }
    });
    // Sniff the first bytes so HTTP/1.1, h2c prior-knowledge and TLS ALPN h2
    // all share the same handler. Client disconnects and malformed HTTP are
    // per-connection concerns; dropping the task is sufficient.
    let builder = auto::Builder::new(TokioExecutor::new());
    let _ = builder.serve_connection(io, service).await;
}

fn absolute_display(path: &Path) -> String {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        canonical.display().to_string()
    } else if path.is_absolute() {
        path.display().to_string()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path).display().to_string())
            .unwrap_or_else(|_| path.display().to_string())
    }
}
