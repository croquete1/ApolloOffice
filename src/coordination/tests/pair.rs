//! Independent processes, files and HTTPS clients. The supervisor only
//! exchanges synthetic coordination requests, never application secrets.
use super::{install, ledger, Backend, Coordinator, Db, Fixture, Grant, A, B};
use crate::app::App;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, Read, Write};
use std::sync::Arc;

mod https;
mod supervisor;

const MARKER: &str = "APOLLO_PAIR ";
const LIMIT: u64 = 16384;
const LOST_RESPONSE: i32 = 76;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
enum Stage {
    Race,
    Access,
    LoseResponse,
    OtherOnline,
    Moved,
    Stale,
    Recover,
    Replay,
}

#[derive(Serialize, Deserialize)]
enum Query {
    Start,
    RunVerified,
    Http {
        method: String,
        path: String,
        data: Option<Value>,
    },
    Complete {
        granted: Vec<i64>,
        jobs: Vec<i64>,
    },
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Start { first: bool, stage: Stage },
    Http { status: u16, payload: Value },
    Partial(Value),
    Crash,
    Done,
}

fn exchange(query: Query) -> Reply {
    let line = serde_json::to_string(&query).unwrap();
    assert!(line.len() < LIMIT as usize - MARKER.len() - 2);
    {
        let mut output = std::io::stdout().lock();
        writeln!(output, "\n{MARKER}{line}").unwrap();
        output.flush().unwrap();
    }
    let mut raw = String::new();
    std::io::stdin()
        .lock()
        .take(LIMIT)
        .read_line(&mut raw)
        .unwrap();
    assert!(raw.ends_with('\n'));
    serde_json::from_str(&raw).unwrap()
}

fn tasks(stage: Stage, first: bool) -> &'static [i64] {
    match (stage, first) {
        (Stage::Race, true) => &[41, 42],
        (Stage::Race, false) => &[41, 43],
        (Stage::Access, true) => &[44],
        (Stage::Access, false) => &[45],
        (Stage::LoseResponse | Stage::Moved | Stage::Stale | Stage::Recover, true) => &[44],
        (Stage::OtherOnline, false) => &[44, 45],
        (Stage::Replay, _) => &[41, 42, 43, 44, 45],
        _ => panic!("invalid peer stage"),
    }
}

// This entry point only runs as a child of the mandatory test below.
#[tokio::test]
#[ignore = "spawned by simultaneous_action_claims_and_lost_response"]
async fn participant() {
    assert_eq!(std::env::var("APOLLO_PAIR_FIXTURE").as_deref(), Ok("1"));
    let Reply::Start { first, stage } = exchange(Query::Start) else {
        panic!("no supervisor")
    };
    let instance = if first { A } else { B };
    let root = std::env::current_dir().unwrap();
    assert_eq!(
        std::fs::read(root.join("fixture")).unwrap(),
        instance.as_bytes()
    );
    let path = root.join("pair.db");
    assert_eq!(path.try_exists().unwrap(), stage != Stage::Race);
    let db = Db::open(&path).unwrap();
    let (db, g) = if stage == Stage::Race {
        install(db, instance)
    } else {
        assert_eq!(
            ledger::observed_identity(&db.0.lock().unwrap())
                .unwrap()
                .as_deref(),
            Some(instance)
        );
        ledger::bind(&db, Some(instance)).unwrap();
        let g = Grant::read(&db, "croquete1/r", None).unwrap();
        (db, g)
    };
    let tls = root.join(format!("tls-{:032x}", rand::random::<u128>()));
    std::fs::create_dir(&tls).unwrap();
    let api = https::client(&tls, instance).await;
    let mut app = App::new(db, root, 1, "paired-fixture".into());
    app.coordinator = Some(Coordinator {
        instance: instance.into(),
        api: Backend::GitHub(api),
    });
    app.actions_poll = true;
    app.lv.lock().unwrap().o.man = false;
    let a = Arc::new(app);
    let mut granted = Vec::new();
    fn move_claim() {
        assert!(matches!(exchange(Query::RunVerified), Reply::Done));
    }
    let change = (stage == Stage::Moved).then_some(move_claim as fn());
    for &run in tasks(stage, first) {
        if stage == Stage::Access {
            use crate::github_http::Error;
            let reason = if first {
                Error::Invalid
            } else {
                Error::Revoked
            };
            crate::actions::tests::access_denied_in_process(&a, &g, run, reason).await;
        } else if crate::actions::tests::poll_in_process(&a, &g, run, change).await {
            granted.push(run);
        }
    }
    let jobs =
        a.db.try_all(
            "select run from actions_failures where job is not null order by run",
            vec![],
        )
        .unwrap()
        .iter()
        .map(|row| row["run"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        a.db.try_n("select count(*) from jobs", vec![]).unwrap(),
        jobs.len() as i64
    );
    assert!(matches!(
        exchange(Query::Complete { granted, jobs }),
        Reply::Done
    ));
}

#[tokio::test]
async fn simultaneous_action_claims_and_lost_response() {
    supervisor::exercise(false).await;
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "requires a matching offline Linux test image on Docker Desktop"]
async fn simultaneous_windows_linux_installations() {
    supervisor::exercise(true).await;
}
