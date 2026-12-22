//! The window's icons: Lucide's (ISC licence, `resources/icons/LICENSE`), bundled as their
//! original SVG files and turned here into one SVG path string each, which the `Icon` control
//! strokes with a `Theme` colour (DESIGN §2: 2 px stroke, tinted from `Theme`).
//!
//! Lucide icons are outlines on a 24×24 grid made of a few element kinds; each becomes path
//! commands with the same geometry, so the whole icon is one stroked path. An element this
//! module does not know is an error, which the tests turn into a failure the moment such an
//! icon is added.

use std::{collections::HashMap, fmt::Write as _, sync::OnceLock};

/// The size of Lucide's grid; every icon's `viewBox` is `0 0 24 24`.
pub const GRID: f64 = 24.0;

/// Every bundled icon, by name.
pub const ICONS: &[(&str, &str)] = &[
    (
        "chevron-right",
        include_str!("../resources/icons/chevron-right.svg"),
    ),
    (
        "circle-exclamation-point",
        include_str!("../resources/icons/circle-exclamation-point.svg"),
    ),
    ("clock", include_str!("../resources/icons/clock.svg")),
    ("cloud", include_str!("../resources/icons/cloud.svg")),
    (
        "cloud-check",
        include_str!("../resources/icons/cloud-check.svg"),
    ),
    (
        "cloud-exclamation-point",
        include_str!("../resources/icons/cloud-exclamation-point.svg"),
    ),
    (
        "cloud-off",
        include_str!("../resources/icons/cloud-off.svg"),
    ),
    ("copy", include_str!("../resources/icons/copy.svg")),
    (
        "key-round",
        include_str!("../resources/icons/key-round.svg"),
    ),
    ("log-in", include_str!("../resources/icons/log-in.svg")),
    ("plus", include_str!("../resources/icons/plus.svg")),
    ("settings", include_str!("../resources/icons/settings.svg")),
    (
        "shield-exclamation-point",
        include_str!("../resources/icons/shield-exclamation-point.svg"),
    ),
    (
        "triangle-exclamation-point",
        include_str!("../resources/icons/triangle-exclamation-point.svg"),
    ),
    ("unplug", include_str!("../resources/icons/unplug.svg")),
];

/// Why an SVG file could not be turned into path data.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum IconError {
    /// The file has no `<svg>` element with a `viewBox` of `0 0 24 24`.
    #[error("the icon is not on Lucide's 24×24 grid")]
    Grid,
    /// An element this module cannot turn into a path.
    #[error("unsupported SVG element <{0}>")]
    Unsupported(String),
    /// An element lacks an attribute its shape needs.
    #[error("<{element}> has no `{attribute}`")]
    Missing {
        /// The element.
        element: String,
        /// The attribute.
        attribute: String,
    },
    /// An attribute that must be a number is not one.
    #[error("<{element}> has a `{attribute}` that is not a number")]
    NotANumber {
        /// The element.
        element: String,
        /// The attribute.
        attribute: String,
    },
    /// A tag is not closed.
    #[error("the SVG text ends inside a tag")]
    Unterminated,
}

/// The path data of the bundled icon `name`, or `None` when there is no such icon.
///
/// Converted once, on first use. A bundled icon that does not convert is reported here as
/// missing; the tests make sure none does.
#[must_use]
pub fn path_data(name: &str) -> Option<&'static str> {
    static PATHS: OnceLock<HashMap<&'static str, String>> = OnceLock::new();
    PATHS
        .get_or_init(|| {
            ICONS
                .iter()
                .filter_map(|(name, svg)| Some((*name, svg_to_path_data(svg).ok()?)))
                .collect()
        })
        .get(name)
        .map(String::as_str)
}

/// One SVG path string with the outline of every shape in `svg`.
///
/// # Errors
///
/// [`IconError`] when the file is not a 24×24 icon made of `path`, `circle`, `ellipse`,
/// `line`, `polyline`, `polygon` and `rect` elements with the attributes they need.
pub fn svg_to_path_data(svg: &str) -> Result<String, IconError> {
    let mut data = String::new();
    let mut on_grid = false;
    let mut rest = svg;
    while let Some(start) = rest.find('<') {
        rest = &rest[start + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            let end = comment.find("-->").ok_or(IconError::Unterminated)?;
            rest = &comment[end + 3..];
            continue;
        }
        let end = rest.find('>').ok_or(IconError::Unterminated)?;
        let tag = rest[..end].trim_end_matches('/').trim();
        rest = &rest[end + 1..];
        if tag.starts_with('/') || tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        let name_end = tag
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(tag.len());
        let (name, attributes) = tag.split_at(name_end);
        let element = Element {
            name,
            attributes: parse_attributes(attributes),
        };
        if name == "svg" {
            on_grid = element
                .text("viewBox")
                .is_some_and(|view_box| view_box.split_whitespace().eq(["0", "0", "24", "24"]));
            continue;
        }
        if !data.is_empty() {
            data.push(' ');
        }
        element.write_path(&mut data)?;
    }
    if on_grid {
        Ok(data)
    } else {
        Err(IconError::Grid)
    }
}

