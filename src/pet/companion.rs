//! 窗线程每帧一次的编排：抽事件 → 推进按住说话 → 气泡到期 → 画进同一帧。
//!
//! 全部状态住在这里，`window.rs` 只多两行（`new` 与 `tick`），避免把那扇窗
//! 撑过 500 行。构造时才 `bridge::open_events()`——**窗没开不分配通道**；
//! `Drop` 时撤掉，之后 supervisor 的事件重新变回 no-op。

#![allow(unsafe_code)]

use std::sync::mpsc;
use std::time::Instant;

use l2d::renderer::RgbaFrame;

use super::bridge::{self, PetEvent};
use super::bubble::{self, BubbleState, TextCache};
// TextCache 在 bubble 里（Windows 才有；本文件也只在 Windows 编译）。
use super::menu_state;
use super::talk;
use super::win32::{GetDpiForSystem, GetDpiForWindow, Hwnd};

pub struct Companion {
    events: mpsc::Receiver<PetEvent>,
    /// D3（2026-11-25）：前端事实流订阅。窗开着才有订阅（没人订阅 = 不积累队列）。
    frontend: Option<live2d_ai_mod_system::FrontendEventReceiver>,
    bubble: BubbleState,
    cache: TextCache,
    /// 用户句自己的文字栅格缓存，与 AI 句分开。
    user_cache: TextCache,
    /// 每帧读当前窗 DPI，跨显示器移动后不会继续用首次缩放。
    pet_hwnd: Hwnd,
    popup: Option<super::window::bubble_popup::BubblePopup>,
    streaming_turn: Option<u64>,
}

impl Companion {
    /// 建窗成功后调；此刻才有接收端，也才有麦克风/气泡这条旁路。
    pub fn new(pet_hwnd: Hwnd) -> Self {
        super::chat::init_disk();
        Self {
            events: bridge::open_events(),
            frontend: bridge::subscribe_frontend(),
            bubble: BubbleState::default(),
            cache: TextCache::new(),
            user_cache: TextCache::new(),
            pet_hwnd,
            popup: None,
            streaming_turn: None,
        }
    }

    /// 桌宠隐藏时也要维持事件、录音计时和独立会话窗口。
    pub fn tick(&mut self, now: Instant) {
        // 0) D3：抽干前端事实流（hub 通道），转成气泡事实。
        if let Some(rx) = &self.frontend {
            while let Some(item) = rx.try_recv() {
                match item {
                    live2d_ai_mod_system::FrontendEventItem::Event(ev) => {
                        use live2d_ai_mod_system::FrontendEventKind;
                        match &ev.kind {
                            FrontendEventKind::ReplyProgress {
                                text,
                                revision,
                                ended,
                            } => {
                                if let Some(turn) = ev.turn {
                                    self.streaming_turn = Some(turn);
                                    super::chat::progress(turn, *revision, *ended, text);
                                }
                            }
                            FrontendEventKind::UserLine { text } => {
                                self.streaming_turn = None;
                                super::chat::push("我", text);
                            }
                            FrontendEventKind::Sentence { text }
                                if self.streaming_turn.is_none()
                                    || self.streaming_turn != ev.turn =>
                            {
                                super::chat::push("AI", text);
                            }
                            _ => {}
                        }
                        bridge::publish_frontend_event(&ev);
                    }
                    // 溢出：本轮气泡允许丢（它只是展示面），按快照 resync 即可。
                    live2d_ai_mod_system::FrontendEventItem::Overflow { .. } => {}
                }
            }
        }

        // 1) 抽干送进本线程的事实（顺序即发送顺序）。
        while let Ok(event) = self.events.try_recv() {
            match event {
                PetEvent::Sentence(text) => {
                    self.bubble.on_sentence(&text, now, bridge::is_playing());
                }
                PetEvent::UserLine(text) => {
                    self.bubble.on_user_line(&text, now);
                }
                PetEvent::VoiceStarted => self.bubble.on_voice_started(),
                PetEvent::VoiceEnded => self.bubble.on_voice_ended(),
            }
        }

        // 2) 按住说话的 300 ms / 120 秒判定与「没配钥匙 / 没听清」提示。
        for notice in talk::poll() {
            self.bubble.on_notice(notice.text, notice.ttl, now);
        }

        // 3) 到期（只出文字 4 秒、notice 自己的 ttl、播放保险丝）。
        self.bubble.tick(now);

        // 4) 简易会话框按菜单状态开 / 关 / 置顶 / 重绘（独立于角色窗）。
        super::chat::poll();
        super::menu::poll_handoff(self.pet_hwnd);
    }

    pub fn hide_bubbles(&mut self) {
        super::window::bubble_popup::BubblePopup::hide(&mut self.popup);
    }

    pub fn overlay(&mut self, frame: &mut RgbaFrame) {
        let state = menu_state::get();
        let (show_user, show_ai) = menu_state::bubble_visibility(&state);
        if !(show_user && self.bubble.user_text().is_some()
            || show_ai && self.bubble.text().is_some())
        {
            self.hide_bubbles();
            return;
        }
        let mut dpi = unsafe { GetDpiForWindow(self.pet_hwnd) };
        if dpi == 0 {
            dpi = unsafe { GetDpiForSystem() };
        }
        use super::bubble_layout::BubbleRect;
        let origin = super::hit::origin();
        let mut obstacles = Vec::with_capacity(2);
        if let Some((x0, y0, x1, y1)) = frame.visible_bbox() {
            let w = (x1 - x0) as i32;
            let h = (y1 - y0) as i32;
            obstacles.push(BubbleRect {
                x: x0 as i32 + w / 5,
                y: y0 as i32,
                w: w * 3 / 5,
                h: h / 3,
            });
        }
        if let Some(chat) = super::chat::screen_rect() {
            obstacles.push(BubbleRect {
                x: chat.left - origin.x,
                y: chat.top - origin.y,
                w: chat.right - chat.left,
                h: chat.bottom - chat.top,
            });
        }
        let bounds = super::window::geometry::monitor_work(self.pet_hwnd).map(|work| {
            let x = (work.left - origin.x).max(0);
            let y = (work.top - origin.y).max(0);
            BubbleRect {
                x,
                y,
                w: (work.right - origin.x).min(frame.width as i32) - x,
                h: (work.bottom - origin.y).min(frame.height as i32) - y,
            }
        });
        if bubble::overlay_with_bounds(
            frame,
            &self.bubble,
            &mut self.cache,
            &mut self.user_cache,
            show_user,
            show_ai,
            dpi,
            bounds,
            &obstacles,
        ) {
            self.hide_bubbles();
        } else {
            super::window::bubble_popup::BubblePopup::show(
                &mut self.popup,
                self.pet_hwnd,
                &self.bubble,
                &mut self.cache,
                &mut self.user_cache,
                show_user,
                show_ai,
                dpi,
            );
        }
    }
}

impl Drop for Companion {
    fn drop(&mut self) {
        super::runtime::begin_close();
        talk::shutdown();
        super::hit::cancel_drag();
        // 宠物窗关了，那块小窗不能留在屏幕上（它的消息循环也一起没了）。
        super::chat::close();
        drop(self.popup.take());
        bridge::close_events();
    }
}
