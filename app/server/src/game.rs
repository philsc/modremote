//! Whether Enshrouded is running.

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const EXE: &str = "enshrouded.exe";

/// Whether a process of the game exists. It's found by its name, which is
/// cheap. Elsewhere than on Windows, where the game runs under Proton or
/// Wine, the name may differ, so the processes' command lines are read
/// too, but only when no name matched.
pub fn running() -> bool {
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    if sys
        .processes()
        .values()
        .any(|p| p.name().to_string_lossy().eq_ignore_ascii_case(EXE))
    {
        return true;
    }
    if cfg!(windows) {
        return false;
    }
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );
    sys.processes().values().any(|p| {
        p.cmd().first().is_some_and(|arg0| {
            let arg0 = arg0.to_string_lossy();
            let base = arg0.rsplit(['/', '\\']).next().unwrap_or(&arg0);
            base.eq_ignore_ascii_case(EXE)
        })
    })
}

#[cfg(test)]
mod tests {
    /// Only checks that listing the processes works: the game may well be
    /// running on a developer's PC.
    #[test]
    fn checks_the_processes() {
        let _ = super::running();
    }
}
