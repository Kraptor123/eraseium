//! Keeps Windows from sleeping while a long job runs. Hold the guard for the job's lifetime.

pub struct KeepAwake;

impl KeepAwake {
    /// Per-thread request: create it on the thread that lives as long as the job (not a short-lived helper).
    pub fn new() -> KeepAwake {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
            SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        KeepAwake
    }
}

impl Default for KeepAwake {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            windows_sys::Win32::System::Power::SetThreadExecutionState(windows_sys::Win32::System::Power::ES_CONTINUOUS);
        }
    }
}
