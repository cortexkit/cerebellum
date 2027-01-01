use cerebellum_ability::{
    changes::{
        decode,
        target::{PlaceResolution, TargetStore},
    },
    helper_server::pim_changes::expected_result,
};
use serde_json::json;

use super::*;

// Tuesday, 3 November 2026, 18:00 UTC. Berlin is one hour ahead of UTC then.
pub(super) const SIX: i64 = 1_793_728_800_000;

/// One change and what the helper found for it.
pub(super) struct Case {
    pub(super) ability: &'static str,
    pub(super) action: &'static str,
    /// The input without the place and the item.
    pub(super) fields: Option<serde_json::Value>,
    pub(super) details: serde_json::Value,
    pub(super) before: Option<serde_json::Value>,
    /// Ids, kinds and sharing of the affected places. The first is requested.
    pub(super) places: Vec<(&'static str, &'static str, serde_json::Value)>,
    pub(super) place: serde_json::Value,
    pub(super) other_groups: serde_json::Value,
    pub(super) zone: Option<&'static str>,
}

impl Case {
    fn change(&self) -> Change {
        let key = match self.ability {
            "reminders" => "list",
            "calendar" => "calendar",
            _ => "group",
        };
        let mut input = json!({key: self.places[0].0});
        if self.before.is_some() {
            input["id"] = json!("item");
            input["revision"] = json!("1");
        }
        if let Some(fields) = &self.fields {
            input["fields"] = fields.clone();
        }
        let ability = format!("@cortexkit/ability-{}", self.ability);
        decode(&ability, self.action, input.to_string().as_bytes()).unwrap()
    }

    fn inspection(&self) -> Inspection {
        let facts: Vec<_> = self
            .places
            .iter()
            .map(|(id, kind, sharing)| {
                json!({"id": id, "resolution": {"unique": {"source": "source", "kind": kind,
                    "access": "write", "sharing": sharing}}})
            })
            .collect();
        let subject = match &self.before {
            Some(before) => json!({"kind": "existing", "before": before, "fresh": {
                "place": self.places[0].0, "item": "item", "revision": "1", "complete": "yes",
                "details": self.details}}),
            None => json!({"kind": "create", "destination": self.details}),
        };
        serde_json::from_value(json!({"store": {"readable": facts}, "subject": subject,
            "place": self.place, "other_groups": self.other_groups}))
        .unwrap()
    }

    #[cfg(test)]
    pub(super) fn try_text(&self) -> Shown<String> {
        self.render().map(|preview| preview.text)
    }

    pub(super) fn render(&self) -> Shown<RenderedPreview> {
        let (change, inspection) = (self.change(), self.inspection());
        let expected = expected_result(&change, &inspection).unwrap();
        let TargetStore::Readable(places) = &inspection.store else {
            unreachable!()
        };
        let sharing = places
            .iter()
            .map(|place| match &place.resolution {
                PlaceResolution::Unique(found) => (place.id.clone(), found.sharing.clone()),
                _ => unreachable!(),
            })
            .collect();
        Preview {
            change: &change,
            inspection: &inspection,
            expected: &expected,
            sharing: &sharing,
            computer: Some("Studio"),
            zone: self
                .zone
                .map(|zone| SourceTimeZone::from_iana_name(Some(zone)).unwrap()),
            shows_a_time: Cell::new(false),
        }
        .render()
    }

    #[cfg(test)]
    pub(super) fn text(&self) -> String {
        let text = self.try_text().ok().expect("a complete text");
        assert!(!text.to_lowercase().contains("agent"), "{text}");
        text
    }

    #[track_caller]
    #[cfg(test)]
    pub(super) fn refuses_as_unknown(&self) {
        assert!(matches!(self.try_text(), Err(PreviewError::Unknown)));
    }
}

pub(super) fn reminder(action: &'static str, before: serde_json::Value) -> Case {
    Case {
        ability: "reminders",
        action,
        fields: None,
        details: json!({"reminders": {"recurring": "no", "due": "instant"}}),
        before: Some(json!({"store": "reminder", "values": before})),
        places: vec![("home", "list", json!("unknown"))],
        place: json!({"name": "Groceries", "account": "iCloud", "name_unique": "yes"}),
        other_groups: json!([]),
        zone: Some("Europe/Berlin"),
    }
}

pub(super) fn milk() -> serde_json::Value {
    json!({"title": "Buy milk", "notes": "Oat\nor soy", "due": {"kind": "instant", "due_ms": SIX},
        "alerts": [
            {"kind": "absolute", "at_ms": SIX},
            {"kind": "absolute", "at_ms": SIX},
            {"kind": "location", "place": "Shop", "proximity": "enter"},
            {"kind": "relative", "offset_ms": -5_400_000},
        ],
        "alerts_at_due": 1, "done": false, "completion": {"kind": "none"}})
}

pub(crate) fn reminder_sample() -> RenderedPreview {
    reminder("reminders.complete", milk())
        .render()
        .ok()
        .unwrap()
}
