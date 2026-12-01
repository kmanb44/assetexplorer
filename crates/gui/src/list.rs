//! Asset list model: search, class filter and sorting over `ObjectEntry`s.
//!
//! Pure logic (no egui) so it can be unit-tested; the view is recomputed only
//! when inputs change.

use assetexplorer_core::ObjectEntry;
use regex::RegexBuilder;
use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortColumn {
    Name,
    Type,
    Size,
    Container,
    PathId,
}

impl SortColumn {
    pub const ALL: [SortColumn; 5] = [
        SortColumn::Name,
        SortColumn::Type,
        SortColumn::Size,
        SortColumn::Container,
        SortColumn::PathId,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SortColumn::Name => "Name",
            SortColumn::Type => "Type",
            SortColumn::Size => "Size",
            SortColumn::Container => "Container",
            SortColumn::PathId => "PathID",
        }
    }
}

/// Short container name for display (last path component of the source).
pub fn container_name(source: &str) -> &str {
    source.rsplit(['/', '\\']).next().unwrap_or(source)
}

#[derive(Debug)]
pub struct ListState {
    pub search: String,
    pub regex_mode: bool,
    /// Class names to show; empty = all classes.
    pub class_filter: BTreeSet<String>,
    pub sort: SortColumn,
    pub ascending: bool,
    pub regex_error: Option<String>,
    view: Vec<usize>,
    dirty: bool,
}

impl Default for ListState {
    fn default() -> Self {
        Self {
            search: String::new(),
            regex_mode: false,
            class_filter: BTreeSet::new(),
            sort: SortColumn::Type,
            ascending: true,
            regex_error: None,
            view: Vec::new(),
            dirty: true,
        }
    }
}

impl ListState {
    /// Call after changing any filter/sort input or the entry list.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Click on a column header: sort by it, toggling direction on repeat.
    pub fn sort_by(&mut self, column: SortColumn) {
        if self.sort == column {
            self.ascending = !self.ascending;
        } else {
            self.sort = column;
            self.ascending = true;
        }
        self.dirty = true;
    }

    /// Indices into `entries` that pass the filters, in display order.
    pub fn view(&mut self, entries: &[ObjectEntry]) -> &[usize] {
        if self.dirty {
            match compute_view(
                entries,
                &self.search,
                self.regex_mode,
                &self.class_filter,
                self.sort,
                self.ascending,
            ) {
                Ok(v) => {
                    self.view = v;
                    self.regex_error = None;
                }
                Err(e) => {
                    self.view.clear();
                    self.regex_error = Some(e);
                }
            }
            self.dirty = false;
        }
        &self.view
    }
}

/// Filter and sort. `Err` carries a regex compile error.
pub fn compute_view(
    entries: &[ObjectEntry],
    search: &str,
    regex_mode: bool,
    class_filter: &BTreeSet<String>,
    sort: SortColumn,
    ascending: bool,
) -> Result<Vec<usize>, String> {
    let search = search.trim();
    let matcher: Box<dyn Fn(&str) -> bool> = if search.is_empty() {
        Box::new(|_| true)
    } else if regex_mode {
        let re = RegexBuilder::new(search)
            .case_insensitive(true)
            .size_limit(1 << 20)
            .build()
            .map_err(|e| e.to_string())?;
        Box::new(move |s| re.is_match(s))
    } else {
        let needle = search.to_lowercase();
        Box::new(move |s| s.to_lowercase().contains(&needle))
    };

    let mut view: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| class_filter.is_empty() || class_filter.contains(&e.class_name))
        .filter(|(_, e)| {
            search.is_empty()
                || e.name.as_deref().is_some_and(&matcher)
                || matcher(container_name(&e.source))
                || matcher(&e.path_id.to_string())
        })
        .map(|(i, _)| i)
        .collect();

    view.sort_by(|&a, &b| {
        let (ea, eb) = (&entries[a], &entries[b]);
        let ord = match sort {
            SortColumn::Name => ea
                .name
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .cmp(&eb.name.as_deref().unwrap_or("").to_lowercase()),
            SortColumn::Type => ea.class_name.cmp(&eb.class_name),
            SortColumn::Size => ea.byte_size.cmp(&eb.byte_size),
            SortColumn::Container => container_name(&ea.source).cmp(container_name(&eb.source)),
            SortColumn::PathId => ea.path_id.cmp(&eb.path_id),
        }
        .then_with(|| ea.file_index.cmp(&eb.file_index))
        .then_with(|| ea.path_id.cmp(&eb.path_id));
        if ascending { ord } else { ord.reverse() }
    });
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path_id: i64, class: &str, name: Option<&str>, size: u32) -> ObjectEntry {
        ObjectEntry {
            path_id,
            class_id: 0,
            class_name: class.to_owned(),
            name: name.map(str::to_owned),
            source: "Data/sharedassets0.assets".to_owned(),
            byte_size: size,
            file_index: 0,
        }
    }

    fn entries() -> Vec<ObjectEntry> {
        vec![
            entry(3, "Texture2D", Some("Wall"), 300),
            entry(1, "Mesh", Some("chair"), 100),
            entry(2, "Texture2D", Some("Floor"), 200),
            entry(4, "GameObject", None, 50),
        ]
    }

    #[test]
    fn substring_search_is_case_insensitive() {
        let v = compute_view(
            &entries(),
            "WALL",
            false,
            &BTreeSet::new(),
            SortColumn::PathId,
            true,
        )
        .expect("no regex");
        assert_eq!(v, vec![0]);
    }

    #[test]
    fn regex_search_and_errors() {
        let v = compute_view(
            &entries(),
            "^(wall|floor)$",
            true,
            &BTreeSet::new(),
            SortColumn::PathId,
            true,
        )
        .expect("valid regex");
        assert_eq!(v, vec![2, 0]);
        assert!(
            compute_view(
                &entries(),
                "(",
                true,
                &BTreeSet::new(),
                SortColumn::Name,
                true
            )
            .is_err()
        );
    }

    #[test]
    fn class_filter_and_sorting() {
        let filter: BTreeSet<String> = ["Texture2D".to_owned()].into();
        let v = compute_view(&entries(), "", false, &filter, SortColumn::Size, false).expect("ok");
        assert_eq!(v, vec![0, 2]);
        let all = compute_view(
            &entries(),
            "",
            false,
            &BTreeSet::new(),
            SortColumn::Name,
            true,
        )
        .expect("ok");
        // Unnamed sorts first, then chair, Floor, Wall (case-insensitive).
        assert_eq!(all, vec![3, 1, 2, 0]);
    }

    #[test]
    fn sort_toggle() {
        let mut s = ListState::default();
        s.sort_by(SortColumn::Size);
        assert!(s.ascending);
        s.sort_by(SortColumn::Size);
        assert!(!s.ascending);
        let es = entries();
        assert_eq!(s.view(&es), &[0, 2, 1, 3]);
    }
}
