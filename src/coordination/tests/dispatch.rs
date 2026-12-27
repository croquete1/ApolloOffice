use super::*;

#[derive(Default)]
pub(super) enum Interruption {
    #[default]
    None,
    Move,
    Moved {
        name: String,
        sha: String,
        writes: usize,
    },
    Conflict,
    NextRead(String),
    Delivered(String),
}

impl Git {
    pub(super) fn read_tip(&mut self, name: &str) -> Option<String> {
        let sha = self.branches.get(name)?.clone();
        match &self.interruption {
            Interruption::NextRead(id) if id == &sha => {
                self.interruption = Interruption::Delivered(sha);
                return Some("d".repeat(40));
            }
            Interruption::Move | Interruption::Conflict => {
                let record = self.record(&sha);
                if record.phase == Phase::Intent {
                    // Report the valid reservation first. Either move the remote
                    // ref permanently or return a single inconsistent read.
                    self.interruption = if matches!(self.interruption, Interruption::Move) {
                        self.branches.insert(name.into(), "d".repeat(40));
                        Interruption::Moved {
                            name: name.into(),
                            sha: sha.clone(),
                            writes: self.writes,
                        }
                    } else {
                        Interruption::NextRead(sha.clone())
                    };
                }
            }
            _ => {}
        }
        Some(sha)
    }

    fn record(&self, sha: &str) -> Record {
        serde_json::from_str(self.objects[sha]["message"].as_str().unwrap()).unwrap()
    }
}

fn arm(a: &crate::app::Ax, interruption: Interruption) {
    let mut state = fixture(a).state.lock().unwrap();
    assert!(matches!(state.interruption, Interruption::None));
    state.interruption = interruption;
}

pub(crate) fn move_after_intent(a: &crate::app::Ax) {
    arm(a, Interruption::Move);
}

pub(crate) fn conflict_after_intent(a: &crate::app::Ax) {
    arm(a, Interruption::Conflict);
}

pub(crate) fn assert_moved_without_writes(a: &crate::app::Ax) {
    let state = fixture(a).state.lock().unwrap();
    let Interruption::Moved { name, sha, writes } = &state.interruption else {
        panic!("intent not observed")
    };
    assert_ne!(&state.branches[name], sha);
    assert_eq!(&state.writes, writes);
    let entry = ledger::load(&a.db.0.lock().unwrap(), &state.record(sha).task)
        .unwrap()
        .unwrap();
    assert_eq!(entry.sha.as_ref(), Some(sha));
    assert_eq!(entry.record.phase, Phase::Intent);
    assert_eq!(entry.stage, Stage::Confirmed);
}

pub(crate) fn assert_not_sent(a: &crate::app::Ax) {
    let mut state = fixture(a).state.lock().unwrap();
    let Interruption::Delivered(sha) = std::mem::take(&mut state.interruption) else {
        panic!("missing final intent read")
    };
    let record = state.record(&sha);
    let entry = ledger::load(&a.db.0.lock().unwrap(), &record.task)
        .unwrap()
        .unwrap();
    assert_eq!(entry.record.operation, record.operation);
    assert_eq!(entry.parent, sha);
    assert_eq!(entry.record.phase, Phase::NotSent);
    assert_eq!(entry.stage, Stage::Confirmed);
    assert_eq!(
        Some(&entry.record),
        entry.sha.as_deref().map(|id| state.record(id)).as_ref()
    );
}

#[tokio::test]
async fn dispatch_guard_requires_the_same_remote_intent_after_target_io() {
    for fault in [
        "moved",
        "unknown",
        "object",
        "parent",
        "owner",
        "repository",
        "public",
        "collaborator",
        "quota",
        "ok",
    ] {
        let api = Fixture::default();
        let (a, g) = endpoint(&api, A);
        let op = Operation::pull(&g, 4, &["watcher", "one"]).unwrap();
        let until = crate::db::now() + 3_600_000;
        let mut reserved = false;
        let result = op
            .admit(
                &a,
                async {
                    let mut state = api.state.lock().unwrap();
                    assert_eq!(state.applied, 2);
                    let sha = state.branches.values().next().unwrap().clone();
                    match fault {
                        "moved" => *state.branches.values_mut().next().unwrap() = "d".repeat(40),
                        "unknown" => state.fail_lookup = true,
                        "object" => {
                            state.objects.get_mut(&sha).unwrap()["sha"] = json!("c".repeat(40))
                        }
                        "parent" => {
                            state.objects.get_mut(&sha).unwrap()["parents"][0]["sha"] =
                                json!("c".repeat(40))
                        }
                        "owner" => state.wrong_owner = true,
                        "repository" => state.wrong_repository = true,
                        "public" => state.public = true,
                        "collaborator" => {
                            let mut rows = policy::owner_only();
                            rows.as_array_mut()
                                .unwrap()
                                .push(json!({"id":7,"login":"outside"}));
                            state.collaborators = Some(rows);
                        }
                        "quota" => state.quota = Some(until),
                        "ok" => (),
                        _ => unreachable!(),
                    }
                    Ok(true)
                },
                |_| {
                    reserved = true;
                    Ok(Some(1))
                },
            )
            .await;
        assert_eq!(result.is_err(), fault != "ok", "{fault} {result:?}");
        assert_eq!(reserved, fault == "ok", "{fault}");
        let row = ledger::load(&a.db.0.lock().unwrap(), &Task::pull(&g, 4).unwrap().0)
            .unwrap()
            .unwrap();
        assert_eq!(
            (row.stage, row.record.phase),
            (Stage::Confirmed, Phase::Intent)
        );
        assert_eq!(api.state.lock().unwrap().writes, 4);
        if fault == "quota" {
            assert_eq!(crate::actions::quota_ready(&a.db), Err(Error::Quota(until)));
        }
        if fault == "ok" {
            assert_eq!(result, Ok(Some(1)));
            op.observed(&a).await.unwrap();
        }
    }
}
