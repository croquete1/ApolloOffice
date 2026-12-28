mod actions;
mod ai;
mod app;
mod clock;
mod codex_forecast;
mod codex_usage;
mod coordination;
mod db;
mod drop_recovery;
mod gh;
mod github_http;
mod goog;
#[cfg(any(windows, target_os = "linux"))]
mod host;
mod hunt_health;
mod mcp;
mod metrics;
mod net;
mod ntf;
mod origin;
mod pipe;
mod prov;
mod quality;
mod repository;
mod resources;
mod routing;
mod service_file;
mod session;
mod sh;
mod star;
mod steward;
mod steward_close;
mod steward_merge;
mod steward_repair;
mod sys;
#[cfg(test)]
mod test_support;
mod upd;
mod vault;
mod vpn;
mod web;
#[cfg(windows)]
mod windows_secret;
#[cfg(windows)]
mod windows_storage;
mod wk;

use app::{App, Ax};
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser)]
#[command(
    name = "apollo-office",
    version,
    about = "AI workers that turn GitHub issues into verified bug-fix pull requests"
)]
struct A {
    #[arg(long, default_value_t = 47300)]
    port: u16,
    #[arg(long)]
    data: Option<PathBuf>,
    #[arg(long)]
    quiet: bool,
    #[command(subcommand)]
    c: Option<C>,
}

#[derive(clap::Args)]
struct ReleaseArgs {
    #[arg(long)]
    directory: PathBuf,
    #[arg(long)]
    version: String,
    #[arg(long)]
    source_commit: String,
}

#[derive(clap::Args)]
struct WorkerArgs {
    #[arg(long)]
    image_id: String,
    #[arg(long)]
    file: PathBuf,
}

#[derive(Subcommand)]
enum C {
    #[cfg(windows)]
    #[command(
        about = "Provision a missing machine-local credential for this private installation"
    )]
    ProvisionSecret {
        #[arg(value_enum)]
        kind: windows_secret::Purpose,
        #[arg(
            long,
            help = "Read one value from a trusted pipe instead of the console"
        )]
        stdin: bool,
    },
    #[command(about = "Create a new, empty private directory for service data")]
    InitStorage,
    #[command(about = "Print a one-time login link (10 minutes)")]
    LoginLink,
    #[command(about = "Issue a single-use login code for an authorized VPN device")]
    VpnLogin {
        #[arg(long)]
        peer: std::net::Ipv4Addr,
    },
    #[command(about = "Start ApolloOffice when you log in (on|off)")]
    Autostart { on: String },
    #[command(about = "Short status")]
    Status,
    #[command(about = "Export a verified update recovery pair to a new directory")]
    RecoverUpdate {
        #[arg(long)]
        backup: PathBuf,
        #[arg(long)]
        destination: PathBuf,
        /// SHA-256 recorded when the snapshot was created. Required for format 2.
        #[arg(long)]
        receipt_sha256: Option<String>,
    },
    #[command(about = "Verify the embedded identity of this release build")]
    ReleaseIdentity,
    #[command(about = "Validate both private executables and print their unsigned manifest")]
    ReleaseManifest(ReleaseArgs),
    #[command(
        about = "Verify both private executables with the independently trusted Ed25519 key"
    )]
    VerifyRelease(ReleaseArgs),
    #[command(
        about = "Inspect the pinned private worker and local Docker engine without starting a container"
    )]
    VerifyWorker,
    #[command(about = "Validate an unsigned worker security report before offline signing")]
    WorkerManifest(WorkerArgs),
    #[command(about = "Verify signed worker security evidence without starting Docker")]
    VerifyWorkerApproval(WorkerArgs),
    #[cfg(any(windows, target_os = "linux"))]
    #[command(
        about = "Read local OS inventory without starting the service or authorizing production"
    )]
    InspectHost(host::Checks),
    #[cfg(any(windows, target_os = "linux"))]
    #[command(
        about = "Compare private Windows and Linux observations with signed offline evidence"
    )]
    CompareInstallations(host::pair::Inputs),
    #[command(
        about = "Register this installed executable against a verified private package while stopped"
    )]
    RegisterRelease(ReleaseArgs),
    #[command(hide = true)]
    Mcp { port: u16, token: String },
}

