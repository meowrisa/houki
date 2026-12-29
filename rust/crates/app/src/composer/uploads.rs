//! Staging attachments. File checks and
//! image encoding are run off the UI thread by the caller.

use aaacord_state::{
    Room,
    workspace::{UPLOAD_LIMIT, UPLOAD_MAX_FILE, Upload, UploadSource},
};
use gpui::{Image, ImageFormat};
use std::path::{Path, PathBuf};

pub const REFUSED: &str = "Choose up to 10 nonempty files, 20 MiB each and 24 MiB total.";
pub const BAD_CLIPBOARD: &str =
    "Could not attach clipboard image. Choose a smaller image or use Attach.";
pub const UNAVAILABLE: &str = "Attachments are unavailable here.";
/// The largest pasted picture that is re-encoded.
const MAX_PIXELS: u64 = 32_000_000;

/// Whether files may be added to the room now, whatever their number.
pub fn accepts(room: &Room) -> bool {
    room.channel.access.send
        && room.channel.access.attach
        && room.edit.is_none()
        && !room.memo_staged()
        && room.sticker.is_none()
}

/// Whether the attach button is enabled.
pub fn can_attach(room: &Room) -> bool {
    accepts(room) && room.uploads.len() < UPLOAD_LIMIT
}

/// Reads size and modification time. Blocks.
pub fn check_file(path: &Path) -> Option<Upload> {
    let meta = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let size = meta.len();
    if size == 0 || size > UPLOAD_MAX_FILE {
        return None;
    }
    let full = std::path::absolute(path).ok()?;
    let name = full.file_name()?.to_string_lossy().into_owned();
    Some(Upload {
        name: name.into(),
        description: "".into(),
        spoiler: false,
        size,
        source: UploadSource::File {
            path: full,
            modified: meta.modified().ok(),
        },
    })
}

/// Checks every picked file; one bad file refuses the whole pick, as C# does.
pub fn check_files(paths: Vec<PathBuf>) -> Option<Vec<Upload>> {
    paths
        .iter()
        .take(UPLOAD_LIMIT + 1)
        .map(|path| check_file(path))
        .collect()
}

fn image_format(format: ImageFormat) -> Option<image::ImageFormat> {
    Some(match format {
        ImageFormat::Png => image::ImageFormat::Png,
        ImageFormat::Jpeg => image::ImageFormat::Jpeg,
        ImageFormat::Webp => image::ImageFormat::WebP,
        ImageFormat::Gif => image::ImageFormat::Gif,
        ImageFormat::Bmp => image::ImageFormat::Bmp,
        _ => return None,
    })
}

/// A pasted picture as `clipboard.png`. Decodes and encodes, so it blocks.
pub fn from_clipboard(picture: &Image) -> Option<Upload> {
    let format = image_format(picture.format)?;
    let reader = image::ImageReader::with_format(std::io::Cursor::new(&picture.bytes), format);
    let (width, height) = reader.into_dimensions().ok()?;
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let png = if format == image::ImageFormat::Png {
        picture.bytes.clone()
    } else {
        let decoded = image::load_from_memory_with_format(&picture.bytes, format).ok()?;
        let mut out = Vec::new();
        decoded
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .ok()?;
        out
    };
    let size = png.len() as u64;
    if size == 0 || size > UPLOAD_MAX_FILE {
        return None;
    }
    Some(Upload {
        name: "clipboard.png".into(),
        description: "".into(),
        spoiler: false,
        size,
        source: UploadSource::Clipboard(png.into()),
    })
}

/// Adds checked files to the room, within the per-message limits.
pub fn stage(room: &mut Room, mut files: Vec<Upload>, anonymise: bool) -> Result<(), &'static str> {
    if !accepts(room) {
        return Err(UNAVAILABLE);
    }
    let mut all = room.uploads.clone();
    all.extend(files.iter().cloned());
    Upload::validate(&all).map_err(|_| REFUSED)?;
    if anonymise {
        for (next, file) in
            (room.uploads.len() + 1..).zip(files.iter_mut().filter(|f| !f.is_memo()))
        {
            let extension = Path::new(&*file.name)
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            file.name = format!("unnamed-{next}{extension}").into();
        }
    }
    room.uploads.extend(files);
    room.send_nonce = None;
    Ok(())
}

