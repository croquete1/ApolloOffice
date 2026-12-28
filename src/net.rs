use crate::app::{sl, Ax, R, X};
use crate::db::now;
use crate::sh::{gh, ho, hosts, hraw};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

const HW: &str = r#"o=$(uname -s); echo "os $o"
if [ "$o" = Darwin ]; then echo "cpu $(sysctl -n hw.ncpu)"; echo "load $(sysctl -n vm.loadavg | awk '{print $2}')"; p=$(pagesize); echo "mem $(($(sysctl -n hw.memsize)/1048576)) $(vm_stat | awk -v p=$p '/Pages (free|inactive|speculative)/{gsub(/[.]/,"",$NF);s+=$NF} END{print int(s*p/1048576)}')"
else echo "cpu $(nproc)"; echo "load $(cut -d' ' -f1 /proc/loadavg)"; echo "mem $(awk '/MemTotal/{t=$2}/MemAvailable/{a=$2}END{print int(t/1024), int(a/1024)}' /proc/meminfo)"; t=$(cat /sys/class/thermal/thermal_zone*/temp | sort -n | tail -1); [ -n "$t" ] && echo "temp $((t/1000))"; fi
echo "disk $(df -Pk "$HOME" | awk 'NR==2{print int($2/1048576), int($4/1048576)}')"
echo "up $(uptime | sed 's/.*up *//; s/, *[0-9]* user.*//')"
# Optional, read-only NVIDIA telemetry. Never install a driver or require a GPU.
if command -v nvidia-smi >/dev/null 2>&1 && command -v timeout >/dev/null 2>&1; then
    timeout 5s nvidia-smi --query-gpu=index,memory.total,memory.used,temperature.gpu,utilization.gpu --format=csv,noheader,nounits 2>/dev/null | awk 'NR<=16 {print "gpu " $0}'
fi"#;

pub(crate) fn hw(o: &str) -> serde_json::Value {
    let mut v = serde_json::json!({"t": now()});
    let mut gpus: Vec<serde_json::Value> = Vec::new();
    let mut gpu_ids: HashMap<u64, usize> = HashMap::new();
    let mut numeric_keys = std::collections::HashSet::new();
    let mut pressure_invalid = false;
    for l in o.lines() {
        let (k, x) = l.split_once(' ').unwrap_or((l, ""));
        if k == "gpu" {
            if let Some(gpu) = gpu_sample(x) {
                let Some(index) = gpu["index"].as_u64() else {
                    continue;
                };
                if let Some(&i) = gpu_ids.get(&index) {
                    let previous = &mut gpus[i];
                    if *previous != gpu {
                        // Conflicting rows are not independent devices. Keep
                        // the strongest thermal warning, not arbitrary VRAM
                        // or utilization evidence from the first row.
                        pressure_invalid = true;
                        let hottest = previous["temperature_c"]
                            .as_f64()
                            .into_iter()
                            .chain(gpu["temperature_c"].as_f64())
                            .reduce(f64::max);
                        *previous = serde_json::json!({
                            "index": index,
                            "temperature_c": hottest,
                            "vram_total_mib": null,
                            "vram_used_mib": null,
                            "utilization_percent": null
                        });
                    }
                } else {
                    gpu_ids.insert(index, gpus.len());
                    gpus.push(gpu);
                }
            }
            continue;
        }
        if matches!(k, "os" | "up") {
            v[k] = serde_json::json!(x.trim());
            continue;
        }
        let expected = match k {
            "cpu" | "load" | "temp" => 1,
            "mem" | "disk" => 2,
            _ => continue,
        };
        if !numeric_keys.insert(k) {
            return serde_json::json!({"t":null});
        }
        let parsed = x
            .split_whitespace()
            .map(str::parse::<f64>)
            .collect::<Result<Vec<_>, _>>();
        match parsed {
            Ok(ns) if ns.len() == expected && ns.iter().all(|n| n.is_finite()) => {
                v[k] = if expected == 1 {
                    serde_json::json!(ns[0])
                } else {
                    serde_json::json!(ns)
                };
            }
            // An optional sensor that did report malformed data is not the
            // same as an absent sensor. Preserve this distinction without
            // exposing bogus numeric values to existing dashboard consumers.
            _ if matches!(k, "temp" | "disk") => pressure_invalid = true,
            _ => {}
        }
    }
    if pressure_invalid {
        v["pressure_invalid"] = serde_json::json!(true);
    }
    if !gpus.is_empty() {
        v["gpu"] = serde_json::json!(gpus);
    }
    v
}

fn gpu_sample(line: &str) -> Option<serde_json::Value> {
    let fields = line.split(',').map(str::trim).collect::<Vec<_>>();
    if fields.len() != 5 {
        return None;
    }
    let index = fields[0].parse::<u64>().ok()?;
    if index > 255 {
        return None;
    }
    let total = fields[1].parse::<u64>().ok().filter(|v| *v > 0);
    let used = fields[2].parse::<u64>().ok();
    let memory = total.zip(used).filter(|(t, u)| u <= t);
    let temp = fields[3]
        .parse::<f64>()
        .ok()
        .filter(|v| (0.0..=130.0).contains(v));
    let util = fields[4]
        .parse::<f64>()
        .ok()
        .filter(|v| (0.0..=100.0).contains(v));
    if memory.is_none() && temp.is_none() && util.is_none() {
        return None;
    }
    Some(
        serde_json::json!({"index":index,"vram_total_mib":memory.map(|(t,_)|t),
        "vram_used_mib":memory.map(|(_,u)|u),"temperature_c":temp,"utilization_percent":util}),
    )
}

const FRESH_MS: i64 = 20_000;

static NEXT_PROBE: AtomicU64 = AtomicU64::new(1);
#[derive(Default)]
pub(crate) struct ProbeBook {
    pending: HashMap<String, tokio::sync::watch::Sender<u64>>,
    checked: HashMap<String, i64>,
}

impl ProbeBook {
    fn begin(&mut self, key: &str, ticket: u64) {
        self.pending
            .insert(key.to_string(), tokio::sync::watch::Sender::new(ticket));
    }

