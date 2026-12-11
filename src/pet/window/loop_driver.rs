//! Win32 消息派发与渲染节拍。
use super::*;

/// 动作和口型维持 60 Hz，桌面分层窗口默认每秒提交 30 帧。
pub(super) fn present_hz(value: Option<&str>) -> u32 {
    if value == Some("60") { 60 } else { 30 }
}

pub(super) fn wait_for_messages(timeout: Duration) -> Result<(), String> {
    const QS_ALLINPUT: u32 = 0x04ff;
    const MWMO_INPUTAVAILABLE: u32 = 0x0004;
    let millis = timeout.as_micros().div_ceil(1000) as u32;
    let result = unsafe {
        MsgWaitForMultipleObjectsEx(
            0,
            std::ptr::null(),
            millis,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        )
    };
    if result == u32::MAX {
        Err(last_os().to_string())
    } else {
        Ok(())
    }
}

pub(super) fn p95_ms(samples: &mut [Duration]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let index = (samples.len() * 95).div_ceil(100) - 1;
    samples.select_nth_unstable(index).1.as_secs_f64() * 1000.0
}
/// 一轮循环最多补几步：慢机不追帧，但待机速度仍接近真实时间。
pub(super) const MAX_STEPS_PER_FRAME: u32 = 3;
/// 单轮最多吸收的挂起时间（避免长阻塞后一次补几十步）。
pub(super) const MAX_CATCH_UP: Duration = Duration::from_millis(100);

/// 非阻塞抽干消息队列；返回 `false` 表示收到 `WM_QUIT`（该退出了）。
///
/// `PeekMessageW` 的返回值是 BOOL：0 = 队列空，-1 = 出错（不是「有消息」）。
pub(super) fn pump_messages() -> Result<bool, String> {
    loop {
        let mut msg: Msg = unsafe { std::mem::zeroed() };
        let has = unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) };
        if has == 0 {
            return Ok(true);
        }
        if has < 0 {
            return Err(format!("PeekMessageW 失败: {}", last_os()));
        }
        if msg.message == WM_QUIT {
            return Ok(false);
        }
        unsafe {
            if !super::super::chat::translate(&mut msg)
                && !super::super::model_picker::translate(&mut msg)
            {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_limit_and_percentile() {
        assert_eq!(present_hz(None), 30);
        assert_eq!(present_hz(Some("60")), 60);
        assert_eq!(present_hz(Some("120")), 30);
        assert_eq!(p95_ms(&mut []), 0.0);
        let mut samples =
            std::array::from_fn::<_, 100, _>(|i| Duration::from_millis(100 - i as u64));
        assert_eq!(p95_ms(&mut samples), 95.0);
    }
}
