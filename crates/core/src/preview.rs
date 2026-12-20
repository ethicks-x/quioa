//! Turns objects into something displayable, entirely in memory and with hard
//! limits on how much is fetched and decoded.

use std::{collections::HashMap, io::Read, ops::Range, sync::Arc};

use image::{DynamicImage, ImageDecoder, ImageReader, Limits};
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
use resvg::{
    tiny_skia,
    usvg::{self, roxmltree},
};

use crate::rst::rst;
use crate::s3::{Cancel, Client, Error, MIB, Result, Watched};

pub const MAX_TEXT: u64 = 2 * MIB;
pub const MAX_IMAGE: u64 = 25 * MIB;
const MAX_SIDE: u32 = 2048;
/// Small drawings are enlarged to this, since they stay sharp.
const MIN_SVG_SIDE: f32 = 1024.;
/// Pixels in an image embedded in an SVG: 256 MB once decoded.
const MAX_EMBEDDED: u64 = 64_000_000;
/// Every level of an SVG can need stack space and a picture of its own.
const MAX_SVG_DEPTH: u32 = 64;
/// Elements in an SVG, counting again whatever is drawn again.
const MAX_SVG_ELEMENTS: u64 = 2_000_000;
/// Longer lines are split; shaping one enormous line is slow.
const MAX_LINE: usize = 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Text,
    Markdown,
    Rst,
    Svg,
    Image,
}

impl Kind {
    /// Whether the file is text that can also be shown as written, by loading
    /// it as [`Kind::Text`].
    pub fn has_source(self) -> bool {
        matches!(self, Self::Markdown | Self::Rst | Self::Svg)
    }
}

pub fn kind(name: &str) -> Option<Kind> {
    let name = name.to_ascii_lowercase();
    let ext = match name.rsplit_once('.') {
        Some((_, ext)) => ext,
        None => {
            return matches!(
                name.as_str(),
                "readme" | "license" | "copying" | "makefile" | "dockerfile" | "changelog"
            )
            .then_some(Kind::Text);
        }
    };
    Some(match ext {
        "md" | "markdown" => Kind::Markdown,
        "rst" | "rest" => Kind::Rst,
        "svg" => Kind::Svg,
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" => Kind::Image,
        "txt" | "text" | "log" | "csv" | "tsv" | "json" | "jsonl" | "ndjson" | "xml" | "yaml"
        | "yml" | "toml" | "ini" | "cfg" | "conf" | "env" | "html" | "htm" | "css" | "scss"
        | "js" | "mjs" | "jsx" | "ts" | "tsx" | "rs" | "py" | "go" | "c" | "h" | "cpp" | "hpp"
        | "java" | "kt" | "rb" | "php" | "sh" | "bash" | "fish" | "zsh" | "sql" | "lock"
        | "gitignore" | "diff" | "patch" | "lua" | "swift" | "tex" | "srt" | "vtt" => Kind::Text,
        _ => return None,
    })
}

/// Text stored once, plus where each displayed row starts and ends.
pub struct Lines {
    pub text: Arc<str>,
    pub rows: Vec<Range<u32>>,
    pub longest: usize,
}

