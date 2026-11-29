//! Interpret the VT that conhost sends to the hosting terminal. Keep glyph layout and cell
//! comparison in loupe_term::Screen, including split UTF-8 reads.
//!
//! The older renderer's _MoveCursor can emit CR, LF, BS and CUF instead of CUP, and its
//! repaint can erase part of a line:
//! https://github.com/microsoft/terminal/blob/v1.21.3231.0/src/renderer/vt/XtermEngine.cpp
//! Newer VtIo can pass application VT through or synthesize VT for console API calls:
//! https://github.com/microsoft/terminal/blob/main/src/host/VtIo.cpp
use loupe_core::cluster::text_width;
use loupe_term::{Screen, ScreenCell};
use std::ops::Range;

// Campbell, the default Windows console color table. RGB in the application frame is explicit.
const ANSI: [u32; 16] = [
    0x0c0c0c, 0xc50f1f, 0x13a10e, 0xc19c00, 0x0037da, 0x881798, 0x3a96dd, 0xcccccc, 0x767676,
    0xe74856, 0x16c60c, 0xf9f1a5, 0x3b78ff, 0xb4009e, 0x61d6d6, 0xf2f2f2,
];
const NORMAL: Style = Style {
    fg: ANSI[7],
    bg: ANSI[0],
    bold: false,
    reverse: false,
};

#[derive(Clone, Copy)]
struct Style {
    fg: u32,
    bg: u32,
    bold: bool,
    reverse: bool,
}

impl Style {
    fn colors(self) -> (u32, u32) {
        if self.reverse {
            (self.bg, self.fg)
        } else {
            (self.fg, self.bg)
        }
    }

    fn apply(self, screen: &mut Screen) {
        let (fg, bg) = self.colors();
        screen.apply(
            format!(
                "\x1b[{};38;2;{};{};{};48;2;{};{};{}m",
                if self.bold { 1 } else { 22 },
                fg >> 16,
                fg >> 8 & 255,
                fg & 255,
                bg >> 16,
                bg >> 8 & 255,
                bg & 255,
            )
            .as_bytes(),
        );
    }
}

struct Plane {
    screen: Screen,
    style: Style,
    saved: Option<((usize, usize), Style)>,
    wrap_pending: bool,
}

impl Plane {
    fn new(w: usize, h: usize) -> Self {
        let mut plane = Self {
            screen: Screen::new(w, h),
            style: NORMAL,
            saved: None,
            wrap_pending: false,
        };
        NORMAL.apply(&mut plane.screen);
        plane.erase(0..w * h);
        plane
    }

    fn resize(&mut self, w: usize, h: usize) {
        let mut resized = Self::new(w, h);
        let copy_width = w.min(self.screen.w);
        for y in 0..h.min(self.screen.h) {
            let x = y * self.screen.w;
            resized.screen.cells[y * w..y * w + copy_width]
                .clone_from_slice(&self.screen.cells[x..x + copy_width]);
        }
        resized.saved = self.saved;
        resized.style = self.style;
        resized.style.apply(&mut resized.screen);
        let (x, y) = self.screen.cursor();
        resized.move_to(x, y);
        *self = resized;
    }

    fn move_to(&mut self, x: usize, y: usize) {
        let x = x.min(self.screen.w - 1);
        let y = y.min(self.screen.h - 1);
        self.screen
            .apply(format!("\x1b[{};{}H", y + 1, x + 1).as_bytes());
        self.wrap_pending = false;
    }

    fn erase(&mut self, range: Range<usize>) {
        let (fg, bg) = self.style.colors();
        self.screen.cells[range].fill(ScreenCell {
            text: " ".into(),
            fg,
            bg,
            bold: false,
        });
    }

    fn line_feed(&mut self, x: usize) {
        let (_, y) = self.screen.cursor();
        let (w, h) = (self.screen.w, self.screen.h);
        if y + 1 == h {
            self.screen.cells.rotate_left(w);
            self.erase((h - 1) * w..h * w);
        }
        self.move_to(x, y + 1);
    }

