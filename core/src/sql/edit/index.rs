use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash as _, Hasher as _},
};

use super::{DraftId, Entry, Place};

/// Where each entry sits in the list of entries.
#[derive(Clone, Debug, Default)]
pub(super) struct Index {
    /// By the hash of the key's texts, so a lookup from a row's cells copies
    /// no key. Keys that share a hash share a slot.
    rows: HashMap<u64, Vec<usize>>,
    drafts: HashMap<DraftId, usize>,
    top: Vec<usize>,
    end: Vec<usize>,
}

impl Index {
    pub fn push(&mut self, at: usize, entry: &Entry) {
        match entry {
            Entry::Row(edit) => {
                let key = edit.key.columns().iter();
                let hash = hash(key.map(|(_, text)| Some(text.as_str())));
                let hash = hash.expect("each part of a stored key is text");
                self.rows.entry(hash).or_default().push(at);
            }
            Entry::Draft(draft) => {
                self.drafts.insert(draft.id, at);
                match draft.place {
                    Place::Top => self.top.push(at),
                    Place::End => self.end.push(at),
                }
            }
        }
    }

    /// The entries whose key may be `key`. `None` when a part of the key is
    /// not text, or when no entry has it.
    pub fn rows<'a>(&self, key: impl Iterator<Item = Option<&'a str>>) -> Option<&[usize]> {
        self.rows.get(&hash(key)?).map(Vec::as_slice)
    }

    pub fn draft(&self, id: DraftId) -> Option<usize> {
        self.drafts.get(&id).copied()
    }

    pub fn drafts(&self, place: Place) -> &[usize] {
        match place {
            Place::Top => &self.top,
            Place::End => &self.end,
        }
    }
}

/// `None` when a part of the key is not text.
fn hash<'a>(key: impl Iterator<Item = Option<&'a str>>) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    for text in key {
        text?.hash(&mut hasher);
    }
    Some(hasher.finish())
}
