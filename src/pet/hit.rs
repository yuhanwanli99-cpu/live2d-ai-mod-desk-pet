//! 命中与拖动（`hit` 配置键的落地）。
//!
//! - 缺省 `opaque`：按最近一帧的 alpha 采样——alpha ≥ 16 判命中（吃鼠标、可拖），
//!   否则穿透到下面的窗，桌面图标照样能点；
//! - `through`：整窗穿透；
//! - `window`：整矩形吃鼠标（空像素也吃），只给调试。注意分层窗里 **alpha=0 的
//!   像素由系统判为穿透**，所以帧循环会把帧 alpha 抬到 1（不可见）。
//!
//! **S2 只搬纯采样/判定**（`HitMap` / `Verdict` / `verdict`，Linux 单测真跑）。
//! Win32 段（`WM_NCHITTEST` / 光标捕获 / 拖动）随 S3 搬入。

use l2d::renderer::RgbaFrame;

use crate::config::HitMode;

/// alpha ≥ 16 判为命中：只要不是「几乎全透明」的像素，就允许点击/拖动。
/// 取 16 而不是 1，是为了不让描边处 1~2 级的抗锯齿残值把窗「咬」出一个假区域。
pub const ALPHA_HIT_THRESHOLD: u8 = 16;

/// 最近一帧的 alpha 采样表：每像素一个字节，行优先，长度 = 宽 × 高。
///
/// 60 Hz 下**复用同一块 `Vec`**（`refresh` 只 `clear` + `push`），避免每帧一次
/// 上兆字节的分配/释放。
#[derive(Default)]
pub struct HitMap {
    width: u32,
    height: u32,
    alpha: Vec<u8>,
}

impl HitMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// 用一帧刷新采样表（窗尺寸变了才需要重新增长 `Vec`）。
    pub fn refresh(&mut self, frame: &RgbaFrame) {
        self.width = frame.width;
        self.height = frame.height;
        let needed = (self.width as usize).saturating_mul(self.height as usize);
        self.alpha.clear();
        self.alpha
            .reserve(needed.saturating_sub(self.alpha.capacity()));
        for pixel in frame.pixels.as_chunks::<4>().0 {
            self.alpha.push(pixel[3]);
        }
    }

    /// 窗内像素 `(x, y)` 是否命中；越界一律不命中。
    pub fn hits_at(&self, x: i32, y: i32) -> bool {
        if x < 0 || y < 0 {
            return false;
        }
        let (x, y) = (x as u32, y as u32);
        if x >= self.width || y >= self.height {
            return false;
        }
        match self.alpha.get((y * self.width + x) as usize) {
            Some(&alpha) => alpha >= ALPHA_HIT_THRESHOLD,
            None => false,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.alpha.is_empty()
    }
}

/// `WM_NCHITTEST` 的结论（纯值，便于 Linux 单测）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// 交给下面的窗（桌面图标、浏览器等照常可点）。
    Transparent,
    /// 本窗吃鼠标（可点、可拖）。
    Client,
}

/// 命中判定：模式 + 最近一帧 + 窗内坐标（客户区像素，原点在窗左上角）。
///
/// `dragging` 为真时无条件 `Client`：拖动中光标可能已经离开角色（甚至离开窗），
/// 这一小段必须把窗钉在手上的捕获里，松手后自然恢复。
pub fn verdict(mode: HitMode, map: Option<&HitMap>, cx: i32, cy: i32, dragging: bool) -> Verdict {
    if dragging {
        return Verdict::Client;
    }
    match mode {
        HitMode::Through => Verdict::Transparent,
        HitMode::Window => Verdict::Client,
        HitMode::Opaque => match map {
            Some(map) if map.hits_at(cx, cy) => Verdict::Client,
            _ => Verdict::Transparent,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_from(width: u32, height: u32, alphas: &[u8]) -> HitMap {
        let mut pixels = Vec::with_capacity(alphas.len() * 4);
        for &alpha in alphas {
            pixels.extend_from_slice(&[10, 20, 30, alpha]);
        }
        let frame = RgbaFrame {
            width,
            height,
            pixels,
        };
        let mut map = HitMap::new();
        map.refresh(&frame);
        map
    }

    #[test]
    fn refresh_extracts_alpha_per_pixel() {
        let map = map_from(2, 1, &[0, 200]);
        assert!(!map.hits_at(0, 0));
        assert!(map.hits_at(1, 0));
    }

    #[test]
    fn out_of_bounds_never_hits() {
        let map = map_from(2, 2, &[255, 255, 255, 255]);
        for (x, y) in [(-1, 0), (0, -1), (2, 0), (0, 2), (99, 99)] {
            assert!(!map.hits_at(x, y), "({x},{y}) 越界必须不命中");
        }
    }

    #[test]
    fn refresh_reuses_the_same_buffer_on_repeat_frames() {
        let mut map = HitMap::new();
        let frame = RgbaFrame {
            width: 4,
            height: 4,
            pixels: vec![255; 4 * 4 * 4],
        };
        map.refresh(&frame);
        let capacity = map.alpha.capacity();
        for _ in 0..3 {
            map.refresh(&frame);
        }
        assert_eq!(map.alpha.capacity(), capacity, "复用同一块缓冲，不重复分配");
    }

    #[test]
    fn verdict_respects_each_hit_mode() {
        let map = map_from(2, 1, &[0, 255]);
        // through：整窗穿透，无视采样表。
        assert_eq!(
            verdict(HitMode::Through, Some(&map), 1, 0, false),
            Verdict::Transparent
        );
        // window：整矩形吃鼠标，空像素也吃。
        assert_eq!(
            verdict(HitMode::Window, Some(&map), 0, 0, false),
            Verdict::Client
        );
        // opaque：按 alpha 走。
        assert_eq!(
            verdict(HitMode::Opaque, Some(&map), 0, 0, false),
            Verdict::Transparent
        );
        assert_eq!(
            verdict(HitMode::Opaque, Some(&map), 1, 0, false),
            Verdict::Client
        );
        // 没有采样表（建窗后首帧之前）：opaque 最保守地穿透。
        assert_eq!(
            verdict(HitMode::Opaque, None, 1, 0, false),
            Verdict::Transparent
        );
    }

    #[test]
    fn dragging_beats_every_mode_so_capture_is_kept() {
        let map = map_from(2, 1, &[0, 0]);
        for mode in [HitMode::Opaque, HitMode::Through, HitMode::Window] {
            assert_eq!(
                verdict(mode, Some(&map), 0, 0, true),
                Verdict::Client,
                "拖动中必须一律吃鼠标（{mode:?}）"
            );
        }
    }
}
