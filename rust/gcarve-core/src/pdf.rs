//! PDF / Illustrator (.ai, which is PDF inside) vector import: the paths drawn on the file's pages, in inches, Y up.
//! What sign shops get from customers.
//!
//! How it reads a file: every `N G obj` in the file (and inside compressed object streams) is collected; each
//! `/Type /Page` gives its content streams and its XObjects; the content is interpreted (paths, transforms, and
//! `Do` into form XObjects with their matrix, which is how transparency / blend groups and Illustrator layers are
//! stored). Pages sit side by side. Files with no page objects to be found fall back to reading every text-like
//! stream as content (`loose_streams`).
//!
//! ponytail: no encryption, no cross-reference parsing (objects are found by scanning, the newest copy of a number
//! wins), no fonts (live text comes in as editable text in the app's own font, see `Reader::show`), no images, clip paths ignored (clipped artwork comes in whole), patterns
//! and shadings skipped. A real xref / incremental-update reader when a customer file needs it.

use std::collections::HashMap;

use crate::geom::{bounds, pt, Affine, Builder, Contour, Rect};
use crate::svg::{ImportResult, ImportText};

const MAX_STREAM: usize = 64 << 20; // decoded bytes per stream
const MAX_DEPTH: usize = 12; // forms inside forms
const MAX_INFLATED: usize = 512 << 20; // decoded bytes per file
const MAX_VISITS: usize = 100_000; // content streams read per file (a form that draws itself many times fans out)

fn find(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    s.get(from..)?.windows(pat.len()).position(|w| w == pat).map(|i| i + from)
}

struct Obj {
    dict: String,
    /// decoded stream data (None: no stream, or a filter this reader doesn't decode)
    stream: Option<Vec<u8>>,
}

fn inflate(dict: &str, raw: &[u8]) -> Option<Vec<u8>> {
    if dict.contains("/FlateDecode") {
        miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(raw, MAX_STREAM).ok()
    } else if dict.contains("/Filter") {
        None
    } else {
        Some(raw.to_vec())
    }
}

/// Every object in the file by number, including the ones packed into object streams.
fn objects(pdf: &[u8]) -> HashMap<u32, Obj> {
    let mut out: HashMap<u32, Obj> = HashMap::new();
    let mut i = 0;
    let mut budget = MAX_INFLATED;
    while let Some(at) = find(pdf, i, b" obj") {
        i = at + 4;
        // "<num> <gen> obj": walk back over the generation and the number
        let head = &pdf[at.saturating_sub(24)..at];
        let text = String::from_utf8_lossy(head);
        let mut parts = text.split_ascii_whitespace().rev();
        let (Some(gen), Some(num)) = (parts.next(), parts.next()) else { continue };
        let (Ok(_), Ok(num)) = (gen.parse::<u32>(), num.trim_start_matches(|c: char| !c.is_ascii_digit()).parse::<u32>()) else { continue };
        let end = find(pdf, i, b"endobj").unwrap_or(pdf.len());
        let body = &pdf[i..end];
        let (dict_end, stream) = match find(body, 0, b"stream") {
            Some(s) if body.get(s + 6) == Some(&b'\n') || body.get(s + 6..s + 8) == Some(b"\r\n") => {
                let d = s + 6 + if body[s + 6] == b'\r' { 2 } else { 1 };
                // the stream may itself contain "endobj": its end is "endstream", searched in the whole file
                let abs = i + d;
                let e = find(pdf, abs, b"endstream").unwrap_or(pdf.len());
                i = e;
                (s, Some(&pdf[abs..e]))
            }
            _ => (body.len(), None),
        };
        let dict = String::from_utf8_lossy(&body[..dict_end]).into_owned();
        let stream = stream.and_then(|raw| inflate(&dict, raw)).filter(|s| s.len() <= budget);
        budget -= stream.as_ref().map_or(0, Vec::len);
        out.insert(num, Obj { dict, stream });
    }
    // object streams: "<num> <offset>" pairs, then the objects themselves from /First on
    let packed: Vec<(usize, usize, Vec<u8>)> = out
        .values()
        .filter(|o| o.dict.contains("/ObjStm"))
        .filter_map(|o| Some((number_after(&o.dict, "/N")? as usize, number_after(&o.dict, "/First")? as usize, o.stream.clone()?)))
        .collect();
    for (n, first, data) in packed {
        let head = String::from_utf8_lossy(&data[..first.min(data.len())]).into_owned();
        let nums: Vec<usize> = head.split_ascii_whitespace().filter_map(|t| t.parse().ok()).collect();
        for k in 0..n.min(nums.len() / 2) {
            let (num, from) = (nums[2 * k] as u32, first + nums[2 * k + 1]);
            let to = if k + 1 < nums.len() / 2 { first + nums[2 * k + 3] } else { data.len() };
            if from < to && to <= data.len() {
                out.entry(num).or_insert(Obj { dict: String::from_utf8_lossy(&data[from..to]).into_owned(), stream: None });
            }
        }
    }
    out
}

/// The raw text of the value after `/Key` in a dictionary: a number, a name, "N G R", `[...]` or `<<...>>`.
fn value_after<'a>(dict: &'a str, key: &str) -> Option<&'a str> {
    let b = dict.as_bytes();
    let mut from = 0;
    loop {
        let at = dict[from..].find(key)? + from;
        from = at + key.len();
        // the key must end here ("/Type" must not match "/TypeX")
        if b.get(from).is_some_and(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        let rest = dict[from..].trim_start();
        let start = dict.len() - rest.len();
        let r = rest.as_bytes();
        let len = match r.first()? {
            b'[' => r.iter().position(|&c| c == b']')? + 1,
            b'<' if r.get(1) == Some(&b'<') => {
                let (mut depth, mut k) = (0, 0);
                while k + 1 < r.len() {
                    if &r[k..k + 2] == b"<<" {
                        depth += 1;
                        k += 2;
                    } else if &r[k..k + 2] == b">>" {
                        depth -= 1;
                        k += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        k += 1;
                    }
                }
                k
            }
            // up to the next key or the end of the dictionary: "12 0 R", "/Name", "3.5"
            _ => r.iter().skip(1).position(|&c| c == b'/' || c == b'>').map_or(r.len(), |p| p + 1),
        };
        return Some(dict[start..start + len].trim());
    }
}

