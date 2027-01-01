//! The run against a fake helper that holds reminder lists in memory, and,
//! where this build has the changes, against the code of the real helper.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    path::Path,
    sync::{Arc, Mutex},
};

use super::*;
use crate::{
    ability::{
        desk::{person_confirms, Arm, Driver, USAGE},
        AbilityPlane, Platform, UnavailableSource,
    },
    ability_helper::{
        read_frame, write_frame, Channel, ErrorCode, HelperFuture, Launcher, Process, Reply,
        TokenStatus, REPLY_MAX, REQUEST_MAX,
    },
};

#[cfg(organizer_changes_reviewed)]
mod real_helper;

const NOW_MS: i64 = 1_800_000_000_000;
const NAME: &str = "Cerebellum desk test 1800000000000";
const SCOPE: &str = "new-list";

/// The lists of a fake Mac, and what its helper does wrong.
struct Mac {
    lists: BTreeMap<String, BTreeMap<String, (Value, u32)>>,
    created: usize,
    status: PermissionStatus,
    has_local_source: bool,
    /// The reply to the next `apply` of this operation instead of the change.
    apply: Option<(&'static str, Value)>,
    /// Ends the run while this operation is being saved.
    stops_at: Option<(&'static str, Arc<Driver>)>,
    requests: Vec<Value>,
}

type Shared = Arc<Mutex<Mac>>;

fn mac() -> Shared {
    let own = json!({"title": "Buy milk"});
    Arc::new(Mutex::new(Mac {
        lists: [("mine".into(), [("milk".into(), (own, 1))].into())].into(),
        created: 0,
        status: PermissionStatus::Granted,
        has_local_source: true,
        apply: None,
        stops_at: None,
        requests: Vec::new(),
    }))
}

struct FakeHelper(Shared);

impl Launcher for FakeHelper {
    fn start<'a>(
        &'a self,
        _: UnitKind,
        _: &'a Path,
    ) -> HelperFuture<'a, io::Result<Box<dyn Process>>> {
        Box::pin(async {
            let (host, helper) = tokio::io::duplex(4096);
            tokio::spawn(serve(helper, self.0.clone()));
            Ok(Box::new(HelperProcess(Some(host))) as Box<dyn Process>)
        })
    }
}

/// Closing its channel ends the helper.
struct HelperProcess<C>(Option<C>);

impl<C: Channel + 'static> Process for HelperProcess<C> {
    fn channel(&mut self) -> &mut dyn Channel {
        self.0.as_mut().unwrap()
    }
    fn has_exited(&mut self) -> io::Result<bool> {
        Ok(false)
    }
    fn kill(&mut self) -> io::Result<()> {
        self.0 = None;
        Ok(())
    }
    fn close_channel(&mut self) {
        self.0 = None;
    }
    fn reap(&mut self) -> HelperFuture<'_, io::Result<()>> {
        Box::pin(async { Ok(()) })
    }
}

async fn serve(mut channel: tokio::io::DuplexStream, mac: Shared) {
    let hello = Reply::Hello {
        build_commit: "build".into(),
    };
    write_frame(&mut channel, &hello, REPLY_MAX).await.unwrap();
    // The notes of this process alone, as in the real desk helper.
    let mut noted = None;
    while let Ok(request) = read_frame::<Value>(&mut channel, REQUEST_MAX).await {
        let reply = mac.lock().unwrap().answer(&request, &mut noted);
        if write_frame(&mut channel, &reply, REPLY_MAX).await.is_err() {
            return;
        }
    }
}

