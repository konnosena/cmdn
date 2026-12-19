// Clipboard reads for pasting into a terminal. Programs such as Claude Code take
// an image as a file path, so a bitmap is saved as a temporary PNG.

use std::{
    env, fs, io, mem,
    path::{Path, PathBuf},
    ptr, slice, thread,
    time::Duration,
};

use serde::Serialize;
use windows_sys::Win32::{
    Foundation::SYSTEMTIME,
    System::{
        DataExchange::{
            CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
            RegisterClipboardFormatW,
        },
        Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        Ole::{CF_DIB, CF_DIBV5, CF_HDROP},
        SystemInformation::GetLocalTime,
    },
    UI::Shell::DragQueryFileW,
};

const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;
const MAX_PIXELS: usize = 1 << 28;
const STALE_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ClipboardContent {
    Text { text: String },
    Files { paths: Vec<String> },
    Image { path: String },
    Empty,
}

enum Data {
    Files(Vec<String>),
    Png(Vec<u8>),
    Dib(Vec<u8>),
    Nothing,
}

#[tauri::command(async)]
pub fn paste_clipboard() -> Result<ClipboardContent, String> {
    read().map_err(|error| error.to_string())
}

fn read() -> io::Result<ClipboardContent> {
    if let Ok(text) = arboard::Clipboard::new().and_then(|mut clipboard| clipboard.get_text())
        && !text.is_empty()
    {
        return Ok(ClipboardContent::Text { text });
    }
    let png = match read_data()? {
        Data::Files(paths) => return Ok(ClipboardContent::Files { paths }),
        Data::Png(png) => png,
        Data::Dib(dib) => {
            let bitmap = decode_dib(&dib).ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Unsupported clipboard bitmap")
            })?;
            encode_png(&bitmap)?
        }
        Data::Nothing => return Ok(ClipboardContent::Empty),
    };
    let path = save_png(&image_directory(), &png)?;
    Ok(ClipboardContent::Image {
        path: path.to_string_lossy().into_owned(),
    })
}

struct OpenedClipboard;

impl OpenedClipboard {
    fn open() -> io::Result<Self> {
        // Another program may hold the clipboard for a moment.
        for _ in 0..10 {
            if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
                return Ok(Self);
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::last_os_error())
    }
}

impl Drop for OpenedClipboard {
    fn drop(&mut self) {
        unsafe { CloseClipboard() };
    }
}

fn read_data() -> io::Result<Data> {
    let _clipboard = OpenedClipboard::open()?;
    let files = dropped_files();
    if !files.is_empty() {
        return Ok(Data::Files(files));
    }
    let name: Vec<u16> = "PNG".encode_utf16().chain([0]).collect();
    let png_format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if let Some(png) = (png_format != 0)
        .then(|| global_bytes(png_format))
        .flatten()
        .and_then(trim_png)
    {
        return Ok(Data::Png(png));
    }
    // Windows converts between the bitmap formats; DIBV5 keeps the alpha mask.
    for format in [CF_DIBV5, CF_DIB] {
        if let Some(dib) = global_bytes(format.into()) {
            return Ok(Data::Dib(dib));
        }
    }
    Ok(Data::Nothing)
}

fn dropped_files() -> Vec<String> {
    let format = CF_HDROP.into();
    if unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return Vec::new();
    }
    let drop = unsafe { GetClipboardData(format) };
    if drop.is_null() {
        return Vec::new();
    }
    let count = unsafe { DragQueryFileW(drop, u32::MAX, ptr::null_mut(), 0) };
    (0..count)
        .filter_map(|index| {
            let length = unsafe { DragQueryFileW(drop, index, ptr::null_mut(), 0) };
            let mut buffer = vec![0u16; length as usize + 1];
            let copied =
                unsafe { DragQueryFileW(drop, index, buffer.as_mut_ptr(), length + 1) } as usize;
            (copied > 0).then(|| String::from_utf16_lossy(&buffer[..copied.min(length as usize)]))
        })
        .collect()
}

fn global_bytes(format: u32) -> Option<Vec<u8>> {
    if unsafe { IsClipboardFormatAvailable(format) } == 0 {
        return None;
    }
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return None;
    }
    let data = unsafe { GlobalLock(handle) };
    if data.is_null() {
        return None;
    }
    let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), GlobalSize(handle)) }.to_vec();
    unsafe { GlobalUnlock(handle) };
    Some(bytes)
}

// The clipboard rounds its memory up, so drop anything after the last chunk.
fn trim_png(mut png: Vec<u8>) -> Option<Vec<u8>> {
    if !png.starts_with(PNG_SIGNATURE) {
        return None;
    }
    if let Some(end) = png.windows(4).rposition(|chunk| chunk == b"IEND") {
        png.truncate((end + 8).min(png.len()));
    }
    Some(png)
}