impl Lines {
    pub fn new(text: String) -> Self {
        let mut rows = Vec::new();
        let mut start = 0;
        for line in text.split_inclusive('\n') {
            let end = start + line.trim_end_matches(['\n', '\r']).len();
            let next = start + line.len();
            loop {
                let mut cut = end.min(start + MAX_LINE);
                while !text.is_char_boundary(cut) {
                    cut -= 1;
                }
                rows.push(start as u32..cut as u32);
                start = cut;
                if start >= end {
                    break;
                }
            }
            start = next;
        }
        let longest = (0..rows.len()).max_by_key(|&i| rows[i].len()).unwrap_or(0);
        Self {
            text: text.into(),
            rows,
            longest,
        }
    }
    pub fn row(&self, ix: usize) -> &str {
        let range = &self.rows[ix];
        &self.text[range.start as usize..range.end as usize]
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Inline {
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Rich {
    pub text: String,
    pub spans: Vec<(Range<usize>, Inline)>,
}

impl Rich {
    pub(crate) fn push(&mut self, text: &str, style: Inline) {
        let start = self.text.len();
        self.text.push_str(text);
        if style != Inline::default() && !text.is_empty() {
            self.spans.push((start..self.text.len(), style));
        }
    }

    pub(crate) fn append(&mut self, other: Rich) {
        let by = self.text.len();
        self.text.push_str(&other.text);
        let spans = other.spans.into_iter();
        self.spans
            .extend(spans.map(|(r, style)| (r.start + by..r.end + by, style)));
    }
}

#[derive(Debug, PartialEq)]
pub enum Block {
    Heading(u8, Rich),
    Paragraph {
        depth: usize,
        quote: bool,
        marker: Option<String>,
        body: Rich,
    },
    Code(String),
    Row {
        header: bool,
        cells: Vec<Rich>,
    },
    Rule,
}

/// BGRA pixels, ready for the GPU.
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    /// Size before it was shrunk for display.
    pub original: (u32, u32),
}

pub enum Content {
    Text(Lines),
    /// Rendered Markdown or reStructuredText.
    Document(Vec<Block>),
    Image(Pixels),
}

pub struct Preview {
    pub content: Content,
    pub truncated: bool,
}

pub fn load(client: &Client, key: &str, kind: Kind, cancel: &Cancel) -> Result<Preview> {
    let limit = if kind == Kind::Image {
        MAX_IMAGE
    } else {
        MAX_TEXT
    };
    // One byte extra tells "exactly at the limit" from "truncated".
    let (reader, _) = client.get(key, Some(limit + 1))?;
    let mut bytes = Vec::new();
    Watched {
        inner: reader,
        cancel,
        progress: &|_| {},
    }
    .read_to_end(&mut bytes)
    .map_err(Error::from_io)?;
    cancel.check()?;

    let truncated = bytes.len() as u64 > limit;
    if kind == Kind::Image {
        if truncated {
            return Err(Error::Other(
                "Images over 25 MiB are not previewed. Download it instead.".into(),
            ));
        }
        let pixels = decode(&bytes)?;
        return Ok(Preview {
            content: Content::Image(pixels),
            truncated: false,
        });
    }
    bytes.truncate(limit as usize);
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    };
    let content = match kind {
        Kind::Markdown => Content::Document(markdown(&text)),
        Kind::Rst => Content::Document(rst(&text)),
        Kind::Svg if truncated => {
            return Err(Error::Other(
                "Drawings over 2 MiB are only shown as code.".into(),
            ));
        }
        Kind::Svg => Content::Image(svg(&text)?),
        Kind::Text | Kind::Image => Content::Text(Lines::new(text)),
    };
    Ok(Preview { content, truncated })
}

pub fn decode(bytes: &[u8]) -> Result<Pixels> {
    let bad = |e: image::ImageError| Error::Other(format!("Can't show this image: {e}"));
    let mut reader = ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(Error::from_io)?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(20_000);
    limits.max_image_height = Some(20_000);
    limits.max_alloc = Some(256 * MIB);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(bad)?;
    let orientation = decoder.orientation().map_err(bad)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(bad)?;
    let (w, h) = (image.width(), image.height());
    if w.max(h) > MAX_SIDE {
        image = image.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    image.apply_orientation(orientation);
    let swapped = (image.width() > image.height()) != (w > h) && w != h;
    let mut rgba = image.into_rgba8();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Pixels {
        width: rgba.width(),
        height: rgba.height(),
        bgra: rgba.into_raw(),
        original: if swapped { (h, w) } else { (w, h) },
    })
}

/// Draws an SVG on white, as most are made for a white page. The file is not
/// trusted: it can't read other files, and embedded images have a size limit.
pub fn svg(source: &str) -> Result<Pixels> {
    // `check_svg` doesn't see references made by style sheets. Those can still
    // nest deeply, and running out of stack would end the whole program. Only
    // the part of a stack that gets used takes up memory.
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(256 * MIB as usize)
            .spawn_scoped(scope, || draw_svg(source))
            .map_err(Error::from_io)?
            .join()
            .unwrap_or_else(|_| Err(Error::Other("This file could not be drawn".into())))
    })
}

fn parse_svg(source: &str) -> Result<roxmltree::Document<'_>> {
    let options = roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let document = roxmltree::Document::parse_with_options(source, options)
        .map_err(|e| Error::Other(format!("This is not a valid SVG file: {e}")))?;
    check_svg(&document)?;
    Ok(document)
}