fn number_after(dict: &str, key: &str) -> Option<f64> {
    value_after(dict, key)?.split_ascii_whitespace().next()?.parse().ok()
}

/// The numbers in "[a b c d]".
fn numbers(value: &str) -> Vec<f64> {
    value.trim_matches(|c| c == '[' || c == ']').split_ascii_whitespace().filter_map(|t| t.parse().ok()).collect()
}

/// Object numbers referenced in a value: "12 0 R" or "[3 0 R 4 0 R]".
fn refs(value: &str) -> Vec<u32> {
    let t: Vec<&str> = value.trim_matches(|c| c == '[' || c == ']').split_ascii_whitespace().collect();
    (2..t.len()).filter(|&k| t[k].starts_with('R')).filter_map(|k| t[k - 2].parse().ok()).collect()
}

/// A dictionary value that may be inline or a reference: the dictionary text itself.
fn resolve<'a>(objs: &'a HashMap<u32, Obj>, value: &'a str) -> &'a str {
    if value.starts_with("<<") {
        return value;
    }
    refs(value).first().and_then(|n| objs.get(n)).map_or("", |o| o.dict.as_str())
}

/// Name → object number of the XObjects a page or form may draw.
fn xobjects(objs: &HashMap<u32, Obj>, dict: &str) -> HashMap<String, u32> {
    resources(objs, dict, "/XObject")
}

/// Name → object number of one kind of resource ("/XObject", "/Font") of a page or form.
fn resources(objs: &HashMap<u32, Obj>, dict: &str, kind: &str) -> HashMap<String, u32> {
    let mut out = HashMap::new();
    let Some(res) = value_after(dict, "/Resources") else { return out };
    let res = resolve(objs, res);
    let Some(x) = value_after(res, kind) else { return out };
    let x = resolve(objs, x);
    // "/Name 12 0 R" entries (names may touch the next token: "/G1 5 0 R/G2 6 0 R")
    let spaced = x.replace('/', " /").replace("<<", " ").replace(">>", " ");
    let t: Vec<&str> = spaced.split_ascii_whitespace().collect();
    for k in 0..t.len() {
        if t[k].starts_with('/') && t.get(k + 3).is_some_and(|r| r.starts_with('R')) {
            if let Ok(n) = t[k + 1].parse() {
                out.insert(t[k][1..].to_string(), n);
            }
        }
    }
    out
}

struct Reader<'a> {
    objs: &'a HashMap<u32, Obj>,
    /// every XObject name in the file: used when a page's own resources can't be followed (inherited ones)
    any: HashMap<String, u32>,
    out: Vec<Contour>,
    visits: usize,
    /// live text met so far: anchor and height still in points
    texts: Vec<ImportText>,
    /// the fonts of the page or form being read (resource name → object), and each font's code table once read
    fonts: HashMap<String, u32>,
    codes: HashMap<u32, Option<Codes>>,
}

/// How a font's string bytes become text: bytes per code, and code → text from its /ToUnicode table (empty = the
/// bytes are Latin-1 text already).
struct Codes {
    bytes: usize,
    map: HashMap<u32, String>,
}

/// The hex strings ("<0041>") in a piece of a CMap, as their bytes.
fn hexes(s: &str) -> Vec<Vec<u8>> {
    s.split('<').skip(1).filter_map(|t| t.split('>').next()).map(unhex).collect()
}

fn unhex(t: &str) -> Vec<u8> {
    let d: Vec<u8> = t.bytes().filter_map(|c| (c as char).to_digit(16).map(|v| v as u8)).collect();
    d.chunks(2).map(|c| c[0] << 4 | c.get(1).copied().unwrap_or(0)).collect()
}

fn code(b: &[u8]) -> u32 {
    b.iter().take(4).fold(0, |v, c| v << 8 | u32::from(*c))
}

fn utf16(b: &[u8]) -> String {
    String::from_utf16_lossy(&b.chunks(2).map(|c| u16::from(c[0]) << 8 | u16::from(c.get(1).copied().unwrap_or(0))).collect::<Vec<_>>())
}

/// A font's /ToUnicode CMap: `bfchar` pairs and `bfrange` runs (to one start value or a list).
fn cmap(text: &str) -> Codes {
    let mut c = Codes { bytes: 1, map: HashMap::new() };
    for part in text.split("beginbfchar").skip(1) {
        let h = hexes(part.split("endbfchar").next().unwrap_or(""));
        for p in h.chunks(2).filter(|p| p.len() == 2) {
            c.bytes = p[0].len().clamp(1, 2);
            c.map.insert(code(&p[0]), utf16(&p[1]));
        }
    }
    for part in text.split("beginbfrange").skip(1) {
        for line in part.split("endbfrange").next().unwrap_or("").lines() {
            let h = hexes(line);
            if h.len() < 3 {
                continue;
            }
            c.bytes = h[0].len().clamp(1, 2);
            let (lo, hi) = (code(&h[0]), code(&h[1]).min(code(&h[0]) + 4096));
            for k in lo..=hi {
                let to = if line.contains('[') {
                    h.get(2 + (k - lo) as usize).map(|b| utf16(b))
                } else {
                    let first = utf16(&h[2]);
                    let mut ch: Vec<char> = first.chars().collect();
                    ch.pop().and_then(|l| char::from_u32(l as u32 + (k - lo))).map(|l| ch.iter().chain([&l]).collect())
                };
                if let Some(t) = to {
                    c.map.insert(k, t);
                }
            }
        }
    }
    c
}

/// The text matrix state inside BT … ET.
#[derive(Clone, Copy, Default)]
struct TextState {
    tm: Affine,
    line: Affine,
    size: f64,
    lead: f64,
    font: u32,
    /// the text item this block is still writing on (index into `Reader::texts`) and where the next letter of it
    /// is expected (points, page space)
    run: Option<(usize, crate::geom::Pt)>,
}

