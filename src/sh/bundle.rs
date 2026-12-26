//! Git bundles travel on a framed stream, separate from job scripts and logs.
//! Keep the supervisor attached until completion, including under backpressure.
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};
use std::io::{Error, Result};
use std::path::Path;
use std::time::SystemTime;
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt};

pub(crate) const MAX_BYTES: u64 = 1024 * 1024 * 1024;
const RAW: usize = 48 * 1024;
const ENCODED: usize = RAW / 3 * 4;
const INVALID: &str = "Git bundle transfer incomplete or invalid";

pub(crate) enum Transfer {
    Upload(Upload),
    Download(Download),
}

pub(crate) struct Upload {
    file: File,
    size: u64,
    modified: SystemTime,
    marker: String,
}

pub(crate) struct Download(File);

fn check_size(size: u64, max: u64) -> Result<()> {
    if !(1..=max).contains(&size) {
        return Err(Error::other("Git bundle empty or above the transfer limit"));
    }
    Ok(())
}

impl Transfer {
    pub(crate) fn upload(path: &Path) -> Result<Self> {
        let file = crate::service_file::git_bundle(path, false)?;
        let metadata = file.metadata()?;
        check_size(metadata.len(), MAX_BYTES)?;
        Ok(Self::Upload(Upload {
            file: File::from_std(file),
            size: metadata.len(),
            modified: metadata.modified()?,
            marker: format!("APOLLO_BUNDLE_{}", hex::encode(rand::random::<[u8; 16]>())),
        }))
    }

    pub(crate) fn download(path: &Path) -> Result<Self> {
        let file = crate::service_file::git_bundle(path, true)?;
        Ok(Self::Download(Download(File::from_std(file))))
    }
}

// Bash parses this single command before reading any data. An incomplete
// body or missing final marker must never launch Git or become shell input.
// The outer job's EXIT trap remains responsible for its own npm directory.
pub(crate) fn upload_script(body: &str, size: u64, marker: &str) -> String {
    let encoded = size.div_ceil(3) * 4;
    format!(
        r#"(
umask 077
if [ -z "$TMPDIR" ]; then TMPDIR=/tmp; fi
_ao_bundle=$(mktemp -d "$TMPDIR/ao-bundle.XXXXXXXX") || exit 1
trap 'rm -f -- "$_ao_bundle/transfer.bundle"; rmdir -- "$_ao_bundle"' EXIT
export _ao_upload="$_ao_bundle/transfer.bundle"
( set -o pipefail; head -c {encoded} | base64 -d > "$_ao_upload" ) || exit 1
IFS= read -r _ao_commit && [ "$_ao_commit" = '{marker}' ] || exit 1
[ "$(wc -c < "$_ao_upload")" -eq {size} ] || exit 1
{body}
); exit $?
"#
    )
}

impl Upload {
    pub(super) fn wrap(&self, body: &str) -> String {
        upload_script(body, self.size, &self.marker)
    }

    pub(super) async fn send(mut self, sink: &mut (impl AsyncWrite + Unpin)) -> Result<()> {
        let mut raw = vec![0; RAW];
        let mut encoded = vec![0; ENCODED];
        let mut remaining = self.size;
        while remaining != 0 {
            let count = remaining.min(RAW as u64) as usize;
            self.file.read_exact(&mut raw[..count]).await?;
            let n = STANDARD
                .encode_slice(&raw[..count], &mut encoded)
                .map_err(|_| Error::other(INVALID))?;
            sink.write_all(&encoded[..n]).await?;
            remaining -= count as u64;
        }
        let extra = self.file.read(&mut raw[..1]).await?;
        let observed = self.file.metadata().await?;
        if extra != 0 || observed.len() != self.size || observed.modified()? != self.modified {
            return Err(Error::other(INVALID));
        }
        sink.write_all(self.marker.as_bytes()).await?;
        sink.write_all(b"\n").await
    }
}

impl Download {
    pub(super) async fn receive(
        self,
        source: impl AsyncRead + Unpin,
    ) -> std::result::Result<String, &'static str> {
        self.store(source, MAX_BYTES).await.map_err(|_| INVALID)?;
        Ok(String::new())
    }

    async fn store(mut self, mut source: impl AsyncRead + Unpin, limit: u64) -> Result<()> {
        // Fixed-width length, then canonical RFC 4648 without whitespace.
        let mut header = [0; 15];
        source.read_exact(&mut header).await?;
        let digits = &header[4..14];
        if &header[..4] != b"AO1 " || header[14] != b'\n' || !digits.iter().all(u8::is_ascii_digit)
        {
            return Err(Error::other(INVALID));
        }
        let size = digits
            .iter()
            .fold(0u64, |n, b| n * 10 + u64::from(b - b'0'));
        check_size(size, limit)?;
        let mut remaining = size;
        let mut encoded = vec![0; ENCODED];
        let mut decoded = vec![0; RAW];
        let mut sent = Sha256::new();
        while remaining != 0 {
            let count = remaining.min(RAW as u64) as usize;
            let block = &mut encoded[..count.div_ceil(3) * 4];
            source.read_exact(block).await?;
            let n = STANDARD
                .decode_slice(block, &mut decoded)
                .map_err(|_| Error::other(INVALID))?;
            if n != count {
                return Err(Error::other(INVALID));
            }
            self.0.write_all(&decoded[..n]).await?;
            sent.update(&decoded[..n]);
            remaining -= n as u64;
        }
        if source.read(&mut encoded[..1]).await? != 0 {
            return Err(Error::other(INVALID));
        }
        self.0.flush().await?;
        self.0.sync_all().await?;
        self.0.rewind().await?;
        let mut stored = Sha256::new();
        let mut remaining = size;
        while remaining != 0 {
            let n = remaining.min(RAW as u64) as usize;
            self.0.read_exact(&mut decoded[..n]).await?;
            stored.update(&decoded[..n]);
            remaining -= n as u64;
        }
        if self.0.read(&mut decoded[..1]).await? != 0 || sent.finalize() != stored.finalize() {
            return Err(Error::other(INVALID));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
