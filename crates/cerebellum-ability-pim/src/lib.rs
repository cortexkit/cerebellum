#![forbid(unsafe_code)]
#![cfg(target_os = "macos")]

//! EventKit reads for the PIM helper. The dispatcher owns the worker thread and
//! bounds framework calls, including the asynchronous Reminders fetch.

use std::time::Instant;

use cerebellum_ability::{
    events::{occurrence_id, overlaps_window, parse_occurrence_id},
    filter::{scoped_get, TaggedItem},
    helper_server::{ErrorCode, PermissionStatus, Setup, Store, TokenStatus},
    items::{Container, Event, Item, Reminder},
    page::{build_page, ScopeChoice},
    schema::MAX_WINDOW_MS,
    time::{NaiveDate, ReminderDue, SourceTimeZone},
    validate_args, validate_scope, BoundScope, Token, ValidatedArgs,
};
use cerebellum_macos::{
    ability_store::{
        event_date_bounds, CalendarReading, DueDateComponents, EventReading, EventStore,
        ReminderReading,
    },
    system_time_zone_name,
};
use serde_json::Value;

type Result<T> = std::result::Result<T, ErrorCode>;
const FAILED: ErrorCode = ErrorCode::AbilitySourceFailed;
const NOT_FOUND: ErrorCode = ErrorCode::AbilityItemNotFound;

#[derive(Default)]
pub struct PimStore {
    event_store: Option<EventStore>,
}

impl PimStore {
    fn event_store(&mut self) -> &EventStore {
        self.event_store.get_or_insert_with(EventStore::open)
    }
}

fn permission(token: Token) -> PermissionStatus {
    let raw = match token {
        Token::Calendar => EventStore::event_authorization_status(),
        Token::Reminders => EventStore::reminder_authorization_status(),
        _ => return PermissionStatus::Restricted,
    };
    match raw {
        0 => PermissionStatus::Undecided,
        2 => PermissionStatus::Denied,
        3 => PermissionStatus::Granted,
        4 => PermissionStatus::WriteOnly,
        _ => PermissionStatus::Restricted,
    }
}

impl Store for PimStore {
    fn status(&mut self, tokens: &[Token], _: Instant) -> Result<Vec<TokenStatus>> {
        Ok(tokens
            .iter()
            .map(|&token| TokenStatus {
                token,
                status: permission(token),
            })
            .collect())
    }

    fn setup(&mut self, token: Token, _: Instant) -> Result<Setup> {
        Ok(match permission(token) {
            PermissionStatus::Undecided => Setup::Prompting,
            decided => Setup::Decided(decided),
        })
    }

    fn proceed(&mut self, token: Token) -> Result<PermissionStatus> {
        let current = permission(token);
        if current != PermissionStatus::Undecided {
            return Ok(current);
        }
        let completion = match token {
            Token::Calendar => self.event_store().request_full_access_to_events(),
            Token::Reminders => self.event_store().request_full_access_to_reminders(),
            _ => return Err(FAILED),
        };
        let status = permission(token);
        Ok(
            if completion.is_ok_and(|result| result.error.is_none())
                && status != PermissionStatus::Undecided
            {
                status
            } else {
                PermissionStatus::Denied
            },
        )
    }

    fn choices(&mut self, token: Token, _: Instant) -> Result<Vec<ScopeChoice>> {
        if permission(token) != PermissionStatus::Granted {
            return Err(FAILED);
        }
        let store = self.event_store();
        let readings: Vec<_> = match token {
            Token::Calendar => store
                .event_calendars()
                .iter()
                .map(|c| c.reading())
                .collect(),
            Token::Reminders => store.reminder_lists().iter().map(|c| c.reading()).collect(),
            _ => return Err(FAILED),
        };
        Ok(readings.into_iter().map(calendar_choice).collect())
    }

