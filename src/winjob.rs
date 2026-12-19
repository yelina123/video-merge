//! Windows Job Object：取消或退出时终止整棵 FFmpeg 进程树。Linux 下为空实现。

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, FALSE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::OpenProcess;

    pub struct JobGuard {
        h: HANDLE,
    }

    impl JobGuard {
        pub fn new() -> Option<Self> {
            unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h == 0 {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(
                    h,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const c_void,
                    std::mem::size_of_val(&info) as u32,
                );
                Some(Self { h })
            }
        }

        pub fn add_pid(&self, pid: u32) {
            unsafe {
                const PROCESS_TERMINATE: u32 = 0x0001;
                let p = OpenProcess(PROCESS_TERMINATE, FALSE, pid);
                if p != 0 {
                    AssignProcessToJobObject(self.h, p);
                    CloseHandle(p);
                }
            }
        }

        pub fn kill_all(&self) {
            unsafe {
                TerminateJobObject(self.h, 1);
            }
        }
    }

    impl Drop for JobGuard {
        fn drop(&mut self) {
            unsafe {
                TerminateJobObject(self.h, 1);
                CloseHandle(self.h);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct JobGuard;
    impl JobGuard {
        pub fn new() -> Option<Self> {
            Some(Self)
        }
        pub fn add_pid(&self, _pid: u32) {}
        pub fn kill_all(&self) {}
    }
}

#[allow(unused_imports)]
pub use imp::JobGuard;