    fn ticket(&self, key: &str) -> Option<u64> {
        self.pending.get(key).map(|owner| *owner.borrow())
    }

    fn publish(&mut self, key: &str, ticket: u64, at: i64) -> bool {
        if self.ticket(key) != Some(ticket) {
            return false;
        }
        self.pending.remove(key);
        self.checked.insert(key.to_string(), at);
        true
    }

    fn invalidate(&mut self, key: &str) {
        self.pending.remove(key);
        self.checked.remove(key);
    }

    fn fresh(&self, key: &str, at: i64) -> bool {
        !self.pending.contains_key(key)
            && self
                .checked
                .get(key)
                .and_then(|last| at.checked_sub(*last))
                .is_some_and(|age| (0..=FRESH_MS).contains(&age))
    }
}

// An in-flight check owns its key until publication, cancellation or down.
// Dropping a cancelled future must not leave the key permanently pending.
struct ProbeLease {
    book: std::sync::Arc<std::sync::Mutex<ProbeBook>>,
    key: String,
    ticket: u64,
}

impl Drop for ProbeLease {
    fn drop(&mut self) {
        let mut probes = self.book.lock().unwrap();
        if probes.ticket(&self.key) == Some(self.ticket) {
            probes.invalidate(&self.key);
        }
    }
}

fn try_begin_probe(a: &Ax, key: &str) -> Option<ProbeLease> {
    let mut probes = a.probes.lock().unwrap();
    if probes.pending.contains_key(key) {
        return None;
    }
    let ticket = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
    probes.begin(key, ticket);
    Some(ProbeLease {
        book: a.probes.clone(),
        key: key.to_string(),
        ticket,
    })
}

#[cfg(test)]
fn begin_probe(a: &Ax, key: &str) -> u64 {
    let mut probes = a.probes.lock().unwrap();
    let ticket = NEXT_PROBE.fetch_add(1, Ordering::Relaxed);
    probes.begin(key, ticket);
    ticket
}

#[cfg(test)]
fn fresh(a: &Ax, key: &str) -> bool {
    a.probes.lock().unwrap().fresh(key, now())
}

fn valid_github_rate_response(output: &str) -> bool {
    let value = output.trim();
    !value.is_empty()
        && value.len() <= 20
        && value.bytes().all(|b| b.is_ascii_digit())
        && value.parse::<u64>().is_ok()
}

async fn ck(a: &Ax, k: &str) -> (bool, Option<serde_json::Value>) {
    match k {
        "gh" => (
            gh(&["api", "rate_limit", "--jq", ".rate.remaining"], 30)
                .await
                .is_ok_and(|output| valid_github_rate_response(&output)),
            None,
        ),
        "an" if !probe_anthropic(a) => (false, None),
        "an" if crate::routing::enabled(a) => (true, None),
        "an" => (
            a.hc.get("https://api.anthropic.com/")
                .timeout(std::time::Duration::from_secs(15))
                .send()
                .await
                .is_ok(),
            None,
        ),
        h => match ho(a, h) {
            Some(x) => {
                if a.coordinator.is_some() {
                    if crate::sh::private::check_host(a, &x).await.is_err() {
                        return (false, None);
                    }
                    let out = hraw(&x, &format!("{{ {HW}; }} 2>/dev/null"), 45).await;
                    return (out.c == 0, (out.c == 0).then(|| hw(&out.o)));
                }
                let dkcheck = format!(
                    "docker inspect -f '{{{{.State.Status}}}}' {} | grep -qx running",
                    crate::sh::ct()
                );
                let o = hraw(
                    &x,
                    &format!(
                        "{{ {HW}; }} 2>/dev/null; {}",
                        if x.dk { dkcheck.as_str() } else { "true" }
                    ),
                    45,
                )
                .await;
                (o.c == 0, (o.c == 0).then(|| hw(&o.o)))
            }
            None => (false, None),
        },
    }
}

// Wait only for checks already running on the requested keys. Dropping a
// sender on publication, revocation or cancellation wakes that generation's
// waiters. Only the subsequent freshness and availability checks grant access.
async fn worker_probe(a: &Ax, keys: &[String]) {
    probe(a, keys).await;
    let pending = {
        let probes = a.probes.lock().unwrap();
        keys.iter()
            .filter_map(|key| probes.pending.get(key).map(|owner| owner.subscribe()))
            .collect::<Vec<_>>()
    };
    if pending.is_empty() {
        return;
    }
    const JOIN_LIMIT: std::time::Duration = std::time::Duration::from_secs(2);
    let joined = futures::future::join_all(pending.into_iter().map(|mut owner| async move {
        let _ = owner.changed().await;
    }));
    let _ = tokio::time::timeout(JOIN_LIMIT, joined).await;
}

pub async fn probe(a: &Ax, ks: &[String]) {
    // Serialize the host inventory check and lease creation with host edits
    // and removal. A snapshot taken before deletion cannot start a late probe.
    let leases = {
        let _transition = a.update_transition.lock().unwrap();
        let active: HashSet<String> = all_keys(a).into_iter().collect();
        let current: Vec<String> = ks
            .iter()
            .filter(|key| active.contains(*key))
            .cloned()
            .collect();
        begin_probes(a, &current)
    };
    run_probes(a, leases, |key| async move { ck(a, &key).await }).await;
}

fn begin_probes(a: &Ax, ks: &[String]) -> Vec<(String, ProbeLease)> {
    ks.iter()
        .filter_map(|key| try_begin_probe(a, key).map(|lease| (key.clone(), lease)))
        .collect()
}

#[cfg(test)]
async fn probe_with<F, Fut>(a: &Ax, ks: &[String], check: F)
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = (bool, Option<serde_json::Value>)>,
{
    run_probes(a, begin_probes(a, ks), check).await;
}

