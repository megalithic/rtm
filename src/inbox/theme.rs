//! Every colour comes from the terminal's theme. Text uses palette indexes and the default
//! colour; the surfaces (the panel's page and the raised row) are blended from palette 0, 7, 8
//! and 15, which a Rex terminal reports through OSC 4, and its light or dark scheme (CSI ?996n).
//! Rex does not answer OSC 10/11, so the default background itself stays unknown.
use ratatui::style::{Color, Modifier, Style};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// The panel's background, painted everywhere in `--panel`.
    pub page: Color,
    /// The highlighted row.
    pub raised: Color,
    /// Text on an accent button.
    pub on_accent: Color,
    /// Painted on every cell: the page in a panel, the default background in a tab.
    pub ground: Color,
}

pub const ACCENT: Color = Color::Indexed(4);
pub const RED: Color = Color::Indexed(1);

impl Theme {
    /// From the reported palette (index, rgb) and scheme; megaforest's tints without answers.
    pub fn new(palette: &[(u8, (u8, u8, u8))], dark: Option<bool>, panel: bool) -> Self {
        let get = |i| palette.iter().find(|(n, _)| *n == i).map(|(_, c)| *c);
        let dark = dark.unwrap_or_else(|| get(0).is_none_or(|c| luma(c) < 0.5));
        let (page, mark) = match (get(0), get(7), get(15)) {
            (Some(black), _, _) if dark => {
                // A theme's black is the page itself or a lighter grey of it (megaforest).
                let page = if luma(black) < 0.2 {
                    black
                } else {
                    mix(black, (0, 0, 0), 0.5)
                };
                (page, get(7).unwrap_or((255, 255, 255)))
            }
            (black, Some(_), white) if !dark => {
                let page = mix(white.unwrap_or((255, 255, 255)), (255, 255, 255), 0.9);
                (page, black.unwrap_or((0, 0, 0)))
            }
            _ if dark => ((0x27, 0x2b, 0x30), (0xd8, 0xca, 0xac)),
            _ => ((0xff, 0xff, 0xff), (0x24, 0x29, 0x2f)),
        };
        let raised = mix(page, mark, if dark { 0.1 } else { 0.06 });
        let rgb = |(r, g, b)| Color::Rgb(r, g, b);
        Self {
            page: rgb(page),
            raised: rgb(raised),
            on_accent: rgb(page),
            ground: if panel { rgb(page) } else { Color::Reset },
        }
    }
    pub fn text(&self) -> Style {
        Style::new().fg(Color::Reset).bg(self.ground)
    }
    pub fn muted(&self) -> Style {
        self.text().add_modifier(Modifier::DIM)
    }
    pub fn strong(&self) -> Style {
        self.text().add_modifier(Modifier::BOLD)
    }
}

/// The palette entries a terminal reported, and whether it said it is dark.
pub type Reported = (Vec<(u8, (u8, u8, u8))>, Option<bool>);

/// What a person typed while the query waited: `bytes` without the terminal's answers, so
/// those keys still count. The answers are OSC strings and `ESC[?…` reports (device
/// attributes, the colour scheme); other sequences, such as arrow keys, stay.
pub fn typed(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], bytes.get(i + 1)) {
            // OSC: up to BEL or ESC \.
            (0x1b, Some(b']')) => {
                i += 2;
                while i < bytes.len()
                    && bytes[i] != 0x07
                    && !(bytes[i] == 0x1b && bytes.get(i + 1) == Some(&b'\\'))
                {
                    i += 1;
                }
                i += if bytes.get(i) == Some(&0x07) { 1 } else { 2 };
            }
            // A private report, `ESC[?…`: up to its final byte.
            (0x1b, Some(b'[')) if bytes.get(i + 2) == Some(&b'?') => {
                i += 2;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                i += 1;
            }
            (byte, _) => {
                out.push(byte);
                i += 1;
            }
        }
    }
    out
}

fn luma((r, g, b): (u8, u8, u8)) -> f32 {
    (0.2126 * f32::from(r) + 0.7152 * f32::from(g) + 0.0722 * f32::from(b)) / 255.0
}

fn mix(a: (u8, u8, u8), b: (u8, u8, u8), t: f32) -> (u8, u8, u8) {
    let l = |x: u8, y: u8| (f32::from(x) + (f32::from(y) - f32::from(x)) * t).round() as u8;
    (l(a.0, b.0), l(a.1, b.1), l(a.2, b.2))
}

/// `ESC]4;N;rgb:RRRR/GGGG/BBBB` answers and a `ESC[?997;Nn` scheme answer in `bytes`.
pub fn parse(bytes: &[u8]) -> Reported {
    let text = String::from_utf8_lossy(bytes);
    let mut palette = Vec::new();
    for part in text.split("\x1b]4;").skip(1) {
        let Some((index, rest)) = part.split_once(';') else {
            continue;
        };
        let Some(rgb) = rest.strip_prefix("rgb:") else {
            continue;
        };
        let channel = |s: &str| {
            let hex: String = s.chars().take_while(char::is_ascii_hexdigit).collect();
            let value = u32::from_str_radix(&hex, 16).ok()?;
            let max = (1u32 << (4 * hex.len().clamp(1, 4))) - 1;
            Some((value * 255 / max) as u8)
        };
        let mut channels = rgb.splitn(3, '/').map(channel);
        if let (Ok(index), Some(Some(r)), Some(Some(g)), Some(Some(b))) = (
            index.parse::<u8>(),
            channels.next(),
            channels.next(),
            channels.next(),
        ) {
            palette.push((index, (r, g, b)));
        }
    }
    let dark = if text.contains("\x1b[?997;1n") {
        Some(true)
    } else if text.contains("\x1b[?997;2n") {
        Some(false)
    } else {
        None
    };
    (palette, dark)
}

/// Asks the terminal (in raw mode, before anything else reads stdin) for its palette and scheme.
/// Primary device attributes come last, so a terminal that answers nothing else ends the wait.
pub fn query() -> (Reported, Vec<u8>) {
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(
        b"\x1b]4;0;?\x1b\\\x1b]4;7;?\x1b\\\x1b]4;8;?\x1b\\\x1b]4;15;?\x1b\\\x1b[?996n\x1b[c",
    );
    let _ = out.flush();
    let deadline = Instant::now() + Duration::from_millis(300);
    let mut bytes = Vec::new();
    while let Some(left) = deadline.checked_duration_since(Instant::now()) {
        let mut fd = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        let ms = left.as_millis().max(1) as libc::c_int;
        if unsafe { libc::poll(&mut fd, 1, ms) } <= 0 {
            break;
        }
        let mut buf = [0u8; 512];
        let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n as usize]);
        // `ESC[?…c` is the device attributes answer, the last one.
        if let Some(start) = bytes.windows(3).rposition(|w| w == b"\x1b[?")
            && bytes[start..].contains(&b'c')
        {
            break;
        }
    }
    (parse(&bytes), typed(&bytes))
}
