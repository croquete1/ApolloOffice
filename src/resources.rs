//! Opt-in limits on new work, never termination of existing jobs.
use crate::app::App;
use serde_json::{json, Value};

pub const PROFILES: [&str; 5] = ["manual", "economic", "balanced", "performance", "night"];

fn profile(settings: &Value) -> &str {
    settings["resource_profile"]
        .as_str()
        .filter(|p| PROFILES.contains(p))
        .unwrap_or("manual")
}

fn telemetry_fresh(telemetry: &Value, at: i64) -> bool {
    telemetry["t"]
        .as_i64()
        .is_some_and(|t| t > 0 && t <= at && at.saturating_sub(t) <= 180_000)
}

fn capacity(profile: &str, configured: i64, telemetry: &Value, at: i64) -> (i64, &'static str) {
    let configured = configured.max(0);
    let nominal = match profile {
        "economic" => configured / 2 + configured % 2,
        "night" => configured.min(1),
        _ => configured,
    };
    if profile == "manual" {
        return (nominal, "manual");
    }
    if !telemetry_fresh(telemetry, at) {
        return (nominal.min(1), "telemetry_unavailable");
    }
    let memory = telemetry["mem"].as_array().and_then(|values| {
        if values.len() != 2 {
            return None;
        }
        let total = values[0].as_f64()?;
        let free = values[1].as_f64()?;
        (total.is_finite() && free.is_finite() && total > 0.0 && free >= 0.0 && free <= total)
            .then_some((total, free))
    });
    let cpu_temp = telemetry["temp"]
        .as_f64()
        .filter(|v| (0.0..=130.0).contains(v));
    // GPU sensors are optional (net.rs reports them only when nvidia-smi
    // answers). When present, the hottest valid device shares the ceilings.
    let gpu_temp = telemetry["gpu"].as_array().and_then(|gpus| {
        gpus.iter()
            .filter_map(|g| g["temperature_c"].as_f64())
            .filter(|v| (0.0..=130.0).contains(v))
            .reduce(f64::max)
    });
    let temp = match (cpu_temp, gpu_temp) {
        (Some(c), Some(g)) => Some(c.max(g)),
        (c, g) => c.or(g),
    };
    // Worker probes report filesystem capacity in whole GiB. A zero free
    // sample means less than 1 GiB remains, not necessarily exactly zero.
    let disk = telemetry["disk"].as_array().and_then(|values| {
        if values.len() != 2 {
            return None;
        }
        let total = values[0].as_f64()?;
        let free = values[1].as_f64()?;
        (total.is_finite() && free.is_finite() && total > 0.0 && free >= 0.0 && free <= total)
            .then_some(free)
    });
    if temp.is_some_and(|v| v >= 95.0) || memory.is_some_and(|(t, f)| f < (t * 0.05).max(256.0)) {
        return (0, "critical_pressure");
    }
    if disk.is_some_and(|free| free < 1.0) {
        return (0, "disk_critical");
    }
    if disk.is_some_and(|free| free < 5.0) {
        return (nominal.min(1), "disk_pressure");
    }
    if temp.is_some_and(|v| v >= 85.0) || memory.is_some_and(|(t, f)| f < (t * 0.15).max(768.0)) {
        return (nominal.min(1), "memory_or_temperature");
    }
    let cpu = telemetry["cpu"]
        .as_f64()
        .filter(|v| v.is_finite() && *v > 0.0);
    let load = telemetry["load"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0);
    if cpu.zip(load).is_some_and(|(c, l)| l >= c * 1.25) {
        return (nominal.min(1), "cpu_load");
    }
    if memory.is_none() || cpu.is_none() || load.is_none() {
        return (nominal.min(1), "telemetry_incomplete");
    }
    // Optional sensors may be absent on supported hosts. An explicitly
    // malformed observation is different: do not infer full headroom from it.
    if telemetry["pressure_invalid"] == true
        || (!telemetry["disk"].is_null() && disk.is_none())
        || (!telemetry["temp"].is_null() && cpu_temp.is_none())
    {
        return (nominal.min(1), "telemetry_invalid");
    }
    // Balanced leaves headroom for interactive work before hard pressure.
    // Performance may use the configured ceiling until the shared hard limits.
    if profile == "balanced"
        && (cpu.zip(load).is_some_and(|(c, l)| l >= c * 0.8)
            || memory.is_some_and(|(t, f)| f < t * 0.25)
            || temp.is_some_and(|v| v >= 78.0))
    {
        return (nominal / 2 + nominal % 2, "balanced_headroom");
    }
    (nominal, "profile")
}

