//! Borrowed s-expression slices. Only the top-level directory and the direct
//! fields of the current item are indexed. In particular, a million `(xy ...)`
//! lists in a zone cost no tokens, strings or tree nodes on the heap.
use super::{parallel, AtomicBool, Ordering, Pt, CANCELLED};
use std::{borrow::Cow, collections::HashMap};

#[derive(Clone, Copy, Default)]
pub(super) struct Expr<'a> {
    pub key: &'a str,
    body: &'a str,
    ahead: Option<&'a Ahead>,
}

/// Points read ahead of the contours of a large list, by several threads. What
/// `Expr::pop_xy` finds depends on nothing but the text from there on, so it
/// does not matter if some of this text turns out not to belong to a contour.
#[derive(Default)]
pub(super) struct Ahead {
    runs: HashMap<usize, Run>,  // by the address of the first point
    spans: Vec<(usize, usize)>, // of adjacent runs, in order
}
pub(super) struct Run {
    points: Vec<Pt>,
    end: usize,
}

impl Ahead {
    pub fn new(found: Vec<Vec<(usize, Run)>>) -> Self {
        let mut spans: Vec<_> = found.iter().flatten().map(|(at, r)| (*at, r.end)).collect();
        spans.sort_unstable();
        spans.dedup_by(|next, last| {
            let adjacent = next.0 == last.1;
            if adjacent {
                last.1 = next.1;
            }
            adjacent
        });
        Self {
            runs: found.into_iter().flatten().collect(),
            spans,
        }
    }
}

type Bad = &'static str;

// Bytes that end a bare word.
static DELIMITER: [bool; 256] = {
    let mut table = [false; 256];
    let mut i = 0;
    while i < 256 {
        let c = i as u8;
        table[i] = c.is_ascii_whitespace() || matches!(c, b'(' | b')' | b'"');
        i += 1;
    }
    table
};

#[inline]
fn trim(mut s: &str) -> &str {
    loop {
        s = s.trim_ascii_start();
        if !matches!(s.as_bytes().first(), Some(b'#' | b';')) {
            return s;
        }
        s = s.split_once('\n').map_or("", |(_, rest)| rest);
    }
}

// Raw tokens retain their quotes: `(net 1)` and `(net "1")` mean
// different things. Only unescape strings that survive into the document.
#[inline]
fn word<'a>(s: &mut &'a str) -> Option<&'a str> {
    let text = trim(s);
    let b = text.as_bytes();
    let n = match b.first()? {
        b'(' | b')' => return None,
        b'"' => {
            let mut i = 1;
            loop {
                match b.get(i)? {
                    b'"' => break i + 1,
                    b'\\' => i += 2,
                    _ => i += 1,
                }
            }
        }
        _ => b
            .iter()
            .position(|&c| DELIMITER[c as usize])
            .unwrap_or(b.len()),
    };
    *s = &text[n..];
    Some(&text[..n])
}

pub(super) fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

pub(super) fn decoded(s: &str) -> Cow<'_, str> {
    let s = unquote(s);
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    // DSN escapes can also encode individual UTF-8 bytes in octal/hex.
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes().peekable();
    while let Some(c) = bytes.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let escaped = match bytes.next() {
            Some(b'n') => b'\n',
            Some(b'r') => b'\r',
            Some(b't') => b'\t',
            Some(b'a') => 7,
            Some(b'b') => 8,
            Some(b'v') => 11,
            Some(b'f') => 12,
            Some(c @ (b'"' | b'\\')) => c,
            Some(c @ (b'x' | b'0'..=b'7')) => {
                let base = if c == b'x' { 16 } else { 8 };
                let mut value = (c as char).to_digit(base);
                for _ in 0..2 {
                    let Some(d) = bytes.peek().and_then(|&b| (b as char).to_digit(base)) else {
                        break;
                    };
                    bytes.next();
                    value = Some(value.unwrap_or(0) * base + d);
                }
                value.unwrap_or(c as u32) as u8
            }
            Some(c) => {
                out.push(b'\\');
                c
            }
            None => b'\\',
        };
        out.push(escaped);
    }
    Cow::Owned(
        String::from_utf8(out)
            .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()),
    )
}