/// Refuses a small file that would take enormous work to draw, by nesting
/// deeply or by using elements that use other elements, and so on.
fn check_svg(document: &roxmltree::Document) -> Result<()> {
    let ids: HashMap<&str, roxmltree::Node> = document
        .descendants()
        .filter_map(|n| Some((n.attribute("id")?, n)))
        .collect();
    // Depth and element count. `None` while the elements below are visited.
    let mut known: HashMap<roxmltree::NodeId, Option<(u32, u64)>> = HashMap::new();
    let mut stack = vec![document.root_element()];
    while let Some(&node) = stack.last() {
        let children = node.children().filter(|n| n.is_element());
        let references = node
            .attributes()
            .filter(|a| a.value().contains('#'))
            .flat_map(|a| a.value().split('#').skip(1))
            .filter_map(|s| ids.get(s.split([')', '"', '\'', ' ']).next()?).copied());
        let below = children.chain(references);
        match known.get(&node.id()) {
            None => {
                known.insert(node.id(), None);
                stack.extend(below.filter(|n| !known.contains_key(&n.id())));
            }
            Some(None) => {
                let (mut depth, mut count) = (0, 0u64);
                // An element that contains itself is skipped when drawing.
                for (d, c) in below.filter_map(|n| *known.get(&n.id())?) {
                    depth = depth.max(d);
                    count = count.saturating_add(c);
                }
                if depth >= MAX_SVG_DEPTH || count >= MAX_SVG_ELEMENTS {
                    return Err(Error::Other("This drawing is too complex to show.".into()));
                }
                known.insert(node.id(), Some((depth + 1, count + 1)));
                stack.pop();
            }
            Some(Some(_)) => {
                stack.pop();
            }
        }
    }
    Ok(())
}

fn draw_svg(source: &str) -> Result<Pixels> {
    let mut options = usvg::Options::default();
    let default = usvg::ImageHrefResolver::default_data_resolver();
    options.image_href_resolver = usvg::ImageHrefResolver {
        resolve_data: Box::new(move |mime, data, options| {
            let size = ImageReader::new(std::io::Cursor::new(data.as_slice()))
                .with_guessed_format()
                .ok()?
                .into_dimensions();
            let fine = match size {
                Ok((w, h)) => u64::from(w) * u64::from(h) <= MAX_EMBEDDED,
                // Another SVG, but not a compressed one: it may be a bomb.
                Err(_) => {
                    mime == "image/svg+xml"
                        && std::str::from_utf8(&data).is_ok_and(|s| parse_svg(s).is_ok())
                }
            };
            fine.then(|| default(mime, data, options)).flatten()
        }),
        resolve_string: Box::new(|_, _| None),
    };
    // Looking through all fonts is slow, and few drawings need them.
    if source.contains("text") {
        options.fontdb_mut().load_system_fonts();
    }
    let bad = |e: &dyn std::fmt::Display| Error::Other(format!("Can't draw this file: {e}"));
    let tree = usvg::Tree::from_xmltree(&parse_svg(source)?, &options).map_err(|e| bad(&e))?;

    let (w, h) = (tree.size().width(), tree.size().height());
    let longest = w.max(h);
    let scale = longest.clamp(MIN_SVG_SIDE, MAX_SIDE as f32) / longest;
    let side = |length: f32| ((length * scale).round() as u32).clamp(1, MAX_SIDE);
    let mut pixmap =
        tiny_skia::Pixmap::new(side(w), side(h)).ok_or_else(|| bad(&"it has no size"))?;
    pixmap.fill(tiny_skia::Color::WHITE);
    let transform = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(&tree, transform, &mut pixmap.as_mut());

    let (width, height) = (pixmap.width(), pixmap.height());
    let mut bgra = pixmap.take();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(Pixels {
        width,
        height,
        bgra,
        original: (w.ceil() as u32, h.ceil() as u32),
    })
}

