//! Reads the picture of a background image and makes it ready to be painted.

use std::{
    io::Cursor,
    path::{Path, PathBuf},
    sync::Arc,
};

use fs::Fs;
use futures::AsyncReadExt as _;
use gpui::{RenderImage, SharedString};
use http_client::{AsyncBody, HttpClient, http::header::CONTENT_TYPE};
use image::{DynamicImage, Frame, ImageDecoder as _, ImageReader, RgbaImage, imageops};
use settings::BackgroundImageFill;
use sha2::{Digest as _, Sha256};
use url::Url;
use util::ResultExt as _;

use crate::BackgroundImage;

const LARGEST_FILE: u64 = 64 * 1024 * 1024;
/// The graphics card keeps four bytes for each pixel.
const LONGEST_SIDE: u32 = 8192;
const MOST_PIXELS: u64 = 40_000_000;
/// A picture that fills the window is never drawn larger than a screen.
const LONGEST_SCALED_SIDE: u32 = 3840;
/// A small tile is repeated in the picture itself, so that a few large ones fill the window.
pub(crate) const SMALLEST_TILE: u32 = 512;

/// Where a picture comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Location {
    File(PathBuf),
    Web(Url),
}

fn sentence(text: impl Into<SharedString>) -> SharedString {
    text.into()
}

/// Where the text of a setting leads to. The error is a sentence.
///
/// `project_root` is the folder of the project whose settings have it, `None` for the settings of
/// the user. A project must not make Feather send a request, because that tells a server who opens
/// it, nor read a file before the user trusts it.
pub(crate) fn locate(
    text: &str,
    project_root: Option<&Path>,
    is_trusted: bool,
) -> Result<Location, SharedString> {
    let text = text.trim();
    let is_project = project_root.is_some();
    if is_project && !is_trusted {
        return Err(sentence(
            "This project is not trusted, so Feather does not load its picture.",
        ));
    }
    if text.contains("://") {
        let url = Url::parse(text)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https"))
            .ok_or_else(|| sentence("An address on the web starts with https:// or http://."))?;
        if is_project {
            return Err(sentence(
                "Feather loads a picture from the web only from your own settings, not from \
                 those of a project.",
            ));
        }
        return Ok(Location::Web(url));
    }
    let path = Path::new(text);
    match project_root {
        // `join` keeps a path that is absolute.
        Some(root) => Ok(Location::File(root.join(path))),
        None if path.is_absolute() => Ok(Location::File(path.to_path_buf())),
        None => Err(sentence("Enter the whole path of the picture.")),
    }
}

fn cached_file(url: &Url) -> PathBuf {
    paths::temp_dir()
        .join("background_images")
        .join(format!("{:x}", Sha256::digest(url.as_str())))
}

fn too_large() -> SharedString {
    sentence(format!(
        "The picture is larger than {} MB.",
        LARGEST_FILE / 1024 / 1024
    ))
}

async fn read_file(path: &Path, fs: &dyn Fs) -> Result<Vec<u8>, SharedString> {
    let unreadable =
        |reason: String| sentence(format!("{} cannot be read: {reason}", path.display()));
    match fs.metadata(path).await {
        Ok(Some(metadata)) if metadata.is_dir => {
            return Err(sentence(format!("{} is a folder.", path.display())));
        }
        Ok(Some(metadata)) if metadata.len > LARGEST_FILE => return Err(too_large()),
        Ok(Some(_)) => {}
        Ok(None) => {
            return Err(sentence(format!("{} does not exist.", path.display())));
        }
        Err(error) => return Err(unreadable(format!("{error:#}"))),
    }
    fs.load_bytes(path)
        .await
        .map_err(|error| unreadable(format!("{error:#}")))
}

async fn download(url: &Url, http_client: &dyn HttpClient) -> Result<Vec<u8>, SharedString> {
    let failed = |reason: String| sentence(format!("The picture cannot be loaded: {reason}"));
    let response = http_client
        .get(url.as_str(), AsyncBody::empty(), true)
        .await
        .map_err(|error| failed(format!("{error:#}")))?;
    if !response.status().is_success() {
        return Err(failed(format!(
            "the server answers with {}.",
            response.status()
        )));
    }
    let is_something_else = response
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            let value = value.trim().to_ascii_lowercase();
            !value.starts_with("image/") && !value.starts_with("application/octet-stream")
        });
    if is_something_else {
        return Err(sentence("There is no picture at this address."));
    }
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(LARGEST_FILE + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| failed(error.to_string()))?;
    if bytes.len() as u64 > LARGEST_FILE {
        return Err(too_large());
    }
    Ok(bytes)
}

async fn read_copy(cached: &Path, fs: &dyn Fs) -> Option<RgbaImage> {
    let bytes = read_file(cached, fs).await.ok()?;
    decode(&bytes).ok()
}

