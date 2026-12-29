//! Pictures: those of people, and the server's own. Each is asked for once, kept on disk by its
//! hash, and shown as a rounded square that's made for the size it shows at.

use anyhow::{Context, Result, anyhow, bail};
use image::{
    DynamicImage, ImageDecoder, ImageReader, Limits, RgbImage, RgbaImage,
    codecs::{jpeg::JpegEncoder, webp::WebPEncoder},
    imageops::FilterType,
    metadata::Orientation,
};
use koeyo_common::proto::{MAX_PICTURE, PictureId, check_picture};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Cursor,
    mem,
    path::PathBuf,
};
use tracing::warn;

/// How many pixels wide and high pictures are made: enough for the largest that shows, on a
/// screen with twice as many pixels.
pub const SIDE: u32 = 256;

/// The largest file that's taken for a picture to choose.
#[cfg(not(target_arch = "wasm32"))]
const MOST_CHOSEN: u64 = 64 << 20;

/// How many are kept as they're decoded, which takes far more memory than as they show.
const RECENT: usize = 8;

/// What shows through where a picture that's put into a JPEG is see-through: the window.
const BACKGROUND: [u8; 3] = [0x1b, 0x1d, 0x25];

/// How a picture shows: how large it is, and how round its corners are, in logical pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub size: f32,
    pub corner: f32,
}

/// In the voice channels.
pub const MEMBER: Shape = Shape {
    size: 24.0,
    corner: 12.0,
};

/// Beside messages.
pub const AUTHOR: Shape = Shape {
    size: 38.0,
    corner: 19.0,
};

/// Above answers: whose message it answers.
pub const SMALL: Shape = Shape {
    size: 16.0,
    corner: 8.0,
};

/// On what the bot answers with.
pub const CARD: Shape = Shape {
    size: 24.0,
    corner: 5.0,
};

/// The user's own, beside their name.
pub const BADGE: Shape = Shape {
    size: 30.0,
    corner: 15.0,
};

/// The server's, at the top.
pub const ICON: Shape = Shape {
    size: 30.0,
    corner: 10.0,
};

/// In the list of who's on the server.
pub const CROWD: Shape = Shape {
    size: 32.0,
    corner: 16.0,
};

/// Where someone's volume and more are.
pub const PERSON: Shape = Shape {
    size: 40.0,
    corner: 20.0,
};

/// Album covers and such, which show with corners of their own.
pub const COVER: Shape = Shape {
    size: 84.0,
    corner: 0.0,
};

/// The user's own, where it's chosen.
pub const LARGE: Shape = Shape {
    size: 56.0,
    corner: 16.0,
};

pub struct Pictures {
    /// Where they're kept, if they are.
    folder: Option<PathBuf>,
    /// Those that can't be shown, or aren't there.
    broken: HashSet<PictureId>,
    /// Those that couldn't be kept on disk.
    unkept: HashMap<PictureId, Vec<u8>>,
    /// Some as they're decoded, the last one last: most show at more than one size.
    recent: Vec<(PictureId, RgbaImage)>,
    /// Those to ask the server for, and those that it was asked for.
    wanted: Vec<PictureId>,
    asked: HashSet<PictureId>,
    /// As they show, by pixels wide and corner.
    shown: HashMap<(PictureId, u32, u32), Image>,
    /// Physical pixels to each logical one.
    scale: f32,
}

impl Pictures {
    pub fn new(folder: Option<PathBuf>) -> Self {
        Self {
            folder,
            broken: HashSet::new(),
            unkept: HashMap::new(),
            recent: Vec::new(),
            wanted: Vec::new(),
            asked: HashSet::new(),
            shown: HashMap::new(),
            scale: 1.0,
        }
    }

