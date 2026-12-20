//! What a file browser shows and what is selected in it: one folder's loaded
//! entries, filtered and sorted. Does no I/O and knows nothing about drawing.
//!
//! To load entries, take a [`PageRequest`] from [`Browser::begin_page`], run it
//! on any thread, and hand the result to [`Browser::finish_page`].

use std::{cmp::Ordering, collections::BTreeSet};

use crate::s3::{self, Client, Entry, Error, Page, Result};

/// Rows left below the visible ones when the next page is fetched.
const READ_AHEAD: usize = 50;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SortBy {
    Name,
    Size,
    Modified,
}

/// One page to fetch. Holds all it needs, so it can be sent to a worker.
#[derive(Clone, Debug)]
pub struct PageRequest {
    /// The listing it belongs to; `finish_page` wants it back.
    pub listing: u64,
    prefix: String,
    token: Option<String>,
}

impl PageRequest {
    pub fn run(&self, client: &Client) -> Result<Page> {
        client.list(&self.prefix, self.token.as_deref())
    }
}

/// A *row* is a position on screen. Selection is kept by entry instead, so it
/// survives sorting.
pub struct Browser {
    prefix: String,
    /// Loaded entries in server order; appended to, never reordered.
    entries: Vec<Entry>,
    /// Indices into `entries`: filtered and sorted.
    rows: Vec<u32>,
    next: Option<String>,
    loading: bool,
    /// The last page has been loaded.
    complete: bool,
    error: Option<Error>,
    /// Replies for an older listing are dropped.
    listing: u64,
    sort: (SortBy, bool),
    filter: String,
    /// Indices into `entries`, as are `cursor` and `anchor`.
    selected: BTreeSet<usize>,
    cursor: Option<usize>,
    anchor: Option<usize>,
}

impl Default for Browser {
    fn default() -> Self {
        Self {
            prefix: String::new(),
            entries: Vec::new(),
            rows: Vec::new(),
            next: None,
            loading: false,
            complete: false,
            error: None,
            listing: 0,
            sort: (SortBy::Name, true),
            filter: String::new(),
            selected: BTreeSet::new(),
            cursor: None,
            anchor: None,
        }
    }
}

impl Browser {
    // ---- location ----

    /// The open folder: empty for the top level, otherwise ending in `/`.
    pub fn prefix(&self) -> &str {
        &self.prefix
    }

    /// Goes to a folder and drops the filter. Nothing is loaded yet.
    pub fn navigate(&mut self, prefix: String) {
        self.prefix = prefix;
        self.filter.clear();
        self.clear();
    }

    /// The folder above, or `None` at the top level.
    pub fn parent(&self) -> Option<String> {
        if self.prefix.is_empty() {
            return None;
        }
        let trimmed = self.prefix.strip_suffix('/').unwrap_or(&self.prefix);
        let end = trimmed.rfind('/').map_or(0, |ix| ix + 1);
        Some(trimmed[..end].to_owned())
    }

    // ---- loading ----

    /// Forgets what was loaded, for loading it again. Keeps folder, filter and
    /// sort order.
    pub fn clear(&mut self) {
        self.listing += 1;
        self.entries = Vec::new();
        self.rows = Vec::new();
        self.next = None;
        self.loading = false;
        self.complete = false;
        self.error = None;
        self.selected.clear();
        self.cursor = None;
        self.anchor = None;
    }

    /// Clears the listing and shows an error in its place.
    pub fn fail(&mut self, error: Error) {
        self.clear();
        self.error = Some(error);
    }

    /// The next page to fetch, or `None` while one is on its way or when
    /// everything is loaded.
    pub fn begin_page(&mut self) -> Option<PageRequest> {
        if self.loading || self.complete {
            return None;
        }
        self.loading = true;
        Some(PageRequest {
            listing: self.listing,
            prefix: self.prefix.clone(),
            token: self.next.clone(),
        })
    }

    /// Takes the reply to a request. Returns `false`, changing nothing, if the
    /// listing was cleared or left in the meantime.
    pub fn finish_page(&mut self, listing: u64, page: Result<Page>) -> bool {
        if self.listing != listing {
            return false;
        }
        self.loading = false;
        match page {
            Ok(page) => {
                self.error = None;
                self.entries.extend(page.entries);
                self.complete = page.next.is_none();
                self.next = page.next;
                self.rebuild_rows();
            }
            // What was loaded stays; `begin_page` tries the same page again.
            Err(e) => self.error = Some(e),
        }
        true
    }

