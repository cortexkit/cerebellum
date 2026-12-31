use std::{fmt, sync::OnceLock};

use cortexkit_causes::{CauseList, Text};
use serde::{
    de::{DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor},
    Deserializer,
};
use serde_json::{json, Map, Value};

use crate::consent_card::{Phrase, Said};

const MAX_ROW_WORDS_BYTES: usize = 1024;

/// A report's English label and, when supported, the facts that produce it.
#[derive(Clone)]
pub struct ReportLabel {
    pub(super) english: String,
    pub(super) words: Option<Value>,
}

impl ReportLabel {
    /// Keep a label in English if truncation or names made it differ from the phrase.
    pub fn with_phrase(english: String, phrase: Option<Phrase>) -> Self {
        let words = phrase
            .map(Said::from)
            .and_then(|said| (said.english() == english).then(|| said.sent()).flatten());
        let words = words.and_then(|scope| valid(json!({"scope_label": scope})));
        Self { english, words }
    }

    pub fn english(&self) -> &str {
        &self.english
    }
}

impl From<String> for ReportLabel {
    fn from(english: String) -> Self {
        Self {
            english,
            words: None,
        }
    }
}

impl From<&str> for ReportLabel {
    fn from(english: &str) -> Self {
        english.to_owned().into()
    }
}

pub(super) fn read<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Value>, D::Error> {
    Ok(WordObject(4).deserialize(input)?.and_then(valid))
}

// Only an object with a phrase, its values and a named ability can be valid. Skip
// other shapes without recursing into them: a broken translation isn't a broken report.
struct WordObject(u8);

impl<'de> DeserializeSeed<'de> for WordObject {
    type Value = Option<Value>;

    fn deserialize<D: Deserializer<'de>>(self, input: D) -> Result<Self::Value, D::Error> {
        input.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for WordObject {
    type Value = Option<Value>;

    fn expecting(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str("optional facts about the scope label")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut values = Map::new();
        let mut valid = self.0 != 0;
        while let Some(key) = map.next_key::<String>()? {
            if !valid || key.len() > 64 || values.len() >= 5 || values.contains_key(&key) {
                map.next_value::<IgnoredAny>()?;
                valid = false;
                continue;
            }
            if let Some(value) = map.next_value_seed(WordObject(self.0 - 1))? {
                values.insert(key, value);
            } else {
                valid = false;
            }
        }
        Ok(valid.then_some(Value::Object(values)))
    }

    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
        Ok((value.len() <= MAX_ROW_WORDS_BYTES).then(|| Value::from(value)))
    }

    fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
        Ok(Some(Value::from(value)))
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }
    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

fn valid(words: Value) -> Option<Value> {
    let fields = words.as_object()?;
    let scope = fields.get("scope_label")?;
    if fields.len() != 1 || words.to_string().len() > MAX_ROW_WORDS_BYTES {
        return None;
    }
    if !matches!(
        scope["code"].as_str(),
        Some(
            "the_ability" | "ability_all_chats" | "ability_with_count" | "ability_with_two_counts"
        )
    ) || scope.get("module").is_some()
    {
        return None;
    }
    let text = Text::from_json(scope).ok()?;
    static LIST: OnceLock<CauseList> = OnceLock::new();
    (LIST.get_or_init(crate::causes::list).allows_text(&text) == Ok(0)).then_some(words)
}

/// Remove words without changing the report identity, attribution or English.
pub(super) fn strip_wire_words(params: &mut Value) -> bool {
    let Some(rows) = params["rows"].as_array_mut() else {
        return false;
    };
    let mut had_words = false;
    for row in rows.iter_mut().filter_map(Value::as_object_mut) {
        had_words |= row.remove("words").is_some();
    }
    had_words
}