    /// A picture as it shows, if there is one and it's here. If it isn't, it's asked for, and
    /// what shows meanwhile is an empty image.
    pub fn image(&mut self, id: Option<PictureId>, shape: Shape) -> Image {
        let Some(id) = id else {
            return Image::default();
        };
        let px = (shape.size * self.scale).round().max(1.0) as u32;
        let corner = (shape.corner * self.scale).round() as u32;
        if let Some(image) = self.shown.get(&(id, px, corner)) {
            return image.clone();
        }
        let Some(picture) = self.picture(id) else {
            return Image::default();
        };
        let image = Image::from_rgba8(shaped(picture, px, corner));
        self.shown.insert((id, px, corner), image.clone());
        image
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// The window shows this many physical pixels to each logical one now.
    pub fn set_scale(&mut self, scale: f32) {
        if self.scale != scale {
            self.scale = scale;
            self.shown.clear();
        }
    }

    fn picture(&mut self, id: PictureId) -> Option<&RgbaImage> {
        if self.broken.contains(&id) {
            return None;
        }
        if let Some(at) = self.recent.iter().position(|(recent, _)| *recent == id) {
            let picture = self.recent.remove(at);
            self.recent.push(picture);
        } else {
            let Some(content) = self.unkept.get(&id).cloned().or_else(|| self.read(id)) else {
                if self.asked.insert(id) {
                    self.wanted.push(id);
                }
                return None;
            };
            self.decode(id, &content);
        }
        self.recent
            .last()
            .filter(|(recent, _)| *recent == id)
            .map(|(_, picture)| picture)
    }

    /// Whether it can be shown.
    fn decode(&mut self, id: PictureId, content: &[u8]) -> bool {
        match decode(content) {
            Ok(picture) => {
                if self.recent.len() >= RECENT {
                    self.recent.remove(0);
                }
                self.recent.push((id, picture));
                true
            }
            Err(e) => {
                warn!("a picture can't be shown: {e:#}");
                self.broken.insert(id);
                false
            }
        }
    }

    /// The picture as it was kept, unless it's gone or broken.
    fn read(&self, id: PictureId) -> Option<Vec<u8>> {
        let content = fs::read(self.folder.as_ref()?.join(id.to_string())).ok()?;
        (PictureId::of(&content) == id).then_some(content)
    }

    /// What to ask the server for.
    pub fn wanted(&mut self) -> Vec<PictureId> {
        mem::take(&mut self.wanted)
    }

    /// The server sent a picture, or said that there's no such one. Whether it's one to show.
    pub fn arrived(&mut self, id: PictureId, content: Option<Vec<u8>>) -> bool {
        let Some(content) = content.filter(|content| PictureId::of(content) == id) else {
            self.broken.insert(id);
            return false;
        };
        let mut kept = false;
        if let Some(folder) = &self.folder {
            // Written whole, or not at all, for another of these to read meanwhile.
            let (path, part) = (
                folder.join(id.to_string()),
                folder.join(format!("{id}.part")),
            );
            let written = fs::create_dir_all(folder)
                .and_then(|()| fs::write(&part, &content))
                .and_then(|()| fs::rename(&part, &path));
            kept = written.is_ok();
            if let Err(e) = written {
                warn!("can't keep a picture in {}: {e}", folder.display());
            }
        }
        self.broken.remove(&id);
        let shown = self.decode(id, &content);
        if shown && !kept {
            self.unkept.insert(id, content);
        }
        shown
    }

    /// Another server may have what this one didn't.
    pub fn start_over(&mut self) {
        self.broken.clear();
        self.asked.clear();
        self.wanted.clear();
    }
}

/// Someone else's picture. It's what a client would send, or the server's, but who knows.
fn decode(content: &[u8]) -> Result<RgbaImage> {
    check_picture(content).map_err(|why| anyhow!("{why}"))?;
    let mut reader = ImageReader::new(Cursor::new(content)).with_guessed_format()?;
    let mut limits = Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(4096), Some(4096));
    limits.max_alloc = Some(128 << 20);
    reader.limits(limits);
    Ok(square(reader.decode()?).to_rgba8())
}

/// The middle of a picture, as a square at most [`SIDE`] pixels wide.
fn square(picture: DynamicImage) -> DynamicImage {
    let (width, height) = (picture.width(), picture.height());
    let side = width.min(height);
    let middle = picture.crop_imm((width - side) / 2, (height - side) / 2, side, side);
    match side > SIDE {
        true => middle.resize_exact(SIDE, SIDE, FilterType::Lanczos3),
        false => middle,
    }
}

