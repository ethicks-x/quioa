//! reStructuredText for previews. Covers what READMEs and manuals commonly
//! use. Anything else is shown as written, so that no text goes missing.

use crate::preview::{Block, Inline, Rich};

/// Deeper nesting is shown as written, which keeps the stack small.
const MAX_DEPTH: usize = 40;
/// How far to look for the end of inline markup, and of a table. Without a
/// limit, a file full of unclosed ones would take forever.
const MAX_INLINE: usize = 1000;
const MAX_TABLE: usize = 2000;

pub fn rst(source: &str) -> Vec<Block> {
    let source = source.replace('\t', "        ");
    let lines: Vec<&str> = source.lines().map(str::trim_end).collect();
    let mut parser = Parser::default();
    parser.body(&lines, Place::default(), None);
    parser.blocks
}

#[derive(Default)]
struct Parser {
    blocks: Vec<Block>,
    /// Title styles in order of appearance: the character, and whether there
    /// is also a line above. The position is the level.
    titles: Vec<(u8, bool)>,
}

#[derive(Clone, Copy, Default)]
struct Place {
    nesting: usize,
    /// As in [`Block::Paragraph`].
    depth: usize,
    quote: bool,
}

impl Place {
    fn inside(self, depth: usize, quote: bool) -> Self {
        Self {
            nesting: self.nesting + 1,
            depth,
            quote: self.quote || quote,
        }
    }
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// The end of the blank or indented lines from `start`, without blank ones at
/// the end.
fn indented(lines: &[&str], start: usize, by: usize) -> usize {
    let mut end = start;
    for (ix, line) in lines.iter().enumerate().skip(start) {
        if line.is_empty() {
            continue;
        }
        if indent(line) < by {
            break;
        }
        end = ix + 1;
    }
    end
}

fn dedent<'a>(lines: &[&'a str]) -> Vec<&'a str> {
    let filled = lines.iter().filter(|l| !l.is_empty());
    let by = filled.map(|l| indent(l)).min().unwrap_or(0);
    let mut lines: Vec<_> = lines.iter().map(|l| l.get(by..).unwrap_or("")).collect();
    let blank = lines.iter().take_while(|l| l.is_empty()).count();
    lines.drain(..blank);
    lines
}

/// A line of one repeated punctuation character, as used under titles.
fn rule(line: &str) -> Option<u8> {
    let first = *line.as_bytes().first()?;
    (line.len() > 1
        && line != "::"
        && line != ".."
        && first.is_ascii_punctuation()
        && line.bytes().all(|b| b == first))
    .then_some(first)
}

/// Splits `- text` or `2. text` into the marker and where the text starts.
fn item(line: &str) -> Option<(&str, usize)> {
    let end = line.find(' ').unwrap_or(line.len());
    let marker = &line[..end];
    let bullet = matches!(marker, "-" | "*" | "+" | "•");
    let number = marker
        .strip_suffix(['.', ')'])
        .map(|m| m.strip_prefix('(').unwrap_or(m))
        .is_some_and(|m| {
            m == "#"
                || (!m.is_empty() && m.len() < 10 && m.bytes().all(|b| b.is_ascii_digit()))
                || (m.len() == 1 && m.bytes().all(|b| b.is_ascii_alphabetic()))
        });
    (bullet || number).then(|| (marker, end + indent(&line[end..]).max(1)))
}

/// Splits `:name: value`. A role such as `` :ref:`x` `` is not a field.
fn field(line: &str) -> Option<(&str, &str)> {
    let (name, value) = line.strip_prefix(':')?.split_once(':')?;
    let fine = !name.is_empty()
        && !name.starts_with(' ')
        && !name.contains('`')
        && (value.is_empty() || value.starts_with(' '));
    fine.then(|| (name, value.trim()))
}

impl Parser {
    fn paragraph(&mut self, body: Rich, place: Place, marker: &mut Option<String>) {
        self.blocks.push(Block::Paragraph {
            depth: place.depth,
            quote: place.quote,
            marker: marker.take(),
            body,
        });
    }

