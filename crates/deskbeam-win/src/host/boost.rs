//! While this PC's screen is streamed, a game may want every core and the whole GPU. DeskBeam needs little of both,
//! but at once: a frame that waits its turn is delay.

use windows::Wdk::Graphics::Direct3D::{
    D3DKMTSetProcessSchedulingPriorityClass, D3DKMT_SCHEDULINGPRIORITYCLASS, D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
    D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL,
};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, HIGH_PRIORITY_CLASS, NORMAL_PRIORITY_CLASS,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE,
};

use crate::storage::log;

/// Undone on drop.
pub struct Boost;

unsafe fn gpu(class: D3DKMT_SCHEDULINGPRIORITYCLASS) -> bool {
    D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), class).is_ok()
}

/// `control`: which kinds of throttling this process decides about; all of them off.
unsafe fn throttling(control: u32) {
    let state = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: control, StateMask: 0 };
    let size = std::mem::size_of_val(&state) as u32;
    let _ = SetProcessInformation(GetCurrentProcess(), ProcessPowerThrottling, &state as *const _ as *const _, size);
}

impl Boost {
    pub fn new() -> Boost {
        unsafe {
            timeBeginPeriod(1);
            // Windows 11 takes both away from a process without a visible window, which a tray app is.
            throttling(PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION);
            let cpu = SetPriorityClass(GetCurrentProcess(), HIGH_PRIORITY_CLASS).is_ok();
            let gpu = if gpu(D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH) {
                "high"
            } else if gpu(D3DKMT_SCHEDULINGPRIORITYCLASS_ABOVE_NORMAL) {
                "above normal"
            } else {
                "unchanged"
            };
            log(&format!("host: priority: CPU {}, GPU {gpu}", if cpu { "high" } else { "unchanged" }));
        }
        Boost
    }
}

impl Drop for Boost {
    fn drop(&mut self) {
        unsafe {
            gpu(D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL);
            let _ = SetPriorityClass(GetCurrentProcess(), NORMAL_PRIORITY_CLASS);
            throttling(0); // back to what Windows decides
            timeEndPeriod(1);
        }
    }
}