/// A picture as it shows: `px` wide, with corners as round as `corner` pixels.
fn shaped(picture: &RgbaImage, px: u32, corner: u32) -> SharedPixelBuffer<Rgba8Pixel> {
    let scaled = image::imageops::resize(picture, px, px, FilterType::Lanczos3);
    let mut shaped = SharedPixelBuffer::<Rgba8Pixel>::new(px, px);
    // (Rounded, a circle's corner may be more than half of an odd size.)
    let (size, corner) = (px as f32, (corner as f32).min(px as f32 / 2.0));
    for (out, (x, y, pixel)) in shaped
        .make_mut_slice()
        .iter_mut()
        .zip(scaled.enumerate_pixels())
    {
        let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);
        // How far it is outside the circle of its corner, if it's in one.
        let dx = x - x.clamp(corner, size - corner);
        let dy = y - y.clamp(corner, size - corner);
        let covered = (corner - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
        let covered = if corner > 0.0 { covered } else { 1.0 };
        let [r, g, b, a] = pixel.0;
        let a = (f32::from(a) * covered).round() as u8;
        *out = Rgba8Pixel { r, g, b, a };
    }
    shaped
}

/// The user's picture, as it's sent, from the file that they chose.
#[cfg(not(target_arch = "wasm32"))]
pub fn prepare(path: &std::path::Path) -> Result<Vec<u8>> {
    let size = fs::metadata(path)?.len();
    if size > MOST_CHOSEN {
        bail!("That file is too large to be a picture.");
    }
    from_file(&fs::read(path)?)
}

/// The same, from what the file holds.
pub fn from_file(content: &[u8]) -> Result<Vec<u8>> {
    let mut reader = ImageReader::new(Cursor::new(content)).with_guessed_format()?;
    let mut limits = Limits::default();
    (limits.max_image_width, limits.max_image_height) = (Some(20_000), Some(20_000));
    limits.max_alloc = Some(1 << 30);
    reader.limits(limits);
    let unknown = "That isn't a picture that koeyo can read: JPEG, PNG, WebP or GIF.";
    let mut decoder = reader.into_decoder().context(unknown)?;
    // Phones turn pictures by saying so.
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut picture = DynamicImage::from_decoder(decoder).context(unknown)?;
    picture.apply_orientation(orientation);
    encode(&square(picture).to_rgba8())
}