    fn bold(&mut self, text: &str, place: Place) {
        let style = Inline {
            bold: true,
            ..Default::default()
        };
        let mut body = Rich::default();
        body.push(text, style);
        self.paragraph(body, place, &mut None);
    }

    fn code(&mut self, lines: &[&str]) {
        let text = dedent(lines).join("\n");
        if !text.trim().is_empty() {
            self.blocks.push(Block::Code(text.trim_end().to_owned()));
        }
    }

    fn title(&mut self, text: &str, style: (u8, bool)) {
        let level = match self.titles.iter().position(|&t| t == style) {
            Some(level) => level,
            None => {
                self.titles.push(style);
                self.titles.len() - 1
            }
        };
        self.blocks
            .push(Block::Heading(level.min(5) as u8 + 1, inline(text.trim())));
    }

    /// `marker` belongs to the list item that these lines are in.
    fn body(&mut self, lines: &[&str], place: Place, mut marker: Option<String>) {
        if place.nesting > MAX_DEPTH {
            return self.code(lines);
        }
        let mut auto = 0;
        let mut i = 0;
        while let Some(&line) = lines.get(i) {
            if line.is_empty() {
                i += 1;
                continue;
            }
            let next = lines.get(i + 1).copied().unwrap_or("");

            // A list item can start with something that has no marker.
            let plain = indent(line) == 0
                && item(line).is_none()
                && !line.starts_with("..")
                && !line.starts_with('+')
                && !line.starts_with(">>>");
            if marker.is_some() && !plain {
                self.paragraph(Rich::default(), place, &mut marker);
            }

            if indent(line) > 0 {
                let end = indented(lines, i, 1);
                let place = place.inside(place.depth, true);
                self.body(&dedent(&lines[i..end]), place, None);
                i = end;
                continue;
            }

            if let Some(style) = rule(line) {
                let below = lines.get(i + 2).copied().unwrap_or("");
                if !next.is_empty() && rule(below) == Some(style) {
                    self.title(next, (style, true));
                    i += 3;
                    continue;
                }
                if line.len() >= 4 && next.is_empty() {
                    self.blocks.push(Block::Rule);
                    i += 1;
                    continue;
                }
            } else if let Some(style) = rule(next)
                && next.len() >= line.chars().count().min(4)
                && !line.starts_with(".. ")
            {
                self.title(line, (style, false));
                i += 2;
                continue;
            }

            if line == ".." || line.starts_with(".. ") {
                let end = indented(lines, i + 1, 1);
                self.explicit(&lines[i..end], place);
                i = end;
                continue;
            }
            if line.starts_with("__ ") {
                i += 1;
                continue;
            }

            if line.starts_with("+-") {
                let end = until_blank(lines, i);
                match grid_table(&lines[i..end]) {
                    Some(rows) => self.blocks.extend(rows),
                    None => self.code(&lines[i..end]),
                }
                i = end;
                continue;
            }
            if let Some((rows, end)) = simple_table(lines, i) {
                self.blocks.extend(rows);
                i = end;
                continue;
            }
            if line.starts_with(">>> ") {
                let end = until_blank(lines, i);
                self.code(&lines[i..end]);
                i = end;
                continue;
            }
            if line.starts_with("| ") {
                let end = until_blank(lines, i);
                let text: Vec<_> = lines[i..end]
                    .iter()
                    .map(|l| l.strip_prefix('|').unwrap_or(l).trim())
                    .collect();
                self.paragraph(inline(&text.join("\n")), place, &mut marker);
                i = end;
                continue;
            }

            if let Some((mark, width)) = item(line) {
                // "A. Einstein" at the start of a sentence is not a list.
                let letter = mark.contains(|c: char| c.is_ascii_alphabetic());
                if !letter || next.is_empty() || indent(next) > 0 || item(next).is_some() {
                    let end = indented(lines, i + 1, 1);
                    let mut inner = vec![line.get(width..).unwrap_or("")];
                    inner.extend(dedent_by(&lines[i + 1..end], width));
                    let mark = if matches!(mark, "-" | "*" | "+" | "•") {
                        "•".to_owned()
                    } else if mark.contains('#') {
                        auto += 1;
                        mark.replace('#', &auto.to_string())
                    } else {
                        mark.to_owned()
                    };
                    self.body(&inner, place.inside(place.depth + 1, false), Some(mark));
                    i = end;
                    continue;
                }
            }

            if let Some((name, value)) = field(line) {
                let end = indented(lines, i + 1, 1);
                let mut text = value.to_owned();
                for line in &lines[i + 1..end] {
                    text.push(' ');
                    text.push_str(line.trim());
                }
                let mut body = Rich::default();
                let bold = Inline {
                    bold: true,
                    ..Default::default()
                };
                body.push(&format!("{name}: "), bold);
                body.append(inline(text.trim()));
                self.paragraph(body, place, &mut marker);
                i = end;
                continue;
            }

            let end = (i + 1..lines.len())
                .find(|&ix| lines[ix].is_empty() || indent(lines[ix]) > 0)
                .unwrap_or(lines.len());
            let text = lines[i..end].join(" ");
            let literal = text.ends_with("::");
            if !literal && end == i + 1 && indent(next) > 0 {
                // A term and its definition.
                self.paragraph(bolder(inline(&text)), place, &mut marker);
                let end = indented(lines, i + 1, 1);
                let place = place.inside(place.depth.max(1) + 1, false);
                self.body(&dedent(&lines[i + 1..end]), place, None);
                i = end;
                continue;
            }
            let shown = match text.strip_suffix("::") {
                Some("") => "",
                Some(rest) if rest.ends_with(' ') => rest.trim_end(),
                Some(_) => &text[..text.len() - 1],
                None => &text,
            };
            if !shown.is_empty() || marker.is_some() {
                self.paragraph(inline(shown), place, &mut marker);
            }
            i = end;
            if literal {
                let end = indented(lines, i, 1);
                self.code(&lines[i..end]);
                i = end;
            }
        }
        if marker.is_some() {
            self.paragraph(Rich::default(), place, &mut marker);
        }
    }