impl Reader<'_> {
    /// One shown string (Tj / TJ / ' / "): decoded with its font's table and kept as text at the place the text
    /// matrix gives it. The font itself is not read: the app sets the words in its own font at that height, so
    /// widths differ. Strings that carry on along the same line (word by word, letter by letter) join into one
    /// text. ponytail: widths are guessed at half the size a letter; the font's /Widths if joined lines come out
    /// with wrong spaces.
    fn show(&mut self, parts: &[Option<Vec<u8>>], ctm: &Affine, t: &mut TextState) {
        let objs = self.objs;
        let codes = self.codes.entry(t.font).or_insert_with(|| {
            // a font the resources don't name (damaged or inherited): plain text is still read
            let Some(dict) = objs.get(&t.font).map(|o| &o.dict) else { return Some(Codes { bytes: 1, map: HashMap::new() }) };
            match value_after(dict, "/ToUnicode").map(refs).and_then(|r| objs.get(r.first()?)).and_then(|o| o.stream.as_deref()) {
                Some(data) => Some(cmap(&String::from_utf8_lossy(data))),
                // two-byte glyph numbers with no table to text: nothing readable
                None if dict.contains("/Type0") || dict.contains("Identity") => None,
                None => Some(Codes { bytes: 1, map: HashMap::new() }),
            }
        });
        let Some(codes) = codes else { return };
        let mut text = String::new();
        for p in parts {
            match p {
                None => text.push(' '),
                // no table: Latin-1 text, unless the bytes are plainly glyph numbers
                Some(b) if codes.map.is_empty() => {
                    if b.iter().any(|c| *c < 0x20 || (0x7f..0xa0).contains(c)) {
                        return;
                    }
                    text.extend(b.iter().map(|c| *c as char));
                }
                Some(b) => text.extend(b.chunks(codes.bytes).filter_map(|c| codes.map.get(&code(c)).map(String::as_str))),
            }
        }
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        let m = ctm.then(&t.tm);
        let (at, along, up) = (m.apply(pt(0.0, 0.0)), m.apply(pt(1.0, 0.0)), m.apply(pt(0.0, 1.0)));
        let size = t.size.abs() * (up.x - at.x).hypot(up.y - at.y);
        let angle = (along.y - at.y).atan2(along.x - at.x).to_degrees();
        // the matrix moves on by the string's guessed width
        let n = text.chars().count() as f64;
        t.tm = t.tm.then(&Affine { e: 0.5 * t.size * n, ..Default::default() });
        let next = ctm.then(&t.tm).apply(pt(0.0, 0.0));
        if text.trim().is_empty() || !(0.5..=20_000.0).contains(&size) || self.texts.len() >= 5000 {
            return;
        }
        // carrying on along the line of the text before: one text
        if let Some((k, want)) = t.run {
            let prev = &mut self.texts[k];
            let (dir, dx, dy) = (prev.angle.to_radians(), at.x - want.x, at.y - want.y);
            let (fwd, off) = (dx * dir.cos() + dy * dir.sin(), dy * dir.cos() - dx * dir.sin());
            if (prev.height / 0.72 - size).abs() < 0.02 * size && (prev.angle - angle).abs() < 0.5 && off.abs() < 0.2 * size && fwd > -0.7 * size * prev.text.chars().count() as f64 {
                if fwd > size && !prev.text.ends_with(' ') && !text.starts_with(' ') {
                    prev.text.push(' ');
                }
                prev.text += &text;
                t.run = Some((k, next));
                return;
            }
        }
        t.run = Some((self.texts.len(), next));
        self.texts.push(ImportText { text, at, height: size * 0.72, layer: String::new(), anchor: 0, valign: 0, angle });
    }

    /// Paths painted by one content stream; `ctm` = the transform in force, `names` = its XObjects.
    fn content(&mut self, s: &[u8], mut ctm: Affine, names: &HashMap<String, u32>, depth: usize) {
        self.visits += 1;
        if self.visits > MAX_VISITS {
            return;
        }
        let mut stack: Vec<Affine> = Vec::new();
        let mut nums: Vec<f64> = Vec::new();
        let mut name = String::new(); // the last /Name operand (for Do)
        let mut path: Vec<Contour> = Vec::new(); // finished subpaths of the current path
        let mut b = Builder::default();
        let mut open = false; // b holds a subpath
        let mut in_text = false;
        let mut ts = TextState::default();
        // string operands since the last operator (None = a wide gap inside a TJ array: a space)
        let mut strs: Vec<Option<Vec<u8>>> = Vec::new();
        let mut i = 0;
        let delim = |c: u8| c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%');
        while i < s.len() {
            let c = s[i];
            match c {
                _ if c.is_ascii_whitespace() => i += 1,
                b'%' => i = find(s, i, b"\n").unwrap_or(s.len()),
                b'(' => {
                    // string: balanced parentheses, backslash escapes
                    let mut level = 0;
                    let mut bytes = Vec::new();
                    while i < s.len() {
                        let mut keep = level > 0;
                        match s[i] {
                            b'\\' => {
                                i += 1;
                                match s.get(i) {
                                    Some(d @ b'0'..=b'7') => {
                                        // up to three octal digits
                                        let mut v = u32::from(d - b'0');
                                        while let Some(d @ b'0'..=b'7') = s.get(i + 1).filter(|_| v < 32) {
                                            v = v * 8 + u32::from(d - b'0');
                                            i += 1;
                                        }
                                        bytes.push(v as u8);
                                    }
                                    Some(b'n') => bytes.push(b'\n'),
                                    Some(b'r' | b'\n' | b'\r' | b'b' | b'f') => {}
                                    Some(b't') => bytes.push(b' '),
                                    Some(c) => bytes.push(*c),
                                    None => {}
                                }
                                keep = false;
                            }
                            b'(' => level += 1,
                            b')' => {
                                level -= 1;
                                keep = level > 0;
                            }
                            _ => {}
                        }
                        if keep && bytes.len() < 4096 {
                            bytes.push(s[i]);
                        }
                        i += 1;
                        if level == 0 {
                            break;
                        }
                    }
                    if in_text && strs.len() < 512 {
                        strs.push(Some(bytes));
                    }
                    nums.clear();
                }
                // PostScript procedures (EPS prologs): skipped whole, never run
                b'{' => {
                    let mut level = 0;
                    while i < s.len() {
                        match s[i] {
                            b'{' => level += 1,
                            b'}' => level -= 1,
                            _ => {}
                        }
                        i += 1;
                        if level == 0 {
                            break;
                        }
                    }
                    nums.clear();
                }
                // array brackets keep their numbers (EPS `[1 0 0 1 0 0] concat`)
                b'[' | b']' => i += 1,
                // (a stray ')' too: it is a delimiter, so the token branch below would never move past it)
                // a hex string of shown text: <0048 0065>
                b'<' if in_text && s.get(i + 1) != Some(&b'<') => {
                    let end = find(s, i, b">").unwrap_or(s.len());
                    if strs.len() < 512 {
                        strs.push(Some(unhex(&String::from_utf8_lossy(&s[i + 1..end.min(i + 8192)]))));
                    }
                    i = (end + 1).min(s.len());
                    nums.clear();
                }
                b')' | b'<' | b'>' | b'}' => {
                    i += 1;
                    nums.clear();
                }
                b'/' => {
                    let start = i + 1;
                    i += 1;
                    while i < s.len() && !delim(s[i]) {
                        i += 1;
                    }
                    name = String::from_utf8_lossy(&s[start..i]).into_owned();
                }
                _ => {
                    let start = i;
                    while i < s.len() && !delim(s[i]) {
                        i += 1;
                    }
                    let tok = &s[start..i];
                    if let Some(v) = std::str::from_utf8(tok).ok().and_then(|t| t.parse::<f64>().ok()) {
                        if nums.len() < 64 {
                            nums.push(v);
                        }
                        // inside a TJ array a big step back to the right is a word space
                        if in_text && v < -200.0 && matches!(strs.last(), Some(Some(_))) {
                            strs.push(None);
                        }
                        continue;
                    }
                    let n = nums.len();
                    let p = |k: usize| ctm.apply(pt(nums[k], nums[k + 1]));
                    let end_sub = |b: &mut Builder, open: &mut bool, path: &mut Vec<Contour>, close: bool| {
                        if std::mem::take(open) {
                            if close {
                                b.close();
                            }
                            if b.c.nodes.len() > 1 {
                                path.push(std::mem::take(&mut b.c));
                            }
                        }
                    };
                    // EPS: PostScript's names (and Illustrator's / Affinity's short ones) for the same operators
                    let tok: &[u8] = match tok {
                        b"moveto" | b"mo" => b"m",
                        b"lineto" | b"li" => b"l",
                        b"curveto" | b"cv" => b"c",
                        b"closepath" | b"cp" => b"h",
                        b"stroke" | b"@" => b"S",
                        b"fill" | b"eofill" | b"ef" => b"f",
                        b"gsave" | b"pgsv" => b"q",
                        b"grestore" | b"pgrs" => b"Q",
                        b"newpath" | b"np" | b"clip" | b"eoclip" | b"clp" => b"n",
                        b"concat" | b"ct" => b"cm",
                        t => t,
                    };
                    match tok {
                        b"BT" => {
                            in_text = true;
                            ts = TextState { size: ts.size, lead: ts.lead, font: ts.font, ..Default::default() };
                        }
                        b"translate" if n >= 2 => ctm = ctm.then(&Affine { a: 1.0, d: 1.0, e: nums[n - 2], f: nums[n - 1], ..Default::default() }),
                        b"scale" if n >= 2 => ctm = ctm.then(&Affine { a: nums[n - 2], d: nums[n - 1], ..Default::default() }),
                        b"ET" => in_text = false,
                        _ if in_text => {
                            let shift = |t: &mut TextState, x: f64, y: f64| {
                                t.line = t.line.then(&Affine { e: x, f: y, ..Default::default() });
                                t.tm = t.line;
                            };
                            match tok {
                                b"Tf" if n >= 1 => {
                                    ts.size = nums[n - 1];
                                    ts.font = self.fonts.get(&name).copied().unwrap_or(0);
                                }
                                b"TL" if n >= 1 => ts.lead = nums[n - 1],
                                b"Td" if n >= 2 => shift(&mut ts, nums[n - 2], nums[n - 1]),
                                b"TD" if n >= 2 => {
                                    ts.lead = -nums[n - 1];
                                    shift(&mut ts, nums[n - 2], nums[n - 1]);
                                }
                                b"Tm" if n >= 6 => {
                                    ts.line = Affine { a: nums[n - 6], b: nums[n - 5], c: nums[n - 4], d: nums[n - 3], e: nums[n - 2], f: nums[n - 1] };
                                    ts.tm = ts.line;
                                }
                                b"T*" => {
                                    let down = -ts.lead;
                                    shift(&mut ts, 0.0, down);
                                }
                                b"Tj" | b"TJ" => self.show(&strs, &ctm, &mut ts),
                                b"'" | b"\"" => {
                                    let down = -ts.lead;
                                    shift(&mut ts, 0.0, down);
                                    self.show(&strs, &ctm, &mut ts);
                                }
                                _ => {}
                            }
                            strs.clear();
                        }
                        b"q" => stack.push(ctm),
                        b"Q" => ctm = stack.pop().unwrap_or(ctm),
                        b"cm" if n >= 6 => {
                            let m = Affine { a: nums[n - 6], b: nums[n - 5], c: nums[n - 4], d: nums[n - 3], e: nums[n - 2], f: nums[n - 1] };
                            ctm = ctm.then(&m); // (ctm × m: the new matrix applies first, then what was in force)
                        }
                        b"m" if n >= 2 => {
                            end_sub(&mut b, &mut open, &mut path, false);
                            b.start(p(n - 2));
                            open = true;
                        }
                        b"l" if n >= 2 && open => b.line(p(n - 2)),
                        b"c" if n >= 6 && open => b.cubic(p(n - 6), p(n - 4), p(n - 2)),
                        b"v" if n >= 4 && open => {
                            let cur = b.cur();
                            b.cubic(cur, p(n - 4), p(n - 2));
                        }
                        b"y" if n >= 4 && open => b.cubic(p(n - 4), p(n - 2), p(n - 2)),
                        b"h" => end_sub(&mut b, &mut open, &mut path, true),
                        b"re" if n >= 4 => {
                            end_sub(&mut b, &mut open, &mut path, false);
                            let (x, y, w, h) = (nums[n - 4], nums[n - 3], nums[n - 2], nums[n - 1]);
                            b.start(ctm.apply(pt(x, y)));
                            for q in [pt(x + w, y), pt(x + w, y + h), pt(x, y + h)] {
                                b.line(ctm.apply(q));
                            }
                            b.close();
                            path.push(std::mem::take(&mut b.c));
                        }
                        // painted: stroked paths keep open ends, filled ones are closed shapes
                        b"S" | b"s" | b"f" | b"F" | b"f*" | b"B" | b"B*" | b"b" | b"b*" => {
                            let fills = !matches!(tok, b"S");
                            end_sub(&mut b, &mut open, &mut path, fills);
                            for mut c in path.drain(..) {
                                c.closed |= fills && c.nodes.len() > 2;
                                self.out.push(c);
                            }
                        }
                        b"n" => {
                            // clip path only: not artwork
                            open = false;
                            path.clear();
                        }
                        // a form XObject: a group / layer / symbol drawn through its own matrix
                        b"Do" if depth < MAX_DEPTH => {
                            let objs = self.objs;
                            if let Some(form) = names.get(&name).or_else(|| self.any.get(&name)).and_then(|n| objs.get(n)).filter(|f| f.dict.contains("/Form")) {
                                if let Some(data) = &form.stream {
                                    let m = value_after(&form.dict, "/Matrix").map(numbers).unwrap_or_default();
                                    let fm = if m.len() == 6 { Affine { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] } } else { Affine { a: 1.0, d: 1.0, ..Default::default() } };
                                    let own = xobjects(objs, &form.dict);
                                    // a form with fonts of its own reads its text with them
                                    let fonts = resources(objs, &form.dict, "/Font");
                                    let outer = if fonts.is_empty() { None } else { Some(std::mem::replace(&mut self.fonts, fonts)) };
                                    self.content(data, ctm.then(&fm), &own, depth + 1); // the form's matrix first, then the page's
                                    if let Some(f) = outer {
                                        self.fonts = f;
                                    }
                                }
                            }
                        }
                        b"BI" => i = find(s, i, b"EI").map_or(s.len(), |e| e + 2), // inline image data
                        _ => {}
                    }
                    nums.clear();
                }
            }
        }
    }
}