impl Mac {
    fn answer(&mut self, request: &Value, noted: &mut Option<String>) -> Reply {
        self.requests.push(request.clone());
        let id = request["args"]["id"].as_str().unwrap_or_default();
        let value = match request["method"].as_str().unwrap() {
            "status" => {
                let tokens: Vec<Token> = serde_json::from_value(request["tokens"].clone()).unwrap();
                let status = self.status;
                let tokens = tokens.into_iter();
                return Reply::Status {
                    tokens: tokens.map(|token| TokenStatus { token, status }).collect(),
                };
            }
            "call" => match request["op"].as_str().unwrap() {
                "desk.local_source" if self.has_local_source => json!({"found": true}),
                "desk.local_source" => json!({"refused": "no_local_source"}),
                "desk.create_place" => {
                    assert_eq!(request["args"], json!({ "name": NAME }));
                    self.lists.insert(SCOPE.into(), BTreeMap::new());
                    *noted = Some(SCOPE.into());
                    json!({ "id": SCOPE })
                }
                "desk.remove_place" => match noted.take() {
                    Some(list) => {
                        self.lists.remove(&list);
                        json!({"removed": true})
                    }
                    None => json!({"refused": "not_created_by_this_helper"}),
                },
                "reminders.get" => match self.lists[SCOPE].get(id) {
                    Some((_, revision)) => {
                        json!({"item": {"id": id, "revision": revision.to_string()}})
                    }
                    None => {
                        return Reply::Error {
                            code: ErrorCode::AbilityItemNotFound,
                        }
                    }
                },
                op => panic!("unexpected {op}"),
            },
            "inspect" => self.inspect(id),
            "apply" => self.apply(request),
            method => panic!("unexpected {method}"),
        };
        Reply::Result { value }
    }

    fn inspect(&self, id: &str) -> Value {
        let subject = match self.lists[SCOPE].get(id) {
            None => json!({"kind": "create", "destination": "reminders"}),
            Some((values, revision)) => json!({
                "kind": "existing",
                "fresh": {
                    "place": SCOPE, "item": id, "revision": revision.to_string(),
                    "complete": "yes",
                    "details": {"reminders": {
                        "recurring": "no", "due": values["due"]["kind"]
                    }},
                },
                "before": {"store": "reminder", "values": values},
            }),
        };
        json!({"status": "inspected", "inspection": {
            "store": {"readable": [{"id": SCOPE, "resolution": {"unique": {
                "source": "local", "kind": "list", "access": "write", "sharing": "unknown"
            }}}]},
            "place": {"name": NAME, "account": "On My Mac", "name_unique": "yes"},
            "subject": subject,
        }})
    }

    fn apply(&mut self, request: &Value) -> Value {
        let op = request["op"].as_str().unwrap();
        if let Some((_, driver)) = self.stops_at.take_if(|(at, _)| *at == op) {
            driver.stopped.store(true, Ordering::Relaxed);
        }
        if let Some((_, reply)) = self.apply.take_if(|(at, _)| *at == op) {
            return reply;
        }
        let args = &request["args"];
        let items = self.lists.get_mut(SCOPE).unwrap();
        if op == "reminders.delete" {
            let id = args["input"]["id"].as_str().unwrap();
            items.remove(id).unwrap();
            return json!({"status": "done", "id": id});
        }
        let id = match args["input"]["id"].as_str() {
            Some(id) => id.to_owned(),
            None => {
                self.created += 1;
                format!("item-{}", self.created)
            }
        };
        let mut values = args["expected"]["values"]["values"].clone();
        if values["done"] == true {
            values["completion"] = json!({"kind": "at", "completed_ms": NOW_MS});
        }
        let item = items.entry(id.clone()).or_insert((Value::Null, 0));
        *item = (values, item.1 + 1);
        json!({"status": "done", "id": id, "revision": item.1.to_string()})
    }
}

fn driver(launcher: Arc<dyn Launcher>) -> Arc<Driver> {
    let mut plane = AbilityPlane::new(
        Platform::MacOs,
        Arc::new(UnavailableSource(Platform::MacOs)),
        true,
    );
    plane.helpers = Some(Helpers::new("build".into(), launcher).past_startup());
    Arc::new(Driver::new(plane, crate::macos_abilities_desk::gate))
}