    fn call(
        &mut self,
        token: Token,
        op: &str,
        args: &Value,
        scope: &Value,
        _: Instant,
    ) -> Result<Value> {
        if permission(token) != PermissionStatus::Granted {
            return Err(FAILED);
        }
        let args = validate_args(token, op, args).map_err(|_| FAILED)?;
        let scope = validate_scope(token, scope).map_err(|_| FAILED)?;
        let store = self.event_store();
        match token {
            Token::Calendar => {
                let calendars = bound_calendars(
                    &scope,
                    store
                        .event_calendars()
                        .into_iter()
                        .map(|c| (c.reading(), c)),
                )?;
                let zone = system_zone()?;
                if op == "calendars.list" {
                    return container_page(op, &args, &scope, calendars);
                }
                let (min, max) = event_date_bounds();
                let bounds = (unix_ms(min).ok_or(FAILED)?, unix_ms(max).ok_or(FAILED)?);
                event_call(op, &args, &scope, zone, bounds, |from, to| {
                    calendars
                        .iter()
                        .flat_map(move |(_, c)| c.occurrences(from, to))
                })
            }
            Token::Reminders => {
                let lists = bound_calendars(
                    &scope,
                    store.reminder_lists().into_iter().map(|c| (c.reading(), c)),
                )?;
                let zone = system_zone()?;
                if op == "lists.list" {
                    return container_page(op, &args, &scope, lists);
                }
                let mut readings = Vec::new();
                for (_, list) in lists {
                    readings.extend(list.reminders().map_err(|_| FAILED)?.ok_or(FAILED)?);
                }
                reminder_call(op, &args, &scope, zone, readings)
            }
            _ => Err(FAILED),
        }
    }
}

fn calendar_choice(calendar: CalendarReading) -> ScopeChoice {
    ScopeChoice {
        id: calendar.identifier,
        label: calendar.title,
        account: calendar.source_title,
        kind: None,
    }
}

fn bound_calendars<T>(
    scope: &BoundScope,
    available: impl IntoIterator<Item = (CalendarReading, T)>,
) -> Result<Vec<(CalendarReading, T)>> {
    let calendars: Vec<_> = available
        .into_iter()
        .filter(|(c, _)| scope.contains(&c.identifier))
        .collect();
    if scope
        .ids()
        .iter()
        .any(|id| !calendars.iter().any(|(c, _)| &c.identifier == id))
    {
        return Err(ErrorCode::AbilityScopeStale);
    }
    Ok(calendars)
}

fn container_page<T>(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    calendars: Vec<(CalendarReading, T)>,
) -> Result<Value> {
    item_page(
        op,
        args,
        scope,
        calendars.into_iter().map(|(calendar, _)| {
            Item::Container(Container {
                id: calendar.identifier,
                title: Some(calendar.title),
                truncated: Vec::new(),
            })
        }),
    )
}

fn item_page(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    items: impl IntoIterator<Item = Item>,
) -> Result<Value> {
    let page = build_page(
        scope.token(),
        op,
        args,
        scope,
        items.into_iter().map(TaggedItem::from_item),
    )
    .map_err(|_| FAILED)?;
    serde_json::to_value(page).map_err(|_| FAILED)
}

fn get_item(scope: &BoundScope, item: Option<Item>) -> Result<Value> {
    let item = scoped_get(scope, item.map(TaggedItem::from_item))
        .map_err(|_| FAILED)?
        .ok_or(NOT_FOUND)?;
    serde_json::to_value(item).map_err(|_| FAILED)
}

fn system_zone() -> Result<SourceTimeZone> {
    SourceTimeZone::from_iana_name(system_time_zone_name().as_deref()).map_err(|_| FAILED)
}

fn unix_ms(seconds: f64) -> Option<i64> {
    let ms = (seconds * 1000.0).round();
    (ms.is_finite() && ms >= i64::MIN as f64 && ms < i64::MAX as f64).then_some(ms as i64)
}

fn clamp_span((from, to): (i64, i64), (min, max): (i64, i64)) -> Option<(i64, i64)> {
    let from = from.max(min);
    let to = to.min(max);
    (from < to).then_some((from, to))
}

fn occurrence_span(original: i64, bounds: (i64, i64)) -> Option<(i64, i64)> {
    clamp_span(
        (
            original.checked_sub(MAX_WINDOW_MS)?,
            original.checked_add(MAX_WINDOW_MS)?,
        ),
        bounds,
    )
}

fn event_identity(event: &EventReading) -> Option<(&str, i64)> {
    let series = event.event_identifier.as_deref()?;
    // A single event can have no occurrenceDate. Recurring and detached
    // values must supply it: the current start cannot identify an override.
    let original = match event.occurrence_unix_seconds {
        Some(seconds) => seconds,
        None if !event.has_recurrence_rules && !event.detached => event.start_unix_seconds,
        None => return None,
    };
    Some((series, unix_ms(original)?))
}

