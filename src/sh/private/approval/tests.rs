use super::*;
use crate::{service_file::Temporary, test_support::protected_directory};
use ed25519_dalek::{Signer, SigningKey};
use serde_json::json;

fn data(pin: &Image, at: u64) -> Value {
    let payload = pin.1.clone().unwrap_or_else(|| Payload {
        arch: "amd64".into(),
        layers: json!([format!("sha256:{}", "a".repeat(64))]),
    });
    json!({
        "format": FORMAT,"repository":"croquete1/ApolloOffice",
        "image_id":pin.0,"architecture":payload.arch,"layers":payload.layers,
        "worker_tools":inspect::REVISION,"config":format!("sha256:{}", "b".repeat(64)),
        "archive_sha256":"c".repeat(64),"trivy_result_sha256":"d".repeat(64),
        "independent_sha256":"e".repeat(64),
        "trivy":{"CRITICAL":0,"HIGH":0,"MEDIUM":3,"LOW":5},
        "rust":{"cargo":324,"fnm":259,"pnpm":651},
        "review_required":[],"unclassified":[],"worker_security_passed":true,
        "production_authorized":false,
        "checked_at":at,"trivy_updated":at-300,"trivy_next":at+3600,
        "rustsec_updated":at-600,"osv_modified":at-400
    })
}

fn signed(key: &SigningKey, text: &str) -> String {
    let engine = base64::engine::general_purpose::STANDARD;
    json!({"statement":engine.encode(text.as_bytes()), "signature":engine.encode(key.sign(text.as_bytes()).to_bytes())}).to_string()
}

fn public(key: &SigningKey) -> String {
    hex::encode(key.verifying_key().as_bytes())
}

fn install(pin: Image, key: &SigningKey, at: u64) -> Permit {
    let (root, guard) = protected_directory();
    let path = root.join("worker-approval.json");
    Temporary::write(&path, &signed(key, &data(&pin, at).to_string()))
        .unwrap()
        .persist()
        .unwrap();
    let mut permit = Permit::open(pin, path, public(key)).unwrap();
    permit._root = Some(guard);
    permit
}

// The Docker fixture is not a security scan. Its synthetic, test-only key
// exercises all production admission checks and cannot authorize a service.
pub(in crate::sh::private) fn fixture(pin: Image) -> Permit {
    install(
        pin,
        &SigningKey::from_bytes(&rand::random()),
        now().unwrap(),
    )
}

impl Permit {
    pub(crate) fn revoke_fixture(&self) {
        assert!(self._root.is_some());
        std::fs::remove_file(&self.path).unwrap();
    }
}

fn image() -> Image {
    Image::parse(format!("sha256:{}", "1".repeat(64))).unwrap()
}

#[cfg(any(windows, target_os = "linux"))]
#[test]
fn offline_observations_require_the_exact_signed_worker_at_both_instants() {
    let key = SigningKey::from_bytes(&rand::random());
    let pk = public(&key);
    let at = 100_000;
    let pin = image();
    let raw = signed(&key, &data(&pin, at).to_string());
    let (_, _, window) = validate(&raw, Some(&pk), &pin, at).unwrap();
    let proof = inventory(&raw, &window);
    let info = super::super::engine::Engine {
        cpus: 2,
        memory: 7 * 1024 * 1024 * 1024,
        architecture: "amd64",
        kernel: "6.14.4".into(),
        version: "29.0.1".into(),
    };
    let docker = super::super::engine_report(info, Some(&pin));
    let check = |description: &Value, record: &Value, seen, now| {
        check_observation(&raw, &pk, description, record, seen, now)
    };
    assert!(check(&docker, &proof, at, at).is_ok());
    assert!(check(&docker, &proof, at, window.until - 1).is_ok());
    for (seen, now) in [
        (at - 1, at),
        (at + 1, at),
        (at, window.until),
        (u64::MAX, at),
    ] {
        assert!(check(&docker, &proof, seen, now).is_err());
    }
    for (field, wrong) in [
        ("extra", Value::Null),
        ("architecture", json!("arm64")),
        ("image_id", json!(format!("sha256:{}", "9".repeat(64)))),
        ("worker_tools", json!("stale")),
        ("cgroup_version", json!(1)),
        ("seccomp", json!("custom")),
        ("cpus", json!(0)),
        ("memory_bytes", json!(7 * 1024_i64 * 1024 * 1024 - 1)),
        ("docker_server", json!("external")),
        ("linux_kernel", json!("")),
    ] {
        let mut changed = docker.clone();
        changed[field] = wrong;
        assert!(check(&changed, &proof, at, at).is_err(), "{field}");
    }
    for field in ["approval_sha256", "checked_at", "expires_at"] {
        let mut changed = proof.clone();
        changed[field] = Value::Null;
        assert!(check(&docker, &changed, at, at).is_err(), "{field}");
    }
    let rotated = format!("{raw}\n");
    assert!(check_observation(&rotated, &pk, &docker, &proof, at, at).is_err());
    assert!(check(&docker, &proof, at, at).is_ok());
}

