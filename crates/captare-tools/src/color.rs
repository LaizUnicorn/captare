//! Color conversions and formatting for the color picker.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    /// `#rrggbb`, or `#rrggbbaa` when not opaque.
    pub fn hex(&self) -> String {
        if self.a == 255 {
            format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
        } else {
            format!("#{:02x}{:02x}{:02x}{:02x}", self.r, self.g, self.b, self.a)
        }
    }

    pub fn rgb_string(&self) -> String {
        if self.a == 255 {
            format!("rgb({}, {}, {})", self.r, self.g, self.b)
        } else {
            format!("rgba({}, {}, {}, {})", self.r, self.g, self.b, round3(self.a as f32 / 255.0))
        }
    }

    pub fn hsl_string(&self) -> String {
        let (h, s, l) = self.hsl();
        format!("hsl({}, {}%, {}%)", h.round(), (s * 100.0).round(), (l * 100.0).round())
    }

    fn unit(&self) -> (f32, f32, f32) {
        (self.r as f32 / 255.0, self.g as f32 / 255.0, self.b as f32 / 255.0)
    }

    fn hue(r: f32, g: f32, b: f32, max: f32, d: f32) -> f32 {
        if d == 0.0 {
            return 0.0;
        }
        let h = if max == r {
            ((g - b) / d).rem_euclid(6.0)
        } else if max == g {
            (b - r) / d + 2.0
        } else {
            (r - g) / d + 4.0
        };
        h * 60.0
    }

    /// (hue 0-360, saturation 0-1, value 0-1)
    pub fn hsv(&self) -> (f32, f32, f32) {
        let (r, g, b) = self.unit();
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        let s = if max == 0.0 { 0.0 } else { d / max };
        (Self::hue(r, g, b, max, d), s, max)
    }

    /// (hue 0-360, saturation 0-1, lightness 0-1)
    pub fn hsl(&self) -> (f32, f32, f32) {
        let (r, g, b) = self.unit();
        let max = r.max(g).max(b);
        let min = r.min(g).min(b);
        let d = max - min;
        let l = (max + min) / 2.0;
        let s = if d == 0.0 { 0.0 } else { d / (1.0 - (2.0 * l - 1.0).abs()) };
        (Self::hue(r, g, b, max, d), s, l)
    }

    /// (c, m, y, k) each 0-1.
    pub fn cmyk(&self) -> (f32, f32, f32, f32) {
        let (r, g, b) = self.unit();
        let k = 1.0 - r.max(g).max(b);
        if k >= 1.0 {
            return (0.0, 0.0, 0.0, 1.0);
        }
        ((1.0 - r - k) / (1.0 - k), (1.0 - g - k) / (1.0 - k), (1.0 - b - k) / (1.0 - k), k)
    }

    /// `0xRRGGBB` as an integer.
    pub fn decimal(&self) -> u32 {
        (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }

    fn from_hcx(h: f32, c: f32, x: f32, m: f32) -> Color {
        let h = h.rem_euclid(360.0);
        let (r, g, b) = match (h / 60.0) as u32 {
            0 => (c, x, 0.0),
            1 => (x, c, 0.0),
            2 => (0.0, c, x),
            3 => (0.0, x, c),
            4 => (x, 0.0, c),
            _ => (c, 0.0, x),
        };
        let to = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
        Color::rgb(to(r), to(g), to(b))
    }

    pub fn from_hsv(h: f32, s: f32, v: f32) -> Color {
        let (s, v) = (s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
        let c = v * s;
        let x = c * (1.0 - ((h.rem_euclid(360.0) / 60.0) % 2.0 - 1.0).abs());
        Self::from_hcx(h, c, x, v - c)
    }

    pub fn from_hsl(h: f32, s: f32, l: f32) -> Color {
        let (s, l) = (s.clamp(0.0, 1.0), l.clamp(0.0, 1.0));
        let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
        let x = c * (1.0 - ((h.rem_euclid(360.0) / 60.0) % 2.0 - 1.0).abs());
        Self::from_hcx(h, c, x, l - c / 2.0)
    }

    /// The color with these percentages of ink.
    pub fn from_cmyk(c: f32, m: f32, y: f32, k: f32) -> Color {
        let part = |v: f32| ((1.0 - v.clamp(0.0, 1.0)) * (1.0 - k.clamp(0.0, 1.0)) * 255.0).round() as u8;
        Color::rgb(part(c), part(m), part(y))
    }

    /// Parse text of the kind `kind` (`rgb`, `hsl`, `hsv`, `cmyk`), also as bare numbers:
    /// "210, 50%, 40%". Anything else as [`Color::parse`] reads it.
    pub fn parse_as(kind: &str, s: &str) -> Option<Color> {
        let lower = s.trim().to_ascii_lowercase();
        let inner = lower.strip_prefix(kind).unwrap_or(&lower).trim();
        let inner = inner.strip_prefix('(').unwrap_or(inner);
        let inner = inner.strip_suffix(')').unwrap_or(inner);
        let n: Option<Vec<f32>> = inner.split([',', ' ']).filter(|p| !p.is_empty()).map(|p| p.trim_end_matches("deg").trim_end_matches(['%', '°']).parse::<f32>().ok().filter(|v| v.is_finite())).collect();
        let whole = |v: f32| (0.0..=360.0).contains(&v);
        let percent = |v: &f32| (0.0..=100.0).contains(v);
        match (kind, n.as_deref()) {
            ("hsl", Some([h, s, l])) if whole(*h) && percent(s) && percent(l) => Some(Color::from_hsl(*h, s / 100.0, l / 100.0)),
            ("hsv", Some([h, s, v])) if whole(*h) && percent(s) && percent(v) => Some(Color::from_hsv(*h, s / 100.0, v / 100.0)),
            ("cmyk", Some(n @ [c, m, y, k])) if n.iter().all(percent) => Some(Color::from_cmyk(c / 100.0, m / 100.0, y / 100.0, k / 100.0)),
            ("rgb", Some(n @ [r, g, b])) if n.iter().all(|v| (0.0..=255.0).contains(v)) => Some(Color::rgb(r.round() as u8, g.round() as u8, b.round() as u8)),
            ("hsv" | "cmyk", _) => None,
            // "369" is a color here, not a number.
            ("hex", _) => parse_hex(lower.trim_start_matches('#')).or_else(|| Color::parse(s)),
            _ => Color::parse(s),
        }
    }

    /// Parse `#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(…)`, `rgba(…)`, `hsl(…)`, a decimal
    /// integer, or a CSS color name.
    pub fn parse(s: &str) -> Option<Color> {
        let s = s.trim();
        let lower = s.to_ascii_lowercase();
        if let Some(inner) = func_args(&lower, &["rgba", "rgb"]) {
            let p: Vec<&str> = inner.split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
            if p.len() < 3 || p.len() > 4 {
                return None;
            }
            let ch = |v: &str| -> Option<u8> {
                if let Some(pc) = v.strip_suffix('%') {
                    Some((pc.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8)
                } else {
                    let f: f32 = v.parse().ok()?;
                    (0.0..=255.0).contains(&f).then(|| f.round() as u8)
                }
            };
            let a = match p.get(3) {
                Some(v) => alpha(v)?,
                None => 255,
            };
            return Some(Color::rgba(ch(p[0])?, ch(p[1])?, ch(p[2])?, a));
        }
        if let Some(inner) = func_args(&lower, &["hsla", "hsl"]) {
            let p: Vec<&str> = inner.split([',', ' ', '/']).filter(|p| !p.is_empty()).collect();
            if p.len() < 3 || p.len() > 4 {
                return None;
            }
            let h: f32 = p[0].trim_end_matches("deg").parse().ok()?;
            let s: f32 = p[1].trim_end_matches('%').parse().ok()?;
            let l: f32 = p[2].trim_end_matches('%').parse().ok()?;
            let mut c = Color::from_hsl(h, s / 100.0, l / 100.0);
            if let Some(v) = p.get(3) {
                c.a = alpha(v)?;
            }
            return Some(c);
        }
        if let Some(hex) = lower.strip_prefix('#').or_else(|| lower.strip_prefix("0x")) {
            return parse_hex(hex);
        }
        if !lower.is_empty() && lower.bytes().all(|b| b.is_ascii_digit()) {
            let v: u32 = lower.parse().ok()?;
            if v > 0xFF_FFFF {
                return None;
            }
            return Some(Color::rgb((v >> 16) as u8, (v >> 8) as u8, v as u8));
        }
        if let Some((_, v)) = NAMED.iter().find(|(n, _)| *n == lower) {
            return Some(Color::rgb((v >> 16) as u8, (v >> 8) as u8, *v as u8));
        }
        if lower.len() == 6 || lower.len() == 3 || lower.len() == 8 {
            return parse_hex(&lower);
        }
        None
    }

    /// Expand a ShareX-style template: `$hex $HEX $r $g $b $a $h $s $v $l $c $m $y $k
    /// $decimal $name` (`$hex` without `#`).
    pub fn format(&self, template: &str) -> String {
        let (h, s, v) = self.hsv();
        let (_, sl, l) = self.hsl();
        let (c, m, y, k) = self.cmyk();
        let hex = format!("{:02x}{:02x}{:02x}", self.r, self.g, self.b);
        let pct = |x: f32| format!("{}", (x * 100.0).round());
        let tokens: [(&str, String); 17] = [
            ("$decimal", self.decimal().to_string()),
            ("$name", self.name().to_string()),
            ("$HEX", hex.to_ascii_uppercase()),
            ("$hex", hex),
            ("$sl", pct(sl)),
            ("$r", self.r.to_string()),
            ("$g", self.g.to_string()),
            ("$b", self.b.to_string()),
            ("$a", self.a.to_string()),
            ("$h", format!("{}", h.round())),
            ("$s", pct(s)),
            ("$v", pct(v)),
            ("$l", pct(l)),
            ("$c", pct(c)),
            ("$m", pct(m)),
            ("$y", pct(y)),
            ("$k", pct(k)),
        ];
        let mut out = String::with_capacity(template.len() + 16);
        let mut rest = template;
        'outer: while let Some(pos) = rest.find('$') {
            out.push_str(&rest[..pos]);
            rest = &rest[pos..];
            for (t, v) in &tokens {
                if let Some(r) = rest.strip_prefix(t) {
                    out.push_str(v);
                    rest = r;
                    continue 'outer;
                }
            }
            out.push('$');
            rest = &rest[1..];
        }
        out.push_str(rest);
        out
    }

    /// WCAG relative luminance.
    pub fn luminance(&self) -> f32 {
        let lin = |c: u8| {
            let c = c as f32 / 255.0;
            if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * lin(self.r) + 0.7152 * lin(self.g) + 0.0722 * lin(self.b)
    }

    /// WCAG contrast ratio, 1-21.
    pub fn contrast_ratio(&self, other: &Color) -> f32 {
        let (a, b) = (self.luminance(), other.luminance());
        let (hi, lo) = if a > b { (a, b) } else { (b, a) };
        (hi + 0.05) / (lo + 0.05)
    }

    /// Black or white, whichever reads better on this color.
    pub fn readable_text(&self) -> Color {
        let black = Color::rgb(0, 0, 0);
        let white = Color::rgb(255, 255, 255);
        if self.contrast_ratio(&black) >= self.contrast_ratio(&white) { black } else { white }
    }

    /// Nearest CSS named color (by weighted RGB distance).
    pub fn name(&self) -> &'static str {
        let mut best = ("black", u32::MAX);
        for (n, v) in NAMED {
            let (r, g, b) = ((v >> 16) as i32, ((v >> 8) & 0xff) as i32, (v & 0xff) as i32);
            let rm = (self.r as i32 + r) / 2;
            let dr = self.r as i32 - r;
            let dg = self.g as i32 - g;
            let db = self.b as i32 - b;
            let d = (((512 + rm) * dr * dr) >> 8) + 4 * dg * dg + (((767 - rm) * db * db) >> 8);
            if (d as u32) < best.1 {
                best = (n, d as u32);
                if d == 0 {
                    break;
                }
            }
        }
        best.0
    }
}

fn round3(v: f32) -> f32 {
    (v * 1000.0).round() / 1000.0
}

fn func_args<'a>(s: &'a str, names: &[&str]) -> Option<&'a str> {
    for n in names {
        if let Some(r) = s.strip_prefix(n) {
            return r.trim().strip_prefix('(')?.strip_suffix(')');
        }
    }
    None
}