/// Fallback for files whose pages can't be found: every text-like stream read as page content.
fn loose_streams(objs: &HashMap<u32, Obj>) -> Vec<&[u8]> {
    let mut nums: Vec<&u32> = objs.keys().collect();
    nums.sort();
    nums.into_iter()
        .filter_map(|n| {
            let o = &objs[n];
            let has = |k: &str| o.dict.contains(k);
            if has("/Image") || has("/Length1") || has("/FontFile") || has("/ObjStm") || has("/XRef") || has("/Metadata") {
                return None;
            }
            let data = o.stream.as_deref()?;
            // content streams are text; fonts, colour profiles and the like are binary
            let head = &data[..data.len().min(400)];
            // Illustrator's private copy of the file (PostScript, same path operators) and XML metadata are not page content
            if head.is_empty() || head.starts_with(b"%!PS") || find(head, 0, b"%%Creator").is_some() || find(head, 0, b"%AI").is_some() || head.starts_with(b"<?x") || head.starts_with(b"<x:") {
                return None;
            }
            (head.iter().filter(|b| b.is_ascii_graphic() || b.is_ascii_whitespace()).count() * 10 >= head.len() * 9).then_some(data)
        })
        .collect()
}

/// Vector paths of a PDF or .ai file. The artwork's bottom-left lands on (0, 0); pages sit side by side.
pub fn import_pdf(bytes: &[u8]) -> ImportResult {
    let mut r = ImportResult::default();
    if find(&bytes[..bytes.len().min(1024)], 0, b"%PDF-").is_none() {
        r.note = "This isn't a PDF (old Illustrator files without PDF content can't be read: save as PDF or SVG).".into();
        return r;
    }
    let objs = objects(bytes);
    let mut rd = Reader { objs: &objs, any: HashMap::new(), out: Vec::new(), visits: 0, texts: Vec::new(), fonts: HashMap::new(), codes: HashMap::new() };
    for o in objs.values() {
        rd.any.extend(xobjects(&objs, &o.dict));
    }
    // pages in object order (the order they were written in), each shifted right of the one before
    let is_page = |o: &Obj| value_after(&o.dict, "/Type").is_some_and(|t| t.trim_start_matches('/').split_ascii_whitespace().next() == Some("Page"));
    let mut pages: Vec<&u32> = objs.iter().filter(|(_, o)| is_page(o)).map(|(n, _)| n).collect();
    pages.sort();
    let identity = Affine { a: 1.0, d: 1.0, ..Default::default() };
    let mut x = 0.0;
    for n in &pages {
        let page = &objs[*n];
        let names = xobjects(&objs, &page.dict);
        let before = rd.out.len() + rd.texts.len();
        rd.fonts = resources(&objs, &page.dict, "/Font");
        for c in value_after(&page.dict, "/Contents").map(refs).unwrap_or_default() {
            if let Some(data) = objs.get(&c).and_then(|o| o.stream.as_deref()) {
                rd.content(data, Affine { e: x, ..identity }, &names, 0);
            }
        }
        if rd.out.len() + rd.texts.len() > before {
            let w = value_after(&page.dict, "/MediaBox").map(numbers).filter(|m| m.len() == 4).map_or(612.0, |m| (m[2] - m[0]).abs());
            x += w + 72.0;
        }
    }
    if rd.out.is_empty() && rd.texts.is_empty() {
        for s in loose_streams(&objs) {
            rd.content(s, identity, &HashMap::new(), 0);
        }
    }
    let texts = std::mem::take(&mut rd.texts);
    finish(rd.out, texts, if find(bytes, 0, b"/Encrypt").is_some() { "The PDF is password-protected." } else { "No vector paths found (the file may hold only pictures or live text: convert text to outlines and save again)." })
}