    fn sgr(&mut self, body: &str) {
        let mut params = body.split(';');
        while let Some(field) = params.next() {
            let (code, color) = match field.split_once(':') {
                Some((code, subparams)) => {
                    let mut subparams = subparams.split(':');
                    let mode = subparams.next();
                    // ITU T.416 RGB can include a color-space field before R:G:B.
                    if mode == Some("2") && subparams.clone().count() == 4 {
                        subparams.next();
                    }
                    (code, color(mode, &mut subparams))
                }
                None if matches!(field, "38" | "48") => (field, color(params.next(), &mut params)),
                None => (field, None),
            };
            match code.parse::<usize>().ok() {
                None if code.is_empty() => self.style = NORMAL,
                Some(0) => self.style = NORMAL,
                Some(1) => self.style.bold = true,
                Some(22) => self.style.bold = false,
                Some(7) => self.style.reverse = true,
                Some(27) => self.style.reverse = false,
                Some(39) => self.style.fg = NORMAL.fg,
                Some(49) => self.style.bg = NORMAL.bg,
                Some(n @ 30..=37) => self.style.fg = ANSI[n - 30],
                Some(n @ 90..=97) => self.style.fg = ANSI[n - 90 + 8],
                Some(n @ 40..=47) => self.style.bg = ANSI[n - 40],
                Some(n @ 100..=107) => self.style.bg = ANSI[n - 100 + 8],
                Some(38) => self.style.fg = color.unwrap_or(self.style.fg),
                Some(48) => self.style.bg = color.unwrap_or(self.style.bg),
                _ => {}
            }
        }
        self.style.apply(&mut self.screen);
    }
}

fn color<'a>(mode: Option<&str>, values: &mut impl Iterator<Item = &'a str>) -> Option<u32> {
    let mut next = || values.next()?.parse::<u8>().ok().map(u32::from);
    match mode {
        Some("2") => Some(next()? << 16 | next()? << 8 | next()?),
        Some("5") => {
            let index = next()?;
            Some(match index {
                0..=15 => ANSI[index as usize],
                16..=231 => {
                    let i = index - 16;
                    let level = |n| if n == 0 { 0 } else { 55 + 40 * n };
                    level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6)
                }
                _ => (8 + 10 * (index - 232)) * 0x010101,
            })
        }
        _ => None,
    }
}

pub(super) struct Terminal {
    plane: Plane,
    main: Option<Plane>,
    wrap: bool,
    pending: Vec<u8>,
}

impl Terminal {
    pub(super) fn new(w: usize, h: usize) -> Self {
        Self {
            plane: Plane::new(w, h),
            main: None,
            wrap: true,
            pending: Vec::new(),
        }
    }

    pub(super) fn screen(&self) -> &Screen {
        &self.plane.screen
    }

    pub(super) fn resize(&mut self, w: usize, h: usize) {
        self.plane.resize(w, h);
        if let Some(main) = &mut self.main {
            main.resize(w, h);
        }
    }

    pub(super) fn apply(&mut self, bytes: &[u8]) {
        let mut input = std::mem::take(&mut self.pending);
        input.extend_from_slice(bytes);
        let mut rest = input.as_slice();
        while !rest.is_empty() {
            let Some(len) = token_len(rest) else { break };
            self.apply_token(&rest[..len]);
            rest = &rest[len..];
        }
        self.pending.extend_from_slice(rest);
    }

    fn apply_token(&mut self, token: &[u8]) {
        let plane = &mut self.plane;
        let (x, y) = plane.screen.cursor();
        match token {
            [0x1b, b'[', .., end] => {
                self.csi(&token[2..token.len() - 1], *end);
            }
            b"\x1b7" => plane.saved = Some(((x, y), plane.style)),
            b"\x1b8" => {
                if let Some(((x, y), style)) = plane.saved {
                    plane.style = style;
                    style.apply(&mut plane.screen);
                    plane.move_to(x, y);
                }
            }
            [0x1b, ..] => {}
            b"\r" => plane.move_to(0, y),
            b"\n" | b"\x0b" | b"\x0c" => plane.line_feed(x),
            b"\x08" => plane.move_to(x.saturating_sub(1), y),
            b"\t" => plane.move_to((x / 8 + 1) * 8, y),
            [0..=31 | 127] => {}
            _ => {
                if let Ok(text) = std::str::from_utf8(token) {
                    let width = text_width(text, plane.screen.method) as usize;
                    if width > 0 && self.wrap && (plane.wrap_pending || x + width > plane.screen.w)
                    {
                        plane.line_feed(0);
                    }
                    let (x, _) = plane.screen.cursor();
                    plane.screen.apply(token);
                    if width > 0 {
                        plane.wrap_pending = x + width >= plane.screen.w;
                    }
                }
            }
        }
    }