/// The chip text: `name   ·   N KiB`.
pub fn chip_label(upload: &Upload) -> String {
    format!(
        "{}   ·   {} KiB",
        upload.file_name(),
        (upload.size / 1024).max(1)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_types::{Channel, RoomKind};

    fn file(name: &str, size: u64) -> Upload {
        Upload {
            name: name.into(),
            description: "".into(),
            spoiler: false,
            size,
            source: UploadSource::Clipboard(vec![0].into()),
        }
    }

    fn room() -> Room {
        Room::new(Channel::new("r", "r", RoomKind::Text))
    }

    /// A directory under the build's target folder, removed afterwards.
    pub(crate) struct Scratch(pub PathBuf);

    impl Scratch {
        pub(crate) fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("aaacord-composer-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn limits_match_the_reference() {
        let mib = 1024 * 1024;
        let mut r = room();
        assert_eq!(stage(&mut r, vec![file("a", 12 * mib); 2], false), Ok(()));
        assert_eq!(stage(&mut r, vec![file("b", 1)], false), Err(REFUSED));
        let mut r = room();
        assert_eq!(stage(&mut r, vec![file("a", 1); 11], false), Err(REFUSED));
        assert_eq!(stage(&mut r, vec![file("a", 1); 10], false), Ok(()));
        assert!(!can_attach(&r) && accepts(&r));
        assert_eq!(stage(&mut r, vec![file("a", 1)], false), Err(REFUSED));
        assert_eq!(r.uploads.len(), 10);
    }

    #[test]
    fn rooms_that_cannot_take_files_say_so() {
        for change in [
            |r: &mut Room| r.channel.access.attach = false,
            |r: &mut Room| r.channel.access.send = false,
            |r: &mut Room| {
                r.edit =
                    Some(aaacord_types::Post::new("1", "a", "a", "t", chrono::Utc::now()).into());
            },
        ] {
            let mut r = room();
            change(&mut r);
            assert_eq!(stage(&mut r, vec![file("a", 1)], false), Err(UNAVAILABLE));
        }
    }

    #[test]
    fn anonymised_names_keep_only_the_extension() {
        let mut r = room();
        stage(&mut r, vec![file("holiday.JPG", 2048)], true).unwrap();
        stage(&mut r, vec![file("notes", 5)], true).unwrap();
        let names: Vec<_> = r.uploads.iter().map(|u| u.name.to_string()).collect();
        assert_eq!(names, ["unnamed-1.JPG", "unnamed-2"]);
        r.uploads[0].spoiler = true;
        assert_eq!(
            chip_label(&r.uploads[0]),
            "SPOILER_unnamed-1.JPG   ·   2 KiB"
        );
        assert_eq!(chip_label(&r.uploads[1]), "unnamed-2   ·   1 KiB");
    }

    #[test]
    fn files_are_checked_for_size() {
        let dir = Scratch::new("check");
        let ok = dir.0.join("ok.txt");
        std::fs::write(&ok, b"hello").unwrap();
        let empty = dir.0.join("empty.txt");
        std::fs::write(&empty, b"").unwrap();
        let big = dir.0.join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(UPLOAD_MAX_FILE + 1)
            .unwrap();
        let checked = check_file(&ok).unwrap();
        assert_eq!((checked.size, &*checked.name), (5, "ok.txt"));
        assert!(matches!(
            checked.source,
            UploadSource::File {
                modified: Some(_),
                ..
            }
        ));
        assert!(check_file(&empty).is_none());
        assert!(check_file(&big).is_none());
        assert!(check_file(&dir.0).is_none());
        assert!(check_files(vec![ok, empty]).is_none());
    }

    #[test]
    fn pasted_pictures_become_png() {
        let mut bytes = Vec::new();
        image::RgbImage::from_pixel(3, 2, image::Rgb([1, 2, 3]))
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Bmp,
            )
            .unwrap();
        let upload = from_clipboard(&Image::from_bytes(ImageFormat::Bmp, bytes)).unwrap();
        assert_eq!(&*upload.name, "clipboard.png");
        let UploadSource::Clipboard(png) = upload.source else {
            panic!("not a clipboard upload");
        };
        assert!(png.starts_with(b"\x89PNG"));
        assert!(from_clipboard(&Image::from_bytes(ImageFormat::Png, vec![1, 2, 3])).is_none());
    }
}
