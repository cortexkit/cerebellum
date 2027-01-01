use super::super::{serving, AbilityPlane, Availability, Refusal, StatusSource};
use super::status::Block;
use cerebellum_ability::{
    filter::TaggedItem, items::Event, page::ScopeChoice, tokens::Platform, BoundScope, Item, Token,
    ValidatedArgs,
};
use std::sync::{Arc, Mutex};

pub fn plane(platform: Platform, source: Arc<dyn StatusSource>) -> AbilityPlane {
    AbilityPlane::new(platform, source, true)
}

pub fn before_read(plane: &mut AbilityPlane, action: impl Fn() + Send + Sync + 'static) {
    plane.before_read = Some(Arc::new(action));
}

pub fn unit(plane: &AbilityPlane, token: Token) -> Option<&crate::ability_source::SourceUnit> {
    plane.units.for_token(token)
}

pub fn set_helper_for_changes(
    plane: &mut AbilityPlane,
    launcher: Arc<dyn crate::ability_helper::Launcher>,
) {
    plane.helpers =
        Some(super::super::helper::Helpers::new("build".into(), launcher).past_startup());
}

pub fn set_helper(
    plane: &mut AbilityPlane,
    commit: String,
    launcher: Arc<dyn crate::ability_helper::Launcher>,
) {
    plane.helpers = Some(super::super::helper::Helpers::new(commit, launcher));
}

pub fn set_macos_version(plane: &mut AbilityPlane, major: u32) {
    plane.macos_14_or_newer = super::super::macos_14_or_newer(Ok(major));
}

pub fn set_platform(plane: &mut AbilityPlane, platform: Platform) {
    plane.platform = platform;
}

pub fn plane_with_version(
    platform: Platform,
    source: Arc<dyn StatusSource>,
    macos_14_or_newer: bool,
) -> AbilityPlane {
    AbilityPlane::new(platform, source, macos_14_or_newer)
}

pub fn native_readers(platform: Platform, source: Arc<dyn StatusSource>) -> AbilityPlane {
    AbilityPlane::with_readers(platform, source, true)
}

pub fn unavailable_readers(platform: Platform) -> AbilityPlane {
    AbilityPlane::new(
        platform,
        Arc::new(super::super::UnavailableSource(platform)),
        true,
    )
}

#[derive(Default)]
pub struct FakeStore {
    pub steps: Mutex<Vec<&'static str>>,
    pub scopes: Mutex<Vec<(BoundScope, usize, String)>>,
    pub availability: Option<&'static str>,
    pub events: Vec<Event>,
    pub read_error: Option<Refusal>,
    pub block_read: Option<Arc<Block>>,
}

pub fn fake_calendar_plane() -> AbilityPlane {
    AbilityPlane::new(Platform::Linux, Arc::new(FakeStore::default()), true)
}

pub fn counting_mail_plane() -> (AbilityPlane, impl Fn() -> bool) {
    let source = Arc::new(FakeStore::default());
    let plane = AbilityPlane::new(
        Platform::MacOs,
        Arc::clone(&source) as Arc<dyn StatusSource>,
        true,
    );
    (plane, move || {
        source.steps.lock().unwrap().contains(&"read")
    })
}

impl StatusSource for FakeStore {
    fn status(&self, tokens: &'static [Token]) -> Result<Vec<(Token, Availability)>, ()> {
        self.steps.lock().unwrap().push("status");
        Ok(tokens
            .iter()
            .map(|&token| {
                (
                    token,
                    Availability {
                        unavailable_reason: self.availability,
                    },
                )
            })
            .collect())
    }

    fn choices(&self, token: Token) -> Result<Vec<ScopeChoice>, Refusal> {
        assert!(matches!(token, Token::Calendar | Token::Mail), "{token:?}");
        self.steps.lock().unwrap().push("choices");
        Ok(["first", "second"]
            .map(|id| ScopeChoice {
                id: id.into(),
                label: id.into(),
                account: None,
                kind: None,
                detail: None,
            })
            .into())
    }

    fn read(
        &self,
        token: Token,
        op: &str,
        args: &ValidatedArgs,
        scope: &BoundScope,
    ) -> Result<serving::SourceRead, Refusal> {
        assert_eq!(token, scope.token());
        self.steps.lock().unwrap().push("read");
        self.scopes
            .lock()
            .unwrap()
            .push((scope.clone(), args.limit().unwrap_or(0), op.to_owned()));
        if let Some(block) = &self.block_read {
            block.started.notify_one();
            let mut done = block.done.lock().unwrap();
            while !*done {
                done = block.wake.wait(done).unwrap();
            }
        }
        if let Some(error) = self.read_error {
            return Err(error);
        }
        Ok(serving::SourceRead {
            containers: ["first", "second", "bound", "outside"]
                .into_iter()
                .map(str::to_owned)
                .collect(),
            time_zone: Some("America/New_York".into()),
            omitted: 0,
            records: self
                .events
                .iter()
                .cloned()
                .map(|event| serving::SourceRecord {
                    tagged: TaggedItem::from_item(Item::Event(event)),
                    reminder_due: None,
                })
                .collect(),
        })
    }
}
