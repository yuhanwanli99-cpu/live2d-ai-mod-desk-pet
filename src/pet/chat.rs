//! 桌宠上的独立 Win32 对话窗口。
#![allow(unsafe_code)]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use super::bubble_layout::dpi_scale;
use super::chat_layout::{self, Rect as LayoutRect};
use super::menu_state;
use super::win32::*;

mod disk;
mod draft;
mod input;
mod transcript;
mod window;

pub(super) use disk::init as init_disk;
pub(crate) use draft::install as install_shared_draft;
pub(super) use draft::{flush as flush_draft, retain_current as retain_draft};
pub use transcript::{clear, progress, push};
pub(super) use window::screen_rect;
pub use window::{close, poll, set_pet_hwnd, translate};

#[derive(Default)]
struct Native {
    pet: Option<usize>,
    chat: Option<usize>,
    edit: Option<usize>,
    input: Option<usize>,
    send: Option<usize>,
    pending: Option<(String, Receiver<bool>)>,
    draft: String,
    retry: Option<String>,
    shown: Vec<(u64, Vec<u16>)>,
    unseen: bool,
    waiting: bool,
    title: String,
    font: Option<usize>,
}

static NATIVE: Mutex<Native> = Mutex::new(Native {
    pet: None,
    chat: None,
    edit: None,
    input: None,
    send: None,
    pending: None,
    draft: String::new(),
    retry: None,
    shown: Vec::new(),
    unseen: false,
    waiting: false,
    title: String::new(),
    font: None,
});
static DIRTY: AtomicBool = AtomicBool::new(false);
static LAST_TOPMOST: AtomicBool = AtomicBool::new(false);
static COMPOSING: AtomicBool = AtomicBool::new(false);

fn hwnd(value: usize) -> Hwnd {
    value as Hwnd
}

fn with_native<R>(f: impl FnOnce(&mut Native) -> R) -> R {
    match NATIVE.lock() {
        Ok(mut guard) => f(&mut guard),
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}