// One bit per input byte. Escapes and comment leaders are rare, but their
// meaning depends on their neighbours.
struct Marks {
    space: u64,
    quote: u64,
    open: u64,
    close: u64,
    escape: u64,
    comment: u64,
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn classify(block: &[u8; BLOCK]) -> Marks {
    use std::arch::x86_64::*;
    let mut m = [0u64; 6];
    for (i, lane) in block.as_chunks::<16>().0.iter().enumerate() {
        // SAFETY: SSE2 belongs to the x86-64 baseline; `lane` is 16 bytes.
        let bits = unsafe {
            let v = _mm_loadu_si128(lane.as_ptr().cast());
            let eq = |c: u8| _mm_cmpeq_epi8(v, _mm_set1_epi8(c as i8));
            // Tab to carriage return, except the vertical tab.
            let control = _mm_sub_epi8(v, _mm_set1_epi8(9));
            let control = _mm_cmpeq_epi8(_mm_min_epu8(control, _mm_set1_epi8(4)), control);
            [
                _mm_or_si128(eq(b' '), _mm_andnot_si128(eq(11), control)),
                eq(b'"'),
                eq(b'('),
                eq(b')'),
                eq(b'\\'),
                _mm_or_si128(eq(b'#'), eq(b';')),
            ]
            .map(|m| _mm_movemask_epi8(m) as u32 as u64)
        };
        for (m, bits) in m.iter_mut().zip(bits) {
            *m |= bits << (16 * i);
        }
    }
    let [space, quote, open, close, escape, comment] = m;
    Marks {
        space,
        quote,
        open,
        close,
        escape,
        comment,
    }
}

// The same eight bytes at a time, for other processors.
#[cfg(any(test, not(target_arch = "x86_64")))]
#[inline(always)]
fn classify_words(block: &[u8; BLOCK]) -> Marks {
    const LOW: u64 = 0x0101_0101_0101_0101;
    let mask = |c: u8| {
        let mut bits = 0;
        for (i, word) in block.as_chunks::<8>().0.iter().enumerate() {
            let x = u64::from_le_bytes(*word) ^ (LOW * c as u64);
            // The high bit of every byte that is exactly zero, without
            // borrows into its neighbours, then gathered into one byte.
            let zero = !(((x & (LOW * 0x7f)) + LOW * 0x7f) | x | (LOW * 0x7f));
            bits |= ((zero >> 7).wrapping_mul(0x0102_0408_1020_4080) >> 56) << (8 * i);
        }
        bits
    };
    Marks {
        space: [b' ', b'\t', b'\n', b'\r', 12]
            .iter()
            .fold(0, |m, &c| m | mask(c)),
        quote: mask(b'"'),
        open: mask(b'('),
        close: mask(b')'),
        escape: mask(b'\\'),
        comment: mask(b'#') | mask(b';'),
    }
}
#[cfg(not(target_arch = "x86_64"))]
use classify_words as classify;

const BLOCK: usize = 64;
const DEEPEST: u32 = 128;

// The lists in `text`, one after another. Neighbours usually share a block,
// so keep the parentheses of the current one (from `from` on, outside
// strings) rather than classify the same bytes again for every short list.
struct Lists<'a> {
    text: &'a str,
    ahead: Option<&'a Ahead>,
    skip: Option<(usize, usize)>, // the next span of points, if known
    at: usize,
    block: usize,
    space: u64,
    quote: u64,
    open: u64,
    close: u64,
    quoted: bool, // the block ends inside a string
    plain: bool,  // no comments and no escapes
}