#[derive(Debug, PartialEq)]
struct Bitmap {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

// Decodes a packed DIB (CF_DIB or CF_DIBV5): a BITMAPINFOHEADER or a later
// version, optional color masks and table, then rows that start at the bottom
// unless the height is negative.
fn decode_dib(data: &[u8]) -> Option<Bitmap> {
    let u32_at = |offset: usize| {
        data.get(offset..offset + 4)
            .map(|bytes| u32::from_le_bytes(bytes.try_into().unwrap()))
    };
    let header_size = u32_at(0)? as usize;
    if header_size < 40 {
        return None;
    }
    let width = u32_at(4)? as i32;
    let height = u32_at(8)? as i32;
    let bit_count = u32_at(12)? >> 16;
    let compression = u32_at(16)?;
    let colors_used = u32_at(32)? as usize;
    if width <= 0 || height == 0 {
        return None;
    }
    let (columns, rows) = (width as usize, height.unsigned_abs() as usize);
    if columns.checked_mul(rows)? > MAX_PIXELS {
        return None;
    }

    let mut offset = header_size;
    let masks = match (bit_count, compression) {
        (24, BI_RGB) => None,
        // The high byte is officially unused, but some programs put alpha there
        // and say so with a V5 alpha mask.
        (32, BI_RGB) => Some([
            0xff_0000,
            0xff00,
            0xff,
            if header_size >= 56 { u32_at(52)? } else { 0 },
        ]),
        (16, BI_RGB) => Some([0x7c00, 0x3e0, 0x1f, 0]),
        (16 | 32, BI_BITFIELDS) if header_size >= 52 => Some([
            u32_at(40)?,
            u32_at(44)?,
            u32_at(48)?,
            if header_size >= 56 { u32_at(52)? } else { 0 },
        ]),
        (16 | 32, BI_BITFIELDS) => {
            offset += 12;
            Some([u32_at(40)?, u32_at(44)?, u32_at(48)?, 0])
        }
        _ => return None,
    };
    offset += colors_used.checked_mul(4)?;

    let pixel_size = bit_count as usize / 8;
    let stride = (columns * pixel_size).div_ceil(4) * 4;
    let image_size = stride.checked_mul(rows)?;
    // Some writers repeat the masks after a V4 or V5 header.
    if let Some([red, green, blue, _]) = masks
        && compression == BI_BITFIELDS
        && header_size > 40
        && data.len() >= offset + 12 + image_size
        && [u32_at(offset)?, u32_at(offset + 4)?, u32_at(offset + 8)?] == [red, green, blue]
    {
        offset += 12;
    }
    let pixels = data.get(offset..offset.checked_add(image_size)?)?;

    let channels = masks.map(|masks| masks.map(Channel::new));
    let mut rgba = Vec::with_capacity(columns * rows * 4);
    for row in 0..rows {
        let source = if height > 0 { rows - 1 - row } else { row };
        let line = &pixels[source * stride..][..columns * pixel_size];
        for pixel in line.chunks_exact(pixel_size) {
            match channels {
                None => rgba.extend_from_slice(&[pixel[2], pixel[1], pixel[0], 255]),
                Some([red, green, blue, alpha]) => {
                    let value = pixel
                        .iter()
                        .rev()
                        .fold(0u32, |value, byte| value << 8 | u32::from(*byte));
                    rgba.extend_from_slice(&[
                        red.read(value),
                        green.read(value),
                        blue.read(value),
                        alpha.read(value),
                    ]);
                }
            }
        }
    }
    // Most bitmaps without real alpha leave the byte at zero.
    if rgba.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        rgba.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
    }
    Some(Bitmap {
        width: columns as u32,
        height: rows as u32,
        rgba,
    })
}

#[derive(Clone, Copy)]
struct Channel {
    mask: u32,
    shift: u32,
    max: u32,
}

impl Channel {
    fn new(mask: u32) -> Self {
        let shift = if mask == 0 { 0 } else { mask.trailing_zeros() };
        Self {
            mask,
            shift,
            max: mask >> shift,
        }
    }

    fn read(self, value: u32) -> u8 {
        if self.max == 0 {
            return 0;
        }
        let value = u64::from((value & self.mask) >> self.shift);
        let max = u64::from(self.max);
        ((value * 255 + max / 2) / max) as u8
    }
}

fn encode_png(bitmap: &Bitmap) -> io::Result<Vec<u8>> {
    let opaque = bitmap.rgba.chunks_exact(4).all(|pixel| pixel[3] == 255);
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, bitmap.width, bitmap.height);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let writer = if opaque {
        encoder.set_color(png::ColorType::Rgb);
        let rgb: Vec<u8> = bitmap
            .rgba
            .chunks_exact(4)
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
            .collect();
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgb)?;
        writer
    } else {
        encoder.set_color(png::ColorType::Rgba);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&bitmap.rgba)?;
        writer
    };
    writer.finish()?;
    Ok(png)
}

/// Where pasted and uploaded images are saved for programs that take a path.
pub fn image_directory() -> PathBuf {
    env::temp_dir().join("cmdn-clipboard")
}

fn save_png(directory: &Path, png: &[u8]) -> io::Result<PathBuf> {
    save_image(directory, "clipboard", "png", png)
}

/// Saves an image as `<prefix>-<local time>.<extension>` without overwriting,
/// and removes images older than a day.
pub fn save_image(
    directory: &Path,
    prefix: &str,
    extension: &str,
    bytes: &[u8],
) -> io::Result<PathBuf> {
    fs::create_dir_all(directory)?;
    remove_stale_images(directory);
    let mut time: SYSTEMTIME = unsafe { mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    let stem = image_stem(prefix, &time);
    for attempt in 1..100 {
        let name = if attempt == 1 {
            format!("{stem}.{extension}")
        } else {
            format!("{stem}-{attempt}.{extension}")
        };
        let path = directory.join(name);
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                io::Write::write_all(&mut file, bytes)?;
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "Could not name the image",
    ))
}

fn image_stem(prefix: &str, time: &SYSTEMTIME) -> String {
    format!(
        "{prefix}-{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}",
        time.wYear,
        time.wMonth,
        time.wDay,
        time.wHour,
        time.wMinute,
        time.wSecond,
        time.wMilliseconds
    )
}

const IMAGE_PREFIXES: [&str; 2] = ["clipboard-", "remote-"];
pub const IMAGE_EXTENSIONS: [&str; 5] = ["png", "jpg", "gif", "webp", "heic"];

fn remove_stale_images(directory: &Path) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = IMAGE_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
            && name
                .rsplit_once('.')
                .is_some_and(|(_, extension)| IMAGE_EXTENSIONS.contains(&extension));
        if !ours {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > STALE_AFTER);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests;