fn prepare_data_dir(dd: &std::path::Path) -> anyhow::Result<()> {
    #[cfg(windows)]
    windows_storage::prepare(dd, false)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dd)?;
        let dir = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(dd)?;
        let meta = dir.metadata()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        anyhow::ensure!(
            meta.uid() == unsafe { libc::geteuid() },
            "data directory is not owned by the service account"
        );
        if meta.mode() & 0o7777 != 0o700 {
            // Never chmod an arbitrary populated directory supplied by mistake.
            let recognized = ["office.db", "office.lock", "office-update.lock"]
                .iter()
                .any(|name| {
                    dd.join(name)
                        .symlink_metadata()
                        .is_ok_and(|m| db::security::check_file(&m).is_ok())
                });
            anyhow::ensure!(
                dd.read_dir()?.next().is_none() || (recognized && meta.mode() & 0o022 == 0),
                "select a private data directory with mode 0700"
            );
            dir.set_permissions(std::fs::Permissions::from_mode(0o700))?;
            anyhow::ensure!(
                dir.metadata()?.mode() & 0o7777 == 0o700,
                "data directory must be private"
            );
        }
    }
    Ok(())
}

// A configured data root may point at a dedicated volume. Resolve it once
// before taking locks. SQLite must still reject symlinks inside that root.
#[cfg(unix)]
fn resolve_data_dir(dd: PathBuf) -> anyhow::Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dd)?;
    let root = dd.canonicalize()?;
    anyhow::ensure!(root.parent().is_some(), "select a dedicated data directory");
    prepare_data_dir(&root)?;
    Ok(root)
}

fn open(dd: &std::path::Path) -> anyhow::Result<db::Db> {
    prepare_data_dir(dd)?;
    db::Db::open(&dd.join("office.db"))
}

// The server owns recovery and all worker lanes for this directory. A port
// lock alone cannot prevent a second instance from recovering live work.
fn lock_data_dir(dd: &std::path::Path) -> anyhow::Result<std::fs::File> {
    lock_named_file(dd, "office.lock")
}

// Independent of the long-lived daemon lock so login-link and status remain
// available during normal operation, but cannot open SQLite during updates.
fn lock_update_transition(dd: &std::path::Path) -> anyhow::Result<std::fs::File> {
    lock_named_file(dd, "office-update.lock")
}