impl<'a> Lists<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            ahead: None,
            skip: None,
            at: 0,
            block: usize::MAX,
            space: 0,
            quote: 0,
            open: 0,
            close: 0,
            quoted: false,
            plain: false,
        }
    }

    fn within(list: Expr<'a>) -> Self {
        let mut lists = Self::new(list.body);
        lists.ahead = list.ahead;
        lists.seek(0);
        lists
    }

    // Find the first span of points that starts from `at` on.
    fn seek(&mut self, at: usize) {
        let base = self.text.as_ptr() as usize;
        self.skip = self.ahead.and_then(|ahead| {
            let next = ahead.spans.partition_point(|s| s.0 < base + at);
            let &(start, end) = ahead.spans.get(next)?;
            (end <= base + self.text.len()).then(|| (start - base, end - base))
        });
    }

    // Bytes before `from`, which is not in a string, belong to earlier lists.
    fn load(&mut self, block: usize, from: usize, quoted: bool) {
        let b = &self.text.as_bytes()[block * BLOCK..];
        let mut tail = [0; BLOCK];
        let m = classify(b.first_chunk().unwrap_or_else(|| {
            tail[..b.len()].copy_from_slice(b);
            &tail
        }));
        let ours = !0 << from;
        // Bits between quotes, including the opening one.
        let mut inside = m.quote & ours;
        for shift in [1, 2, 4, 8, 16, 32] {
            inside ^= inside << shift;
        }
        if quoted {
            inside = !inside;
        }
        self.block = block;
        self.space = m.space;
        self.quote = m.quote;
        self.open = m.open & ours & !inside;
        self.close = m.close & ours & !inside;
        self.quoted = inside >> (BLOCK - 1) != 0;
        self.plain = (m.escape | (m.comment & !inside)) & ours == 0;
    }

    // Find the ')' that closes the innermost `depth` lists around `at`,
    // iteratively, including through unknown extensions, strings and
    // comments. Whole blocks that cannot contain it only cost a few population
    // counts. If the text ends first, `depth` says how many are still open.
    #[inline]
    fn closing(
        &mut self,
        mut at: usize,
        depth: &mut u32,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<usize>, Bad> {
        let len = self.text.len();
        let start = at;
        let mut quoted = false;
        // Only skip points within this list, not neighbours it is one of.
        if self.skip.is_some_and(|skip| skip.0 < start) {
            self.seek(start);
        }
        while at < len {
            if let Some((from, to)) = self.skip.filter(|skip| at >= skip.0) {
                self.seek(at + 1);
                if at < to && !quoted {
                    // Complete lists, but `at` may be inside one of them.
                    let read = &self.text.as_bytes()[from..at];
                    let last = read.iter().rfind(|c| matches!(c, b'(' | b')'));
                    *depth -= (last == Some(&b'(')) as u32;
                    at = to;
                }
                continue;
            }
            let block = at / BLOCK;
            if block % 1024 == 0 && cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(CANCELLED);
            }
            if self.block != block || quoted {
                self.load(block, at % BLOCK, quoted);
            }
            let ours = !0 << (at % BLOCK);
            let (open, close) = (self.open & ours, self.close & ours);
            if !self.plain || *depth + open.count_ones() > DEEPEST {
                if let Some(end) = self.careful(start, &mut at, depth, &mut quoted)? {
                    return Ok(Some(end));
                }
                continue;
            }
            if close.count_ones() < *depth {
                *depth += open.count_ones();
                *depth -= close.count_ones();
            } else {
                let mut parens = open | close;
                while parens != 0 {
                    if parens & parens.wrapping_neg() & open != 0 {
                        *depth += 1;
                    } else {
                        *depth -= 1;
                        if *depth == 0 {
                            return Ok(Some(block * BLOCK + parens.trailing_zeros() as usize));
                        }
                    }
                    parens &= parens - 1;
                }
            }
            quoted = self.quoted;
            at = (block + 1) * BLOCK;
        }
        if quoted {
            return Err("unterminated string");
        }
        Ok(None)
    }

    // How a text without comments and escapes that starts outside of strings
    // changes the depth: the lowest, the highest and the last value.
    fn profile(&mut self) -> Option<[i64; 3]> {
        let (mut low, mut high, mut depth) = (0, 0, 0);
        let mut quoted = false;
        for block in 0..self.text.len().div_ceil(BLOCK) {
            self.load(block, 0, quoted);
            if !self.plain {
                return None;
            }
            let mut parens = self.open | self.close;
            while parens != 0 {
                if parens & parens.wrapping_neg() & self.open != 0 {
                    depth += 1;
                    high = high.max(depth);
                } else {
                    depth -= 1;
                    low = low.min(depth);
                }
                parens &= parens - 1;
            }
            quoted = self.quoted;
        }
        (!quoted).then_some([low, high, depth])
    }

    // The rest of one block byte by byte: escapes, comments, deep nesting.
    #[cold]
    fn careful(
        &mut self,
        start: usize,
        at: &mut usize,
        depth: &mut u32,
        quoted: &mut bool,
    ) -> Result<Option<usize>, Bad> {
        self.block = usize::MAX;
        let b = self.text.as_bytes();
        let end = b.len().min((*at / BLOCK + 1) * BLOCK);
        while *at < end {
            let i = *at;
            match b[i] {
                b'"' => *quoted = !*quoted,
                b'\\' if *quoted => *at += 1,
                _ if *quoted => (),
                b'(' => {
                    *depth += 1;
                    if *depth > DEEPEST {
                        return Err("nesting too deep");
                    }
                }
                b')' => {
                    *depth -= 1;
                    if *depth == 0 {
                        return Ok(Some(i));
                    }
                }
                b'#' | b';'
                    if i == start
                        || b[i - 1].is_ascii_whitespace()
                        || matches!(b[i - 1], b'(' | b')') =>
                {
                    *at += memchr::memchr(b'\n', &b[i..]).unwrap_or(b.len() - i);
                }
                _ => (),
            }
            *at += 1;
        }
        Ok(None)
    }

    // The key of a list at `at`, and where the key ends, if the current block
    // has all of it. Leaves everything unusual to `open`.
    #[inline]
    fn key(&mut self) -> Option<(&'a str, usize)> {
        let (block, from) = (self.at / BLOCK, self.at % BLOCK);
        if self.block != block {
            if self.at >= self.text.len() {
                return None;
            }
            self.load(block, from, false);
        }
        let list = (!self.space & (!0 << from)).trailing_zeros();
        if !self.plain || list > 62 || self.open >> list & 1 == 0 {
            return None;
        }
        let word = list + 1;
        let end = (self.space | self.quote | self.open | self.close) & (!0 << word);
        let end = end.trailing_zeros();
        if end == 64 || end == word {
            return None;
        }
        let [word, end] = [word, end].map(|i| block * BLOCK + i as usize);
        Some((self.text.get(word..end)?, end))
    }

    // The key of the list at `at` and where its body starts.
    #[inline]
    fn open(&mut self) -> Result<(&'a str, usize), Expr<'a>> {
        if let Some(found) = self.key() {
            return Ok(found);
        }
        let mut rest = trim(&self.text[self.at..]);
        let Some(mut body) = rest.strip_prefix('(') else {
            let body = word(&mut rest).unwrap_or_default();
            self.at = self.text.len() - rest.len();
            return Err(Expr {
                body,
                ..Expr::default()
            });
        };
        let key = word(&mut body).unwrap_or_default();
        Ok((key, self.text.len() - body.len()))
    }

    // The next list or bare word.
    #[inline]
    fn take(&mut self, cancel: Option<&AtomicBool>) -> Result<Expr<'a>, Bad> {
        let (key, start) = match self.open() {
            Ok(found) => found,
            Err(word) if word.body.is_empty() => return Err("expected an item"),
            Err(word) => return Ok(word),
        };
        let end = self.closing(start, &mut 1, cancel)?;
        let end = end.ok_or("unterminated list")?;
        self.at = end + 1;
        Ok(Expr {
            key,
            body: &self.text[start..end],
            ahead: self.ahead,
        })
    }
}