/// EPS (Illustrator, Affinity, CorelDRAW exports; the DOS-binary kind with a preview picture too): the page's
/// PostScript read with the PDF content reader, which knows PostScript's operator names.
///
/// ponytail: no PostScript interpreter, so artwork drawn by procedures the file defines itself (old Illustrator 3
/// files, some CorelDRAW ones) or shown with `show` / images is not read: save as PDF or SVG for those.
pub fn import_eps(bytes: &[u8]) -> ImportResult {
    // DOS EPS binary header: C5 D0 D3 C6, PostScript offset, length
    let ps = if bytes.starts_with(&[0xC5, 0xD0, 0xD3, 0xC6]) && bytes.len() >= 12 {
        let at = |k: usize| u32::from_le_bytes(bytes[k..k + 4].try_into().unwrap()) as usize;
        bytes.get(at(4)..at(4).saturating_add(at(8)).min(bytes.len())).unwrap_or_default()
    } else {
        bytes
    };
    if !ps.starts_with(b"%!PS") {
        return ImportResult { note: "This isn't an EPS file.".into(), ..Default::default() };
    }
    // the page: after the prolog / setup, before the trailer and Illustrator's private copy (the same drawing again)
    let start = [&b"%%EndSetup"[..], b"%%EndProlog"].iter().filter_map(|k| find(ps, 0, k)).max().unwrap_or(0);
    let end = [&b"%%PageTrailer"[..], b"%%Trailer", b"%AI9_PrivateDataBegin"].iter().filter_map(|k| find(ps, start, k)).min().unwrap_or(ps.len());
    // XMP metadata (base64 thumbnails could read as operators) cut out
    let mut body = Vec::with_capacity(end - start);
    let mut i = start;
    while i < end {
        match find(&ps[..end], i, b"<?xpacket begin") {
            Some(a) => {
                body.extend_from_slice(&ps[i..a]);
                i = find(&ps[..end], a, b"<?xpacket end").map_or(end, |e| e + 13);
            }
            None => {
                body.extend_from_slice(&ps[i..end]);
                i = end;
            }
        }
    }
    let objs = HashMap::new();
    let mut rd = Reader { objs: &objs, any: HashMap::new(), out: Vec::new(), visits: 0, texts: Vec::new(), fonts: HashMap::new(), codes: HashMap::new() };
    rd.content(&body, Affine { a: 1.0, d: 1.0, ..Default::default() }, &HashMap::new(), 0);
    finish(rd.out, Vec::new(), "No vector paths found (the file may hold only pictures or live text, or draw with its own procedures: save as PDF or SVG and open that).")
}

