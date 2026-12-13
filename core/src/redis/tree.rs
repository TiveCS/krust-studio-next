use std::collections::{BTreeMap, BTreeSet, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyTreeRow {
    Folder {
        prefix: String,
        name: String,
        depth: usize,
        open: bool,
        count: usize,
    },
    Key {
        full_key: String,
        name: String,
        depth: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct LeafKey {
    name: String,
    full_key: String,
}

struct KeyPath<'a> {
    folders: Vec<&'a str>,
    leaf: &'a str,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Node {
    folders: BTreeMap<String, Node>,
    keys: BTreeSet<LeafKey>,
    count: usize,
}

impl Node {
    fn insert(&mut self, folders: &[&str], leaf: &str, full_key: &str) -> bool {
        if let Some((&head, rest)) = folders.split_first() {
            let child = self.folders.entry(head.to_owned()).or_default();
            let inserted = child.insert(rest, leaf, full_key);
            if inserted {
                self.count += 1;
            }
            inserted
        } else {
            let inserted = self.keys.insert(LeafKey {
                name: leaf.to_owned(),
                full_key: full_key.to_owned(),
            });
            if inserted {
                self.count += 1;
            }
            inserted
        }
    }

    fn flatten(
        &self,
        parent_prefix: &str,
        depth: usize,
        expanded: &HashSet<String>,
        out: &mut Vec<KeyTreeRow>,
    ) {
        for (name, child) in &self.folders {
            let prefix = if parent_prefix.is_empty() {
                name.clone()
            } else {
                format!("{parent_prefix}:{name}")
            };
            let open = expanded.contains(&prefix);
            out.push(KeyTreeRow::Folder {
                prefix: prefix.clone(),
                name: name.clone(),
                depth,
                open,
                count: child.count,
            });
            if open {
                child.flatten(&prefix, depth + 1, expanded, out);
            }
        }
        for key in &self.keys {
            out.push(KeyTreeRow::Key {
                full_key: key.full_key.clone(),
                name: key.name.clone(),
                depth,
            });
        }
    }
}

/// A deterministic tree built from loaded Redis keys split on `:`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyTree {
    root: Node,
}

impl KeyTree {
    /// Builds a tree by splitting each key on `:` into folder prefixes and a
    /// leaf segment.
    ///
    /// Leading, trailing, and consecutive colons stay attached to their
    /// adjacent non-colon text (and colon-only keys stay a single root leaf) so
    /// folder names are never empty and distinct keys never collide. An empty
    /// key `""` stays a single root leaf with an empty name.
    pub fn build(keys: &[String]) -> Self {
        let mut root = Node::default();
        for key in keys {
            let path = split_key_path(key);
            root.insert(&path.folders, path.leaf, key);
        }
        Self { root }
    }

    pub fn len(&self) -> usize {
        self.root.count
    }

    pub fn is_empty(&self) -> bool {
        self.root.count == 0
    }

    /// Flattens the visible rows with folders first (alphabetical) and leaf
    /// keys second (alphabetical) at every level.
    pub fn flatten(&self, expanded: &HashSet<String>) -> Vec<KeyTreeRow> {
        let mut rows = Vec::new();
        self.root.flatten("", 0, expanded, &mut rows);
        rows
    }
}

fn split_key_path(key: &str) -> KeyPath<'_> {
    let bytes = key.as_bytes();
    let Some(last_non_colon) = bytes.iter().rposition(|&b| b != b':') else {
        return KeyPath {
            folders: Vec::new(),
            leaf: key,
        };
    };

    let mut folders = Vec::new();
    let mut start = 0usize;
    let mut seg_has_non_colon = false;

    for (idx, &byte) in bytes.iter().enumerate() {
        if byte == b':' {
            if seg_has_non_colon && idx < last_non_colon {
                folders.push(&key[start..idx]);
                start = idx + 1;
                seg_has_non_colon = false;
            }
        } else {
            seg_has_non_colon = true;
        }
    }

    KeyPath {
        folders,
        leaf: &key[start..],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    fn expanded(list: &[&str]) -> HashSet<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn builds_nested_folders_with_counts_and_deterministic_order() {
        let tree = KeyTree::build(&keys(&[
            "zeta",
            "user:2:name",
            "user:1:name",
            "user:1:email",
            "alpha",
            "cache:home",
        ]));
        assert_eq!(tree.len(), 6);

        let collapsed = tree.flatten(&HashSet::new());
        assert_eq!(
            collapsed,
            vec![
                KeyTreeRow::Folder {
                    prefix: "cache".into(),
                    name: "cache".into(),
                    depth: 0,
                    open: false,
                    count: 1,
                },
                KeyTreeRow::Folder {
                    prefix: "user".into(),
                    name: "user".into(),
                    depth: 0,
                    open: false,
                    count: 3,
                },
                KeyTreeRow::Key {
                    full_key: "alpha".into(),
                    name: "alpha".into(),
                    depth: 0,
                },
                KeyTreeRow::Key {
                    full_key: "zeta".into(),
                    name: "zeta".into(),
                    depth: 0,
                },
            ]
        );

        let open_user = tree.flatten(&expanded(&["user", "user:1"]));
        assert_eq!(
            open_user,
            vec![
                KeyTreeRow::Folder {
                    prefix: "cache".into(),
                    name: "cache".into(),
                    depth: 0,
                    open: false,
                    count: 1,
                },
                KeyTreeRow::Folder {
                    prefix: "user".into(),
                    name: "user".into(),
                    depth: 0,
                    open: true,
                    count: 3,
                },
                KeyTreeRow::Folder {
                    prefix: "user:1".into(),
                    name: "1".into(),
                    depth: 1,
                    open: true,
                    count: 2,
                },
                KeyTreeRow::Key {
                    full_key: "user:1:email".into(),
                    name: "email".into(),
                    depth: 2,
                },
                KeyTreeRow::Key {
                    full_key: "user:1:name".into(),
                    name: "name".into(),
                    depth: 2,
                },
                KeyTreeRow::Folder {
                    prefix: "user:2".into(),
                    name: "2".into(),
                    depth: 1,
                    open: false,
                    count: 1,
                },
                KeyTreeRow::Key {
                    full_key: "alpha".into(),
                    name: "alpha".into(),
                    depth: 0,
                },
                KeyTreeRow::Key {
                    full_key: "zeta".into(),
                    name: "zeta".into(),
                    depth: 0,
                },
            ]
        );
    }

    #[test]
    fn key_equal_to_folder_prefix_keeps_both() {
        let tree = KeyTree::build(&keys(&["user", "user:1", "user:1:role"]));
        let rows = tree.flatten(&expanded(&["user", "user:1"]));
        assert_eq!(
            rows,
            vec![
                KeyTreeRow::Folder {
                    prefix: "user".into(),
                    name: "user".into(),
                    depth: 0,
                    open: true,
                    count: 2,
                },
                KeyTreeRow::Folder {
                    prefix: "user:1".into(),
                    name: "1".into(),
                    depth: 1,
                    open: true,
                    count: 1,
                },
                KeyTreeRow::Key {
                    full_key: "user:1:role".into(),
                    name: "role".into(),
                    depth: 2,
                },
                KeyTreeRow::Key {
                    full_key: "user:1".into(),
                    name: "1".into(),
                    depth: 1,
                },
                KeyTreeRow::Key {
                    full_key: "user".into(),
                    name: "user".into(),
                    depth: 0,
                },
            ]
        );
    }

    #[test]
    fn handles_leading_trailing_consecutive_and_empty_segments() {
        let input = keys(&[
            ":lead",
            ":lead:child",
            "trail:",
            "a:b:",
            "a::b",
            "a:b",
            "a::b:c",
            "a:b:c",
            ":::",
            "",
        ]);
        let tree = KeyTree::build(&input);
        assert_eq!(tree.len(), input.len());

        let rows = tree.flatten(&expanded(&[":lead", "a", "a::b", "a:b"]));
        let leaf_keys: HashSet<&str> = rows
            .iter()
            .filter_map(|row| match row {
                KeyTreeRow::Key { full_key, .. } => Some(full_key.as_str()),
                KeyTreeRow::Folder { name, .. } => {
                    assert!(!name.is_empty(), "folders should never have empty names");
                    None
                }
            })
            .collect();
        for expected_key in &input {
            assert!(
                leaf_keys.contains(expected_key.as_str()),
                "missing {expected_key:?} in {rows:?}"
            );
        }
    }

    #[test]
    fn deduplicates_identical_keys_in_counts() {
        let tree = KeyTree::build(&keys(&["a:1", "a:1", "a:2"]));
        assert_eq!(tree.len(), 2);
        let rows = tree.flatten(&HashSet::new());
        assert_eq!(
            rows,
            vec![KeyTreeRow::Folder {
                prefix: "a".into(),
                name: "a".into(),
                depth: 0,
                open: false,
                count: 2,
            }]
        );
    }
}