fn lock_named_file(dd: &std::path::Path, name: &str) -> anyhow::Result<std::fs::File> {
    prepare_data_dir(dd)?;
    let mut options = std::fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dd.join(name))?;
    db::security::check_file(&file.metadata()?)?;
    #[cfg(windows)]
    windows_storage::private_file(&file)?;
    let started = std::time::Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                // On Windows the replacement process may start just before
                // its predecessor exits. Wait briefly without stealing a lock.
                if started.elapsed() >= std::time::Duration::from_secs(5) {
                    anyhow::bail!(
                        "Apollo Office data directory is already in use: {}",
                        dd.display()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn url(d: &db::Db, port: u16) -> anyhow::Result<String> {
    Ok(format!(
        "http://127.0.0.1:{port}/auth/link?c={}",
        web::link_new(d)?
    ))
}

fn main() -> anyhow::Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match runtime.block_on(run())? {
        Exit::Done => Ok(()),
        Exit::Install(app, _instance_lock) => {
            // Keep the data-directory lock while stopping every async task and
            // replacing the executable. Never install on a still-running runtime.
            let _transition = lock_update_transition(&app.dd)?;
            install_after_runtime_shutdown(runtime, &app, upd::install)?;
            upd::relaunch(&app.dd, &app.me);
        }
        Exit::RollBack {
            dd,
            me,
            lock: _instance_lock,
        } => {
            // No worker ran in this process; the database handle is closed.
            drop(runtime);
            let _transition = lock_update_transition(&dd)?;
            upd::rollback_in_place(&dd, &me)
                .map_err(|e| anyhow::anyhow!("update rollback failed: {e}"))?;
            upd::relaunch_restored(&me);
        }
    }
}

enum Exit {
    Done,
    Install(Ax, std::fs::File),
    RollBack {
        dd: PathBuf,
        me: PathBuf,
        lock: std::fs::File,
    },
}

// Everything a newly installed executable must prove before any worker,
// scheduler or external effect starts: database opened and migrated, job
// recovery succeeded, listener bound and, for a pending update, the health
// confirmation persisted.
async fn start_checked(
    dd: &std::path::Path,
    me: &std::path::Path,
    port: u16,
    pending: bool,
) -> anyhow::Result<(Ax, tokio::net::TcpListener, Option<vpn::Server>)> {
    upd::boot(dd, me, pending)?;
    let private = std::env::var_os("APOLLO_OFFICE_PRIVATE_INSTALLATION").is_some();
    let worker = sh::private::startup(private, pending)
        .await
        .map_err(anyhow::Error::msg)?;
    let d = open(dd)?;
    upd::hold_recovered_office(dd, &d)?;
    let l = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .map_err(|e| {
            anyhow::anyhow!(
                "Port {port} is taken ({e}). Is ApolloOffice already running? Otherwise pick --port."
            )
        })?;
    // Port zero requests allocation by the OS. Use the actual listener for
    // origin checks, maintenance links and local MCP, including on restart.
    let port = l.local_addr()?.port();
    let mut app = App::new(d, dd.to_path_buf(), port, me.to_path_buf());
    vault::prepare(dd, private)
        .map_err(|_| anyhow::anyhow!("invalid vault configuration or unsafe service key file"))?;
    app.coordinator = coordination::Coordinator::load().await.map_err(|_| {
        anyhow::anyhow!("private installation or coordination credential unavailable")
    })?;
    app.private_image = worker;
    // Local operator policy only. A restored backup cannot open report intake.
    app.inbound_reports = std::env::var("APOLLO_OFFICE_INBOUND_REPORTS").as_deref() == Ok("1");
    app.actions_poll = match std::env::var("APOLLO_OFFICE_ACTIONS_POLL") {
        Err(std::env::VarError::NotPresent) => app.coordinator.is_some(),
        Ok(ref value) if value == "0" && app.coordinator.is_none() => false,
        Ok(ref value) if value == "1" && !app.inbound_reports => true,
        _ => anyhow::bail!("invalid Actions polling setting or inbound reports enabled"),
    };
    let ax: Ax = Arc::new(app);
    let tunnel = vpn::prepare(&ax).await?;
    coordination::Coordinator::bind(&ax.db, ax.coordinator.as_ref()).map_err(|_| {
        anyhow::anyhow!("could not confirm private installation and session policy")
    })?;
    ax.db.try_ks("port", &serde_json::json!(port))?;
    repository::secure_start(&ax.db)?;
    pipe::recover(&ax)
        .map_err(|e| anyhow::anyhow!("job recovery failed; workers not started: {e}"))?;
    if pending {
        upd::confirm_install(&ax)
            .map_err(|e| anyhow::anyhow!("update health confirmation failed: {e}"))?;
        eprintln!("update {} confirmed healthy", app::V);
    }
    Ok((ax, l, tunnel))
}

fn install_after_runtime_shutdown(
    runtime: tokio::runtime::Runtime,
    app: &Ax,
    install: impl FnOnce(&Ax) -> std::io::Result<()>,
) -> anyhow::Result<()> {
    drop(runtime);
    if !app.drain.load(std::sync::atomic::Ordering::SeqCst)
        || app.restart.lock().unwrap().is_none()
        || Arc::strong_count(app) != 1
        || Arc::strong_count(&app.db.0) != 1
        || !upd::idle(app)
    {
        anyhow::bail!("update refused: office did not reach exclusive quiescence");
    }
    install(app).map_err(|e| anyhow::anyhow!("update failed: {e}"))
}

async fn run() -> anyhow::Result<Exit> {
    let a = A::parse();
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(C::InspectHost(checks)) = a.c {
        let report = host::inspect(checks, a.data).await?;
        println!("{report}");
        return Ok(Exit::Done);
    }
    #[cfg(any(windows, target_os = "linux"))]
    if let Some(C::CompareInstallations(inputs)) = a.c {
        let report = host::pair::compare(inputs)?;
        println!("{report}");
        return Ok(Exit::Done);
    }
    if let Some(C::WorkerManifest(args) | C::VerifyWorkerApproval(args)) = &a.c {
        let body = sh::private::approval::report(
            &args.file,
            &args.image_id,
            matches!(a.c, Some(C::VerifyWorkerApproval(_))),
        )
        .map_err(anyhow::Error::msg)?;
        std::io::Write::write_all(&mut std::io::stdout(), body.as_bytes())?;
        return Ok(Exit::Done);
    }
    if matches!(a.c, Some(C::VerifyWorker)) {
        let image = sh::private::Image::configured(true)
            .map_err(anyhow::Error::msg)?
            .ok_or_else(|| anyhow::anyhow!("APOLLO_OFFICE_WORKER_IMAGE_ID is required"))?;
        let report = sh::private::verify_image(&image)
            .await
            .map_err(anyhow::Error::msg)?;
        println!("{report}");
        return Ok(Exit::Done);
    }
    if let Some(C::Mcp { port, token }) = &a.c {
        mcp::bridge(*port, token.clone()).await;
        return Ok(Exit::Done);
    }
    let release = match &a.c {
        Some(C::ReleaseIdentity) => Some(upd::release_identity()),
        Some(C::ReleaseManifest(args) | C::VerifyRelease(args)) => Some(upd::release_manifest(
            &args.directory,
            &args.version,
            &args.source_commit,
            matches!(a.c, Some(C::VerifyRelease(_))),
        )),
        _ => None,
    };
    if let Some(result) = release {
        let value = result.map_err(anyhow::Error::msg)?;
        println!("{value}");
        return Ok(Exit::Done);
    }
    let dd = app::ddir(a.data.clone());
    if matches!(a.c, Some(C::InitStorage)) {
        #[cfg(windows)]
        windows_storage::prepare(&std::path::absolute(&dd)?, true)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&dd)?;
            prepare_data_dir(&dd)?;
        }
        println!("Private directory created");
        return Ok(Exit::Done);
    }
    #[cfg(windows)]
    let dd = std::path::absolute(&dd)?;
    #[cfg(unix)]
    let dd = if matches!(a.c, Some(C::RecoverUpdate { .. } | C::Autostart { .. })) {
        dd
    } else {
        resolve_data_dir(dd)?
    };
    let me = std::env::current_exe()?;
    match a.c {
        #[cfg(windows)]
        Some(C::ProvisionSecret { kind, stdin }) => {
            let _instance = lock_data_dir(&dd)?;
            let _transition = lock_update_transition(&dd)?;
            upd::ensure_no_pending_install(&dd)?;
            let instance = std::env::var("APOLLO_OFFICE_PRIVATE_INSTALLATION")
                .ok()
                .filter(|id| coordination::identifier(id, 32))
                .ok_or_else(|| anyhow::anyhow!("valid private installation required"))?;
            upd::boot(&dd, &me, false)?;
            let db = open(&dd)?;
            coordination::check_provisioning(&db, &instance)
                .map_err(|_| anyhow::anyhow!("private installation identity unavailable"))?;
            windows_secret::provision(kind, &instance, stdin, &db)?;
            println!("Machine-local credential confirmed");
            return Ok(Exit::Done);
        }
        Some(C::RegisterRelease(args)) => {
            let _instance = lock_data_dir(&dd)?;
            let _transition = lock_update_transition(&dd)?;
            upd::ensure_no_pending_install(&dd)?;
            upd::register(
                &dd,
                &me,
                &args.directory,
                &args.version,
                &args.source_commit,
            )?;
            println!("Registered signed release {}", app::V);
            return Ok(Exit::Done);
        }
        Some(C::VpnLogin { peer }) => {
            let _transition = lock_update_transition(&dd)?;
            upd::ensure_no_pending_install(&dd)?;
            upd::boot(&dd, &me, false)?;
            let (endpoint, code) = vpn::login(&open(&dd)?, peer)?;
            println!(
                "Open https://{endpoint}/auth/vpn from {peer}\nOne-time code (5 minutes)\n{code}"
            );
            return Ok(Exit::Done);
        }
        Some(C::LoginLink) => {
            let _transition = lock_update_transition(&dd)?;
            upd::ensure_no_pending_install(&dd)?;
            upd::boot(&dd, &me, false)?;
            let d = open(&dd)?;
            let p = match d.try_kg_strict("port")? {
                Some(saved) => saved.as_u64().and_then(|n| u16::try_from(n).ok()),
                None => Some(a.port),
            }
            .filter(|&p| p != 0)
            .ok_or_else(|| anyhow::anyhow!("local office port unavailable"))?;
            println!("One-time login link (valid 10 minutes):\n{}", url(&d, p)?);
            return Ok(Exit::Done);
        }
        Some(C::Autostart { on }) => {
            println!(
                "{}",
                sys::autostart(on == "on", &me, &dd, a.port).map_err(anyhow::Error::msg)?
            );
            return Ok(Exit::Done);
        }
        Some(C::RecoverUpdate {
            backup,
            destination,
            receipt_sha256,
        }) => {
            upd::export_recovery(&backup, &destination, receipt_sha256.as_deref())?;
            println!("Recovery pair exported to {}", destination.display());
            return Ok(Exit::Done);
        }
        Some(C::Status) => {
            let _transition = lock_update_transition(&dd)?;
            upd::ensure_no_pending_install(&dd)?;
            upd::boot(&dd, &me, false)?;
            let d = open(&dd)?;
            println!("ApolloOffice {}  Data: {}", app::V, dd.display());
            if let Some((name, sha)) = upd::confirmed_recovery(&d.kg("upd_confirmed")) {
                println!("Last confirmed recovery: {name}  Receipt SHA-256: {sha}");
            }
            println!(
                "Repos: {}  Machines: {}",
                d.n("select count(*) from rp", pa![]),
                d.n("select count(*) from hs", pa![])
            );
            println!("Jobs: {} in triage, {} queued, {} running, {} waiting for approval", d.n("select count(*) from jobs where st='vet'", pa![]), d.n("select count(*) from jobs where st='ready'", pa![]), d.n("select count(*) from jobs where st in ('repro','fix','ci','review','gate','submit','hunt')", pa![]), d.n("select count(*) from jobs where st='approve'", pa![]));
            println!(
                "PRs: {} open, {} merged",
                d.n("select count(*) from prs where st='open'", pa![]),
                d.n("select count(*) from prs where st='merged'", pa![])
            );
            return Ok(Exit::Done);
        }
        _ => {}
    }
    // Keep the same file handle alive until process exit/reexec. Never
    // remove the lock file: another process may already have opened it.
    let _instance_lock = lock_data_dir(&dd)?;
    let transition = lock_update_transition(&dd)?;
    let pending = match upd::begin_startup(&dd, &me)? {
        upd::StartupUpdate::Normal => false,
        upd::StartupUpdate::Pending => true,
        upd::StartupUpdate::RollBack => {
            eprintln!("previous start of the installed update was not confirmed healthy");
            return Ok(Exit::RollBack {
                dd,
                me,
                lock: _instance_lock,
            });
        }
    };
    let (ax, l, tunnel) = match start_checked(&dd, &me, a.port, pending).await {
        Ok(started) => started,
        Err(e) if pending => {
            eprintln!("{e}; rolling back the update in place");
            return Ok(Exit::RollBack {
                dd,
                me,
                lock: _instance_lock,
            });
        }
        Err(e) if e.to_string().starts_with("Port ") => {
            eprintln!("{e}");
            std::process::exit(1);
        }
        Err(e) => return Err(e),
    };
    drop(transition);
    if let Some(server) = tunnel {
        tokio::spawn(server.serve(ax.clone()));
    }
    tokio::spawn(net::watch(ax.clone()));
    tokio::spawn(pipe::lanes(ax.clone()));
    tokio::spawn(pipe::guard(ax.clone()));
    tokio::spawn(wk::scout(ax.clone()));
    if ax.actions_poll {
        tokio::spawn(actions::poll(ax.clone()));
    }
    tokio::spawn(wk::vet(ax.clone()));
    tokio::spawn(wk::watch(ax.clone()));
    tokio::spawn(steward::run(ax.clone()));
    tokio::spawn(steward::run_open_reviews(ax.clone()));
    tokio::spawn(codex_usage::watch(ax.clone()));
    if !a.quiet && ax.coordinator.is_some() {
        println!(
            "Private office started. Use login-link locally or vpn-login for a configured peer."
        );
    } else if !a.quiet {
        println!(
            "\n  ApolloOffice {}\n\n  Open {}\n\n  Data: {}\n  Stop with Ctrl+C\n",
            app::V,
            url(&ax.db, ax.port).unwrap_or_else(|e| {
                format!("login link unavailable ({e}); retry with apollo-office login-link")
            }),
            dd.display()
        );
    }
    upd::spawn(ax.clone());
    if ax.coordinator.is_none() {
        star::spawn(ax.clone());
    }
    let r = axum::Router::new().fallback(web::h).with_state(ax.clone());
    let q = ax.clone();
    let q2 = ax.clone();
    let sv = axum::serve(l, r).with_graceful_shutdown(async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = q.quit.notified() => {}
        }
    });
    tokio::select! {
        r = sv => r?,
        _ = async move {
            q2.quit.notified().await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        } => {}
    }
    let restart = ax.restart.lock().unwrap().is_some();
    Ok(if restart {
        Exit::Install(ax, _instance_lock)
    } else {
        Exit::Done
    })
}