/// Painted paths (points) → the import: duplicates dropped, inches, artwork's corner at 0, 0.
fn finish(mut paths: Vec<Contour>, mut texts: Vec<ImportText>, empty: &str) -> ImportResult {
    let mut r = ImportResult::default();
    // identical paths drawn twice (fill, then stroke) count once
    let mut seen = std::collections::HashSet::new();
    paths.retain(|c| seen.insert(c.nodes.iter().flat_map(|n| [(n.p.x * 100.0).round() as i64, (n.p.y * 100.0).round() as i64]).chain([i64::from(c.closed)]).collect::<Vec<_>>()));
    if paths.is_empty() && texts.is_empty() {
        r.note = empty.into();
        return r;
    }
    let mut bb = Rect::default();
    for c in &paths {
        bb.add_rect(&bounds(c));
    }
    for t in &texts {
        bb.add(t.at);
        bb.add(pt(t.at.x, t.at.y + t.height));
    }
    // points to inches, artwork's corner to the origin
    let m = Affine { a: 1.0 / 72.0, d: 1.0 / 72.0, e: -bb.x0 / 72.0, f: -bb.y0 / 72.0, ..Default::default() };
    r.contours = paths.iter().map(|c| crate::geom::transformed(c, &m)).collect();
    r.layers = vec![String::new(); r.contours.len()];
    for t in &mut texts {
        (t.at, t.height) = (m.apply(t.at), t.height / 72.0);
    }
    r.note = if texts.is_empty() {
        format!("{:.2} × {:.2} in of artwork; live text and pictures are not imported", bb.w() / 72.0, bb.h() / 72.0)
    } else {
        format!("{:.2} × {:.2} in of artwork; {} text(s) came in as editable text in GCarve's font (the file's fonts are not read); pictures are not imported", bb.w() / 72.0, bb.h() / 72.0, texts.len())
    };
    r.texts = texts;
    r
}

