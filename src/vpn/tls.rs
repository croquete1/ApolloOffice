use super::config::Config;
use anyhow::{ensure, Context, Result};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use tokio_rustls::{
    rustls::{
        self,
        client::{danger::ServerCertVerifier, WebPkiServerVerifier},
        pki_types::{
            pem::PemObject, CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime,
        },
        RootCertStore, ServerConfig,
    },
    TlsAcceptor,
};
#[cfg(unix)]
use zeroize::Zeroizing;

const MAX_CHAIN_BYTES: u64 = 128 * 1024;
type Certificate = CertificateDer<'static>;

pub(super) struct Identity {
    pub(super) acceptor: TlsAcceptor,
    verifier: Arc<WebPkiServerVerifier>,
    chain: Vec<Certificate>,
    name: ServerName<'static>,
}

fn read_certificates(path: &Path) -> Result<Vec<Certificate>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && (1..=MAX_CHAIN_BYTES).contains(&meta.len()),
        "invalid VPN certificate file"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no arguments and cannot fail.
        let uid = unsafe { libc::geteuid() };
        ensure!(
            (meta.uid() == uid || meta.uid() == 0) && meta.mode() & 0o022 == 0,
            "untrusted VPN certificate file"
        );
    }
    #[cfg(windows)]
    crate::db::security::check_file(&meta)?;
    let mut raw = Vec::new();
    file.take(MAX_CHAIN_BYTES + 1).read_to_end(&mut raw)?;
    ensure!(
        raw.len() as u64 == meta.len(),
        "VPN certificate changed during read"
    );
    let text = std::str::from_utf8(&raw)?;
    let mut remaining = text.trim();
    let mut chain = Vec::new();
    const END: &str = "-----END CERTIFICATE-----";
    while !remaining.is_empty() {
        ensure!(
            remaining.starts_with("-----BEGIN CERTIFICATE-----") && chain.len() < 8,
            "unexpected VPN certificate material"
        );
        let end = remaining.find(END).context("incomplete VPN certificate")? + END.len();
        chain.push(CertificateDer::from_pem_slice(
            &remaining.as_bytes()[..end],
        )?);
        remaining = remaining[end..].trim_start();
    }
    ensure!(!chain.is_empty(), "empty VPN certificate file");
    Ok(chain)
}

#[cfg(unix)]
fn key(config: &Config) -> Result<PrivatePkcs8KeyDer<'static>> {
    let raw = Zeroizing::new(crate::service_file::private_text(
        &config.key,
        64,
        16 * 1024,
    )?);
    let text = raw.trim();
    ensure!(
        text.starts_with("-----BEGIN PRIVATE KEY-----")
            && text.ends_with("-----END PRIVATE KEY-----")
            && text.matches("-----BEGIN").count() == 1
            && text.matches("-----END").count() == 1,
        "expected one PKCS#8 key"
    );
    Ok(PrivatePkcs8KeyDer::from_pem_slice(text.as_bytes())?)
}

#[cfg(windows)]
fn decode_key(secret: &str) -> Result<PrivatePkcs8KeyDer<'static>> {
    use base64::{engine::general_purpose::STANDARD, Engine};
    ensure!(
        (64..=1280).contains(&secret.len()),
        "invalid VPN credential length"
    );
    Ok(PrivatePkcs8KeyDer::from(
        STANDARD.decode(secret.as_bytes())?,
    ))
}

#[cfg(windows)]
pub(crate) fn valid_secret(secret: &str) -> bool {
    decode_key(secret).is_ok_and(|key| {
        rustls::crypto::ring::sign::any_supported_type(&PrivateKeyDer::Pkcs8(key)).is_ok()
    })
}

#[cfg(windows)]
fn key(config: &Config) -> Result<PrivatePkcs8KeyDer<'static>> {
    use crate::windows_secret::{Entry, Purpose};
    let key = Entry::new(Purpose::VpnKey, &config.network.instance)?
        .read()?
        .ok_or_else(|| anyhow::anyhow!("VPN key unavailable"))?;
    decode_key(&key)
}

impl Identity {
    pub(super) fn load(config: &Config) -> Result<Self> {
        Self::new(config, key(config)?)
    }

    pub(super) fn new(config: &Config, key: PrivatePkcs8KeyDer<'static>) -> Result<Self> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let chain = read_certificates(&config.cert)?;
        let roots = read_certificates(&config.ca)?;
        ensure!(
            roots.len() == 1 && !chain.contains(&roots[0]),
            "use a separate VPN root certificate"
        );
        let mut trust = RootCertStore::empty();
        trust.add(roots[0].clone())?;
        let verifier =
            WebPkiServerVerifier::builder_with_provider(Arc::new(trust), provider.clone())
                .build()?;
        let mut tls = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(chain.clone(), PrivateKeyDer::Pkcs8(key))?;
        tls.alpn_protocols = vec![b"http/1.1".to_vec()];
        let identity = Self {
            acceptor: TlsAcceptor::from(Arc::new(tls)),
            verifier,
            chain,
            name: ServerName::from(std::net::IpAddr::V4(*config.network.listener.ip())),
        };
        identity.verify()?;
        Ok(identity)
    }
    #[cfg(any(windows, target_os = "linux"))]
    pub(super) fn leaf_digest(&self) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        Sha256::digest(self.chain[0].as_ref()).into()
    }

    pub(super) fn verify(&self) -> Result<()> {
        self.verifier.verify_server_cert(
            &self.chain[0],
            &self.chain[1..],
            &self.name,
            &[],
            UnixTime::now(),
        )?;
        Ok(())
    }
}
