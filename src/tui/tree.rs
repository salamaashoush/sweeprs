use std::path::PathBuf;
use std::rc::Rc;

use indexmap::IndexMap;
use rustc_hash::FxHashSet;

use crate::scanner::entry::{Category, Order, SafetyLevel, ScanResult, ScannedEntry};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckState {
    Unchecked,
    Partial,
    Checked,
}

pub struct CategoryNode {
    pub category: Category,
    pub groups: Vec<GroupNode>,
    pub expanded: bool,
    pub hidden: bool,
    pub total_size: u64,
    pub growth: Option<i64>,
    pub entry_count: usize,
}

pub struct GroupNode {
    pub name: String,
    pub entries: Vec<EntryNode>,
    pub expanded: bool,
    pub hidden: bool,
    pub total_size: u64,
    pub growth: Option<i64>,
    pub safety: SafetyLevel,
}

pub struct EntryNode {
    pub path: PathBuf,
    pub size: u64,
    pub safety: SafetyLevel,
    pub description: String,
    pub item_count: Option<usize>,
    pub growth: Option<i64>,
    pub checked: bool,
    /// Pre-lowercased "path + description" for fast search filtering.
    search_text: String,
}

impl EntryNode {
    /// `Error` entries report a failed scan or a path a rule refuses to let go
    /// (an agent worktree with unpushed work). They are shown, never selected.
    pub fn selectable(&self) -> bool {
        self.safety != SafetyLevel::Error
    }
}

pub struct Tree {
    pub categories: Vec<CategoryNode>,
    /// Cached visible rows, shared via Rc to avoid cloning on every access.
    cached_rows: Option<Rc<Vec<RowRef>>>,
    /// Cached check states per category: `(category_check, group_checks)`.
    cached_check_states: Option<Vec<(CheckState, Vec<CheckState>)>>,
    /// Cached selection summary: `(count, total_bytes)`.
    cached_selection: Option<(usize, u64)>,
    /// Cached total reclaimable bytes.
    cached_total_reclaimable: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowRef {
    Category(usize),
    Group(usize, usize),
    Entry(usize, usize, usize),
}

/// What the user has done to the tree, keyed by identity rather than by
/// position, so it survives rebuilding the tree from a newer scan result.
#[derive(Debug, Default)]
pub struct TreeState {
    checked: FxHashSet<PathBuf>,
    collapsed: FxHashSet<Category>,
    expanded: FxHashSet<(Category, String)>,
}

/// A row named by what it shows, for finding the same row after a rebuild.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowKey {
    Category(Category),
    Group(Category, String),
    Entry(Category, String, PathBuf),
}

impl RowKey {
    /// The row this one sits under, for when it has gone from the tree.
    fn parent(&self) -> Option<Self> {
        match self {
            Self::Category(_) => None,
            Self::Group(category, _) => Some(Self::Category(*category)),
            Self::Entry(category, group, _) => Some(Self::Group(*category, group.clone())),
        }
    }
}

/// The sum of what is known; `None` when nothing is.
fn total_growth(parts: impl Iterator<Item = Option<i64>>) -> Option<i64> {
    parts.flatten().reduce(|a, b| a + b)
}