#[cfg(test)]
mod update_shutdown_tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[cfg(unix)]
    #[test]
    fn configured_volume_is_resolved_once_and_files_cannot_redirect() {
        use std::{
            fs,
            os::unix::fs::{symlink, MetadataExt},
        };
        let root =
            std::env::temp_dir().join(format!("apollo-data-{:032x}", rand::random::<u128>()));
        fs::create_dir(&root).unwrap();
        let _cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let mounted = root.join("volume");
        let data = root.join("data");
        let unrelated = root.join("unrelated");
        fs::create_dir(&unrelated).unwrap();
        fs::write(unrelated.join("existing"), b"preserve").unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&unrelated, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(resolve_data_dir(unrelated.clone()).is_err());
        assert_eq!(unrelated.metadata().unwrap().mode() & 0o7777, 0o755);
        fs::create_dir(&mounted).unwrap();
        symlink(&mounted, &data).unwrap();
        let dd = resolve_data_dir(data.clone()).unwrap();
        assert_eq!(dd, mounted.canonicalize().unwrap());
        assert_eq!(dd.metadata().unwrap().mode() & 0o7777, 0o700);
        fs::remove_file(&data).unwrap();
        symlink(&root, &data).unwrap();
        let lock = lock_data_dir(&dd).unwrap();
        let db = open(&dd).unwrap();
        assert!(!root.join("office.db").exists());
        drop(db);
        drop(lock);
        let real = dd.join("saved");
        fs::rename(dd.join("office.db"), &real).unwrap();
        let before = fs::read(&real).unwrap();
        symlink(&real, dd.join("office.db")).unwrap();
        assert!(open(&dd).is_err());
        fs::remove_file(dd.join("office.db")).unwrap();
        fs::hard_link(&real, dd.join("office.db")).unwrap();
        assert!(open(&dd).is_err());
        fs::remove_file(dd.join("office.lock")).unwrap();
        symlink(&real, dd.join("office.lock")).unwrap();
        assert!(lock_data_dir(&dd).is_err());
        assert_eq!(fs::read(&real).unwrap(), before);
    }

    #[test]
    fn update_transition_lock_is_independent_of_daemon_lock() {
        let root = std::env::temp_dir().join(format!(
            "apollo-update-cli-{}",
            hex::encode(rand::random::<[u8; 16]>())
        ));
        let _cleanup = crate::test_support::TempDirGuard::new(root.clone());
        let daemon = lock_data_dir(&root).unwrap();
        let transition = lock_update_transition(&root).unwrap();
        let other = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(root.join("office-update.lock"))
            .unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        drop(transition);
        assert!(other.try_lock().is_ok());
        drop(other);
        drop(daemon);
    }

    #[test]
    fn installation_runs_only_after_runtime_tasks_release_the_database() {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let app = Arc::new(App::new(
            db::Db::mem(),
            std::env::temp_dir(),
            1,
            "fixture".into(),
        ));
        app.drain.store(true, Ordering::SeqCst);
        *app.restart.lock().unwrap() = Some(upd::InstallRequest::fixture(true));
        let worker = app.clone();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        runtime.spawn(async move {
            entered_tx.send(()).unwrap();
            std::future::pending::<()>().await;
            drop(worker);
        });
        entered_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap();
        assert!(Arc::strong_count(&app) > 1);
        let installed = std::cell::Cell::new(false);
        install_after_runtime_shutdown(runtime, &app, |_| {
            installed.set(true);
            Ok(())
        })
        .unwrap();
        assert!(installed.get());
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let retained_db = app.db.clone();
        assert!(install_after_runtime_shutdown(runtime, &app, |_| {
            panic!("installation must not run with a retained database writer")
        })
        .is_err());
        drop(retained_db);
    }
}