fn alpha(v: &str) -> Option<u8> {
    if let Some(p) = v.strip_suffix('%') {
        return Some((p.parse::<f32>().ok()?.clamp(0.0, 100.0) * 2.55).round() as u8);
    }
    let f: f32 = v.parse().ok()?;
    (0.0..=1.0).contains(&f).then(|| (f * 255.0).round() as u8)
}

fn parse_hex(h: &str) -> Option<Color> {
    if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let p = |i: usize| u8::from_str_radix(&h[i..i + 2], 16).ok();
    match h.len() {
        3 => {
            let c = |i: usize| u8::from_str_radix(&h[i..i + 1], 16).ok().map(|v| v * 17);
            Some(Color::rgb(c(0)?, c(1)?, c(2)?))
        }
        6 => Some(Color::rgb(p(0)?, p(2)?, p(4)?)),
        8 => Some(Color::rgba(p(0)?, p(2)?, p(4)?, p(6)?)),
        _ => None,
    }
}

/// CSS Color Module Level 4 named colors.
const NAMED: &[(&str, u32)] = &[
    ("black", 0x000000), ("white", 0xffffff), ("red", 0xff0000), ("lime", 0x00ff00), ("blue", 0x0000ff),
    ("aliceblue", 0xf0f8ff), ("antiquewhite", 0xfaebd7), ("aqua", 0x00ffff), ("aquamarine", 0x7fffd4),
    ("azure", 0xf0ffff), ("beige", 0xf5f5dc), ("bisque", 0xffe4c4), ("blanchedalmond", 0xffebcd),
    ("blueviolet", 0x8a2be2), ("brown", 0xa52a2a), ("burlywood", 0xdeb887), ("cadetblue", 0x5f9ea0),
    ("chartreuse", 0x7fff00), ("chocolate", 0xd2691e), ("coral", 0xff7f50), ("cornflowerblue", 0x6495ed),
    ("cornsilk", 0xfff8dc), ("crimson", 0xdc143c), ("darkblue", 0x00008b), ("darkcyan", 0x008b8b),
    ("darkgoldenrod", 0xb8860b), ("darkgray", 0xa9a9a9), ("darkgreen", 0x006400), ("darkkhaki", 0xbdb76b),
    ("darkmagenta", 0x8b008b), ("darkolivegreen", 0x556b2f), ("darkorange", 0xff8c00), ("darkorchid", 0x9932cc),
    ("darkred", 0x8b0000), ("darksalmon", 0xe9967a), ("darkseagreen", 0x8fbc8f), ("darkslateblue", 0x483d8b),
    ("darkslategray", 0x2f4f4f), ("darkturquoise", 0x00ced1), ("darkviolet", 0x9400d3), ("deeppink", 0xff1493),
    ("deepskyblue", 0x00bfff), ("dimgray", 0x696969), ("dodgerblue", 0x1e90ff), ("firebrick", 0xb22222),
    ("floralwhite", 0xfffaf0), ("forestgreen", 0x228b22), ("fuchsia", 0xff00ff), ("gainsboro", 0xdcdcdc),
    ("ghostwhite", 0xf8f8ff), ("gold", 0xffd700), ("goldenrod", 0xdaa520), ("gray", 0x808080),
    ("green", 0x008000), ("greenyellow", 0xadff2f), ("honeydew", 0xf0fff0), ("hotpink", 0xff69b4),
    ("indianred", 0xcd5c5c), ("indigo", 0x4b0082), ("ivory", 0xfffff0), ("khaki", 0xf0e68c),
    ("lavender", 0xe6e6fa), ("lavenderblush", 0xfff0f5), ("lawngreen", 0x7cfc00), ("lemonchiffon", 0xfffacd),
    ("lightblue", 0xadd8e6), ("lightcoral", 0xf08080), ("lightcyan", 0xe0ffff), ("lightgoldenrodyellow", 0xfafad2),
    ("lightgray", 0xd3d3d3), ("lightgreen", 0x90ee90), ("lightpink", 0xffb6c1), ("lightsalmon", 0xffa07a),
    ("lightseagreen", 0x20b2aa), ("lightskyblue", 0x87cefa), ("lightslategray", 0x778899), ("lightsteelblue", 0xb0c4de),
    ("lightyellow", 0xffffe0), ("limegreen", 0x32cd32), ("linen", 0xfaf0e6), ("maroon", 0x800000),
    ("mediumaquamarine", 0x66cdaa), ("mediumblue", 0x0000cd), ("mediumorchid", 0xba55d3), ("mediumpurple", 0x9370db),
    ("mediumseagreen", 0x3cb371), ("mediumslateblue", 0x7b68ee), ("mediumspringgreen", 0x00fa9a),
    ("mediumturquoise", 0x48d1cc), ("mediumvioletred", 0xc71585), ("midnightblue", 0x191970), ("mintcream", 0xf5fffa),
    ("mistyrose", 0xffe4e1), ("moccasin", 0xffe4b5), ("navajowhite", 0xffdead), ("navy", 0x000080),
    ("oldlace", 0xfdf5e6), ("olive", 0x808000), ("olivedrab", 0x6b8e23), ("orange", 0xffa500),
    ("orangered", 0xff4500), ("orchid", 0xda70d6), ("palegoldenrod", 0xeee8aa), ("palegreen", 0x98fb98),
    ("paleturquoise", 0xafeeee), ("palevioletred", 0xdb7093), ("papayawhip", 0xffefd5), ("peachpuff", 0xffdab9),
    ("peru", 0xcd853f), ("pink", 0xffc0cb), ("plum", 0xdda0dd), ("powderblue", 0xb0e0e6), ("purple", 0x800080),
    ("rebeccapurple", 0x663399), ("rosybrown", 0xbc8f8f), ("royalblue", 0x4169e1), ("saddlebrown", 0x8b4513),
    ("salmon", 0xfa8072), ("sandybrown", 0xf4a460), ("seagreen", 0x2e8b57), ("seashell", 0xfff5ee),
    ("sienna", 0xa0522d), ("silver", 0xc0c0c0), ("skyblue", 0x87ceeb), ("slateblue", 0x6a5acd),
    ("slategray", 0x708090), ("snow", 0xfffafa), ("springgreen", 0x00ff7f), ("steelblue", 0x4682b4),
    ("tan", 0xd2b48c), ("teal", 0x008080), ("thistle", 0xd8bfd8), ("tomato", 0xff6347), ("turquoise", 0x40e0d0),
    ("violet", 0xee82ee), ("wheat", 0xf5deb3), ("whitesmoke", 0xf5f5f5), ("yellow", 0xffff00),
    ("yellowgreen", 0x9acd32), ("cyan", 0x00ffff), ("magenta", 0xff00ff), ("grey", 0x808080),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversions() {
        let c = Color::rgb(255, 128, 0);
        assert_eq!(c.hex(), "#ff8000");
        assert_eq!(c.rgb_string(), "rgb(255, 128, 0)");
        let (h, s, v) = c.hsv();
        assert!((h - 30.1).abs() < 0.2 && (s - 1.0).abs() < 1e-3 && (v - 1.0).abs() < 1e-3);
        assert_eq!(Color::from_hsv(h, s, v), c);
        let (h, s, l) = c.hsl();
        assert_eq!(Color::from_hsl(h, s, l), c);
        assert_eq!(Color::rgb(0, 0, 0).cmyk(), (0.0, 0.0, 0.0, 1.0));
        assert_eq!(c.decimal(), 0xff8000);
        for (r, g, b) in [(12, 200, 99), (0, 0, 255), (77, 77, 77), (250, 10, 240)] {
            let c = Color::rgb(r, g, b);
            let (h, s, v) = c.hsv();
            assert_eq!(Color::from_hsv(h, s, v), c);
            let (h, s, l) = c.hsl();
            assert_eq!(Color::from_hsl(h, s, l), c);
        }
    }

    #[test]
    fn parsing() {
        assert_eq!(Color::parse("#f80"), Some(Color::rgb(255, 136, 0)));
        assert_eq!(Color::parse("FF8000"), Some(Color::rgb(255, 128, 0)));
        assert_eq!(Color::parse("#ff800080"), Some(Color::rgba(255, 128, 0, 128)));
        assert_eq!(Color::parse("rgb(1, 2, 3)"), Some(Color::rgb(1, 2, 3)));
        assert_eq!(Color::parse("rgba(1,2,3,0.5)"), Some(Color::rgba(1, 2, 3, 128)));
        assert_eq!(Color::parse("rgb(1 2 3 / 50%)"), Some(Color::rgba(1, 2, 3, 128)));
        assert_eq!(Color::parse("hsl(0, 100%, 50%)"), Some(Color::rgb(255, 0, 0)));
        assert_eq!(Color::parse("16711680"), Some(Color::rgb(255, 0, 0)));
        assert_eq!(Color::parse("RebeccaPurple"), Some(Color::rgb(0x66, 0x33, 0x99)));
        assert_eq!(Color::parse("rgb(300,0,0)"), None);
        assert_eq!(Color::parse("#ggg"), None);
        assert_eq!(Color::parse("nonsense"), None);
    }

    #[test]
    fn typed_values() {
        let c = Color::rgb(51, 102, 153);
        for (kind, text) in [
            ("hex", "#336699"), ("hex", "369"), ("rgb", "51, 102 153"), ("rgb", "rgb(51,102,153)"), ("hsl", "hsl(210, 50%, 40%)"), ("hsl", "210 50 40"),
            ("hsv", "210°, 66.67%, 60%"), ("hsv", "hsv(210, 66.67, 60)"), ("cmyk", "66.67, 33.33, 0, 40"), ("decimal", "3368601"),
        ] {
            assert_eq!(Color::parse_as(kind, text), Some(c), "{kind} {text}");
        }
        for (kind, text) in [("rgb", "300, 0, 0"), ("hsv", "210, 50"), ("cmyk", "1, 2, 3"), ("cmyk", "0, 0, 0, 400"), ("hsv", "red"), ("hex", "#12"), ("hsl", "")] {
            assert_eq!(Color::parse_as(kind, text), None, "{kind} {text}");
        }
        for c in [Color::rgb(0, 0, 0), Color::rgb(255, 255, 255), Color::rgb(12, 200, 99)] {
            let (a, b, d, k) = c.cmyk();
            assert_eq!(Color::from_cmyk(a, b, d, k), c);
        }
    }

    #[test]
    fn formatting_and_names() {
        let c = Color::rgb(255, 0, 0);
        assert_eq!(c.format("#$hex / $HEX / $r,$g,$b / $h° $s% $v% / $decimal / $$"), "#ff0000 / FF0000 / 255,0,0 / 0° 100% 100% / 16711680 / $$");
        assert_eq!(c.name(), "red");
        assert_eq!(Color::rgb(250, 128, 115).name(), "salmon");
        let r = Color::rgb(0, 0, 0).contrast_ratio(&Color::rgb(255, 255, 255));
        assert!((r - 21.0).abs() < 0.01);
        assert_eq!(Color::rgb(250, 250, 250).readable_text(), Color::rgb(0, 0, 0));
    }
}