async fn run_probes<F, Fut>(a: &Ax, leases: Vec<(String, ProbeLease)>, check: F)
where
    F: Fn(String) -> Fut,
    Fut: std::future::Future<Output = (bool, Option<serde_json::Value>)>,
{
    // Do not supersede an already running check. Independent keys still
    // proceed, and cancelled leases release only their own generation.
    futures::future::join_all(leases.into_iter().map(|(key, lease)| {
        let check = check(key.clone());
        async move {
            let result = check.await;
            publish_probe_results(
                a,
                std::slice::from_ref(&key),
                vec![lease.ticket],
                vec![result],
            );
            drop(lease);
        }
    }))
    .await;
}

fn publish_probe_results(
    a: &Ax,
    ks: &[String],
    tickets: Vec<u64>,
    v: Vec<(bool, Option<serde_json::Value>)>,
) -> bool {
    let mut recovered = false;
    let mut l = a.lv.lock().unwrap();
    let mut probes = a.probes.lock().unwrap();
    let mut f = a.probe_failures.lock().unwrap();
    for ((k, ticket), (ok, sample)) in ks.iter().zip(tickets).zip(v) {
        if !probes.publish(k, ticket, now()) {
            continue;
        }
        // A failed check may be debounced for the UI, but must never
        // provide fresh positive evidence to the admission gates.
        if !ok {
            probes.checked.remove(k);
        }
        if let Some(sample) = sample {
            l.hst.insert(k.clone(), sample);
        }
        let n = if ok {
            0
        } else {
            f.get(k).copied().unwrap_or(0).saturating_add(1)
        };
        f.insert(k.clone(), n);
        if !ok {
            l.hst.remove(k);
        }
        if l.o.net.insert(k.clone(), n < 2) == Some(false) && n == 0 {
            recovered = true;
            if k != "gh" && k != "an" {
                let (a2, id) = (a.clone(), k.clone());
                tokio::spawn(async move { crate::sh::orph(&a2, &id).await });
            }
        }
    }
    l.o.off = !*l.o.net.get("gh").unwrap_or(&true) || !*l.o.net.get("an").unwrap_or(&true);
    drop(f);
    drop(probes);
    drop(l);
    // A verified recovery is a scheduling hint, not an admission grant.
    // Never wake on stale results or ordinary healthy telemetry refreshes.
    if recovered {
        crate::app::schedule_wake();
    }
    recovered
}

pub(crate) fn reserved_host_id(k: &str) -> bool {
    matches!(k, "gh" | "an")
}

pub fn forget_host(a: &Ax, k: &str) {
    if reserved_host_id(k) {
        return;
    }
    // Match publication's live -> probes -> failures lock order.
    let mut live = a.lv.lock().unwrap();
    let mut probes = a.probes.lock().unwrap();
    let mut failures = a.probe_failures.lock().unwrap();
    live.hst.remove(k);
    live.o.net.remove(k);
    probes.invalidate(k);
    failures.remove(k);
}

pub fn forget_all_hosts(a: &Ax) {
    // Wipe runs under the host transition gate. Clearing pending probe leases
    // prevents any pre-wipe result from restoring deleted host state.
    let mut live = a.lv.lock().unwrap();
    let mut probes = a.probes.lock().unwrap();
    let mut failures = a.probe_failures.lock().unwrap();
    live.hst.clear();
    live.o.net.retain(|key, _| reserved_host_id(key));
    probes.pending.retain(|key, _| reserved_host_id(key));
    probes.checked.retain(|key, _| reserved_host_id(key));
    failures.retain(|key, _| reserved_host_id(key));
}

pub fn down(a: &Ax, k: &str) {
    let mut l = a.lv.lock().unwrap();
    a.probes.lock().unwrap().invalidate(k);
    a.probe_failures.lock().unwrap().insert(k.to_string(), 2);
    l.hst.remove(k);
    l.o.net.insert(k.to_string(), false);
}

fn probe_anthropic(a: &Ax) -> bool {
    a.coordinator.is_none() || crate::routing::policy::enabled(a, "anthropic")
}

fn all_keys(a: &Ax) -> Vec<String> {
    let mut ks: Vec<String> = vec!["gh".into()];
    if probe_anthropic(a) {
        ks.push("an".into());
    }
    ks.extend(
        hosts(a)
            .into_iter()
            .filter(|h| h.on && !reserved_host_id(&h.id))
            .map(|h| h.id),
    );
    ks
}

fn missing_snapshot(a: &Ax, keys: &[String]) -> (Vec<String>, bool) {
    // Match the publication/down lock order. Read availability and its
    // freshness together, rather than combining two different generations.
    let live = a.lv.lock().unwrap();
    let probes = a.probes.lock().unwrap();
    let at = now();
    let missing: Vec<String> = keys
        .iter()
        .filter(|key| !probes.fresh(key, at) || live.o.net.get(*key) != Some(&true))
        .cloned()
        .collect();
    // Only retry immediately when every missing key has an expired success.
    // Failed, pending, unknown and future-dated observations still defer.
    let expired_only = !missing.is_empty()
        && missing.iter().all(|key| {
            live.o.net.get(key) == Some(&true)
                && !probes.pending.contains_key(key)
                && probes
                    .checked
                    .get(key)
                    .and_then(|last| at.checked_sub(*last))
                    .is_some_and(|age| age > FRESH_MS)
        });
    (missing, expired_only)
}

fn missing_keys(a: &Ax, keys: &[String]) -> Vec<String> {
    missing_snapshot(a, keys).0
}

async fn refresh_missing_with<F, Fut>(a: &Ax, keys: &[String], probe_keys: F) -> Vec<String>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let mut missing = missing_keys(a, keys);
    // A slow check may outlive the freshness of a faster one. Allow two
    // immediate selective refreshes before applying ordinary backoff.
    // The bound prevents an endless loop when no fresh overlap is possible.
    for _ in 0..3 {
        if missing.is_empty() {
            break;
        }
        probe_keys(missing).await;
        let (remaining, expired_only) = missing_snapshot(a, keys);
        missing = remaining;
        if !expired_only {
            break;
        }
    }
    missing
}

