use super::*;
use crate::{
    coordination::tests::two_installations, routing::FREE, service_file::Temporary,
    test_support::TempDirGuard,
};
use serde_json::json;
use std::sync::Arc;

pub(crate) struct Fixture {
    pub(crate) root: PathBuf,
    _cleanup: TempDirGuard,
}

impl Fixture {
    pub(crate) fn new(a: &mut Ax) -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("apollo-policy-{:032x}", rand::random::<u128>()));
        #[cfg(windows)]
        let root = std::env::temp_dir().join(root.file_name().unwrap());
        #[cfg(windows)]
        crate::windows_storage::prepare(&root, true).unwrap();
        #[cfg(unix)]
        crate::service_file::directory(&root, true).unwrap();
        let _cleanup = TempDirGuard::new(root.clone());
        let app = Arc::get_mut(a).unwrap();
        app.dd = root.join("data");
        crate::service_file::directory(&app.dd, true).unwrap();
        app.provider_files = Files {
            providers: Some(root.join("policy.json")),
            free: Some(root.join("free.json")),
        };
        Self { root, _cleanup }
    }

    pub(crate) fn free_rows() -> Value {
        let rows: Vec<_> = FREE
            .iter()
            .map(|md| {
                let (id, model) = prov::parse(md);
                json!({"provider":id,"model":model,"base_url":prov::pv(id).unwrap().base,
                "billing_disabled_verified":true,"tool_calling_verified":true,
                "user_approved_free_only":true,"expires_at":crate::db::now()/1000+3600})
            })
            .collect();
        json!({"providers":rows})
    }

    pub(crate) fn write(&self, file: &str, body: &Value) {
        let file = self.root.join(file);
        if file.exists() {
            std::fs::remove_file(&file).unwrap();
        }
        Temporary::write(&file, &body.to_string())
            .unwrap()
            .persist()
            .unwrap();
    }
}

fn policy(a: &Ax) -> Value {
    json!({"version":1,"instance":a.coordinator.as_ref().unwrap().instance(),
    "expires_at":crate::db::now()/1000+3600,"providers":[
        {"provider":"cc","model":"sonnet","access":"subscription"},
        {"provider":"codex","model":"","access":"subscription"},
        {"provider":"openai","model":"gpt-5.5","access":"api"},
        {"provider":"nvidia","model":"nvidia/nemotron-3-super-120b-a12b","access":"free"}
    ]})
}

#[test]
fn private_routes_bind_the_operator_file_to_one_installation_and_exact_model() {
    let ((mut a, _), (mut other, _)) = two_installations();
    let fixture = Fixture::new(&mut a);
    let valid = policy(&a);
    let _peer = Fixture::new(&mut other);
    Arc::get_mut(&mut other).unwrap().provider_files.providers = a.provider_files.providers.clone();
    fixture.write("policy.json", &valid);
    assert!(validate(&other, "cc:sonnet").is_err());
    for model in ["cc:sonnet", "sonnet", "codex:", "openai:gpt-5.5"] {
        validate(&a, model).unwrap();
    }
    for model in [
        "cc",
        "unknown:sonnet",
        "codex:other",
        "openai:gpt-5.5 ",
        "openai:other",
        FREE[0],
    ] {
        assert!(validate(&a, model).is_err(), "{model}");
    }
    assert_eq!(models(&a, "cc"), ["sonnet"]);
    a.db.ks(
        "set",
        &json!({"prov":{"openai":{"base":"https://endpoint.invalid"}}}),
    );
    assert!(validate(&a, "openai:gpt-5.5").is_err());
    assert!(models(&a, "openai").is_empty());
    a.db.ks("set", &json!({"prov":{"openai":{"base":42}}}));
    assert!(validate(&a, "openai:gpt-5.5").is_err());
    a.db.ks("set", &json!({"free_first":true}));
    validate(&a, "cc:sonnet").unwrap();
    assert!(validate(&a, "openai:gpt-5.5").is_err());
    a.db.ks("set", &json!({}));
    validate(&a, "openai:gpt-5.5").unwrap();
    a.db.run(
        "update kv set v='{\"md\":{},\"md\":{}}' where k='set'",
        vec![],
    );
    assert!(validate(&a, "openai:gpt-5.5").is_err());
}