fn project_event(
    event: EventReading,
    zone: SourceTimeZone,
    calendar: String,
    id: String,
) -> Result<Item> {
    let start_ms = unix_ms(event.start_unix_seconds).ok_or(FAILED)?;
    let end_ms = unix_ms(event.end_unix_seconds).ok_or(FAILED)?;
    let mut item = Event {
        id,
        calendar,
        title: Some(event.title),
        start_ms: Some(start_ms),
        end_ms: Some(end_ms),
        all_day: Some(event.all_day),
        location: event.location,
        notes: event.notes,
        recurring: Some(event.has_recurrence_rules || event.detached),
        ..Event::default()
    };
    if event.all_day {
        item.start_date = Some(zone.date_at_ms(start_ms).map_err(|_| FAILED)?.to_string());
        item.end_date = Some(zone.date_at_ms(end_ms).map_err(|_| FAILED)?.to_string());
    }
    zone.normalize_event(&mut item).map_err(|_| FAILED)?;
    Ok(Item::Event(item))
}

fn event_call<I: Iterator<Item = EventReading>>(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    bounds: (i64, i64),
    query: impl FnOnce(i64, i64) -> I,
) -> Result<Value> {
    if op == "events.get" {
        let id = args.as_json()["id"].as_str().ok_or(FAILED)?;
        let (series, original) = parse_occurrence_id(id).map_err(|_| NOT_FOUND)?;
        let (from, to) = occurrence_span(original, bounds).ok_or(NOT_FOUND)?;
        for mut event in query(from, to) {
            if event_identity(&event) != Some((series.as_str(), original))
                || !overlaps_window(
                    unix_ms(event.start_unix_seconds),
                    unix_ms(event.end_unix_seconds),
                    from,
                    to,
                )
            {
                continue;
            }
            if let Some(calendar) = event
                .calendar_identifier
                .take()
                .filter(|id| scope.contains(id))
            {
                return get_item(
                    scope,
                    Some(project_event(event, zone, calendar, id.to_owned())?),
                );
            }
        }
        return Err(NOT_FOUND);
    }
    let from = args.as_json()["from_ms"].as_i64().ok_or(FAILED)?;
    let to = args.as_json()["to_ms"].as_i64().ok_or(FAILED)?;
    let mut items = Vec::new();
    if let Some((from, to)) = clamp_span((from, to), bounds) {
        for mut event in query(from, to) {
            let Some(calendar) = event
                .calendar_identifier
                .take()
                .filter(|id| scope.contains(id))
            else {
                continue;
            };
            let Some((series, original)) = event_identity(&event) else {
                continue;
            };
            let id = occurrence_id(series, original).map_err(|_| FAILED)?;
            items.push(project_event(event, zone, calendar, id)?);
        }
    }
    item_page(op, args, scope, items)
}

fn reminder_due(due: DueDateComponents) -> Result<ReminderDue> {
    fn number(component: Option<isize>) -> Result<u32> {
        component.unwrap_or(0).try_into().map_err(|_| FAILED)
    }
    let year = due.year.ok_or(FAILED)?.try_into().map_err(|_| FAILED)?;
    let date = NaiveDate::from_ymd_opt(year, number(due.month)?, number(due.day)?).ok_or(FAILED)?;
    if [due.hour, due.minute, due.second, due.nanosecond]
        .iter()
        .all(Option::is_none)
    {
        return Ok(ReminderDue::Date(date));
    }
    let local = date
        .and_hms_nano_opt(
            number(due.hour)?,
            number(due.minute)?,
            number(due.second)?,
            number(due.nanosecond)?,
        )
        .ok_or(FAILED)?;
    match due.time_zone {
        Some(name) => {
            let explicit = SourceTimeZone::from_iana_name(Some(&name)).map_err(|_| FAILED)?;
            Ok(ReminderDue::InstantMs(
                explicit.local_datetime_ms(local).map_err(|_| FAILED)?,
            ))
        }
        None => Ok(ReminderDue::LocalDateTime(local)),
    }
}

fn project_reminder(reading: ReminderReading, zone: SourceTimeZone, list: String) -> Result<Item> {
    let due = reading.due.map(reminder_due).transpose()?;
    Ok(Item::Reminder(Reminder {
        id: reading.identifier,
        list,
        title: Some(reading.title),
        notes: reading.notes,
        due_ms: zone.reminder_due_ms(due).map_err(|_| FAILED)?,
        completed: Some(reading.completed),
        completed_ms: reading.completed_unix_seconds.and_then(unix_ms),
        truncated: Vec::new(),
    }))
}