pub fn markdown(source: &str) -> Vec<Block> {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut blocks = Vec::new();
    let mut rich = Rich::default();
    let mut style = Inline::default();
    let mut lists: Vec<Option<u64>> = Vec::new();
    let mut marker: Option<String> = None;
    let mut quotes = 0usize;
    let mut heading = None;
    let mut code: Option<String> = None;
    let mut cells = Vec::new();
    let mut header = false;

    macro_rules! flush {
        () => {
            if !rich.text.trim().is_empty() || marker.is_some() {
                blocks.push(Block::Paragraph {
                    depth: lists.len(),
                    quote: quotes > 0,
                    marker: marker.take(),
                    body: std::mem::take(&mut rich),
                });
            } else {
                rich.text.clear();
                rich.spans.clear();
            }
        };
    }

    for event in Parser::new_ext(source, options) {
        match event {
            Event::Start(tag) => match tag {
                Tag::Heading { level, .. } => heading = Some(level as u8),
                Tag::BlockQuote(_) => {
                    flush!();
                    quotes += 1;
                }
                Tag::CodeBlock(_) => {
                    flush!();
                    code = Some(String::new());
                }
                Tag::List(first) => {
                    flush!();
                    lists.push(first);
                }
                Tag::Item => {
                    marker = Some(match lists.last_mut() {
                        Some(Some(n)) => {
                            *n += 1;
                            format!("{}.", *n - 1)
                        }
                        _ => "•".into(),
                    });
                }
                Tag::TableHead => header = true,
                Tag::Emphasis => style.italic = true,
                Tag::Strong => style.bold = true,
                Tag::Strikethrough => style.strike = true,
                Tag::Link { .. } => style.link = true,
                Tag::Image { .. } => rich.push("[image] ", style),
                _ => {}
            },
            Event::End(tag) => match tag {
                TagEnd::Heading(_) => blocks.push(Block::Heading(
                    heading.take().unwrap_or(1),
                    std::mem::take(&mut rich),
                )),
                TagEnd::Paragraph | TagEnd::Item | TagEnd::HtmlBlock => flush!(),
                TagEnd::BlockQuote(_) => {
                    flush!();
                    quotes = quotes.saturating_sub(1);
                }
                TagEnd::List(_) => {
                    lists.pop();
                }
                TagEnd::CodeBlock => {
                    let text = code.take().unwrap_or_default();
                    blocks.push(Block::Code(text.trim_end().to_owned()));
                }
                TagEnd::TableCell => cells.push(std::mem::take(&mut rich)),
                TagEnd::TableHead | TagEnd::TableRow => {
                    blocks.push(Block::Row {
                        header,
                        cells: std::mem::take(&mut cells),
                    });
                    header = false;
                }
                TagEnd::Emphasis => style.italic = false,
                TagEnd::Strong => style.bold = false,
                TagEnd::Strikethrough => style.strike = false,
                TagEnd::Link => style.link = false,
                _ => {}
            },
            Event::Text(text) => match &mut code {
                Some(code) => code.push_str(&text),
                None => rich.push(&text, style),
            },
            Event::Code(text) => rich.push(
                &text,
                Inline {
                    code: true,
                    ..style
                },
            ),
            Event::Html(text) | Event::InlineHtml(text) => rich.push(&text, style),
            Event::SoftBreak => rich.push(" ", style),
            Event::HardBreak => rich.push("\n", style),
            Event::TaskListMarker(done) => {
                marker = Some(if done { "☑" } else { "☐" }.into());
            }
            Event::Rule => blocks.push(Block::Rule),
            _ => {}
        }
    }
    flush!();
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(kind("a/README.MD"), Some(Kind::Markdown));
        assert_eq!(kind("x.JPEG"), Some(Kind::Image));
        assert_eq!(kind("notes.txt"), Some(Kind::Text));
        assert_eq!(kind("LICENSE"), Some(Kind::Text));
        assert_eq!(kind("a.zip"), None);
        assert_eq!(kind("a.rst"), Some(Kind::Rst));
        assert_eq!(kind("a.SVG"), Some(Kind::Svg));
        assert_eq!(kind("noext"), None);
    }

    #[test]
    fn lines_keep_content() {
        let l = Lines::new("a\r\n\nbé".into());
        assert_eq!(
            (0..l.rows.len()).map(|i| l.row(i)).collect::<Vec<_>>(),
            ["a", "", "bé"]
        );
        let long = "é".repeat(1800);
        let l = Lines::new(format!("{long}\nend"));
        let last = l.rows.len() - 1;
        assert_eq!(l.row(last), "end");
        assert_eq!((0..last).map(|i| l.row(i)).collect::<String>(), long);
        assert!(Lines::new(String::new()).rows.is_empty());
    }

    #[test]
    fn markdown_blocks() {
        let b = markdown(
            "# Hi\n\nsome **bold** `x`\n\n1. one\n   - two\n2. three\n\n```rs\nfn a(){}\n```\n---\n|a|b|\n|-|-|\n|1|2|\n",
        );
        assert!(matches!(&b[0], Block::Heading(1, r) if r.text == "Hi"));
        let Block::Paragraph { body, depth: 0, .. } = &b[1] else {
            panic!("{b:?}")
        };
        assert_eq!(body.text, "some bold x");
        assert!(body.spans[0].1.bold && &body.text[body.spans[0].0.clone()] == "bold");
        let items: Vec<_> = b
            .iter()
            .filter_map(|b| match b {
                Block::Paragraph {
                    marker: Some(m),
                    depth,
                    body,
                    ..
                } => Some((m.as_str(), *depth, body.text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            items,
            [("1.", 1, "one"), ("•", 2, "two"), ("2.", 1, "three")]
        );
        assert!(b.contains(&Block::Code("fn a(){}".into())));
        assert!(b.contains(&Block::Rule));
        assert_eq!(
            b.iter().filter(|b| matches!(b, Block::Row { .. })).count(),
            2
        );
    }

    #[test]
    fn svgs_are_drawn_without_reading_files() {
        let svg_of = |body: &str| {
            svg(&format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="10">{body}</svg>"#
            ))
        };
        let p = svg_of(r##"<rect width="10" height="10" fill="#ff000a"/>"##).unwrap();
        assert_eq!((p.width, p.height, p.original), (1024, 512, (20, 10)));
        assert_eq!(&p.bgra[..4], [10, 0, 255, 255]);
        assert_eq!(p.bgra[p.bgra.len() - 4..], [255; 4]);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.png");
        image::RgbImage::new(4, 4).save(&path).unwrap();
        let image = format!(
            r#"<image width="20" height="10" href="{}"/>"#,
            path.display()
        );
        assert!(svg_of(&image).unwrap().bgra.iter().all(|&b| b == 255));

        assert!(svg("<svg").is_err());
        assert!(svg("not xml").is_err());
        // Small files that would need endless stack, memory or time.
        for levels in [100, 900, 5000] {
            let inner = r#"<rect width="9" height="9"/>"#;
            let deep = "<g opacity='.9'>".repeat(levels) + inner + &"</g>".repeat(levels);
            assert!(svg_of(&deep).is_err());
        }
        let chain = |n: u32, tail: &str| -> String {
            (0..n)
                .map(|i| {
                    format!(
                        r##"<g id="a{i}">{}</g>"##,
                        tail.replace('N', &(i + 1).to_string())
                    )
                })
                .collect()
        };
        let uses = chain(40, r##"<use href="#aN"/><use href="#aN"/>"##);
        assert!(svg_of(&uses).is_err());
        assert!(svg_of(&chain(3000, r##"<use href="#aN"/>"##)).is_err());
        let styled: String = (0..80)
            .map(|i| {
                format!(
                    "<style>.c{i}{{fill:url(#p{i})}}</style><pattern id='p{i}' width='9' \
                     height='9' patternUnits='userSpaceOnUse'>\
                     <rect width='9' height='9' class='c{}'/></pattern>",
                    i + 1
                )
            })
            .collect();
        let _ = svg_of(&(styled + "<rect width='9' height='9' class='c0'/>"));
        // Using something inside itself is wrong, but harmless.
        assert!(svg_of(r##"<g id="a"><use href="#a"/></g>"##).is_ok());
    }

    #[test]
    fn images_shrink_and_swap_channels() {
        let image = image::RgbImage::from_pixel(4096, 1024, image::Rgb([255, 0, 10]));
        let mut png = Vec::new();
        image
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let p = decode(&png).unwrap();
        assert_eq!((p.width, p.height, p.original), (2048, 512, (4096, 1024)));
        assert_eq!(&p.bgra[..4], [10, 0, 255, 255]);
        assert!(decode(b"not an image").is_err());
    }
}
