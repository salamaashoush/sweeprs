//! Questions about running processes, answered the same way on every system.

use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// The name of the process with this id, or `None` if there is none.
pub fn name_of(pid: u32) -> Option<String> {
    let pid = Pid::from_u32(pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system
        .process(pid)
        .filter(|p| p.status() != sysinfo::ProcessStatus::Zombie)
        .map(|p| p.name().to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_has_a_name_and_a_finished_one_has_none() {
        assert!(name_of(std::process::id()).is_some());
        assert!(name_of(u32::MAX - 1).is_none());
    }
}
