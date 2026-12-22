//! Image decoding with the codecs that come with the OS, for formats the `image` crate can't read:
//! AVIF, HEIC, JPEG XR, cursors, camera RAW. On Windows: WIC, including codecs installed from the
//! Microsoft Store.
// ponytail: Windows only; on macOS ImageIO (`CGImageSource`) can fill the same function.

use std::path::Path;

/// Decoded first frame, BGRA pixels (straight alpha) row by row (stride = `width * 4`).
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Decode the first frame of the file. Blocks; call it from a background thread.
pub fn decode(path: &Path) -> Result<Image, String> {
    imp::decode(path)
}

#[cfg(windows)]
mod imp {
    use super::Image;
    use std::path::Path;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize};
    use windows::core::HSTRING;

    /// Larger images are refused: a damaged header must not make us allocate all memory.
    const MAX_BYTES: u64 = 1 << 30;

    pub(super) fn decode(path: &Path) -> Result<Image, String> {
        unsafe {
            // Fails when the thread already uses another COM mode; COM is usable then too, but not ours to close.
            let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
            let result = read(path);
            if com {
                CoUninitialize();
            }
            result
        }
    }

    unsafe fn read(path: &Path) -> Result<Image, String> {
        let err = |e: windows::core::Error| format!("Windows has no codec that can read this image (0x{:08X})", e.code().0);
        unsafe {
            let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(err)?;
            let decoder = wic.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand).map_err(err)?;
            let frame = decoder.GetFrame(0).map_err(err)?;
            let bgra = wic.CreateFormatConverter().map_err(err)?;
            bgra.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0., WICBitmapPaletteTypeCustom).map_err(err)?;
            let (mut width, mut height) = (0, 0);
            bgra.GetSize(&mut width, &mut height).map_err(err)?;
            let bytes = width as u64 * height as u64 * 4;
            if bytes == 0 || bytes > MAX_BYTES {
                return Err(format!("Image size {width} × {height} is not supported"));
            }
            let mut pixels = vec![0; bytes as usize];
            bgra.CopyPixels(std::ptr::null(), width * 4, &mut pixels).map_err(err)?;
            Ok(Image { width, height, bgra: pixels })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub(super) fn decode(_: &std::path::Path) -> Result<super::Image, String> {
        Err("This image format is not supported".into())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn decodes_pixels_and_reports_unknown_files() {
        let dir = std::env::temp_dir().join(format!("tubruk-image-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 2x1 cursor, 32-bit: red then half-transparent blue (a format the `image` crate doesn't recognize).
        let mut cur = vec![0, 0, 2, 0, 1, 0, 2, 1, 0, 0, 0, 0, 0, 0, 52, 0, 0, 0, 22, 0, 0, 0];
        cur.extend([40, 0, 0, 0, 2, 0, 0, 0, 2, 0, 0, 0, 1, 0, 32, 0]);
        cur.extend([0; 24]);
        cur.extend([0, 0, 255, 255, 255, 0, 0, 128, 0, 0, 0, 0]);
        std::fs::write(dir.join("a.cur"), cur).unwrap();
        let image = decode(&dir.join("a.cur")).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(image.bgra, [0, 0, 255, 255, 255, 0, 0, 128]);

        std::fs::write(dir.join("b.heic"), "not an image").unwrap();
        assert!(decode(&dir.join("b.heic")).is_err());
        assert!(decode(&dir.join("missing.avif")).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
