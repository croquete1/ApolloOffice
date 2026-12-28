use super::{Fixture, Query, Reply, Stage, A, B, LIMIT, LOST_RESPONSE, MARKER};
use crate::github_http::{Api, Error};
use crate::test_support::{protected_directory, TempDirGuard};
use reqwest::Method;
use serde_json::Value;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::Barrier;

struct Peer {
    dir: PathBuf,
    first: bool,
    _cleanup: TempDirGuard,
}

#[derive(Default, Debug)]
struct Report {
    granted: Vec<i64>,
    jobs: Vec<i64>,
}

impl Peer {
    fn new(first: bool) -> Self {
        let (dir, cleanup) = protected_directory();
        std::fs::write(dir.join("fixture"), if first { A } else { B }).unwrap();
        Self {
            dir,
            first,
            _cleanup: cleanup,
        }
    }

    fn stale_copy(&self) -> Self {
        // Only copy a closed, checkpointed test database. It cannot contain
        // a receipt for the subsequent race, even with the same instance ID.
        let copy = Self::new(self.first);
        for side in ["pair.db-wal", "pair.db-journal"] {
            let path = self.dir.join(side);
            assert!(!path.try_exists().unwrap() || path.metadata().unwrap().len() == 0);
        }
        let size = std::fs::copy(self.dir.join("pair.db"), copy.dir.join("pair.db")).unwrap();
        assert!(size > 0);
        copy
    }

    fn command(&self, linux: bool) -> Command {
        let (_, module) = module_path!().split_once("::").unwrap();
        let name = format!(
            "{}::participant",
            module.strip_suffix("::supervisor").unwrap()
        );
        let args = [
            "--exact",
            &name,
            "--nocapture",
            "--ignored",
            "--test-threads=1",
        ];
        #[cfg(windows)]
        if linux {
            assert!(!self.first);
            return self.linux_participant(&args);
        }
        #[cfg(not(windows))]
        assert!(!linux);
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.current_dir(&self.dir)
            .args(args)
            .env_clear()
            .env("APOLLO_PAIR_FIXTURE", "1")
            .env("HOME", &self.dir)
            .env("TMPDIR", &self.dir);
        #[cfg(unix)]
        cmd.env("PATH", "/usr/bin:/bin");
        #[cfg(windows)]
        {
            cmd.env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
                .env("USERPROFILE", &self.dir)
                .env("TEMP", &self.dir)
                .env("TMP", &self.dir);
        }
        cmd
    }

    #[cfg(windows)]
    fn linux_participant(&self, args: &[&str]) -> Command {
        let image = std::env::var("APOLLO_PAIR_LINUX_IMAGE").unwrap();
        let id = image.strip_prefix("sha256:").unwrap();
        assert!(crate::coordination::identifier(id, 64));
        let root = self.dir.to_str().unwrap();
        assert!(!root.contains([',', '"', '\n', '\r']));
        // The only host mount is this participant's private scratch directory.
        // Retain its SQLite file across disposable, networkless containers.
        let volume = format!("type=bind,source={root},target=/state");
        let (client, prefix) = crate::sh::paired_docker_client();
        let mut cmd = Command::new(client);
        cmd.env_clear()
            .env("SystemRoot", std::env::var_os("SystemRoot").unwrap())
            .args(prefix)
            .args([
                "run",
                "--rm",
                "--interactive",
                "--pull=never",
                "--network=none",
                "--read-only",
                "--user=1000:1000",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--memory=1g",
                "--pids-limit=128",
                "--cpus=2",
                "--workdir=/state",
                "--mount",
                &volume,
                "--tmpfs=/tmp:rw,noexec,nosuid,nodev,size=32m",
                "--env=HOME=/state",
                "--env=APOLLO_PAIR_FIXTURE=1",
                "--entrypoint=/opt/apollo-pair-test",
                &image,
            ])
            .args(args);
        cmd
    }

