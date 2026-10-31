//! What is set, as text, and the file it is kept in: dconf's keyfile form,
//! one section per directory.
//!
//! ```text
//! [power]
//! dim=300
//!
//! [wifi/networks/Home]
//! pmk=3f9a…
//! ```

use std::collections::BTreeMap;

use super::{Entry, matches};

pub(super) enum Edit {
    Set(String, String),
    /// A key, or everything in a directory.
    Reset(String),
}

pub(super) type Schema = &'static [&'static dyn Entry];

#[derive(Clone)]
pub(super) struct Store {
    pub schema: Schema,
    /// Path to the value as written, known to this build or not, valid or
    /// not: kept as it is until set again.
    values: BTreeMap<String, String>,
}

/// Whether `path` is `dir` or inside it.
pub(super) fn under(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches('/');
    path.strip_prefix(dir).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Store {
    pub const fn new(schema: Schema) -> Store {
        Store { schema, values: BTreeMap::new() }
    }

    pub fn entry(&self, path: &str) -> Option<&'static dyn Entry> {
        self.schema.iter().copied().find(|e| matches(e.path(), path))
    }

    /// Reads a settings file. Whatever is wrong with a line gets a warning
    /// and costs only that line; values are kept even when they are
    /// unknown or don't read.
    pub fn parse(schema: Schema, text: &str) -> (Store, Vec<String>) {
        let mut store = Store::new(schema);
        let mut warnings = Vec::new();
        let mut dir = String::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                dir = match section.trim_matches('/') {
                    "" => String::new(),
                    s => format!("/{s}"),
                };
                continue;
            }
            let Some((key, value)) = line.split_once('=').filter(|(k, _)| !k.trim().is_empty() && !k.contains('/')) else {
                warnings.push(format!("line {}: {line:?} is neither [directory] nor key=value; dropped", n + 1));
                continue;
            };
            let (path, value) = (format!("{dir}/{}", key.trim()), value.trim());
            match store.entry(&path) {
                None => warnings.push(format!("{path}: not a setting this build knows; kept as it is")),
                Some(e) => {
                    if let Err(why) = e.normalize(value) {
                        warnings.push(format!("{path}: {why}; using the default, {}", e.default_text()));
                    }
                }
            }
            if store.values.insert(path.clone(), value.to_owned()).is_some() {
                warnings.push(format!("{path}: set twice; the last one counts"));
            }
        }
        (store, warnings)
    }

    pub fn render(&self) -> String {
        let mut out = String::from("# dwindle's settings, read once at boot: change them with `settings`.\n");
        let mut section = None;
        for (path, value) in &self.values {
            let (dir, key) = path.rsplit_once('/').unwrap_or(("", path));
            if section != Some(dir) {
                out += &format!("\n[{}]\n", if dir.is_empty() { "/" } else { &dir[1..] });
                section = Some(dir);
            }
            out += &format!("{key}={value}\n");
        }
        out
    }

    pub fn text(&self, path: &str) -> Option<&str> {
        self.values.get(path).map(String::as_str)
    }

    /// What is set in `dir` or under it.
    pub fn set_under<'a>(&'a self, dir: &'a str) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
        self.values.iter().filter(move |(p, _)| under(p, dir)).map(|(p, v)| (p.as_str(), v.as_str()))
    }

    /// The names of the directories in `dir` that have something set.
    pub fn children(&self, dir: &str) -> Vec<String> {
        let prefix = format!("{}/", dir.trim_end_matches('/'));
        let mut names: Vec<String> = self
            .values
            .keys()
            .filter_map(|p| p.strip_prefix(&prefix)?.split_once('/').map(|(name, _)| name.to_owned()))
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Applies all of `edits` or, if any is wrong, none. Values are checked
    /// against the schema and written in their usual form. Returns the
    /// paths that changed.
    pub fn apply(&mut self, edits: &[Edit]) -> Result<Vec<String>, String> {
        let mut next = self.values.clone();
        for edit in edits {
            match edit {
                Edit::Set(path, text) => {
                    if !path.starts_with('/') || path[1..].split('/').any(str::is_empty) {
                        return Err(format!("{path:?} is not a path like /power/dim"));
                    }
                    let entry = self.entry(path).ok_or_else(|| format!("{path}: no such setting"))?;
                    let text = entry.normalize(text).map_err(|why| format!("{path}: {why}"))?;
                    next.insert(path.clone(), text);
                }
                Edit::Reset(dir) => next.retain(|p, _| !under(p, dir)),
            }
        }
        let mut changed: Vec<String> = next.iter().filter(|(p, v)| self.values.get(*p) != Some(v)).map(|(p, _)| p.clone()).collect();
        changed.extend(self.values.keys().filter(|p| !next.contains_key(*p)).cloned());
        self.values = next;
        Ok(changed)
    }
}