pub fn host_capacity(a: &App, host: &str, configured: i64) -> (i64, &'static str) {
    let settings = a.set();
    let p = profile(&settings);
    let telemetry =
        a.lv.lock()
            .unwrap()
            .hst
            .get(host)
            .cloned()
            .unwrap_or(Value::Null);
    capacity(p, configured, &telemetry, crate::db::now())
}

/// Restartable CI may defer under critical pressure. Existing non-restartable
/// work must retain one slot to finish safely without deadlocking its lane.
pub fn ci_capacity(a: &App, host: &str, configured: i64, restartable: bool) -> i64 {
    let configured = configured.clamp(1, 8);
    let (cap, _) = host_capacity(a, host, configured);
    if restartable {
        cap
    } else {
        cap.max(1)
    }
}

pub fn hunter_cap(a: &App, configured: i64) -> i64 {
    hunter_cap_for_profile(profile(&a.set()), configured)
}

fn hunter_cap_for_profile(profile: &str, configured: i64) -> i64 {
    match profile {
        "night" => 0,
        "economic" => configured.min(1),
        _ => configured,
    }
}

/// Reports observed capacity, not a promise that a task will pass every gate.
#[cfg(test)]
pub fn status(a: &App) -> Value {
    let hosts = crate::sh::hosts(a);
    let telemetry_snapshot = {
        let live = a.lv.lock().unwrap();
        json!(live.hst)
    };
    status_with_hosts(a, &hosts, &telemetry_snapshot)
}

#[derive(Clone, Debug, Default)]
pub(crate) struct HostCapacitySnapshot {
    effective_lanes_by_host: std::collections::HashMap<String, i64>,
}

impl HostCapacitySnapshot {
    pub(crate) fn effective_lanes(&self, host: &str) -> i64 {
        self.effective_lanes_by_host
            .get(host)
            .copied()
            .unwrap_or(0)
    }
}

/// Reports observed capacity, not a promise that a task will pass every gate.
#[cfg(test)]
pub fn status(a: &App) -> Value {
    let hosts = crate::sh::hosts(a);
    let telemetry_snapshot = {
        let live = a.lv.lock().unwrap();
        json!(live.hst)
    };
    status_with_hosts(a, &hosts, &telemetry_snapshot)
}

pub(crate) fn status_with_hosts(
    a: &App,
    hosts: &[crate::sh::Ho],
    telemetry_snapshot: &Value,
) -> Value {
    status_with_hosts_and_capacity_snapshot(a, hosts, telemetry_snapshot).0
}