/// File › Export Vectors › PDF (VCarve "PDF Export"): one page the size of the board, inches → points, every
/// vector a black hairline stroke with its curves kept. Layers are not written (a PDF viewer has no use for them).
pub fn export_pdf(items: &[(&Contour, &str)], w: f64, h: f64) -> Vec<u8> {
    let n = |v: f64| { let s = format!("{:.3}", v * 72.0); s.trim_end_matches('0').trim_end_matches('.').to_string() };
    let p = |q: crate::geom::Pt| format!("{} {}", n(q.x), n(q.y));
    let mut content = String::from("0 0 0 RG 0.5 w 1 J 1 j\n");
    for (c, _) in items {
        if c.nodes.is_empty() {
            continue;
        }
        content += &format!("{} m\n", p(c.nodes[0].p));
        for i in 0..crate::geom::seg_count(c) {
            let s = crate::geom::segment(c, i);
            content += &if s.curve { format!("{} {} {} c\n", p(s.c1), p(s.c2), p(s.p1)) } else { format!("{} l\n", p(s.p1)) };
        }
        content += if c.closed { "h S\n" } else { "S\n" };
    }
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {} {}] /Contents 4 0 R /Resources << >> >>", n(w), n(h)),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (k, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{o}\nendobj\n", k + 1).bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).bytes());
    for o in offsets {
        out.extend(format!("{o:010} 00000 n \n").bytes());
    }
    out.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).bytes());
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn exported_pdf_reads_back_with_its_curves() {
        use crate::geom::{make_ellipse, make_polyline, make_rect};
        let (rect, circle, line) = (make_rect(1.0, 1.0, 3.0, 2.0), make_ellipse(6.0, 4.0, 1.5, 1.5), make_polyline(&[pt(1.0, 0.5), pt(2.0, 5.0)], false));
        let pdf = super::export_pdf(&[(&rect, ""), (&circle, ""), (&line, "")], 12.0, 8.0);
        let back = super::import_pdf(&pdf);
        assert_eq!(back.contours.len(), 3, "{}", back.note);
        // the import puts the artwork corner at 0,0: sizes and gaps stay
        let b: Vec<_> = back.contours.iter().map(bounds).collect();
        assert!(((b[0].x1 - b[0].x0) - 2.0).abs() < 0.002 && ((b[1].x1 - b[1].x0) - 3.0).abs() < 0.002 && ((b[1].x0 - b[0].x0) - 3.5).abs() < 0.002, "{b:?}");
        assert!(back.contours[1].nodes.iter().any(|n| n.has_out) && !back.contours[2].closed);
    }

    use super::*;

    fn pdf_with(content: &[u8], flate: bool) -> Vec<u8> {
        let body = if flate { miniz_oxide::deflate::compress_to_vec_zlib(content, 6) } else { content.to_vec() };
        let mut f = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec();
        f.extend(format!("4 0 obj\n<< /Length {}{} >>\nstream\n", body.len(), if flate { " /Filter /FlateDecode" } else { "" }).bytes());
        f.extend(&body);
        f.extend(b"\nendstream\nendobj\n5 0 obj\n<< /Subtype /Image /Length 4 >>\nstream\n0 0 m 9 9 l S\nendstream\nendobj\n%%EOF\n");
        f
    }

    #[test]
    fn reads_paths_with_transforms_from_plain_and_compressed_streams() {
        // a 1 in square at (72, 72) via `re`, a triangle inside a scaled + moved group, a stroked open curve, a clip path
        // and text that must be ignored
        let content = b"q 72 72 72 72 re f Q\nq 2 0 0 2 144 0 cm 0 0 m 36 0 l 18 36 l h B Q\n0 0 m 10 20 30 40 72 0 c S\n500 500 10 10 re W n\nBT /F1 12 Tf (m 1 2 l) Tj 5 5 m ET\n";
        for flate in [false, true] {
            let r = import_pdf(&pdf_with(content, flate));
            assert_eq!(r.contours.len(), 3, "flate {flate}: {}", r.note);
            let b: Vec<Rect> = r.contours.iter().map(bounds).collect();
            let close = |a: f64, v: f64| (a - v).abs() < 1e-9;
            // artwork spans x 0..216 pt, y 0..144 pt: nothing shifts
            assert!(close(b[0].x0, 1.0) && close(b[0].y0, 1.0) && close(b[0].x1, 2.0) && close(b[0].y1, 2.0) && r.contours[0].closed);
            assert!(close(b[1].x0, 2.0) && close(b[1].x1, 3.0) && close(b[1].y1, 1.0) && r.contours[1].closed && r.contours[1].nodes.len() == 3);
            assert!(!r.contours[2].closed && r.contours[2].nodes.len() == 2 && r.contours[2].nodes[0].has_out && r.contours[2].nodes[1].has_in);
        }
        // an Illustrator private-data stream (PostScript with the same operators) is not imported a second time
        let mut ai = pdf_with(content, true);
        let at = ai.len() - 6;
        ai.splice(at..at, b"6 0 obj\n<< /Length 60 >>\nstream\n%!PS-Adobe-3.0\n%%Creator: Adobe Illustrator\n0 0 m 500 500 l S\nendstream\nendobj\n".iter().copied());
        assert_eq!(import_pdf(&ai).contours.len(), 3);
        // nested transforms apply innermost first: move 1 in right, then (inside) scale 2x: the 36 pt square is 1 in at x = 1
        let nested = import_pdf(&pdf_with(b"0 0 1 1 re f q 1 0 0 1 72 0 cm q 2 0 0 2 0 0 cm 0 0 36 36 re f Q Q", false));
        let nb = bounds(&nested.contours[1]);
        assert!((nb.x0 - 1.0).abs() < 1e-9 && (nb.x1 - 2.0).abs() < 1e-9, "{nb:?}");
        assert!(import_pdf(b"not a pdf").contours.is_empty());
        assert!(import_pdf(&pdf_with(b"BT (hello) Tj ET", false)).note.contains("No vector paths"));
    }

    /// a page with two fonts: F1 plain, F2 two-byte codes with a /ToUnicode table
    fn pdf_text(content: &str) -> Vec<u8> {
        let cmap = "/CIDInit /ProcSet findresource begin\nbegincmap\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n2 beginbfchar\n<0003> <0020>\n<0010> <00E9>\nendbfchar\n1 beginbfrange\n<0024> <003D> <0041>\nendbfrange\nendcmap";
        let mut f = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_vec();
        f.extend(b"3 0 obj\n<< /Type /Page /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 6 0 R /F2 7 0 R >> >> >>\nendobj\n");
        f.extend(format!("4 0 obj\n<< /Length {} >>\nstream\n{content}\nendstream\nendobj\n", content.len()).bytes());
        f.extend(b"6 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n");
        f.extend(b"7 0 obj\n<< /Type /Font /Subtype /Type0 /Encoding /Identity-H /ToUnicode 8 0 R >>\nendobj\n");
        f.extend(format!("8 0 obj\n<< /Length {} >>\nstream\n{cmap}\nendstream\nendobj\n%%EOF\n", cmap.len()).bytes());
        f
    }

    #[test]
    fn live_text_comes_in_as_text_at_its_place_size_and_angle() {
        // a 1 in square; "Hello (World)" at 1 in, 2 in, 36 pt, shown in two pieces along one line; a second line a
        // TD below; two-byte text through its table ("CAFé" + a TJ gap + "BAD"); a line turned 90°
        let r = import_pdf(&pdf_text("72 72 72 72 re S\nBT /F1 36 Tf 72 144 Td (Hello \\(Wor) Tj (ld\\)) Tj 0 -40 TD (Second \\101) Tj ET\nBT /F2 18 Tf 1 0 0 1 72 300 Tm [<0026 0024 0029> <0010> -300 <0025 0024 0027>] TJ ET\nBT /F1 12 Tf 0 1 -1 0 300 72 Tm (Up) Tj ET"));
        let t = &r.texts;
        assert_eq!(t.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(), ["Hello (World)", "Second A", "CAFé BAD", "Up"], "{}", r.note);
        // the square's corner is the artwork's corner: 72 pt = 1 in off the page corner
        assert!((t[0].at.x - 0.0).abs() < 1e-6 && (t[0].at.y - 1.0).abs() < 1e-6, "{:?}", t[0].at);
        assert!((t[0].height - 0.36).abs() < 1e-6 && (t[1].at.y - (104.0 - 72.0) / 72.0).abs() < 1e-6);
        assert!((t[2].height - 0.18).abs() < 1e-6 && (t[3].angle - 90.0).abs() < 1e-6 && t[0].angle == 0.0);
        assert_eq!(r.contours.len(), 1);
        assert!(r.note.contains("4 text(s)"), "{}", r.note);
        // only text: still an import; glyph numbers with no table to text are left out
        let only = import_pdf(&pdf_text("BT /F1 12 Tf 100 100 Td (Just words) Tj ET"));
        assert!(only.contours.is_empty() && only.texts[0].text == "Just words" && only.texts[0].at.x.abs() < 1e-9);
        let bare = import_pdf(&pdf_text("BT /F1 12 Tf 10 10 Td (\\001\\002) Tj ET"));
        assert!(bare.texts.is_empty());
    }

    #[test]
    fn stray_delimiters_in_a_damaged_stream_do_not_hang() {
        // a ")" outside a string, "}" and "]" runs, binary junk: must return, not loop
        let r = import_pdf(&pdf_with(b")))) }}} ]] 0 0 m 10 10 l S ) 5 5 m 6 6 l S", false));
        assert_eq!(r.contours.len(), 2, "{}", r.note);
    }

    #[test]
    fn pages_forms_and_object_streams() {
        // Two pages. Page 1 draws a 1 in square and a form (a group) twice through different transforms; the form's own
        // /Matrix moves it 1 in up. Page 2's dictionary lives in a compressed object stream. A form is never read on
        // its own, and the second page lands to the right of the first.
        let form = b"0 0 72 72 re f";
        let p1 = b"0 0 72 72 re f\nq 1 0 0 1 144 0 cm /G1 Do Q\nq 2 0 0 2 288 0 cm /G1 Do Q\n";
        let p2 = b"0 0 36 36 re f\n";
        let packed_page = b"<< /Type /Page /MediaBox [0 0 612 792] /Contents 9 0 R >>";
        let mut packed = b"8 0 ".to_vec();
        let first = packed.len();
        packed.extend(packed_page);
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6);
        let mut f = b"%PDF-1.5\n".to_vec();
        let add = |f: &mut Vec<u8>, n: u32, dict: &str, stream: Option<&[u8]>| {
            f.extend(format!("{n} 0 obj\n{dict}\n").bytes());
            if let Some(s) = stream {
                f.extend(b"stream\n");
                f.extend(s);
                f.extend(b"\nendstream\n");
            }
            f.extend(b"endobj\n");
        };
        add(&mut f, 1, "<< /Type /Catalog /Pages 2 0 R >>", None);
        add(&mut f, 2, "<< /Type /Pages /Kids [3 0 R 8 0 R] /Count 2 >>", None);
        add(&mut f, 3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents [4 0 R] /Resources << /XObject << /G1 5 0 R >> >> >>", None);
        add(&mut f, 4, &format!("<< /Length {} >>", p1.len()), Some(p1));
        add(&mut f, 5, &format!("<< /Type /XObject /Subtype /Form /BBox [0 0 72 72] /Matrix [1 0 0 1 0 72] /Length {} >>", form.len()), Some(form));
        add(&mut f, 7, &format!("<< /Type /ObjStm /N 1 /First {first} /Filter /FlateDecode /Length {} >>", z.len()), Some(&z));
        add(&mut f, 9, &format!("<< /Length {} >>", p2.len()), Some(p2));
        f.extend(b"%%EOF\n");
        let r = import_pdf(&f);
        assert_eq!(r.contours.len(), 4, "{}", r.note);
        let b: Vec<Rect> = r.contours.iter().map(bounds).collect();
        let at = |r: &Rect, x0: f64, y0: f64, x1: f64, y1: f64| (r.x0 - x0).abs() < 1e-9 && (r.y0 - y0).abs() < 1e-9 && (r.x1 - x1).abs() < 1e-9 && (r.y1 - y1).abs() < 1e-9;
        assert!(at(&b[0], 0.0, 0.0, 1.0, 1.0), "{:?}", b[0]);
        assert!(at(&b[1], 2.0, 1.0, 3.0, 2.0), "form moved by its matrix then the page's: {:?}", b[1]);
        assert!(at(&b[2], 4.0, 2.0, 6.0, 4.0), "form scaled 2x: {:?}", b[2]);
        // page 2: 0.5 in square, one page width (8.5 in) plus an inch to the right
        assert!(at(&b[3], 9.5, 0.0, 10.0, 0.5), "{:?}", b[3]);
    }
}

