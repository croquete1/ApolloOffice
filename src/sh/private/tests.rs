use super::*;
use crate::{
    app::Ax, coordination::tests::two_installations, pa, pipe::persist_worker_checkpoint, sh,
};
use std::sync::Arc;

pub(crate) fn configure(a: &mut Ax, id: &str, image: Option<Image>) {
    let pin = image.unwrap_or_else(|| Image::parse(format!("sha256:{}", "a".repeat(64))).unwrap());
    Arc::get_mut(a).unwrap().private_image = Some(approval::tests::fixture(pin));
    a.db.run(
        "insert into hs(id,ssh,dk,on_,cpu,ln,ci,t0) values(?,'',1,1,1,1,1,1)",
        pa![id.to_string()],
    );
    a.db.try_ks(&format!("cpu:{id}"), &json!(1)).unwrap();
}

fn new_job(a: &Ax, grant: &Grant) -> Job {
    let id = a.db.jnew(
        &grant.full,
        1,
        "fix",
        "test",
        "",
        "ready",
        "",
        json!({"h":"local"}),
        None,
        0.0,
    );
    a.db.jg(id).unwrap()
}

fn claimed(a: &Ax, grant: &Grant) -> Job {
    let mut j = new_job(a, grant);
    let mut data = j.d.clone();
    data["private_worker"] = json!(reserve(a, &j, grant).unwrap());
    persist_worker_checkpoint(a, &mut j, data, None).unwrap();
    verify_job(a, &j).unwrap();
    j
}

#[test]
fn docker_info_requires_native_capacity_and_unambiguous_kernel_controls() {
    let gib: i64 = 1024 * 1024 * 1024;
    let mut valid = json!([
        "linux",
        "x86_64",
        1,
        7 * gib,
        "2",
        ["name=seccomp,profile=builtin", "name=cgroupns"],
        "6.18.58.1-microsoft-standard-WSL2",
        "29.10.2"
    ]);
    for (name, expected) in [
        ("amd64", "amd64"),
        ("x86_64", "amd64"),
        ("arm64", "arm64"),
        ("aarch64", "arm64"),
    ] {
        valid[1] = json!(name);
        let info = engine::host_info(&valid.to_string()).unwrap();
        assert_eq!(info.architecture, expected);
        assert_eq!((info.cpus, info.memory), (1, 7 * gib));
    }
    for (position, wrong) in [
        (0, json!("windows")),
        (1, json!("i386")),
        (2, json!("1")),
        (2, json!(0)),
        (2, json!(4097)),
        (3, json!(7 * gib - 1)),
        (3, json!(true)),
        (4, json!(2)),
        (4, json!("1")),
        (5, json!([])),
        (5, json!(["name=seccomp,profile=unconfined"])),
        (
            5,
            json!([
                "name=seccomp,profile=builtin",
                "name=seccomp,profile=unconfined"
            ]),
        ),
        (6, json!("")),
        (6, json!("kernel")),
        (6, json!("6.12.0\ninjected")),
        (7, json!("1".repeat(129))),
        (7, Value::Null),
    ] {
        let mut bad = valid.clone();
        bad[position] = wrong;
        assert!(engine::host_info(&bad.to_string()).is_err(), "{bad}");
    }
    valid.as_array_mut().unwrap().push(json!("extra"));
    assert!(engine::host_info(&valid.to_string()).is_err());
}

#[test]
fn pin_requires_exact_content_id() {
    let pin = format!("sha256:{}", "d".repeat(64));
    assert!(Image::parse(pin.clone()).is_ok());
    for candidate in [
        "latest",
        "example:latest",
        "sha256:0123",
        &"d".repeat(64),
        &format!("sha256:{}", "0".repeat(64)),
        &pin.to_uppercase(),
        &format!("a@{pin}"),
        &format!("{pin}\n"),
    ] {
        assert!(Image::parse(candidate.into()).is_err());
    }
}

