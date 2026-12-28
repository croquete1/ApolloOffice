use std::io::{self, Read};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

pub(super) struct Job {
    control: UnixStream,
    killed: bool,
}

impl Job {
    pub(super) fn spawn(command: &mut Command) -> io::Result<(Self, Child)> {
        let (control, supervisor) = UnixStream::pair()?;
        control.set_read_timeout(Some(super::STOP_BUDGET))?;
        let child = command
            .stdin(Stdio::from(OwnedFd::from(supervisor)))
            .spawn()?;
        Ok((
            Self {
                control,
                killed: false,
            },
            child,
        ))
    }

    pub(super) fn kill_daemon(&mut self) -> io::Result<()> {
        if !self.killed {
            self.control.shutdown(Shutdown::Write)?;
            let mut receipt = [0];
            self.control.read_exact(&mut receipt)?;
            if &receipt != b"K" {
                return Err(io::Error::other(
                    "daemon exited before the requested SIGKILL",
                ));
            }
            self.killed = true;
        }
        Ok(())
    }

    pub(super) fn drain(&self, supervisor: &mut Child, limit: Duration) -> io::Result<()> {
        let started = Instant::now();
        loop {
            if let Some(status) = supervisor.try_wait()? {
                if status.success() && self.killed {
                    return Ok(());
                }
                return Err(io::Error::other(format!(
                    "E2E supervisor exited with {status}"
                )));
            }
            let remaining = limit.saturating_sub(started.elapsed());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "E2E helpers still active",
                ));
            }
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
}

pub(super) fn command(root: &std::path::Path, program: &str) -> Command {
    let mut supervisor = super::fixture_command(root, super::FIXTURE_PYTHON);
    supervisor.args(["-I", "-c", include_str!("linux_job.py"), program]);
    supervisor
}

#[test]
fn fixture_does_not_confirm_a_crash_when_the_daemon_exits_normally() {
    let (root, _cleanup) = super::FixtureRoot::create();
    super::prepare_fixture_environment(&root);
    let (mut job, mut supervisor) =
        Job::spawn(command(&root, super::FIXTURE_PYTHON).args(["-I", "-c", "pass"])).unwrap();
    let failure = job.drain(&mut supervisor, super::STOP_BUDGET).unwrap_err();
    assert_eq!(failure.kind(), io::ErrorKind::Other);
    assert_eq!(supervisor.try_wait().unwrap().unwrap().code(), Some(1));
    assert!(job.kill_daemon().is_err());
    assert!(!job.killed);
}