    /// Everything that starts with `..`: directives, targets and comments.
    fn explicit(&mut self, lines: &[&str], place: Place) {
        let first = lines[0][2..].trim_start();
        if let Some((label, text)) = first.strip_prefix('[').and_then(|f| f.split_once(']')) {
            let mut inner = vec![text.trim()];
            inner.extend(dedent(&lines[1..]));
            let place = place.inside(place.depth + 1, false);
            return self.body(&inner, place, Some(format!("[{label}]")));
        }
        let Some((name, argument)) = first.split_once("::") else {
            return;
        };
        let fine = |b: u8| b.is_ascii_alphanumeric() || b"-_:+.".contains(&b);
        if name.is_empty() || name.starts_with('_') || !name.bytes().all(fine) {
            return;
        }
        let name = name.to_ascii_lowercase();
        let argument = argument.trim();

        let options = lines[1..]
            .iter()
            .take_while(|l| field(l.trim_start()).is_some())
            .count();
        let alt = lines[1..=options]
            .iter()
            .find_map(|l| field(l.trim_start()).filter(|(name, _)| *name == "alt"));
        let content = dedent(&lines[1 + options..]);
        let quote = place.inside(place.depth, true);
        let same = place.inside(place.depth, false);

        match name.as_str() {
            "code" | "code-block" | "sourcecode" | "parsed-literal" => self.code(&content),
            "math" => {
                let mut all = vec![argument];
                all.extend(content);
                self.code(&all);
            }
            "attention" | "caution" | "danger" | "error" | "hint" | "important" | "note"
            | "tip" | "warning" | "seealso" => {
                let title = match name.as_str() {
                    "seealso" => "See also".into(),
                    _ => name[..1].to_ascii_uppercase() + &name[1..],
                };
                self.bold(&title, quote);
                let mut all = vec![argument];
                all.extend(content);
                self.body(&all, quote, None);
            }
            "versionadded" | "versionchanged" | "deprecated" => {
                let what = match name.as_str() {
                    "versionadded" => "New in version",
                    "versionchanged" => "Changed in version",
                    _ => "Deprecated since version",
                };
                self.bold(&format!("{what} {argument}"), quote);
                self.body(&content, quote, None);
            }
            "admonition" | "topic" | "sidebar" | "rubric" | "table" => {
                let place = match name.as_str() {
                    "rubric" | "table" => same,
                    _ => quote,
                };
                if !argument.is_empty() {
                    self.paragraph(bolder(inline(argument)), place, &mut None);
                }
                self.body(&content, place, None);
            }
            "image" | "figure" => {
                let text = alt.map_or(argument, |(_, alt)| alt);
                let mut body = Rich::default();
                body.push(&format!("[image] {text}"), Inline::default());
                self.paragraph(body, place, &mut None);
                self.body(&content, same, None);
            }
            "container" | "compound" | "only" | "epigraph" | "highlights" | "pull-quote" => {
                self.body(&content, same, None)
            }
            // Instructions to the program that builds the document.
            "contents" | "sectnum" | "meta" | "highlight" | "index" | "currentmodule"
            | "module" | "role" | "default-role" | "title" => {}
            _ => self.code(lines),
        }
    }
}