/// Single availability check for an explicitly restartable phase boundary.
/// Unlike need(), this never occupies a lane through exponential sleep.
pub async fn need_once(a: &Ax, ks: &[&str]) -> R<()> {
    need_once_with(a, ks, |keys| async move { worker_probe(a, &keys).await }).await
}

// A restartable job still needs authorization after an in-flight probe.
// Cancellation or revocation takes precedence over its availability result.
pub async fn need_once_checked<C>(a: &Ax, ks: &[&str], check: C) -> R<()>
where
    C: Fn() -> R<()>,
{
    checked_probe(check, need_once(a, ks)).await
}

async fn checked_probe<C, Fut>(check: C, probe: Fut) -> R<()>
where
    C: Fn() -> R<()>,
    Fut: std::future::Future<Output = R<()>>,
{
    check()?;
    let result = probe.await;
    check()?;
    result
}

#[cfg(test)]
async fn need_once_checked_with<F, Fut, C>(a: &Ax, ks: &[&str], probe_keys: F, check: C) -> R<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = ()>,
    C: Fn() -> R<()>,
{
    checked_probe(check, need_once_with(a, ks, probe_keys)).await
}

async fn need_once_with<F, Fut>(a: &Ax, ks: &[&str], probe_keys: F) -> R<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let keys = ks
        .iter()
        .filter(|k| !k.is_empty())
        .map(|k| k.to_string())
        .collect::<Vec<_>>();
    // An overlapping newer probe owns the decision. Defer conservatively
    // rather than authorizing work with a rejected older result.
    let missing = refresh_missing_with(a, &keys, probe_keys).await;
    if missing.is_empty() {
        return Ok(());
    }
    for k in &missing {
        if k != "gh" && k != "an" && crate::sh::ho(a, k).map(|h| !h.on).unwrap_or(true) {
            return Err(X::Back(format!("{k} left the office")));
        }
    }
    Err(X::Defer(format!(
        "network unavailable: {}",
        missing.join(", ")
    )))
}

pub async fn need(a: &Ax, w: &str, ks: &[&str]) -> R<()> {
    need_with(
        a,
        w,
        ks,
        |keys| async move { worker_probe(a, &keys).await },
        sl,
    )
    .await
}

async fn need_with<F, Fut, W, Wait>(a: &Ax, w: &str, ks: &[&str], probe_keys: F, wait: W) -> R<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = ()>,
    W: Fn(u64) -> Wait,
    Wait: std::future::Future<Output = ()>,
{
    need_checked_with(
        a,
        w,
        ks,
        probe_keys,
        || Ok(()),
        |ms| {
            let pending = wait(ms);
            async move {
                pending.await;
                Ok(())
            }
        },
    )
    .await
}

async fn need_checked_with<F, Fut, C, W, Wait>(
    a: &Ax,
    w: &str,
    ks: &[&str],
    probe_keys: F,
    check: C,
    wait: W,
) -> R<()>
where
    F: Fn(Vec<String>) -> Fut,
    Fut: std::future::Future<Output = ()>,
    C: Fn() -> R<()>,
    W: Fn(u64) -> Wait,
    Wait: std::future::Future<Output = R<()>>,
{
    let mut b = 30_000u64;
    let ks: Vec<String> = ks
        .iter()
        .filter(|k| !k.is_empty())
        .map(|k| k.to_string())
        .collect();
    loop {
        check()?;
        let miss = refresh_missing_with(a, &ks, &probe_keys).await;
        check()?;
        if miss.is_empty() {
            return Ok(());
        }
        for k in &miss {
            if k != "gh" && k != "an" && crate::sh::ho(a, k).map(|h| !h.on).unwrap_or(true) {
                return Err(X::Back(format!("{k} left the office")));
            }
        }
        a.say(
            w,
            &format!(
                "offline: {} unreachable, retry in {} s",
                miss.join(", "),
                b / 1000
            ),
            None,
        );
        wait(b).await?;
        b = (b * 2).min(300_000);
    }
}

pub async fn watch(a: Ax) {
    loop {
        // Periodic refresh must not invalidate still-fresh evidence merely
        // because another key needs attention or the polling cadence is fast.
        let missing = missing_keys(&a, &all_keys(&a));
        if !missing.is_empty() {
            probe(&a, &missing).await;
        }
        sl(60_000).await;
    }
}

#[cfg(test)]
mod gpu_telemetry_tests {
    use super::*;

    #[test]
    fn github_probe_requires_valid_scalar_even_after_cli_success() {
        for valid in ["0", "5000\n", " 42\r\n", "18446744073709551615"] {
            assert!(valid_github_rate_response(valid), "{valid:?}");
        }
        for invalid in [
            "",
            "null",
            "-1",
            "+1",
            "1.5",
            "1\n2",
            "18446744073709551616",
            "{}",
            "true",
        ] {
            assert!(!valid_github_rate_response(invalid), "{invalid:?}");
        }
    }

    #[test]
    fn worker_down_invalidates_only_its_telemetry() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-telemetry-down";
        let other = "fixture-telemetry-other";
        {
            let mut live = a.lv.lock().unwrap();
            live.hst.insert(host.into(), hw("cpu 8"));
            live.hst.insert(other.into(), hw("cpu 4"));
        }
        let old = begin_probe(&a, host);
        let latest = begin_probe(&a, host);
        assert_ne!(old, latest);
        assert_eq!(a.probes.lock().unwrap().ticket(host), Some(latest));
        down(&a, host);
        assert!(!a.probes.lock().unwrap().pending.contains_key(host));
        assert!(!fresh(&a, host));
        let live = a.lv.lock().unwrap();
        assert!(!live.hst.contains_key(host));
        assert!(live.hst.contains_key(other));
        assert_eq!(live.o.net.get(host), Some(&false));
        drop(live);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[test]
    fn stale_probe_cannot_refresh_its_key_or_another_worker() {
        let mut book = ProbeBook::default();
        book.begin("a", 1);
        book.begin("a", 2);
        assert!(book.publish("a", 2, 1_000));
        assert!(book.fresh("a", 20_000));
        assert!(!book.publish("a", 1, 20_000));
        assert!(!book.fresh("a", 21_001));
        book.begin("b", 3);
        assert!(book.publish("b", 3, 21_001));
        assert!(book.fresh("b", 21_001));
        assert!(!book.fresh("a", 21_001));
        book.begin("a", 4);
        book.begin("a", 5);
        assert!(!book.publish("a", 4, 22_000));
        assert!(!book.fresh("a", 22_000));
        assert!(book.publish("a", 5, 22_001));
        assert!(book.fresh("a", 22_001));
        assert!(!book.fresh("a", 22_000));
        book.invalidate("a");
        assert!(!book.fresh("a", 22_001));
        assert!(book.fresh("b", 22_001));
    }