    fn csi(&mut self, body: &[u8], end: u8) {
        let Ok(body) = std::str::from_utf8(body) else {
            return;
        };
        let plane = &mut self.plane;
        let (x, y) = plane.screen.cursor();
        let (w, h) = (plane.screen.w, plane.screen.h);
        if let Some(modes) = body.strip_prefix('?') {
            if matches!(end, b'h' | b'l') {
                let set = end == b'h';
                for mode in modes.split(';') {
                    match mode {
                        "7" => {
                            self.wrap = set;
                            self.plane.wrap_pending = false;
                        }
                        "1049" | "1047" | "47" if set && self.main.is_none() => {
                            self.main = Some(std::mem::replace(&mut self.plane, Plane::new(w, h)));
                        }
                        "1049" | "1047" | "47" if !set => {
                            if let Some(main) = self.main.take() {
                                self.plane = main;
                            }
                        }
                        _ => {}
                    }
                }
            }
            return;
        }
        let mut params = body.split(';').map(|p| p.parse::<usize>().unwrap_or(0));
        let raw = params.next().unwrap_or(0);
        let n = raw.max(1);
        let at = y * w + x;
        let row = y * w;
        match end {
            b'm' => plane.sgr(body),
            b'H' | b'f' => plane.move_to(params.next().unwrap_or(1).saturating_sub(1), n - 1),
            b'A' => plane.move_to(x, y.saturating_sub(n)),
            b'B' => plane.move_to(x, y.saturating_add(n)),
            b'C' => plane.move_to(x.saturating_add(n), y),
            b'D' => plane.move_to(x.saturating_sub(n), y),
            b'G' => plane.move_to(n - 1, y),
            b'd' => plane.move_to(x, n - 1),
            b'J' => match raw {
                0 => plane.erase(at..w * h),
                1 => plane.erase(0..at + 1),
                2 => plane.erase(0..w * h),
                _ => {} // ED 3 erases scrollback.
            },
            b'K' => match raw {
                0 => plane.erase(at..row + w),
                1 => plane.erase(row..at + 1),
                2 => plane.erase(row..row + w),
                _ => {}
            },
            b'X' => plane.erase(at..at.saturating_add(n).min(row + w)),
            _ => {}
        }
    }
}

fn token_len(bytes: &[u8]) -> Option<usize> {
    let len = match bytes[0] {
        0x1b => match *bytes.get(1)? {
            b'[' => 3 + bytes[2..].iter().position(|b| (0x40..=0x7e).contains(b))?,
            b']' | b'P' | b'_' | b'^' | b'X' => {
                let body = &bytes[2..];
                for (i, byte) in body.iter().enumerate() {
                    if *byte == 7 || body[i..].starts_with(b"\x1b\\") {
                        return Some(2 + i + if *byte == 7 { 1 } else { 2 });
                    }
                }
                return None;
            }
            0x20..=0x2f => 3 + bytes[2..].iter().position(|b| (0x30..=0x7e).contains(b))?,
            _ => 2,
        },
        0xc2..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf4 => 4,
        _ => 1,
    };
    (bytes.len() >= len).then_some(len)
}

#[test]
fn decodes_split_repaint_with_relative_motion_and_equivalent_sgr() {
    let mut term = Terminal::new(4, 2);
    term.apply(b"main\x1b[?1049h\x1b[?7l\x1b[1;38:2::");
    term.apply(b"17:34:51;48;2;68;85;102mA\x1b[C\xe2");
    term.apply(b"\x94\x80\r\n\x1b[22mB\x1b[K");
    let cells = &term.screen().cells;
    assert_eq!(
        (&*cells[0].text, cells[0].fg, cells[0].bg, cells[0].bold),
        ("A", 0x112233, 0x445566, true)
    );
    assert_eq!(&cells[2].text, "─");
    assert_eq!(
        (&*cells[4].text, cells[4].bold, cells[7].bg),
        ("B", false, 0x445566)
    );
    term.apply(b"\x1b[?1049l");
    let first: String = term.screen().cells[..4]
        .iter()
        .map(|c| c.text.as_str())
        .collect();
    assert_eq!(first, "main");
}