/// Removes up to `by` spaces, so that careless indentation loses no text.
fn dedent_by<'a>(lines: &[&'a str], by: usize) -> Vec<&'a str> {
    lines.iter().map(|l| &l[indent(l).min(by)..]).collect()
}

fn until_blank(lines: &[&str], start: usize) -> usize {
    (start..lines.len())
        .find(|&ix| lines[ix].is_empty())
        .unwrap_or(lines.len())
}

/// `None` for tables with merged cells, which a [`Block::Row`] can't hold.
fn grid_table(lines: &[&str]) -> Option<Vec<Block>> {
    let edges: Vec<usize> = lines[0]
        .chars()
        .enumerate()
        .filter_map(|(ix, c)| (c == '+').then_some(ix))
        .collect();
    let heads = lines.iter().position(|l| l.starts_with("+="));
    let mut rows = Vec::new();
    let mut cells = vec![String::new(); edges.len().checked_sub(1).filter(|&n| n > 0)?];
    for (ix, line) in lines.iter().enumerate().skip(1) {
        let chars: Vec<char> = line.chars().collect();
        let border = line.starts_with('+');
        let corner = if border { '+' } else { '|' };
        if chars.len() != edges[edges.len() - 1] + 1 || edges.iter().any(|&e| chars[e] != corner) {
            return None;
        }
        if border {
            if !chars.iter().all(|c| matches!(c, '+' | '-' | '=')) {
                return None;
            }
            rows.push(Block::Row {
                header: heads.is_some_and(|h| ix <= h),
                cells: cells
                    .iter_mut()
                    .map(|c| inline(&std::mem::take(c)))
                    .collect(),
            });
            continue;
        }
        for (cell, edge) in cells.iter_mut().zip(edges.windows(2)) {
            let text: String = chars[edge[0] + 1..edge[1]].iter().collect();
            add_line(cell, &text);
        }
    }
    lines.last()?.starts_with('+').then_some(rows)
}

fn add_line(cell: &mut String, text: &str) {
    if !cell.is_empty() && !text.trim().is_empty() {
        cell.push(' ');
    }
    cell.push_str(text.trim());
}

/// A table with `====  ====` borders. Returns the line after it as well.
fn simple_table(lines: &[&str], start: usize) -> Option<(Vec<Block>, usize)> {
    let border = |l: &str| l.starts_with('=') && l.bytes().all(|b| b == b'=' || b == b' ');
    let first = lines[start];
    if !border(first) || !first.contains(' ') {
        return None;
    }
    let last = (start + 1..lines.len().min(start + MAX_TABLE))
        .find(|&ix| border(lines[ix]) && lines.get(ix + 1).is_none_or(|l| l.is_empty()))?;
    let heads = (start + 1..last).find(|&ix| border(lines[ix]));
    let bytes = first.as_bytes();
    let starts: Vec<usize> = (0..bytes.len())
        .filter(|&ix| bytes[ix] == b'=' && (ix == 0 || bytes[ix - 1] == b' '))
        .collect();

    let mut rows: Vec<(bool, Vec<String>)> = Vec::new();
    for (ix, line) in lines.iter().enumerate().take(last).skip(start + 1) {
        // Lines of dashes mark merged columns.
        if line.is_empty() || line.bytes().all(|b| matches!(b, b'=' | b'-' | b' ')) {
            continue;
        }
        let chars: Vec<char> = line.chars().collect();
        let cell = |n: usize| -> String {
            let from = starts[n].min(chars.len());
            let to = starts
                .get(n + 1)
                .map_or(chars.len(), |&t| t.min(chars.len()));
            chars[from..to].iter().collect()
        };
        let header = heads.is_some_and(|h| ix < h);
        // An empty first column continues the row above.
        if cell(0).trim().is_empty()
            && let Some((above, cells)) = rows.last_mut()
            && *above == header
        {
            for (n, text) in cells.iter_mut().enumerate() {
                add_line(text, &cell(n));
            }
        } else {
            let cells = (0..starts.len()).map(|n| cell(n).trim().to_owned());
            rows.push((header, cells.collect()));
        }
    }
    let rows = rows.into_iter().map(|(header, cells)| Block::Row {
        header,
        cells: cells.iter().map(|c| inline(c)).collect(),
    });
    Some((rows.collect(), last + 1))
}