impl Tree {
    pub fn from_scan_result(result: &ScanResult, order: Order) -> Self {
        let mut by_category: IndexMap<Category, Vec<&ScannedEntry>> = IndexMap::new();
        for entry in &result.entries {
            by_category.entry(entry.category).or_default().push(entry);
        }

        let mut categories: Vec<CategoryNode> = by_category
            .into_iter()
            .map(|(category, entries)| {
                let total_size: u64 = entries.iter().map(|e| e.size).sum();
                let entry_count = entries.len();

                // Group by description
                let mut by_desc: IndexMap<&str, Vec<&ScannedEntry>> = IndexMap::new();
                for entry in &entries {
                    by_desc.entry(&entry.description).or_default().push(entry);
                }

                let mut groups: Vec<GroupNode> = by_desc
                    .into_iter()
                    .map(|(name, group_entries)| {
                        let group_total: u64 = group_entries.iter().map(|e| e.size).sum();
                        let worst_safety = group_entries
                            .iter()
                            .map(|e| e.safety)
                            .max()
                            .unwrap_or(SafetyLevel::Safe);

                        let mut entry_nodes: Vec<EntryNode> = group_entries
                            .into_iter()
                            .map(|e| {
                                // Pre-compute lowercased search text once at build time
                                let path_str = e.path.display().to_string();
                                let mut search_text =
                                    String::with_capacity(path_str.len() + 1 + e.description.len());
                                for c in path_str.chars() {
                                    for lc in c.to_lowercase() {
                                        search_text.push(lc);
                                    }
                                }
                                search_text.push('\0');
                                for c in e.description.chars() {
                                    for lc in c.to_lowercase() {
                                        search_text.push(lc);
                                    }
                                }
                                EntryNode {
                                    path: e.path.clone(),
                                    size: e.size,
                                    safety: e.safety,
                                    description: e.description.clone(),
                                    item_count: e.item_count,
                                    growth: e.growth,
                                    checked: false,
                                    search_text,
                                }
                            })
                            .collect();
                        entry_nodes
                            .sort_by_key(|e| std::cmp::Reverse(order.weight(e.size, e.growth)));

                        GroupNode {
                            growth: total_growth(entry_nodes.iter().map(|e| e.growth)),
                            name: name.to_string(),
                            entries: entry_nodes,
                            expanded: false,
                            hidden: false,
                            total_size: group_total,
                            safety: worst_safety,
                        }
                    })
                    .collect();

                groups.sort_by_key(|g| std::cmp::Reverse(order.weight(g.total_size, g.growth)));

                CategoryNode {
                    category,
                    growth: total_growth(groups.iter().map(|g| g.growth)),
                    groups,
                    expanded: true,
                    hidden: false,
                    total_size,
                    entry_count,
                }
            })
            .collect();

        categories.sort_by_key(|c| std::cmp::Reverse(order.weight(c.total_size, c.growth)));

        Self {
            categories,
            cached_rows: None,
            cached_check_states: None,
            cached_selection: None,
            cached_total_reclaimable: None,
        }
    }

    /// Invalidate check-state and selection caches (not layout).
    fn invalidate_checks(&mut self) {
        self.cached_check_states = None;
        self.cached_selection = None;
    }

    pub fn apply_search_filter(&mut self, query: &str) {
        self.cached_rows = None;
        self.invalidate_checks();
        if query.is_empty() {
            for cat in &mut self.categories {
                cat.hidden = false;
                for group in &mut cat.groups {
                    group.hidden = false;
                }
            }
            return;
        }
        let query = query.to_lowercase();
        for cat in &mut self.categories {
            let mut any_visible = false;
            for group in &mut cat.groups {
                let matches = group
                    .entries
                    .iter()
                    .any(|e| e.search_text.contains(&*query));
                group.hidden = !matches;
                if matches {
                    any_visible = true;
                }
            }
            cat.hidden = !any_visible;
        }
    }

    pub fn state(&self) -> TreeState {
        let mut state = TreeState::default();
        for cat in &self.categories {
            if !cat.expanded {
                state.collapsed.insert(cat.category);
            }
            for group in &cat.groups {
                if group.expanded {
                    state.expanded.insert((cat.category, group.name.clone()));
                }
                state.checked.extend(
                    group
                        .entries
                        .iter()
                        .filter(|e| e.checked)
                        .map(|e| e.path.clone()),
                );
            }
        }
        state
    }

    /// Reapply expansion and selection from before a rebuild. Entries that no
    /// longer exist simply stay unselected.
    pub fn restore(&mut self, state: &TreeState) {
        for cat in &mut self.categories {
            cat.expanded = !state.collapsed.contains(&cat.category);
            for group in &mut cat.groups {
                group.expanded = state.expanded.contains(&(cat.category, group.name.clone()));
                for entry in &mut group.entries {
                    entry.checked = entry.selectable() && state.checked.contains(&entry.path);
                }
            }
        }
        self.cached_rows = None;
        self.invalidate_checks();
    }