#[test]
fn signed_worker_evidence_never_allows_blockers_or_incomplete_scans() {
    let key = SigningKey::from_bytes(&rand::random());
    let pk = public(&key);
    let at = now().unwrap();
    let pin = image();
    let good = data(&pin, at);
    let raw = signed(&key, &good.to_string());
    let check = |body: &str| validate(body, Some(&pk), &pin, at);
    assert_eq!(check(&raw).unwrap().0, good.to_string());
    assert!(check(&good.to_string()).is_err());
    assert!(check(&signed(
        &SigningKey::from_bytes(&rand::random()),
        &good.to_string()
    ))
    .is_err());
    assert!(check(&signed(
        &key,
        &format!("{{\"format\":\"{FORMAT}\",{}", &good.to_string()[1..])
    ))
    .is_err());
    assert!(check(&format!("{{\"signature\":\"\",{}", &raw[1..])).is_err());
    for (field, wrong) in [
        ("/format", json!("apollo-office.private/v1")),
        ("/repository", json!("other/name")),
        ("/image_id", json!(format!("sha256:{}", "2".repeat(64)))),
        ("/config", json!("worker:latest")),
        ("/layers", json!([])),
        ("/architecture", json!("x86")),
        ("/worker_tools", json!("yesterday")),
        ("/archive_sha256", json!("0".repeat(64))),
        ("/independent_sha256", good["trivy_result_sha256"].clone()),
        ("/trivy/HIGH", json!(1)),
        ("/trivy/CRITICAL", json!(1)),
        ("/trivy/LOW", json!(false)),
        ("/rust/cargo", json!(0)),
        ("/review_required", json!(["CVE-2023-5574"])),
        ("/unclassified", json!(["unknown"])),
        ("/worker_security_passed", json!(false)),
        ("/production_authorized", json!(true)),
        ("/trivy_next", json!(at)),
        ("/checked_at", json!(at + 1)),
        ("/osv_modified", json!(at - DAY)),
        ("/trivy_updated", json!(at - DAY)),
        ("/rustsec_updated", json!(at - 7 * DAY)),
        ("/rustsec_updated", json!(u64::MAX)),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(field).unwrap() = wrong;
        assert!(check(&signed(&key, &bad.to_string())).is_err(), "{field}");
    }
    for field in good.as_object().unwrap().keys() {
        let mut missing = good.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            check(&signed(&key, &missing.to_string())).is_err(),
            "{field}"
        );
    }
    assert!(validate(&raw, Some(&pk), &pin, at + 3599).is_ok());
    assert!(validate(&raw, Some(&pk), &pin, at + 3600).is_err());
}

#[test]
fn live_renewal_binds_the_signed_layers_and_refuses_regression_or_loss() {
    let key = SigningKey::from_bytes(&rand::random());
    let at = now().unwrap();
    let permit = install(image(), &key, at - 10);
    let replace = |data: &Value| {
        std::fs::remove_file(&permit.path).unwrap();
        Temporary::write(&permit.path, &signed(&key, &data.to_string()))
            .unwrap()
            .persist()
            .unwrap();
    };
    let renewed = data(&permit.image, at);
    assert!(permit.current().is_ok());
    replace(&renewed);
    assert!(permit.current().is_ok());
    let mut wrong = renewed.clone();
    wrong["layers"] = json!([format!("sha256:{}", "f".repeat(64))]);
    replace(&wrong);
    assert!(permit.current().is_err());
    wrong = renewed.clone();
    wrong["architecture"] = json!("arm64");
    replace(&wrong);
    assert!(permit.current().is_err());
    replace(&data(&permit.image, at - 10));
    assert!(permit.current().is_err());
    replace(&renewed);
    assert!(permit.current().is_ok());
    std::fs::remove_file(&permit.path).unwrap();
    assert!(permit.current().is_err());
}
