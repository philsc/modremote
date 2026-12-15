//! Whether Enshrouded is running.

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const EXE: &str = "enshrouded.exe";

/// Whether a process of the game exists. Under Proton the game's process
/// has the same name as on Windows.
pub fn running() -> bool {
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::OnlyIfNotSet),
    );
    sys.processes().values().any(|p| {
        p.name().to_string_lossy().eq_ignore_ascii_case(EXE)
            || p.cmd().first().is_some_and(|arg0| {
                let arg0 = arg0.to_string_lossy();
                let base = arg0.rsplit(['/', '\\']).next().unwrap_or(&arg0);
                base.eq_ignore_ascii_case(EXE)
            })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_game_isnt_running_in_tests() {
        assert!(!super::running());
    }
}