fn bolder(rich: Rich) -> Rich {
    let mut all = Rich::default();
    let bold = Inline {
        bold: true,
        ..Default::default()
    };
    let mut end = 0;
    for (range, style) in rich.spans {
        all.push(&rich.text[end..range.start], bold);
        end = range.end;
        let style = Inline {
            bold: true,
            ..style
        };
        all.push(&rich.text[range], style);
    }
    all.push(&rich.text[end..], bold);
    all
}

/// Finds the `mark` that ends inline markup whose text starts at `from`.
fn closing(text: &str, from: usize, mark: &str) -> Option<usize> {
    let mut limit = text.len().min(from + MAX_INLINE);
    while !text.is_char_boundary(limit) {
        limit -= 1;
    }
    let inner = text.get(from..limit)?;
    if inner.starts_with(char::is_whitespace) {
        return None;
    }
    inner.match_indices(mark).map(|(ix, _)| ix).find_map(|ix| {
        let before = inner[..ix].chars().next_back()?;
        let after = text[from + ix + mark.len()..].chars().next();
        let ends = after.is_none_or(|c| !c.is_alphanumeric() && c != '*' && c != '`');
        let escaped = before == '\\' && mark != "``";
        (ends && !escaped && !before.is_whitespace()).then_some(from + ix)
    })
}

