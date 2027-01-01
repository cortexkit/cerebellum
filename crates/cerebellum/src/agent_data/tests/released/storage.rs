use super::*;
use crate::private_content::directory_faults;

const LOCAL: &str = "agent-z";
const LATER: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

async fn prepare_later_release(planes: &Planes) -> Value {
    let outgoing = with_agents(cut(LATER), &[LOCAL]);
    for op in ["agent_data.prepare", "agent_data.export"] {
        call(planes, op, outgoing.clone()).await;
    }
    let mut later = with_agents(to_computer(), &[LOCAL]);
    later["cutId"] = json!(LATER);
    later
}

/// A saved activation with an on-disk marker gives its exact replay real
/// compaction work, without having to write another checkpoint.
async fn pending_compaction(planes: &Planes, door: &FakeDoor, record: &Path) -> Value {
    let outgoing = with_agents(cut(NEXT), &[OTHER]);
    for op in ["agent_data.prepare", "agent_data.export"] {
        call(planes, op, outgoing.clone()).await;
    }
    let mut release = with_agents(to_computer(), &[OTHER]);
    release["cutId"] = json!(NEXT);
    call(planes, "agent_data.release", release).await;

    door.sealed.lock().unwrap().insert(BACK.into(), json!([]));
    let incoming = with_agents(cut(BACK), &[OTHER]);
    call(planes, "agent_data.import", incoming.clone()).await;
    let observed = record.to_owned();
    let _fault = faults::install(record, move |point| {
        if point == Point::BeforeReplace && stored(&observed)["agents"][OTHER] == armed(NEXT, BACK)
        {
            Err(io::Error::other("could not compact the activation marker"))
        } else {
            Ok(())
        }
    });
    assert_eq!(
        call(planes, "agent_data.activate", incoming.clone()).await,
        json!({})
    );
    assert_eq!(stored(record)["agents"], json!({(OTHER):armed(NEXT, BACK)}));
    incoming
}

fn assert_no_release_receipt(planes: &Planes) {
    let document = stored(
        planes
            .agent_data
            .checkpoint_path_for_test()
            .as_ref()
            .unwrap(),
    );
    let outgoing = &document["cuts"][CUT];
    assert_eq!(outgoing["step"], "exported");
    assert!(outgoing["replies"].get("agent_data.release").is_none());
}

struct SyncFault(PathBuf);

impl SyncFault {
    fn install(record: &Path) -> Self {
        let directory = record.parent().unwrap().to_owned();
        directory_faults::fail(&directory, io::ErrorKind::Other);
        Self(directory)
    }
}

impl Drop for SyncFault {
    fn drop(&mut self) {
        directory_faults::clear(&self.0);
    }
}

#[tokio::test]
async fn failed_replacement_preserves_the_original_parked_import() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let (planes, original) = pending_return(&scratch, &door).await;
    let record = released_file(&scratch);
    let fault = faults::install(&record, |point| {
        if point == Point::BeforeReplace {
            return Err(io::Error::other("replacement never started"));
        }
        Ok(())
    });
    door.sealed
        .lock()
        .unwrap()
        .insert(SECOND_BACK.into(), json!([]));
    assert_unavailable(&planes, "agent_data.import", cut(SECOND_BACK)).await;
    drop(fault);
    assert_eq!(stored(&record)["agents"][AGENT], armed(CUT, BACK));
    assert_moved(&planes, 2).await;
    // Do not reopen: the running service must still know about the first import.
    assert_eq!(
        call(&planes, "agent_data.activate", original).await,
        json!({})
    );
    assert!(admitted(&planes, &bind(&planes, 2, AGENT)));
}

#[tokio::test]
async fn old_survivor_after_uncertain_replacement_keeps_the_completed_return_open() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let record = released_file(&scratch);
    prepare_and_export(&planes).await;
    let replay = pending_compaction(&planes, &door, &record).await;
    let staying = bind(&planes, 3, OTHER);
    bind(&planes, 2, AGENT);
    assert!(admitted(&planes, &staying));

    // Windows can return an uncertain result with the old file still in place.
    // Its stale marker belongs to OTHER, whose return already committed.
    let before = std::fs::read(&record).unwrap();
    let target = record.clone();
    let fault = faults::install(&record, move |point| {
        if point == Point::AfterRename {
            assert_eq!(stored(&target)["agents"], json!({(AGENT):tombstone(CUT)}));
            std::fs::write(&target, &before).unwrap();
            return Err(io::Error::other("old file survived"));
        }
        Ok(())
    });
    assert_unavailable(&planes, "agent_data.release", to_computer()).await;
    drop(fault);
    assert_eq!(
        stored(&record)["agents"],
        json!({(OTHER):armed(NEXT, BACK)})
    );
    assert!(
        admitted(&planes, &staying),
        "a completed return was blocked again"
    );
    assert_moved(&planes, 2).await;
    assert_no_release_receipt(&planes);
    assert_eq!(
        call(&planes, "agent_data.activate", replay).await,
        json!({})
    );
    assert_eq!(stored(&record)["agents"], json!({}));
    assert_moved(&planes, 2).await;
    assert_eq!(
        call(&planes, "agent_data.release", to_computer()).await,
        json!({"enforced":true})
    );
    assert_eq!(stored(&record)["agents"], json!({(AGENT):tombstone(CUT)}));
}