    /// Whether to fetch another page, when rows up to `end` (exclusive) are
    /// visible. Never while filtering: a filter that matches little would
    /// otherwise page through everything.
    pub fn wants_more(&self, end: usize) -> bool {
        end + READ_AHEAD >= self.rows.len()
            && self.has_more()
            && !self.loading
            && self.error.is_none()
            && !self.is_filtered()
    }

    /// Identifies the current listing; changes when it is cleared or left.
    pub fn listing(&self) -> u64 {
        self.listing
    }
    pub fn is_loading(&self) -> bool {
        self.loading
    }
    pub fn has_more(&self) -> bool {
        self.next.is_some()
    }
    pub fn error(&self) -> Option<&Error> {
        self.error.as_ref()
    }

    // ---- rows ----

    /// Number of rows to show.
    pub fn len(&self) -> usize {
        self.rows.len()
    }
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
    /// Number of loaded entries, shown or not.
    pub fn loaded(&self) -> usize {
        self.entries.len()
    }
    pub fn entry(&self, row: usize) -> Option<&Entry> {
        self.entries.get(*self.rows.get(row)? as usize)
    }

    /// Shows only names containing `filter`, ignoring case.
    pub fn set_filter(&mut self, filter: &str) {
        self.filter = filter.to_lowercase();
        self.selected.clear();
        self.rebuild_rows();
    }
    pub fn is_filtered(&self) -> bool {
        !self.filter.is_empty()
    }

    /// Sorts by a column, or reverses it if it is already the one in use.
    pub fn sort_by(&mut self, by: SortBy) {
        self.sort = (by, self.sort.0 != by || !self.sort.1);
        self.rebuild_rows();
    }
    /// The column and whether it is ascending.
    pub fn sort(&self) -> (SortBy, bool) {
        self.sort
    }

    fn rebuild_rows(&mut self) {
        let entries = &self.entries;
        let mut rows: Vec<u32> = (0..entries.len() as u32)
            .filter(|&ix| {
                self.filter.is_empty()
                    || entries[ix as usize]
                        .name
                        .to_lowercase()
                        .contains(&self.filter)
            })
            .collect();
        let (by, ascending) = self.sort;
        let name = |a: &Entry, b: &Entry| -> Ordering {
            let lower = |e: &'_ Entry| {
                e.name
                    .chars()
                    .flat_map(char::to_lowercase)
                    .collect::<String>()
            };
            lower(a).cmp(&lower(b))
        };
        rows.sort_by(|&a, &b| {
            let (a, b) = (&entries[a as usize], &entries[b as usize]);
            let order = match by {
                SortBy::Name => name(a, b),
                SortBy::Size => a.size.cmp(&b.size).then_with(|| name(a, b)),
                SortBy::Modified => a.modified.cmp(&b.modified).then_with(|| name(a, b)),
            };
            b.is_dir
                .cmp(&a.is_dir)
                .then(if ascending { order } else { order.reverse() })
        });
        self.rows = rows;
    }

    // ---- selection ----

    fn row_of(&self, entry: Option<usize>) -> Option<usize> {
        let entry = entry?;
        self.rows.iter().position(|&ix| ix as usize == entry)
    }

    /// Selects one row. `toggle` adds or removes it instead (Ctrl+click);
    /// `extend` selects everything from the last plain choice (Shift+click).
    pub fn select_row(&mut self, row: usize, toggle: bool, extend: bool) {
        let Some(&ix) = self.rows.get(row) else {
            return;
        };
        let ix = ix as usize;
        if extend && let Some(anchor) = self.row_of(self.anchor) {
            self.selected = self.rows[anchor.min(row)..=anchor.max(row)]
                .iter()
                .map(|&r| r as usize)
                .collect();
        } else if toggle {
            if !self.selected.remove(&ix) {
                self.selected.insert(ix);
            }
            self.anchor = Some(ix);
        } else {
            self.selected = BTreeSet::from([ix]);
            self.anchor = Some(ix);
        }
        self.cursor = Some(ix);
    }

    pub fn select_all(&mut self) {
        self.selected = self.rows.iter().map(|&r| r as usize).collect();
    }

    /// The cursor stays, so the arrow keys carry on from the same place.
    pub fn select_none(&mut self) {
        self.selected.clear();
    }

    /// Moves the cursor and selects, stopping at both ends. Returns the new
    /// row, to scroll to, or `None` if there are no rows.
    pub fn step(&mut self, by: isize, extend: bool) -> Option<usize> {
        let last = self.rows.len().checked_sub(1)?;
        let row = match self.row_of(self.cursor) {
            Some(row) => row.saturating_add_signed(by).min(last),
            None => 0,
        };
        self.select_row(row, false, extend);
        Some(row)
    }

    pub fn is_selected(&self, row: usize) -> bool {
        self.rows
            .get(row)
            .is_some_and(|&ix| self.selected.contains(&(ix as usize)))
    }

    pub fn selected(&self) -> impl ExactSizeIterator<Item = &Entry> + Clone {
        self.selected.iter().map(|&ix| &self.entries[ix])
    }

    pub fn selected_keys(&self) -> Vec<String> {
        self.selected().map(|e| e.key(&self.prefix)).collect()
    }

    /// The selected entry, if it is the only one.
    pub fn single(&self) -> Option<&Entry> {
        let mut selected = self.selected();
        selected.next().filter(|_| selected.len() == 0)
    }
}

