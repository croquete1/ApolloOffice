//! Per-invocation CLI files. The bearer never appears in a path or argument.
//! No tools are authorized until the caller has reserved its provider attempt.
use crate::app::{Ax, Rn, R, X};
use crate::service_file::{directory, Temporary};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

fn failure(_: std::io::Error) -> X {
    X::Defer("Private CLI storage unavailable".into())
}

pub(super) struct Scratch(PathBuf);
impl Scratch {
    pub(super) fn create(a: &Ax, prefix: &str) -> R<Self> {
        let root = a.dd.join("run");
        directory(&root, false).map_err(failure)?;
        let dir = root.join(format!(
            "{prefix}-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        directory(&dir, true).map_err(failure)?;
        Ok(Self(dir))
    }
    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn write(&self, file: &str, content: &str) -> R<Temporary> {
        Temporary::write(&self.0.join(file), content).map_err(failure)
    }

    pub(super) fn empty(&self) -> R<PathBuf> {
        let cwd = self.0.join("empty");
        directory(&cwd, true).map_err(failure)?;
        Ok(cwd)
    }

    pub(super) fn prepare(&self, rn: Option<&Rn>) -> R<Option<Session>> {
        let Some(rn) = rn else { return Ok(None) };
        let token = Zeroizing::new(hex::encode(rand::random::<[u8; 32]>()));
        let _file = self.write("office.tok", &token)?;
        let id = crate::mcp::session_id(&token)
            .ok_or_else(|| X::E("Invalid session identity".into()))?;
        Ok(Some(Session {
            rn: rn.clone(),
            id,
            _file,
            argument: format!("@{}", self.0.join("office.tok").display()),
        }))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_dir_all(&self.0) {
            if e.kind() != std::io::ErrorKind::NotFound {
                eprintln!("private CLI directory cleanup failed: {e}")
            }
        }
    }
}

pub(super) struct Session {
    rn: Rn,
    id: String,
    _file: Temporary,
    pub(super) argument: String,
}

pub(super) struct Active<'a>(&'a Ax, &'a str);
impl Session {
    pub(super) fn activate<'a>(&'a self, a: &'a Ax) -> Active<'a> {
        a.runs
            .lock()
            .unwrap()
            .insert(self.id.clone(), self.rn.clone());
        Active(a, self.id.as_str())
    }
}
impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.runs.lock().unwrap().remove(self.1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        extract::State,
        http::{Request, StatusCode},
    };
    use std::fs;

    fn fixture() -> (Ax, crate::test_support::TempDirGuard) {
        let dir = std::env::temp_dir().join(format!("ao-mcp-{:032x}", rand::random::<u128>()));
        crate::prepare_data_dir(&dir).unwrap();
        let guard = crate::test_support::TempDirGuard::new(dir.clone());
        let app = crate::app::App::new(crate::db::Db::mem(), dir, 12345, "office".into());
        (std::sync::Arc::new(app), guard)
    }

    async fn ping(
        a: &Ax,
        token: &str,
        header: Option<(&str, &str)>,
        body: &'static str,
    ) -> StatusCode {
        let mut builder = Request::post("/int/mcp")
            .header("host", "127.0.0.1:12345")
            .header("content-type", "application/json")
            .header("x-run", token);
        if let Some((name, value)) = header {
            builder = builder.header(name, value)
        }
        crate::web::h(State(a.clone()), builder.body(Body::from(body)).unwrap())
            .await
            .status()
    }

    #[tokio::test]
    async fn controller_admits_only_a_live_session_and_revokes_it_on_cancel() {
        let (a, _guard) = fixture();
        const PING: &str = r#"{"jsonrpc":"2.0","id":9,"method":"ping"}"#;
        let (prepared, path) = tokio::sync::oneshot::channel();
        let (start, reserved) = tokio::sync::oneshot::channel();
        let (invoked, active) = tokio::sync::oneshot::channel();
        let office = a.clone();
        let task = tokio::spawn(async move {
            let scratch = Scratch::create(&office, "cx").unwrap();
            let session = scratch.prepare(Some(&Rn::default())).unwrap().unwrap();
            prepared.send(session.argument.clone()).unwrap();
            reserved.await.unwrap();
            let _live = session.activate(&office);
            invoked.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let file = PathBuf::from(path.await.unwrap().strip_prefix('@').unwrap());
        let token = crate::service_file::private_text(&file, 64, 64).unwrap();
        assert!(!file.to_string_lossy().contains(&token));
        assert_eq!(ping(&a, &token, None, PING).await, StatusCode::UNAUTHORIZED);
        start.send(()).unwrap();
        active.await.unwrap();
        assert!(!a.runs.lock().unwrap().contains_key(&token));
        assert_eq!(
            ping(&a, &token, Some(("x-run", &token)), PING).await,
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            ping(&a, &token, Some(("origin", "http://localhost:12345")), PING).await,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            ping(
                &a,
                &token,
                None,
                r#"{"jsonrpc":"2.0","id":9,"method":"ping","method":"ping"}"#
            )
            .await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(ping(&a, &token, None, PING).await, StatusCode::OK);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(ping(&a, &token, None, PING).await, StatusCode::UNAUTHORIZED);
        assert!(!file.parent().unwrap().exists());
        assert!(a.runs.lock().unwrap().is_empty());
    }

    #[test]
    fn refusing_a_preexisting_file_never_overwrites_or_authorizes() {
        let (a, _guard) = fixture();
        let scratch = Scratch::create(&a, "cc").unwrap();
        let path = scratch.path().join("office.tok");
        fs::write(&path, b"sentinel").unwrap();
        assert!(scratch.prepare(Some(&Rn::default())).is_err());
        assert_eq!(fs::read(path).unwrap(), b"sentinel");
        assert!(a.runs.lock().unwrap().is_empty());
    }
}
