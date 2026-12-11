//! Windows 内核通知驱动的模型目录防抖。
#![allow(unsafe_code)]

use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::time::{Duration, Instant};

use super::win32::*;

pub(super) struct Watch {
    handle: Handle,
    reload_at: Option<Instant>,
}

impl Watch {
    pub(super) fn new(model: &Path) -> Option<Self> {
        let dir = model.parent()?;
        let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let handle =
            unsafe { FindFirstChangeNotificationW(wide.as_ptr(), 1, 0x01 | 0x02 | 0x08 | 0x10) };
        (handle as isize != -1 && !handle.is_null()).then_some(Self {
            handle,
            reload_at: None,
        })
    }

    pub(super) fn ready(&mut self, now: Instant) -> bool {
        if unsafe { WaitForSingleObject(self.handle, 0) } == 0 {
            unsafe { FindNextChangeNotification(self.handle) };
            self.reload_at = Some(now + Duration::from_millis(700));
        }
        if self.reload_at.is_some_and(|deadline| now >= deadline) {
            self.reload_at = None;
            return true;
        }
        false
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe { FindCloseChangeNotification(self.handle) };
    }
}