    #[tokio::test]
    async fn removed_host_state_and_stale_probe_are_forgotten() {
        let db = crate::db::Db::mem();
        let host = "fixture-removed-host";
        db.run(
            "insert into hs(id,ln,ci,on_) values(?,1,1,1)",
            crate::pa![host.to_string()],
        );
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let sample = hw("cpu 8");
        {
            let mut live = a.lv.lock().unwrap();
            live.hst.insert(host.into(), sample);
            live.o.net.insert(host.into(), true);
        }
        a.probe_failures.lock().unwrap().insert(host.into(), 1);
        let ticket = begin_probe(&a, host);

        a.db.run("delete from hs where id=?", crate::pa![host.to_string()]);
        forget_host(&a, host);
        probe(&a, &[host.to_string()]).await;
        assert!(!publish_probe_results(
            &a,
            &[host.to_string()],
            vec![ticket],
            vec![(true, Some(hw("cpu 64")))],
        ));
        let live = a.lv.lock().unwrap();
        assert!(!live.hst.contains_key(host));
        assert!(!live.o.net.contains_key(host));
        drop(live);
        assert!(!a.probes.lock().unwrap().pending.contains_key(host));
        assert!(!a.probes.lock().unwrap().checked.contains_key(host));
        assert!(!a.probe_failures.lock().unwrap().contains_key(host));
    }

    #[test]
    fn wiping_host_state_clears_caches_and_fences_late_probes() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-wiped-host";
        a.lv.lock().unwrap().hst.insert(host.into(), hw("cpu 8"));
        a.lv.lock().unwrap().o.net.insert(host.into(), true);
        let ticket = begin_probe(&a, host);
        a.probe_failures.lock().unwrap().insert(host.into(), 1);