/// The key for something called `name`, as typed by the user, in a folder.
pub fn child_key(prefix: &str, name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() || name.contains('/') {
        return Err(Error::Other("Enter a name without \"/\"".into()));
    }
    s3::check_key(name)?;
    Ok(format!("{prefix}{name}"))
}

/// Old and new keys for moving `keys` out of `prefix` into `folder`, as typed
/// by the user. An empty folder is the top level.
pub fn move_targets(
    prefix: &str,
    keys: Vec<String>,
    folder: &str,
) -> Result<Vec<(String, String)>> {
    let mut folder = folder.trim().trim_matches('/').to_owned();
    if !folder.is_empty() {
        folder.push('/');
        s3::check_key(&folder)?;
    }
    Ok(keys
        .into_iter()
        .map(|from| {
            let relative = from.strip_prefix(prefix).unwrap_or(&from);
            let to = format!("{folder}{relative}");
            (from, to)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, size: u64, modified: u64) -> Entry {
        Entry {
            name: name.into(),
            is_dir: false,
            size,
            modified,
        }
    }
    fn dir(name: &str) -> Entry {
        Entry {
            is_dir: true,
            ..entry(name, 0, 0)
        }
    }
    fn page(entries: Vec<Entry>, next: Option<&str>) -> Result<Page> {
        Ok(Page {
            entries,
            next: next.map(str::to_owned),
        })
    }
    fn names(b: &Browser) -> Vec<&str> {
        (0..b.len()).map(|r| &*b.entry(r).unwrap().name).collect()
    }
    fn selected(b: &Browser) -> Vec<&str> {
        (0..b.len())
            .filter(|&r| b.is_selected(r))
            .map(|r| &*b.entry(r).unwrap().name)
            .collect()
    }
    /// Shown as: z, a, B, c, d
    fn sample() -> Browser {
        let mut b = Browser::default();
        b.navigate("dir/".into());
        let request = b.begin_page().unwrap();
        let entries = vec![
            entry("c", 1, 30),
            entry("a", 3, 10),
            dir("z"),
            entry("B", 2, 20),
            entry("d", 4, 5),
        ];
        assert!(b.finish_page(request.listing, page(entries, None)));
        b
    }

    #[test]
    fn pages_append_and_stop_at_the_last() {
        let mut b = Browser::default();
        let first = b.begin_page().unwrap();
        assert!(b.is_loading() && b.begin_page().is_none());
        b.finish_page(first.listing, page(vec![entry("b", 0, 0)], Some("t")));
        assert!(b.has_more() && b.wants_more(1));

        let second = b.begin_page().unwrap();
        assert_eq!(second.token.as_deref(), Some("t"));
        assert!(!b.wants_more(1));
        b.finish_page(second.listing, page(vec![entry("a", 0, 0)], None));
        assert_eq!(names(&b), ["a", "b"]);
        assert!(!b.has_more() && b.begin_page().is_none());
        b.clear();
        assert!(b.begin_page().is_some());
    }

    #[test]
    fn replies_for_an_older_listing_are_dropped() {
        let mut b = Browser::default();
        let old = b.begin_page().unwrap();
        b.navigate("x/".into());
        let new = b.begin_page().unwrap();
        assert!(!b.finish_page(old.listing, page(vec![entry("old", 0, 0)], None)));
        assert!(b.is_empty() && b.is_loading());
        assert!(b.finish_page(new.listing, page(vec![entry("new", 0, 0)], None)));
        assert_eq!(names(&b), ["new"]);
    }

    #[test]
    fn a_failed_page_keeps_the_rows_and_can_be_retried() {
        let mut b = Browser::default();
        let r = b.begin_page().unwrap();
        b.finish_page(r.listing, page(vec![entry("a", 0, 0)], Some("t")));
        let r = b.begin_page().unwrap();
        b.finish_page(r.listing, Err(Error::Other("offline".into())));
        assert_eq!(names(&b), ["a"]);
        assert!(b.error().is_some() && !b.wants_more(1));
        assert_eq!(b.begin_page().unwrap().token.as_deref(), Some("t"));
    }

    #[test]
    fn folders_come_first_in_every_order() {
        let mut b = sample();
        assert_eq!(names(&b), ["z", "a", "B", "c", "d"]);
        b.sort_by(SortBy::Name);
        assert_eq!(names(&b), ["z", "d", "c", "B", "a"]);
        b.sort_by(SortBy::Size);
        assert_eq!(names(&b), ["z", "c", "B", "a", "d"]);
        b.sort_by(SortBy::Modified);
        assert_eq!(names(&b), ["z", "d", "a", "B", "c"]);
        b.sort_by(SortBy::Modified);
        assert_eq!(b.sort(), (SortBy::Modified, false));
        assert_eq!(names(&b), ["z", "c", "B", "a", "d"]);
    }

    #[test]
    fn filtering_ignores_case_and_drops_the_selection() {
        let mut b = sample();
        b.select_row(1, false, false);
        b.set_filter("b");
        assert_eq!((names(&b), b.loaded()), (vec!["B"], 5));
        assert!(b.is_filtered() && b.selected_keys().is_empty());
        b.navigate("other/".into());
        assert!(!b.is_filtered());
    }

    #[test]
    fn selecting() {
        let mut b = sample();
        b.select_row(1, false, false);
        assert_eq!(&*b.single().unwrap().name, "a");
        b.select_row(3, false, true);
        assert_eq!(selected(&b), ["a", "B", "c"]);
        assert!(b.single().is_none());
        // Extending goes on from the same place, in either direction.
        b.select_row(0, false, true);
        assert_eq!(selected(&b), ["z", "a"]);
        b.select_row(4, true, false);
        b.select_row(0, true, false);
        assert_eq!(selected(&b), ["a", "d"]);
        // Sorting keeps the entries selected, not the rows.
        b.sort_by(SortBy::Name);
        assert_eq!(selected(&b), ["d", "a"]);
        b.select_row(99, false, false);
        assert_eq!(selected(&b), ["d", "a"]);
        b.select_all();
        assert_eq!(b.selected().len(), 5);
        assert!(b.selected_keys().contains(&"dir/z/".to_owned()));
        b.select_none();
        assert!(b.selected_keys().is_empty());
    }

    #[test]
    fn stepping_stops_at_both_ends() {
        let mut b = sample();
        assert_eq!(b.step(1, false), Some(0));
        assert_eq!(b.step(-1, false), Some(0));
        assert_eq!(b.step(1, false), Some(1));
        assert_eq!(b.step(99, true), Some(4));
        assert_eq!(selected(&b), ["a", "B", "c", "d"]);
        assert_eq!(b.step(1, false), Some(4));
        assert_eq!(Browser::default().step(1, false), None);
    }

    #[test]
    fn parents() {
        let mut b = Browser::default();
        for (prefix, parent) in [("", None), ("a/", Some("")), ("a/b/", Some("a/"))] {
            b.navigate(prefix.into());
            assert_eq!(b.parent().as_deref(), parent);
        }
    }

    #[test]
    fn typed_names_are_checked() {
        assert_eq!(child_key("a/", " new ").unwrap(), "a/new");
        for bad in ["", " ", "x/y", "..", "."] {
            assert!(child_key("a/", bad).is_err(), "{bad}");
        }
        let keys = || vec!["a/f".to_owned(), "a/d/".to_owned()];
        let to = |folder| -> Vec<String> {
            let moves = move_targets("a/", keys(), folder).unwrap();
            moves.into_iter().map(|(_, to)| to).collect()
        };
        assert_eq!(to(" /x/y/ "), ["x/y/f", "x/y/d/"]);
        assert_eq!(to(""), ["f", "d/"]);
        assert!(move_targets("a/", keys(), "../x").is_err());
    }
}