/// Loads and decodes a picture. One from the web is kept in the cache folder. `is_fresh` asks the
/// server again, and uses the copy when there is no answer. The error is a sentence.
pub(crate) async fn load(
    location: &Location,
    is_fresh: bool,
    fs: Arc<dyn Fs>,
    http_client: Arc<dyn HttpClient>,
) -> Result<RgbaImage, SharedString> {
    let url = match location {
        Location::File(path) => return decode(&read_file(path, fs.as_ref()).await?),
        Location::Web(url) => url,
    };
    let cached = cached_file(url);
    if !is_fresh && let Some(picture) = read_copy(&cached, fs.as_ref()).await {
        return Ok(picture);
    }
    let bytes = match download(url, http_client.as_ref()).await {
        Ok(bytes) => bytes,
        Err(problem) => return read_copy(&cached, fs.as_ref()).await.ok_or(problem),
    };
    let picture = decode(&bytes)?;
    if let Some(folder) = cached.parent() {
        fs.create_dir(folder).await.log_err();
    }
    // Without the copy it is only loaded again at the next start.
    fs.write(&cached, &bytes).await.log_err();
    Ok(picture)
}

fn reader(bytes: &[u8]) -> Result<ImageReader<Cursor<&[u8]>>, SharedString> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| not_a_picture())?;
    if reader.format().is_none() {
        return Err(not_a_picture());
    }
    Ok(reader)
}

fn not_a_picture() -> SharedString {
    sentence("This is not a picture that Feather can read.")
}

/// The first frame of the picture, turned as the camera held it.
pub(crate) fn decode(bytes: &[u8]) -> Result<RgbaImage, SharedString> {
    // Before anything is decoded: a small file can hold a picture that fills the memory.
    let (width, height) = reader(bytes)?
        .into_dimensions()
        .map_err(|_| not_a_picture())?;
    if width.max(height) > LONGEST_SIDE || u64::from(width) * u64::from(height) > MOST_PIXELS {
        return Err(sentence(format!(
            "The picture is too large: {width} × {height} pixels. A side can have {LONGEST_SIDE} \
             pixels, and the whole picture {} million.",
            MOST_PIXELS / 1_000_000
        )));
    }
    let mut decoder = reader(bytes)?.into_decoder().map_err(|_| not_a_picture())?;
    let orientation = decoder.orientation();
    let mut picture = DynamicImage::from_decoder(decoder)
        .map_err(|error| sentence(format!("The picture is damaged: {error}")))?;
    if let Ok(orientation) = orientation {
        picture.apply_orientation(orientation);
    }
    Ok(picture.into_rgba8())
}

fn resized(picture: &RgbaImage, factor: f32) -> RgbaImage {
    let length = |length: u32| ((length as f32 * factor).round() as u32).max(1);
    imageops::resize(
        picture,
        length(picture.width()),
        length(picture.height()),
        imageops::FilterType::Triangle,
    )
}

/// The picture as small as it is in a preview where everything is smaller by `factor`.
pub(crate) fn thumbnail(picture: RgbaImage, factor: f32) -> RgbaImage {
    if factor < 1.0 {
        resized(&picture, factor)
    } else {
        picture
    }
}

/// The pixels that are painted: mirrored, repeated when they are a small tile, and with the
/// opacity in them, so that painting is one copy of a texture.
pub(crate) fn prepare(
    mut picture: RgbaImage,
    image: &BackgroundImage,
    smallest_tile: u32,
) -> RenderImage {
    let longest_side = picture.width().max(picture.height());
    if image.fill == BackgroundImageFill::Scale && longest_side > LONGEST_SCALED_SIDE {
        picture = resized(&picture, LONGEST_SCALED_SIDE as f32 / longest_side as f32);
    }
    if image.mirror_horizontally {
        imageops::flip_horizontal_in_place(&mut picture);
    }
    if image.mirror_vertically {
        imageops::flip_vertical_in_place(&mut picture);
    }
    if image.fill == BackgroundImageFill::Tile {
        picture = repeated(picture, smallest_tile);
    }
    let opacity = image.opacity.min(100);
    for pixel in picture.pixels_mut() {
        // GPUI wants blue first.
        let [red, green, blue, alpha] = pixel.0;
        let alpha = (u32::from(alpha) * opacity + 50) / 100;
        pixel.0 = [blue, green, red, alpha.min(255) as u8];
    }
    RenderImage::new(vec![Frame::new(picture)])
}

fn repeated(picture: RgbaImage, smallest_tile: u32) -> RgbaImage {
    let (width, height) = picture.dimensions();
    if width == 0 || height == 0 {
        return picture;
    }
    let columns = smallest_tile.div_ceil(width).max(1);
    let rows = smallest_tile.div_ceil(height).max(1);
    if columns == 1 && rows == 1 {
        return picture;
    }
    RgbaImage::from_fn(width * columns, height * rows, |x, y| {
        *picture.get_pixel(x % width, y % height)
    })
}