struct Element<'a> {
    name: &'a str,
    attributes: Vec<(&'a str, &'a str)>,
}

impl Element<'_> {
    fn text(&self, attribute: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(name, _)| *name == attribute)
            .map(|(_, value)| *value)
    }

    fn required(&self, attribute: &str) -> Result<&str, IconError> {
        self.text(attribute).ok_or_else(|| IconError::Missing {
            element: self.name.to_owned(),
            attribute: attribute.to_owned(),
        })
    }

    fn number(&self, attribute: &str) -> Result<f64, IconError> {
        self.required(attribute)?
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite())
            .ok_or_else(|| IconError::NotANumber {
                element: self.name.to_owned(),
                attribute: attribute.to_owned(),
            })
    }

    fn number_or(&self, attribute: &str, default: f64) -> Result<f64, IconError> {
        if self.text(attribute).is_some() {
            self.number(attribute)
        } else {
            Ok(default)
        }
    }

    fn points(&self) -> Result<Vec<f64>, IconError> {
        self.required("points")?
            .split(|c: char| c == ',' || c.is_ascii_whitespace())
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.parse::<f64>()
                    .ok()
                    .filter(|number| number.is_finite())
                    .ok_or_else(|| IconError::NotANumber {
                        element: self.name.to_owned(),
                        attribute: "points".to_owned(),
                    })
            })
            .collect()
    }

    // Writing to a `String` cannot fail, so the results of `write!` are ignored below.
    fn write_path(&self, out: &mut String) -> Result<(), IconError> {
        match self.name {
            "path" => {
                let data = self.required("d")?.trim();
                // A path's first `m` is absolute only at the start of a path. Joined after other
                // elements it would count from where the previous one ended, so it is anchored
                // to the origin, where it counts from in its own element.
                if data.starts_with('m') {
                    out.push_str("M0 0 ");
                }
                out.push_str(data);
            }
            "circle" => {
                let (cx, cy, r) = (self.number("cx")?, self.number("cy")?, self.number("r")?);
                write_ellipse(out, cx, cy, r, r);
            }
            "ellipse" => {
                let (cx, cy) = (self.number("cx")?, self.number("cy")?);
                let (rx, ry) = (self.number("rx")?, self.number("ry")?);
                write_ellipse(out, cx, cy, rx, ry);
            }
            "line" => {
                let _ = write!(
                    out,
                    "M{} {}L{} {}",
                    self.number("x1")?,
                    self.number("y1")?,
                    self.number("x2")?,
                    self.number("y2")?
                );
            }
            "polyline" | "polygon" => {
                let points = self.points()?;
                if points.len() < 4 || points.len() % 2 != 0 {
                    return Err(IconError::NotANumber {
                        element: self.name.to_owned(),
                        attribute: "points".to_owned(),
                    });
                }
                for (index, pair) in points.chunks(2).enumerate() {
                    let command = if index == 0 { 'M' } else { 'L' };
                    let _ = write!(out, "{command}{} {}", pair[0], pair[1]);
                }
                if self.name == "polygon" {
                    out.push('Z');
                }
            }
            "rect" => self.write_rect(out)?,
            other => return Err(IconError::Unsupported(other.to_owned())),
        }
        Ok(())
    }

    fn write_rect(&self, out: &mut String) -> Result<(), IconError> {
        let x = self.number_or("x", 0.0)?;
        let y = self.number_or("y", 0.0)?;
        let width = self.number("width")?;
        let height = self.number("height")?;
        // SVG: a missing `rx` takes `ry` and the other way round; both at most half the side.
        let rx = match (self.text("rx"), self.text("ry")) {
            (Some(_), _) => self.number("rx")?,
            (None, Some(_)) => self.number("ry")?,
            (None, None) => 0.0,
        };
        let ry = if self.text("ry").is_some() {
            self.number("ry")?
        } else {
            rx
        };
        let rx = rx.clamp(0.0, width / 2.0);
        let ry = ry.clamp(0.0, height / 2.0);
        if rx == 0.0 || ry == 0.0 {
            let _ = write!(out, "M{x} {y}h{width}v{height}h{}Z", -width);
            return Ok(());
        }
        let inner_width = width - 2.0 * rx;
        let inner_height = height - 2.0 * ry;
        let _ = write!(
            out,
            "M{} {y}h{inner_width}a{rx} {ry} 0 0 1 {rx} {ry}v{inner_height}a{rx} {ry} 0 0 1 {} {ry}\
             h{}a{rx} {ry} 0 0 1 {} {}v{}a{rx} {ry} 0 0 1 {rx} {}Z",
            x + rx,
            -rx,
            -inner_width,
            -rx,
            -ry,
            -inner_height,
            -ry,
        );
        Ok(())
    }
}

/// An ellipse as two half arcs, starting at its left end.
fn write_ellipse(out: &mut String, cx: f64, cy: f64, rx: f64, ry: f64) {
    let _ = write!(
        out,
        "M{} {cy}a{rx} {ry} 0 1 0 {} 0a{rx} {ry} 0 1 0 {} 0",
        cx - rx,
        2.0 * rx,
        -2.0 * rx
    );
}