fn parse(args: &[&str]) -> Verdict<Arm> {
    Arm::parse(&args.iter().map(OsString::from).collect::<Vec<_>>())
}

async fn run_arm(driver: &Driver, args: &[&str]) -> (Verdict, String) {
    let mut out = Vec::new();
    let result = driver.execute(parse(args).unwrap(), &mut out, NOW_MS).await;
    (result, String::from_utf8(out).unwrap())
}

async fn run_reminders(mac: &Shared) -> (Verdict, String) {
    let driver = driver(Arc::new(FakeHelper(mac.clone())));
    run_arm(&driver, &["changes", "reminders"]).await
}

/// The operations sent with this method, in order.
fn sent(mac: &Shared, method: &str) -> Vec<String> {
    let mac = mac.lock().unwrap();
    let requests = mac.requests.iter();
    requests
        .filter(|request| request["method"] == method)
        .map(|request| request["op"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_run_names_only_what_it_created_and_removes_it_again() {
    let mac = mac();
    let (result, out) = run_reminders(&mac).await;
    assert_eq!(result, Ok(()), "{out}");
    assert_eq!(
        out,
        format!(
            "reminders: creating the list “{NAME}”\n\
             reminders: created the list id=new-list\n\
             reminders.create: done id=item-1\n\
             reminders.complete: done id=item-1\n\
             reminders.reopen: done id=item-1\n\
             reminders.edit: done id=item-1\n\
             reminders.edit: done id=item-1\n\
             reminders.delete: done id=item-1\n\
             reminders: removed the list\n"
        )
    );
    let mac = mac.lock().unwrap();
    assert_eq!(mac.lists.keys().collect::<Vec<_>>(), ["mine"]);
    assert_eq!(mac.lists["mine"].len(), 1);
    for request in &mac.requests {
        let op = request["op"].as_str().unwrap_or("status");
        if op == "status" || op.starts_with("desk.") {
            continue;
        }
        assert_eq!(request["scope"], json!({ "list": [SCOPE] }), "{op}");
        let args = if request["method"] == "apply" {
            &request["args"]["input"]
        } else {
            &request["args"]
        };
        assert!(op == "reminders.get" || args["list"] == SCOPE, "{op}");
        let id = &args["id"];
        assert!(id.is_null() || id == "item-1", "{op}: {id}");
    }
    let last = mac.requests.last().unwrap();
    assert_eq!(last["op"], "desk.remove_place");
    assert_eq!(last["args"], json!({}));
}

#[tokio::test]
async fn a_failed_change_ends_the_run_and_the_list_is_still_removed() {
    let mac = mac();
    let refused = json!({"status": "refused", "code": "not_saved"});
    mac.lock().unwrap().apply = Some(("reminders.complete", refused));
    let (result, out) = run_reminders(&mac).await;
    assert_eq!(result, Err("changes check failed"));
    assert!(
        out.ends_with(
            "reminders: FAILED reminders.complete: refused: not_saved\n\
             reminders: removed the list\n"
        ),
        "{out}"
    );
    assert_eq!(sent(&mac, "apply").len(), 2);
    assert_eq!(mac.lock().unwrap().lists.len(), 1);
}

#[tokio::test]
async fn what_a_restarted_helper_no_longer_knows_is_left_for_the_person() {
    let mac = mac();
    // The host ends the helper after such an answer.
    let unknown = json!({"status": "unknown"});
    mac.lock().unwrap().apply = Some(("reminders.edit", unknown));
    let (result, out) = run_reminders(&mac).await;
    assert_eq!(result, Err("changes check failed"));
    assert!(out.contains("FAILED reminders.edit: uncertain"), "{out}");
    let left = format!(
        "reminders: NOT REMOVED (not_created_by_this_helper). Look for the list “{NAME}” in the \
         app and delete it by hand. list id=new-list item ids=[\"item-1\"]\n"
    );
    assert!(out.ends_with(&left), "{out}");
    assert_eq!(sent(&mac, "apply").len(), 4);
    assert_eq!(mac.lock().unwrap().lists.len(), 2);
}

#[tokio::test]
async fn a_stopped_run_finishes_its_change_and_then_only_cleans_up() {
    let mac = mac();
    let driver = driver(Arc::new(FakeHelper(mac.clone())));
    mac.lock().unwrap().stops_at = Some(("reminders.create", driver.clone()));
    // The other two tokens don't start either.
    let whole = run_arm(&driver, &["changes", "reminders"]).await;
    assert_eq!(whole.0, Err("cancelled"));
    assert!(whole.1.contains("reminders.create: done id=item-1"));
    assert!(whole.1.ends_with("reminders: removed the list\n"));
    assert_eq!(sent(&mac, "apply"), ["reminders.create"]);
    assert_eq!(mac.lock().unwrap().lists.len(), 1);
}

#[tokio::test]
async fn output_that_fails_stops_the_run_but_not_the_cleanup() {
    struct Full(usize);
    impl Write for Full {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 = self
                .0
                .checked_sub(bytes.len())
                .ok_or(io::ErrorKind::StorageFull)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mac = mac();
    let driver = driver(Arc::new(FakeHelper(mac.clone())));
    // Room for the first three lines or so.
    let arm = parse(&["changes", "reminders"]).unwrap();
    let result = driver.execute(arm, &mut Full(150), NOW_MS).await;
    assert_eq!(result, Err("changes check failed"));
    assert!(!sent(&mac, "apply").contains(&"reminders.delete".into()));
    assert_eq!(mac.lock().unwrap().lists.len(), 1);
}

#[tokio::test]
async fn nothing_is_created_without_a_local_account_or_without_access() {
    let mac = mac();
    mac.lock().unwrap().has_local_source = false;
    let (result, out) = run_reminders(&mac).await;
    assert_eq!(result, Err("no account that syncs with nothing"));
    assert_eq!(out, "reminders: nothing was created: no_local_source\n");
    assert_eq!(sent(&mac, "call"), ["desk.local_source"]);

    for status in [PermissionStatus::Undecided, PermissionStatus::Denied] {
        let mac = super::tests::mac();
        mac.lock().unwrap().status = status;
        let (result, out) = run_reminders(&mac).await;
        assert_eq!((result, out.as_str()), (Err("setup_needed"), ""));
        let mac = mac.lock().unwrap();
        let methods: Vec<_> = mac.requests.iter().map(|r| &r["method"]).collect();
        assert_eq!(methods, ["status"]);
    }
}

#[test]
fn the_arguments_take_no_ids_and_the_person_has_to_type_yes() {
    assert!(matches!(parse(&["changes"]), Ok(Arm::Changes(None))));
    for args in [
        &["changes", "mine"][..],
        &["changes", "mail"],
        &["changes", "messages"],
        &["changes", "reminders", "mine"],
    ] {
        assert_eq!(parse(args).err(), Some(USAGE), "{args:?}");
    }
    for (typed, confirmed) in [("yes\n", true), ("", false), ("\n", false), ("y\n", false)] {
        let mut question = Vec::new();
        let answer = person_confirms(typed.as_bytes(), &mut question);
        assert_eq!(answer.is_ok(), confirmed, "{typed:?}");
        assert!(!question.is_empty());
    }
}

#[test]
fn a_whole_run_uses_all_eleven_operations() {
    let mut ops: Vec<_> = TOKENS
        .into_iter()
        .flat_map(|token| {
            let steps = steps(token, NAME, NOW_MS).into_iter();
            steps.map(move |(action, _)| format!("{}.{action}", words(token).0))
        })
        .collect();
    ops.sort();
    ops.dedup();
    assert_eq!(ops.len(), 11, "{ops:?}");
}
