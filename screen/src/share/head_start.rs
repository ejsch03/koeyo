//! Game mode's head start: while something is shared, the GPU does this process's work before
//! a game's.
//!
//! A game that keeps the GPU busy otherwise makes each picture wait for the game's frame to be
//! done. Measured on an RTX 3070 with Windows' hardware-accelerated GPU scheduling, sharing a
//! window that took the GPU 19 ms a frame: 47 of its 53 frames a second went out instead of 39,
//! 20 ms from screen to screen instead of 28, and the "game" kept 52 frames a second. Neither
//! the device's priority, the "high" class nor the thread's priority (MMCSS) made a difference
//! there: only the "realtime" class did. Windows may refuse that, and then it gets "high".

use windows::{
    Wdk::Graphics::Direct3D::{
        D3DKMT_SCHEDULINGPRIORITYCLASS, D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH,
        D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL, D3DKMT_SCHEDULINGPRIORITYCLASS_REALTIME,
        D3DKMTSetProcessSchedulingPriorityClass,
    },
    Win32::System::Threading::GetCurrentProcess,
};

/// While it lives, the head start is taken, if Windows gave it.
pub struct HeadStart {
    taken: bool,
}

impl HeadStart {
    pub fn take() -> Self {
        let set = |class: D3DKMT_SCHEDULINGPRIORITYCLASS| {
            unsafe { D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), class) }.ok()
        };
        let classes = [
            ("realtime", D3DKMT_SCHEDULINGPRIORITYCLASS_REALTIME),
            ("high", D3DKMT_SCHEDULINGPRIORITYCLASS_HIGH),
        ];
        for (name, class) in classes {
            match set(class) {
                Ok(()) => {
                    tracing::info!("game mode: the GPU puts this process in its {name} class");
                    return Self { taken: true };
                }
                Err(e) => tracing::info!("game mode: no {name} class for the GPU: {e}"),
            }
        }
        Self { taken: false }
    }
}

impl Drop for HeadStart {
    fn drop(&mut self) {
        if self.taken {
            let normal = D3DKMT_SCHEDULINGPRIORITYCLASS_NORMAL;
            let _ = unsafe { D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), normal) };
        }
    }
}