/// The top-level items in file order, in consecutive runs.
#[derive(Default)]
pub(super) struct Directory<'a> {
    pub items: Vec<Vec<Expr<'a>>>,
    pub header: Vec<Expr<'a>>, // again, without those that make up the bulk
}

impl<'a> Directory<'a> {
    fn append(&mut self, items: Vec<Expr<'a>>) {
        let header = items.iter().copied().filter(|e| {
            !matches!(
                e.key,
                "segment" | "arc" | "via" | "footprint" | "module" | "zone" | "generated" | "group"
            ) && !e.key.starts_with("gr_")
        });
        self.header.extend(header);
        self.items.push(items);
    }
}

fn start(input: &str) -> Result<&str, String> {
    let mut s = trim(input.trim_start_matches('\u{feff}'))
        .strip_prefix('(')
        .ok_or("Expected (kicad_pcb ...)")?;
    if word(&mut s) != Some("kicad_pcb") {
        return Err("Expected (kicad_pcb ...)".into());
    }
    Ok(s)
}

pub(super) fn directory<'a>(
    bytes: &'a [u8],
    threads: usize,
    cancel: &AtomicBool,
) -> Result<Directory<'a>, String> {
    if threads > 1 {
        if let Some(found) = speculate(bytes, threads, cancel)? {
            return Ok(found);
        }
    }
    let input = std::str::from_utf8(bytes)
        .map_err(|e| format!("Invalid KiCad UTF-8 at byte {}", e.valid_up_to()))?;
    if memchr::memchr(0, input.as_bytes()).is_some() {
        return Err("Unexpected NUL in KiCad board".into());
    }
    let mut items = Vec::new();
    let mut lists = Lists::new(start(input)?);
    loop {
        let s = trim(&lists.text[lists.at..]);
        if cancel.load(Ordering::Relaxed) {
            return Err(CANCELLED.into());
        }
        if let Some(rest) = s.strip_prefix(')') {
            if !trim(rest).is_empty() {
                return Err("Unexpected data after KiCad board".into());
            }
            let mut all = Directory::default();
            all.append(items);
            return Ok(all);
        }
        let offset = input.len() - s.len();
        if !s.starts_with('(') {
            return Err(format!("Expected KiCad board item or ')' at byte {offset}"));
        }
        match lists.take(Some(cancel)) {
            Ok(item) if item.present() => items.push(item),
            Ok(_) => return Err(format!("Expected KiCad list name at byte {offset}")),
            Err(CANCELLED) => return Err(CANCELLED.into()),
            Err(e) => return Err(format!("KiCad item at byte {offset}: {e}")),
        }
    }
}

// KiCad starts every item on a line of its own, indented like the first. Cut
// the file in front of such lines and scan the pieces side by side as if each
// started between two items. That guess is then *proven*: if a piece really
// does start there and consists of whole items, so does the next one. A line
// in a string or a nested list may look the same, but leaves the piece before
// it incomplete. Nothing found this way is used unless every piece agrees;
// the plain scan also words the error messages.
pub(super) fn speculate<'a>(
    bytes: &'a [u8],
    threads: usize,
    cancel: &AtomicBool,
) -> Result<Option<Directory<'a>>, String> {
    let step = (bytes.len() / (8 * threads)).max(PIECE);
    let Some(cuts) = cuts(bytes, step) else {
        return Ok(None);
    };
    let mut parts = Vec::new();
    for (i, &start) in cuts.iter().enumerate() {
        let end = cuts.get(i + 1).copied().unwrap_or(bytes.len());
        divide(&bytes[start..end], step, &mut parts);
    }
    if parts.len() == 1 {
        return Ok(None);
    }
    let wrong = AtomicBool::new(false);
    let scans = parallel::map(
        threads,
        parts.iter().enumerate(),
        |(_, part)| part.1.len() / PIECE,
        cancel,
        |(i, &(role, part))| {
            if wrong.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let found = scan(role, part, i == 0, i + 1 == parts.len(), cancel);
            wrong.fetch_or(found.is_none(), Ordering::Relaxed);
            Ok(found)
        },
    )?;
    if cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    Ok(assemble(bytes, &parts, scans))
}

