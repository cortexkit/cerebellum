use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};

use cerebellum_ability::{
    label::{mail_account_label, MAX_LABEL_BYTES},
    mailboxes::{account_id, covering_account, is_account_id},
    page::ScopeChoice,
    Platform, Token,
};

use super::{
    card_text, store_option_id, PickError, PickLayers, PickOption, Sections, Surface, Target,
};

const MAX_OPTIONS: usize = 500;
const ACCOUNT_REACH: &str = "all mailboxes except Junk, Spam and Trash";

pub(super) fn mail(
    choices: Vec<ScopeChoice>,
    platform: Platform,
) -> Result<Vec<(PickOption, Target)>, PickError> {
    let mut accounts = BTreeMap::new();
    let mut boxes = Vec::new();
    for choice in choices {
        if is_account_id(&choice.id) {
            if accounts.insert(choice.id.clone(), choice).is_some() {
                return Err(PickError::unavailable(
                    Token::Mail.as_str(),
                    "choice_id_collision",
                ));
            }
        } else {
            boxes.push(choice);
        }
    }
    let mut labels = card_text::store_options(Token::Mail, &boxes).into_iter();
    let mut children = BTreeMap::<_, Vec<_>>::new();
    let mut standalone = Vec::new();
    for choice in boxes {
        let label = labels.next().expect("one label per mailbox");
        let parent = account_id(&choice.id).filter(|id| accounts.contains_key(id));
        if let Some(parent) = parent {
            let layers = PickLayers {
                name: Some(choice.label),
                parent: Some(store_option_id(Token::Mail, platform, &parent)),
                stays_out: covering_account(&choice.id).is_none(),
                more: None,
            };
            children
                .entry(parent)
                .or_default()
                .push(entry(platform, choice.id, label, None, layers));
        } else {
            standalone.push(entry(
                platform,
                choice.id,
                label,
                None,
                PickLayers::default(),
            ));
        }
    }
    let mut accounts: Vec<_> = accounts
        .into_values()
        .filter(|choice| children.contains_key(&choice.id))
        .collect();
    accounts.sort_by(|a, b| {
        a.label
            .to_lowercase()
            .cmp(&b.label.to_lowercase())
            .then_with(|| a.label.cmp(&b.label))
            .then_with(|| a.detail.cmp(&b.detail))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut name_counts = HashMap::new();
    for choice in &accounts {
        *name_counts.entry(choice.label.clone()).or_insert(0) += 1;
    }
    let mut labels = BTreeSet::new();
    let mut result = Vec::new();
    for choice in accounts {
        let name = choice.label;
        let address = choice
            .detail
            .as_deref()
            .filter(|address| name_counts[&name] > 1 && *address != name);
        let flat_label = |suffix: &str| {
            let room = MAX_LABEL_BYTES - " · ".len() - ACCOUNT_REACH.len() - suffix.len();
            let name = mail_account_label(&name, address, room);
            format!("{name} · {ACCOUNT_REACH}{suffix}")
        };
        let base = flat_label("");
        let label = if labels.insert(base.clone()) {
            base
        } else {
            (2..)
                .map(|i| flat_label(&format!(" · {i}")))
                .find(|label| labels.insert(label.clone()))
                .expect("there is an unused suffix")
        };
        let mut group = children.remove(&choice.id).expect("account has mailboxes");
        group.sort_by(|(a, _), (b, _)| {
            a.layers
                .name
                .cmp(&b.layers.name)
                .then_with(|| a.id.cmp(&b.id))
        });
        result.push(entry(
            platform,
            choice.id,
            label,
            choice.detail,
            PickLayers {
                name: Some(name),
                ..Default::default()
            },
        ));
        result.extend(group);
    }
    result.extend(standalone);
    Ok(result)
}

fn entry(
    platform: Platform,
    source_id: String,
    label: String,
    detail: Option<String>,
    layers: PickLayers,
) -> (PickOption, Target) {
    (
        PickOption {
            id: store_option_id(Token::Mail, platform, &source_id),
            label,
            detail,
            layers,
        },
        Target::Store {
            token: Token::Mail,
            id: source_id,
        },
    )
}

pub(super) fn cut(
    sections: &mut Sections,
    surface: Surface,
    saved: &BTreeSet<String>,
    platform: Platform,
) -> Result<(), PickError> {
    let count = sections
        .sections
        .iter()
        .map(|section| section.options.len())
        .sum::<usize>();
    let mut excess = count.saturating_sub(MAX_OPTIONS);
    for section in &mut sections.sections {
        let layered_mail = section.key == "mailbox"
            && platform == Platform::MacOs
            && section
                .options
                .iter()
                .any(|option| option.layers.name.is_some());
        if layered_mail && excess != 0 {
            let mut children = BTreeMap::<_, (usize, Vec<_>)>::new();
            for (index, option) in section.options.iter().enumerate() {
                if let Some(parent) = &option.layers.parent {
                    let (count, removable) = children.entry(parent.clone()).or_default();
                    *count += 1;
                    if !saved.contains(&option.id) {
                        removable.push(index);
                    }
                }
            }
            let mut largest: BinaryHeap<_> = children
                .iter()
                .filter(|(_, (_, removable))| !removable.is_empty())
                .map(|(parent, (count, _))| (*count, parent.clone()))
                .collect();
            let mut dropped = BTreeSet::new();
            let mut more = BTreeMap::<_, usize>::new();
            // After each removal, compare the remaining sizes again. This
            // leaves smaller accounts intact until the large ones match them.
            while excess != 0 {
                let Some((count, parent)) = largest.pop() else {
                    break;
                };
                let (_, removable) = children.get_mut(&parent).expect("listed account");
                dropped.insert(removable.pop().expect("removable mailbox"));
                *more.entry(parent.clone()).or_default() += 1;
                if !removable.is_empty() {
                    largest.push((count - 1, parent));
                }
                excess -= 1;
            }
            let targets = sections
                .targets
                .get_mut(section.key)
                .expect("section targets");
            let mut next = 0;
            section.options.retain_mut(|option| {
                let index = next;
                next += 1;
                if dropped.contains(&index) {
                    targets.remove(&option.id);
                    false
                } else {
                    option.layers.more = more.remove(&option.id);
                    true
                }
            });
        }
        if layered_mail {
            section.max = section.options.len();
        }
    }
    if surface.is_card() && excess != 0 {
        return Err(PickError::CardTooLarge);
    }
    Ok(())
}

pub(super) fn account_summary(label: &str) -> Option<String> {
    let (account, suffix) = label.rsplit_once(&format!(" · {ACCOUNT_REACH}"))?;
    Some(format!("{account}{suffix} (all mailboxes)"))
}
