//! 开关窗、就绪和迟到工作的共同生命周期。

pub(super) type Generation = usize;
pub(super) type WindowRect = (i32, i32, i32, i32);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Phase {
    #[default]
    Closed,
    Opening,
    Visible,
    Hidden,
    Closing,
}

#[derive(Default)]
pub(super) struct WindowState {
    pub(super) generation: Generation,
    pub(super) phase: Phase,
    pub(super) rect: Option<WindowRect>,
    pub(super) error: Option<String>,
    #[cfg(windows)]
    pub(super) hwnd: Option<usize>,
}

impl WindowState {
    pub(super) fn begin(&mut self) -> Option<Generation> {
        if self.phase != Phase::Closed {
            return None;
        }
        self.generation = self.generation.checked_add(1).expect("窗口代次溢出");
        self.phase = Phase::Opening;
        self.error = None;
        Some(self.generation)
    }

    pub(super) fn opened(&mut self, rect: WindowRect) -> bool {
        if self.phase != Phase::Opening {
            return false;
        }
        self.rect = Some(rect);
        self.phase = Phase::Visible;
        true
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        if matches!(self.phase, Phase::Visible | Phase::Hidden) {
            self.phase = if visible {
                Phase::Visible
            } else {
                Phase::Hidden
            };
        }
    }

    pub(super) fn close(&mut self, generation: Generation) -> bool {
        if self.generation != generation || self.phase == Phase::Closed {
            return false;
        }
        self.phase = Phase::Closing;
        true
    }

    pub(super) fn finish(&mut self, generation: Generation) {
        if self.generation == generation {
            self.phase = Phase::Closed;
            self.rect = None;
            #[cfg(windows)]
            {
                self.hwnd = None;
            }
        }
    }

    pub(super) fn accepts(&self, generation: Generation) -> bool {
        self.generation == generation && matches!(self.phase, Phase::Visible | Phase::Hidden)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_close_during_opening_prevents_ready_and_allows_a_later_open() {
        let mut state = WindowState::default();
        let first = state.begin().unwrap();
        assert!(state.begin().is_none());
        assert!(state.close(first));
        assert!(!state.opened((0, 0, 8, 12)));
        state.finish(first);
        let second = state.begin().unwrap();
        assert!(state.opened((-8, 0, 8, 12)));
        assert!(!state.close(first));
        state.finish(first);
        assert!(!state.accepts(first));
        state.set_visible(false);
        assert_eq!(state.phase, Phase::Hidden);
        assert!(state.accepts(second));
        state.set_visible(true);
        assert_eq!(state.phase, Phase::Visible);
    }

    #[test]
    fn failure_is_available_after_close_until_the_next_attempt() {
        let mut state = WindowState::default();
        let generation = state.begin().unwrap();
        state.error = Some("分配失败".into());
        state.finish(generation);
        assert_eq!(state.error.as_deref(), Some("分配失败"));
        assert!(state.rect.is_none());
        assert!(state.begin().is_some());
        assert!(state.error.is_none());
    }
}