// Most pieces are scanned as a whole. If one item is so large that others
// would have to wait for it, the piece is cut again at line ends: a comment
// or an item name never extends beyond them.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Whole,
    Head,   // whole items and the start of the large one
    Middle, // of the large item, nothing but a change of depth
    Tail,   // its end, and what may follow
}

enum Scan<'a> {
    Items(Vec<Expr<'a>>),
    Open(Vec<Expr<'a>>, &'a str, usize, u32), // key, address of the body, depth
    Profile([i64; 3]),
    Checked(&'a str),
}

fn divide<'a>(piece: &'a [u8], step: usize, parts: &mut Vec<(Role, &'a [u8])>) {
    let mut rest = piece;
    let mut role = Role::Head;
    // Keep the tail short, since it has to wait for the others.
    while rest.len() > step + PIECE {
        let near = (rest.len() - PIECE).min(step);
        let Some(i) = memchr::memchr(b'\n', &rest[near..]) else {
            break;
        };
        let (part, more) = rest.split_at(near + i + 1);
        parts.push((role, part));
        role = Role::Middle;
        rest = more;
    }
    let role = if role == Role::Head {
        Role::Whole
    } else {
        Role::Tail
    };
    parts.push((role, rest));
}

fn scan<'a>(
    role: Role,
    part: &'a [u8],
    first: bool,
    last: bool,
    cancel: &AtomicBool,
) -> Option<Scan<'a>> {
    // Every cut is next to an ASCII byte, so never inside a character.
    let input = std::str::from_utf8(part).ok()?;
    if memchr::memchr(0, part).is_some() {
        return None;
    }
    let text = if first { start(input).ok()? } else { input };
    match role {
        Role::Tail => return Some(Scan::Checked(text)),
        Role::Middle => return Lists::new(text).profile().map(Scan::Profile),
        _ => (),
    }
    let mut lists = Lists::new(text);
    let mut items = Vec::new();
    let open = whole(&mut lists, &mut items, last, cancel)?;
    match open {
        None => Some(Scan::Items(items)),
        Some((key, body, depth)) if role == Role::Head => Some(Scan::Open(items, key, body, depth)),
        _ => None,
    }
}

// Read items to the end of a piece which consists of nothing else, up to an
// item that is still open there.
type Open<'a> = Option<(&'a str, usize, u32)>;
fn whole<'a>(
    lists: &mut Lists<'a>,
    items: &mut Vec<Expr<'a>>,
    last: bool,
    cancel: &AtomicBool,
) -> Option<Open<'a>> {
    loop {
        let s = trim(&lists.text[lists.at..]);
        if !s.starts_with('(') {
            let end = if last { trim(s.strip_prefix(')')?) } else { s };
            return end.is_empty().then_some(None);
        }
        let (key, start) = lists.open().ok().filter(|(key, _)| !key.is_empty())?;
        let mut depth = 1;
        let Some(end) = lists.closing(start, &mut depth, Some(cancel)).ok()? else {
            return Some(Some((key, lists.text[start..].as_ptr() as usize, depth)));
        };
        lists.at = end + 1;
        items.push(Expr {
            key,
            body: &lists.text[start..end],
            ahead: None,
        });
    }
}

fn assemble<'a>(
    bytes: &'a [u8],
    parts: &[(Role, &'a [u8])],
    scans: Vec<Option<Scan<'a>>>,
) -> Option<Directory<'a>> {
    let mut all = Directory::default();
    let mut large = None;
    for (i, scan) in scans.into_iter().enumerate() {
        match (scan?, &mut large) {
            (Scan::Items(items), None) => all.append(items),
            (Scan::Open(items, key, body, depth), None) => {
                all.append(items);
                large = Some((key, body, depth as i64));
            }
            (Scan::Profile([low, high, change]), Some((_, _, depth))) => {
                if *depth + low < 1 || *depth + high > DEEPEST as i64 {
                    return None;
                }
                *depth += change;
            }
            (Scan::Checked(text), Some(_)) => {
                let (key, body, depth) = large.take()?;
                let mut lists = Lists::new(text);
                let end = lists.closing(0, &mut (depth as u32), None).ok()??;
                lists.at = end + 1;
                let base = bytes.as_ptr() as usize;
                let body = body - base..text.as_ptr() as usize + end - base;
                // SAFETY: `scan` found every part to be valid UTF-8, and the
                // range starts and ends between characters of the outer two.
                let body = unsafe { std::str::from_utf8_unchecked(&bytes[body]) };
                let mut items = vec![Expr {
                    key,
                    body,
                    ahead: None,
                }];
                let never = AtomicBool::new(false);
                if whole(&mut lists, &mut items, i + 1 == parts.len(), &never)?.is_some() {
                    return None;
                }
                all.append(items);
            }
            _ => return None,
        }
    }
    Some(all)
}