pub(crate) fn status_with_hosts_and_capacity_snapshot(
    a: &App,
    hosts: &[crate::sh::Ho],
    telemetry_snapshot: &Value,
) -> (Value, HostCapacitySnapshot) {
    let settings = a.set();
    let p = profile(&settings);
    let active = a.act.lock().unwrap().clone();
    let ci_active = a.sem.lock().unwrap().clone();
    let at = crate::db::now();
    let mut effective_lanes_by_host =
        std::collections::HashMap::with_capacity(hosts.len());
    let host_status = hosts
        .iter()
        .map(|h| {
            let telemetry = telemetry_snapshot.get(&h.id).unwrap_or(&Value::Null);
            let (cap, reason) = capacity(p, h.ln, telemetry, at);
            let effective_lanes = if h.on { cap } else { 0 };
            effective_lanes_by_host.insert(h.id.clone(), effective_lanes);
            let (ci_cap, _) = capacity(p, h.ci.clamp(1, 8), telemetry, at);
            let running = active
                .iter()
                .filter(|s| {
                    s.split_once(' ')
                        .is_some_and(|(_, host)| host == h.id.as_str())
                })
                .count();
            let fresh = telemetry_fresh(telemetry, at);
            json!({"id":h.id,"enabled":h.on,"configured_lanes":h.ln,
            "effective_lanes":effective_lanes,"active":running,"reason":reason,
            "configured_ci":h.ci,"effective_ci":if h.on {ci_cap} else {0},
            "completion_ci_floor":if h.on {ci_cap.max(1)} else {0},
            "active_ci":ci_active.get(&h.id).copied().unwrap_or(0),
            "gpu":if fresh {telemetry["gpu"].clone()} else {Value::Null},
            "telemetry_fresh":fresh})
        })
        .collect::<Vec<_>>();
    let status = json!({"profile":p,"hosts":host_status,"hunter_cap":hunter_cap_for_profile(p,settings["hunters"].as_i64().unwrap_or(2).clamp(0,12))});
    (
        status,
        HostCapacitySnapshot {
            effective_lanes_by_host,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_with_reused_host_inventory_matches_database_read() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into hs(id,ln,ci,dk,on_) values('local',2,1,0,1),('docker',4,2,1,1)",
            vec![],
        );
        let a = std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ));
        a.db.ks("set", &json!({"resource_profile":"economic","hunters":3}));
        a.lv.lock().unwrap().hst.insert(
            "local".into(),
            json!({"t":crate::db::now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60}),
        );

        let hosts = crate::sh::hosts(&a);
        let telemetry_snapshot = json!(a.lv.lock().unwrap().hst);
        assert_eq!(
            status(&a),
            status_with_hosts(&a, &hosts, &telemetry_snapshot)
        );
    }

    #[test]
    fn host_capacity_snapshot_matches_status_and_survives_live_changes() {
        let db = crate::db::Db::mem();
        db.run("insert into hs(id,ln,ci,on_) values('local',4,1,1)", vec![]);
        let a = std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ));
        a.db.ks("set", &json!({"resource_profile":"performance"}));
        a.lv.lock().unwrap().hst.insert(
            "local".into(),
            json!({"t":crate::db::now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60}),
        );
        let hosts = crate::sh::hosts(&a);
        let telemetry_snapshot = json!(a.lv.lock().unwrap().hst);
        let (status, capacity_snapshot) =
            status_with_hosts_and_capacity_snapshot(&a, &hosts, &telemetry_snapshot);

        assert_eq!(status["hosts"][0]["effective_lanes"], 4);
        assert_eq!(capacity_snapshot.effective_lanes("local"), 4);
        assert_eq!(capacity_snapshot.effective_lanes("missing"), 0);

        a.db.ks("set", &json!({"resource_profile":"night"}));
        assert_eq!(host_capacity(&a, "local", 4).0, 1);
        assert_eq!(capacity_snapshot.effective_lanes("local"), 4);
    }

    #[test]
    fn night_and_pressure_limit_only_new_admissions() {
        let db = crate::db::Db::mem();
        db.run(
            "insert into rp(full,ci) values('o/a','true'),('o/b','true'),('o/c','true')",
            vec![],
        );
        db.run("insert into hs(id,ln,on_) values('local',4,1)", vec![]);
        let a = std::sync::Arc::new(App::new(
            db,
            std::env::temp_dir(),
            1,
            "apollo-office".into(),
        ));
        let first = a.db.jnew(
            "o/a",
            1,
            "fix",
            "one",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        let second = a.db.jnew(
            "o/b",
            2,
            "fix",
            "two",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        a.db.ks("set", &json!({"resource_profile":"night","hunters":5}));
        a.lv.lock().unwrap().hst.insert(
            "local".into(),
            json!({"t":crate::db::now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60}),
        );
        assert_eq!(hunter_cap(&a, 5), 0);
        assert!(crate::pipe::admit(&a, "o/a", "local", first));
        assert!(!crate::pipe::admit(&a, "o/b", "local", second));
        a.db.ks("set", &json!({"resource_profile":"performance"}));
        assert!(crate::pipe::admit(&a, "o/b", "local", second));
        a.lv.lock().unwrap().hst.get_mut("local").unwrap()["temp"] = json!(96);
        let third = a.db.jnew(
            "o/c",
            3,
            "fix",
            "three",
            "",
            "ready",
            "",
            json!({}),
            None,
            0.0,
        );
        assert!(!crate::pipe::admit(&a, "o/c", "local", third));
        assert_eq!(a.act.lock().unwrap().len(), 2);
        let pressure = status(&a);
        assert_eq!(pressure["hosts"][0]["effective_lanes"], 0);
        assert_eq!(pressure["hosts"][0]["effective_ci"], 0);
        assert_eq!(pressure["hosts"][0]["completion_ci_floor"], 1);

        // A stale sample cannot restore full capacity or evict active work.
        a.lv.lock().unwrap().hst.get_mut("local").unwrap()["t"] = json!(1);
        assert!(!crate::pipe::admit(&a, "o/c", "local", third));
        assert_eq!(a.act.lock().unwrap().len(), 2);
        let stale = status(&a);
        assert_eq!(stale["hosts"][0]["effective_lanes"], 1);
        assert_eq!(stale["hosts"][0]["reason"], "telemetry_unavailable");
        assert_eq!(stale["hosts"][0]["telemetry_fresh"], false);

        // Missing telemetry also restricts new work without dropping a lane.
        a.lv.lock().unwrap().hst.remove("local");
        assert!(!crate::pipe::admit(&a, "o/c", "local", third));
        assert_eq!(a.act.lock().unwrap().len(), 2);

        // Malformed or pressured samples cannot increase admitted work.
        let running = a.act.lock().unwrap().clone();
        let locked = a.lk.lock().unwrap().clone();
        for (field, value, reason) in [
            ("mem", json!([16000, 8000, 0]), "telemetry_incomplete"),
            ("mem", json!([16000, 100]), "critical_pressure"),
            ("load", json!(12), "cpu_load"),
            ("disk", json!([100, 0]), "disk_critical"),
            ("disk", json!([100, -1]), "telemetry_invalid"),
            ("temp", json!(131), "telemetry_invalid"),
        ] {
            let mut sample =
                json!({"t":crate::db::now(),"cpu":8,"load":0,"mem":[16000,8000],"temp":60});
            sample[field] = value;
            a.lv.lock().unwrap().hst.insert("local".into(), sample);
            assert!(!crate::pipe::admit(&a, "o/c", "local", third), "{field}");
            assert_eq!(*a.act.lock().unwrap(), running);
            assert_eq!(*a.lk.lock().unwrap(), locked);
            assert_eq!(a.db.jg(third).unwrap().st, "ready");
            assert_eq!(
                a.db.n(
                    "select count(*) from job_schedule where job=? and admitted_at>0",
                    crate::pa![third]
                ),
                0
            );
            assert_eq!(status(&a)["hosts"][0]["reason"], reason);
        }

        // Exercise the real transport parser, not only manually constructed
        // JSON. Invalid optional readings previously disappeared before the
        // admission gate could distinguish them from unsupported sensors.
        for (reading, expected, reason) in [
            ("temp invalid", 1, "telemetry_invalid"),
            ("temp 60 70", 1, "telemetry_invalid"),
            ("disk 100", 1, "telemetry_invalid"),
            ("disk NaN 20", 1, "telemetry_invalid"),
            (
                "gpu 0,8192,1024,60,10\ngpu 0,8192,2048,70,20",
                1,
                "telemetry_invalid",
            ),
            (
                "gpu 0,8192,1024,60,10\ngpu 0,8192,2048,96,20",
                0,
                "critical_pressure",
            ),
            (
                "gpu 0,8192,2048,96,20\ngpu 0,8192,1024,60,10",
                0,
                "critical_pressure",
            ),
            ("temp invalid\ndisk 100 0", 0, "disk_critical"),
        ] {
            let sample = crate::net::hw(&format!("cpu 8\nload 0\nmem 16000 8000\n{reading}"));
            a.lv.lock().unwrap().hst.insert("local".into(), sample);
            assert_eq!(host_capacity(&a, "local", 4), (expected, reason));
            assert_eq!(ci_capacity(&a, "local", 4, true), expected);
            assert_eq!(ci_capacity(&a, "local", 4, false), 1);
            assert!(!crate::pipe::admit(&a, "o/c", "local", third), "{reading}");
            assert_eq!(*a.act.lock().unwrap(), running);
            assert_eq!(*a.lk.lock().unwrap(), locked);
            assert_eq!(a.db.jg(third).unwrap().st, "ready");
            assert_eq!(
                a.db.n(
                    "select count(*) from job_schedule where job=? and admitted_at>0",
                    crate::pa![third]
                ),
                0
            );
            let diagnostic = status(&a);
            assert_eq!(diagnostic["hosts"][0]["effective_lanes"], expected);
            assert_eq!(diagnostic["hosts"][0]["effective_ci"], expected);
            assert_eq!(diagnostic["hosts"][0]["reason"], reason);
        }

        // Recovery uses the same scheduler admission path, without restart.
        // Unsupported optional sensors remain legitimate, unlike bad data.
        a.lv.lock().unwrap().hst.insert(
            "local".into(),
            crate::net::hw("cpu 8\nload 0\nmem 16000 8000"),
        );
        assert!(crate::pipe::admit(&a, "o/c", "local", third));
        assert_eq!(a.act.lock().unwrap().len(), 3);
        let recovered = status(&a);
        assert_eq!(recovered["hosts"][0]["effective_lanes"], 4);
        assert_eq!(recovered["hosts"][0]["active"], 3);
        assert_eq!(recovered["hosts"][0]["telemetry_fresh"], true);
    }

    #[test]
    fn optional_gpu_temperature_shares_the_ceilings_only_when_reported() {
        let at = 1_000_000;
        let base = json!({"t":at,"mem":[16000.0,12000.0],"cpu":8.0,"load":1.0,"temp":50.0});
        assert_eq!(capacity("performance", 4, &base, at), (4, "profile"));
        let with = |gpu: Value| {
            let mut t = base.clone();
            t["gpu"] = gpu;
            capacity("performance", 4, &t, at)
        };
        assert_eq!(
            with(json!([{"index":0,"temperature_c":60.0}])),
            (4, "profile")
        );
        assert_eq!(
            with(json!([{"index":0,"temperature_c":60.0},{"index":1,"temperature_c":88.0}])),
            (1, "memory_or_temperature")
        );
        assert_eq!(
            with(json!([{"index":0,"temperature_c":96.0}])),
            (0, "critical_pressure")
        );
        // Absent or unreadable GPU sensors never block nor relax limits.
        assert_eq!(
            with(json!([{"index":0,"temperature_c":null}])),
            (4, "profile")
        );
        assert_eq!(
            with(json!([{"index":0,"temperature_c":500.0}])),
            (4, "profile")
        );
        assert_eq!(with(json!("x")), (4, "profile"));
        // CPU pressure is never masked by a cool GPU.
        let mut hot = base.clone();
        hot["temp"] = json!(96.0);
        hot["gpu"] = json!([{"index":0,"temperature_c":40.0}]);
        assert_eq!(
            capacity("performance", 4, &hot, at),
            (0, "critical_pressure")
        );
    }

    #[test]
    fn ci_slots_follow_profile_without_blocking_nonrestartable_completion() {
        let db = crate::db::Db::mem();
        db.run("insert into hs(id,ln,ci,on_) values('local',4,4,1)", vec![]);
        let a = App::new(db, std::env::temp_dir(), 1, "apollo-office".into());
        a.db.ks("set", &json!({"resource_profile":"night"}));
        assert_eq!(ci_capacity(&a, "local", 4, true), 1);
        a.db.ks("set", &json!({"resource_profile":"performance"}));
        assert_eq!(ci_capacity(&a, "local", 4, true), 1);
        a.lv.lock().unwrap().hst.insert("local".into(),json!({"t":crate::db::now(),"cpu":8,"load":1,"mem":[16000,8000],"temp":96,"gpu":[{"index":0}]}));
        assert_eq!(ci_capacity(&a, "local", 4, true), 0);
        assert_eq!(ci_capacity(&a, "local", 4, false), 1);
        assert_eq!(status(&a)["hosts"][0]["effective_ci"], 0);
        a.db.ks("set", &json!({"resource_profile":"manual"}));
        assert_eq!(ci_capacity(&a, "local", 4, true), 4);
        a.lv.lock().unwrap().hst.get_mut("local").unwrap()["t"] = json!(1);
        assert!(status(&a)["hosts"][0]["gpu"].is_null());
    }

    #[test]
    fn profiles_respect_limits_and_unknown_telemetry() {
        let at = 1_000_000;
        let mut hw = json!({"t":at,"cpu":8,"load":2.0,"mem":[16000,8000],"temp":60});
        assert_eq!(capacity("manual", 8, &Value::Null, at).0, 8);
        assert_eq!(capacity("economic", 5, &hw, at).0, 3);
        assert_eq!(capacity("balanced", 5, &hw, at).0, 5);
        assert_eq!(capacity("performance", 5, &hw, at).0, 5);
        assert_eq!(capacity("night", 5, &hw, at).0, 1);
        assert_eq!(capacity("balanced", 5, &hw, at + 180_001).0, 1);
        hw["mem"][1] = json!(300);
        assert_eq!(capacity("balanced", 5, &hw, at).0, 0);
        hw["mem"][1] = json!(8000);
        hw["temp"] = json!(90);
        assert_eq!(capacity("performance", 5, &hw, at).0, 1);
        hw["temp"] = json!(96);
        assert_eq!(capacity("performance", 5, &hw, at).0, 0);
        assert_eq!(capacity("manual", 5, &hw, at).0, 5);
    }

    #[test]
    fn disk_pressure_limits_new_work_but_not_manual_or_completion() {
        let db = crate::db::Db::mem();
        let a = App::new(db, std::env::temp_dir(), 1, "apollo-office".into());
        a.db.ks("set", &json!({"resource_profile":"performance"}));
        a.lv.lock().unwrap().hst.insert(
            "local".into(),
            json!({"t":crate::db::now(),"cpu":8,"load":1,"mem":[16000,8000],"disk":[100,0]}),
        );
        assert_eq!(host_capacity(&a, "local", 4), (0, "disk_critical"));
        assert_eq!(ci_capacity(&a, "local", 4, true), 0);
        assert_eq!(ci_capacity(&a, "local", 4, false), 1);
        a.lv.lock().unwrap().hst.get_mut("local").unwrap()["disk"] = json!([100, 4]);
        assert_eq!(host_capacity(&a, "local", 4), (1, "disk_pressure"));
        a.lv.lock().unwrap().hst.get_mut("local").unwrap()["disk"] = json!([100, 5]);
        assert_eq!(host_capacity(&a, "local", 4), (4, "profile"));
        a.lv.lock().unwrap().hst.get_mut("local").unwrap()["disk"] = json!([100, 0]);
        a.db.ks("set", &json!({"resource_profile":"manual"}));
        assert_eq!(host_capacity(&a, "local", 4), (4, "manual"));
    }

    #[test]
    fn disk_limits_require_fresh_valid_telemetry() {
        let at = 1_000_000;
        let mut hw = json!({"t":at,"cpu":8,"load":1,"mem":[16000,8000],"disk":[100,0]});
        assert_eq!(capacity("performance", 4, &hw, at), (0, "disk_critical"));
        assert_eq!(
            capacity("performance", 4, &hw, at + 180_000),
            (0, "disk_critical")
        );
        assert_eq!(
            capacity("performance", 4, &hw, at + 180_001),
            (1, "telemetry_unavailable")
        );
        assert_eq!(
            capacity("performance", 4, &hw, at - 1),
            (1, "telemetry_unavailable")
        );
        hw["disk"] = Value::Null;
        assert_eq!(capacity("performance", 4, &hw, at), (4, "profile"));
        for invalid in [
            json!([100]),
            json!([100, 0, 0]),
            json!([0, 0]),
            json!([100, -1]),
            json!([100, 101]),
            json!([100, "0"]),
        ] {
            hw["disk"] = invalid;
            assert_eq!(
                capacity("performance", 4, &hw, at),
                (1, "telemetry_invalid")
            );
        }
        hw["disk"] = json!([100, 0]);
        hw["mem"][1] = json!(100);
        assert_eq!(
            capacity("performance", 4, &hw, at),
            (0, "critical_pressure")
        );
    }

    #[test]
    fn balanced_preserves_headroom_without_relaxing_hard_limits() {
        let at = 1_000_000;
        let mut hw = json!({"t":at,"cpu":8,"load":7,"mem":[16000,8000],"temp":60});
        assert_eq!(capacity("balanced", 5, &hw, at), (3, "balanced_headroom"));
        assert_eq!(capacity("performance", 5, &hw, at).0, 5);
        hw["load"] = json!(2);
        hw["mem"][1] = json!(3500);
        assert_eq!(capacity("balanced", 5, &hw, at).0, 3);
        hw["mem"][1] = json!(8000);
        hw["temp"] = json!(79);
        assert_eq!(capacity("balanced", 5, &hw, at).0, 3);
        assert_eq!(capacity("performance", 5, &hw, at).0, 5);
        hw["temp"] = json!(96);
        assert_eq!(capacity("balanced", 5, &hw, at).0, 0);
        assert_eq!(capacity("performance", 5, &hw, at).0, 0);
        assert_eq!(capacity("economic", i64::MAX, &hw, at).0, 0);
    }
}