    pub fn row_key(&self, row: RowRef) -> RowKey {
        match row {
            RowRef::Category(ci) => RowKey::Category(self.categories[ci].category),
            RowRef::Group(ci, gi) => {
                let cat = &self.categories[ci];
                RowKey::Group(cat.category, cat.groups[gi].name.clone())
            }
            RowRef::Entry(ci, gi, ei) => {
                let cat = &self.categories[ci];
                let group = &cat.groups[gi];
                RowKey::Entry(
                    cat.category,
                    group.name.clone(),
                    group.entries[ei].path.clone(),
                )
            }
        }
    }

    /// Where `key` is among the visible rows, exactly.
    pub fn position(&mut self, key: &RowKey) -> Option<usize> {
        let visible = self.visible_rows();
        visible.iter().position(|row| self.row_key(*row) == *key)
    }

    /// Where `key` is among the visible rows, or failing that its nearest
    /// visible ancestor.
    pub fn find_row(&mut self, key: &RowKey) -> Option<usize> {
        let mut wanted = Some(key.clone());
        while let Some(key) = wanted {
            if let Some(index) = self.position(&key) {
                return Some(index);
            }
            wanted = key.parent();
        }
        None
    }

    /// Returns a shared reference to visible rows. Callers share the same Rc
    /// instead of cloning the Vec on every access.
    pub fn visible_rows(&mut self) -> Rc<Vec<RowRef>> {
        if let Some(ref cached) = self.cached_rows {
            return Rc::clone(cached);
        }
        let mut rows = Vec::new();
        for (ci, cat) in self.categories.iter().enumerate() {
            if cat.hidden {
                continue;
            }
            rows.push(RowRef::Category(ci));
            if cat.expanded {
                for (gi, group) in cat.groups.iter().enumerate() {
                    if group.hidden {
                        continue;
                    }
                    rows.push(RowRef::Group(ci, gi));
                    if group.expanded {
                        for ei in 0..group.entries.len() {
                            rows.push(RowRef::Entry(ci, gi, ei));
                        }
                    }
                }
            }
        }
        let rc = Rc::new(rows);
        self.cached_rows = Some(Rc::clone(&rc));
        rc
    }

    /// Ensure check state cache is populated, then return a reference.
    fn ensure_check_states(&mut self) {
        if self.cached_check_states.is_some() {
            return;
        }
        let states: Vec<(CheckState, Vec<CheckState>)> = self
            .categories
            .iter()
            .map(|cat| {
                let group_states: Vec<CheckState> =
                    cat.groups.iter().map(compute_group_check_state).collect();
                let cat_state = compute_category_check_state_from_groups(&group_states, cat);
                (cat_state, group_states)
            })
            .collect();
        self.cached_check_states = Some(states);
    }

    pub fn category_check_state(&mut self, ci: usize) -> CheckState {
        self.ensure_check_states();
        self.cached_check_states.as_ref().unwrap()[ci].0
    }

    pub fn group_check_state(&mut self, ci: usize, gi: usize) -> CheckState {
        self.ensure_check_states();
        self.cached_check_states.as_ref().unwrap()[ci].1[gi]
    }

    /// Populate check state cache if needed. Call before borrowing tree immutably
    /// for rendering (so that `cached_*_check_state` can use `&self`).
    pub fn ensure_check_cache(&mut self) {
        self.ensure_check_states();
    }

    /// Read cached category check state. Falls back to computing on the fly
    /// if the cache hasn't been primed via `ensure_check_cache`.
    pub fn cached_category_check_state(&self, ci: usize) -> CheckState {
        if let Some(ref states) = self.cached_check_states {
            return states[ci].0;
        }
        let cat = &self.categories[ci];
        let group_states: Vec<CheckState> =
            cat.groups.iter().map(compute_group_check_state).collect();
        compute_category_check_state_from_groups(&group_states, cat)
    }