const PIECE: usize = if cfg!(test) { 256 } else { 32 << 10 };

fn cuts(bytes: &[u8], step: usize) -> Option<Vec<usize>> {
    // The indentation of the first line that starts with a list.
    let mut lines = memchr::memchr_iter(b'\n', &bytes[..bytes.len().min(4096)]);
    let lead = lines.find_map(|i| {
        let n = bytes[i + 1..]
            .iter()
            .position(|c| !matches!(c, b' ' | b'\t'))?;
        (bytes[i + 1 + n] == b'(').then(|| &bytes[i..i + n + 2])
    })?;
    let line = memchr::memmem::Finder::new(lead);
    let mut cuts = vec![0];
    loop {
        let from = cuts[cuts.len() - 1] + step;
        match bytes.get(from..).and_then(|rest| line.find(rest)) {
            Some(i) => cuts.push(from + i + lead.len() - 1),
            None => return Some(cuts),
        }
    }
}

impl<'a> Expr<'a> {
    pub fn pop(&mut self) -> Option<Self> {
        let mut lists = Lists::within(*self);
        let item = lists.take(None).ok()?;
        self.body = &self.body[lists.at..];
        Some(item)
    }
    pub fn entries(self) -> impl Iterator<Item = Self> {
        let mut lists = Lists::within(self);
        std::iter::from_fn(move || lists.take(None).ok())
    }
    // Stored fills consist almost entirely of flat xy pairs. Consume the
    // common form without a matching-parenthesis scan or tokenization.
    #[inline]
    pub fn pop_xy(&mut self) -> Option<Pt> {
        let b = self.body.as_bytes();
        let at = b.iter().position(|c| !c.is_ascii_whitespace())?;
        let b = b[at..].strip_prefix(XY)?;
        let (x, i) = decimal(b)?;
        let b = b[i..].strip_prefix(b" ")?;
        let (y, j) = decimal(b)?;
        if b.get(j) != Some(&b')') {
            return None;
        }
        self.body = &self.body[at + XY.len() + i + 1 + j + 1..];
        Some([x, y])
    }
    /// Points already read from here on.
    pub fn run(&mut self) -> Option<&'a [Pt]> {
        let ahead = self.ahead?;
        let run = ahead.runs.get(&self.address())?;
        self.skip_to(run.end);
        Some(&run.points)
    }
    pub fn with(self, ahead: &'a Ahead) -> Self {
        Self {
            ahead: Some(ahead),
            ..self
        }
    }
    /// Cut a list of contours into about equal pieces to read ahead.
    pub fn pieces(self, size: usize) -> Vec<Piece<'a>> {
        let end = self.body.as_ptr() as usize + self.body.len();
        let mut pieces: Vec<Piece<'a>> = Vec::new();
        let mut text = self;
        while let Some(start) = text.seek_xy(end) {
            if let Some(last) = pieces.last_mut() {
                last.end = start;
            }
            pieces.push(Piece { text, end });
            text.skip_to(start + size);
        }
        pieces
    }
    // Where the rest starts, without leading space.
    fn address(&mut self) -> usize {
        self.body = self.body.trim_ascii_start();
        self.body.as_ptr() as usize
    }
    fn skip_to(&mut self, address: usize) {
        let n = address - self.body.as_ptr() as usize;
        self.body = self.body.get(n..).unwrap_or_default();
    }
    // Skip to what looks like a point and starts before `end`.
    fn seek_xy(&mut self, end: usize) -> Option<usize> {
        let b = self.body.as_bytes();
        let n = end.saturating_sub(b.as_ptr() as usize) + XY.len() - 1;
        let at = memchr::memmem::find(&b[..n.min(b.len())], XY)?;
        self.body = &self.body[at..];
        Some(self.address())
    }
    pub fn field(self, key: &str) -> Self {
        self.entries().find(|e| e.key == key).unwrap_or_default()
    }
    pub fn present(self) -> bool {
        !self.key.is_empty()
    }
    pub fn words(self) -> impl Iterator<Item = &'a str> {
        let mut rest = self.body;
        std::iter::from_fn(move || word(&mut rest))
    }
    pub fn first(self) -> &'a str {
        unquote(self.words().next().unwrap_or_default())
    }
    pub fn nm(self) -> Option<i64> {
        nm(self.first())
    }
    pub fn number(self) -> Option<f64> {
        number(self.first())
    }
    pub fn pair(self) -> Option<Pt> {
        let mut rest = self.body;
        Some([coordinate(&mut rest)?, coordinate(&mut rest)?])
    }
    pub fn at(self) -> Option<(Pt, f64)> {
        let mut rest = self.body;
        let pos = [coordinate(&mut rest)?, coordinate(&mut rest)?];
        let angle = match word(&mut rest) {
            None | Some("unlocked") => 0.,
            Some(n) => number(n)?,
        };
        Some((pos, angle))
    }
    pub fn len(self) -> usize {
        self.body.len()
    }
    pub fn raw(self) -> &'a str {
        self.body
    }
}

