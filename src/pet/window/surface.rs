//! 分层窗口及其 GDI 资源。句柄只由窗口线程持有。
use super::*;
use std::ffi::c_void;

/// 一扇宠物窗持有的原生资源；`Drop` 按反序释放。
pub(super) struct PetWindow {
    pub(super) hwnd: Hwnd,
    dib: Option<Dib>,
}

pub(super) struct Dib {
    mem_dc: Hdc,
    bitmap: Hbitmap,
    old_bitmap: Handle,
    /// DIB 像素首地址（顶朝下 32bpp BGRA），可用长度 `width*height*4`。
    bits: *mut u8,
    pub(super) width: i32,
    pub(super) height: i32,
}

impl PetWindow {
    /// 注册窗口类 → 建隐藏的分层窗口，待首帧成功后显示。
    pub(super) fn create(
        width: i32,
        height: i32,
        origin: Point,
        ex_style: u32,
    ) -> Result<Self, String> {
        let dib = Dib::new(width, height)?;
        let class_name = wide(CLASS_NAME);
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        if instance.is_null() {
            return Err(format!("GetModuleHandleW 失败: {}", last_os()));
        }
        let wnd_class = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: std::ptr::null_mut(),
            h_cursor: std::ptr::null_mut(),
            hbr_background: std::ptr::null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: std::ptr::null_mut(),
        };
        // 进程内重复开窗（mode=pet 关掉再开）：类名已注册
        // ERROR_CLASS_ALREADY_EXISTS=1410 不是错误，复用同一个窗口类。
        let registered = unsafe { RegisterClassExW(&wnd_class) } != 0;
        if !registered {
            let err = last_os();
            if err.raw_os_error() != Some(1410) {
                return Err(format!("RegisterClassExW 失败: {err}"));
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                origin.x,
                origin.y,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(format!("CreateWindowExW 失败: {}", last_os()));
        }
        Ok(Self {
            hwnd,
            dib: Some(dib),
        })
    }

    pub(super) fn dib(&self) -> &Dib {
        self.dib.as_ref().expect("角色窗拥有 DIB")
    }

    pub(super) fn replace_dib(&mut self, dib: Dib) {
        self.dib = Some(dib);
    }

    pub(super) fn present(
        &mut self,
        frame: &RgbaFrame,
        opacity: f32,
        chroma: ChromaMode,
    ) -> Result<(), String> {
        self.dib.as_mut().expect("角色窗拥有 DIB").present(
            self.hwnd,
            hit::origin(),
            frame,
            opacity,
            chroma,
        )
    }
}

impl Dib {
    pub(super) fn new(width: i32, height: i32) -> Result<Self, String> {
        // 屏幕 DC 只用来建内存 DC / DIB，建完立刻还回去（不长期持有）。
        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            return Err(format!("GetDC(NULL) 失败: {}", last_os()));
        }
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.is_null() {
            unsafe {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
            }
            return Err(format!("CreateCompatibleDC 失败: {}", last_os()));
        }
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: width,
                // **负高度 = 顶朝下**：第 0 行就是屏幕最上面一行，与 RgbaFrame 行序一致。
                bi_height: -height,
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: (width * height * 4) as u32,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            colors: [0],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(
                screen_dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
        if bitmap.is_null() || bits.is_null() {
            let err = last_os();
            unsafe {
                if !bitmap.is_null() {
                    let _ = DeleteObject(bitmap);
                }
                let _ = DeleteDC(mem_dc);
            }
            return Err(format!("CreateDIBSection 失败: {err}"));
        }
        let old_bitmap = unsafe { SelectObject(mem_dc, bitmap) };
        if old_bitmap.is_null() || old_bitmap as isize == -1 {
            let err = last_os();
            unsafe {
                let _ = DeleteObject(bitmap);
                let _ = DeleteDC(mem_dc);
            }
            return Err(format!("SelectObject 失败: {err}"));
        }
        Ok(Self {
            mem_dc,
            bitmap,
            old_bitmap,
            bits: bits.cast::<u8>(),
            width,
            height,
        })
    }

    /// 一帧：预乘写进 DIB，再 `UpdateLayeredWindow` 交给 DWM。
    ///
    /// `opacity` 只进 `SourceConstantAlpha`（整窗淡出）；命中测试读的是**原始**
    /// alpha，所以淡出到 0.1 时依然能点中角色。
    pub(super) fn present(
        &mut self,
        hwnd: Hwnd,
        origin: Point,
        frame: &RgbaFrame,
        opacity: f32,
        chroma: ChromaMode,
    ) -> Result<(), String> {
        if frame.width != self.width as u32 || frame.height != self.height as u32 {
            return Err(format!(
                "帧尺寸 {}x{} 与窗 {}x{} 不一致",
                frame.width, frame.height, self.width, self.height
            ));
        }
        let len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: bits 来自 CreateDIBSection，长度 = width*height*4（上面刚校验过帧
        // 尺寸），且这块 DIB 只有本结构这一个写入者。
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits, len) };
        capture::fill_dib(frame, pixels, chroma);
        let size = Size {
            cx: self.width,
            cy: self.height,
        };
        let src = Point { x: 0, y: 0 };
        let blend = capture::blend_function(opacity, chroma);
        // 窗位置以 `hit.rs` 的状态为准（拖动会改它）；只读一次，避免两次加锁。
        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            return Err(format!("GetDC(NULL) 失败: {}", last_os()));
        }
        // pptDst = 窗左上角在屏幕上的位置；psize = 源尺寸（与 DIB 同尺寸，不缩放）；
        // pptSrc = 源位图左上角。ULW_ALPHA + AC_SRC_ALPHA ⇒ 按 DIB 的预乘 alpha 混合。
        let ok = unsafe {
            UpdateLayeredWindow(
                hwnd,
                screen_dc,
                &origin,
                &size,
                self.mem_dc,
                &src,
                0,
                &blend,
                ULW_ALPHA,
            )
        };
        let err = if ok == 0 { Some(last_os()) } else { None };
        unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
        match err {
            Some(e) => Err(format!("UpdateLayeredWindow 失败: {e}")),
            None => Ok(()),
        }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
        }
    }
}

impl Drop for PetWindow {
    fn drop(&mut self) {
        super::super::runtime::begin_close();
        super::super::runtime::clear_hwnd();
        drop(self.dib.take());
        unsafe { DestroyWindow(self.hwnd) };
    }
}
