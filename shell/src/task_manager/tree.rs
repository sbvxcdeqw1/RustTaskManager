use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use super::sample::Process;

pub const APPLICATIONS: usize = usize::MAX;
pub const BACKGROUND: usize = usize::MAX - 1;
pub const WINDOWS: usize = usize::MAX - 2;
pub type ProcessId = (u32, Option<u64>);

fn is_system_host(name: &str) -> bool {
    [
        "System",
        "smss.exe",
        "csrss.exe",
        "wininit.exe",
        "winlogon.exe",
        "services.exe",
        "svchost.exe",
        "explorer.exe",
        "taskhostw.exe",
    ]
    .iter()
    .any(|host| name.eq_ignore_ascii_case(host))
}

fn is_windows_process(row: &Process) -> bool {
    // These built-in hosts are grouped with background processes in Windows Task Manager.
    if [
        "dasHost.exe",
        "fontdrvhost.exe",
        "SearchHost.exe",
        "SearchFilterHost.exe",
        "SearchProtocolHost.exe",
        "SearchIndexer.exe",
    ]
    .iter()
    .any(|host| row.name.eq_ignore_ascii_case(host))
    {
        return false;
    }
    if is_system_host(&row.name) || matches!(row.pid, 0 | 4) {
        return true;
    }
    static SYSTEM_ROOT: std::sync::LazyLock<std::path::PathBuf> = std::sync::LazyLock::new(|| {
        std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "C:\\Windows".into())
    });
    let Some(path) = row.path.as_deref() else {
        // The kernel entries have no executable path, and the compositor may deny the query.
        return ["Registry", "Secure System", "dwm.exe"]
            .iter()
            .any(|host| row.name.eq_ignore_ascii_case(host));
    };
    let Some(directory) = path.parent() else {
        return false;
    };
    let (Some(parent), Some(name)) = (directory.parent(), directory.file_name()) else {
        return false;
    };
    parent
        .as_os_str()
        .eq_ignore_ascii_case(SYSTEM_ROOT.as_os_str())
        && (name.eq_ignore_ascii_case("System32") || name.eq_ignore_ascii_case("SysWOW64"))
}

#[derive(Clone, Copy, Default)]
pub struct Measure {
    pub value: f64,
    known: usize,
}

impl Measure {
    pub fn own(value: Option<f64>) -> Self {
        Self {
            value: value.unwrap_or_default(),
            known: usize::from(value.is_some()),
        }
    }

    pub fn available(self) -> Option<f64> {
        (self.known > 0).then_some(self.value)
    }

