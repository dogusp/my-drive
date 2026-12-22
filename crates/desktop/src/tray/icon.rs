//! The tray icon as pixels, for trays that do not find our icons in the icon theme.
//!
//! The same shapes as the symbolic icons in `icons/`, which the packages install and trays
//! prefer, because the desktop colours those to match its panel. Pixels cannot follow the panel,
//! so they are a middle grey that stands out on light and dark ones alike.

use super::TrayIcon;

/// Width, height, and the pixels as ARGB in network byte order, row by row.
pub(super) type Pixmap = (i32, i32, Vec<u8>);

/// The sizes drawn: panels of 16 to 48 pixels, at their usual scales.
const SIZES: [u8; 5] = [16, 22, 24, 32, 48];
/// #808080: at least 3.9:1 on white and 5:1 on black.
const GREY: u8 = 0x80;
/// Each pixel is looked at in this many places across and down.
const SAMPLES: u8 = 4;

/// The circles of the cloud's outline (x, y, radius), on a grid of 16 by 16.
const CIRCLES: [(f32, f32, f32); 3] = [(4.5, 9.5, 3.0), (8.0, 6.5, 4.0), (11.5, 9.5, 3.0)];
/// Half the width of the outline.
const HALF_LINE: f32 = 0.5;

/// The icon in every size.
pub(super) fn pixmaps(icon: TrayIcon) -> Vec<Pixmap> {
    SIZES.iter().map(|&size| draw(icon, size)).collect()
}

fn draw(icon: TrayIcon, size: u8) -> Pixmap {
    let mut pixels = Vec::with_capacity(usize::from(size) * usize::from(size) * 4);
    let step = 16.0 / f32::from(size);
    let place = |pixel: u8, sample: u8| {
        (f32::from(pixel) + (f32::from(sample) + 0.5) / f32::from(SAMPLES)) * step
    };
    for row in 0..size {
        for column in 0..size {
            let mut covered = 0_u16;
            for down in 0..SAMPLES {
                for across in 0..SAMPLES {
                    let (x, y) = (place(column, across), place(row, down));
                    covered += u16::from(on_outline(x, y) || on_mark(icon, x, y));
                }
            }
            let all = u16::from(SAMPLES) * u16::from(SAMPLES);
            let opacity = u8::try_from(covered * 255 / all).unwrap_or(u8::MAX);
            pixels.extend([opacity, GREY, GREY, GREY]);
        }
    }
    (i32::from(size), i32::from(size), pixels)
}

/// Whether the point is on the cloud's outline: at most half a line from the edge of the circles
/// and the box that joins them.
fn on_outline(x: f32, y: f32) -> bool {
    let circles = CIRCLES
        .iter()
        .map(|&(cx, cy, radius)| (x - cx).hypot(y - cy) - radius);
    let (left, right, top, bottom) = (4.5, 11.5, 8.0, 12.5);
    let across = (left - x).max(x - right);
    let down = (top - y).max(y - bottom);
    let joined = across.max(0.0).hypot(down.max(0.0)) + across.max(down).min(0.0);
    circles.fold(joined, f32::min).abs() <= HALF_LINE
}

/// Whether the point is on the mark inside the cloud.
fn on_mark(icon: TrayIcon, x: f32, y: f32) -> bool {
    let within = |left: f32, top: f32, right: f32, bottom: f32| {
        (left..right).contains(&x) && (top..bottom).contains(&y)
    };
    match icon {
        TrayIcon::Idle => false,
        TrayIcon::Syncing => {
            let head = (5.0..8.0).contains(&y) && (x - 8.0).abs() <= y - 5.0;
            head || within(7.0, 8.0, 9.0, 11.0)
        }
        TrayIcon::Paused => within(5.0, 6.0, 7.0, 10.0) || within(9.0, 6.0, 11.0, 10.0),
        TrayIcon::Attention => within(7.0, 5.0, 9.0, 8.0) || within(7.0, 9.0, 9.0, 11.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [TrayIcon; 4] = [
        TrayIcon::Idle,
        TrayIcon::Syncing,
        TrayIcon::Paused,
        TrayIcon::Attention,
    ];

    /// The opacity of each pixel of the smallest size, as rows of `.`, `+` and `#`.
    fn rows(icon: TrayIcon) -> Vec<String> {
        let (width, _, pixels) = draw(icon, 16);
        pixels
            .chunks(usize::try_from(width).unwrap() * 4)
            .map(|row| {
                row.chunks(4)
                    .map(|pixel| match pixel[0] {
                        0..=63 => '.',
                        64..=191 => '+',
                        _ => '#',
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn every_size_is_whole_and_leaves_the_corners_empty() {
        for icon in ALL {
            for (width, height, pixels) in pixmaps(icon) {
                let side = usize::try_from(width).unwrap();
                assert_eq!(width, height);
                assert_eq!(pixels.len(), side * side * 4);
                assert_eq!(pixels[0], 0);
                assert_eq!(pixels[pixels.len() - 4], 0);
            }
        }
    }

    #[test]
    fn the_marks_differ() {
        let drawn: Vec<_> = ALL.iter().map(|&icon| rows(icon)).collect();
        for (index, one) in drawn.iter().enumerate() {
            for other in &drawn[index + 1..] {
                assert_ne!(one, other);
            }
        }
    }

    #[test]
    fn the_pause_mark_is_two_bars_in_a_closed_cloud() {
        let rows = rows(TrayIcon::Paused);
        assert_eq!(&rows[7][4..12], ".##..##.");
        // The line along the bottom, and nothing under it.
        assert_eq!(&rows[12][5..11], "######");
        assert_eq!(rows[14], ".".repeat(16));
    }
}