#[tokio::test]
async fn post_rename_sync_failure_survives_unrelated_compaction_and_restart() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let record = released_file(&scratch);
    let replay = pending_compaction(&planes, &door, &record).await;
    let staying = bind(&planes, 3, OTHER);
    bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;
    let later = prepare_later_release(&planes).await;
    let local = bind(&planes, 4, LOCAL);

    let fault = SyncFault::install(&record);
    assert_unavailable(&planes, "agent_data.release", to_computer()).await;
    let installed = json!({"v":1,"agents":{(AGENT):tombstone(CUT)}});
    assert_eq!(stored(&record), installed, "the rename actually happened");
    assert_no_release_receipt(&planes);
    assert_moved(&planes, 2).await;
    assert!(admitted(&planes, &staying));

    assert_eq!(
        call(&planes, "agent_data.activate", replay.clone()).await,
        json!({})
    );
    assert_eq!(
        stored(&record),
        installed,
        "compaction replaced an unconfirmed release block"
    );
    assert_no_release_receipt(&planes);
    assert_unavailable(&planes, "agent_data.release", later.clone()).await;
    assert!(
        admitted(&planes, &local),
        "a skipped replacement widened the block"
    );
    drop(fault);

    assert_eq!(
        call(&planes, "agent_data.release", later).await,
        json!({"enforced":true})
    );
    let both = json!({"v":1,"agents":{(AGENT):tombstone(CUT),(LOCAL):tombstone(LATER)}});
    assert_eq!(
        call(&planes, "agent_data.activate", replay).await,
        json!({})
    );
    assert_eq!(stored(&record), both);
    drop(planes);

    let restarted = durable_planes(&scratch, &door);
    bind(&restarted, 2, AGENT);
    assert_moved(&restarted, 2).await;
    assert!(admitted(&restarted, &bind(&restarted, 3, OTHER)));
    assert_no_release_receipt(&restarted);
    assert_eq!(
        call(&restarted, "agent_data.release", to_computer()).await,
        json!({"enforced":true})
    );
    assert_eq!(
        call(&restarted, "agent_data.status", cut(CUT)).await,
        json!({"step":"released"})
    );
    assert_eq!(stored(&record), both);
}

#[tokio::test]
async fn pre_rename_failure_stays_provisional_during_unrelated_compaction() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let record = released_file(&scratch);
    let replay = pending_compaction(&planes, &door, &record).await;
    bind(&planes, 2, AGENT);
    prepare_and_export(&planes).await;

    let fault = faults::install(&record, |point| {
        if point == Point::BeforeReplace {
            Err(io::Error::other("the release never reached the rename"))
        } else {
            Ok(())
        }
    });
    assert_unavailable(&planes, "agent_data.release", to_computer()).await;
    assert_eq!(
        stored(&record)["agents"],
        json!({(OTHER):armed(NEXT, BACK)})
    );
    assert_no_release_receipt(&planes);
    assert_moved(&planes, 2).await;
    drop(fault);

    assert_eq!(
        call(&planes, "agent_data.activate", replay).await,
        json!({})
    );
    assert_eq!(stored(&record), json!({"v":1,"agents":{}}));
    assert_moved(&planes, 2).await;
    drop(planes);
    let restarted = durable_planes(&scratch, &door);
    assert!(admitted(&restarted, &bind(&restarted, 2, AGENT)));
    assert_no_release_receipt(&restarted);
}

#[tokio::test]
async fn cancelled_release_keeps_checkpoint_lock_through_uncertain_rename() {
    let scratch = Scratch::new();
    let door = Arc::new(FakeDoor::default());
    let planes = durable_planes(&scratch, &door);
    let record = released_file(&scratch);
    prepare_and_export(&planes).await;
    let later = prepare_later_release(&planes).await;
    bind(&planes, 2, AGENT);
    let fault = SyncFault::install(&record);
    let (entered, at_replace) = tokio::sync::oneshot::channel();
    let (finish, wait) = std::sync::mpsc::channel();
    let gate = Mutex::new(Some((entered, wait)));
    let pause = faults::install(&record, move |point| {
        if point == Point::BeforeReplace {
            if let Some((entered, wait)) = gate.lock().unwrap().take() {
                entered.send(()).unwrap();
                wait.recv_timeout(crate::test_support::HANG_GUARD).unwrap();
            }
        }
        Ok(())
    });

    let releasing = planes.clone();
    let task =
        tokio::spawn(async move { call(&releasing, "agent_data.release", to_computer()).await });
    tokio::time::timeout(crate::test_support::HANG_GUARD, at_replace)
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_moved(&planes, 2).await;
    assert_unavailable(&planes, "agent_data.release", later).await;
    assert!(!record.exists());
    finish.send(()).unwrap();
    assert_eq!(
        call(&planes, "agent_data.status", cut(CUT)).await,
        json!({"step":"exported"})
    );
    assert_eq!(stored(&record)["agents"], json!({(AGENT):tombstone(CUT)}));
    assert_no_release_receipt(&planes);
    drop(pause);
    drop(fault);
    assert_eq!(
        call(&planes, "agent_data.release", to_computer()).await,
        json!({"enforced":true})
    );
}