    fn add(&mut self, other: Self, peak: bool) {
        self.known += other.known;
        if peak {
            self.value = self.value.max(other.value);
        } else {
            self.value += other.value;
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Resources {
    pub metrics: [Measure; 5],
    pub count: usize,
}

impl Resources {
    pub fn own(row: &Process) -> Self {
        Self {
            metrics: [
                row.cpu,
                row.ram.map(|bytes| bytes as f64),
                row.disk,
                row.network,
                row.gpu,
            ]
            .map(Measure::own),
            count: 1,
        }
    }

    fn add(&mut self, child: Self) {
        self.count += child.count;
        for (index, other) in child.metrics.into_iter().enumerate() {
            self.metrics[index].add(other, index == 4);
        }
    }
}

#[derive(Clone, Copy, Default)]
pub struct Branch {
    pub depth: usize,
    pub children: bool,
    pub closed: bool,
    pub resources: Resources,
    pub members: usize,
}

#[derive(Default)]
pub struct Tree {
    pub indices: Vec<usize>,
    pub branches: Vec<Branch>,
    pub applications: usize,
    pub background: usize,
    pub windows: usize,
}

pub fn build(
    rows: &[Process],
    query: &str,
    applications_only: bool,
    expanded: &HashSet<ProcessId>,
    matches_name: impl Fn(&Process, &str) -> bool,
    order: impl Fn(usize, usize, Branch, Branch) -> Ordering,
) -> Tree {
    let mut list = Tree {
        branches: vec![Branch::default(); rows.len()],
        ..Default::default()
    };
    if let Ok(pid) = query.parse::<u32>()
        && let Some((index, row)) = rows.iter().enumerate().find(|(_, row)| row.pid == pid)
    {
        if !applications_only || row.foreground_app {
            list.indices.push(index);
            list.branches[index].resources = Resources::own(row);
        }
        return list;
    }

    let pids: HashMap<_, _> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (row.pid, index))
        .collect();
    let mut parents = vec![None; rows.len()];
    let mut children = vec![Vec::new(); rows.len()];
    let mut apps = Vec::new();
    let mut background = Vec::new();
    let mut windows = Vec::new();
    let system: Vec<_> = rows
        .iter()
        .map(|row| !row.foreground_app && is_windows_process(row))
        .collect();
    for (index, row) in rows.iter().enumerate() {
        let parent = pids.get(&row.parent).copied().filter(|&parent| {
            let ancestor = &rows[parent];
            parent != index
                && row
                    .start
                    .zip(ancestor.start)
                    .is_some_and(|(child, parent)| {
                        parent < child || (parent == child && ancestor.pid < row.pid)
                    })
                && system[index] == system[parent]
                && !is_system_host(&ancestor.name)
                && (!row.foreground_app
                    || (ancestor.foreground_app && row.name.eq_ignore_ascii_case(&ancestor.name)))
        });
        if let Some(parent) = parent {
            parents[index] = Some(parent);
            children[parent].push(index);
        } else if row.foreground_app {
            apps.push(index);
        } else if system[index] {
            windows.push(index);
        } else {
            background.push(index);
        }
    }
    let closed = |index: usize| {
        let row = &rows[index];
        query.is_empty() && !children[index].is_empty() && !expanded.contains(&(row.pid, row.start))
    };
    let mut traversal: Vec<_> = apps
        .iter()
        .chain(&background)
        .chain(&windows)
        .copied()
        .collect();
    let mut cursor = 0;
    while let Some(&node) = traversal.get(cursor) {
        traversal.extend(children[node].iter().copied());
        cursor += 1;
    }
    let mut totals: Vec<_> = rows.iter().map(Resources::own).collect();
    for index in traversal.into_iter().rev() {
        if let Some(parent) = parents[index] {
            let child = totals[index];
            totals[parent].add(child);
        }
    }
    let totals: Vec<_> = totals
        .into_iter()
        .enumerate()
        .map(|(index, group)| Branch {
            resources: if closed(index) {
                group
            } else {
                Resources::own(&rows[index])
            },
            closed: closed(index),
            children: group.count > 1,
            members: group.count,
            ..Default::default()
        })
        .collect();
    let sort = |indices: &mut Vec<usize>| {
        indices.sort_unstable_by(|&a, &b| {
            order(a, b, totals[a], totals[b]).then(rows[a].pid.cmp(&rows[b].pid))
        })
    };
    sort(&mut apps);
    sort(&mut background);
    sort(&mut windows);
    for bucket in &mut children {
        sort(bucket);
    }

    let mut shown = vec![query.is_empty(); rows.len()];
    if !query.is_empty() {
        for (index, _) in rows
            .iter()
            .enumerate()
            .filter(|(_, row)| matches_name(row, query))
        {
            let mut cursor = Some(index);
            while let Some(node) = cursor {
                if shown[node] {
                    break;
                }
                shown[node] = true;
                cursor = parents[node];
            }
        }
    }
    for (roots, header) in [
        (apps, APPLICATIONS),
        (background, BACKGROUND),
        (windows, WINDOWS),
    ] {
        if applications_only && header != APPLICATIONS {
            continue;
        }
        let groups = roots.iter().filter(|&&index| shown[index]).count();
        if groups == 0 {
            continue;
        }
        match header {
            APPLICATIONS => list.applications = groups,
            BACKGROUND => list.background = groups,
            _ => list.windows = groups,
        }
        list.indices.push(header);
        let mut pending: Vec<_> = roots
            .into_iter()
            .rev()
            .map(|index| (index, 0usize))
            .collect();
        while let Some((index, depth)) = pending.pop() {
            if !shown[index] {
                continue;
            }
            let has_children = children[index].iter().any(|&child| shown[child]);
            let closed = totals[index].closed;
            list.indices.push(index);
            list.branches[index] = Branch {
                depth,
                children: has_children,
                closed,
                resources: totals[index].resources,
                members: totals[index].members,
            };
            if !closed {
                pending.extend(
                    children[index]
                        .iter()
                        .rev()
                        .map(|&child| (child, depth + 1)),
                );
            }
        }
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(pid: u32, parent: u32, start: u64, foreground_app: bool) -> Process {
        Process {
            pid,
            parent,
            start: Some(start),
            name: format!("process{pid}"),
            foreground_app,
            cpu: None,
            ram: None,
            disk: None,
            network: None,
            gpu: None,
            path: None,
        }
    }

    fn query(row: &Process, text: &str) -> bool {
        row.name.contains(text)
    }

    #[test]
    fn children_follow_root_group_and_collapse() {
        let rows = [
            row(100, 1, 50, true),
            row(101, 100, 52, false),
            row(102, 1, 55, false),
        ];
        let compare = |a: usize, b: usize, _, _| rows[a].pid.cmp(&rows[b].pid);
        let expanded = HashSet::from([(100, Some(50))]);
        let opened = build(&rows, "", false, &expanded, query, compare);
        assert_eq!(opened.indices, [APPLICATIONS, 0, 1, BACKGROUND, 2]);
        let collapsed = HashSet::new();
        let closed = build(&rows, "", true, &collapsed, query, compare);
        assert_eq!(closed.indices, [APPLICATIONS, 0]);
        let searched = build(&rows, "process101", false, &collapsed, query, compare);
        assert_eq!(searched.indices, [APPLICATIONS, 0, 1]);
        assert_eq!(
            build(&rows, "101", false, &collapsed, query, compare).indices,
            [1]
        );
    }

    #[test]
    fn classifies_desktop_compositor_and_device_association_host_separately() {
        let root = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| r"C:\Windows".into());
        let mut rows = [
            row(100, 1, 50, false),
            row(101, 1, 51, false),
            row(102, 1, 52, false),
        ];
        rows[0].name = "DWM.EXE".into();
        rows[1].name = "dasHost.exe".into();
        rows[1].path = Some(root.join("System32").join("dasHost.exe"));
        rows[2].name = "dwm.exe".into();
        rows[2].path = Some(root.join("Temp").join("dwm.exe"));

        let output = build(&rows, "", false, &HashSet::new(), query, |a, b, _, _| {
            rows[a].pid.cmp(&rows[b].pid)
        });
        assert_eq!(output.indices, [BACKGROUND, 1, 2, WINDOWS, 0]);
        assert_eq!(output.background, 2);
        assert_eq!(output.windows, 1);

        rows[0].path = Some(root.join("System32").join("dwm.exe"));
        assert!(is_windows_process(&rows[0]));
    }

    #[test]
    fn matches_stock_groups_for_pathless_kernel_entries_and_windows_background_hosts() {
        let root = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| r"C:\Windows".into());
        let background = [
            "fontdrvhost.exe",
            "SearchHost.exe",
            "SearchFilterHost.exe",
            "SearchProtocolHost.exe",
            "SearchIndexer.exe",
        ];
        let mut rows = Vec::new();
        for (index, name) in background
            .into_iter()
            .chain(["Registry", "Secure System"])
            .enumerate()
        {
            let mut item = row(100 + index as u32, 1, 50, false);
            item.name = name.into();
            if index < background.len() {
                item.path = Some(root.join("System32").join(name));
            }
            rows.push(item);
        }

        let output = build(&rows, "", false, &HashSet::new(), query, |a, b, _, _| {
            rows[a].pid.cmp(&rows[b].pid)
        });
        assert_eq!(output.indices, [BACKGROUND, 0, 1, 2, 3, 4, WINDOWS, 5, 6]);
        for item in &mut rows[..background.len()] {
            item.path = None;
            assert!(!is_windows_process(item));
        }
    }

    #[test]
    fn keeps_windows_processes_last_even_when_sorting_descending() {
        let mut rows = [
            row(100, 1, 50, true),
            row(101, 100, 52, false),
            row(4, 0, 10, false),
            row(102, 4, 54, false),
        ];
        rows[1].name = "svchost.exe".into();
        rows[2].name = "System".into();
        let order = |a: usize, b: usize, _, _| rows[b].pid.cmp(&rows[a].pid);
        let full = build(&rows, "", false, &HashSet::new(), query, order);
        assert_eq!(
            full.indices,
            [APPLICATIONS, 0, BACKGROUND, 3, WINDOWS, 1, 2]
        );
        assert_eq!(full.windows, 2);
        let only_apps = build(&rows, "", true, &HashSet::new(), query, order);
        assert_eq!(only_apps.indices, [APPLICATIONS, 0]);
    }

    #[test]
    fn does_not_attach_child_to_reused_parent_pid() {
        let rows = [row(2, 1, 200, false), row(3, 2, 100, true)];
        let output = build(&rows, "", false, &HashSet::new(), query, |_, _, _, _| {
            Ordering::Equal
        });
        assert_eq!(output.indices, [APPLICATIONS, 1, BACKGROUND, 0]);
    }

    #[test]
    fn closed_root_sums_samples_and_keeps_missing_readings_distinct() {
        let mut rows = [row(100, 1, 50, true), row(101, 100, 52, false)];
        rows[0].cpu = Some(2.5);
        rows[1].cpu = Some(5.5);
        rows[0].ram = Some(4096);
        let closed = build(&rows, "", false, &HashSet::new(), query, |_, _, _, _| {
            Ordering::Equal
        });
        let resources = closed.branches[0].resources;
        assert_eq!(resources.count, 2);
        assert_eq!(resources.metrics[0].available(), Some(8.0));
        assert_eq!(resources.metrics[1].known, 1);
        assert_eq!(resources.metrics[2].available(), None);
    }
}
