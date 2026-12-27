//! Processes: a cgroup's, a process's children, command line and cgroup.

use super::*;
use std::ffi::OsString;

/// Walk a cgroup and those below it: `before` gets each one before the ones
/// in it, `after` gets it after them.
///
/// The user of a delegated cgroup chooses how deep the tree below it is, so
/// each directory is read to its end and closed before the next one: no
/// recursion, and never more than one descriptor. There is no limit on depth
/// or number (only PATH_MAX ends a branch): callers signal the processes they
/// find and wait until there are none, so a limit would be a place to hide.
pub fn walk_cgroup(top: &Path, mut before: impl FnMut(&Path), mut after: impl FnMut(&Path)) {
    let mut dir = top.to_path_buf();
    before(&dir);
    // What is left to visit in each cgroup from `top` down to `dir`. Names,
    // not paths: a deep cgroup's path is long, and it can have many children.
    let mut todo = vec![child_cgroups(&dir)];
    while let Some(names) = todo.last_mut() {
        if let Some(name) = names.pop() {
            dir.push(name);
            before(&dir);
            todo.push(child_cgroups(&dir));
        } else {
            after(&dir);
            dir.pop();
            todo.pop();
        }
    }
}

/// The names of the cgroups directly in a cgroup, the last one first.
fn child_cgroups(dir: &Path) -> Vec<OsString> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<OsString> = rd
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.file_name())
        .collect();
    names.reverse();
    names
}

/// Return the PIDs listed in a cgroup (recursively).
pub fn cgroup_pids(cgroup_dir: &Path) -> Vec<u32> {
    let mut out = Vec::new();
    let read = |dir: &Path| {
        if let Ok(s) = fs::read_to_string(dir.join("cgroup.procs")) {
            out.extend(s.lines().filter_map(|l| l.trim().parse::<u32>().ok()));
        }
    };
    walk_cgroup(cgroup_dir, read, |_| {});
    out
}

/// Direct children of a process (/proc/PID/task/*/children).
pub fn proc_children(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(format!("/proc/{pid}/task")) {
        for t in rd.flatten() {
            if let Ok(s) = fs::read_to_string(t.path().join("children")) {
                out.extend(s.split_whitespace().filter_map(|p| p.parse::<u32>().ok()));
            }
        }
    }
    out
}

/// Every descendant of a process, children first (not the process itself).
pub fn proc_descendants(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    let mut todo = proc_children(pid);
    while let Some(p) = todo.pop() {
        if !out.contains(&p) {
            out.push(p);
            todo.extend(proc_children(p));
        }
    }
    out
}

/// A process's arguments; none if it is gone.
pub fn proc_argv(pid: u32) -> Vec<String> {
    fs::read(format!("/proc/{pid}/cmdline"))
        .unwrap_or_default()
        .split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

pub fn proc_cmdline(pid: u32) -> String {
    proc_argv(pid).join(" ")
}

/// The unified cgroup path (relative, starting with '/') of a process.
pub fn proc_cgroup(pid: u32) -> Option<String> {
    let s = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    s.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(|p| p.to_string())
}