    /// Read cached group check state. Falls back to computing on the fly
    /// if the cache hasn't been primed via `ensure_check_cache`.
    pub fn cached_group_check_state(&self, ci: usize, gi: usize) -> CheckState {
        if let Some(ref states) = self.cached_check_states {
            return states[ci].1[gi];
        }
        compute_group_check_state(&self.categories[ci].groups[gi])
    }

    pub fn toggle(&mut self, row: RowRef) {
        match row {
            RowRef::Category(ci) => {
                let new_state = self.category_check_state(ci) != CheckState::Checked;
                // A search hides groups; what is not on screen is not chosen.
                for group in self.categories[ci].groups.iter_mut().filter(|g| !g.hidden) {
                    for entry in group.entries.iter_mut().filter(|e| e.selectable()) {
                        entry.checked = new_state;
                    }
                }
            }
            RowRef::Group(ci, gi) => {
                let new_state = self.group_check_state(ci, gi) != CheckState::Checked;
                for entry in self.categories[ci].groups[gi]
                    .entries
                    .iter_mut()
                    .filter(|e| e.selectable())
                {
                    entry.checked = new_state;
                }
            }
            RowRef::Entry(ci, gi, ei) => {
                let entry = &mut self.categories[ci].groups[gi].entries[ei];
                entry.checked = entry.selectable() && !entry.checked;
            }
        }
        self.invalidate_checks();
    }

    pub fn expand(&mut self, row: RowRef) {
        self.cached_rows = None;
        match row {
            RowRef::Category(ci) => self.categories[ci].expanded = true,
            RowRef::Group(ci, gi) => self.categories[ci].groups[gi].expanded = true,
            RowRef::Entry(..) => {}
        }
    }

    pub fn collapse(&mut self, row: RowRef) {
        self.cached_rows = None;
        match row {
            RowRef::Category(ci) => self.categories[ci].expanded = false,
            RowRef::Group(ci, gi) => self.categories[ci].groups[gi].expanded = false,
            RowRef::Entry(..) => {}
        }
    }

    pub fn is_expanded(&self, row: RowRef) -> bool {
        match row {
            RowRef::Category(ci) => self.categories[ci].expanded,
            RowRef::Group(ci, gi) => self.categories[ci].groups[gi].expanded,
            RowRef::Entry(..) => false,
        }
    }

    pub fn parent(row: RowRef) -> Option<RowRef> {
        match row {
            RowRef::Category(_) => None,
            RowRef::Group(ci, _) => Some(RowRef::Category(ci)),
            RowRef::Entry(ci, gi, _) => Some(RowRef::Group(ci, gi)),
        }
    }

    pub fn selected_entries(&self) -> Vec<ScannedEntry> {
        let mut result = Vec::new();
        for cat in &self.categories {
            for group in &cat.groups {
                for entry in &group.entries {
                    if entry.checked && entry.selectable() {
                        result.push(ScannedEntry {
                            path: entry.path.clone(),
                            size: entry.size,
                            category: cat.category,
                            safety: entry.safety,
                            description: entry.description.clone(),
                            item_count: entry.item_count,
                            growth: entry.growth,
                        });
                    }
                }
            }
        }
        result
    }

    /// Whether any entry has a change worth a column.
    pub fn has_growth(&self) -> bool {
        self.categories
            .iter()
            .flat_map(|c| &c.groups)
            .flat_map(|g| &g.entries)
            .any(|e| !crate::output::growth_label(e.growth).is_empty())
    }

    pub fn selection_summary(&mut self) -> (usize, u64) {
        if let Some(cached) = self.cached_selection {
            return cached;
        }
        let mut count = 0;
        let mut total = 0;
        for cat in &self.categories {
            for group in &cat.groups {
                for entry in &group.entries {
                    if entry.checked {
                        count += 1;
                        total += entry.size;
                    }
                }
            }
        }
        let result = (count, total);
        self.cached_selection = Some(result);
        result
    }

    pub fn total_reclaimable(&mut self) -> u64 {
        if let Some(cached) = self.cached_total_reclaimable {
            return cached;
        }
        let total = self.categories.iter().map(|c| c.total_size).sum();
        self.cached_total_reclaimable = Some(total);
        total
    }
}

