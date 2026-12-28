use super::*;
use std::sync::Arc;

pub(crate) fn workspace() -> (Ax, Rn, crate::test_support::TempDirGuard) {
    let dir = std::env::temp_dir().join(format!("ao-mcp-check-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&dir).unwrap();
    let guard = crate::test_support::TempDirGuard::new(dir.clone());
    let db = crate::db::Db::mem();
    db.run("insert into hs(id,on_) values('local',1)", crate::pa![]);
    let a = Arc::new(crate::app::App::new(db, dir.clone(), 1, "fixture".into()));
    let rn = Rn {
        h: "local".into(),
        dir: dir.display().to_string(),
        ..Default::default()
    };
    (a, rn, guard)
}

#[tokio::test]
async fn malformed_tools_preserve_workspace_and_valid_empty_text_is_explicit() {
    let (a, rn, _cleanup) = workspace();
    let path = a.dd.join("existing");
    std::fs::write(&path, "marker").unwrap();
    let token = "a".repeat(64);
    a.runs
        .lock()
        .unwrap()
        .insert(session_id(&token).unwrap(), rn);
    let invoke = |name: &str, args: Value| {
        let message = json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":name,"arguments":args}});
        let a = a.clone();
        let token = token.clone();
        async move { handle(&a, &token, &message).await }
    };
    for (name, args) in [
        ("write", json!({"path":"existing"})),
        ("write", json!({"path":"existing","text":false})),
        (
            "write",
            json!({"path":"existing","text":"other","ignored":true}),
        ),
        ("edit", json!({"path":"existing","old":"marker"})),
        (
            "edit",
            json!({"path":"existing","old":"marker","new":"","all":1}),
        ),
        ("ls", json!([])),
        ("ls", json!({"path":false})),
        ("read", json!({"path":"existing","from":u64::MAX})),
        ("read", json!({"path":"existing","from":-1})),
        ("sh", json!({"cmd":"echo bad > existing","min":"1"})),
    ] {
        let reply = invoke(name, args).await;
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "marker", "{name}");
        assert_eq!(reply["result"]["isError"], true, "{reply}");
    }
    let valid = invoke("edit", json!({"path":"existing","old":"marker","new":"ok"})).await;
    assert_eq!(
        valid["result"]["content"][0]["text"], "replaced 1",
        "{valid}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "ok");
    let empty = invoke("write", json!({"path":"existing","text":""})).await;
    assert_eq!(empty["result"]["content"][0]["text"], "ok", "{empty}");
    assert_eq!(std::fs::read(&path).unwrap(), b"");
}

#[tokio::test]
async fn editing_an_input_larger_than_the_log_tail_preserves_the_full_file() {
    let (a, rn, _cleanup) = workspace();
    let path = a.dd.join("existing");
    let start = "retained ".repeat(65_536);
    std::fs::write(&path, format!("{start}original")).unwrap();
    let reply = call(
        &a,
        &rn,
        "edit",
        &json!({"path":"existing","old":"original","new":"updated"}),
    )
    .await;
    assert_eq!(reply.as_deref(), Ok("replaced 1"));
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!("{start}updated")
    );
}
