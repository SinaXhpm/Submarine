use crate::{Rect, VncError};
use tokio::io::{AsyncRead, AsyncReadExt};

// (Submarine) As many as 4096×4096, the largest canvas an iPhone draws: a 5K
// screen (5120×2880), or two 4K ones side by side. Upstream stops at one 4K.
pub(crate) const MAX_PIXELS: usize = 4096 * 4096;
pub(crate) const MAX_DIMENSION: u16 = 8192;
pub(crate) const MAX_COMPRESSED: usize = 64 * 1024 * 1024;
pub(crate) const MAX_TEXT: usize = 1024 * 1024;
pub(crate) const MAX_NAME: usize = 4096;

pub(crate) fn dimensions(width: u16, height: u16) -> Result<(), VncError> {
    if width == 0
        || height == 0
        || width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || usize::from(width) * usize::from(height) > MAX_PIXELS
    {
        return Err(VncError::InvalidImageData);
    }
    Ok(())
}

/// (Submarine) The size of the whole screen, as the server gives it: one that
/// is too large is an error of its own, that says so.
pub(crate) fn screen(width: u16, height: u16) -> Result<(), VncError> {
    if width == 0 || height == 0 {
        return Err(VncError::InvalidImageData);
    }
    dimensions(width, height).map_err(|_| VncError::ScreenTooLarge(width, height))
}

pub(crate) fn rectangle(rect: &Rect, screen: (u16, u16)) -> Result<(), VncError> {
    dimensions(rect.width, rect.height)?;
    if u32::from(rect.x) + u32::from(rect.width) > u32::from(screen.0)
        || u32::from(rect.y) + u32::from(rect.height) > u32::from(screen.1)
    {
        return Err(VncError::InvalidImageData);
    }
    Ok(())
}

pub(crate) async fn string<S: AsyncRead + Unpin>(
    reader: &mut S,
    limit: usize,
) -> Result<String, VncError> {
    let length = reader.read_u32().await? as usize;
    if length > limit {
        return Err(VncError::General("VNC string exceeds size limit".into()));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