#[cfg(test)]
mod survey {
    /// `GCARVE_PDF=file.pdf cargo test -p gcarve-core --lib pdf_file -- --ignored --nocapture`: what a real file gives
    #[test]
    #[ignore]
    fn pdf_file() {
        let path = std::env::var("GCARVE_PDF").expect("GCARVE_PDF");
        let bytes = std::fs::read(&path).unwrap();
        let r = if path.to_ascii_lowercase().ends_with(".eps") { super::import_eps(&bytes) } else { super::import_pdf(&bytes) };
        println!("{}: {} paths; {}", path, r.contours.len(), r.note);
        for t in &r.texts {
            println!("  text {:?} at {:.3}, {:.3} height {:.3} angle {:.1}", t.text, t.at.x, t.at.y, t.height, t.angle);
        }
        for c in r.contours.iter().take(12) {
            let b = crate::geom::bounds(c);
            println!("  {} nodes {} x {:.3}..{:.3} y {:.3}..{:.3}", c.nodes.len(), if c.closed { "closed" } else { "open" }, b.x0, b.x1, b.y0, b.y1);
        }
    }

    #[test]
    fn eps_reads_illustrator_and_postscript_names_and_skips_the_rest() {
        // Illustrator's short names under a flip, PostScript's long ones, a clip, a procedure in the prolog, an XMP
        // packet whose text looks like operators, and the private copy after the trailer: two shapes only
        let eps = b"%!PS-Adobe-3.0 EPSF-3.0\n/x { 0 0 moveto 9 9 lineto stroke } def\n%%EndProlog\n<?xpacket begin=''?> 1 2 moveto 3 4 lineto stroke <?xpacket end='w'?>\n\
1 -1 scale 0 -144 translate\npgsv [1 0 0 1 0 0 ]ct\n0 0 mo 0 144 li 144 144 li cp clp\n0 0 mo 72 0 li 72 72 li 0 72 li cp f\npgrs\n\
newpath 100 100 moveto 172 100 lineto 136 136 72 100 100 100 curveto closepath eofill\n%%Trailer\n%AI9_PrivateDataBegin\n0 0 m 5 5 l S\n";
        let r = super::import_eps(eps);
        assert_eq!(r.contours.len(), 2, "{}", r.note);
        // the square, flipped: 1 in, top at the artwork's top
        let b = crate::geom::bounds(&r.contours[0]);
        assert!((b.w() - 1.0).abs() < 1e-9 && (b.h() - 1.0).abs() < 1e-9 && r.contours[0].closed);
        // DOS binary header around the same PostScript
        let mut dos = vec![0xC5, 0xD0, 0xD3, 0xC6];
        dos.extend(30u32.to_le_bytes());
        dos.extend((eps.len() as u32).to_le_bytes());
        dos.resize(30, 0);
        dos.extend_from_slice(eps);
        assert_eq!(super::import_eps(&dos).contours.len(), 2);
    }
}