#[test]
fn worker_reservation_requires_an_unchanged_host_and_approval_through_commit() {
    let ((mut a, g), _) = two_installations();
    configure(&mut a, "local", None);
    let mut j = new_job(&a, &g);
    let mut data = j.d.clone();
    data["private_worker"] = json!(reserve(&a, &j, &g).unwrap());
    for change in [
        "update hs set dk=0",
        "update hs set ssh='other'",
        "update hs set on_=0",
        "update rp set ci='replacement'",
        "update kv set v='2' where k='cpu:local'",
        "insert into kv(k,v) values('kill:'||NEW.id,'true')",
    ] {
        a.db.0
            .lock()
            .unwrap()
            .execute_batch(&format!(
                "create trigger during_reservation after update of d on jobs begin {change}; end;"
            ))
            .unwrap();
        assert!(
            persist_worker_checkpoint(&a, &mut j, data.clone(), None).is_err(),
            "{change}"
        );
        assert_eq!(a.db.jg(j.id).unwrap().d, json!({"h":"local"}));
        a.db.0
            .lock()
            .unwrap()
            .execute_batch("drop trigger during_reservation")
            .unwrap();
    }
    persist_worker_checkpoint(&a, &mut j, data.clone(), None).unwrap();
    verify_job(&a, &j).unwrap();
    data["private_worker"] = json!("0".repeat(64));
    assert!(persist_worker_checkpoint(&a, &mut j, data, None).is_err());
    a.db.try_ks(&format!("kill:{}", j.id), &json!(true))
        .unwrap();
    assert!(verify_job(&a, &j).is_err());
    a.db.try_ks(&format!("kill:{}", j.id), &json!(false))
        .unwrap();
    verify_job(&a, &j).unwrap();
    a.db.run("update rp set ci='changed'", pa![]);
    assert!(verify_job(&a, &j).is_err());
    assert!(reserve(&a, &j, &g).is_err());
    assert_ne!(
        j.s("private_worker"),
        reserve(&a, &j, &Grant::read(&a.db, &g.full, None).unwrap()).unwrap()
    );
}

#[tokio::test]
async fn worker_approval_revocation_stops_current_and_future_jobs_before_docker() {
    let ((mut a, g), _) = two_installations();
    configure(&mut a, "local", None);
    let j = claimed(&a, &g);
    let h = sh::try_ho(&a, "local").unwrap().unwrap();
    let plan = Plan::new(&a, &h, &g.full, Some(j.id)).unwrap();
    assert!(eligible(&a, &h));
    plan.current(&a, &h).unwrap();
    a.private_image.as_ref().unwrap().revoke_fixture();
    assert!(!eligible(&a, &h));
    assert!(plan.current(&a, &h).is_err());
    assert!(reserve(&a, &j, &g).is_err());
    assert!(verify_job(&a, &j).is_err());
    assert_eq!(
        target(&a, &h, Request::job(&j)).await,
        Err(approval::REFUSED.into())
    );
    assert_eq!(check_host(&a, &h).await, Err(approval::REFUSED.into()));
    assert_eq!(a.db.jg(j.id).unwrap().d, j.d);
}

#[tokio::test]
async fn stale_job_or_model_session_is_rejected_before_launch() {
    let ((mut a, g), _) = two_installations();
    configure(&mut a, "local", None);
    let j = claimed(&a, &g);
    let h = sh::try_ho(&a, "local").unwrap().unwrap();
    let mut session = crate::app::Rn {
        repo: j.repo.clone(),
        worker: Some((j.id, j.s("private_worker"))),
        h: j.h(),
        dir: WORK.into(),
        w: String::new(),
        md: String::new(),
        staged: false,
    };
    let grant = Plan::new(&a, &h, &g.full, Some(j.id)).unwrap();
    grant.current(&a, &h).unwrap();
    let mut alternate = h.clone();
    alternate.ssh = "other".into();
    assert!(!eligible(&a, &alternate));
    assert!(target(&a, &alternate, Request::job(&j)).await.is_err());
    session.worker = None;
    assert_eq!(target(&a, &h, (&session).into()).await, Err(REFUSED.into()));
    session.worker = Some((j.id, j.s("private_worker")));
    Arc::get_mut(&mut a).unwrap().private_image = Some(approval::tests::fixture(
        Image::parse(format!("sha256:{}", "b".repeat(64))).unwrap(),
    ));
    assert!(grant.current(&a, &h).is_err());
    assert_eq!(target(&a, &h, (&session).into()).await, Err(REFUSED.into()));
    assert_eq!(target(&a, &h, Request::job(&j)).await, Err(REFUSED.into()));
}

