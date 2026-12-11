//! 输入法、草稿和异步发送。
use super::*;
use crate::pet::{bridge, runtime};

pub(super) fn text_of(control: Hwnd) -> String {
    // 按原生输入框的实际长度读取，保留共享草稿的全文。
    let length = unsafe { GetWindowTextLengthW(control) }.max(0);
    let mut text = vec![0; length as usize + 1];
    let written = unsafe { GetWindowTextW(control, text.as_mut_ptr(), length + 1) };
    String::from_utf16_lossy(&text[..written.max(0) as usize])
}

pub(super) fn is_composing(input: Hwnd) -> bool {
    if COMPOSING.load(Ordering::Relaxed) {
        return true;
    }
    unsafe {
        let context = ImmGetContext(input);
        if context.is_null() {
            return false;
        }
        let active = ImmGetCompositionStringW(context, 8, std::ptr::null_mut(), 0) > 0;
        ImmReleaseContext(input, context);
        active
    }
}

pub(super) fn submit() {
    let Some((input, send)) = with_native(|native| {
        if native.pending.is_some() {
            return None;
        }
        Some((hwnd(native.input?), hwnd(native.send?)))
    }) else {
        return;
    };
    let draft = with_native(|native| native.retry.clone()).unwrap_or_else(|| text_of(input));
    let Some(text) = submission(&draft, is_composing(input)) else {
        return;
    };
    let text = text.to_owned();
    let (tx, rx) = mpsc::channel();
    let generation = runtime::generation();
    if std::thread::Builder::new()
        .name("desk-pet-chat".into())
        .spawn(move || {
            // 只提交给宿主。用户消息和每个回复分句都由宿主事件回填历史。
            let _ = tx.send(runtime::accepts(generation) && bridge::say(&text));
        })
        .is_err()
    {
        unsafe {
            SetWindowTextW(send, wide("重试发送").as_ptr());
        }
        return;
    }
    with_native(|native| {
        native.retry = None;
        native.pending = Some((draft, rx));
        native.waiting = true;
    });
    unsafe {
        EnableWindow(send, 0);
    }
}

fn submission(text: &str, composing: bool) -> Option<&str> {
    let text = text.trim();
    (!composing && !text.is_empty()).then_some(text)
}

pub(super) fn poll_submission() {
    let completed = with_native(|native| {
        native.input?;
        native.send?;
        let (_, reply) = native.pending.as_ref()?;
        let ok = match reply.try_recv() {
            Ok(ok) => ok,
            Err(TryRecvError::Disconnected) => false,
            Err(TryRecvError::Empty) => return None,
        };
        let (draft, _) = native.pending.take()?;
        Some((draft, ok, hwnd(native.input?), hwnd(native.send?)))
    });
    let Some((draft, ok, input, send)) = completed else {
        return;
    };
    if !ok {
        with_native(|native| {
            native.retry = Some(draft.clone());
            native.waiting = false;
        });
    }
    unsafe {
        if ok && text_of(input) == draft {
            SetWindowTextW(input, wide("").as_ptr());
        }
        EnableWindow(send, 1);
        SetWindowTextW(send, wide(if ok { "发送" } else { "重试发送" }).as_ptr());
    }
}

pub(super) unsafe extern "system" fn input_proc(
    window: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
    _id: usize,
    _data: usize,
) -> Lresult {
    match message {
        WM_IME_STARTCOMPOSITION => COMPOSING.store(true, Ordering::Relaxed),
        WM_IME_ENDCOMPOSITION => COMPOSING.store(false, Ordering::Relaxed),
        WM_GETDLGCODE if wparam == VK_RETURN => return DLGC_WANTMESSAGE,
        WM_KEYDOWN if wparam == VK_RETURN && !is_composing(window) && !shift_down() => {
            if lparam & (1 << 30) == 0 {
                submit();
            }
            return 0;
        }
        WM_CHAR if wparam == VK_RETURN && !is_composing(window) && !shift_down() => return 0,
        _ => {}
    }
    unsafe { DefSubclassProc(window, message, wparam, lparam) }
}

fn shift_down() -> bool {
    unsafe { GetKeyState(0x10) < 0 }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_during_ime_composition_keeps_the_draft() {
        assert_eq!(submission(" 中文词 ", true), None);
        assert_eq!(submission(" 中文词 ", false), Some("中文词"));
        assert_eq!(submission("  ", false), None);
    }

    #[test]
    fn native_edit_reads_the_full_shared_draft() {
        let draft = format!("{}ab", "草".repeat(32 * 1024 / 3));
        assert_eq!(draft.len(), 32 * 1024);
        let control = unsafe {
            CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide(&draft).as_ptr(),
                WS_POPUP | ES_MULTILINE,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            )
        };
        assert!(!control.is_null());
        let read_back = text_of(control);
        unsafe { DestroyWindow(control) };
        assert_eq!(read_back, draft);
    }
}