    async fn run(&self, mut fixture: Fixture, stage: Stage, linux: bool) -> Report {
        let mut child = self
            .command(linux)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut started = false;
        let mut completed = None;
        let mut crash = false;
        let mut requests = 0;
        let mut access_checked = false;
        let mut run_verified = false;
        let mut moved = false;
        loop {
            let mut line = String::new();
            if (&mut output)
                .take(LIMIT)
                .read_line(&mut line)
                .await
                .unwrap()
                == 0
            {
                break;
            }
            assert!(line.ends_with('\n'));
            let Some(frame) = line.strip_prefix(MARKER) else {
                continue;
            };
            assert!(completed.is_none() && !crash);
            let request: Query = serde_json::from_str(frame).unwrap();
            let reply = match request {
                Query::Start => {
                    assert!(!started);
                    started = true;
                    Reply::Start {
                        first: self.first,
                        stage,
                    }
                }
                Query::RunVerified => {
                    assert!(started && !run_verified);
                    assert_eq!(stage, Stage::Moved);
                    run_verified = true;
                    Reply::Done
                }
                Query::Http { method, path, data } => {
                    assert!(started);
                    requests += 1;
                    assert!(requests <= 160);
                    let method = Method::from_bytes(method.as_bytes()).unwrap();
                    let mut result = fixture.call(method.clone(), &path, data).await;
                    if run_verified && path.contains("/git/ref/heads/apollo/v1/") {
                        assert_eq!(method, Method::GET);
                        assert!(!moved && result.is_ok());
                        let (_, name) = path.split_once("/git/ref/heads/").unwrap();
                        result = Ok(super::super::reference(name, &"f".repeat(40)));
                        moved = true;
                    }
                    if stage == Stage::Access && path.ends_with("/collaborators") {
                        assert_eq!(method, Method::GET);
                        assert!(!access_checked);
                        access_checked = true;
                        let mut rows = result.unwrap();
                        assert_eq!(rows, super::super::policy::owner_only());
                        if self.first {
                            Reply::Partial(rows)
                        } else {
                            rows.as_array_mut()
                                .unwrap()
                                .push(serde_json::json!({"id":7,"login":"outside"}));
                            Reply::Http {
                                status: 200,
                                payload: rows,
                            }
                        }
                    } else if stage == Stage::LoseResponse
                        && method == Method::POST
                        && path.ends_with("/git/refs")
                    {
                        assert!(result.is_ok());
                        crash = true;
                        Reply::Crash
                    } else {
                        match result {
                            Ok(payload) => Reply::Http {
                                status: if method == Method::POST { 201 } else { 200 },
                                payload,
                            },
                            Err(Error::Missing) => Reply::Http {
                                status: 404,
                                payload: Value::Null,
                            },
                            Err(Error::Conflict) => Reply::Http {
                                status: 422,
                                payload: Value::Null,
                            },
                            Err(error) => panic!("unexpected coordination error: {error:?}"),
                        }
                    }
                }
                Query::Complete { granted, jobs } => {
                    assert!(started);
                    completed = Some(Report { granted, jobs });
                    Reply::Done
                }
            };
            let mut bytes = serde_json::to_vec(&reply).unwrap();
            bytes.push(b'\n');
            assert!(bytes.len() < LIMIT as usize);
            input.write_all(&bytes).await.unwrap();
            input.flush().await.unwrap();
        }
        let status = child.wait().await.unwrap();
        assert_eq!(access_checked, stage == Stage::Access);
        assert_eq!(moved, stage == Stage::Moved);
        assert_eq!(crash, stage == Stage::LoseResponse);
        if crash {
            assert!(completed.is_none());
            assert_eq!(status.code(), Some(LOST_RESPONSE));
            Report::default()
        } else {
            assert!(status.success(), "{stage:?} participant failed: {status}");
            completed.expect("participant did not reach final checks")
        }
    }
}

fn counts(fixture: &Fixture, attempts: usize, applied: usize) {
    let git = fixture.state.lock().unwrap();
    assert_eq!((git.attempted, git.applied), (attempts, applied));
    assert_eq!(git.writes, attempts * 2);
    assert_eq!(git.objects.len(), attempts);
    assert_eq!(git.branches.len(), applied);
}

pub(super) async fn exercise(linux_peer: bool) {
    tokio::time::timeout(std::time::Duration::from_secs(90), scenario(linux_peer))
        .await
        .expect("paired process acceptance did not complete");
}

async fn scenario(linux_peer: bool) {
    let left = Peer::new(true);
    let right = Peer::new(false);
    let mut git = Fixture {
        barrier: Some(Arc::new(Barrier::new(2))),
        ..Default::default()
    };
    let (a, b) = tokio::join!(
        left.run(git.clone(), Stage::Race, false),
        right.run(git.clone(), Stage::Race, linux_peer)
    );
    git.barrier = None;
    assert_eq!(a.jobs, a.granted);
    assert_eq!(b.jobs, b.granted);
    assert!(a.jobs.contains(&42) && b.jobs.contains(&43));
    let mut all = [a.jobs.clone(), b.jobs.clone()].concat();
    all.sort_unstable();
    assert_eq!(all, [41, 42, 43]);
    counts(&git, 4, 3);
    println!("Associated one common failure and two independent failures across two queues");

    let (partial, extra) = tokio::join!(
        left.run(git.clone(), Stage::Access, false),
        right.run(git.clone(), Stage::Access, linux_peer)
    );
    assert!(partial.granted.is_empty() && extra.granted.is_empty());
    assert_eq!(partial.jobs, a.jobs);
    assert_eq!(extra.jobs, b.jobs);
    counts(&git, 4, 3);
    println!("Refused partial HTTPS collaborator list and additional account before any write");

    let stale = left.stale_copy();
    left.run(git.clone(), Stage::LoseResponse, false).await;
    counts(&git, 5, 4);
    let online = right.run(git.clone(), Stage::OtherOnline, linux_peer).await;
    assert_eq!(online.granted, [45]);
    counts(&git, 6, 5);
    let moved = left.run(git.clone(), Stage::Moved, false).await;
    assert!(moved.granted.is_empty());
    assert_eq!(moved.jobs, a.jobs);
    counts(&git, 6, 5);
    let restored = stale.run(git.clone(), Stage::Stale, false).await;
    assert!(restored.granted.is_empty());
    assert_eq!(restored.jobs, a.jobs);
    counts(&git, 6, 5);
    println!("Rejected a different ref after operator read and a stale database before recovery");
    let resumed = left.run(git.clone(), Stage::Recover, false).await;
    assert_eq!(resumed.granted, [44]);
    counts(&git, 6, 5);
    let (again, peer) = tokio::join!(
        left.run(git.clone(), Stage::Replay, false),
        right.run(git.clone(), Stage::Replay, linux_peer)
    );
    assert!(again.granted.is_empty() && peer.granted.is_empty());
    assert_eq!(again.jobs, resumed.jobs);
    assert_eq!(peer.jobs, online.jobs);
    let mut all = [again.jobs, peer.jobs].concat();
    all.sort_unstable();
    assert_eq!(all, [41, 42, 43, 44, 45]);
    counts(&git, 6, 5);
    println!("Recovered after losing a confirmed ref response. Five jobs, five refs, zero replayed writes");
}