fn inline(text: &str) -> Rich {
    let plain = Inline::default();
    let link = Inline {
        link: true,
        ..plain
    };
    let code = Inline {
        code: true,
        ..plain
    };
    let mut out = Rich::default();
    let mut i = 0;
    while let Some(c) = text[i..].chars().next() {
        let rest = &text[i..];
        let before = text[..i].chars().next_back();
        let opens = before.is_none_or(|c| c.is_whitespace() || "'\"([{<-/:".contains(c));

        if c == '\\' {
            // Escaped spaces only separate markup from text.
            let next = rest[1..].chars().next();
            if let Some(next) = next.filter(|n| !n.is_whitespace()) {
                out.push(next.encode_utf8(&mut [0; 4]), plain);
            }
            i += 1 + next.map_or(0, char::len_utf8);
            continue;
        }
        if opens {
            let simple = [
                ("``", code),
                (
                    "**",
                    Inline {
                        bold: true,
                        ..plain
                    },
                ),
                (
                    "*",
                    Inline {
                        italic: true,
                        ..plain
                    },
                ),
            ];
            let found = simple
                .iter()
                .find(|(mark, _)| rest.starts_with(mark))
                .and_then(|(mark, style)| {
                    let from = i + mark.len();
                    closing(text, from, mark).map(|end| (from, end, mark.len(), *style))
                });
            if let Some((from, end, width, style)) = found {
                out.push(&text[from..end], style);
                i = end + width;
                continue;
            }
            // `text`, `text <target>`_ or :role:`text`
            let role = match c {
                '`' if !rest.starts_with("``") => Some(""),
                ':' => {
                    let fine = |b: &u8| b.is_ascii_alphanumeric() || b"-_:+.".contains(b);
                    let end = rest.bytes().take(60).take_while(fine).count();
                    let role = rest[..end].strip_suffix(':').and_then(|r| r.get(1..));
                    role.filter(|r| !r.is_empty() && rest[end..].starts_with('`'))
                }
                _ => None,
            };
            if let Some(role) = role {
                let from = i + if role.is_empty() { 1 } else { role.len() + 3 };
                if let Some(end) = closing(text, from, "`") {
                    let mut shown = &text[from..end];
                    if shown.ends_with('>')
                        && let Some((label, target)) = shown.split_once('<')
                    {
                        shown = match label.trim() {
                            "" => &target[..target.len() - 1],
                            label => label,
                        };
                    }
                    i = end + 1;
                    let marks = text[i..].bytes().take(2).take_while(|&b| b == b'_');
                    let marks = marks.count();
                    i += marks;
                    let style = match role.rsplit(':').next().unwrap_or("") {
                        "" if marks > 0 => link,
                        "" | "emphasis" | "title-reference" | "title" => Inline {
                            italic: true,
                            ..plain
                        },
                        "strong" => Inline {
                            bold: true,
                            ..plain
                        },
                        "ref" | "doc" | "term" | "any" | "download" | "pep" | "rfc" | "numref" => {
                            link
                        }
                        "sub" | "sup" | "subscript" | "superscript" | "abbr" => plain,
                        _ => code,
                    };
                    out.push(shown, style);
                    continue;
                }
            }
            if rest.starts_with("https://") || rest.starts_with("http://") {
                let end = rest.find(|c: char| c.is_whitespace() || "<>\"`".contains(c));
                let url = rest[..end.unwrap_or(rest.len())]
                    .trim_end_matches(['.', ',', ';', ':', ')', ']', '\'', '!', '?']);
                out.push(url, link);
                i += url.len();
                continue;
            }
        }
        // `word_` and `[1]_` refer to a link defined elsewhere.
        if c == '_' && before.is_some_and(|c| c.is_alphanumeric() || c == ']') {
            let marks = if rest.starts_with("__") { 2 } else { 1 };
            let after = rest[marks..].chars().next();
            if after.is_none_or(|c| !c.is_alphanumeric() && c != '_') {
                let free = out.spans.last().map_or(0, |(range, _)| range.end);
                let word = &out.text[free..];
                let start = if word.ends_with(']') {
                    word.rfind('[')
                } else {
                    let inside = |c: char| c.is_alphanumeric() || "-_.".contains(c);
                    Some(word.trim_end_matches(inside).len())
                };
                if let Some(start) = start.filter(|&s| s < word.len()) {
                    out.spans.push((free + start..out.text.len(), link));
                    i += marks;
                    continue;
                }
            }
        }
        // Take everything up to the next character that may mean something.
        let more = rest[c.len_utf8()..]
            .find(|c: char| "\\*`:_h".contains(c))
            .map_or(rest.len(), |ix| ix + c.len_utf8());
        out.push(&rest[..more], plain);
        i += more;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One line per block, short enough to compare.
    fn show(source: &str) -> Vec<String> {
        rst(source)
            .iter()
            .map(|b| match b {
                Block::Heading(n, r) => format!("h{n} {}", r.text),
                Block::Paragraph {
                    depth,
                    quote,
                    marker,
                    body,
                } => format!(
                    "{depth}{} {}{}",
                    if *quote { ">" } else { "" },
                    marker.as_ref().map_or(String::new(), |m| format!("{m} ")),
                    body.text
                ),
                Block::Code(c) => format!("code {c}"),
                Block::Row { header, cells } => {
                    let cells: Vec<_> = cells.iter().map(|c| c.text.as_str()).collect();
                    format!(
                        "{} {}",
                        if *header { "head" } else { "row" },
                        cells.join("|")
                    )
                }
                Block::Rule => "rule".into(),
            })
            .collect()
    }

    fn styled(source: &str) -> (String, Vec<(String, Inline)>) {
        let r = inline(source);
        let spans = r
            .spans
            .iter()
            .map(|(at, s)| (r.text[at.clone()].into(), *s));
        (r.text.clone(), spans.collect())
    }

    #[test]
    fn titles_take_levels_in_order() {
        let source = "=====\nTitle\n=====\n\n1. Part\n-------\n\nSub\n~~~\n\nPart 2\n------\ntext\n\n----\n\nend\n";
        assert_eq!(
            show(source),
            [
                "h1 Title",
                "h2 1. Part",
                "h3 Sub",
                "h2 Part 2",
                "0 text",
                "rule",
                "0 end"
            ]
        );
    }

    #[test]
    fn lists_nest() {
        let source = "- one\n  more\n\n  - inner\n- two\n\n#. a\n#. b\n\n3) c\n\nA. Einstein wrote\nthis.\n\nterm\n   meaning\n\n:Author: Me\n";
        assert_eq!(
            show(source),
            [
                "1 • one more",
                "2 • inner",
                "1 • two",
                "1 1. a",
                "1 2. b",
                "1 3) c",
                "0 A. Einstein wrote this.",
                "0 term",
                "2 meaning",
                "0 Author: Me"
            ]
        );
    }

    #[test]
    fn code_and_directives() {
        let source = "Run::\n\n    a\n      b\n\n.. code-block:: rust\n   :linenos:\n\n   fn a() {}\n\n.. note:: Careful\n   here.\n\n.. a comment\n\n.. _target: https://x.y\n\n.. image:: a.png\n   :alt: A cat\n\n.. toctree::\n\n   intro\n\n  quoted\n";
        assert_eq!(
            show(source),
            [
                "0 Run:",
                "code a\n  b",
                "code fn a() {}",
                "0> Note",
                "0> Careful here.",
                "0 [image] A cat",
                "code .. toctree::\n\n   intro\n\n  quoted",
            ]
        );
        assert_eq!(show("- ::\n\n     x\n"), ["1 • ", "code x"]);
    }

    #[test]
    fn tables() {
        let grid = "+---+----+\n| a | b  |\n+===+====+\n| 1 | é  |\n|   | 3  |\n+---+----+\n";
        assert_eq!(show(grid), ["head a|b", "row 1|é 3"]);
        let merged = "+---+---+\n| a     |\n+---+---+\n";
        assert!(show(merged)[0].starts_with("code "));
        let simple =
            "===  =====\nA    B\n===  =====\n1    one\n     more\n2    two\n===  =====\n\nend";
        assert_eq!(
            show(simple),
            ["head A|B", "row 1|one more", "row 2|two", "0 end"]
        );
    }

    #[test]
    fn inline_markup() {
        let (text, spans) = styled(
            "a **b** *c* ``d*`` `e <http://f>`_ :func:`g` h_ [1]_ 2 * 3 * 4 snake_case \\*i\\* https://j.k/l_m.",
        );
        assert_eq!(
            text,
            "a b c d* e g h [1] 2 * 3 * 4 snake_case *i* https://j.k/l_m."
        );
        let names: Vec<_> = spans.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(
            names,
            ["b", "c", "d*", "e", "g", "h", "[1]", "https://j.k/l_m"]
        );
        assert!(spans[0].1.bold && spans[1].1.italic && spans[2].1.code);
        assert!(spans[3].1.link && spans[4].1.code && spans[5].1.link);
    }

    #[test]
    fn odd_input_is_fast_and_never_panics() {
        let deep: String = (0..1500).map(|n| " ".repeat(n) + "- x\n").collect();
        let sources = [
            deep,
            "*a ".repeat(10_000),
            ":a".repeat(40_000),
            "= =\nx\n\n".repeat(10_000),
            "`é <".repeat(10_000),
            "..\n.. \n::\n+-\n+\n|\n-\n:a:\n.. [\n.. []\n.. ::\n.. é::\n__\n\\".into(),
            "é\n=\n\n+é+\n+-+-\n\n* é\n é\n".into(),
        ];
        for (ix, source) in sources.iter().enumerate() {
            let start = std::time::Instant::now();
            rst(source);
            assert!(start.elapsed().as_secs() < 30, "source {ix}");
            // Any cut must be fine too, as long previews are cut off.
            for end in (0..source.len().min(80)).filter(|&e| source.is_char_boundary(e)) {
                rst(&source[..end]);
            }
        }
    }
}
