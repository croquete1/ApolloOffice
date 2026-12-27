use super::*;
use crate::test_support::{tls::certificates, TempDirGuard};
use crate::{app::App, db::Db, session};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_rustls::{
    client::TlsStream,
    rustls::{
        pki_types::{pem::PemObject, CertificateDer, PrivatePkcs8KeyDer, ServerName},
        ClientConfig, RootCertStore,
    },
    TlsConnector,
};

const INSTANCE: &str = "0123456789abcdef0123456789abcdef";

struct Fixture {
    db: Db,
    instance: String,
    public_root: String,
    listener: SocketAddrV4,
    client: TlsConnector,
    monitor: watch::Sender<bool>,
    slots: Arc<Semaphore>,
    task: tokio::task::JoinHandle<()>,
    _cleanup: TempDirGuard,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Stream = BufReader<TlsStream<TcpStream>>;
impl Fixture {
    async fn start() -> Self {
        Self::start_for(None).await
    }

    async fn start_for(app: Option<crate::app::Ax>) -> Self {
        let instance = app
            .as_ref()
            .and_then(|a| a.coordinator.as_ref())
            .map_or(INSTANCE, |coordinator| coordinator.instance())
            .to_owned();
        let dir =
            std::env::temp_dir().join(format!("apollo-vpn-test-{:032x}", rand::random::<u128>()));
        std::fs::create_dir(&dir).unwrap();
        let cleanup = TempDirGuard::new(dir.clone());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let dir = dir.canonicalize().unwrap();
        certificates(&dir);
        let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(listener) = socket.local_addr().unwrap() else {
            panic!()
        };
        // Exercise TLS over loopback without creating a tunnel, changing a
        // trust store or bypassing certificate, origin or session checks.
        let network = Network {
            listener,
            interface: "test".into(),
            peers: [Ipv4Addr::LOCALHOST].into_iter().collect(),
            instance: instance.clone(),
        };
        let mut config = Config {
            network,
            cert: dir.join("server.crt"),
            ca: dir.join("root.crt"),
            #[cfg(unix)]
            key: dir.join("server.key"),
        };
        let load_key = |path: PathBuf| PrivatePkcs8KeyDer::from_pem_file(path).unwrap();
        assert!(tls::Identity::new(&config, load_key(dir.join("root.key"))).is_err());
        config.network.listener.set_ip(Ipv4Addr::new(10, 55, 0, 1));
        assert!(tls::Identity::new(&config, load_key(dir.join("server.key"))).is_err());
        config.network.listener = listener;
        let identity = tls::Identity::new(&config, load_key(dir.join("server.key"))).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&config.key, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert!(tls::Identity::load(&config).is_ok());
            std::fs::set_permissions(&config.key, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(tls::Identity::load(&config).is_err());
            std::fs::set_permissions(&config.key, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from_pem_file(&config.ca).unwrap())
            .unwrap();
        let client = ClientConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
        let client = TlsConnector::from(Arc::new(client));
        let app = if let Some(mut app) = app {
            let state = Arc::get_mut(&mut app).unwrap();
            state.dd = dir.clone();
            state.me = dir.join("app");
            app
        } else {
            let db = Db::mem();
            assert_eq!(
                db.run(
                    "insert into private_installation values(1,?)",
                    crate::pa![INSTANCE]
                ),
                1
            );
            Arc::new(App::new(db, dir.clone(), 1, dir.join("app")))
        };
        let db = app.db.clone();
        let (monitor, signal) = watch::channel(true);
        let slots = Arc::new(Semaphore::new(CONNECTIONS));
        let permits = slots.clone();
        let task = tokio::spawn(async move {
            let mut active = JoinSet::new();
            while let Ok((stream, SocketAddr::V4(peer))) = socket.accept().await {
                let slot = permits.clone().try_acquire_owned().unwrap();
                let scope = config.network.audience(*peer.ip()).unwrap();
                active.spawn(connection(
                    app.clone(),
                    stream,
                    slot,
                    identity.acceptor.clone(),
                    scope,
                    signal.clone(),
                ));
            }
        });
        Self {
            db,
            instance,
            public_root: std::fs::read_to_string(dir.join("root.crt")).unwrap(),
            listener,
            client,
            monitor,
            slots,
            task,
            _cleanup: cleanup,
        }
    }

    fn scope(&self) -> Audience {
        Audience::Vpn {
            instance: self.instance.clone(),
            listener: self.listener,
            peer: Ipv4Addr::LOCALHOST,
        }
    }

    async fn request(&self, request: &str, expected: u16) -> (String, Stream) {
        let s = TcpStream::connect(self.listener).await.unwrap();
        let name = ServerName::from(std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
        let stream = self.client.connect(name, s).await.unwrap();
        assert_eq!(
            stream.get_ref().1.protocol_version(),
            Some(tokio_rustls::rustls::ProtocolVersion::TLSv1_3)
        );
        let mut stream = BufReader::new(stream);
        stream
            .write_all(
                request
                    .replace("@host", &self.listener.to_string())
                    .as_bytes(),
            )
            .await
            .unwrap();
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert!(headers.len() < 16 * 1024 && stream.read_line(&mut headers).await.unwrap() > 0);
        }
        assert!(
            headers.starts_with(&format!("HTTP/1.1 {expected} ")),
            "unexpected status {:?}",
            headers.lines().next()
        );
        (headers, stream)
    }

    async fn login(&self) -> String {
        let code = self.scope().issue_code(&self.db).unwrap();
        let request=format!("POST /auth/vpn HTTP/1.1\r\nHost: @host\r\nOrigin: https://@host\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 34\r\n\r\nc={code}");
        self.request(&request.replace("https://", "http://"), 403)
            .await;
        self.request(&request.replace("Origin: https://@host\r\n", ""), 403)
            .await;
        let (headers, _) = self.request(&request, 303).await;
        self.request(&request, 401).await;
        let set = headers
            .lines()
            .find_map(|s| s.strip_prefix("set-cookie: "))
            .unwrap();
        assert!(
            set.starts_with("__Host-ao-vpn=")
                && set.contains("; Secure; HttpOnly; SameSite=Strict; Path=/; Max-Age=3600")
        );
        let cookie = set.split(';').next().unwrap();
        let secret = cookie.split_once('=').unwrap().1;
        assert!(Audience::Local.authenticate(&self.db, secret).is_none());
        cookie.to_string()
    }
}
#[tokio::test]
async fn configuration_transfer_preserves_authority_over_two_tls_sessions() {
    use tokio::io::AsyncReadExt;
    let ((a, _), (b, grant)) = crate::coordination::tests::two_installations();
    let source = Fixture::start_for(Some(a)).await;
    let destination = Fixture::start_for(Some(b)).await;
    assert_ne!(source.instance, destination.instance);
    source
        .db
        .0
        .lock()
        .unwrap()
        .execute_batch(
            "insert into rp(full,on_,ci,steward_close) values('croquete1/new',1,'cargo test',1);
         insert into repository_bindings values('croquete1/new',16768315,82,1);
         insert into hs(id,dk,on_,t0) values('local',1,1,1);",
        )
        .unwrap();
    let first = source.login().await;
    let second = destination.login().await;
    let request = format!("GET /api/export HTTP/1.1\r\nHost: @host\r\nCookie: {first}\r\n\r\n");
    let (headers, mut stream) = source.request(&request, 200).await;
    assert!(headers.contains("cache-control: no-store"));
    let size = headers
        .lines()
        .find_map(|s| s.strip_prefix("content-length: "))
        .unwrap()
        .parse::<usize>()
        .unwrap();
    assert!((1..=1024 * 1024).contains(&size));
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes).await.unwrap();
    let file = String::from_utf8(bytes).unwrap();
    assert!(!file.contains("repository_id") && !file.contains("merge_activation"));
    let upload = |cookie: &str| {
        format!(
        "POST /api/import HTTP/1.1\r\nHost: @host\r\nOrigin: https://@host\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nX-AO: 1\r\nContent-Length: {size}\r\n\r\n{file}"
    )
    };
    destination.request(&upload(&first), 401).await;
    let body = upload(&second);
    destination
        .request(&body.replace("Origin: https://@host\r\n", ""), 403)
        .await;
    destination
        .request(&body.replace("X-AO: 1\r\n", ""), 403)
        .await;
    assert_eq!(destination.db.n("select count(*) from rp", crate::pa![]), 1);
    destination.request(&body, 200).await;
    assert!(grant.current(&destination.db, None));
    assert_eq!(destination.db.n("select count(*) from rp where full='croquete1/new' and on_=0 and steward_close=0 and ci='cargo test'",crate::pa![]),1);
    assert_eq!(
        destination
            .db
            .n("select count(*) from repository_bindings", crate::pa![]),
        1
    );
    assert_eq!(
        destination.db.n(
            "select count(*) from hs where id='local' and dk=1 and raw=0 and on_=0",
            crate::pa![]
        ),
        1
    );
    destination.monitor.send(false).unwrap();
    destination.request(&body, 403).await;
    destination
        .request(&request.replace(&first, &second), 403)
        .await;
    assert!(grant.current(&destination.db, None));
    source.request(&request, 200).await;
}

#[tokio::test]
async fn dashboard_handles_only_scoped_browser_requests_over_tls() {
    use tokio::io::AsyncReadExt;
    let f = Fixture::start().await;
    let test = async {
        let (headers, _) = f
            .request("GET / HTTP/1.1\r\nHost: @host\r\n\r\n", 200)
            .await;
        assert!(
            headers.contains(&format!("wss://{}", f.listener))
                && !headers.contains("ws://localhost")
        );
        assert!(headers.contains("referrer-policy: same-origin"));
        let cookie = f.login().await;
        let req = format!("GET /api/state HTTP/1.1\r\nHost: @host\r\nCookie: {cookie}\r\n\r\n");
        f.request(&req, 200).await;
        for extra in [
            "Origin: https://@host\r\nOrigin: https://@host",
            "Cookie: another=x; @cookie",
            "Sec-Fetch-Site: cross-site",
        ] {
            let bad = req
                .replace("Cookie:", &format!("{extra}\r\nCookie:"))
                .replace("@cookie", &cookie);
            let status = if extra.starts_with("Cookie:") {
                401
            } else {
                403
            };
            let (response, _) = f.request(&bad, status).await;
            assert!(!response.contains("set-cookie:"));
        }
        f.request(&req.replace("Host: @host", "Host: localhost:1"), 421)
            .await;
        f.request(
            &req.replace("Cookie:", "X-Forwarded-For: 10.1.1.1\r\nCookie:"),
            403,
        )
        .await;
        f.request(
            &req.replace("Cookie:", "Origin: https://example.invalid\r\nCookie:"),
            403,
        )
        .await;
        f.request(&req.replace("__Host-ao-vpn=", "ao="), 401).await;
        for path in [
            "/v1/repos",
            "/int/mcp",
            "/auth/google",
            "/auth/link",
            "/api/hooktok",
            "/api/apitok",
        ] {
            f.request(&req.replace("/api/state", path), 403).await;
        }
        let websocket = format!("GET /api/ws HTTP/1.1\r\nHost: @host\r\nOrigin: https://@host\r\nCookie: {cookie}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n");
        f.request(&websocket.replace("Origin: https://@host\r\n", ""), 403)
            .await;
        let (_, mut stream) = f.request(&websocket, 101).await;
        assert_eq!(stream.read_u8().await.unwrap(), 0x81);
        assert!(f.slots.available_permits() < CONNECTIONS);
        f.monitor.send(false).unwrap();
        f.request(&req, 403).await;
        let mut closed = Vec::new();
        let _ = timeout(
            Duration::from_secs(5),
            stream.take(8 * 1024 * 1024).read_to_end(&mut closed),
        )
        .await
        .expect("VPN WebSocket survived tunnel loss");
        assert!(closed.len() < 8 * 1024 * 1024);
    };
    timeout(Duration::from_secs(30), test).await.unwrap()
}

// Pass only the ephemeral CA certificate and a single-use fixture code.
// The browser goes through the actual form, HTTP handlers and WebSocket.
async fn browser_session(
    f: &Fixture,
) -> (
    tokio::process::Child,
    BufReader<tokio::process::ChildStdout>,
) {
    use std::process::Stdio;
    let code = f.scope().issue_code(&f.db).unwrap();
    let request = serde_json::json!({"root":f.public_root,"port":f.listener.port(),"code":code});
    let python = if cfg!(windows) { "python" } else { "python3" };
    let mut command = tokio::process::Command::new(python);
    command.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "TEMP",
        "TMP",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
        "LANG",
        "APOLLO_TEST_FIREFOX",
        "APOLLO_TEST_NSS_IMAGE",
    ] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    let mut child = command
        .args(["-I", "-S", "quality/private_vpn_browser.py"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).await.unwrap();
    assert_eq!(line.trim_end(), "BROWSER_AUTHENTICATED");
    (child, output)
}

#[tokio::test]
async fn tunnel_loss_rejects_live_and_future_logins() {
    let f = Fixture::start().await;
    timeout(Duration::from_secs(130), async {
        let local = Audience::Local.issue_code(&f.db).unwrap();
        let pending = f.scope().issue_code(&f.db).unwrap();
        let cookie = f.login().await;
        let req=format!("GET /api/state HTTP/1.1\r\nHost: @host\r\nCookie: {cookie}\r\n\r\n");
        f.request(&req,200).await;
        let browser = if std::env::var_os("APOLLO_TEST_FIREFOX").is_some() {
            Some(browser_session(&f).await)
        } else {
            None
        };
        f.monitor.send(false).unwrap();
        f.request(&req,403).await;
        f.request("GET /auth/vpn HTTP/1.1\r\nHost: @host\r\n\r\n",403).await;
        let login=format!("POST /auth/vpn HTTP/1.1\r\nHost: @host\r\nOrigin: https://@host\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 34\r\n\r\nc={pending}");
        f.request(&login,403).await;
        session::revoke_vpn(&f.db).unwrap();
        assert!(f.scope().redeem(&f.db,&pending).unwrap().is_none());
        assert!(Audience::Local.redeem(&f.db,&local).unwrap().is_some());
        if let Some((mut child,mut output)) = browser {
            child.stdin.take().unwrap().write_all(b"TUNNEL_CLOSED\n").await.unwrap();
            let mut line = String::new();
            output.read_line(&mut line).await.unwrap();
            assert!(child.wait().await.unwrap().success());
            assert_eq!(line.trim_end(),"BROWSER_REVOKED");
            println!("APOLLO_VPN_BROWSER_COMPLETE");
        }
    }).await.expect("tunnel shutdown with TLS and browser");
}

#[tokio::test]
async fn vpn_shutdown_preserves_local_sessions_and_single_use_codes() {
    let f = Fixture::start().await;
    timeout(Duration::from_secs(20), async {
        let cookie = f.login().await;
        let code = Audience::Local.issue_code(&f.db).unwrap();
        let local = Audience::Local.redeem(&f.db, &code).unwrap().unwrap();
        let pending = Audience::Local.issue_code(&f.db).unwrap();
        let expired = f.scope().issue_code(&f.db).unwrap();
        session::revoke_vpn(&f.db).unwrap();
        let request = format!("GET /api/state HTTP/1.1\r\nHost: @host\r\nCookie: {cookie}\r\n\r\n");
        f.request(&request, 401).await;
        assert!(f.scope().redeem(&f.db, &expired).unwrap().is_none());
        assert!(Audience::Local.authenticate(&f.db, &local).is_some());
        assert!(Audience::Local.redeem(&f.db, &pending).unwrap().is_some());
    })
    .await
    .unwrap()
}