/// As small a file as it takes. What's see-through stays so, if that's small enough.
fn encode(picture: &RgbaImage) -> Result<Vec<u8>> {
    if picture.pixels().any(|pixel| pixel.0[3] < 255) {
        let mut out = Vec::new();
        let rgba = DynamicImage::ImageRgba8(picture.clone());
        rgba.write_with_encoder(WebPEncoder::new_lossless(&mut out))?;
        if out.len() <= MAX_PICTURE {
            return Ok(out);
        }
    }
    let rgb = RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let [r, g, b, a] = picture.get_pixel(x, y).0;
        let a = f32::from(a) / 255.0;
        let over =
            |c: u8, under: u8| (f32::from(c) * a + f32::from(under) * (1.0 - a)).round() as u8;
        image::Rgb([
            over(r, BACKGROUND[0]),
            over(g, BACKGROUND[1]),
            over(b, BACKGROUND[2]),
        ])
    });
    let rgb = DynamicImage::ImageRgb8(rgb);
    for quality in [90, 80, 70, 55, 40] {
        let mut out = Vec::new();
        rgb.write_with_encoder(JpegEncoder::new_with_quality(&mut out, quality))?;
        if out.len() <= MAX_PICTURE {
            return Ok(out);
        }
    }
    bail!("That picture can't be made small enough.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageFormat, Rgba};

    /// Red on the left, green in the middle and blue on the right, as a PNG.
    fn stripes(width: u32, height: u32, alpha: u8) -> Vec<u8> {
        let picture = RgbaImage::from_fn(width, height, |x, _| match x * 3 / width {
            0 => Rgba([255, 0, 0, alpha]),
            1 => Rgba([0, 255, 0, alpha]),
            _ => Rgba([0, 0, 255, alpha]),
        });
        let mut png = Vec::new();
        let picture = DynamicImage::ImageRgba8(picture);
        picture
            .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        png
    }

    #[test]
    fn chosen_pictures_become_small_squares_of_their_middle() {
        let prepared = from_file(&stripes(1800, 600, 255)).unwrap();
        assert!(prepared.starts_with(b"\xff\xd8\xff"), "a JPEG");
        assert!(prepared.len() <= MAX_PICTURE);
        let picture = decode(&prepared).unwrap();
        assert_eq!(picture.dimensions(), (SIDE, SIDE));
        // Only the green middle is left.
        for x in [10, SIDE / 2, SIDE - 10] {
            let [r, g, b, _] = picture.get_pixel(x, SIDE / 2).0;
            assert!(r < 30 && g > 220 && b < 30, "{x}: {r} {g} {b}");
        }

        // What's see-through stays so, and small ones stay small.
        let prepared = from_file(&stripes(90, 120, 128)).unwrap();
        assert!(prepared.starts_with(b"RIFF"), "a WebP");
        let picture = decode(&prepared).unwrap();
        assert_eq!(picture.dimensions(), (90, 90));
        assert_eq!(picture.get_pixel(45, 45).0, [0, 255, 0, 128]);

        let nonsense = from_file(b"<svg></svg>").unwrap_err();
        assert!(nonsense.to_string().starts_with("That isn't a picture"));
    }

    #[test]
    fn pictures_show_with_round_corners() {
        let picture = RgbaImage::from_pixel(SIDE, SIDE, Rgba([10, 20, 30, 255]));
        let shown = shaped(&picture, 48, 16);
        assert_eq!((shown.width(), shown.height()), (48, 48));
        let at = |x: usize, y: usize| shown.as_slice()[y * 48 + x];
        assert_eq!(at(0, 0).a, 0, "the corner is cut off");
        assert_eq!(at(47, 47).a, 0);
        assert_eq!(at(24, 0).a, 255, "the edges aren't");
        assert_eq!(
            at(24, 24),
            Rgba8Pixel {
                r: 10,
                g: 20,
                b: 30,
                a: 255
            }
        );
        // Somewhere between, the curve is smooth.
        let curve = (0..16).map(|x| at(x, 4).a).collect::<Vec<_>>();
        assert!(curve.iter().any(|a| *a > 0 && *a < 255), "{curve:?}");
    }

    #[test]
    fn pictures_are_asked_for_once_and_kept() {
        let folder = std::env::temp_dir().join(format!("koeyo-pictures-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        let content = from_file(&stripes(300, 300, 255)).unwrap();
        let id = PictureId::of(&content);
        let mut pictures = Pictures::new(Some(folder.clone()));
        pictures.set_scale(1.5);
        assert_eq!(pictures.image(Some(id), MEMBER).size().width, 0);
        assert_eq!(pictures.image(Some(id), AUTHOR).size().width, 0);
        assert_eq!(pictures.wanted(), [id]);
        assert_eq!(pictures.wanted(), []);
        assert!(!pictures.arrived(id, Some(b"not it".to_vec())));
        assert!(pictures.arrived(id, Some(content.clone())));
        assert!(pictures.unkept.is_empty());
        assert_eq!(pictures.image(Some(id), MEMBER).size().width, 36);
        assert_eq!(pictures.image(Some(id), AUTHOR).size().width, 57);

        // Next time, it's there from the start.
        let mut again = Pictures::new(Some(folder.clone()));
        assert_eq!(again.image(Some(id), BADGE).size().width, 30);
        assert_eq!(again.wanted(), []);
        let _ = fs::remove_dir_all(&folder);

        // Without a folder too, also once others were decoded since.
        let mut pictures = Pictures::new(None);
        let many: Vec<_> = (0..RECENT as u32 + 2)
            .map(|i| from_file(&stripes(30 + i, 30, 255)).unwrap())
            .collect();
        for content in &many {
            assert!(pictures.arrived(PictureId::of(content), Some(content.clone())));
        }
        assert_eq!(pictures.recent.len(), RECENT);
        for content in &many {
            assert_eq!(
                pictures
                    .image(Some(PictureId::of(content)), BADGE)
                    .size()
                    .width,
                30
            );
        }
        assert_eq!(
            (pictures.recent.len(), pictures.wanted().len()),
            (RECENT, 0)
        );
    }
}