/// The attributes of a tag, `name="value"` or `name='value'`, in order.
fn parse_attributes(text: &str) -> Vec<(&str, &str)> {
    let mut attributes = Vec::new();
    let mut rest = text;
    while let Some(equals) = rest.find('=') {
        let name = rest[..equals].trim();
        let after = rest[equals + 1..].trim_start();
        let Some(quote) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
            break;
        };
        let value_and_rest = &after[1..];
        let Some(close) = value_and_rest.find(quote) else {
            break;
        };
        attributes.push((name, &value_and_rest[..close]));
        rest = &value_and_rest[close + 1..];
    }
    attributes
}

#[cfg(test)]
mod tests {
    use super::*;

    fn icon(body: &str) -> String {
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"24\" height=\"24\" \
             viewBox=\"0 0 24 24\" fill=\"none\" stroke=\"currentColor\">\n{body}\n</svg>\n"
        )
    }

    #[test]
    fn every_bundled_icon_converts() {
        for (name, svg) in ICONS {
            let data = svg_to_path_data(svg).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert!(data.starts_with(['M', 'm']), "{name}: {data}");
            assert_eq!(path_data(name), Some(data.as_str()));
        }
        assert_eq!(path_data("no-such-icon"), None);
    }

    #[test]
    fn paths_are_joined_each_from_its_own_start() {
        assert_eq!(
            svg_to_path_data(&icon("<path d=\"M12 2v10\" />\n<path d=\"m2 2 20 20\"/>")),
            Ok("M12 2v10 M0 0 m2 2 20 20".to_owned())
        );
        // Lucide's unplug: both short lines start with a relative `m`; the second must start
        // at (2, 22), not at (2, 22) from where the first ended.
        let unplug = path_data("unplug").unwrap_or_default();
        assert!(
            unplug.starts_with("M0 0 m19 5 3-3 M0 0 m2 22 3-3 M6.3 20.3"),
            "{unplug}"
        );
    }

    #[test]
    fn shapes_become_paths_with_the_same_geometry() {
        assert_eq!(
            svg_to_path_data(&icon("<circle cx=\"12\" cy=\"12\" r=\"10\" />")),
            Ok("M2 12a10 10 0 1 0 20 0a10 10 0 1 0 -20 0".to_owned())
        );
        assert_eq!(
            svg_to_path_data(&icon("<ellipse cx=\"12\" cy=\"5\" rx=\"9\" ry=\"3\"/>")),
            Ok("M3 5a9 3 0 1 0 18 0a9 3 0 1 0 -18 0".to_owned())
        );
        assert_eq!(
            svg_to_path_data(&icon("<line x1=\"3\" y1=\"4\" x2=\"21\" y2=\"4.5\" />")),
            Ok("M3 4L21 4.5".to_owned())
        );
        assert_eq!(
            svg_to_path_data(&icon("<polyline points=\"4 6, 9 12 4,18\" />")),
            Ok("M4 6L9 12L4 18".to_owned())
        );
        assert_eq!(
            svg_to_path_data(&icon("<polygon points=\"1,1 5,1 3,4\" />")),
            Ok("M1 1L5 1L3 4Z".to_owned())
        );
        assert_eq!(
            svg_to_path_data(&icon("<rect x=\"3\" y=\"4\" width=\"18\" height=\"16\" />")),
            Ok("M3 4h18v16h-18Z".to_owned())
        );
        assert_eq!(
            svg_to_path_data(&icon(
                "<rect x=\"3\" y=\"4\" width=\"18\" height=\"16\" rx=\"2\" />"
            )),
            Ok(
                "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1 -2 2h-14a2 2 0 0 1 -2 -2v-12a2 2 0 0 1 2 -2Z"
                    .to_owned()
            )
        );
    }

    #[test]
    fn comments_are_skipped() {
        assert_eq!(
            svg_to_path_data(&icon("<!-- <circle r=\"1\"/> --><path d=\"M1 1h2\"/>")),
            Ok("M1 1h2".to_owned())
        );
    }

    #[test]
    fn what_cannot_be_drawn_is_refused() {
        assert_eq!(
            svg_to_path_data(&icon("<text x=\"1\">A</text>")),
            Err(IconError::Unsupported("text".to_owned()))
        );
        assert!(matches!(
            svg_to_path_data(&icon("<circle cx=\"12\" cy=\"12\" />")),
            Err(IconError::Missing { .. })
        ));
        assert!(matches!(
            svg_to_path_data(&icon("<circle cx=\"12\" cy=\"twelve\" r=\"1\" />")),
            Err(IconError::NotANumber { .. })
        ));
        assert!(matches!(
            svg_to_path_data(&icon("<polyline points=\"1 2 3\" />")),
            Err(IconError::NotANumber { .. })
        ));
        assert_eq!(
            svg_to_path_data("<svg viewBox=\"0 0 16 16\"><path d=\"M0 0\"/></svg>"),
            Err(IconError::Grid)
        );
        assert_eq!(
            svg_to_path_data("<svg viewBox=\"0 0 24 24\"><path d=\"M0 0\""),
            Err(IconError::Unterminated)
        );
    }
}