fn compute_group_check_state(group: &GroupNode) -> CheckState {
    let mut any_checked = false;
    let mut any_unchecked = false;
    for entry in group.entries.iter().filter(|e| e.selectable()) {
        if entry.checked {
            any_checked = true;
        } else {
            any_unchecked = true;
        }
        if any_checked && any_unchecked {
            return CheckState::Partial;
        }
    }
    if any_checked {
        CheckState::Checked
    } else {
        CheckState::Unchecked
    }
}

fn compute_category_check_state_from_groups(
    group_states: &[CheckState],
    cat: &CategoryNode,
) -> CheckState {
    if cat.groups.is_empty() {
        return CheckState::Unchecked;
    }
    let mut any_checked = false;
    let mut any_unchecked = false;
    let visible = cat
        .groups
        .iter()
        .zip(group_states)
        .filter(|(g, _)| !g.hidden);
    for (_, &state) in visible {
        match state {
            CheckState::Partial => return CheckState::Partial,
            CheckState::Checked => any_checked = true,
            CheckState::Unchecked => any_unchecked = true,
        }
        if any_checked && any_unchecked {
            return CheckState::Partial;
        }
    }
    if any_checked {
        CheckState::Checked
    } else {
        CheckState::Unchecked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, safety: SafetyLevel) -> ScannedEntry {
        ScannedEntry {
            path: PathBuf::from(path),
            size: 10,
            category: Category::AgentSession,
            safety,
            description: "Agent worktrees".to_owned(),
            item_count: None,
            growth: None,
        }
    }

    #[test]
    fn by_growth_what_grew_most_comes_first_at_every_level() {
        let grown = |path: &str, what: &str, size: u64, growth: i64| ScannedEntry {
            size,
            growth: Some(growth),
            description: what.to_owned(),
            ..entry(path, SafetyLevel::Safe)
        };
        let result = ScanResult {
            entries: vec![
                grown("/a/big", "big and still", 900, 0),
                grown("/a/new", "small and new", 100, 100),
                grown("/a/newer", "small and new", 50, 50),
            ],
            ..ScanResult::default()
        };
        let first = |order| {
            let tree = Tree::from_scan_result(&result, order);
            let group = &tree.categories[0].groups[0];
            (group.name.clone(), group.growth)
        };
        assert_eq!(first(Order::Size), ("big and still".to_owned(), Some(0)));
        assert_eq!(
            first(Order::Growth),
            ("small and new".to_owned(), Some(150))
        );
    }

    #[test]
    fn selecting_a_category_during_a_search_takes_only_what_is_shown() {
        let mut wanted = entry("/home/me/a/target", SafetyLevel::Safe);
        wanted.description = "Rust target/".to_owned();
        let mut other = entry("/home/me/b/data", SafetyLevel::Safe);
        other.description = "Something else".to_owned();
        let mut tree = Tree::from_scan_result(
            &ScanResult {
                entries: vec![wanted, other],
                total_size: 20,
                disk_info: None,
                scan_duration_secs: None,
                scanned_at: None,
                compared_with: None,
            },
            Order::Size,
        );
        tree.apply_search_filter("rust");
        tree.toggle(RowRef::Category(0));
        assert_eq!(tree.selected_entries().len(), 1);
        assert_eq!(tree.category_check_state(0), CheckState::Checked);
        tree.toggle(RowRef::Category(0));
        assert!(tree.selected_entries().is_empty());
    }

    #[test]
    fn selecting_a_whole_category_never_picks_up_a_refused_path() {
        let result = ScanResult {
            entries: vec![
                entry("/home/me/.cursor/worktrees/app/pushed", SafetyLevel::Danger),
                entry(
                    "/home/me/.cursor/worktrees/app/unpushed",
                    SafetyLevel::Error,
                ),
            ],
            total_size: 20,
            disk_info: None,
            scan_duration_secs: None,
            scanned_at: None,
            compared_with: None,
        };
        let mut tree = Tree::from_scan_result(&result, Order::Size);

        tree.toggle(RowRef::Category(0));
        let selected = tree.selected_entries();
        assert_eq!(selected.len(), 1);
        assert_eq!(
            selected[0].path,
            PathBuf::from("/home/me/.cursor/worktrees/app/pushed")
        );
        assert_eq!(tree.category_check_state(0), CheckState::Checked);

        let refused = tree.categories[0].groups[0]
            .entries
            .iter()
            .position(|e| e.safety == SafetyLevel::Error)
            .expect("refused entry");
        tree.toggle(RowRef::Entry(0, 0, refused));
        assert_eq!(tree.selected_entries().len(), 1);
    }

    fn result(entries: Vec<ScannedEntry>) -> ScanResult {
        ScanResult {
            total_size: entries.iter().map(|e| e.size).sum(),
            entries,
            disk_info: None,
            scan_duration_secs: None,
            scanned_at: None,
            compared_with: None,
        }
    }

    fn cache(path: &str, description: &str, size: u64) -> ScannedEntry {
        ScannedEntry {
            path: PathBuf::from(path),
            size,
            category: Category::PackageCache,
            safety: SafetyLevel::Safe,
            description: description.to_owned(),
            item_count: None,
            growth: None,
        }
    }

    #[test]
    fn selection_and_expansion_survive_a_rebuild_from_a_newer_scan() {
        let before = result(vec![
            cache("/home/me/.npm/_cacache", "npm cache", 30),
            cache("/home/me/.cache/pip", "pip cache", 20),
            entry("/home/me/.cursor/worktrees/app/wip", SafetyLevel::Danger),
        ]);
        let mut tree = Tree::from_scan_result(&before, Order::Size);
        let npm = tree.find_row(&RowKey::Group(Category::PackageCache, "npm cache".into()));
        let row = tree.visible_rows()[npm.expect("npm row")];
        tree.toggle(row);
        let agents = tree
            .find_row(&RowKey::Category(Category::AgentSession))
            .expect("agent row");
        let row = tree.visible_rows()[agents];
        tree.collapse(row);
        let pip = tree
            .find_row(&RowKey::Group(Category::PackageCache, "pip cache".into()))
            .expect("pip row");
        let row = tree.visible_rows()[pip];
        tree.expand(row);
        let state = tree.state();

        // A rescan finds something new, sizes shift, and the order changes.
        let after = result(vec![
            cache("/home/me/.cargo/registry", "Cargo cache", 90),
            cache("/home/me/.npm/_cacache", "npm cache", 35),
            cache("/home/me/.cache/pip", "pip cache", 20),
            entry("/home/me/.cursor/worktrees/app/wip", SafetyLevel::Danger),
        ]);
        let mut rebuilt = Tree::from_scan_result(&after, Order::Size);
        rebuilt.restore(&state);

        let selected: Vec<PathBuf> = rebuilt
            .selected_entries()
            .into_iter()
            .map(|e| e.path)
            .collect();
        assert_eq!(selected, [PathBuf::from("/home/me/.npm/_cacache")]);
        let agents = rebuilt
            .categories
            .iter()
            .find(|c| c.category == Category::AgentSession)
            .expect("agents");
        assert!(!agents.expanded);
        let pip_row = rebuilt
            .find_row(&RowKey::Entry(
                Category::PackageCache,
                "pip cache".into(),
                PathBuf::from("/home/me/.cache/pip"),
            ))
            .expect("pip entry visible because its group stayed expanded");
        assert!(pip_row > 0);
    }

    #[test]
    fn a_row_that_disappears_is_found_through_its_parent() {
        let mut tree = Tree::from_scan_result(
            &result(vec![cache("/home/me/.npm/_cacache", "npm cache", 30)]),
            Order::Size,
        );
        let gone = RowKey::Entry(
            Category::PackageCache,
            "npm cache".into(),
            PathBuf::from("/home/me/.npm/deleted"),
        );
        let group = tree.find_row(&RowKey::Group(Category::PackageCache, "npm cache".into()));
        assert_eq!(tree.find_row(&gone), group);
    }
}