        let other = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47301,
            "apollo-office".into(),
        ));
        let independent = begin_probe(&other, host);
        forget_all_hosts(&a);
        assert_eq!(other.probes.lock().unwrap().ticket(host), Some(independent));

        assert!(!publish_probe_results(
            &a,
            &[host.to_string()],
            vec![ticket],
            vec![(true, Some(hw("cpu 64")))],
        ));
        assert!(!a.lv.lock().unwrap().hst.contains_key(host));
        assert!(!a.lv.lock().unwrap().o.net.contains_key(host));
        assert!(!a.probes.lock().unwrap().pending.contains_key(host));
        assert!(!a.probes.lock().unwrap().checked.contains_key(host));
        assert!(!a.probe_failures.lock().unwrap().contains_key(host));
    }

    #[test]
    fn stale_probe_cannot_publish_after_newer_result_or_down() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-probe-publication";
        let keys = [host.to_string()];
        let older = begin_probe(&a, host);
        let newer = begin_probe(&a, host);
        let sample = hw("cpu 8");
        publish_probe_results(&a, &keys, vec![newer], vec![(true, Some(sample.clone()))]);
        publish_probe_results(&a, &keys, vec![older], vec![(false, None)]);
        {
            let live = a.lv.lock().unwrap();
            assert_eq!(live.hst.get(host), Some(&sample));
            assert_eq!(live.o.net.get(host), Some(&true));
            assert_eq!(a.probe_failures.lock().unwrap().get(host), Some(&0));
        }
        let late = begin_probe(&a, host);
        down(&a, host);
        publish_probe_results(&a, &keys, vec![late], vec![(true, Some(hw("cpu 64")))]);
        {
            let live = a.lv.lock().unwrap();
            assert!(!live.hst.contains_key(host));
            assert_eq!(live.o.net.get(host), Some(&false));
            assert_eq!(a.probe_failures.lock().unwrap().get(host), Some(&2));
        }
        assert!(!fresh(&a, host));
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[tokio::test]
    async fn fresh_recovery_notifies_scheduler_without_rewriting_retry_deadline() {
        let db = crate::db::Db::mem();
        let a = std::sync::Arc::new(crate::app::App::new(
            db,
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-probe-recovery-wake";
        let keys = [host.to_string()];
        let id = a.db.jnew(
            "o/r",
            1,
            "fix",
            "waiting",
            "",
            "ready",
            "",
            serde_json::json!({}),
            None,
            0.0,
        );
        let deadline = now() + 120_000;
        a.db.run(
            "insert into job_schedule(job,retry_after,retry_reason) values(?,?,'offline')",
            crate::pa![id, deadline],
        );
        down(&a, host);
        let stale = begin_probe(&a, host);
        let current = begin_probe(&a, host);
        assert!(!publish_probe_results(
            &a,
            &keys,
            vec![stale],
            vec![(true, None)]
        ));
        assert!(!a.net(host));
        let wake = crate::app::SCHEDULE_WAKE.notified();
        tokio::pin!(wake);
        wake.as_mut().enable();
        assert!(publish_probe_results(
            &a,
            &keys,
            vec![current],
            vec![(true, None)]
        ));
        tokio::time::timeout(std::time::Duration::from_secs(3), wake)
            .await
            .unwrap();
        assert!(a.net(host));
        let refresh = begin_probe(&a, host);
        assert!(!publish_probe_results(
            &a,
            &keys,
            vec![refresh],
            vec![(true, None)]
        ));
        assert_eq!(
            a.db.try_n(
                "select retry_after from job_schedule where job=?",
                crate::pa![id]
            )
            .unwrap(),
            deadline
        );
        assert!(!a.db.schedule_eligible(id, "o/r", now()).unwrap());
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[test]
    fn overlapping_leases_do_not_supersede_or_leak_pending_keys() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let key = "fixture-probe-lease";
        let first = try_begin_probe(&a, key).unwrap();
        assert!(try_begin_probe(&a, key).is_none());
        assert!(!fresh(&a, key));
        drop(first);
        assert!(!a.probes.lock().unwrap().pending.contains_key(key));
        assert!(!fresh(&a, key));

        let old = try_begin_probe(&a, key).unwrap();
        a.probes.lock().unwrap().invalidate(key);
        let new = try_begin_probe(&a, key).unwrap();
        drop(old);
        assert_eq!(a.probes.lock().unwrap().ticket(key), Some(new.ticket));
        drop(new);
        assert!(!a.probes.lock().unwrap().pending.contains_key(key));
    }

    #[tokio::test]
    async fn overlapping_probe_does_not_start_a_duplicate_check() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let key = "fixture-probe-single-flight";
        let keys = [key.to_string()];
        let release = tokio::sync::Notify::new();
        let work = probe_with(&a, &keys, |_| async {
            release.notified().await;
            (true, Some(hw("cpu 8")))
        });
        tokio::pin!(work);
        assert!(futures::poll!(work.as_mut()).is_pending());
        probe_with(&a, &keys, |_| async {
            panic!("duplicate check started");
        })
        .await;
        assert!(!fresh(&a, key));
        release.notify_one();
        work.await;
        assert!(fresh(&a, key));
        a.probes.lock().unwrap().invalidate(key);
        a.probe_failures.lock().unwrap().remove(key);
    }

    #[tokio::test]
    async fn completed_probe_publishes_while_another_key_is_pending() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let fast = "fixture-independent-fast";
        let slow = "fixture-independent-slow";
        let keys = [fast.to_string(), slow.to_string()];
        let release = tokio::sync::Notify::new();
        let release_ref = &release;
        let work = probe_with(&a, &keys, |key| async move {
            if key == slow {
                release_ref.notified().await;
            }
            (true, Some(hw("cpu 8")))
        });
        tokio::pin!(work);
        assert!(futures::poll!(work.as_mut()).is_pending());
        assert!(fresh(&a, fast));
        assert!(!fresh(&a, slow));
        assert_eq!(a.lv.lock().unwrap().hst[fast]["cpu"], 8.0);
        assert!(!a.lv.lock().unwrap().hst.contains_key(slow));

        // A later invalidation must still fence a pending successful check.
        down(&a, slow);
        release.notify_one();
        work.await;
        assert!(fresh(&a, fast));
        assert!(!fresh(&a, slow));
        assert!(!a.lv.lock().unwrap().hst.contains_key(slow));
        for key in [fast, slow] {
            a.probes.lock().unwrap().invalidate(key);
            a.probe_failures.lock().unwrap().remove(key);
        }
    }

    #[tokio::test]
    async fn need_once_refreshes_only_missing_keys() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let healthy = "fixture-selective-healthy";
        let missing = "fixture-selective-missing";
        let keys = [healthy.to_string()];
        let ticket = begin_probe(&a, healthy);
        publish_probe_results(&a, &keys, vec![ticket], vec![(true, Some(hw("cpu 8")))]);
        let a_ref = &a;
        let result = need_once_with(&a, &[healthy, missing], |keys| async move {
            assert_eq!(keys, vec![missing.to_string()]);
            let ticket = begin_probe(a_ref, missing);
            publish_probe_results(a_ref, &keys, vec![ticket], vec![(true, Some(hw("cpu 4")))]);
        })
        .await;
        assert!(result.is_ok());
        assert_eq!(a.lv.lock().unwrap().hst[healthy]["cpu"], 8.0);
        for key in [healthy, missing] {
            a.probes.lock().unwrap().invalidate(key);
            a.probe_failures.lock().unwrap().remove(key);
        }
    }

    #[tokio::test]
    async fn need_refreshes_expired_success_before_backoff() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let fast = "fixture-expiry-fast";
        let slow = "fixture-expiry-slow";
        let rounds = std::cell::Cell::new(0);
        let rounds_ref = &rounds;
        let a_ref = &a;
        let check = |keys: Vec<String>| async move {
            let round = rounds_ref.get();
            rounds_ref.set(round + 1);
            if round == 0 {
                assert_eq!(keys, vec![fast.to_string(), slow.to_string()]);
                let ticket = begin_probe(a_ref, fast);
                let fast_keys = [fast.to_string()];
                publish_probe_results(a_ref, &fast_keys, vec![ticket], vec![(true, None)]);
                // Simulate completions at 1s and 25s without real sleeps.
                a_ref
                    .probes
                    .lock()
                    .unwrap()
                    .checked
                    .insert(fast.to_string(), now() - 24_000);
                let ticket = begin_probe(a_ref, slow);
                let slow_keys = [slow.to_string()];
                publish_probe_results(a_ref, &slow_keys, vec![ticket], vec![(true, None)]);
            } else {
                assert_eq!(round, 1);
                assert_eq!(keys, vec![fast.to_string()]);
                let ticket = begin_probe(a_ref, fast);
                publish_probe_results(a_ref, &keys, vec![ticket], vec![(true, None)]);
            }
        };
        let result = need_with(&a, "watcher", &[fast, slow], check, |_| async {
            panic!("expired positive evidence must be refreshed before backoff");
        })
        .await;
        assert!(result.is_ok());
        assert_eq!(rounds.get(), 2);
        for key in [fast, slow] {
            a.probes.lock().unwrap().invalidate(key);
            a.probe_failures.lock().unwrap().remove(key);
        }
    }

    #[tokio::test]
    async fn checked_network_wait_stops_on_cancel_before_another_probe() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-cancel-network";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let checks = std::cell::Cell::new(0);
        let cancelled = std::cell::Cell::new(false);
        let result = need_checked_with(
            &a,
            "repro",
            &[host],
            |_| {
                checks.set(checks.get() + 1);
                std::future::ready(())
            },
            || {
                if cancelled.get() {
                    Err(X::Drop("cancelled".into()))
                } else {
                    Ok(())
                }
            },
            |ms| {
                assert_eq!(ms, 30_000);
                cancelled.set(true);
                std::future::ready(Ok(()))
            },
        )
        .await;
        assert!(matches!(result, Err(X::Drop(_))));
        assert_eq!(checks.get(), 1);
    }

    #[tokio::test]
    async fn worker_joins_existing_probe_and_rechecks_its_result() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-worker-join";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let keys = [host];
        for outcome in [Some(true), Some(false), None] {
            let lease = try_begin_probe(&a, host).unwrap();
            let work = need_once(&a, &keys);
            tokio::pin!(work);
            assert!(futures::poll!(work.as_mut()).is_pending());
            assert_eq!(a.probes.lock().unwrap().ticket(host), Some(lease.ticket));
            if let Some(ok) = outcome {
                publish_probe_results(
                    &a,
                    &[host.to_string()],
                    vec![lease.ticket],
                    vec![(ok, None)],
                );
            }
            drop(lease);
            let result = tokio::time::timeout(std::time::Duration::from_secs(1), work)
                .await
                .expect("worker must wake when the owner finishes");
            if outcome == Some(true) {
                assert!(result.is_ok());
            } else {
                assert!(matches!(result, Err(X::Defer(_))));
            }
        }
        let lease = try_begin_probe(&a, host).unwrap();
        let revoked = std::cell::Cell::new(false);
        let work = need_once_checked(&a, &keys, || {
            if revoked.get() {
                Err(X::Defer("revoked while waiting".into()))
            } else {
                Ok(())
            }
        });
        tokio::pin!(work);
        assert!(futures::poll!(work.as_mut()).is_pending());
        revoked.set(true);
        publish_probe_results(
            &a,
            &[host.to_string()],
            vec![lease.ticket],
            vec![(true, None)],
        );
        assert!(matches!(work.await, Err(X::Defer(reason)) if reason == "revoked while waiting"));
        forget_host(&a, host);
    }

    #[tokio::test]
    async fn need_waits_for_pending_generation_before_authorizing() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-need-pending";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let lease = try_begin_probe(&a, host).unwrap();
        let waits = std::cell::Cell::new(0);
        let a_ref = &a;
        let check = |keys: Vec<String>| async move {
            assert_eq!(keys, vec![host.to_string()]);
            probe_with(a_ref, &keys, |_| async {
                panic!("pending generation must not be superseded");
            })
            .await;
        };
        let wait = |ms| {
            assert_eq!(ms, 30_000);
            assert_eq!(waits.get(), 0);
            assert!(!fresh(&a, host));
            waits.set(1);
            let keys = [host.to_string()];
            publish_probe_results(&a, &keys, vec![lease.ticket], vec![(true, None)]);
            std::future::ready(())
        };
        let result = need_with(&a, "watcher", &[host], check, wait).await;
        assert!(result.is_ok());
        assert_eq!(waits.get(), 1);
        assert!(fresh(&a, host));
        drop(lease);
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[tokio::test]
    async fn immediate_refresh_is_bounded_when_success_never_stays_fresh() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-expiry-bounded";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let rounds = std::cell::Cell::new(0);
        let rounds_ref = &rounds;
        let a_ref = &a;
        let result = need_once_with(&a, &[host], |keys| async move {
            rounds_ref.set(rounds_ref.get() + 1);
            assert_eq!(keys, vec![host.to_string()]);
            let ticket = begin_probe(a_ref, host);
            publish_probe_results(a_ref, &keys, vec![ticket], vec![(true, None)]);
            a_ref
                .probes
                .lock()
                .unwrap()
                .checked
                .insert(host.to_string(), now() - FRESH_MS - 1);
        })
        .await;
        assert!(matches!(result, Err(X::Defer(_))));
        assert_eq!(rounds.get(), 3);
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[test]
    fn freshness_requires_explicit_positive_availability() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let key = "fixture-probe-explicit-availability";
        let keys = [key.to_string()];
        let ticket = begin_probe(&a, key);
        publish_probe_results(&a, &keys, vec![ticket], vec![(true, None)]);
        assert!(missing_keys(&a, &keys).is_empty());

        a.lv.lock().unwrap().o.net.remove(key);
        assert!(fresh(&a, key));
        assert_eq!(missing_keys(&a, &keys), keys.to_vec());

        a.probes.lock().unwrap().invalidate(key);
        a.probe_failures.lock().unwrap().remove(key);
    }

    #[tokio::test]
    async fn first_probe_failure_cannot_authorize_work() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-probe-first-failure";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let a_ref = &a;
        let result = need_once_with(&a, &[host], |keys| async move {
            let ticket = begin_probe(a_ref, host);
            publish_probe_results(a_ref, &keys, vec![ticket], vec![(false, None)]);
        })
        .await;
        assert!(matches!(result, Err(X::Defer(_))));
        assert!(!fresh(&a, host));
        assert_eq!(a.lv.lock().unwrap().o.net.get(host), Some(&true));

        let result = need_once_with(&a, &[host], |keys| async move {
            let ticket = begin_probe(a_ref, host);
            publish_probe_results(a_ref, &keys, vec![ticket], vec![(true, None)]);
        })
        .await;
        assert!(result.is_ok());
        assert!(fresh(&a, host));
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[tokio::test]
    async fn restartable_probe_rechecks_authorization_before_and_after_io() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-restartable-authorization";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let cancelled = std::cell::Cell::new(true);
        let calls = std::cell::Cell::new(0);
        let check = || {
            if cancelled.get() {
                Err(X::Drop("cancelled".into()))
            } else {
                Ok(())
            }
        };
        let result = need_once_checked_with(
            &a,
            &[host],
            |_| {
                calls.set(calls.get() + 1);
                std::future::ready(())
            },
            check,
        )
        .await;
        assert!(matches!(result, Err(X::Drop(_))));
        assert_eq!(calls.get(), 0);

        for available in [true, false] {
            cancelled.set(false);
            a.probes.lock().unwrap().invalidate(host);
            let result = need_once_checked_with(
                &a,
                &[host],
                |keys| {
                    let ticket = begin_probe(&a, host);
                    publish_probe_results(&a, &keys, vec![ticket], vec![(available, None)]);
                    cancelled.set(true);
                    calls.set(calls.get() + 1);
                    std::future::ready(())
                },
                check,
            )
            .await;
            assert!(matches!(result, Err(X::Drop(_))));
        }
        assert_eq!(calls.get(), 2);

        cancelled.set(false);
        let result = need_once_checked_with(
            &a,
            &[host],
            |keys| {
                let ticket = begin_probe(&a, host);
                publish_probe_results(&a, &keys, vec![ticket], vec![(true, None)]);
                std::future::ready(())
            },
            check,
        )
        .await;
        assert!(result.is_ok());
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[tokio::test]
    async fn need_once_defers_until_newer_probe_publishes() {
        let a = std::sync::Arc::new(crate::app::App::new(
            crate::db::Db::mem(),
            std::env::temp_dir(),
            47300,
            "apollo-office".into(),
        ));
        let host = "fixture-overlapping-probe";
        a.db.run(
            "insert into hs(id,on_) values(?,1)",
            crate::pa![host.to_string()],
        );
        let newer = std::cell::Cell::new(0);
        let a_ref = &a;
        let newer_ref = &newer;
        let result = need_once_with(&a, &[host], |keys| async move {
            let older = begin_probe(a_ref, host);
            newer_ref.set(begin_probe(a_ref, host));
            publish_probe_results(a_ref, &keys, vec![older], vec![(true, Some(hw("cpu 8")))]);
        })
        .await;
        assert!(matches!(result, Err(X::Defer(_))));
        assert_eq!(a.probes.lock().unwrap().ticket(host), Some(newer.get()));
        assert!(!fresh(&a, host));
        let keys = [host.to_string()];
        publish_probe_results(
            &a,
            &keys,
            vec![newer.get()],
            vec![(true, Some(hw("cpu 16")))],
        );
        assert!(need_once(&a, &[host]).await.is_ok());
        assert_eq!(a.lv.lock().unwrap().hst[host]["cpu"], 16.0);
        a.probes.lock().unwrap().invalidate(host);
        a.probe_failures.lock().unwrap().remove(host);
    }

    #[test]
    fn duplicate_numeric_samples_are_unavailable() {
        for sample in [
            "cpu 8\ncpu 64",
            "mem 16000 100\nmem 16000 8000",
            "temp invalid\ntemp 50",
            "temp 50\ntemp invalid",
            "load 1\nload 2",
            "disk 100 20\ndisk 100 90",
        ] {
            assert!(hw(sample)["t"].is_null());
        }
        assert!(hw("cpu 8\nload 1\nmem 16000 8000")["t"].is_i64());
    }

    #[test]
    fn malformed_numeric_samples_are_not_reinterpreted() {
        let v = hw("cpu 8 bad\nload NaN\ntemp 50 90\nmem 16000 invalid 8000\ndisk inf 100");
        for key in ["cpu", "load", "temp", "mem", "disk"] {
            assert!(v[key].is_null());
        }
        assert_eq!(v["pressure_invalid"], true);
        let valid = hw("cpu 8\nload 1.5\nmem 16000 8000");
        assert!(valid["pressure_invalid"].is_null());
        assert_eq!(valid["cpu"], 8.0);
        assert_eq!(valid["load"], 1.5);
        assert_eq!(valid["mem"][1], 8000.0);
    }

    #[test]
    fn malformed_optional_pressure_is_distinct_from_absence() {
        for reading in [
            "temp bad",
            "temp 50 90",
            "temp NaN",
            "disk",
            "disk 100",
            "disk inf 20",
        ] {
            let sample = hw(&format!("cpu 8\nload 1\nmem 16000 8000\n{reading}"));
            assert_eq!(sample["pressure_invalid"], true, "{reading}");
            assert_eq!(sample["cpu"], 8.0);
            assert!(sample["temp"].is_null());
            assert!(sample["disk"].is_null());
        }
        let sample = hw("cpu 8\nload 1\nmem 16000 8000");
        assert!(sample["pressure_invalid"].is_null());
    }

    #[test]
    fn conflicting_gpu_rows_preserve_highest_temperature_without_false_vram() {
        let cool = "gpu 0,8192,1024,55,23";
        let hot = "gpu 0,8192,4096,96,99";
        for (first, second) in [(cool, hot), (hot, cool)] {
            let sample = hw(&format!("cpu 8\n{first}\n{second}\ngpu 1,16384,8192,60,99"));
            assert_eq!(sample["pressure_invalid"], true);
            let gpu = sample["gpu"].as_array().unwrap();
            assert_eq!(gpu.len(), 2);
            assert_eq!(gpu[0]["temperature_c"], 96.0);
            assert!(gpu[0]["vram_total_mib"].is_null());
            assert!(gpu[0]["vram_used_mib"].is_null());
            assert!(gpu[0]["utilization_percent"].is_null());
            assert_eq!(gpu[1]["vram_used_mib"], 8192);
        }
    }

    #[test]
    fn gpu_metrics_are_optional_bounded_and_per_device() {
        let v = hw("cpu 8\ngpu 0,8192,1024,55,23\ngpu 1,16384,8192,N/A,99\ngpu 0,8192,1024,55,23");
        assert!(v["pressure_invalid"].is_null());
        let gpu = v["gpu"].as_array().unwrap();
        assert_eq!(gpu.len(), 2);
        assert_eq!(gpu[0]["vram_used_mib"], 1024);
        assert_eq!(gpu[1]["temperature_c"], serde_json::Value::Null);
        assert_eq!(gpu[1]["vram_total_mib"], 16384);
        assert!(hw("cpu 8\ngpu 0,N/A,N/A,N/A,N/A")["gpu"].is_null());
        let invalid = gpu_sample("0,1024,2048,999,101");
        assert!(invalid.is_none());
        assert!(gpu_sample("no GPU").is_none());
    }
}