#[test]
fn policy_rejects_malformed_duplicate_or_restored_approvals() {
    let ((mut a, _), _) = two_installations();
    let fixture = Fixture::new(&mut a);
    let valid = policy(&a);
    let path = fixture.root.join("policy.json");
    for (field, values) in [
        ("version", vec![json!(0), json!(2), json!(1.5)]),
        ("instance", vec![json!(null), json!(""), json!(false)]),
        (
            "expires_at",
            vec![
                json!(0),
                json!(-1),
                json!(crate::db::now() / 1000),
                json!(crate::db::now()),
                json!(u64::MAX),
                json!(1e40),
            ],
        ),
        (
            "providers",
            vec![
                json!({}),
                json!([null]),
                json!([valid["providers"][0], valid["providers"][0]]),
            ],
        ),
        ("wildcard", vec![json!(true)]),
    ] {
        for value in values {
            let mut bad = valid.clone();
            bad[field] = value;
            fixture.write("policy.json", &bad);
            assert!(validate(&a, "cc:sonnet").is_err(), "{field}");
        }
    }
    for (field, value) in [
        ("provider", "unknown"),
        ("access", "api"),
        ("model", "-m"),
        ("model", "../config"),
        ("model", "a//b"),
        ("model", "other:thing"),
        ("model", "QwEn3"),
        ("model", "*"),
    ] {
        let mut bad = valid.clone();
        bad["providers"][0][field] = json!(value);
        fixture.write("policy.json", &bad);
        assert!(validate(&a, "codex:").is_err(), "{field} {value}");
    }
    fixture.write("policy.json", &valid);
    let duplicate = valid
        .to_string()
        .replacen("\"version\":1", "\"version\":0,\"version\":1", 1);
    std::fs::write(&path, duplicate).unwrap();
    assert!(validate(&a, "cc:sonnet").is_err());
    std::fs::write(
        &path,
        format!("{}{}", valid, " ".repeat(MAX_BYTES as usize)),
    )
    .unwrap();
    assert!(validate(&a, "cc:sonnet").is_err());
    fixture.write("policy.json", &valid);
    let inside = a.dd.join("copy.json");
    Temporary::write(&inside, &valid.to_string())
        .unwrap()
        .persist()
        .unwrap();
    Arc::get_mut(&mut a).unwrap().provider_files.providers = Some(inside);
    assert!(validate(&a, "cc:sonnet").is_err());
    Arc::get_mut(&mut a).unwrap().provider_files.providers = Some(path.clone());
    validate(&a, "cc:sonnet").unwrap();
    std::fs::hard_link(&path, fixture.root.join("alias")).unwrap();
    assert!(validate(&a, "cc:sonnet").is_err());
    std::fs::remove_file(fixture.root.join("alias")).unwrap();
    validate(&a, "cc:sonnet").unwrap();
    std::fs::remove_file(path).unwrap();
    assert!(validate(&a, "cc:sonnet").is_err());
}

#[test]
fn free_approvals_are_independent_strict_and_revalidated_without_free_first() {
    let ((mut a, _), _) = two_installations();
    let fixture = Fixture::new(&mut a);
    let valid = Fixture::free_rows();
    fixture.write("free.json", &valid);
    assert!(validate(&a, FREE[0]).is_err());
    fixture.write("policy.json", &policy(&a));
    validate(&a, FREE[0]).unwrap();
    assert!(validate(&a, FREE[1]).is_err());
    for (key, value) in [
        ("provider", json!("groq")),
        ("base_url", json!("https://other.invalid")),
        ("model", json!("other")),
        ("billing_disabled_verified", json!(false)),
        ("tool_calling_verified", json!(false)),
        ("user_approved_free_only", json!(1)),
        ("expires_at", json!(crate::db::now())),
        ("expires_at", json!(u64::MAX)),
        ("expires_at", json!(1e40)),
        ("expires_at", json!(crate::db::now() / 1000)),
    ] {
        let mut bad = valid.clone();
        bad["providers"][0][key] = value;
        fixture.write("free.json", &bad);
        assert!(validate(&a, FREE[0]).is_err(), "{key}");
    }
    let mut bad = valid.clone();
    bad["providers"][1] = bad["providers"][0].clone();
    bad["providers"][1]["user_approved_free_only"] = json!(false);
    fixture.write("free.json", &bad);
    assert!(validate(&a, FREE[0]).is_err());
    let duplicate = valid.to_string().replacen(
        "\"billing_disabled_verified\":true",
        "\"billing_disabled_verified\":false,\"billing_disabled_verified\":true",
        1,
    );
    std::fs::write(fixture.root.join("free.json"), duplicate).unwrap();
    assert!(validate(&a, FREE[0]).is_err());
    fixture.write("free.json", &valid);
    validate(&a, FREE[0]).unwrap();
}
