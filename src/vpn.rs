//! Direct HTTPS dashboard on a pinned private tunnel. No forwarded client
//! identity, public bind, plaintext fallback or API bridge.
mod config;
#[cfg(target_os = "linux")]
#[path = "vpn/linux.rs"]
mod interface;
#[cfg(windows)]
#[path = "vpn/windows.rs"]
mod interface;
#[cfg(test)]
mod tests;
mod tls;
#[cfg(windows)]
pub(crate) use tls::valid_secret;

use crate::{app::Ax, session::Audience};
use anyhow::{ensure, Context, Result};
pub(crate) use config::{login, SETTINGS};
use config::{Config, Network};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use socket2::{Domain, Socket, Type};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use std::{
    pin::Pin,
    task::{Context as TaskContext, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::{watch, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

const CONNECTIONS: usize = 32;
const HANDSHAKE: Duration = Duration::from_secs(5);

#[cfg(not(any(windows, target_os = "linux")))]
mod interface {
    use super::*;
    pub(super) async fn inspect(_: &Network) -> Result<u32> {
        anyhow::bail!("unsupported VPN platform")
    }
    pub(super) fn restrict(_: &Socket, _: &Network) -> Result<()> {
        anyhow::bail!("unsupported VPN platform")
    }
    pub(super) fn current(_: &Network, _: u32) -> bool {
        false
    }
}

pub(crate) struct Server {
    net: Network,
    listener: TcpListener,
    index: u32,
    identity: tls::Identity,
}

#[cfg(any(windows, target_os = "linux"))]
#[derive(PartialEq)]
pub(crate) struct Inspection {
    network: Network,
    index: Option<u32>,
    leaf: Option<[u8; 32]>,
}

#[cfg(any(windows, target_os = "linux"))]
impl Inspection {
    pub(crate) fn instance(&self) -> &str {
        &self.network.instance
    }

    pub(crate) fn tunnel(&self) -> Result<Option<serde_json::Value>> {
        self.index
            .map(|_| tunnel_report(self.network.peers.len()))
            .transpose()
    }

    pub(crate) fn identity(&self) -> Option<serde_json::Value> {
        self.leaf.map(|_| identity_report())
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn identity_report() -> serde_json::Value {
    serde_json::json!({"protocol":"TLS1.3","chain_and_ip":"verified","key_match":"verified"})
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) fn tunnel_report(peers: usize) -> Result<serde_json::Value> {
    ensure!(
        (1..=config::MAX_PEERS).contains(&peers),
        "invalid private peer count"
    );
    Ok(
        serde_json::json!({"interface":"wireguard","configured_peers":peers,
        "socket_policy":"verified","scope":"local_interface_only"}),
    )
}

/// Neither check opens a listener. Only an explicit identity check may
/// load the machine-local service key.
#[cfg(any(windows, target_os = "linux"))]
pub(crate) async fn inspect(
    network: bool,
    identity: Option<&crate::upd::InstalledRelease>,
) -> Result<Option<Inspection>> {
    if !network && identity.is_none() {
        return Ok(None);
    }
    let config = Config::load()?.context("VPN not configured")?;
    let leaf = if identity.is_some() {
        Some(tls::Identity::load(&config)?.leaf_digest())
    } else {
        None
    };
    let net = &config.network;
    let index = if network {
        let index = interface::inspect(net).await?;
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        interface::restrict(&socket, net)?;
        ensure!(interface::current(net, index), "VPN interface changed");
        Some(index)
    } else {
        None
    };
    Ok(Some(Inspection {
        network: config.network,
        index,
        leaf,
    }))
}

pub(crate) async fn prepare(a: &Ax) -> Result<Option<Server>> {
    let config = Config::load()?;
    let Some(config) = config else {
        return Ok(None);
    };
    let coordinator = a
        .coordinator
        .as_ref()
        .context("private profile required for VPN")?;
    ensure!(
        coordinator.instance() == config.network.instance,
        "VPN installation changed"
    );
    let identity = tls::Identity::load(&config)
        .map_err(|_| anyhow::anyhow!("VPN certificate, trust chain or private key unavailable"))?;
    let net = config.network;
    let index = interface::inspect(&net).await?;
    let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
    interface::restrict(&socket, &net)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::V4(net.listener).into())?;
    socket.listen(CONNECTIONS as i32)?;
    let listener = TcpListener::from_std(socket.into())?;
    ensure!(
        listener.local_addr()? == SocketAddr::V4(net.listener) && interface::current(&net, index),
        "VPN endpoint changed during binding"
    );
    Ok(Some(Server {
        net,
        index,
        listener,
        identity,
    }))
}

impl Server {
    async fn monitor(&self) -> Result<()> {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            ensure!(
                interface::inspect(&self.net).await? == self.index,
                "tunnel changed"
            );
            self.identity.verify()?;
        }
    }

    async fn accept(&self, a: &Ax, active: watch::Receiver<bool>) -> Result<()> {
        let permits = Arc::new(Semaphore::new(CONNECTIONS));
        let mut tasks = JoinSet::new();
        loop {
            tokio::select! {
                Some(result)=tasks.join_next(),if !tasks.is_empty()=>{
                    result.context("VPN request failed")?;
                }
                ready=self.listener.accept()=>{
                    let (stream,source)=ready?;
                    let SocketAddr::V4(remote)=source else {continue};
                    let Ok(scope)=self.net.audience(*remote.ip()) else{continue};
                    if stream.local_addr()?!=SocketAddr::V4(self.net.listener) || !interface::current(&self.net,self.index) {
                        anyhow::bail!("VPN interface changed");
                    }
                    let Ok(slot)=permits.clone().try_acquire_owned() else{continue};
                    tasks.spawn(connection(a.clone(),stream,slot,self.identity.acceptor.clone(),scope,active.clone()));
                }
            }
        }
    }

    pub(crate) async fn serve(self, a: Ax) {
        let (signal, active) = watch::channel(true);
        let stopped = tokio::select! {
            _=a.quit.notified()=>false,
            _=self.monitor()=>true,
            _=self.accept(&a,active)=>true,
        };
        signal.send_replace(false);
        drop(self);
        if stopped {
            eprintln!("Private dashboard closed because the verified tunnel or TLS context is unavailable. Restart after verification.");
            if crate::session::revoke_vpn(&a.db).is_err() {
                eprintln!("VPN session revocation failed. The private dashboard remains closed.");
            }
        }
    }
}

// The permit travels with the socket when Hyper upgrades it to WebSocket.
struct Admitted {
    stream: TcpStream,
    _slot: OwnedSemaphorePermit,
}
impl AsyncRead for Admitted {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(cx, buf)
    }
}
impl AsyncWrite for Admitted {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.stream).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut TaskContext<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

async fn connection(
    a: Ax,
    stream: TcpStream,
    slot: OwnedSemaphorePermit,
    tls: TlsAcceptor,
    scope: Audience,
    active: watch::Receiver<bool>,
) {
    let Ok(Ok(stream)) = timeout(
        HANDSHAKE,
        tls.accept(Admitted {
            stream,
            _slot: slot,
        }),
    )
    .await
    else {
        return;
    };
    let serve = service_fn(move |request: hyper::Request<hyper::body::Incoming>| {
        let app = a.clone();
        let audience = scope.clone();
        let signal = active.clone();
        async move {
            let response = crate::web::serve_dashboard(
                app,
                request.map(axum::body::Body::new),
                audience,
                Some(signal),
            )
            .await;
            Ok::<_, std::convert::Infallible>(response)
        }
    });
    let _ = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(8))
        .max_headers(64)
        .max_buf_size(32 * 1024)
        .keep_alive(false)
        .serve_connection(TokioIo::new(stream), serve)
        .with_upgrades()
        .await;
}