#[test]
fn named_volume_must_be_local_exclusive_and_carry_the_expected_receipt() {
    let ((mut a, g), _) = two_installations();
    configure(&mut a, "local", None);
    let h = sh::try_ho(&a, "local").unwrap().unwrap();
    let plan = Plan::new(&a, &h, &g.full, None).unwrap();
    let v = json!({"Name":plan.volume,"Driver":"local","Scope":"local","Options":null,"Labels":{(SCOPE):plan.scope}});
    inspect::volume(&v, &plan).unwrap();
    for (field, wrong) in [
        ("Name", json!("another")),
        ("Driver", json!("sshfs")),
        ("Scope", json!("global")),
        ("Labels", json!({})),
        ("Options", json!({"device":"/","type":"none","o":"bind"})),
    ] {
        let mut bad = v.clone();
        bad[field] = wrong;
        assert!(inspect::volume(&bad, &plan).is_err(), "{field}");
    }
}

async fn actual_pin() -> Image {
    assert_eq!(
        std::env::var("APOLLO_OFFICE_REAL_DOCKER").as_deref(),
        Ok("1")
    );
    let name = sh::ct();
    assert!(name.starts_with("apollo-ci-"));
    let raw = if let Ok(id) = std::env::var("APOLLO_OFFICE_PRIVATE_WORKER_TEST_IMAGE") {
        assert!(std::env::var_os("APOLLO_OFFICE_CI_DOCKER_PREFLIGHT").is_none());
        id
    } else {
        assert_eq!(
            std::env::var("APOLLO_OFFICE_CI_DOCKER_PREFLIGHT").as_deref(),
            Ok(name.as_str())
        );
        engine::docker(&["image", "inspect", "--format", "{{.Id}}", &sh::im()])
            .await
            .unwrap()
    };
    let mut pin = Image::parse(raw).unwrap();
    pin.1 = Some(engine::observed(&pin).await.unwrap().1);
    pin
}

async fn execute(a: &Ax, j: &Job, script: &str) -> String {
    let out = sh::hx_repo(a, &j.h(), Request::job(j), script, 120).await;
    assert_eq!(out.c, 0, "{}", out.all());
    out.o.trim().to_owned()
}

async fn inspect_mutations(plan: &Plan) -> String {
    let mut image = engine::object("image", &plan.image.0).await.unwrap();
    let report = verify_image(&plan.image).await.unwrap();
    let arch = report["architecture"].as_str().unwrap();
    assert_eq!(report["image_id"], plan.image.0);
    inspect::image(&image, &plan.image, arch).unwrap();
    let other = if arch == "amd64" { "arm64" } else { "amd64" };
    assert!(inspect::image(&image, &plan.image, other).is_err());
    for (field, wrong) in [
        ("/Config/User", json!("0")),
        ("/Config/WorkingDir", json!("/root")),
        ("/Config/Cmd", json!(["/bin/bash"])),
        ("/RootFS/Layers", json!([])),
        ("/RootFS/Layers", json!(["sha256:wrong"])),
        (
            "/RootFS/Layers",
            json!([format!("sha256:{}", "f".repeat(64))]),
        ),
        (
            "/RootFS/Layers",
            json!([image["RootFS"]["Layers"][0], image["RootFS"]["Layers"][0]]),
        ),
    ] {
        let mut changed = image.clone();
        *changed.pointer_mut(field).unwrap() = wrong;
        assert!(
            inspect::image(&changed, &plan.image, arch).is_err(),
            "{field}"
        );
    }
    image["Config"]["Labels"]
        .as_object_mut()
        .unwrap()
        .remove("io.apollo-office.worker-tools")
        .unwrap();
    assert!(inspect::image(&image, &plan.image, arch).is_err());
    let id = engine::lookup(plan).await.unwrap().unwrap();
    let data = engine::object("container", &id).await.unwrap();
    assert_eq!(
        inspect::container(&data, plan, &id),
        Ok(inspect::State::Running)
    );
    for (field, wrong) in [
        ("/Id", json!("a".repeat(64))),
        ("/Config/Image", json!("latest")),
        (
            "/Config/Labels/io.apollo-office.worker-tools",
            json!("stale"),
        ),
        ("/Config/User", json!("0")),
        ("/HostConfig/Privileged", json!(true)),
        ("/HostConfig/CapAdd", json!(["SYS_ADMIN"])),
        ("/HostConfig/SecurityOpt", json!([])),
        ("/HostConfig/ReadonlyRootfs", json!(false)),
        ("/HostConfig/PidMode", json!("host")),
        ("/HostConfig/NetworkMode", json!("bridge")),
        ("/HostConfig/PortBindings", json!({"443/tcp":[]})),
        ("/HostConfig/Memory", json!(0)),
        ("/HostConfig/OomKillDisable", json!(true)),
        ("/HostConfig/MemorySwap", json!(-1)),
        ("/HostConfig/PidsLimit", json!(0)),
        ("/HostConfig/NanoCpus", json!(0)),
        ("/HostConfig/Binds", json!(["/:/mnt"])),
        ("/HostConfig/Tmpfs", json!({"/tmp":"rw,exec"})),
        ("/HostConfig/MaskedPaths", json!([])),
        ("/Config/Entrypoint", json!(["/bin/sh"])),
        ("/Config/Volumes", json!({"/extra":{}})),
        ("/Config/Env/0", json!("HTTPS_PROXY=invalid")),
        ("/Mounts/0/Name", json!("stale")),
        (
            "/NetworkSettings/Networks/none/IPAddress",
            json!("192.0.2.1"),
        ),
        ("/State/Paused", json!(true)),
    ] {
        let mut bad = data.clone();
        let (parent, key) = field.rsplit_once('/').unwrap();
        let target = bad.pointer_mut(parent).unwrap();
        if let Ok(index) = key.parse::<usize>() {
            target[index] = wrong;
        } else {
            target[key] = wrong;
        }
        assert!(
            inspect::container(&bad, plan, &id).is_err(),
            "accepted {field}"
        );
    }
    id
}

