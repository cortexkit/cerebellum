use std::collections::HashSet;

use objc2_core_foundation::{
    CFData, CFDictionary, CFPropertyListCreateWithData, CFRetained, CFString, CFType,
};

use super::NotesError;

const MARKS: &str = "/System/Applications/Notes.app/Contents/Resources/Localizable.loctable";
const FOLDERS: &str =
    "/System/Library/PrivateFrameworks/NotesShared.framework/Resources/Localizable.loctable";
/// Both tables have about 45 languages. One with fewer isn't the table meant here.
const FEWEST_LANGUAGES: usize = 10;

/// What Notes calls some things, in every language it speaks. Notes answers with
/// these words in the app's own language and gives no other sign of what they mean:
/// the button before a checklist item always says that it isn't selected.
pub struct NotesWords {
    ticked: HashSet<String>,
    unticked: HashSet<String>,
    recently_deleted: HashSet<String>,
}

impl NotesWords {
    pub fn read() -> Result<Self, NotesError> {
        let marks = Table::read(MARKS)?;
        Ok(Self {
            ticked: marks.words("checklist item, completed")?,
            unticked: marks.words("checklist item, incomplete")?,
            recently_deleted: Table::read(FOLDERS)?.words("Recently Deleted")?,
        })
    }

    /// Whether a list item with this mark is ticked, or `None` when it isn't a
    /// checklist item or the words don't decide it.
    pub fn is_ticked(&self, mark: &str) -> Option<bool> {
        let mark = mark.trim();
        match (self.ticked.contains(mark), self.unticked.contains(mark)) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }

    /// A folder that the person made can have such a name, too.
    pub fn is_recently_deleted(&self, folder: &str) -> bool {
        self.recently_deleted.contains(folder)
    }
}

/// The texts of one app or framework: a dictionary for each language.
struct Table(CFRetained<CFDictionary<CFString, CFType>>);

impl Table {
    fn read(path: &str) -> Result<Self, NotesError> {
        let bytes = std::fs::read(path).map_err(|_| NotesError::Unavailable)?;
        // SAFETY: the data outlives the call, and null means that neither the
        // format nor the error is wanted.
        let table = unsafe {
            CFPropertyListCreateWithData(
                None,
                Some(&CFData::from_bytes(&bytes)),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        }
        .and_then(|table| table.downcast::<CFDictionary>().ok())
        .ok_or(NotesError::BadReply)?;
        // SAFETY: a property list's dictionaries have strings as keys.
        Ok(Self(unsafe { CFRetained::cast_unchecked(table) }))
    }

    fn words(&self, key: &str) -> Result<HashSet<String>, NotesError> {
        let key = CFString::from_str(key);
        let (_, languages) = self.0.to_vecs();
        let words: Vec<_> = languages
            .iter()
            .filter_map(|language| language.downcast_ref::<CFDictionary>())
            .filter_map(|language| {
                // SAFETY: as above.
                unsafe { language.cast_unchecked::<CFString, CFType>() }.get(&key)
            })
            .filter_map(|word| Some(word.downcast_ref::<CFString>()?.to_string()))
            .filter(|word| !word.trim().is_empty())
            .collect();
        if words.len() < FEWEST_LANGUAGES {
            return Err(NotesError::BadReply);
        }
        Ok(words.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_own_words_tell_a_tick_and_the_deleted_folder_in_any_language() {
        let words = NotesWords::read().unwrap();
        for (mark, ticked) in [
            ("checklist item, completed", Some(true)),
            ("checklist item, incomplete ", Some(false)),
            ("Checklisteneintrag, abgeschlossen", Some(true)),
            ("Checklisteneintrag, nicht abgeschlossen", Some(false)),
            ("•", None),
            ("1.", None),
            ("", None),
        ] {
            assert_eq!(words.is_ticked(mark), ticked, "{mark}");
        }
        assert!(words.ticked.is_disjoint(&words.unticked));
        for folder in ["Recently Deleted", "Zuletzt gelöscht"] {
            assert!(words.is_recently_deleted(folder));
        }
        assert!(!words.is_recently_deleted("Notes"));
    }
}