const XY: &[u8] = b"(xy ";

/// The text from one point to the end of a list. Another piece starts at `end`.
pub(super) struct Piece<'a> {
    text: Expr<'a>,
    end: usize,
}

impl Piece<'_> {
    pub fn read(&self, cancel: &AtomicBool) -> Result<Vec<(usize, Run)>, String> {
        let mut found = Vec::new();
        let mut text = self.text;
        while let Some(start) = text.seek_xy(self.end) {
            if cancel.load(Ordering::Relaxed) {
                return Err(CANCELLED.into());
            }
            let mut points = Vec::new();
            while text.address() < self.end {
                let Some(p) = text.pop_xy() else {
                    break;
                };
                points.push(p);
            }
            if points.is_empty() {
                text.skip_to(start + 1); // not in KiCad's own form
                continue;
            }
            let end = text.address();
            found.push((start, Run { points, end }));
        }
        Ok(found)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Fields<'f, 'a>(pub &'f [Expr<'a>]);
impl<'a> Fields<'_, 'a> {
    pub fn get(self, key: &str) -> Expr<'a> {
        self.0
            .iter()
            .copied()
            .find(|e| e.key == key)
            .unwrap_or_default()
    }
    pub fn flag(self, key: &str) -> bool {
        self.0.iter().any(|e| {
            (e.key == key && !matches!(e.first(), "no" | "false" | "0"))
                || (!e.present() && e.body == key)
        })
    }
}

fn number(raw: &str) -> Option<f64> {
    raw.parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && x.abs() <= 1e6)
}

// KiCad's board unit is 1 nm. Parse decimal mm without a binary floating
// point round trip. Truncate sub-nm digits; bound even hand-written input
// well outside KiCad's own coordinate range to leave arithmetic headroom.
pub(super) fn nm(raw: &str) -> Option<i64> {
    let mut rest = raw;
    let value = coordinate(&mut rest)?;
    rest.is_empty().then_some(value)
}

// Up to eight bytes; zeros (which are not digits) stand in for a missing tail.
#[inline(always)]
fn word_at(b: &[u8], at: usize) -> u64 {
    match b.get(at..).and_then(|b| b.first_chunk()) {
        Some(word) => u64::from_le_bytes(*word),
        None => {
            let mut word = [0; 8];
            for (to, from) in word.iter_mut().zip(b.iter().skip(at)) {
                *to = *from;
            }
            u64::from_le_bytes(word)
        }
    }
}

// The number of leading ASCII digits, and the bits which are not theirs.
#[inline(always)]
fn digits(word: u64) -> u32 {
    let x = word ^ 0x3030_3030_3030_3030;
    let other = ((x & 0x7f7f_7f7f_7f7f_7f7f) + 0x7676_7676_7676_7676) | x;
    (other & 0x8080_8080_8080_8080).trailing_zeros() / 8
}

// The decimal value of eight digits, the first in the lowest byte.
#[inline(always)]
fn eight(word: u64) -> i64 {
    let v = (word & 0x0f0f_0f0f_0f0f_0f0f).wrapping_mul(2561) >> 8;
    let v = (v & 0x00ff_00ff_00ff_00ff).wrapping_mul(6_553_601) >> 16;
    ((v & 0x0000_ffff_0000_ffff).wrapping_mul(42_949_672_960_001) >> 32) as i64
}

// KiCad's own form, 123.456789 and a delimiter or nothing, in nm and with its
// length. This is the hot path for large copper pours: the number of digits
// varies from point to point, so a loop over them mispredicts most of its
// exits. Everything else, valid or not, is left to `coordinate`.
#[inline(always)]
fn decimal(b: &[u8]) -> Option<(i64, usize)> {
    let sign = (*b.first()? == b'-') as usize;
    let word = word_at(b, sign);
    let n = digits(word);
    if n == 0 || n > 6 {
        return None;
    }
    let mut value = eight(word << (64 - 8 * n)) * 1_000_000;
    let mut len = sign + n as usize;
    if b.get(len) == Some(&b'.') {
        let word = word_at(b, len + 1);
        let n = digits(word);
        if n == 0 || n > 7 {
            return None;
        }
        // Digits below 1 nm are dropped.
        value += eight(word & !(!0 << (8 * n))) / 100;
        len += 1 + n as usize;
    }
    matches!(b.get(len), None | Some(b' ' | b'\t' | b'\r' | b'\n' | b')'))
        .then_some((if sign == 1 { -value } else { value }, len))
}

