//! Conversions between what the bridge speaks (CIE xy, mirek) and what people see.

pub type Rgb = (u8, u8, u8);

pub fn kelvin_to_mirek(kelvin: f64) -> f64 {
    1_000_000.0 / kelvin
}

fn to_linear(channel: f64) -> f64 {
    if channel <= 0.04045 {
        channel / 12.92
    } else {
        ((channel + 0.055) / 1.055).powf(2.4)
    }
}

fn to_gamma(channel: f64) -> f64 {
    if channel <= 0.0031308 {
        channel * 12.92
    } else {
        1.055 * channel.powf(1.0 / 2.4) - 0.055
    }
}

pub fn rgb_to_xy((r, g, b): Rgb) -> (f64, f64) {
    let [r, g, b] = [r, g, b].map(|c| to_linear(f64::from(c) / 255.0));
    let x = r * 0.4124 + g * 0.3576 + b * 0.1805;
    let y = r * 0.2126 + g * 0.7152 + b * 0.0722;
    let z = r * 0.0193 + g * 0.1192 + b * 0.9505;
    let sum = x + y + z;
    if sum == 0.0 {
        return (0.3127, 0.3290); // black has no colour: use white
    }
    (x / sum, y / sum)
}

/// Brightest screen colour with this chromaticity.
pub fn xy_to_rgb((x, y): (f64, f64)) -> Rgb {
    let y = y.max(0.0001);
    let (cx, cz) = (x / y, (1.0 - x - y) / y);
    let linear = [
        cx * 3.2406 - 1.5372 - cz * 0.4986,
        -cx * 0.9689 + 1.8758 + cz * 0.0415,
        cx * 0.0557 - 0.2040 + cz * 1.0570,
    ]
    .map(|c| c.max(0.0));
    let max = linear.iter().copied().fold(f64::EPSILON, f64::max);
    let [r, g, b] = linear.map(|c| (to_gamma(c / max) * 255.0).round() as u8);
    (r, g, b)
}

/// `hue` in degrees, `saturation` from 0 to 1, always at full value.
pub fn hs_to_rgb(hue: f64, saturation: f64) -> Rgb {
    let h = hue.rem_euclid(360.0) / 60.0;
    let channel = |n: f64| {
        let k = (n + h) % 6.0;
        let v = 1.0 - saturation * k.min(4.0 - k).clamp(0.0, 1.0);
        (v * 255.0).round() as u8
    };
    (channel(5.0), channel(3.0), channel(1.0))
}

pub fn rgb_to_hs((r, g, b): Rgb) -> (f64, f64) {
    let [r, g, b] = [r, g, b].map(|c| f64::from(c) / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let delta = max - min;
    if delta == 0.0 {
        return (0.0, 0.0);
    }
    let hue = if max == r {
        (g - b) / delta
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    ((hue * 60.0).rem_euclid(360.0), delta / max)
}

/// Approximate look of a white tone (Tanner Helland's fit).
pub fn mirek_to_rgb(mirek: f64) -> Rgb {
    let t = 10_000.0 / mirek.max(1.0);
    let byte = |v: f64| v.clamp(0.0, 255.0).round() as u8;
    if t <= 66.0 {
        let blue = if t <= 19.0 {
            0.0
        } else {
            138.517_73 * (t - 10.0).ln() - 305.044_79
        };
        (255, byte(99.470_8 * t.ln() - 161.119_57), byte(blue))
    } else {
        (
            byte(329.698_73 * (t - 60.0).powf(-0.133_205)),
            byte(288.122_17 * (t - 60.0).powf(-0.075_515)),
            255,
        )
    }
}

/// A named colour or `#rrggbb`.
pub fn parse(text: &str) -> Option<Rgb> {
    if let Some(hex) = text.strip_prefix('#') {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let n = u32::from_str_radix(hex, 16).ok()?;
        return Some(((n >> 16) as u8, (n >> 8) as u8, n as u8));
    }
    Some(match text.to_lowercase().as_str() {
        "red" | "rot" => (255, 0, 0),
        "orange" => (255, 120, 0),
        "yellow" | "gelb" => (255, 220, 0),
        "green" | "grün" => (0, 255, 0),
        "cyan" | "türkis" => (0, 255, 255),
        "blue" | "blau" => (0, 0, 255),
        "purple" | "violet" | "violett" | "lila" => (140, 0, 255),
        "pink" | "rosa" => (255, 60, 160),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_survive_the_round_trip() {
        for hue in (0..360).step_by(15) {
            for saturation in [0.3, 0.6, 1.0] {
                let rgb = hs_to_rgb(f64::from(hue), saturation);
                let back = xy_to_rgb(rgb_to_xy(rgb));
                for (a, b) in [(rgb.0, back.0), (rgb.1, back.1), (rgb.2, back.2)] {
                    assert!(a.abs_diff(b) <= 3, "{hue}° {saturation}: {rgb:?} {back:?}");
                }
                let (h, s) = rgb_to_hs(rgb);
                let distance = (h - f64::from(hue)).abs();
                assert!(distance.min(360.0 - distance) < 1.5, "{h} vs {hue}");
                assert!((s - saturation).abs() < 0.01);
            }
        }
    }

    #[test]
    fn warm_white_is_redder_than_cold_white() {
        let (warm, cold) = (mirek_to_rgb(500.0), mirek_to_rgb(153.0));
        assert!(warm.2 < 60 && cold.2 > 240, "{warm:?} {cold:?}");
    }

    #[test]
    fn parses_names_and_hex() {
        assert_eq!(parse("#ff8000"), Some((255, 128, 0)));
        assert_eq!(parse("Grün"), Some((0, 255, 0)));
        assert_eq!(parse("#ff80"), None);
        assert_eq!(parse("#+12345"), None);
        assert_eq!(parse("nope"), None);
    }
}