async fn clean_probe(plan: &Plan) {
    if let Some(id) = engine::lookup(plan).await.unwrap() {
        let data = engine::object("container", &id).await.unwrap();
        assert_eq!(data["Id"], id);
        assert_eq!(data["Config"]["Labels"][SCOPE], plan.scope);
        assert_eq!(data["Name"], format!("/{}", plan.name));
        assert_eq!(engine::docker(&["rm", "-f", &id]).await.unwrap(), id);
    }
    if !engine::docker(&[
        "volume",
        "ls",
        "-q",
        "--filter",
        &format!("name=^{}$", plan.volume),
    ])
    .await
    .unwrap()
    .is_empty()
    {
        let v = engine::object("volume", &plan.volume).await.unwrap();
        inspect::volume(&v, plan).unwrap();
        assert_eq!(
            engine::docker(&["volume", "rm", &plan.volume])
                .await
                .unwrap(),
            plan.volume
        );
    }
    assert!(engine::lookup(plan).await.unwrap().is_none());
}

async fn file_operations(a: &Ax, j: &Job) {
    use crate::mcp::call;
    let session = crate::app::Rn {
        repo: j.repo.clone(),
        worker: Some((j.id, j.s("private_worker"))),
        h: j.h(),
        dir: crate::pipe::dir(a, j),
        w: "fixer".into(),
        md: "cc:sonnet".into(),
        staged: true,
    };
    let dir = &session.dir;
    execute(
        a,
        j,
        &format!(
            r#"set -eu
mkdir -p "{dir}"
cd "{dir}"
printf original > source
ln source alias
ln -s source shortcut
ln -s . folder
printf '#!/bin/sh\nexit 1\n' > executable
chmod 700 executable
"#
        ),
    )
    .await;
    for name in ["alias", "shortcut", "folder/source"] {
        let reply = call(a, &session, "write", &json!({"path":name,"text":"changed"})).await;
        assert!(reply.is_err(), "write accepted {name}");
        assert!(call(a, &session, "read", &json!({"path":name}))
            .await
            .is_err());
    }
    assert_eq!(
        execute(a, j, &format!("cat \"{dir}/source\"")).await,
        "original"
    );
    assert_eq!(
        call(
            a,
            &session,
            "write",
            &json!({"path":"fresh/file","text":"abc"})
        )
        .await
        .unwrap(),
        "ok"
    );
    let edit = call(
        a,
        &session,
        "edit",
        &json!({"path":"executable","old":"exit 1","new":"exit 0"}),
    )
    .await
    .unwrap();
    assert_eq!(edit, "replaced 1");
    assert!(call(a, &session, "read", &json!({"path":"fresh/file"}))
        .await
        .unwrap()
        .contains("abc"));
    assert_eq!(execute(a,j,&format!(r#"cd "{dir}" && test -x executable && grep "exit 0" executable && test "$(cat fresh/file)" = abc"#)).await,"exit 0");
    std::fs::remove_file(a.provider_files.providers.as_ref().unwrap()).unwrap();
    assert!(call(
        a,
        &session,
        "write",
        &json!({"path":"fresh/file","text":"changed"})
    )
    .await
    .is_err());
    assert_eq!(
        execute(a, j, &format!("cat \"{dir}/fresh/file\"")).await,
        "abc"
    );
}

tokio::task_local! { pub(crate) static STALL_PNPM: (); }

pub(super) fn stalled_toolchain(source: &str) -> Option<String> {
    STALL_PNPM
        .try_with(|_| {
            let delay = r#"import subprocess
actual_run = subprocess.run
def delayed(args, **options):
    if args[0] == "/usr/local/bin/pnpm":
        args = ["/usr/bin/python3", "-I", "-S", "-c", "import time; time.sleep(60)"]
    return actual_run(args, **options)
subprocess.run = delayed
"#;
            format!("{delay}{source}")
        })
        .ok()
}

async fn project_versions(a: &Ax, j: &Job) {
    let script = r#"set -eu
cd "$HOME/work"
mkdir project-versions
cd project-versions
check_versions() {
_PREFLIGHT_
}
accept() { check_versions && touch setup; }
reject() {
    if accept >log 2>&1; then exit 1; else test "$?" -eq 1; fi
    test ! -e setup
    grep -q '^Private worker requires compatible' log
}
printf '{"engines":{"node":">=24 <25"},"packageManager":"pnpm@12.31.0"}\n' > package.json
printf 'v24\n' > .nvmrc
printf 'raise Exception("project import")\n' > json.py
mkdir -p node_modules/semver
printf 'process.exit(1)\n' > node_modules/semver/index.js
check_versions
printf '20.19.0\n' > .node-version
reject
rm .node-version
ln -s .nvmrc .node-version
reject
rm .node-version
printf '{"packageManager":"pnpm@12.30.1"}\n' > package.json
reject
printf '{"engines":{"node":">=25","node":"24"}}\n' > package.json
reject
printf '{"devEngines":{"runtime":{"name":"node","version":"^23"}}}\n' > package.json
reject
printf '{"engines":{"pnpm":"12.31.0","node":"^24.21.1"}}\n' > package.json
accept
test -f setup
echo verified"#
        .replace("_PREFLIGHT_", &toolchain_preflight());
    assert_eq!(execute(a, j, &script).await, "verified");
}

async fn private_command_environment(a: &Ax, job: &Job) {
    // Image-owned tools must remain first in the supervisor and in the
    // nested job shell, even after an earlier job wrote to the same volume.
    let setup = r#"set -eu
mkdir -p "$HOME/.local/bin" "$HOME/work/ambient/.git/hooks"
for name in git renice; do
    printf '%s\n' '#!/bin/sh' 'touch "$HOME/ambient-tool"' 'exit 47' >"$HOME/.local/bin/$name"
    chmod +x "$HOME/.local/bin/$name"
done
printf '[apollo]\n\tfixture = unwanted\n' > "$HOME/.gitconfig"
cd "$HOME/work/ambient"
/usr/bin/git init -q
printf '%s\n' '#!/bin/sh' 'touch "$HOME/ambient-hook"' >.git/hooks/pre-commit
chmod +x .git/hooks/pre-commit
if "$HOME/.local/bin/git"; then exit 1; else test "$?" = 47; fi
.git/hooks/pre-commit
test -f "$HOME/ambient-tool"
test -f "$HOME/ambient-hook"
rm "$HOME/ambient-tool" "$HOME/ambient-hook"
echo seeded"#;
    assert_eq!(execute(a, job, setup).await, "seeded");
    let verify = r#"set -eu
cd "$HOME/work/ambient"
if [ -e "$HOME/ambient-tool" ]; then echo unexpected-supervisor-tool >&2; exit 1; fi
test "PATH=$PATH" = '_IMAGE_PATH_'
test "$(command -v git)" -ef /usr/bin/git
if git config --get apollo.fixture; then exit 1; else test "$?" = 1; fi
git -c user.name=Fixture -c user.email=fixture@example.invalid commit --allow-empty -qm 'fixture'
git rev-parse --verify HEAD >/dev/null
test ! -e "$HOME/ambient-tool"
test ! -e "$HOME/ambient-hook"
test -f .git/hooks/pre-commit
test -f "$HOME/.gitconfig"
echo clean"#;
    let verify = verify.replace("_IMAGE_PATH_", inspect::PATH);
    assert_eq!(execute(a, job, &verify).await, "clean");
}

async fn exercise(a: Ax, h: Ho, first: Job, second: Job) {
    let output=execute(&a,&first,r#"set -e
test "$(id -u)" = 65532
test "$(id -g)" = 65532
test ! -w /usr/local/bin
test ! -w /work
test ! -e /var/run/docker.sock
test ! -e /sys/class/net/eth0
test ! -e "$HOME/.gitconfig"
test ! -e "$HOME/.ssh"
test -z "$GH_TOKEN$GITHUB_TOKEN$OPENAI_API_KEY$SSH_AUTH_SOCK$HTTP_PROXY$HTTPS_PROXY$APOLLO_OFFICE_COORDINATION_TOKEN_FILE"
grep -Eq '^CapEff:[[:space:]]+0+$' /proc/self/status
grep -Eq '^NoNewPrivs:[[:space:]]+1$' /proc/self/status
grep -Eq '^Seccomp:[[:space:]]+2$' /proc/self/status
test -L "$npm_config_cache/_cacache"
git init -q "$HOME/work"
touch "$HOME/work/marker" "$CARGO_HOME/marker" "$npm_config_cache/_cacache/marker"
mkdir -p "$HOME/npm-downloads/_npx"
dd if=/dev/zero of="$HOME/npm-downloads/_npx/payload" bs=1024 count=512 2>/dev/null
test "$(node --version)" = v24.24.0
test "$(npm --version)" = 12.2.3
test "$(pnpm --version)" = 12.31.0
test "$APOLLO_OFFICE_FNM" = 0
test -z "$FNM_MULTISHELL_PATH"
test "$pnpm_config_pm_on_fail" = error
test "$pnpm_config_offline" = true
echo 'fn main(){}' > main.rs
rustc main.rs && ./main || exit 1
cargo_path=$(rustup which cargo)
test "$cargo_path" = "/usr/local/rustup/toolchains/1.100.1-$(rustc --print host-tuple)/bin/cargo"
test ! -w "$cargo_path"
test ! -w /usr/local/cargo/bin
test "$(cargo --version)" = 'cargo 1.100.1 (3acc79c0c 2026-11-05) (Apollo Office worker)'
readelf -d "$cargo_path" > "$TMPDIR/cargo.link"
grep -Fq 'Shared library: [libsqlite3.so.0]' "$TMPDIR/cargo.link"
grep -Fq 'Shared library: [libcurl.so.4]' "$TMPDIR/cargo.link"
(
    mkdir -p "$HOME/work/smoke/src"
    cd "$HOME/work/smoke"
    printf '%s\n' '[package]' 'name="smoke"' 'version="0.1.0"' 'edition="2024"' > Cargo.toml
    echo 'fn main(){println!("ready")}' > src/main.rs
    cargo generate-lockfile --quiet --offline
    cargo run --quiet --frozen > "$TMPDIR/cargo.ran"
    test "$(cat "$TMPDIR/cargo.ran")" = ready
    cargo build --quiet --frozen --target wasm32-unknown-unknown
    test -s target/wasm32-unknown-unknown/debug/smoke.wasm
)
printf '#include <xdo.h>\nint main(){xdo_t *x=xdo_new(0);if(!x)return 1;xdo_free(x);return 0;}\n'| cc -x c - -o "$TMPDIR/gui" -lxdo
xvfb-run -a "$TMPDIR/gui"
echo isolated"#).await;
    assert_eq!(output, "isolated");
    project_versions(&a, &first).await;
    file_operations(&a, &first).await;
    private_command_environment(&a, &first).await;
    assert_eq!(
        execute(
            &a,
            &second,
            r#"set -e
test ! -e "$HOME/work/marker"
test ! -e "$CARGO_HOME/marker"
test ! -e "$npm_config_cache/_cacache/marker"
touch "$HOME/work/second"
echo independent"#
        )
        .await,
        "independent"
    );
    let plan = Plan::new(&a, &h, &first.repo, Some(first.id)).unwrap();
    let id = inspect_mutations(&plan).await;
    assert_eq!(engine::docker(&["stop", &id]).await.unwrap(), id);
    assert_eq!(
        execute(
            &a,
            &first,
            r#"set -e
test -f "$HOME/work/marker"
test ! -e "$HOME/work/second"
test -f "$npm_config_cache/_cacache/marker"
echo resumed"#
        )
        .await,
        "resumed"
    );
    assert_eq!(engine::lookup(&plan).await.unwrap().as_ref(), Some(&id));
    let reservation = crate::pipe::IdleCacheGuard::claim_configured(&a, &h).unwrap();
    let maintenance = sh::maintain_isolated_npm_caches_with_limit(&a, &h, 128).await;
    drop(reservation);
    assert_eq!(maintenance.c, 0, "{}", maintenance.all());
    assert_eq!(maintenance.o, "npm cache cleaned");
    assert_eq!(
        execute(
            &a,
            &first,
            r#"set -e
test ! -e "$HOME/npm-downloads/_npx"
test -f "$HOME/work/marker"
test -f "$CARGO_HOME/marker"
echo retained"#
        )
        .await,
        "retained"
    );
    // A second attachment must prevent access even if the primary worker is healthy.
    let other = engine::docker(&[
        "create",
        "--pull=never",
        "--network=none",
        "--label",
        &format!("{SCOPE}={}", plan.scope),
        "--mount",
        &format!("type=volume,source={},target=/audit,readonly", plan.volume),
        &plan.image.0,
        "true",
    ])
    .await
    .unwrap();
    assert!(identifier(&other));
    let denied = sh::hx_repo(
        &a,
        "local",
        Request::job(&first),
        "touch $HOME/work/wrong",
        30,
    )
    .await;
    assert_eq!(engine::docker(&["rm", &other]).await.unwrap(), other);
    assert_ne!(denied.c, 0);
    assert_eq!(
        execute(&a, &first, "test ! -e $HOME/work/wrong && echo clean").await,
        "clean"
    );
    a.db.run(
        "update repository_bindings set approved=0 where full=?",
        pa![first.repo.clone()],
    );
    assert_ne!(
        sh::hx_repo(&a, "local", Request::job(&first), "echo unauthorized", 30)
            .await
            .c,
        0
    );
    assert_eq!(
        execute(&a, &second, "test -f $HOME/work/second && echo independent").await,
        "independent"
    );
}

pub(crate) async fn real_docker_private_workers() {
    let pin = actual_pin().await;
    let ((mut a, g), (peer, _)) = two_installations();
    configure(&mut a, "local", Some(pin));
    let _approvals = crate::pipe::private_flow::approvals(&mut a);
    // Changing the CI command rotates the authorization. Configure it
    // before deriving any scope, including the teardown receipt.
    a.db.run(
        "update rp set trust='trusted',mode='ask',ci='bash test.sh',hunt=1",
        pa![],
    );
    let g = Grant::read(&a.db, &g.full, None).unwrap();
    a.db.run(
        "insert into rp(full,on_,trust) values('croquete1/second',1,'untrusted')",
        pa![],
    );
    a.db.run("insert into repository_bindings(full,owner_id,repository_id,approved) values('croquete1/second',16768315,43,1)",pa![]);
    let g2 = Grant::read(&a.db, "croquete1/second", None).unwrap();
    let first = claimed(&a, &g);
    let second = claimed(&a, &g2);
    let h = sh::try_ho(&a, "local").unwrap().unwrap();
    assert_eq!(check_host(&a, &h).await, Ok(1));
    let plans = [&first, &second].map(|j| Plan::new(&a, &h, &j.repo, Some(j.id)).unwrap());
    assert_ne!(plans[0].scope, plans[1].scope);
    for plan in &plans {
        assert_eq!(engine::lookup(plan).await, Ok(None));
        assert_eq!(
            engine::docker(&[
                "volume",
                "ls",
                "-q",
                "--filter",
                &format!("name=^{}$", plan.volume)
            ])
            .await,
            Ok(String::new())
        );
    }
    let outcome = tokio::spawn(async move {
        crate::pipe::private_flow::publication(&a, &peer).await;
        exercise(a, h, first, second).await;
    })
    .await;
    for plan in &plans {
        clean_probe(plan).await;
    }
    outcome.unwrap();
}