fn reminder_call(
    op: &str,
    args: &ValidatedArgs,
    scope: &BoundScope,
    zone: SourceTimeZone,
    readings: impl IntoIterator<Item = ReminderReading>,
) -> Result<Value> {
    let requested = args.as_json().get("id").and_then(Value::as_str);
    let mut items = Vec::new();
    for mut reading in readings {
        let Some(list) = reading
            .calendar_identifier
            .take()
            .filter(|id| scope.contains(id))
        else {
            continue;
        };
        if let Some(id) = requested {
            if reading.identifier == id {
                return get_item(scope, Some(project_reminder(reading, zone, list)?));
            }
        } else if args.include_completed() || !reading.completed {
            items.push(project_reminder(reading, zone, list)?);
        }
    }
    if requested.is_some() {
        Err(NOT_FOUND)
    } else {
        item_page(op, args, scope, items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cerebellum_ability::{helper_server::Reply, page::build_choices_page};
    use chrono::DateTime;
    use serde_json::json;

    const BOUNDS: (i64, i64) = (-10 * MAX_WINDOW_MS, 10 * MAX_WINDOW_MS);

    fn zone(name: &str) -> SourceTimeZone {
        SourceTimeZone::from_iana_name(Some(name)).unwrap()
    }

    fn seconds(iso: &str) -> f64 {
        DateTime::parse_from_rfc3339(iso).unwrap().timestamp() as f64
    }

    fn event(
        series: Option<&str>,
        calendar: &str,
        from: i64,
        to: i64,
        original: Option<i64>,
    ) -> EventReading {
        EventReading {
            event_identifier: series.map(str::to_owned),
            calendar_identifier: Some(calendar.into()),
            title: format!("{calendar} {from} {original:?}"),
            start_unix_seconds: from as f64 / 1000.0,
            end_unix_seconds: to as f64 / 1000.0,
            occurrence_unix_seconds: original.map(|ms| ms as f64 / 1000.0),
            all_day: false,
            has_recurrence_rules: false,
            detached: original.is_some(),
            location: Some("Room".into()),
            notes: None,
        }
    }

    fn calendar_scope() -> BoundScope {
        validate_scope(Token::Calendar, &json!({"calendar": ["personal", "work"]})).unwrap()
    }

    fn lookup(
        id: &str,
        bounds: (i64, i64),
        query: impl FnOnce(i64, i64) -> Vec<EventReading>,
    ) -> Result<Value> {
        let args = validate_args(Token::Calendar, "events.get", &json!({"id": id})).unwrap();
        event_call(
            "events.get",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            bounds,
            |from, to| query(from, to).into_iter(),
        )
    }

    #[test]
    fn distinct_original_starts_and_calendar_copies_round_trip() {
        let fixtures = || {
            vec![
                event(Some("single"), "work", 1000, 9000, None),
                event(Some("series"), "work", 2000, 9000, Some(10000)),
                event(Some("series"), "work", 2000, 9000, Some(11000)),
                event(Some("work-invitation"), "work", 3000, 9000, None),
                event(Some("personal-invitation"), "personal", 3000, 9000, None),
                event(None, "work", 1000, 9000, None),
                event(Some("another-calendar"), "unbound", 1000, 9000, None),
            ]
        };
        let args = validate_args(
            Token::Calendar,
            "events.list",
            &json!({"from_ms": 0, "to_ms": MAX_WINDOW_MS}),
        )
        .unwrap();
        let page = event_call(
            "events.list",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            BOUNDS,
            |from, to| {
                assert_eq!((from, to), (0, MAX_WINDOW_MS));
                fixtures().into_iter()
            },
        )
        .unwrap();
        let items = page["items"].as_array().unwrap();
        assert_eq!(items.len(), 5);
        for (series, original, calendar, start) in [
            ("single", 1000, "work", 1000),
            ("series", 10000, "work", 2000),
            ("series", 11000, "work", 2000),
            ("work-invitation", 3000, "work", 3000),
            ("personal-invitation", 3000, "personal", 3000),
        ] {
            let id = occurrence_id(series, original).unwrap();
            let listed = items.iter().find(|item| item["id"] == id).unwrap();
            assert_eq!(listed["calendar"], calendar);
            assert_eq!(listed["start_ms"], start);
            assert_eq!(lookup(&id, BOUNDS, |_, _| fixtures()).unwrap(), *listed);
        }
    }

    #[test]
    fn lookup_clamps_the_span_and_keeps_occurrences_overlapping_the_lower_edge() {
        let id = occurrence_id("long", 0).unwrap();
        let item = lookup(&id, (BOUNDS.0, MAX_WINDOW_MS - 1), |from, to| {
            assert_eq!((from, to), (-MAX_WINDOW_MS, MAX_WINDOW_MS - 1));
            vec![event(
                Some("long"),
                "work",
                from - 1000,
                from + 1000,
                Some(0),
            )]
        })
        .unwrap();
        assert_eq!(item["start_ms"], -MAX_WINDOW_MS - 1000);
        assert_eq!(item["end_ms"], -MAX_WINDOW_MS + 1000);
        assert_eq!(occurrence_span(0, (-1000, 1000)), Some((-1000, 1000)));
    }

    fn refusal_bytes(result: Result<Value>) -> Vec<u8> {
        serde_json::to_vec(&Reply::Error {
            code: result.unwrap_err(),
        })
        .unwrap()
    }

    #[test]
    fn all_occurrence_misses_have_identical_wire_bytes() {
        let expected = br#"{"type":"error","code":"ability_item_not_found"}"#;
        for id in [
            occurrence_id("series", i64::MIN).unwrap(),
            occurrence_id("series", i64::MAX).unwrap(),
            "not-an-occurrence-id".into(),
        ] {
            assert_eq!(
                refusal_bytes(lookup(&id, BOUNDS, |_, _| panic!(
                    "invalid id reached EventKit"
                ))),
                expected
            );
        }
        let moved = || {
            event(
                Some("series"),
                "work",
                MAX_WINDOW_MS + 1000,
                MAX_WINDOW_MS + 2000,
                Some(0),
            )
        };
        let args = validate_args(
            Token::Calendar,
            "events.list",
            &json!({"from_ms": MAX_WINDOW_MS, "to_ms": MAX_WINDOW_MS + 3000}),
        )
        .unwrap();
        let page = event_call(
            "events.list",
            &args,
            &calendar_scope(),
            zone("Etc/UTC"),
            BOUNDS,
            |_, _| std::iter::once(moved()),
        )
        .unwrap();
        let id = occurrence_id("series", 0).unwrap();
        assert_eq!(page["items"][0]["id"], id);
        assert_eq!(
            refusal_bytes(lookup(&id, BOUNDS, |_, _| vec![moved()])),
            expected
        );
        assert_eq!(
            refusal_bytes(lookup(
                &occurrence_id("series", 1000).unwrap(),
                BOUNDS,
                |_, _| { vec![event(Some("series"), "work", 0, 2000, Some(0))] }
            )),
            expected
        );
        assert_eq!(
            refusal_bytes(lookup(&id, BOUNDS, |_, _| vec![event(
                Some("series"),
                "unbound",
                0,
                2000,
                Some(0)
            )])),
            expected
        );
    }

    #[test]
    fn all_day_events_project_spring_forward_and_fall_back_in_the_injected_zone() {
        for (start, end, start_date, end_date, hours) in [
            (
                "2025-10-04T14:00:00Z",
                "2025-10-05T13:00:00Z",
                "2025-10-05",
                "2025-10-06",
                23,
            ),
            (
                "2025-04-05T13:00:00Z",
                "2025-04-06T14:00:00Z",
                "2025-04-06",
                "2025-04-07",
                25,
            ),
        ] {
            let start_ms = seconds(start) as i64 * 1000;
            let end_ms = seconds(end) as i64 * 1000;
            let mut raw = event(Some("all-day"), "work", start_ms, end_ms, None);
            raw.all_day = true;
            let args = validate_args(
                Token::Calendar,
                "events.list",
                &json!({"from_ms": start_ms, "to_ms": end_ms}),
            )
            .unwrap();
            let page = event_call(
                "events.list",
                &args,
                &calendar_scope(),
                zone("Australia/Sydney"),
                (0, end_ms + 1),
                |_, _| std::iter::once(raw),
            )
            .unwrap();
            let wire = &page["items"][0];
            assert_eq!(wire["start_date"], start_date);
            assert_eq!(wire["end_date"], end_date);
            assert_eq!(wire["start_ms"], start_ms);
            assert_eq!(wire["end_ms"], start_ms + hours * 3_600_000);
        }
    }

    #[test]
    fn calendars_and_lists_supply_raw_titles_and_accounts_for_qualification() {
        let readings = || {
            [
                CalendarReading {
                    identifier: "personal".into(),
                    title: "Projects".into(),
                    source_title: Some("Home".into()),
                },
                CalendarReading {
                    identifier: "work".into(),
                    title: "Projects".into(),
                    source_title: Some("Office".into()),
                },
            ]
        };
        for (token, op) in [
            (Token::Calendar, "calendars.list"),
            (Token::Reminders, "lists.list"),
        ] {
            let key = token.info().scope_key;
            let scope = validate_scope(token, &json!({(key): ["personal", "work"]})).unwrap();
            let raw = readings().map(calendar_choice);
            assert_eq!(raw[0].label, "Projects");
            assert_eq!(raw[0].account.as_deref(), Some("Home"));
            assert_eq!(raw[1].label, "Projects");
            assert_eq!(raw[1].account.as_deref(), Some("Office"));
            let choices = build_choices_page(token, key, None, None, raw)
                .unwrap()
                .choices;
            assert_eq!(choices[0].label, "Projects (Home)");
            assert_eq!(choices[1].label, "Projects (Office)");

            let args = validate_args(token, op, &json!({})).unwrap();
            let bound = bound_calendars(&scope, readings().map(|reading| (reading, ()))).unwrap();
            let page = container_page(op, &args, &scope, bound).unwrap();
            assert_eq!(
                page["items"],
                json!([
                    {"id": "personal", "title": "Projects", "truncated": []},
                    {"id": "work", "title": "Projects", "truncated": []},
                ])
            );
            assert!(matches!(
                bound_calendars(
                    &scope,
                    readings().into_iter().take(1).map(|reading| (reading, ()))
                ),
                Err(ErrorCode::AbilityScopeStale)
            ));
        }
    }

    #[test]
    fn reminder_reads_filter_completed_and_project_due_dates_in_the_injected_zone() {
        let fixtures = || {
            let due = |hour, minute, day| DueDateComponents {
                year: Some(2025),
                month: Some(3),
                day: Some(day),
                hour,
                minute,
                second: None,
                nanosecond: None,
                time_zone: None,
            };
            [
                ReminderReading {
                    identifier: "date-only".into(),
                    calendar_identifier: Some("list".into()),
                    title: "All day".into(),
                    notes: Some("Note".into()),
                    due: Some(due(None, None, 10)),
                    completed: false,
                    completed_unix_seconds: None,
                },
                ReminderReading {
                    identifier: "floating-completed".into(),
                    calendar_identifier: Some("list".into()),
                    title: "Floating".into(),
                    notes: None,
                    due: Some(due(Some(2), Some(30), 9)),
                    completed: true,
                    completed_unix_seconds: Some(125.0),
                },
                ReminderReading {
                    identifier: "private".into(),
                    calendar_identifier: Some("unbound".into()),
                    title: "Private".into(),
                    notes: None,
                    due: None,
                    completed: false,
                    completed_unix_seconds: None,
                },
            ]
        };
        let scope = validate_scope(Token::Reminders, &json!({"list": ["list"]})).unwrap();
        let zone = zone("America/New_York");
        let list = |args| {
            let args = validate_args(Token::Reminders, "reminders.list", &args).unwrap();
            reminder_call("reminders.list", &args, &scope, zone, fixtures()).unwrap()
        };
        let default = list(json!({}));
        let with_completed = list(json!({"include_completed": true}));
        let visible = default["items"].as_array().unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0]["id"], "date-only");
        assert_eq!(
            visible[0]["due_ms"],
            seconds("2025-03-10T04:00:00Z") as i64 * 1000
        );
        let all = with_completed["items"].as_array().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0]["id"], "floating-completed");
        assert_eq!(
            all[0]["due_ms"],
            seconds("2025-03-09T07:00:00Z") as i64 * 1000
        );
        assert_eq!(all[0]["completed_ms"], 125_000);
        assert_eq!(all[1], visible[0]);

        let args = validate_args(
            Token::Reminders,
            "reminders.get",
            &json!({"id": "floating-completed"}),
        )
        .unwrap();
        assert_eq!(
            reminder_call("reminders.get", &args, &scope, zone, fixtures()).unwrap(),
            all[0]
        );
        let miss = |id| {
            let args =
                validate_args(Token::Reminders, "reminders.get", &json!({"id": id})).unwrap();
            refusal_bytes(reminder_call(
                "reminders.get",
                &args,
                &scope,
                zone,
                fixtures(),
            ))
        };
        assert_eq!(
            miss("private"),
            br#"{"type":"error","code":"ability_item_not_found"}"#
        );
        assert_eq!(miss("invented"), miss("private"));
    }
}
