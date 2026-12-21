use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use eframe::egui::ColorImage;
use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_RESIZETOFIT,
    SIIGBF_THUMBNAILONLY,
};

pub struct ThumbManager {
    req_tx: Sender<PathBuf>,
    res_rx: Receiver<(PathBuf, Option<ColorImage>)>,
    in_flight: HashSet<PathBuf>,
}

impl ThumbManager {
    pub fn new(ctx: eframe::egui::Context) -> Self {
        let (req_tx, req_rx) = mpsc::channel::<PathBuf>();
        let (res_tx, res_rx) = mpsc::channel::<(PathBuf, Option<ColorImage>)>();

        thread::spawn(move || unsafe {
            let com_hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            while let Ok(path) = req_rx.recv() {
                let img = extract_shell_thumbnail(&path, 384, 216);
                let _ = res_tx.send((path, img));
                ctx.request_repaint();
            }
            if com_hr.is_ok() {
                CoUninitialize();
            }
        });

        Self {
            req_tx,
            res_rx,
            in_flight: HashSet::new(),
        }
    }

    pub fn request(&mut self, path: PathBuf) {
        if self.in_flight.insert(path.clone()) {
            let _ = self.req_tx.send(path);
        }
    }

    pub fn poll_results(&mut self) -> Vec<(PathBuf, Option<ColorImage>)> {
        let mut out = Vec::new();
        while let Ok(item) = self.res_rx.try_recv() {
            self.in_flight.remove(&item.0);
            out.push(item);
        }
        out
    }
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(Some(0)).collect()
}

unsafe fn extract_shell_thumbnail(path: &PathBuf, target_w: i32, target_h: i32) -> Option<ColorImage> {
    let safe_path = crate::config::validate_local_video_path(path).ok()?;
    let wide = to_wide(safe_path.as_os_str());

    let factory: IShellItemImageFactory =
        SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;

    let size = SIZE {
        cx: target_w,
        cy: target_h,
    };
    let hbitmap: HBITMAP = factory
        .GetImage(size, SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK)
        .ok()?;

    let image = hbitmap_to_color_image(hbitmap);
    let _ = DeleteObject(HGDIOBJ(hbitmap.0));
    image
}

unsafe fn hbitmap_to_color_image(hbitmap: HBITMAP) -> Option<ColorImage> {
    let mut bmp = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbitmap.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bmp as *mut BITMAP as *mut _),
    );
    if got == 0 || bmp.bmWidth <= 0 || bmp.bmHeight <= 0 {
        return None;
    }

    let w = bmp.bmWidth as usize;
    let h = bmp.bmHeight as usize;
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: bmp.bmWidth,
            // Negative height yields top-down rows.
            biHeight: -bmp.bmHeight,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut pixels = vec![0u8; w * h * 4];
    let hdc = CreateCompatibleDC(None);
    if hdc.is_invalid() {
        return None;
    }

    let lines = GetDIBits(
        hdc,
        hbitmap,
        0,
        bmp.bmHeight as u32,
        Some(pixels.as_mut_ptr() as *mut _),
        &mut info,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(hdc);

    if lines == 0 {
        return None;
    }

    // Convert BGRA -> opaque RGBA (some Shell video thumbnails leave alpha as 0).
    for px in pixels.chunks_exact_mut(4) {
        px.swap(0, 2);
        px[3] = 255;
    }

    Some(ColorImage::from_rgba_unmultiplied([w, h], &pixels))
}