#[inline]
fn coordinate(rest: &mut &str) -> Option<i64> {
    let raw = trim(rest);
    if let Some((value, len)) = decimal(raw.as_bytes()) {
        *rest = &raw[len..];
        return Some(value);
    }
    any_decimal(rest, raw)
}

fn any_decimal<'a>(rest: &mut &'a str, raw: &'a str) -> Option<i64> {
    let b = raw.as_bytes();
    let sign = matches!(b.first(), Some(b'-' | b'+')) as usize;
    let mut i = sign;
    let mut value = 0_i64;
    while let Some(c @ b'0'..=b'9') = b.get(i) {
        value = value * 10 + (c - b'0') as i64;
        if value > 1_000_000 {
            return None;
        }
        i += 1;
    }
    let mut precision = 0;
    if b.get(i) == Some(&b'.') {
        i += 1;
        while let Some(c @ b'0'..=b'9') = b.get(i) {
            if precision < 6 {
                value = value * 10 + (c - b'0') as i64;
            }
            precision += 1;
            if precision > 128 {
                return None;
            }
            i += 1;
        }
    }
    if i == sign || (i == sign + 1 && b[sign] == b'.') {
        return None;
    }
    if matches!(b.get(i), Some(b'e' | b'E')) {
        // Third-party writers sometimes use exponents. Shift decimal digits
        // rather than rounding an intermediate binary float.
        let mut exponent = &raw[i + 1..];
        if !matches!(exponent.as_bytes().first(), Some(b'+' | b'-' | b'0'..=b'9')) {
            return None;
        }
        let exp = word(&mut exponent)?.parse::<i32>().ok()?;
        let power = 6_i32.checked_sub(precision)?.checked_add(exp)?;
        let mut mantissa = 0_i128;
        for &c in &b[sign..i] {
            if c != b'.' {
                mantissa = mantissa.checked_mul(10)?.checked_add((c - b'0') as i128)?;
            }
        }
        let scale = 10_i128.checked_pow(power.unsigned_abs())?;
        let scaled = if power < 0 {
            mantissa / scale
        } else {
            mantissa.checked_mul(scale)?
        };
        if scaled > 1_000_000_000_000 {
            return None;
        }
        value = scaled as i64;
        *rest = exponent;
    } else {
        if b.get(i)
            .is_some_and(|c| !c.is_ascii_whitespace() && *c != b')')
        {
            return None;
        }
        value *= [1_000_000, 100_000, 10_000, 1_000, 100, 10, 1][precision.min(6) as usize];
        *rest = &raw[i..];
    }
    (value <= 1_000_000_000_000).then_some(if b[0] == b'-' { -value } else { value })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_masks_and_decimals_match_the_plain_definitions() {
        let mut seed = 5_u64;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(11);
            (seed >> 33) as usize % n
        };
        for _ in 0..2000 {
            let mut block = [0; BLOCK];
            for c in &mut block {
                *c = if random(2) == 0 {
                    b"\"()\\#; \t\n\x0b\x0c\r"[random(12)]
                } else {
                    random(256) as u8
                };
            }
            let bits = |f: fn(&u8) -> bool| {
                (0..BLOCK).fold(0, |bits, i| bits | (f(&block[i]) as u64) << i)
            };
            let expected = [
                bits(u8::is_ascii_whitespace),
                bits(|c| *c == b'"'),
                bits(|c| *c == b'('),
                bits(|c| *c == b')'),
                bits(|c| *c == b'\\'),
                bits(|c| matches!(c, b'#' | b';')),
            ];
            for m in [classify(&block), classify_words(&block)] {
                let found = [m.space, m.quote, m.open, m.close, m.escape, m.comment];
                assert_eq!(found, expected);
            }

            let text: String = (0..1 + random(20))
                .map(|_| b"0123456789012345678901234567890..--+e ) "[random(40)] as char)
                .collect();
            if let Some((value, len)) = decimal(text.as_bytes()) {
                let mut rest = "";
                assert_eq!(any_decimal(&mut rest, &text), Some(value), "{}", text);
                assert_eq!(rest, &text[len..]);
            }
        }
        for (text, value) in [
            ("123.456789", 123_456_789),
            ("-0.0000019)", -1),
            ("999999.999999 ", 999_999_999_999),
            ("7", 7_000_000),
        ] {
            assert_eq!(decimal(text.as_bytes()).map(|v| v.0), Some(value));
        }
    }
}
